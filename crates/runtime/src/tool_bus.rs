//! Runtime event bus fan-out (OpenMaus-style single stream).
//!
//! SSE subscribes here. [`PresenceRegistry`] is updated synchronously inside publish calls
//! So presence and drafts never lag or drop across the lossy broadcast channel, while slow SSE
//! Subscribers can detect lag via [`RuntimeEventBus::subscribe_with_loss`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures::stream::{self, Stream};
use krewos_events::RuntimeEvent;
use tokio::sync::broadcast;

use crate::agent_activity::AgentActivity;
use crate::presence_registry::{ExecutionPresenceScope, PresenceRegistry};

const BUS_CAPACITY: usize = 2048;

/// One event carried on [`RuntimeEventBus`], optionally tagged with its transactional outbox
/// Sequence number (`seq`).
#[derive(Debug, Clone, PartialEq)]
pub struct BusEnvelope {
    pub seq: Option<u64>,
    pub event: RuntimeEvent,
}

/// Item yielded by [`RuntimeEventBus::subscribe_with_loss`].
#[derive(Debug, Clone, PartialEq)]
pub enum BusRecvItem {
    Event(BusEnvelope),
    Lagged { skipped: u64 },
}

/// In-process fan-out of [`RuntimeEvent`] to SSE and other subscribers.
#[derive(Clone)]
pub struct RuntimeEventBus {
    sender: broadcast::Sender<BusEnvelope>,
    presence: Arc<PresenceRegistry>,
    /// Per-agent busy tracker shared with the dream worker: every live execution scope holds it.
    activity: Arc<AgentActivity>,
    broadcast_presence_changes: Arc<AtomicBool>,
    latest_outbox_seq: Arc<AtomicU64>,
    /// Test seam: callbacks run synchronously inside [`Self::publish`], before fan-out, so a
    /// Test can observe store state at the exact moment an event is emitted.
    #[cfg(feature = "test-seams")]
    publish_observers: std::sync::Arc<std::sync::Mutex<Vec<PublishObserver>>>,
}

#[cfg(feature = "test-seams")]
type PublishObserver = std::sync::Arc<dyn Fn(&RuntimeEvent) + Send + Sync>;

impl Default for RuntimeEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeEventBus {
    pub const CAPACITY: usize = BUS_CAPACITY;

    pub fn new() -> Self {
        let (sender, _rx) = broadcast::channel(BUS_CAPACITY);
        Self {
            sender,
            presence: Arc::default(),
            activity: Arc::default(),
            broadcast_presence_changes: Arc::new(AtomicBool::new(false)),
            latest_outbox_seq: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "test-seams")]
            publish_observers: std::sync::Arc::default(),
        }
    }

    /// Authoritative presence and draft registry synchronously updated by this bus.
    pub fn presence_registry(&self) -> &Arc<PresenceRegistry> {
        &self.presence
    }

    /// Per-agent busy tracker: a live [`ExecutionPresenceScope`] marks its agent busy, so background
    /// dreams never start (nor overwrite presence) while that agent still has visible work running.
    pub fn agent_activity(&self) -> &Arc<AgentActivity> {
        &self.activity
    }

    /// Enable publishing `presence.changed` events onto the broadcast stream whenever an event
    /// Causes a presence transition in [`Self::presence_registry`].
    pub fn enable_presence_broadcast(&self) {
        self.broadcast_presence_changes
            .store(true, Ordering::SeqCst);
    }

    /// Begin a new execution-scoped presence/draft guard for `(agent_id, thread_id)`.
    pub fn begin_execution(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
    ) -> ExecutionPresenceScope {
        ExecutionPresenceScope::new(self.clone(), agent_id, thread_id)
    }

    /// Highest outbox sequence number observed on this bus.
    pub fn latest_outbox_seq(&self) -> u64 {
        self.latest_outbox_seq.load(Ordering::SeqCst)
    }

    /// Record an outbox sequence number without publishing an event.
    pub fn record_outbox_seq(&self, seq: u64) {
        self.latest_outbox_seq.fetch_max(seq, Ordering::SeqCst);
    }

    fn send_envelope(&self, envelope: BusEnvelope) {
        #[cfg(feature = "test-seams")]
        {
            let observers = self
                .publish_observers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for observer in observers {
                observer(&envelope.event);
            }
        }
        let _ = self.sender.send(envelope);
    }

    pub(crate) fn publish_in_execution(
        &self,
        exec_id: Option<u64>,
        seq: Option<u64>,
        event: RuntimeEvent,
    ) {
        if let Some(s) = seq {
            self.latest_outbox_seq.fetch_max(s, Ordering::SeqCst);
        }
        let is_presence_changed = matches!(event, RuntimeEvent::PresenceChanged(_));
        let Some(transition) = self.presence.observe_in_execution(exec_id, &event) else {
            return;
        };
        self.send_envelope(BusEnvelope { seq, event });
        if !is_presence_changed
            && let Some(changed) = transition
            && self.broadcast_presence_changes.load(Ordering::SeqCst)
        {
            self.send_envelope(BusEnvelope {
                seq: None,
                event: RuntimeEvent::PresenceChanged(changed),
            });
        }
    }

    pub(crate) fn finish_execution(&self, exec_id: u64, agent_id: &str, thread_id: Option<&str>) {
        if let Some(changed) = self
            .presence
            .release_execution(exec_id, agent_id, thread_id)
            && self.broadcast_presence_changes.load(Ordering::SeqCst)
        {
            self.send_envelope(BusEnvelope {
                seq: None,
                event: RuntimeEvent::PresenceChanged(changed),
            });
        }
    }

    /// Publish a public bus event (gateway, agent loop, workers).
    pub fn publish(&self, event: RuntimeEvent) {
        self.publish_in_execution(None, None, event);
    }

    /// Publish a durable event alongside its transactional outbox sequence number (`seq`).
    pub fn publish_with_seq(&self, seq: u64, event: RuntimeEvent) {
        self.publish_in_execution(None, Some(seq), event);
    }

    /// Test seam: run `observer` synchronously on every later [`Self::publish`] (all clones).
    #[cfg(feature = "test-seams")]
    pub fn observe_publish(&self, observer: impl Fn(&RuntimeEvent) + Send + Sync + 'static) {
        self.publish_observers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(std::sync::Arc::new(observer));
    }

    /// Subscribe to the shared runtime event stream (skipping broadcast lag notifications).
    pub fn subscribe(&self) -> impl Stream<Item = RuntimeEvent> + Send + 'static + use<> {
        let rx = self.sender.subscribe();
        stream::unfold(rx, |mut rx| async move {
            loop {
                match rx.recv().await {
                    Ok(envelope) => return Some((envelope.event, rx)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
    }

    /// Subscribe to the shared runtime event stream with explicit lag detection and sequence ids.
    pub fn subscribe_with_loss(&self) -> impl Stream<Item = BusRecvItem> + Send + 'static + use<> {
        let rx = self.sender.subscribe();
        stream::unfold(rx, |mut rx| async move {
            match rx.recv().await {
                Ok(envelope) => Some((BusRecvItem::Event(envelope), rx)),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    Some((BusRecvItem::Lagged { skipped }, rx))
                }
                Err(broadcast::error::RecvError::Closed) => None,
            }
        })
    }
}

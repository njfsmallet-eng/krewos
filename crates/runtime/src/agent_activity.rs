//! Per-agent turn-in-flight tracking: background dreams start only while an agent is idle.
//!
//! Turns never wait for dreams. A turn registers under the same lock a dream checks, and the
//! dream's end-of-dream presence (`Idle`) is published under that lock only when no turn began
//! meanwhile, so a dream can never overwrite the presence of an active turn. When a turn ends
//! while the dream still runs, the dream's presence is re-announced under the same lock.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

/// Re-announces a running dream once the turn that overwrote its presence ends.
#[derive(Clone)]
struct ResumeHook(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for ResumeHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResumeHook")
    }
}

#[derive(Debug, Default)]
struct Slot {
    turns: usize,
    dreaming: bool,
    resume: Option<ResumeHook>,
}

/// Independent per-worker cursor over [`AgentActivity`] idle transitions.
///
/// Each background worker (`DreamWorker`, `RoutineWorker`, …) holds its own subscription so one
/// worker waking up never steals an idle transition from another, and transitions occurring
/// between [`Self::mark_seen`] (before a worker pass) and [`Self::wait`] (inside `tokio::select!`)
/// are never lost.
#[derive(Debug, Clone)]
pub struct AgentIdleSubscription {
    rx: watch::Receiver<u64>,
}

impl AgentIdleSubscription {
    /// Snapshot the current idle generation before checking [`AgentActivity::has_turn_in_flight`].
    /// Any agent transitioning to idle after this call causes the next [`Self::wait`] to resolve
    /// immediately.
    pub fn mark_seen(&mut self) {
        let _ = self.rx.borrow_and_update();
    }

    /// Resolves once at least one agent has transitioned to idle since subscription creation or
    /// the last [`Self::mark_seen`] / [`Self::wait`].
    pub async fn wait(&mut self) {
        if self.rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

#[derive(Debug)]
pub struct AgentActivity {
    slots: Mutex<HashMap<String, Slot>>,
    idle_tx: watch::Sender<u64>,
}

impl Default for AgentActivity {
    fn default() -> Self {
        let (idle_tx, _idle_rx) = watch::channel(0);
        Self {
            slots: Mutex::default(),
            idle_tx,
        }
    }
}

impl AgentActivity {
    fn slots(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark every agent in `agent_ids` busy until the guard drops (DM turn: one id; group turn: all members).
    pub fn begin_turn<'a>(
        self: &Arc<Self>,
        agent_ids: impl IntoIterator<Item = &'a str>,
    ) -> TurnActivityGuard {
        let mut agents: Vec<String> = agent_ids
            .into_iter()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        agents.sort();
        agents.dedup();
        let mut slots = self.slots();
        for agent in &agents {
            slots.entry(agent.clone()).or_default().turns += 1;
        }
        TurnActivityGuard {
            activity: Arc::clone(self),
            agents,
        }
    }

    /// `true` while at least one turn of `agent_id` is in flight.
    pub fn has_turn_in_flight(&self, agent_id: &str) -> bool {
        self.slots()
            .get(agent_id)
            .is_some_and(|slot| slot.turns > 0)
    }

    /// Claim the dream slot of an idle agent; `None` while a turn or another dream is in flight.
    /// `on_idle` runs when the guard drops (also on panic), only if no turn began meanwhile.
    pub fn try_begin_dream(
        self: &Arc<Self>,
        agent_id: &str,
        on_idle: impl FnOnce() + Send + 'static,
    ) -> Option<DreamActivityGuard> {
        self.try_begin_dream_with_resume(agent_id, on_idle, || {})
    }

    /// Like [`Self::try_begin_dream`]; `on_resume` runs each time the last turn of the agent ends
    /// while this dream is still running (a turn overwrote the dream's presence meanwhile).
    pub fn try_begin_dream_with_resume(
        self: &Arc<Self>,
        agent_id: &str,
        on_idle: impl FnOnce() + Send + 'static,
        on_resume: impl Fn() + Send + Sync + 'static,
    ) -> Option<DreamActivityGuard> {
        let mut slots = self.slots();
        let slot = slots.entry(agent_id.to_string()).or_default();
        if slot.turns > 0 || slot.dreaming {
            return None;
        }
        slot.dreaming = true;
        slot.resume = Some(ResumeHook(Arc::new(on_resume)));
        Some(DreamActivityGuard {
            activity: Arc::clone(self),
            agent_id: agent_id.to_string(),
            on_idle: Some(Box::new(on_idle)),
        })
    }

    /// Create an independent idle-transition cursor for a background worker.
    pub fn subscribe_idle(&self) -> AgentIdleSubscription {
        AgentIdleSubscription {
            rx: self.idle_tx.subscribe(),
        }
    }
}

/// Busy marker for one turn; dropping it wakes every subscribed worker once the agent turns idle.
#[derive(Debug)]
pub struct TurnActivityGuard {
    activity: Arc<AgentActivity>,
    agents: Vec<String>,
}

impl Drop for TurnActivityGuard {
    fn drop(&mut self) {
        let mut became_idle = false;
        let mut slots = self.activity.slots();
        for agent in &self.agents {
            let Some(slot) = slots.get_mut(agent) else {
                continue;
            };
            slot.turns = slot.turns.saturating_sub(1);
            let idle = slot.turns == 0;
            became_idle |= idle;
            match (idle, slot.dreaming) {
                (true, true) => {
                    if let Some(resume) = &slot.resume {
                        (resume.0)();
                    }
                }
                (true, false) => {
                    slots.remove(agent);
                }
                (false, _) => {}
            }
        }
        drop(slots);
        if became_idle {
            self.activity.idle_tx.send_modify(|seq| {
                *seq = seq.wrapping_add(1);
            });
        }
    }
}

/// Dream slot of one agent; publishes the end-of-dream presence on drop.
pub struct DreamActivityGuard {
    activity: Arc<AgentActivity>,
    agent_id: String,
    on_idle: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for DreamActivityGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DreamActivityGuard")
            .field("agent_id", &self.agent_id)
            .finish_non_exhaustive()
    }
}

impl Drop for DreamActivityGuard {
    fn drop(&mut self) {
        let mut slots = self.activity.slots();
        let turn_in_flight = match slots.get_mut(&self.agent_id) {
            Some(slot) => {
                slot.dreaming = false;
                slot.resume = None;
                slot.turns > 0
            }
            None => false,
        };
        if !turn_in_flight {
            slots.remove(&self.agent_id);
            if let Some(on_idle) = self.on_idle.take() {
                on_idle();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counter() -> (Arc<AtomicUsize>, impl FnOnce() + Send + 'static) {
        let count = Arc::new(AtomicUsize::new(0));
        let hook = Arc::clone(&count);
        (count, move || {
            hook.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn dream_is_refused_while_a_turn_is_in_flight() {
        let activity = Arc::new(AgentActivity::default());
        let turn = activity.begin_turn(["nova"]);
        assert!(activity.has_turn_in_flight("nova"));
        assert!(activity.try_begin_dream("nova", || {}).is_none());
        assert!(activity.try_begin_dream("orion", || {}).is_some());
        drop(turn);
        assert!(!activity.has_turn_in_flight("nova"));
        assert!(activity.try_begin_dream("nova", || {}).is_some());
    }

    #[test]
    fn group_turn_marks_every_member_busy() {
        let activity = Arc::new(AgentActivity::default());
        let turn = activity.begin_turn(["nova", "orion", "nova", " "]);
        assert!(activity.has_turn_in_flight("nova"));
        assert!(activity.has_turn_in_flight("orion"));
        drop(turn);
        assert!(!activity.has_turn_in_flight("nova"));
        assert!(!activity.has_turn_in_flight("orion"));
    }

    #[test]
    fn only_one_dream_per_agent() {
        let activity = Arc::new(AgentActivity::default());
        let dream = activity.try_begin_dream("nova", || {});
        assert!(dream.is_some());
        assert!(activity.try_begin_dream("nova", || {}).is_none());
        drop(dream);
        assert!(activity.try_begin_dream("nova", || {}).is_some());
    }

    #[test]
    fn idle_hook_runs_when_no_turn_started_during_the_dream() {
        let activity = Arc::new(AgentActivity::default());
        let (count, hook) = counter();
        let dream = activity.try_begin_dream("nova", hook).expect("idle agent");
        drop(dream);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn idle_hook_is_skipped_when_a_turn_began_during_the_dream() {
        let activity = Arc::new(AgentActivity::default());
        let (count, hook) = counter();
        let dream = activity.try_begin_dream("nova", hook).expect("idle agent");
        let turn = activity.begin_turn(["nova"]);
        drop(dream);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        drop(turn);
        assert!(activity.try_begin_dream("nova", || {}).is_some());
    }

    #[tokio::test]
    async fn last_turn_end_wakes_every_idle_subscriber_and_preserves_unawaited_transitions() {
        let activity = Arc::new(AgentActivity::default());
        let mut dream_sub = activity.subscribe_idle();
        let mut routine_sub = activity.subscribe_idle();
        dream_sub.mark_seen();
        routine_sub.mark_seen();

        let first = activity.begin_turn(["nova"]);
        let second = activity.begin_turn(["nova"]);
        drop(first);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(15), dream_sub.wait())
                .await
                .is_err(),
            "not idle while a second turn is still in flight"
        );

        // Transition happens before either subscriber enters `.wait()`: neither may miss or steal it.
        drop(second);
        tokio::time::timeout(std::time::Duration::from_secs(1), routine_sub.wait())
            .await
            .expect("routine subscriber woken");
        tokio::time::timeout(std::time::Duration::from_secs(1), dream_sub.wait())
            .await
            .expect("dream subscriber woken independently of routine subscriber");
    }

    #[test]
    fn a_turn_ending_during_a_dream_re_announces_it_then_the_dream_ends_idle() {
        let activity = Arc::new(AgentActivity::default());
        let (idle_count, on_idle) = counter();
        let resumed = Arc::new(AtomicUsize::new(0));
        let hook = Arc::clone(&resumed);
        let dream = activity
            .try_begin_dream_with_resume("nova", on_idle, move || {
                hook.fetch_add(1, Ordering::SeqCst);
            })
            .expect("idle agent");

        let first = activity.begin_turn(["nova"]);
        let second = activity.begin_turn(["nova"]);
        drop(first);
        assert_eq!(
            resumed.load(Ordering::SeqCst),
            0,
            "a turn is still in flight"
        );
        drop(second);
        assert_eq!(
            resumed.load(Ordering::SeqCst),
            1,
            "last turn end re-announces"
        );

        drop(dream);
        assert_eq!(idle_count.load(Ordering::SeqCst), 1);
        let after = activity.begin_turn(["nova"]);
        drop(after);
        assert_eq!(
            resumed.load(Ordering::SeqCst),
            1,
            "no resume once the dream ended"
        );
    }
}

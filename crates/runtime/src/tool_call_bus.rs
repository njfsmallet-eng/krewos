//! Live `tool.start` / `tool.end` publishing for one in-flight tool call.

#[cfg(feature = "test-seams")]
use std::sync::atomic::Ordering;

use krewos_events::{RuntimeEvent, ToolEnd, ToolStart};
use serde_json::json;

use crate::gateway::ToolCallRequest;
use crate::mcp_transport::cap_runtime_event_tool_end_for_sse;
use crate::tool_bus::RuntimeEventBus;

#[cfg(feature = "test-seams")]
#[derive(Clone, Debug, Default)]
pub struct ShellExecRecordSeams {
    pub record_end_gate: Option<ShellRecordEndGate>,
    pub force_interrupt_before_record: bool,
}

/// Per-turn gate before shell `record_tool_end` (integration tests only).
#[cfg(feature = "test-seams")]
#[derive(Clone, Debug)]
pub struct ShellRecordEndGate {
    at_gate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    release: std::sync::Arc<tokio::sync::Notify>,
    debug_call_id: std::sync::Arc<str>,
}

#[cfg(feature = "test-seams")]
impl Default for ShellRecordEndGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "test-seams")]
impl ShellRecordEndGate {
    pub fn new() -> Self {
        Self {
            at_gate: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
            debug_call_id: std::sync::Arc::from(""),
        }
    }

    pub fn with_call_id(call_id: impl Into<std::sync::Arc<str>>) -> Self {
        Self {
            at_gate: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
            debug_call_id: call_id.into(),
        }
    }

    pub fn debug_call_id(&self) -> &str {
        self.debug_call_id.as_ref()
    }

    pub fn at_gate(&self) -> bool {
        self.at_gate.load(Ordering::Acquire)
    }

    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// Ensures exactly one scoped `tool.end` per `begin` when a call is cut short.
pub struct ToolCallEndGuard {
    bus: RuntimeEventBus,
    mcp_result_max_chars: usize,
    agent_id: String,
    thread_id: Option<String>,
    call_id: Option<String>,
    tool_name: Option<String>,
    completed: bool,
    live_interrupted_end_published: bool,
}

impl ToolCallEndGuard {
    pub fn new(
        bus: RuntimeEventBus,
        mcp_result_max_chars: usize,
        agent_id: &str,
        thread_id: Option<&str>,
    ) -> Self {
        Self {
            bus,
            mcp_result_max_chars,
            agent_id: agent_id.to_string(),
            thread_id: thread_id.map(str::to_string),
            call_id: None,
            tool_name: None,
            completed: false,
            live_interrupted_end_published: false,
        }
    }

    pub(crate) fn live_interrupted_end_published(&self) -> bool {
        self.live_interrupted_end_published
    }

    pub fn armed(&self) -> bool {
        self.call_id.is_some() && !self.completed
    }

    pub fn begin(&mut self, request: &ToolCallRequest) {
        if self.armed() {
            return;
        }
        self.call_id = Some(request.call_id.clone());
        self.tool_name = Some(request.tool_name.clone());
        self.completed = false;
        self.live_interrupted_end_published = false;
        self.scoped_publish(RuntimeEvent::ToolStart(ToolStart {
            call_id: request.call_id.clone(),
            tool_name: request.tool_name.clone(),
            arguments: request.arguments.clone(),
            ..Default::default()
        }));
    }

    /// Returns `true` when this path may publish the single live `tool.end` for the call.
    ///
    /// Exclusive `&mut self` and one guard owner per call are enough: `completed` is set in
    /// [`publish_claimed_end`] (or [`disarm_without_end`]) before any second end path can win,
    /// so losers return false and write nothing.
    pub(crate) fn try_claim_tool_end(&mut self) -> bool {
        self.armed()
    }

    pub fn finish_end(&mut self, end: RuntimeEvent) {
        if !self.try_claim_tool_end() {
            return;
        }
        self.publish_claimed_end(end);
    }

    pub(crate) fn publish_claimed_end(&mut self, end: RuntimeEvent) {
        if matches!(
            &end,
            RuntimeEvent::ToolEnd(tool_end)
                if tool_end
                    .result
                    .get("error")
                    .and_then(|v| v.as_str())
                    == Some("tool_call_interrupted")
        ) {
            self.live_interrupted_end_published = true;
        }
        self.scoped_publish(cap_runtime_event_tool_end_for_sse(
            end,
            self.mcp_result_max_chars,
        ));
        self.completed = true;
    }

    /// Publishes the canonical interrupted `tool.end` when the hosting task is cancelled.
    pub fn finish_interrupted(&mut self) {
        if self.completed {
            return;
        }
        let (call_id, tool_name) = match (&self.call_id, &self.tool_name) {
            (Some(call_id), Some(tool_name)) => (call_id.clone(), tool_name.clone()),
            _ => return,
        };
        if !self.try_claim_tool_end() {
            return;
        }
        let end = RuntimeEvent::ToolEnd(ToolEnd {
            call_id,
            ok: false,
            result: json!({
                "error": "tool_call_interrupted",
                "tool_name": tool_name,
            }),
            ..Default::default()
        });
        self.publish_claimed_end(end);
    }

    /// Marks the guard complete without publishing (e.g. policy refused before execute).
    pub fn disarm_without_end(&mut self) {
        self.completed = true;
    }

    fn scoped_publish(&self, event: RuntimeEvent) {
        self.bus
            .publish(event.with_agent_scope(self.agent_id.as_str(), self.thread_id.as_deref()));
    }
}

impl Drop for ToolCallEndGuard {
    fn drop(&mut self) {
        self.finish_interrupted();
    }
}

#[cfg(feature = "test-seams")]
pub(crate) async fn shell_exec_apply_record_seams(
    seams: Option<&ShellExecRecordSeams>,
    live: &mut Option<&mut ToolCallEndGuard>,
    fallback_call_id: &str,
) {
    use std::time::Duration;
    use tokio::time::timeout;

    let Some(seams) = seams else {
        return;
    };
    if seams.force_interrupt_before_record
        && let Some(guard) = live.as_deref_mut()
    {
        guard.finish_interrupted();
    }
    if let Some(gate) = &seams.record_end_gate {
        gate.at_gate.store(true, Ordering::Release);
        let call_id = if gate.debug_call_id().is_empty() {
            fallback_call_id
        } else {
            gate.debug_call_id()
        };
        if timeout(Duration::from_secs(5), gate.release.notified())
            .await
            .is_err()
        {
            panic!(
                "shell record-end seam: timed out after 5s waiting for test harness to release \
                 ShellRecordEndGate (call_id={call_id}, side=shell_at_record_end_before_tool_end)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use krewos_events::RuntimeEvent;

    fn request(call_id: &str) -> ToolCallRequest {
        ToolCallRequest {
            call_id: call_id.into(),
            tool_name: "fixture".into(),
            arguments: json!({}),
        }
    }

    /// Every event already published, read until the bus stays quiet for 50 ms.
    async fn published(
        sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
    ) -> Vec<RuntimeEvent> {
        let mut events = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(50), sub.as_mut().next()).await
        {
            events.push(event);
        }
        events
    }

    fn ends<'a>(events: &'a [RuntimeEvent], call_id: &str) -> Vec<&'a ToolEnd> {
        events
            .iter()
            .filter_map(|event| match event {
                RuntimeEvent::ToolEnd(end) if end.call_id == call_id => Some(end),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn drop_after_begin_emits_interrupted_end_once() {
        let bus = RuntimeEventBus::new();
        let mut sub = Box::pin(bus.subscribe());
        let mut guard = ToolCallEndGuard::new(bus, 8_192, "agent-a", None);
        guard.begin(&request("drop-1"));
        drop(guard);
        let events = published(&mut sub).await;
        let starts = events
            .iter()
            .filter(|event| matches!(event, RuntimeEvent::ToolStart(s) if s.call_id == "drop-1"))
            .count();
        assert_eq!(starts, 1);
        let ends = ends(&events, "drop-1");
        assert_eq!(ends.len(), 1, "exactly one tool.end: {ends:?}");
        assert!(!ends[0].ok);
        assert_eq!(
            ends[0].result.get("error").and_then(|v| v.as_str()),
            Some("tool_call_interrupted")
        );
    }

    #[tokio::test]
    async fn end_claim_prevents_second_live_end() {
        let bus = RuntimeEventBus::new();
        let mut sub = Box::pin(bus.subscribe());
        let mut guard = ToolCallEndGuard::new(bus, 8_192, "agent-a", None);
        guard.begin(&request("claim-1"));
        let end = |marker: &str| {
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: "claim-1".into(),
                ok: true,
                result: json!({ "marker": marker }),
                ..Default::default()
            })
        };
        guard.finish_end(end("first"));
        // Every later path to an end: a second normal end, an interruption, and the drop.
        guard.finish_end(end("second"));
        guard.finish_interrupted();
        drop(guard);
        let events = published(&mut sub).await;
        let ends = ends(&events, "claim-1");
        assert_eq!(
            ends.len(),
            1,
            "only one live tool.end per call_id: {ends:?}"
        );
        assert_eq!(
            ends[0].result,
            json!({ "marker": "first" }),
            "the first end wins"
        );
    }
}

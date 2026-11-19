//! Live agent presence held by the server (the single source of "who is doing what").
//!
//! [`reduce`] maps scoped lifecycle events to a [`Presence`]; [`PresenceRegistry`] keeps the
//! current presence per agent plus the in-flight streamed draft per `(agent, thread)`, and emits
//! one `presence.changed` per real transition. Execution scopes ([`ExecutionPresenceScope`])
//! bind presence and draft mutations to a monotonic execution token and clean up on drop so
//! aborted or stale executions cannot leave stuck presence or partial drafts.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use krewos_events::{
    AgentState, PermissionsEventStatus, PermissionsUpdated, Presence, PresenceChanged, RuntimeEvent,
};
use tokio::task::JoinHandle;

use crate::agent_activity::TurnActivityGuard;
use crate::api_state::RuntimeApiState;
use crate::tool_bus::RuntimeEventBus;

/// Current presence of one agent and the scope it applies to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentPresence {
    pub presence: Presence,
    pub thread_id: Option<String>,
    /// Set only while [`Presence::Tool`].
    pub tool_name: Option<String>,
}

/// Text streamed so far for one assistant message that is not persisted yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub message_id: String,
    pub text: String,
}

/// Point-in-time copy for SSR.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PresenceSnapshot {
    pub agents: BTreeMap<String, AgentPresence>,
    /// Ordered by `(agent_id, thread_id)`.
    pub drafts: Vec<Draft>,
}

fn status_presence(state: AgentState) -> Presence {
    match state {
        AgentState::Idle => Presence::Idle,
        AgentState::Running => Presence::Thinking,
        AgentState::Error => Presence::Error,
        AgentState::Dreaming => Presence::Dreaming,
        AgentState::Queued => Presence::Queued,
    }
}

/// Presence after `event`, or `None` when the event says nothing about an agent's presence.
pub fn reduce(prev: &AgentPresence, event: &RuntimeEvent) -> Option<AgentPresence> {
    let (_, thread) = event.agent_scope()?;
    if prev.presence == Presence::AwaitingApproval
        && matches!(
            event,
            RuntimeEvent::MessageDelta(_)
                | RuntimeEvent::AgentStatus(krewos_events::AgentStatus {
                    state: AgentState::Idle,
                    ..
                })
        )
    {
        return None;
    }
    let (presence, tool_name) = match event {
        RuntimeEvent::AgentStatus(status) => (status_presence(status.state), None),
        RuntimeEvent::MessageDelta(_) => (Presence::Speaking, None),
        RuntimeEvent::ToolStart(start) => (Presence::Tool, Some(start.tool_name.clone())),
        RuntimeEvent::ToolEnd(_) | RuntimeEvent::ToolRefused(_) => (Presence::Thinking, None),
        RuntimeEvent::ThreadUpdated(_)
        | RuntimeEvent::ThreadDeleted(_)
        | RuntimeEvent::DmSent(_)
        | RuntimeEvent::TurnAccepted(_)
        | RuntimeEvent::TurnCompleted(_)
        | RuntimeEvent::PresenceChanged(_)
        | RuntimeEvent::UserMessage(_)
        | RuntimeEvent::UserMessageRemoved(_)
        | RuntimeEvent::EventsResyncRequired(_)
        | RuntimeEvent::RoutineUpdated(_)
        | RuntimeEvent::VaultUpdated(_)
        | RuntimeEvent::TerminalUpdated(_)
        | RuntimeEvent::PermissionsUpdated(_) => return None,
    };
    Some(AgentPresence {
        presence,
        thread_id: thread.map(str::to_string),
        tool_name,
    })
}

fn reduce_permissions_event(
    prev: &AgentPresence,
    event: &PermissionsUpdated,
) -> Option<(String, AgentPresence)> {
    let agent_id = event
        .scope
        .trim()
        .strip_prefix("agent:")
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let thread_id = event
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    match event.status {
        PermissionsEventStatus::ApprovalRequested => Some((
            agent_id,
            AgentPresence {
                presence: Presence::AwaitingApproval,
                thread_id: thread_id.or_else(|| prev.thread_id.clone()),
                tool_name: None,
            },
        )),
        PermissionsEventStatus::ApprovalApproved
        | PermissionsEventStatus::ApprovalEdited
        | PermissionsEventStatus::ApprovalRejected
        | PermissionsEventStatus::ApprovalSuperseded
            if prev.presence == Presence::AwaitingApproval =>
        {
            Some((
                agent_id,
                AgentPresence {
                    presence: Presence::Idle,
                    thread_id: thread_id.or_else(|| prev.thread_id.clone()),
                    tool_name: None,
                },
            ))
        }
        PermissionsEventStatus::RuleSaved
        | PermissionsEventStatus::RuleDeleted
        | PermissionsEventStatus::WorkspaceEditReverted
        | PermissionsEventStatus::ApprovalApproved
        | PermissionsEventStatus::ApprovalEdited
        | PermissionsEventStatus::ApprovalRejected
        | PermissionsEventStatus::ApprovalSuperseded => None,
    }
}

type DraftKey = (String, Option<String>);

#[derive(Debug, Clone)]
struct DraftEntry {
    execution_id: Option<u64>,
    draft: Draft,
}

#[derive(Debug, Default)]
struct RegistryState {
    agents: BTreeMap<String, AgentPresence>,
    drafts: BTreeMap<DraftKey, DraftEntry>,
    /// Active execution token per `agent_id`.
    active_executions: BTreeMap<String, u64>,
    /// Unresolved `pending` approval cards per `agent_id`: `(approval_key, thread_id)`.
    pending_approvals: BTreeMap<String, Vec<(String, Option<String>)>>,
}

impl RegistryState {
    fn record_pending_approval(
        &mut self,
        agent_id: &str,
        approval_id: Option<&str>,
        thread_id: Option<&str>,
    ) {
        let tid = thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let key = approval_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("thread:{}", tid.as_deref().unwrap_or("")));
        let entries = self
            .pending_approvals
            .entry(agent_id.to_string())
            .or_default();
        entries.retain(|(k, existing_tid)| k != &key && *existing_tid != tid);
        entries.push((key, tid));
    }

    fn remove_pending_approval(
        &mut self,
        agent_id: &str,
        approval_id: Option<&str>,
        thread_id: Option<&str>,
    ) {
        let Some(entries) = self.pending_approvals.get_mut(agent_id) else {
            return;
        };
        let appr = approval_id.map(str::trim).filter(|s| !s.is_empty());
        let tid = thread_id.map(str::trim).filter(|s| !s.is_empty());
        match (appr, tid) {
            (Some(aid), _) => {
                let before = entries.len();
                entries.retain(|(k, _)| k != aid);
                if entries.len() == before
                    && let Some(t) = tid
                {
                    let fallback_key = format!("thread:{t}");
                    entries.retain(|(k, _)| k != &fallback_key);
                }
            }
            (None, Some(t)) => {
                entries.retain(|(_, item_tid)| item_tid.as_deref() != Some(t));
            }
            (None, None) => {
                entries.clear();
            }
        }
        if entries.is_empty() {
            self.pending_approvals.remove(agent_id);
        }
    }

    fn fallback_awaiting_approval(&self, agent_id: &str) -> Option<AgentPresence> {
        let entries = self.pending_approvals.get(agent_id)?;
        let (_, thread_id) = entries.last()?;
        Some(AgentPresence {
            presence: Presence::AwaitingApproval,
            thread_id: thread_id.clone(),
            tool_name: None,
        })
    }

    fn is_stale_execution(&self, agent_id: &str, exec_id: Option<u64>) -> bool {
        let Some(eid) = exec_id else {
            return false;
        };
        match self.active_executions.get(agent_id) {
            Some(&active) => active != eid,
            None => true,
        }
    }

    fn effective_execution_id(&self, agent_id: &str, exec_id: Option<u64>) -> Option<u64> {
        exec_id.or_else(|| self.active_executions.get(agent_id).copied())
    }

    fn track_draft(&mut self, exec_id: Option<u64>, event: &RuntimeEvent) {
        match event {
            RuntimeEvent::MessageDelta(delta) if !delta.conversation_id.is_empty() => {
                let effective_exec = self.effective_execution_id(&delta.conversation_id, exec_id);
                let key = (delta.conversation_id.clone(), delta.thread_id.clone());
                let entry = self.drafts.entry(key).or_insert_with(|| DraftEntry {
                    execution_id: effective_exec,
                    draft: Draft {
                        agent_id: delta.conversation_id.clone(),
                        thread_id: delta.thread_id.clone(),
                        message_id: delta.message_id.clone(),
                        text: String::new(),
                    },
                });
                if entry.draft.message_id != delta.message_id
                    || (effective_exec.is_some() && entry.execution_id != effective_exec)
                {
                    entry.execution_id = effective_exec;
                    entry.draft.message_id = delta.message_id.clone();
                    entry.draft.text.clear();
                }
                entry.draft.text.push_str(&delta.delta);
            }
            RuntimeEvent::AgentStatus(status)
                if matches!(status.state, AgentState::Idle | AgentState::Error) =>
            {
                if let Some(agent_id) = status.agent_id.clone() {
                    self.drafts.remove(&(agent_id, status.thread_id.clone()));
                }
            }
            RuntimeEvent::TurnCompleted(completed) => {
                self.drafts.retain(|(_, thread), _| {
                    thread.as_deref() != Some(completed.thread_id.as_str())
                });
            }
            RuntimeEvent::MessageDelta(_)
            | RuntimeEvent::AgentStatus(_)
            | RuntimeEvent::ToolStart(_)
            | RuntimeEvent::ToolEnd(_)
            | RuntimeEvent::ToolRefused(_)
            | RuntimeEvent::ThreadUpdated(_)
            | RuntimeEvent::ThreadDeleted(_)
            | RuntimeEvent::DmSent(_)
            | RuntimeEvent::TurnAccepted(_)
            | RuntimeEvent::PresenceChanged(_)
            | RuntimeEvent::UserMessage(_)
            | RuntimeEvent::UserMessageRemoved(_)
            | RuntimeEvent::EventsResyncRequired(_)
            | RuntimeEvent::RoutineUpdated(_)
            | RuntimeEvent::VaultUpdated(_)
            | RuntimeEvent::TerminalUpdated(_)
            | RuntimeEvent::PermissionsUpdated(_) => {}
        }
    }
}

/// Live presence and drafts for every agent seen on the bus.
#[derive(Debug)]
pub struct PresenceRegistry {
    state: Mutex<RegistryState>,
    next_execution_id: AtomicU64,
}

impl Default for PresenceRegistry {
    fn default() -> Self {
        Self {
            state: Mutex::new(RegistryState::default()),
            next_execution_id: AtomicU64::new(1),
        }
    }
}

impl PresenceRegistry {
    /// Allocate a new active execution token for `(agent_id, thread_id)`, superseding any prior
    /// execution on that agent and clearing any leftover draft on `(agent_id, thread_id)`.
    pub fn allocate_execution(&self, agent_id: &str, thread_id: Option<&str>) -> u64 {
        let exec_id = self.next_execution_id.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let prev_exec = state
            .active_executions
            .insert(agent_id.to_string(), exec_id);
        state
            .drafts
            .remove(&(agent_id.to_string(), thread_id.map(str::to_string)));
        if let Some(prev) = prev_exec {
            state
                .drafts
                .retain(|_, entry| entry.execution_id != Some(prev));
        }
        exec_id
    }

    /// Release an execution scope on drop: clear any lingering draft owned by `exec_id`, and if
    /// `exec_id` is still the active execution for `agent_id` with a non-terminal presence,
    /// transition the agent back to [`Presence::Idle`].
    pub fn release_execution(
        &self,
        exec_id: u64,
        agent_id: &str,
        thread_id: Option<&str>,
    ) -> Option<PresenceChanged> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .drafts
            .retain(|_, entry| entry.execution_id != Some(exec_id));
        if state.active_executions.get(agent_id) != Some(&exec_id) {
            return None;
        }
        state.active_executions.remove(agent_id);
        state
            .drafts
            .remove(&(agent_id.to_string(), thread_id.map(str::to_string)));
        let prev = state.agents.get(agent_id).cloned().unwrap_or_default();
        if matches!(
            prev.presence,
            Presence::Idle | Presence::Error | Presence::AwaitingApproval
        ) {
            return None;
        }
        let next = state
            .fallback_awaiting_approval(agent_id)
            .unwrap_or_else(|| AgentPresence {
                presence: Presence::Idle,
                thread_id: thread_id.map(str::to_string).or(prev.thread_id),
                tool_name: None,
            });
        state.agents.insert(agent_id.to_string(), next.clone());
        Some(PresenceChanged {
            agent_id: agent_id.to_string(),
            thread_id: next.thread_id,
            presence: next.presence,
            tool_name: None,
        })
    }

    /// Seed [`Presence::AwaitingApproval`] on startup for persisted pending tool approvals.
    pub fn seed_awaiting_approval(&self, agent_id: &str, thread_id: Option<&str>) {
        self.seed_awaiting_approval_with_id(agent_id, thread_id, None);
    }

    /// Seed [`Presence::AwaitingApproval`] on startup with its durable `approval_id`.
    pub fn seed_awaiting_approval_with_id(
        &self,
        agent_id: &str,
        thread_id: Option<&str>,
        approval_id: Option<&str>,
    ) {
        let trimmed = agent_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.record_pending_approval(trimmed, approval_id, thread_id);
        state.agents.insert(
            trimmed.to_string(),
            AgentPresence {
                presence: Presence::AwaitingApproval,
                thread_id: thread_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                tool_name: None,
            },
        );
    }

    /// Apply one event inside an optional execution scope. Returns `None` when `exec_id` belongs
    /// to a stale (superseded) execution; otherwise returns `Some(transition)`.
    pub(crate) fn observe_in_execution(
        &self,
        exec_id: Option<u64>,
        event: &RuntimeEvent,
    ) -> Option<Option<PresenceChanged>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((agent_id, _)) = event.agent_scope() {
            if state.is_stale_execution(agent_id, exec_id) {
                return None;
            }
        } else if exec_id.is_some() {
            return None;
        }
        state.track_draft(exec_id, event);
        if let RuntimeEvent::ThreadDeleted(deleted) = event {
            state.pending_approvals.retain(|_, entries| {
                entries.retain(|(_, tid)| tid.as_deref() != Some(deleted.id.as_str()));
                !entries.is_empty()
            });
            let affected_ids: Vec<String> = state
                .agents
                .iter()
                .filter_map(|(aid, entry)| {
                    (entry.presence == Presence::AwaitingApproval
                        && entry.thread_id.as_deref() == Some(deleted.id.as_str()))
                    .then_some(aid.clone())
                })
                .collect();
            let mut first_changed: Option<PresenceChanged> = None;
            for agent_id in affected_ids {
                let fallback = state.fallback_awaiting_approval(&agent_id);
                if let Some(entry) = state.agents.get_mut(&agent_id) {
                    if let Some(awaiting) = fallback {
                        *entry = awaiting;
                    } else {
                        entry.presence = Presence::Idle;
                        entry.tool_name = None;
                    }
                    if first_changed.is_none() {
                        first_changed = Some(PresenceChanged {
                            agent_id,
                            thread_id: entry.thread_id.clone(),
                            presence: entry.presence,
                            tool_name: entry.tool_name.clone(),
                        });
                    }
                }
            }
            return Some(first_changed);
        }
        if let RuntimeEvent::PermissionsUpdated(perm) = event {
            let Some(agent_id) = perm
                .scope
                .trim()
                .strip_prefix("agent:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return Some(None);
            };
            match perm.status {
                PermissionsEventStatus::ApprovalRequested => {
                    state.record_pending_approval(
                        &agent_id,
                        perm.approval_id.as_deref(),
                        perm.thread_id.as_deref(),
                    );
                }
                PermissionsEventStatus::ApprovalApproved
                | PermissionsEventStatus::ApprovalEdited
                | PermissionsEventStatus::ApprovalRejected
                | PermissionsEventStatus::ApprovalSuperseded => {
                    state.remove_pending_approval(
                        &agent_id,
                        perm.approval_id.as_deref(),
                        perm.thread_id.as_deref(),
                    );
                }
                PermissionsEventStatus::RuleSaved
                | PermissionsEventStatus::RuleDeleted
                | PermissionsEventStatus::WorkspaceEditReverted => {}
            }
            let prev = state.agents.get(&agent_id).cloned().unwrap_or_default();
            let Some((agent_id, mut next)) = reduce_permissions_event(&prev, perm) else {
                return Some(None);
            };
            if next.presence == Presence::Idle
                && let Some(awaiting) = state.fallback_awaiting_approval(&agent_id)
            {
                next = awaiting;
            }
            if next == prev && state.agents.contains_key(&agent_id) {
                return Some(None);
            }
            state.agents.insert(agent_id.clone(), next.clone());
            return Some(Some(PresenceChanged {
                agent_id,
                thread_id: next.thread_id,
                presence: next.presence,
                tool_name: next.tool_name,
            }));
        }
        let Some((agent_id, _)) = event.agent_scope() else {
            return Some(None);
        };
        let agent_id = agent_id.to_string();
        let prev = state.agents.get(&agent_id).cloned().unwrap_or_default();
        let Some(mut next) = reduce(&prev, event) else {
            return Some(None);
        };
        if next.presence == Presence::Idle
            && let Some(awaiting) = state.fallback_awaiting_approval(&agent_id)
        {
            next = awaiting;
        }
        if next == prev && state.agents.contains_key(&agent_id) {
            return Some(None);
        }
        state.agents.insert(agent_id.clone(), next.clone());
        Some(Some(PresenceChanged {
            agent_id,
            thread_id: next.thread_id,
            presence: next.presence,
            tool_name: next.tool_name,
        }))
    }

    /// Apply one bus event; returns the transition to publish, if presence actually changed.
    pub fn observe(&self, event: &RuntimeEvent) -> Option<PresenceChanged> {
        self.observe_in_execution(None, event).flatten()
    }

    pub fn snapshot(&self) -> PresenceSnapshot {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        PresenceSnapshot {
            agents: state.agents.clone(),
            drafts: state
                .drafts
                .values()
                .map(|entry| entry.draft.clone())
                .collect(),
        }
    }
}

/// RAII execution scope for one agent turn, group wake, or dream run.
///
/// While alive, events published through [`Self::publish`] are attributed to `execution_id`.
/// When dropped (including on cancellation, early return, or panic), any lingering draft for this
/// execution is cleared and any active non-terminal presence owned by this execution is restored
/// to [`Presence::Idle`].
///
/// The scope also marks its agent busy in the bus' [`crate::agent_activity::AgentActivity`] for its
/// whole lifetime, so a background dream can never start (and publish `Dreaming` / `Idle`) while
/// visible work of that agent is still running, even when the work outlives its turn (e.g. an
/// operator-approved tool resumed after the turn parked on its approval card).
pub struct ExecutionPresenceScope {
    execution_id: u64,
    agent_id: String,
    thread_id: Option<String>,
    bus: RuntimeEventBus,
    /// Dropped after [`Drop::drop`] released presence, so the agent turns idle last.
    _activity: TurnActivityGuard,
}

impl ExecutionPresenceScope {
    pub(crate) fn new(bus: RuntimeEventBus, agent_id: &str, thread_id: Option<&str>) -> Self {
        let activity = bus.agent_activity().begin_turn([agent_id]);
        let execution_id = bus
            .presence_registry()
            .allocate_execution(agent_id, thread_id);
        Self {
            execution_id,
            agent_id: agent_id.to_string(),
            thread_id: thread_id.map(str::to_string),
            bus,
            _activity: activity,
        }
    }

    pub fn execution_id(&self) -> u64 {
        self.execution_id
    }

    /// Publish an event bound to this execution scope. Stale scopes are ignored.
    pub fn publish(&self, event: RuntimeEvent) {
        self.bus
            .publish_in_execution(Some(self.execution_id), None, event);
    }
}

impl Drop for ExecutionPresenceScope {
    fn drop(&mut self) {
        self.bus
            .finish_execution(self.execution_id, &self.agent_id, self.thread_id.as_deref());
    }
}

/// Enable synchronous `presence.changed` broadcasting on the state's bus.
///
/// [`PresenceRegistry`] is always updated synchronously when events are published on
/// [`RuntimeEventBus`]; calling [`spawn_presence_registry`] enables broadcasting the resulting
/// `presence.changed` transitions on the bus and returns a background handle for API compatibility.
pub fn spawn_presence_registry(state: &RuntimeApiState) -> JoinHandle<()> {
    state.event_bus().enable_presence_broadcast();
    tokio::spawn(async {})
}

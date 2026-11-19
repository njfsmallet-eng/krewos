//! Transport-independent application commands shared by HTTP, forms and scheduled work.

use crate::{
    RuntimeApiState,
    store::{
        Agent, AgentProfilePatch, NewAgentProfile, StoreError, Thread, prepare_agent_display_name,
    },
};
use krewos_domain::persona::PersonaTraits;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub persona: Option<PersonaTraits>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PatchAgent {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub persona: Option<PersonaTraits>,
}

#[derive(Debug, Error)]
pub(crate) enum AgentServiceError {
    #[error("invalid agent name: {detail}")]
    InvalidName { detail: String },
    #[error(transparent)]
    Store(#[from] StoreError),
}

pub(crate) async fn create_agent(
    state: &RuntimeApiState,
    command: CreateAgent,
) -> Result<Agent, AgentServiceError> {
    let display_name = prepare_agent_display_name(&command.name).map_err(|error| match error {
        StoreError::BadRequest { detail } => AgentServiceError::InvalidName { detail },
        error => AgentServiceError::Store(error),
    })?;
    let profile = NewAgentProfile {
        title: command.title.unwrap_or_default(),
        description: command.description.unwrap_or_default(),
        traits: command.persona,
    };
    let agent = state
        .call_store(move |store| store.create_agent_with_profile(&display_name, profile))
        .await?;
    if let Err(err) = state
        .ensure_agent_workspace_dir(&agent.id, Some(agent.sandbox_uid))
        .await
    {
        tracing::warn!(
            agent_id = %agent.id,
            error = %err,
            "agent.workspace_dir_provision_failed"
        );
    }
    Ok(agent)
}

pub(crate) async fn patch_agent(
    state: &RuntimeApiState,
    agent_id: String,
    command: PatchAgent,
) -> Result<Agent, StoreError> {
    let patch = AgentProfilePatch {
        title: command.title,
        description: command.description,
        traits: command.persona,
    };
    state
        .call_store(move |store| store.update_agent_profile(&agent_id, patch))
        .await
}

#[cfg(test)]
pub(crate) async fn create_group(
    state: &RuntimeApiState,
    members: Vec<String>,
) -> Result<(Thread, Vec<String>), StoreError> {
    create_group_with_title(state, None, members).await
}

pub(crate) async fn create_group_with_title(
    state: &RuntimeApiState,
    title: Option<String>,
    members: Vec<String>,
) -> Result<(Thread, Vec<String>), StoreError> {
    let raw_title = title.unwrap_or_default();
    state
        .call_store(move |store| store.create_group_thread_with_title(&members, &raw_title))
        .await
}

pub(crate) async fn update_group(
    state: &RuntimeApiState,
    thread_id: String,
    title: Option<String>,
    members: Vec<String>,
) -> Result<(Thread, Vec<String>), StoreError> {
    let stored_title = match title.as_deref() {
        Some(raw) => Some(
            crate::turns::normalize_stored_thread_title_override(raw).map_err(|detail| {
                StoreError::BadRequest {
                    detail: detail.into(),
                }
            })?,
        ),
        None => None,
    };
    let now_ms = crate::clock::unix_millis(state.clock().now());
    let (thread, updated_members, superseded_events, outbox) = state
        .call_store(move |store| {
            let (thread, updated_members, _display_title, outbox) = store
                .update_group_thread_with_outbox(
                    &thread_id,
                    stored_title.as_deref(),
                    Some(&members),
                    crate::turns::thread_list_display_title,
                )?;
            let superseded_events = store.supersede_pending_approvals_for_excluded_members(
                &thread.id,
                &updated_members,
                now_ms,
            )?;
            Ok((thread, updated_members, superseded_events, outbox))
        })
        .await?;
    for ev in superseded_events {
        state.event_bus().publish_with_seq(ev.seq, ev.event);
    }
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    Ok((thread, updated_members))
}

pub(crate) enum TurnSubmission {
    Queued {
        turn_id: String,
        thread_id: String,
        user_message_id: String,
        queue_position: u32,
    },
    Executed(crate::turns::TurnIngressSuccess),
}

#[derive(Debug, Error)]
pub(crate) enum TurnSubmissionError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("a turn is already running")]
    InProgress,
    #[error("idempotency key reused with a different request payload")]
    IdempotencyConflict,
    #[error("turn is not in an interrupted or failed state")]
    NotRetryable,
    #[error("too many attachments")]
    TooManyAttachments,
    #[error("attachment bytes exceed the turn limit")]
    AttachmentsTooLarge,
    #[error("the group thread queue is full")]
    QueueFull,
    #[error("every turn slot is in use")]
    RuntimeBusy,
    #[error("runtime is shutting down")]
    ShuttingDown,
}

/// One command path for JSON requests and no-JS forms.
pub(crate) async fn submit_turn(
    state: &RuntimeApiState,
    command: crate::turns::PostTurnBody,
) -> Result<TurnSubmission, TurnSubmissionError> {
    submit_turn_with_idempotency(state, command, None).await
}

pub(crate) async fn submit_turn_with_idempotency(
    state: &RuntimeApiState,
    command: crate::turns::PostTurnBody,
    idempotency_key: Option<String>,
) -> Result<TurnSubmission, TurnSubmissionError> {
    if state.is_shutting_down() {
        return Err(TurnSubmissionError::ShuttingDown);
    }
    let state = state.clone();
    tokio::spawn(async move {
        crate::turns::submit_turn_command_with_idempotency(&state, command, idempotency_key).await
    })
    .await
    .map_err(|_| StoreError::Internal {
        detail: "turn submission task failed".into(),
    })?
}

/// Explicit retry command for an interrupted or failed (`upstream_*`) turn.
pub(crate) async fn retry_turn(
    state: &RuntimeApiState,
    turn_id_or_user_message_id: String,
) -> Result<TurnSubmission, TurnSubmissionError> {
    if state.is_shutting_down() {
        return Err(TurnSubmissionError::ShuttingDown);
    }
    let state = state.clone();
    tokio::spawn(async move {
        crate::turns::retry_turn_command(&state, turn_id_or_user_message_id).await
    })
    .await
    .map_err(|_| StoreError::Internal {
        detail: "turn retry task failed".into(),
    })?
}

/// Explicit stop command for an active (or queued) turn on a DM or group thread.
pub(crate) async fn stop_turn(
    state: &RuntimeApiState,
    command: crate::turns::PostTurnStopBody,
) -> Result<crate::turns::TurnStopOutcome, TurnSubmissionError> {
    if state.is_shutting_down() {
        return Err(TurnSubmissionError::ShuttingDown);
    }
    let state = state.clone();
    tokio::spawn(async move { crate::turns::stop_turn_command(&state, command).await })
        .await
        .map_err(|_| StoreError::Internal {
            detail: "turn stop task failed".into(),
        })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeApiState, RuntimeEventBus, store::SqliteStore};

    fn fixture() -> (tempfile::TempDir, RuntimeApiState) {
        let dir = tempfile::tempdir().expect("fixture");
        let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
        store.migrate().expect("migrate");
        (
            dir,
            RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store),
        )
    }

    fn command(name: &str) -> CreateAgent {
        CreateAgent {
            name: name.into(),
            title: None,
            description: None,
            persona: None,
        }
    }

    #[tokio::test]
    async fn commands_create_profiles_and_groups_without_an_http_response_round_trip() {
        let (_dir, state) = fixture();
        let a = create_agent(&state, command(" Alpha "))
            .await
            .expect("alpha");
        let b = create_agent(&state, command("Beta")).await.expect("beta");
        assert_eq!(a.name, "Alpha");
        let (thread, members) = create_group(&state, vec![a.id.clone(), b.id])
            .await
            .expect("group");
        assert_eq!(thread.kind, crate::store::ThreadKind::Group);
        assert_eq!(members.len(), 2);
        let changed = patch_agent(
            &state,
            a.id,
            PatchAgent {
                title: Some("Reviewer".into()),
                ..Default::default()
            },
        )
        .await
        .expect("patch");
        assert_eq!(changed.title, "Reviewer");
        assert_eq!(changed.name, "Alpha");
    }

    #[tokio::test]
    async fn invalid_commands_fail_without_creating_agents_or_groups() {
        let (_dir, state) = fixture();
        assert!(matches!(
            create_agent(&state, command("  ")).await,
            Err(AgentServiceError::InvalidName { .. })
        ));
        assert!(create_group(&state, vec!["unknown".into()]).await.is_err());
        assert!(
            state
                .call_store(|store| store.list_agents())
                .await
                .expect("agents")
                .is_empty()
        );
    }
}

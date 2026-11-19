//! Integration tests for the public event JSON contract.
//!
//! Workflow: add a failing (or `#[ignore]` + `todo!()`) test with a fixture → implement serde
//! shape → green → refactor.

#[path = "round_trips/support.rs"]
mod support;

#[path = "round_trips/message_delta.rs"]
mod message_delta;

#[path = "round_trips/tool_start.rs"]
mod tool_start;

#[path = "round_trips/tool_end.rs"]
mod tool_end;

#[path = "round_trips/tool_refused.rs"]
mod tool_refused;

#[path = "round_trips/agent_status.rs"]
mod agent_status;

#[path = "round_trips/thread_updated.rs"]
mod thread_updated;

#[path = "round_trips/thread_deleted.rs"]
mod thread_deleted;

#[path = "round_trips/dm_sent.rs"]
mod dm_sent;

#[path = "round_trips/turn_lifecycle.rs"]
mod turn_lifecycle;

#[path = "round_trips/agent_scope.rs"]
mod agent_scope;

#[path = "round_trips/user_message.rs"]
mod user_message;

#[path = "round_trips/events_resync.rs"]
mod events_resync;

#[path = "round_trips/routine_updated.rs"]
mod routine_updated;

#[path = "round_trips/vault_updated.rs"]
mod vault_updated;

#[path = "round_trips/terminal_updated.rs"]
mod terminal_updated;

#[path = "round_trips/permissions_updated.rs"]
mod permissions_updated;

#[path = "round_trips/hardening_and_negatives.rs"]
mod hardening_and_negatives;

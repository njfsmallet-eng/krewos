//! Consolidated integration test suite for `krewos-runtime`.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_TEMP_ROOT: OnceLock<PathBuf> = OnceLock::new();
static TEST_TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
extern "C" fn cleanup_test_temp_root() {
    if let Some(root) = TEST_TEMP_ROOT.get() {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// Returns a guaranteed-unique temporary directory under a per-process root that is
/// automatically removed when the test binary exits.
pub fn test_temp_dir() -> PathBuf {
    let root = TEST_TEMP_ROOT.get_or_init(|| {
        let sys_tmp = std::env::temp_dir();
        if let Ok(entries) = std::fs::read_dir(&sys_tmp) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.starts_with("krewos-")
                {
                    let _ = std::fs::remove_dir_all(entry.path());
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let dir = sys_tmp.join(format!("krewos-t-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(unix)]
        unsafe {
            unsafe extern "C" {
                fn atexit(cb: extern "C" fn()) -> std::ffi::c_int;
            }
            let _ = atexit(cleanup_test_temp_root);
        }
        dir
    });
    let seq = TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let sub = root.join(seq.to_string());
    let _ = std::fs::create_dir_all(&sub);
    sub
}

#[path = "support/images.rs"]
pub mod images;
#[path = "support/rmcp_http_fixture.rs"]
pub mod rmcp_http_fixture;
#[path = "support/trace_capture.rs"]
pub mod trace_capture;

#[path = "integration/admission_limits.rs"]
mod admission_limits;
#[path = "integration/agent_identity_canal_soft_contract.rs"]
mod agent_identity_canal_soft_contract;
#[path = "integration/agent_loop_byok_one_turn.rs"]
mod agent_loop_byok_one_turn;
#[path = "integration/agent_loop_sse_tool_end_cap.rs"]
mod agent_loop_sse_tool_end_cap;
#[path = "integration/agent_loop_tool_events.rs"]
mod agent_loop_tool_events;
#[path = "integration/agent_loop_tool_gateway_one_turn.rs"]
mod agent_loop_tool_gateway_one_turn;
#[path = "integration/agent_name_case_insensitive.rs"]
mod agent_name_case_insensitive;
#[path = "integration/agent_name_unicode_normalization.rs"]
mod agent_name_unicode_normalization;
#[path = "integration/agent_peer_pm_soft_contract.rs"]
mod agent_peer_pm_soft_contract;
#[path = "integration/agent_silence_soft_contract.rs"]
mod agent_silence_soft_contract;
#[path = "integration/agent_tool_loop_cap.rs"]
mod agent_tool_loop_cap;
#[path = "integration/agent_tool_time_budget.rs"]
mod agent_tool_time_budget;
#[path = "integration/agent_tool_time_budget_trace.rs"]
mod agent_tool_time_budget_trace;
#[path = "integration/agent_tools_with_shared_mcp.rs"]
mod agent_tools_with_shared_mcp;
#[path = "integration/api_agent_persona.rs"]
mod api_agent_persona;
#[path = "integration/api_error_response_bodies.rs"]
mod api_error_response_bodies;
#[path = "integration/approval_context_and_tool_ledger.rs"]
mod approval_context_and_tool_ledger;
#[path = "integration/attachments_api.rs"]
mod attachments_api;
#[path = "integration/attachments_provider.rs"]
mod attachments_provider;
#[path = "integration/attachments_store_atomic.rs"]
mod attachments_store_atomic;
#[path = "integration/attachments_turn_in_progress.rs"]
mod attachments_turn_in_progress;
#[path = "integration/attachments_turns.rs"]
mod attachments_turns;
#[path = "integration/authentication.rs"]
mod authentication;
#[path = "integration/brave_api_version.rs"]
mod brave_api_version;
#[path = "integration/browser_per_agent_tabs.rs"]
mod browser_per_agent_tabs;
#[path = "integration/canal_multi_round_soft_contract.rs"]
mod canal_multi_round_soft_contract;
#[path = "integration/canal_soft_contract.rs"]
mod canal_soft_contract;
#[path = "integration/crossfire_communication_stress.rs"]
mod crossfire_communication_stress;
#[path = "integration/dm_system_continuation_queue.rs"]
mod dm_system_continuation_queue;
#[path = "integration/dm_thread_turn_lock_race.rs"]
mod dm_thread_turn_lock_race;
#[path = "integration/dream_idle_gating.rs"]
mod dream_idle_gating;
#[path = "integration/dream_jobs_durable.rs"]
mod dream_jobs_durable;
#[path = "integration/dream_ledger.rs"]
mod dream_ledger;
#[path = "integration/dream_presence_events.rs"]
mod dream_presence_events;
#[path = "integration/dream_worker_busy_defer.rs"]
mod dream_worker_busy_defer;
#[path = "integration/durable_turns_recovery_and_retry.rs"]
mod durable_turns_recovery_and_retry;
#[path = "integration/favicon_route.rs"]
mod favicon_route;
#[path = "integration/get_api_agent_messages.rs"]
mod get_api_agent_messages;
#[path = "integration/get_api_agent_threads.rs"]
mod get_api_agent_threads;
#[path = "integration/get_api_thread_messages.rs"]
mod get_api_thread_messages;
#[path = "integration/group_prompt_shape.rs"]
mod group_prompt_shape;
#[path = "integration/group_roster_soft_contract.rs"]
mod group_roster_soft_contract;
#[path = "integration/group_silence_soft_contract.rs"]
mod group_silence_soft_contract;
#[path = "integration/group_threads_contract.rs"]
mod group_threads_contract;
#[path = "integration/group_turn_orchestrator.rs"]
mod group_turn_orchestrator;
#[path = "integration/group_turn_outcome_http_contract.rs"]
mod group_turn_outcome_http_contract;
#[path = "integration/group_unknown_mention_trace.rs"]
mod group_unknown_mention_trace;
#[path = "integration/infinite_thread_harness.rs"]
mod infinite_thread_harness;
#[path = "integration/llm_env_config.rs"]
mod llm_env_config;
#[path = "integration/llm_live_byok_turn.rs"]
mod llm_live_byok_turn;
#[path = "integration/llm_retry_hardening.rs"]
mod llm_retry_hardening;
#[path = "integration/lsp_bridge.rs"]
mod lsp_bridge;
#[path = "integration/mcp_grants_gateway.rs"]
mod mcp_grants_gateway;
#[path = "integration/mcp_proxy_env.rs"]
mod mcp_proxy_env;
#[path = "integration/mcp_sandbox.rs"]
mod mcp_sandbox;
#[path = "integration/mcp_soft_bar.rs"]
mod mcp_soft_bar;
#[path = "integration/mcp_stdio_restart_run_one_turn.rs"]
mod mcp_stdio_restart_run_one_turn;
#[path = "integration/mcp_transport_client.rs"]
mod mcp_transport_client;
#[path = "integration/memory_ledger_store.rs"]
mod memory_ledger_store;
#[path = "integration/memory_scoped_views.rs"]
mod memory_scoped_views;
#[path = "integration/openai_compat_automatic_memory.rs"]
mod openai_compat_automatic_memory;
#[path = "integration/openai_compat_byok_turn.rs"]
mod openai_compat_byok_turn;
#[path = "integration/openai_compat_gemini_wire.rs"]
mod openai_compat_gemini_wire;
#[path = "integration/openai_compat_responses_wire.rs"]
mod openai_compat_responses_wire;
#[path = "integration/openai_compat_true_streaming.rs"]
mod openai_compat_true_streaming;
#[path = "integration/peer_inbox_compile_lane.rs"]
mod peer_inbox_compile_lane;
#[path = "integration/peer_sent_this_turn.rs"]
mod peer_sent_this_turn;
#[path = "integration/permissions_integration.rs"]
mod permissions_integration;
#[path = "integration/post_api_agents.rs"]
mod post_api_agents;
#[path = "integration/post_api_threads_mutate.rs"]
mod post_api_threads_mutate;
#[path = "integration/post_api_turns_assistant_message_id.rs"]
mod post_api_turns_assistant_message_id;
#[path = "integration/post_api_turns_ingress.rs"]
mod post_api_turns_ingress;
#[path = "integration/post_api_turns_ingress_store.rs"]
mod post_api_turns_ingress_store;
#[path = "integration/post_api_turns_mcp_stdio.rs"]
mod post_api_turns_mcp_stdio;
#[path = "integration/post_api_turns_skill_inject.rs"]
mod post_api_turns_skill_inject;
#[path = "integration/presence_outbox_and_resync.rs"]
mod presence_outbox_and_resync;
#[path = "integration/presence_registry.rs"]
mod presence_registry;
#[path = "integration/production_app_router_sqlite_smoke.rs"]
mod production_app_router_sqlite_smoke;
#[path = "integration/production_llm_ingress_wire.rs"]
mod production_llm_ingress_wire;
#[path = "integration/production_runtime_api_state.rs"]
mod production_runtime_api_state;
#[path = "integration/room_vs_dm_soft_contract.rs"]
mod room_vs_dm_soft_contract;
#[path = "integration/routines_api_and_worker.rs"]
mod routines_api_and_worker;
#[path = "integration/server_settings_data_dir.rs"]
mod server_settings_data_dir;
#[path = "integration/shared_tool_policy.rs"]
mod shared_tool_policy;
#[path = "integration/shared_turn_budget.rs"]
mod shared_turn_budget;
#[path = "integration/shell_exec_sandbox.rs"]
mod shell_exec_sandbox;
#[path = "integration/shell_progressive_home_html.rs"]
mod shell_progressive_home_html;
#[path = "integration/sqlite_agents_threads_messages.rs"]
mod sqlite_agents_threads_messages;
#[path = "integration/sqlite_service_http.rs"]
mod sqlite_service_http;
#[path = "integration/sse_event_stream.rs"]
mod sse_event_stream;
#[path = "integration/stay_silent_group_canal.rs"]
mod stay_silent_group_canal;
#[path = "integration/store_agent_persona.rs"]
mod store_agent_persona;
#[path = "integration/supervision_shutdown_and_readiness.rs"]
mod supervision_shutdown_and_readiness;
#[path = "integration/terminal_console_and_tool.rs"]
mod terminal_console_and_tool;
#[path = "integration/text_font_route.rs"]
mod text_font_route;
#[path = "integration/thread_context_compaction.rs"]
mod thread_context_compaction;
#[path = "integration/thread_context_dream.rs"]
mod thread_context_dream;
#[path = "integration/thread_context_memory.rs"]
mod thread_context_memory;
#[path = "integration/thread_context_transcript.rs"]
mod thread_context_transcript;
#[path = "integration/thread_turn_queue.rs"]
mod thread_turn_queue;
#[path = "integration/three_vendor_route.rs"]
mod three_vendor_route;
#[path = "integration/tool_audit_durable.rs"]
mod tool_audit_durable;
#[path = "integration/tool_loop_context_rebuild.rs"]
mod tool_loop_context_rebuild;
#[path = "integration/turn_end_upstream_detail.rs"]
mod turn_end_upstream_detail;
#[path = "integration/turn_outcome_http_contract.rs"]
mod turn_outcome_http_contract;
#[path = "integration/turn_stop_e2e.rs"]
mod turn_stop_e2e;
#[path = "integration/turn_trace_ingress.rs"]
mod turn_trace_ingress;
#[path = "integration/ui_forms_and_fragments.rs"]
mod ui_forms_and_fragments;
#[path = "integration/ui_without_js.rs"]
mod ui_without_js;
#[path = "integration/vault_integration.rs"]
mod vault_integration;
#[path = "integration/workspace_agents_md_turn.rs"]
mod workspace_agents_md_turn;
#[path = "integration/workspace_explorer.rs"]
mod workspace_explorer;
#[path = "integration/workspace_tools_turn.rs"]
mod workspace_tools_turn;
#[path = "integration/xterm_vendor_route.rs"]
mod xterm_vendor_route;

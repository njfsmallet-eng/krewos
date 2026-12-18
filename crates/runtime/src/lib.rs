//! KrewOS Axum runtime: agent loop, tool bus, SSE (stubs + TDD targets).
#![recursion_limit = "256"]

mod agent_activity;
mod agent_dm;
mod agent_identity;
pub mod agent_loop;
mod agent_memory;
mod agent_memory_dream;
mod agent_messages;
mod agent_peer_pm;
mod agent_silence;
mod agents;
mod agents_threads;
mod api_http_errors;
mod api_state;
mod application_services;
mod attachment_image;
pub mod attachments;
pub mod auth;
pub mod browser_mcp_bridge;
pub mod browser_stream;
pub mod browser_tabs;
pub mod clock;
mod compile_turn_messages;
pub mod container_supervisor;
pub mod dream_jobs;
mod dream_ops;
mod dream_sources;
mod dream_worker;
mod gateway;
mod group_canal_multi_round;
mod group_mentions;
mod group_turn_orchestrator;
#[cfg(any(test, feature = "test-seams"))]
pub mod group_turn_post_helpers;
pub mod health;
pub mod ids;
pub mod lsp;
pub mod mcp_config;
pub mod mcp_sandbox;
mod mcp_tool_adapter;
pub mod mcp_transport;
pub mod memory_ledger;
pub mod openai_compat;
mod peer_inbox_compaction;
pub mod permissions;
pub mod presence_registry;
pub mod routine_worker;
pub mod routines;
mod server_settings;
pub mod shell_bootstrap;
pub mod shell_exec;
pub mod skills;
mod sse;
pub mod store;
pub mod store_service;
pub mod supervision;
pub mod terminal;
#[cfg(feature = "test-seams")]
pub mod test_seams;
mod thread_compaction;
pub mod thread_history_tool;
mod thread_messages;
mod thread_turn_queue;
mod threads_create;
mod threads_mutate;
pub mod tool_archive_tool;
mod tool_bus;
mod tool_call_bus;
pub mod tool_context_ledger;
pub mod tool_policy;
mod turn_limits;
pub mod turn_trace;
mod turns;
pub mod ui_routes;
pub mod vault;
pub mod working_plan;
pub mod workspace;
mod workspace_agents_md;
pub mod workspace_edit;
pub mod workspace_tools;

pub use agent_activity::{
    AgentActivity, AgentIdleSubscription, DreamActivityGuard, TurnActivityGuard,
};
pub use agent_dm::{
    AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT, SEND_DM_TO_USER_AUDIT_TOKEN, SEND_DM_TO_USER_TOOL_NAME,
    SEND_DM_TO_USER_TOOL_SYSTEM_HINT, ingress_agent_tools_openai_wire, persist_send_dm_to_user,
    send_dm_message_from_arguments, send_dm_to_user_openai_tool_wire,
};
pub use agent_identity::{
    AGENT_IDENTITY_PROVIDER_BRAND_RULE, AGENT_IDENTITY_SYSTEM_PREFIX, AGENT_REPLY_STYLE_RULE,
    AgentIdentityProfile, GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX,
    GROUP_CANAL_USER_SPEAKER_LABEL, agent_identity_system_content,
    group_canal_speaking_member_identity_hint, sanitize_group_canal_assistant_reply,
};
#[cfg(feature = "test-seams")]
pub use agent_loop::BudgetSkippedToolTraceRecord;
pub use agent_loop::{
    ByokCredentials, MCP_SHARED_AUDIT_TOKEN, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest,
    OneTurnTestSeams, OneTurnToolGateway, SharedTurnBudget, StubByokProvider,
    TOOL_CALL_BUDGET_EXHAUSTED_TOOL_RESULT, TOOL_LOOP_EXHAUSTED_SYSTEM_HINT,
    TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT, TOOL_TIME_BUDGET_EXHAUSTED_TOOL_RESULT,
    provider_unauthorized_agent_status, run_one_turn, shared_mcp_tool_gateway,
};
pub use agent_memory::{
    AGENT_MEMORY_MAX_CHARS, AGENT_MEMORY_SYSTEM_PREFIX, agent_memory_file_path,
    agent_memory_system_content, load_agent_memory, write_agent_memory,
};
pub use agent_memory_dream::{
    DreamError, DreamPrompt, DreamReply, DreamRunOutcome, DreamRunReport, STUB_DREAM_MEMORY_PREFIX,
    build_dream_prompt, llm_dream_planner, run_dream_for_agent_with, stub_dream_reply,
};
pub use agent_peer_pm::{
    PEER_INBOX_SUMMARY_SYSTEM_PREFIX, PEER_PM_WAKE_ADDRESSING_HINT,
    PEER_SENT_THIS_TURN_SYSTEM_PREFIX, SEND_TO_AGENT_AUDIT_TOKEN, SEND_TO_AGENT_TOOL_NAME,
    SEND_TO_AGENT_TOOL_SYSTEM_HINT, peer_inbox_summary_system_content,
    send_to_agent_from_arguments, send_to_agent_openai_tool_wire,
    sent_peer_messages_system_content,
};
pub use agent_silence::{
    STAY_SILENT_AUDIT_TOKEN, STAY_SILENT_NOT_OFFERED_TOOL_RESULT, STAY_SILENT_TOOL_NAME,
    STAY_SILENT_TOOL_SYSTEM_HINT, stay_silent_openai_tool_wire, stay_silent_reason_from_arguments,
};
pub use agents::{
    OptimizeAgentProfileBody, OptimizeAgentProfileResponse, PatchAgentBody, PostAgentBody,
    fallback_optimized_profile,
};
pub use api_state::RuntimeApiState;
pub use compile_turn_messages::{
    COMPILED_MESSAGES_MAX_CHARS, CompileTranscriptOptions, CompileTurnInput, CurrentTurnInput,
    PRUNED_TOOL_RESULT_THRESHOLD_CHARS, PeerInboxCompileInput, RECENT_INTACT_TOOL_ROUNDS,
    THREAD_HISTORY_MAX_MESSAGES, THREAD_SUMMARY_SYSTEM_PREFIX, TOOL_LOOP_MESSAGES_MAX_CHARS,
    ToolLoopRound, TurnSystemHints, compact_tool_output_for_budget,
    compacted_tool_loop_rounds_chars, compile_turn, compile_turn_messages,
    compile_turn_messages_with_compaction, compile_would_exceed_soft_caps,
    peer_inbox_compile_block_chars, prune_digested_tool_output, rebuild_tool_loop_messages,
    rebuild_tool_loop_messages_with_archive_pruning, rebuild_tool_loop_messages_with_pinned_tail,
    thread_summary_system_content,
};
pub use dream_ops::{
    DREAM_FACT_MAX_CHARS, DREAM_OPS_TOOL_NAME, DreamParseError, DropReason, PromptAliases,
    ValidatedOps, parse_dream_ops, validate_ops,
};
pub use dream_sources::{
    DREAM_MESSAGE_MAX_CHARS, DREAM_PASS_MAX_CHARS, DREAM_SELF_SPEAKER_LABEL,
    DREAM_USER_SPEAKER_LABEL, DreamLine, DreamPass, DreamPassKind, DreamPlan, DreamSource,
    DreamSourceKind, list_unread_sources, plan_passes,
};
pub use dream_worker::{
    dream_worker_drain_once_blocking, enqueue_dream, enqueue_dream_for_agent,
    run_due_dream_jobs_blocking, spawn_dream_worker,
};
pub use group_mentions::GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT;
pub use health::{
    CapabilitiesReport, LimitsCapabilityReport, LlmCapabilityReport, ReadinessReport,
    ReadinessStatus, ShellExecCapabilityReport, WorkersReport, get_health, get_health_live,
    get_health_ready,
};
pub use mcp_config::{MCP_CONFIG_FILE_NAME, McpConfigError, ResolvedMcpServer, parse_mcp_config};
pub use openai_compat::{
    ChatCompletionMessage, LLM_DREAM_MAX_RETRIES, LLM_MAX_RETRIES_DEFAULT, LLM_MAX_RETRIES_MAX,
    LLM_OPTIMIZE_PROFILE_MAX_RETRIES, LlmTokenUsage, OpenAiCompatConfig, OpenAiCompatError,
    OpenAiCompatProvider, OpenAiCompatToolCall, OpenAiCompatTurnResult,
    PROVIDER_UNAUTHORIZED_DETAIL, PROVIDER_UPSTREAM_FAILED_DETAIL, ReasoningEffort, ToolOffer,
    UpstreamFailureKind, WireApi, tool_offer_allows_model_calls,
};
pub use peer_inbox_compaction::{
    PeerInboxCompactionContext, STUB_PEER_INBOX_SUMMARY_PREFIX, apply_peer_inbox_compaction,
    compact_peer_inbox_with, plan_peer_inbox_compaction, plan_peer_inbox_compaction_in_store,
    try_compact_peer_inbox_in_store,
};
pub use presence_registry::spawn_presence_registry;
pub use routine_worker::{
    MAX_CONCURRENT_ROUTINES, RoutineRuntime, run_due_routines_pass, spawn_routine_worker,
    trigger_routine_now, wait_for_running_routines_to_finish,
};
pub use routines::{
    CreateRoutineInput, CronSpec, MAX_ROUTINE_CONSECUTIVE_FAILURES, PatchRoutineBody,
    PostRoutineBody, ROUTINE_CREATE_TOOL_NAME, ROUTINE_DELETE_TOOL_NAME, ROUTINE_LIST_TOOL_NAME,
    ROUTINE_RUN_TOOL_NAME, ROUTINE_TOOL_AUDIT_TOKEN, ROUTINE_TOOLS_SYSTEM_HINT,
    ROUTINE_UPDATE_TOOL_NAME, RoutineFinishState, RoutineRow, RoutineRunRow, RoutineRunStatus,
    RoutineRunTrigger, RoutineScheduleKind, RoutineScheduleSpec, RoutineStatus, RoutineTargetKind,
    RoutineValidationError, UpdateRoutinePatch, build_routine_tool_handler,
    build_routine_tool_handler_for_turn, compute_finish_state, routine_tools_openai_wire,
};
pub use server_settings::{
    DEFAULT_LLM_MODEL, KREWOS_DATA_DIR_ENV, KREWOS_DREAM_MODEL_ENV,
    KREWOS_DREAM_REASONING_EFFORT_ENV, KREWOS_DREAM_WIRE_API_ENV, KREWOS_LLM_API_KEY_ENV,
    KREWOS_LLM_BASE_URL_ENV, KREWOS_LLM_MAX_RETRIES_ENV, KREWOS_LLM_MODEL_ENV,
    KREWOS_LLM_REASONING_EFFORT_ENV, KREWOS_LLM_WIRE_API_ENV, LLM_ENV_TEST_SERIAL, LlmEnvSettings,
    RuntimeSettings, app_data_dir_from_env, app_sqlite_path, data_dir_env_test_serial_guard,
    llm_api_key_from_env, llm_base_url_from_env, llm_base_url_valid, llm_env_test_serial_guard,
    llm_model_from_env, llm_settings_from_env, load_mcp_transport_client_from_path,
    mcp_config_path, open_app_sqlite_store, runtime_api_state_for_app_with_settings,
    runtime_api_state_from_settings, runtime_api_state_with_settings, shell_exec_config_from_env,
    startup_settings, turn_limits_from_env, validate_startup_config,
};
#[cfg(any(test, feature = "test-seams"))]
pub use server_settings::{ScopedDataDirEnv, scoped_data_dir_env_for_test};
pub use shell_bootstrap::ShellQuery;
pub use skills::{
    AVAILABLE_SKILLS_SYSTEM_PREFIX, DiscoveredSkill, MAX_SKILL_MD_BYTES, SKILL_NOT_FOUND_DETAIL,
    SkillResolveError, available_skills_system_hint, discover_agent_composer_skills,
    discover_agent_skill, discover_agent_skills, discover_circle_composer_skills,
    resolve_skill_for_agent_post_turn, resolve_skill_for_group_post_turn,
    skill_instructions_for_agent, skill_not_found_agent_status,
};
pub use sse::stream_events;
pub use store::ThreadCompactionState;
pub use store_service::{QueueCapacity, SqliteService};
pub use supervision::{
    DEFAULT_SHUTDOWN_DRAIN_TIMEOUT, InFlightWorkGuard, MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES,
    RuntimeLifecycle, ShutdownReport, SupervisedWorkerKind, WorkerHealthState,
    WorkerStatusSnapshot, wait_for_shutdown_signal,
};
pub use thread_compaction::{
    COMPACTION_TOOL_EXCERPT_MAX_CHARS, STUB_COMPACTION_SUMMARY_PREFIX,
    THREAD_COMPACTION_TAIL_MESSAGES, THREAD_SUMMARY_MAX_CHARS, apply_thread_compaction,
    compact_thread_with, plan_thread_compaction, plan_thread_compaction_in_store,
    plan_thread_compaction_with_budget, summarize_for_compaction,
    summarize_for_compaction_with_redactor, thread_would_exceed_soft_caps,
    try_compact_thread_in_store,
};
pub use thread_history_tool::{
    SEARCH_THREAD_HISTORY_TOOL_NAME, THREAD_HISTORY_AUDIT_TOKEN, THREAD_HISTORY_TOOL_SYSTEM_HINT,
    execute_search_thread_history_tool, search_thread_history_openai_tool_wire,
};
pub use tool_archive_tool::{
    READ_TOOL_ARCHIVE_TOOL_NAME, TOOL_ARCHIVE_AUDIT_TOKEN, TOOL_ARCHIVE_TOOL_SYSTEM_HINT,
    execute_read_tool_archive_tool, read_tool_archive_openai_tool_wire,
};
pub use tool_bus::RuntimeEventBus;
pub use tool_context_ledger::{
    APPROVED_TOOL_RESULT_MAX_CHARS, APPROVED_TOOL_STREAM_MAX_CHARS, MAX_TOOL_LEDGER_ENTRIES,
    TOOL_LEDGER_MAX_CHARS, VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX, build_tool_archive_entry,
    cap_head_tail_with_metadata, coalesce_active_system_continuations,
    format_bounded_approved_tool_result, render_verified_tool_ledger,
    summarize_tool_execution_for_audit,
};
pub use turns::{
    FORBIDDEN_INGRESS_TITLE_SUBSTRINGS, INGRESS_PARENT_MESSAGE_ID, INGRESS_THREAD_TITLE_MAX_LEN,
    PostTurnBody, PostTurnStopBody, TurnStopOutcome, ingress_thread_title_from_user_message,
    ingress_thread_title_red_safe, normalize_stored_thread_title_override,
    thread_list_display_title,
};
pub use turns::{TurnIngressResult, run_turn_ingress};
pub use working_plan::{
    PlanStep, PlanStepStatus, UPDATE_PLAN_TOOL_NAME, VERIFIED_FACTS_RENDER_MAX_CHARS,
    VERIFIED_FACTS_SECTION_HEADER, WORKING_PLAN_AUDIT_TOKEN, WORKING_PLAN_SYSTEM_HINT,
    WORKING_PLAN_SYSTEM_PREFIX, WorkingPlan, execute_working_plan_tool, format_verified_fact_badge,
    render_working_plan_and_facts_for_context, update_plan_openai_tool_wire,
};
pub use workspace_agents_md::{
    LoadedWorkspaceAgentsMd, WORKSPACE_AGENTS_MD_FILE_NAME, WORKSPACE_AGENTS_MD_MAX_CHARS,
    WORKSPACE_AGENTS_MD_MAX_READ_BYTES, WORKSPACE_AGENTS_MD_SYSTEM_PREFIX,
    WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE, load_workspace_agents_md,
    workspace_agents_md_system_content,
};

use axum::{
    Router,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, patch, post},
};
use krewos_web::{App, shell};
use leptos::config::LeptosOptions;
use leptos_axum::{LeptosRoutes, generate_route_list};

macro_rules! runtime_api_routes_with_prefix {
    ($router:expr, $prefix:literal) => {
        $router
            .route(concat!($prefix, "/health"), get(health::get_health))
            .route(
                concat!($prefix, "/health/live"),
                get(health::get_health_live),
            )
            .route(
                concat!($prefix, "/health/ready"),
                get(health::get_health_ready),
            )
            .route(concat!($prefix, "/events"), get(sse::stream_events))
            .route(concat!($prefix, "/skills"), get(skills::get_skills))
            .route(concat!($prefix, "/turns"), post(turns::post_turn))
            .route(concat!($prefix, "/turns/stop"), post(turns::post_turn_stop))
            .route(
                concat!($prefix, "/turns/:turn_id/retry"),
                post(turns::post_turn_retry),
            )
            .route(
                concat!($prefix, "/attachments"),
                // Innermost limit wins over the router-wide 2 MiB `DefaultBodyLimit`.
                post(attachments::post_attachment).layer(axum::extract::DefaultBodyLimit::max(
                    attachments::ATTACHMENT_ROUTE_BODY_LIMIT_BYTES,
                )),
            )
            .route(
                concat!($prefix, "/attachments/:attachment_id"),
                get(attachments::get_attachment).delete(attachments::delete_attachment),
            )
            .route(
                concat!($prefix, "/agents"),
                get(agents::list_agents).post(agents::post_agent),
            )
            .route(
                concat!($prefix, "/agents/optimize-profile"),
                post(agents::optimize_agent_profile),
            )
            .route(
                concat!($prefix, "/agents/:agent_id"),
                patch(agents::patch_agent).delete(agents::delete_agent),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/browser/reset"),
                post(agents::post_reset_agent_browser_profile),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/browser/navigate"),
                post(agents::post_navigate_agent_browser),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/threads"),
                get(agents_threads::list_agent_threads),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/messages"),
                get(agent_messages::list_agent_messages),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/threads/:thread_id/messages"),
                get(thread_messages::list_thread_messages),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace"),
                get(workspace::get_workspace),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/file"),
                get(workspace::get_workspace_file)
                    .post(workspace::post_workspace_file)
                    .layer(axum::extract::DefaultBodyLimit::max(
                        workspace::WORKSPACE_UPLOAD_ROUTE_BODY_LIMIT_BYTES,
                    )),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/mkdir"),
                post(workspace::post_workspace_mkdir),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/entry"),
                delete(workspace::delete_workspace_entry),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/journal"),
                get(permissions::http::get_api_workspace_journal),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/journal/:entry_id"),
                get(permissions::http::get_api_workspace_journal_entry),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/workspace/revert/:entry_id"),
                post(permissions::http::post_api_workspace_revert),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal"),
                get(terminal::get_api_terminal),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal/tabs"),
                post(terminal::post_api_terminal_tab),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal/tabs/:tab_id"),
                patch(terminal::patch_api_terminal_tab).delete(terminal::delete_api_terminal_tab),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal/tabs/:tab_id/input"),
                post(terminal::post_api_terminal_tab_input),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal/tabs/:tab_id/ws"),
                get(terminal::get_api_terminal_tab_ws),
            )
            .route(
                concat!($prefix, "/agents/:agent_id/terminal/exec/:exec_id/kill"),
                post(terminal::post_api_terminal_exec_kill),
            )
            .route(
                concat!($prefix, "/threads"),
                post(threads_create::post_thread),
            )
            .route(
                concat!($prefix, "/threads/:thread_id"),
                patch(threads_mutate::patch_thread).delete(threads_mutate::delete_thread),
            )
            .route(
                concat!($prefix, "/threads/:thread_id/whispers"),
                get(agents::list_thread_whispers),
            )
            .route(
                concat!($prefix, "/routines"),
                get(routines::get_routines).post(routines::post_routine),
            )
            .route(
                concat!($prefix, "/routines/:routine_id"),
                patch(routines::patch_routine).delete(routines::delete_routine),
            )
            .route(
                concat!($prefix, "/routines/:routine_id/toggle"),
                post(routines::post_routine_toggle),
            )
            .route(
                concat!($prefix, "/routines/:routine_id/run"),
                post(routines::post_routine_run),
            )
            .route(
                concat!($prefix, "/vault"),
                get(vault::get_api_vault).post(vault::post_api_vault),
            )
            .route(
                concat!($prefix, "/vault/:secret_id"),
                get(vault::get_api_vault_item).delete(vault::delete_api_vault_item),
            )
            .route(
                concat!($prefix, "/vault/requests/:request_id/submit"),
                post(vault::post_api_vault_request_submit),
            )
            .route(
                concat!($prefix, "/vault/requests/:request_id/decline"),
                post(vault::post_api_vault_request_decline),
            )
            .route(
                concat!($prefix, "/permissions"),
                get(permissions::http::get_api_permissions),
            )
            .route(
                concat!($prefix, "/permissions/rules"),
                post(permissions::http::post_api_permission_rule),
            )
            .route(
                concat!($prefix, "/permissions/rules/batch"),
                post(permissions::http::post_api_permission_rules_batch),
            )
            .route(
                concat!($prefix, "/permissions/rules/:rule_id"),
                delete(permissions::http::delete_api_permission_rule),
            )
            .route(
                concat!($prefix, "/permissions/evaluate"),
                post(permissions::http::post_api_permissions_evaluate),
            )
            .route(
                concat!($prefix, "/permissions/approvals/:approval_id/approve"),
                post(permissions::http::post_api_approval_approve),
            )
            .route(
                concat!($prefix, "/permissions/approvals/:approval_id/reject"),
                post(permissions::http::post_api_approval_reject),
            )
    };
}

/// HTTP router for integration tests (SSE + one-turn ingress).
pub fn events_test_router(bus: RuntimeEventBus) -> Router {
    events_test_router_state(RuntimeApiState::new(bus))
}

/// Integration router with explicit server BYOK fixture.
pub fn events_test_router_state(state: RuntimeApiState) -> Router {
    store_api_test_router(state)
}

/// Store + ingress + thread-list routes for integration tests (TDD RED → GREEN).
pub fn store_api_test_router(state: RuntimeApiState) -> Router {
    state.resume_queued_turns();
    api_http_errors::with_api_body_limit(
        runtime_api_routes_with_prefix!(
            Router::new().fallback(api_http_errors::api_unknown_route),
            "/api"
        )
        .with_state(state),
        api_http_errors::DEFAULT_API_BODY_LIMIT_BYTES,
    )
}

/// Test router with a small body limit (413 integration tests).
pub fn store_api_test_router_with_body_limit(state: RuntimeApiState, limit_bytes: usize) -> Router {
    state.resume_queued_turns();
    api_http_errors::with_api_body_limit(
        runtime_api_routes_with_prefix!(
            Router::new().fallback(api_http_errors::api_unknown_route),
            "/api"
        )
        .with_state(state),
        limit_bytes,
    )
}

/// No-JS form posts and HTML fragments (`/ui/*`).
fn ui_router<S>(state: RuntimeApiState) -> Router<S> {
    use krewos_web::cosmos::{
        UI_AGENTS_PATH, UI_BROWSER_PATH, UI_CIRCLES_PATH, UI_CONSTELLATION_PATH, UI_COSMOS_PATH,
        UI_DIFF_PATH, UI_PERMISSIONS_PATH, UI_PLAN_PATH, UI_ROUTINES_PATH, UI_STREAM_PATH,
        UI_TERMINAL_PATH, UI_TURNS_PATH, UI_TURNS_RETRY_PATH, UI_TURNS_STOP_PATH, UI_VAULT_PATH,
        UI_WORKSPACE_PATH,
    };
    Router::new()
        .route(UI_AGENTS_PATH, post(ui_routes::post_ui_agent))
        .route(UI_TURNS_PATH, post(ui_routes::post_ui_turn))
        .route(UI_TURNS_RETRY_PATH, post(ui_routes::post_ui_turn_retry))
        .route(UI_TURNS_STOP_PATH, post(ui_routes::post_ui_turn_stop))
        .route(UI_CIRCLES_PATH, post(ui_routes::post_ui_circle))
        .route(UI_CONSTELLATION_PATH, get(ui_routes::get_ui_constellation))
        .route(UI_STREAM_PATH, get(ui_routes::get_ui_stream))
        .route(UI_PLAN_PATH, get(ui_routes::get_ui_plan))
        .route(UI_COSMOS_PATH, get(ui_routes::get_ui_cosmos))
        .route(UI_WORKSPACE_PATH, get(ui_routes::get_ui_workspace))
        .route(UI_TERMINAL_PATH, get(ui_routes::get_ui_terminal))
        .route(UI_BROWSER_PATH, get(ui_routes::get_ui_browser))
        .route(UI_ROUTINES_PATH, get(ui_routes::get_ui_routines))
        .route(UI_VAULT_PATH, get(ui_routes::get_ui_vault))
        .route(UI_PERMISSIONS_PATH, get(ui_routes::get_ui_permissions))
        .route(UI_DIFF_PATH, get(ui_routes::get_ui_diff))
        .with_state(state)
}

/// Full application router (Leptos UI + API).
pub fn app_router(leptos_options: LeptosOptions, api_state: RuntimeApiState) -> Router {
    api_state.resume_queued_turns();
    let routes = generate_route_list(App);
    let shell_state = api_state.clone();
    let api = api_http_errors::with_api_body_limit(
        runtime_api_routes_with_prefix!(
            Router::new().fallback(api_http_errors::api_unknown_route),
            ""
        )
        .with_state(api_state),
        api_http_errors::DEFAULT_API_BODY_LIMIT_BYTES,
    );

    async fn shell_progressive_js(headers: axum::http::HeaderMap) -> axum::response::Response {
        use axum::http::HeaderValue;
        use sha2::{Digest, Sha256};
        static ETAG: std::sync::OnceLock<(String, HeaderValue)> = std::sync::OnceLock::new();
        let (etag_str, etag_val) = ETAG.get_or_init(|| {
            let digest =
                Sha256::digest(krewos_web::shell_progressive::SHELL_PROGRESSIVE_JS.as_bytes());
            let mut hex = String::with_capacity(digest.len() * 2 + 2);
            hex.push('"');
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex.push('"');
            let hv =
                HeaderValue::from_str(&hex).unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
            (hex, hv)
        });
        let matches = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|raw| {
                raw.split(',').any(|token| {
                    let t = token.trim();
                    t == etag_str || t.strip_prefix("W/") == Some(etag_str.as_str()) || t == "*"
                })
            });
        if matches {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (header::ETAG, etag_val.clone()),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                ],
            )
                .into_response();
        }
        (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/javascript; charset=utf-8"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                (header::ETAG, etag_val.clone()),
            ],
            krewos_web::shell_progressive::SHELL_PROGRESSIVE_JS,
        )
            .into_response()
    }

    async fn text_font() -> impl IntoResponse {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "font/ttf"),
                (header::CACHE_CONTROL, "public, max-age=604800"),
            ],
            krewos_web::meridian::TEXT_FONT_TTF,
        )
    }

    async fn mono_font() -> impl IntoResponse {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "font/ttf"),
                (header::CACHE_CONTROL, "public, max-age=604800"),
            ],
            krewos_web::meridian::MONO_FONT_TTF,
        )
    }

    async fn favicon() -> impl IntoResponse {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, "public, max-age=604800"),
            ],
            krewos_web::meridian::FAVICON_SVG,
        )
    }

    /// The vendored Three.js and xterm.js assets: paths carry the release, so they never go stale.
    fn immutable_vendor_asset(
        content_type: &'static str,
        source: &'static str,
    ) -> impl IntoResponse {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            source,
        )
    }

    Router::new()
        .route(
            krewos_web::shell_progressive::SHELL_PROGRESSIVE_SCRIPT_PATH,
            get(shell_progressive_js),
        )
        .route(
            krewos_web::orrery::THREE_MODULE_PATH,
            get(|| async {
                immutable_vendor_asset(
                    "text/javascript; charset=utf-8",
                    krewos_web::orrery::THREE_MODULE_JS,
                )
            }),
        )
        .route(
            krewos_web::orrery::THREE_CORE_PATH,
            get(|| async {
                immutable_vendor_asset(
                    "text/javascript; charset=utf-8",
                    krewos_web::orrery::THREE_CORE_JS,
                )
            }),
        )
        .route(
            krewos_web::terminal::XTERM_MODULE_PATH,
            get(|| async {
                immutable_vendor_asset(
                    "text/javascript; charset=utf-8",
                    krewos_web::terminal::XTERM_MODULE_JS,
                )
            }),
        )
        .route(
            krewos_web::terminal::XTERM_FIT_PATH,
            get(|| async {
                immutable_vendor_asset(
                    "text/javascript; charset=utf-8",
                    krewos_web::terminal::XTERM_FIT_JS,
                )
            }),
        )
        .route(
            krewos_web::terminal::XTERM_UNICODE11_PATH,
            get(|| async {
                immutable_vendor_asset(
                    "text/javascript; charset=utf-8",
                    krewos_web::terminal::XTERM_UNICODE11_JS,
                )
            }),
        )
        .route(
            krewos_web::terminal::XTERM_CSS_PATH,
            get(|| async {
                immutable_vendor_asset("text/css; charset=utf-8", krewos_web::terminal::XTERM_CSS)
            }),
        )
        .route(krewos_web::meridian::TEXT_FONT_PATH, get(text_font))
        .route(krewos_web::meridian::MONO_FONT_PATH, get(mono_font))
        .route(krewos_web::meridian::FAVICON_PATH, get(favicon))
        .nest("/api", api)
        .merge(ui_router(shell_state.clone()))
        .merge(container_supervisor::browser_and_tls_router())
        .leptos_routes_with_context(
            &leptos_options,
            routes,
            move || {
                let bootstrap = leptos::prelude::use_context::<axum::http::request::Parts>()
                    .and_then(|parts| {
                        parts
                            .extensions
                            .get::<krewos_web::bootstrap::ShellBootstrap>()
                            .cloned()
                    })
                    .unwrap_or_default();
                leptos::prelude::provide_context(bootstrap);
            },
            {
                let leptos_options = leptos_options.clone();
                move || shell(leptos_options.clone())
            },
        )
        .fallback(leptos_axum::file_and_error_handler(shell))
        .layer(axum::middleware::from_fn_with_state(
            shell_state,
            shell_bootstrap::preload_shell_bootstrap,
        ))
        .with_state(leptos_options)
}

pub use gateway::{
    Gateway, GatewayOutcome, GatewayTrace, TOOL_REFUSED_RULE_AUDIT_UNAVAILABLE,
    TOOL_REFUSED_RULE_MCP_NOT_GRANTED, TOOL_REFUSED_RULE_POLICY_DENIED,
    TOOL_REFUSED_RULE_TOOL_NOT_OFFERED, ToolCallRequest, ToolDecision,
    tool_refused_mcp_not_granted, tool_refused_not_offered, tool_refused_policy_denied,
};
pub use group_canal_multi_round::GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT;
pub use group_mentions::{
    CircleRank, GROUP_BROADCAST_SOFT_SYSTEM_HINT, GROUP_CANAL_ALREADY_POSTED_PREFIX,
    GROUP_CIRCLE_LEAD_SYSTEM_HINT, GROUP_MEMBERS_ROSTER_PREFIX, GROUP_MENTIONED_SYSTEM_HINT,
    GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT, GroupMemberSkill, GroupThreadMember,
    format_group_members_roster, group_canal_already_posted_hint, group_circle_lead_hint,
    load_group_thread_members, load_group_thread_members_with_skills, resolve_group_turn_targets,
    with_workspace_skills,
};
pub use group_turn_orchestrator::{
    GroupWakeScheduler, HopDepth, PriorityPmSent, Wake, WakeKind, WakeReport,
};
pub use mcp_config::McpServerEndpoint;
pub use mcp_transport::{
    KREWOS_MCP_CALL_TIMEOUT_SECS_ENV, KREWOS_MCP_CONNECT_TIMEOUT_SECS_ENV, McpCallTimeout,
    McpCapabilitySnapshot, McpClientSettings, McpConnectTimeout, McpInvokeOutcome,
    McpServerHealthStatus, McpServerSnapshot, McpToolDescriptor, McpTransportClient,
    McpTransportError, StdioWakeToken, mcp_call_result_is_error,
    mcp_input_schema_to_openai_parameters, mcp_result_to_llm_text,
};
pub use turn_limits::{
    AgentToolTimeBudgetSecs, ContextMaxChars, GroupQueueMax, KREWOS_AGENT_TOOL_LOOP_MAX_ENV,
    KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV, KREWOS_CONTEXT_MAX_CHARS_ENV,
    KREWOS_GROUP_QUEUE_MAX_ENV, KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV,
    KREWOS_MAX_CONCURRENT_TOOL_CALLS_ENV, KREWOS_MAX_CONCURRENT_TURNS_ENV,
    KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV, KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV,
    KREWOS_TOOL_LOOP_MAX_CHARS_ENV, KREWOS_TURN_TOOL_CALLS_MAX_ENV,
    MCP_TOOL_RESULT_MAX_CHARS_DEFAULT, MCP_TOOL_RESULT_MAX_CHARS_MAX,
    MCP_TOOL_RESULT_MAX_CHARS_MIN, MaxConcurrentToolCalls, MaxConcurrentTurns, PeerPmMaxHopDepth,
    ToolLoopMax, ToolLoopMaxChars, TurnLimits, TurnLimitsError, TurnToolCallsMax,
    WakesPerMemberMax, truncate_mcp_tool_result_text,
};
pub use workspace_tools::{
    EDIT_FILE_MAX_BATCH_BYTES, EDIT_FILE_MAX_BATCH_FILES, EDIT_FILE_TOOL_NAME,
    LIST_FILES_TOOL_NAME, LSP_TOOL_NAME, READ_FILE_TOOL_NAME, SEARCH_FILES_TOOL_NAME,
    WORKSPACE_TOOL_NAMES, WORKSPACE_TOOLS_AUDIT_TOKEN, WORKSPACE_TOOLS_SYSTEM_HINT,
    WRITE_FILE_TOOL_NAME, execute_workspace_tool, is_workspace_tool_name,
    workspace_tools_openai_wire,
};

//! Optional live LLM integration (ignored in default `cargo test`).
//!
//! Run manually: `cargo test -p krewos-runtime -- --ignored llm_live`
//! Requires all three `KREWOS_LLM_*` env vars in gitignored `.env`.

use krewos_runtime::ToolLoopMax;
use krewos_runtime::{
    ByokCredentials, OpenAiCompatProvider, RuntimeEventBus,
    agent_loop::{OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, run_one_turn},
    compile_turn_messages, llm_settings_from_env,
};

fn live_llm_settings() -> krewos_runtime::LlmEnvSettings {
    std::env::var("KREWOS_LLM_API_KEY")
        .expect("KREWOS_LLM_API_KEY must be set for ignored live tests");
    llm_settings_from_env()
        .expect("KREWOS_LLM_BASE_URL and KREWOS_LLM_MODEL must be set for live tests")
}

/// Live one turn against configured OpenAI-compatible endpoint. **Ignored** in default `cargo test`.
#[tokio::test]
#[ignore]
async fn llm_live_one_turn_when_llm_env_set() {
    let settings = live_llm_settings();
    let provider = OpenAiCompatProvider::new(settings.config.clone());
    assert_eq!(provider.config().model, settings.config.model);

    let bus = RuntimeEventBus::new();
    let api_key = settings.api_key.clone();
    let outcome = run_one_turn(
        &bus,
        None,
        OneTurnRequest {
            conversation_id: "conv-llm-live".into(),
            parent_message_id: "msg-user-live".into(),
            user_text: "Reply with exactly: live-llm-ok".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(
                None,
                None,
                &[],
                "Reply with exactly: live-llm-ok",
            ),
            byok: Some(ByokCredentials::new("llm", api_key.clone())),
            llm: OneTurnLlmBackend::OpenAiCompatible(provider),
            tool_gateway: None,
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::DEFAULT,
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: None,
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: None,
        },
    )
    .await;

    let outcome_debug = format!("{outcome:?}");
    assert!(
        !outcome_debug.contains(&api_key),
        "OneTurnOutcome Debug must not leak KREWOS_LLM_API_KEY, got: {outcome_debug}"
    );
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed { .. }
            | OneTurnOutcome::FailedUpstream {
                kind: krewos_runtime::UpstreamFailureKind::Unauthorized,
                ..
            }
    ));
}

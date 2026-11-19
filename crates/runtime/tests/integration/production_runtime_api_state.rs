//! Production `app_router` state must use OpenAI-compatible HTTP when LLM env is configured.

use krewos_runtime::{
    KREWOS_LLM_API_KEY_ENV, KREWOS_LLM_BASE_URL_ENV, KREWOS_LLM_MODEL_ENV, RuntimeEventBus,
    RuntimeSettings, llm_env_test_serial_guard, llm_settings_from_env,
    runtime_api_state_from_settings,
};

fn with_llm_env(
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: Option<&str>,
    f: impl FnOnce(),
) {
    let _guard = llm_env_test_serial_guard();
    let prev_base = std::env::var(KREWOS_LLM_BASE_URL_ENV).ok();
    let prev_key = std::env::var(KREWOS_LLM_API_KEY_ENV).ok();
    let prev_model = std::env::var(KREWOS_LLM_MODEL_ENV).ok();

    set_or_remove(KREWOS_LLM_BASE_URL_ENV, base_url);
    set_or_remove(KREWOS_LLM_API_KEY_ENV, api_key);
    set_or_remove(KREWOS_LLM_MODEL_ENV, model);

    f();

    restore(KREWOS_LLM_BASE_URL_ENV, prev_base);
    restore(KREWOS_LLM_API_KEY_ENV, prev_key);
    restore(KREWOS_LLM_MODEL_ENV, prev_model);
}

fn set_or_remove(name: &str, value: Option<&str>) {
    match value {
        Some(v) => unsafe { std::env::set_var(name, v) },
        None => unsafe { std::env::remove_var(name) },
    }
}

fn restore(name: &str, previous: Option<String>) {
    match previous {
        Some(prev) => unsafe { std::env::set_var(name, prev) },
        None => unsafe { std::env::remove_var(name) },
    }
}

#[test]
fn production_state_without_llm_env_has_no_openai_compat_and_not_stub_ingress() {
    with_llm_env(None, None, None, || {
        assert!(llm_settings_from_env().is_none());
        let state = runtime_api_state_from_settings(
            RuntimeEventBus::new(),
            RuntimeSettings {
                llm: llm_settings_from_env(),
                ..Default::default()
            },
        );
        assert!(state.server_byok().is_none());
        assert!(state.openai_compat_config().is_none());
        assert!(!state.ingress_uses_stub_llm());
    });
}

#[test]
fn production_state_with_full_llm_env_uses_openai_compat_not_stub() {
    const FIXTURE_KEY: &str = "krewos-production-state-test-key-not-real";
    const FIXTURE_BASE: &str = "https://openrouter.ai/api/v1";
    const FIXTURE_MODEL: &str = "openrouter/free";
    with_llm_env(
        Some(FIXTURE_BASE),
        Some(FIXTURE_KEY),
        Some(FIXTURE_MODEL),
        || {
            let settings = llm_settings_from_env().expect("full env");
            assert_eq!(settings.api_key, FIXTURE_KEY);
            let state = runtime_api_state_from_settings(
                RuntimeEventBus::new(),
                RuntimeSettings {
                    llm: llm_settings_from_env(),
                    ..Default::default()
                },
            );
            assert!(state.server_byok().is_some());
            assert!(!state.ingress_uses_stub_llm());
            let config = state
                .openai_compat_config()
                .expect("LLM env present must wire OpenAI-compatible provider");
            assert_eq!(config.base_url, FIXTURE_BASE);
            assert_eq!(config.model, FIXTURE_MODEL);
        },
    );
}

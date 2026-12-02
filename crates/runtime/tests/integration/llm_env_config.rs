//! LLM env contract (always-on CI).

use krewos_runtime::{
    DEFAULT_LLM_MODEL, KREWOS_DREAM_MODEL_ENV, KREWOS_DREAM_REASONING_EFFORT_ENV,
    KREWOS_DREAM_WIRE_API_ENV, KREWOS_LLM_API_KEY_ENV, KREWOS_LLM_BASE_URL_ENV,
    KREWOS_LLM_MAX_RETRIES_ENV, KREWOS_LLM_MODEL_ENV, KREWOS_LLM_REASONING_EFFORT_ENV,
    KREWOS_LLM_WIRE_API_ENV, LLM_DREAM_MAX_RETRIES, LLM_MAX_RETRIES_DEFAULT, WireApi,
    llm_api_key_from_env, llm_base_url_from_env, llm_base_url_valid, llm_model_from_env,
    llm_settings_from_env, validate_startup_config,
};

fn with_llm_env(
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: Option<&str>,
    f: impl FnOnce(),
) {
    let _guard = krewos_runtime::llm_env_test_serial_guard();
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
fn llm_base_url_valid_requires_v1_or_v1beta_without_trailing_slash() {
    assert!(llm_base_url_valid("https://api.openai.com/v1"));
    assert!(llm_base_url_valid("https://openrouter.ai/api/v1"));
    assert!(llm_base_url_valid(
        "https://generativelanguage.googleapis.com/v1beta"
    ));
    assert!(llm_base_url_valid(
        "https://generativelanguage.googleapis.com/v1"
    ));
    assert!(!llm_base_url_valid("https://api.openai.com/v1/"));
    assert!(!llm_base_url_valid(
        "https://generativelanguage.googleapis.com/v1beta/"
    ));
    assert!(!llm_base_url_valid("https://api.openai.com"));
    assert!(!llm_base_url_valid(
        "https://generativelanguage.googleapis.com"
    ));
    assert!(!llm_base_url_valid(""));
    assert!(!llm_base_url_valid("   "));
}

#[test]
fn llm_api_key_from_env_trims_and_rejects_empty_or_whitespace() {
    with_llm_env(None, Some(""), None, || {
        assert!(llm_api_key_from_env().is_none());
    });
    with_llm_env(None, Some("   \t  "), None, || {
        assert!(llm_api_key_from_env().is_none());
    });
    with_llm_env(None, Some("  trimmed-key  "), None, || {
        assert_eq!(llm_api_key_from_env().as_deref(), Some("trimmed-key"));
    });
}

#[test]
fn llm_model_from_env_defaults_when_unset_or_blank() {
    assert_eq!(DEFAULT_LLM_MODEL, "gpt-6-luna");
    with_llm_env(None, None, None, || {
        assert_eq!(llm_model_from_env(), DEFAULT_LLM_MODEL);
    });
    with_llm_env(None, None, Some("   "), || {
        assert_eq!(llm_model_from_env(), DEFAULT_LLM_MODEL);
    });
    with_llm_env(
        Some("https://api.openai.com/v1"),
        Some("key-without-model"),
        None,
        || {
            let settings = llm_settings_from_env().expect("key and base URL suffice");
            assert_eq!(settings.config.model, DEFAULT_LLM_MODEL);
            assert_eq!(settings.dream_config.model, DEFAULT_LLM_MODEL);
        },
    );
}

#[test]
fn llm_settings_from_env_requires_key_and_valid_base_url() {
    with_llm_env(None, None, None, || {
        assert!(llm_settings_from_env().is_none());
    });
    with_llm_env(None, Some("key-without-base-url"), None, || {
        assert!(llm_settings_from_env().is_none());
    });
    with_llm_env(
        Some("https://api.openai.com/v1"),
        None,
        Some("gpt-4o-mini"),
        || {
            assert!(llm_settings_from_env().is_none());
        },
    );
    with_llm_env(
        Some("https://api.openai.com/"),
        Some("key"),
        Some("gpt-4o-mini"),
        || {
            assert!(llm_base_url_from_env().is_none());
            assert!(llm_settings_from_env().is_none());
        },
    );
    with_llm_env(
        Some("https://api.openai.com/v1"),
        Some("  full-key  "),
        Some("  openai/gpt-4o-mini  "),
        || {
            let settings = llm_settings_from_env().expect("all knobs");
            assert_eq!(settings.api_key, "full-key");
            assert_eq!(settings.config.base_url, "https://api.openai.com/v1");
            assert_eq!(settings.config.model, "openai/gpt-4o-mini");
            assert_eq!(llm_model_from_env(), "openai/gpt-4o-mini");
        },
    );
}

#[test]
fn llm_settings_from_env_reads_optional_reasoning_effort() {
    let _guard = krewos_runtime::llm_env_test_serial_guard();
    let prev_base = std::env::var(KREWOS_LLM_BASE_URL_ENV).ok();
    let prev_key = std::env::var(KREWOS_LLM_API_KEY_ENV).ok();
    let prev_model = std::env::var(KREWOS_LLM_MODEL_ENV).ok();
    let prev_effort = std::env::var(KREWOS_LLM_REASONING_EFFORT_ENV).ok();
    set_or_remove(KREWOS_LLM_BASE_URL_ENV, Some("https://api.openai.com/v1"));
    set_or_remove(KREWOS_LLM_API_KEY_ENV, Some("key"));
    set_or_remove(KREWOS_LLM_MODEL_ENV, Some("gpt-6-luna"));

    set_or_remove(KREWOS_LLM_REASONING_EFFORT_ENV, None);
    let unset = llm_settings_from_env().expect("all knobs");
    set_or_remove(KREWOS_LLM_REASONING_EFFORT_ENV, Some("   "));
    let blank = llm_settings_from_env().expect("all knobs");
    set_or_remove(KREWOS_LLM_REASONING_EFFORT_ENV, Some("  none  "));
    let set = llm_settings_from_env().expect("all knobs");

    restore(KREWOS_LLM_BASE_URL_ENV, prev_base);
    restore(KREWOS_LLM_API_KEY_ENV, prev_key);
    restore(KREWOS_LLM_MODEL_ENV, prev_model);
    restore(KREWOS_LLM_REASONING_EFFORT_ENV, prev_effort);

    assert!(unset.config.reasoning_effort.is_none());
    assert!(blank.config.reasoning_effort.is_none());
    assert_eq!(
        set.config.reasoning_effort.as_ref().map(|e| e.as_str()),
        Some("none")
    );
}

#[test]
fn llm_settings_from_env_reads_optional_wire_api() {
    let _guard = krewos_runtime::llm_env_test_serial_guard();
    let prev_base = std::env::var(KREWOS_LLM_BASE_URL_ENV).ok();
    let prev_key = std::env::var(KREWOS_LLM_API_KEY_ENV).ok();
    let prev_model = std::env::var(KREWOS_LLM_MODEL_ENV).ok();
    let prev_wire = std::env::var(KREWOS_LLM_WIRE_API_ENV).ok();
    set_or_remove(KREWOS_LLM_BASE_URL_ENV, Some("https://api.openai.com/v1"));
    set_or_remove(KREWOS_LLM_API_KEY_ENV, Some("key"));
    set_or_remove(KREWOS_LLM_MODEL_ENV, Some("gpt-6.1-sol"));

    set_or_remove(KREWOS_LLM_WIRE_API_ENV, None);
    let unset = llm_settings_from_env();
    set_or_remove(KREWOS_LLM_WIRE_API_ENV, Some("  Responses "));
    let responses = llm_settings_from_env();
    set_or_remove(KREWOS_LLM_WIRE_API_ENV, Some("  Gemini "));
    let gemini = llm_settings_from_env();
    set_or_remove(KREWOS_LLM_WIRE_API_ENV, Some("chat_completions"));
    let chat = llm_settings_from_env();
    set_or_remove(KREWOS_LLM_WIRE_API_ENV, Some("bogus"));
    let invalid = llm_settings_from_env();

    restore(KREWOS_LLM_BASE_URL_ENV, prev_base);
    restore(KREWOS_LLM_API_KEY_ENV, prev_key);
    restore(KREWOS_LLM_MODEL_ENV, prev_model);
    restore(KREWOS_LLM_WIRE_API_ENV, prev_wire);

    assert_eq!(
        unset.expect("all knobs").config.wire_api,
        WireApi::ChatCompletions
    );
    assert_eq!(
        responses.expect("all knobs").config.wire_api,
        WireApi::Responses
    );
    assert_eq!(gemini.expect("all knobs").config.wire_api, WireApi::Gemini);
    assert_eq!(
        chat.expect("all knobs").config.wire_api,
        WireApi::ChatCompletions
    );
    assert!(invalid.is_none(), "unknown wire API fails closed");
}

#[test]
fn dream_model_defaults_to_the_turn_model_and_can_be_overridden() {
    let _guard = krewos_runtime::llm_env_test_serial_guard();
    let names = [
        KREWOS_LLM_BASE_URL_ENV,
        KREWOS_LLM_API_KEY_ENV,
        KREWOS_LLM_MODEL_ENV,
        KREWOS_LLM_REASONING_EFFORT_ENV,
        KREWOS_DREAM_MODEL_ENV,
        KREWOS_DREAM_REASONING_EFFORT_ENV,
    ];
    let previous: Vec<Option<String>> = names.iter().map(|n| std::env::var(n).ok()).collect();
    set_or_remove(KREWOS_LLM_BASE_URL_ENV, Some("https://api.openai.com/v1"));
    set_or_remove(KREWOS_LLM_API_KEY_ENV, Some("key"));
    set_or_remove(KREWOS_LLM_MODEL_ENV, Some("turn-model"));
    set_or_remove(KREWOS_LLM_REASONING_EFFORT_ENV, Some("none"));

    set_or_remove(KREWOS_DREAM_MODEL_ENV, None);
    set_or_remove(KREWOS_DREAM_REASONING_EFFORT_ENV, None);
    let inherited = llm_settings_from_env().expect("all knobs");
    set_or_remove(KREWOS_DREAM_MODEL_ENV, Some("  cheap-model "));
    set_or_remove(KREWOS_DREAM_REASONING_EFFORT_ENV, Some("low"));
    let dedicated = llm_settings_from_env().expect("all knobs");

    for (name, prev) in names.iter().zip(previous) {
        restore(name, prev);
    }

    assert_eq!(inherited.dream_config.model, "turn-model");
    assert_eq!(
        inherited
            .dream_config
            .reasoning_effort
            .as_ref()
            .map(|e| e.as_str()),
        Some("none"),
        "dreams inherit the turn effort by default"
    );
    assert_eq!(dedicated.dream_config.model, "cheap-model");
    assert_eq!(
        dedicated
            .dream_config
            .reasoning_effort
            .as_ref()
            .map(|e| e.as_str()),
        Some("low")
    );
    assert_eq!(
        dedicated.config.model, "turn-model",
        "turns keep their model"
    );
    assert_eq!(dedicated.dream_config.base_url, dedicated.config.base_url);
}

#[test]
fn dream_wire_api_inherits_turn_wire_api_and_can_be_overridden() {
    let _guard = krewos_runtime::llm_env_test_serial_guard();
    let names = [
        KREWOS_LLM_BASE_URL_ENV,
        KREWOS_LLM_API_KEY_ENV,
        KREWOS_LLM_MODEL_ENV,
        KREWOS_LLM_WIRE_API_ENV,
        KREWOS_DREAM_WIRE_API_ENV,
    ];
    let previous: Vec<Option<String>> = names.iter().map(|n| std::env::var(n).ok()).collect();
    set_or_remove(KREWOS_LLM_BASE_URL_ENV, Some("https://api.openai.com/v1"));
    set_or_remove(KREWOS_LLM_API_KEY_ENV, Some("key"));
    set_or_remove(KREWOS_LLM_MODEL_ENV, Some("turn-model"));
    set_or_remove(KREWOS_LLM_WIRE_API_ENV, Some("responses"));
    set_or_remove(KREWOS_DREAM_WIRE_API_ENV, None);
    let inherited = llm_settings_from_env().expect("all knobs");
    set_or_remove(KREWOS_DREAM_WIRE_API_ENV, Some("chat_completions"));
    let dedicated = llm_settings_from_env().expect("all knobs");
    set_or_remove(KREWOS_DREAM_WIRE_API_ENV, Some("bogus"));
    let invalid = llm_settings_from_env();

    for (name, prev) in names.iter().zip(previous) {
        restore(name, prev);
    }

    assert_eq!(inherited.config.wire_api, WireApi::Responses);
    assert_eq!(inherited.dream_config.wire_api, WireApi::Responses);
    assert_eq!(dedicated.config.wire_api, WireApi::Responses);
    assert_eq!(dedicated.dream_config.wire_api, WireApi::ChatCompletions);
    assert!(invalid.is_none(), "unknown dream wire API fails closed");
}

#[test]
fn llm_max_retries_defaults_to_ten_caps_dreams_at_three_and_fails_closed_when_invalid() {
    let dir = crate::test_temp_dir().join("llm-max-retries-env");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let _data_guard = krewos_runtime::scoped_data_dir_env_for_test(&dir);

    let names = [
        KREWOS_LLM_BASE_URL_ENV,
        KREWOS_LLM_API_KEY_ENV,
        KREWOS_LLM_MODEL_ENV,
        KREWOS_LLM_MAX_RETRIES_ENV,
    ];
    let previous: Vec<Option<String>> = names.iter().map(|n| std::env::var(n).ok()).collect();
    set_or_remove(KREWOS_LLM_BASE_URL_ENV, Some("https://api.openai.com/v1"));
    set_or_remove(KREWOS_LLM_API_KEY_ENV, Some("key"));
    set_or_remove(KREWOS_LLM_MODEL_ENV, Some("turn-model"));

    set_or_remove(KREWOS_LLM_MAX_RETRIES_ENV, None);
    let unset = llm_settings_from_env().expect("unset max retries");
    assert_eq!(unset.config.max_retries, LLM_MAX_RETRIES_DEFAULT);
    assert_eq!(unset.dream_config.max_retries, LLM_DREAM_MAX_RETRIES);

    set_or_remove(KREWOS_LLM_MAX_RETRIES_ENV, Some(" 2 "));
    let lowered = llm_settings_from_env().expect("lowered max retries");
    assert_eq!(lowered.config.max_retries, 2);
    assert_eq!(
        lowered.dream_config.max_retries, 2,
        "dream retries must also clamp when KREWOS_LLM_MAX_RETRIES < 3"
    );

    set_or_remove(KREWOS_LLM_MAX_RETRIES_ENV, Some("0"));
    let zero = llm_settings_from_env().expect("zero retries");
    assert_eq!(zero.config.max_retries, 0);
    assert_eq!(zero.dream_config.max_retries, 0);

    for bad in ["bogus", "-1", "51"] {
        set_or_remove(KREWOS_LLM_MAX_RETRIES_ENV, Some(bad));
        assert!(
            llm_settings_from_env().is_none(),
            "invalid KREWOS_LLM_MAX_RETRIES={bad} must fail closed in llm_settings_from_env"
        );
        let startup_err = validate_startup_config()
            .err()
            .unwrap_or_else(|| panic!("validate_startup_config must reject {bad}"));
        assert!(
            startup_err.contains(KREWOS_LLM_MAX_RETRIES_ENV),
            "startup error should name {KREWOS_LLM_MAX_RETRIES_ENV}, got: {startup_err}"
        );
    }

    for (name, prev) in names.iter().zip(previous) {
        restore(name, prev);
    }
}

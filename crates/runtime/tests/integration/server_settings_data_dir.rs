//! KREWOS_DATA_DIR is created on startup and invalid paths fail fast.

use std::fs;

use krewos_runtime::{
    KREWOS_DATA_DIR_ENV, RuntimeEventBus, RuntimeSettings, data_dir_env_test_serial_guard,
    open_app_sqlite_store, runtime_api_state_for_app_with_settings,
    runtime_api_state_with_settings, scoped_data_dir_env_for_test, validate_startup_config,
};

#[test]
fn open_app_sqlite_store_creates_missing_custom_data_dir() {
    let base =
        crate::test_temp_dir().join(format!("krewos-custom-data-dir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let _guard = scoped_data_dir_env_for_test(&base);
    let store = open_app_sqlite_store().expect("custom data dir must be created");
    assert!(base.is_dir());
    assert!(store.list_agents().is_ok());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn validate_startup_config_rejects_data_dir_under_a_file() {
    let base = crate::test_temp_dir().join(format!("krewos-data-dir-file-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::write(&base, "not a directory").expect("write file");
    let nested = base.join("nested");
    let _guard = scoped_data_dir_env_for_test(&nested);
    let err = validate_startup_config().expect_err("must fail when parent is a file");
    assert!(
        err.contains("directory") || err.contains("sqlite") || err.contains("create"),
        "error must explain the path problem, got: {err}"
    );
    let _ = fs::remove_file(&base);
}

#[test]
fn runtime_api_state_attaches_sqlite_after_custom_dir_created() {
    let base =
        crate::test_temp_dir().join(format!("krewos-runtime-state-dir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let _guard = scoped_data_dir_env_for_test(&base);
    validate_startup_config().expect("startup ok");
    let state =
        runtime_api_state_for_app_with_settings(RuntimeEventBus::new(), RuntimeSettings::default())
            .expect("api state");
    assert!(state.sqlite_store().is_some());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn startup_store_is_opened_once_and_reused_by_api_state() {
    let base = crate::test_temp_dir().join(format!("krewos-startup-store-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let _guard = scoped_data_dir_env_for_test(&base);
    let store = validate_startup_config().expect("startup ok");
    let state =
        runtime_api_state_with_settings(RuntimeEventBus::new(), store, RuntimeSettings::default());
    assert!(state.sqlite_store().is_some());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn runtime_api_state_for_app_returns_error_instead_of_panicking_on_bad_data_dir() {
    let base = crate::test_temp_dir().join(format!("krewos-state-bad-dir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::write(&base, "not a directory").expect("write file");
    let _guard = scoped_data_dir_env_for_test(&base.join("nested"));
    let result =
        runtime_api_state_for_app_with_settings(RuntimeEventBus::new(), RuntimeSettings::default());
    assert!(
        result.is_err(),
        "unopenable sqlite must surface as an error, not a panic"
    );
    let _ = fs::remove_file(&base);
}

#[test]
fn scoped_data_dir_env_restores_the_previous_value_on_drop() {
    let before = {
        let _guard = data_dir_env_test_serial_guard();
        std::env::var_os(KREWOS_DATA_DIR_ENV)
    };
    let scoped = scoped_data_dir_env_for_test(std::path::Path::new("/tmp/krewos-scoped-test"));
    assert_eq!(
        std::env::var(KREWOS_DATA_DIR_ENV).ok().as_deref(),
        Some("/tmp/krewos-scoped-test")
    );
    drop(scoped);
    let _guard = data_dir_env_test_serial_guard();
    assert_eq!(std::env::var_os(KREWOS_DATA_DIR_ENV), before);
}

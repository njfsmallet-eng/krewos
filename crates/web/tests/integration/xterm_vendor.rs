//! The vendored `@xterm/xterm` build and addons: pinned releases under one versioned directory.

use krewos_web::terminal::{
    XTERM_CSS, XTERM_CSS_PATH, XTERM_FIT_JS, XTERM_FIT_PATH, XTERM_FIT_VERSION, XTERM_LICENSE,
    XTERM_MODULE_JS, XTERM_MODULE_PATH, XTERM_UNICODE11_JS, XTERM_UNICODE11_PATH,
    XTERM_UNICODE11_VERSION, XTERM_VERSION,
};

#[test]
fn xterm_assets_share_the_versioned_vendor_directory() {
    let dir = format!("/vendor/xterm-{XTERM_VERSION}/");
    assert_eq!(XTERM_MODULE_PATH, format!("{dir}xterm.mjs"));
    assert_eq!(XTERM_FIT_PATH, format!("{dir}addon-fit.mjs"));
    assert_eq!(XTERM_UNICODE11_PATH, format!("{dir}addon-unicode11.mjs"));
    assert_eq!(XTERM_CSS_PATH, format!("{dir}xterm.css"));
    assert!(!XTERM_FIT_VERSION.is_empty());
    assert!(!XTERM_UNICODE11_VERSION.is_empty());
}

#[test]
fn vendored_xterm_files_export_expected_symbols_and_carry_license() {
    assert!(XTERM_MODULE_JS.contains("Terminal"));
    assert!(XTERM_FIT_JS.contains("FitAddon"));
    assert!(XTERM_UNICODE11_JS.contains("Unicode11Addon"));
    assert!(XTERM_CSS.contains(".xterm"));
    assert!(XTERM_LICENSE.contains("The xterm.js authors"));
    assert!(XTERM_LICENSE.contains("Permission is hereby granted, free of charge"));
}

#[test]
fn vendored_xterm_files_make_no_remote_imports() {
    for source in [XTERM_MODULE_JS, XTERM_FIT_JS, XTERM_UNICODE11_JS, XTERM_CSS] {
        assert!(!source.contains("import('http"), "no remote dynamic import");
        assert!(!source.contains("from 'http"), "no remote static import");
        assert!(!source.contains("https://cdn."), "no external CDN link");
    }
}

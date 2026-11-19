//! The vendored Three.js build: one pinned release, served from one versioned directory.

use krewos_web::orrery::{
    THREE_CORE_JS, THREE_CORE_PATH, THREE_LICENSE, THREE_MODULE_JS, THREE_MODULE_PATH,
    THREE_VERSION,
};

#[test]
fn the_module_and_its_core_share_a_versioned_directory() {
    let dir = format!("/vendor/three-{THREE_VERSION}/");
    assert_eq!(THREE_MODULE_PATH, format!("{dir}three.module.js"));
    assert_eq!(THREE_CORE_PATH, format!("{dir}three.core.js"));
    assert!(THREE_MODULE_JS.contains("from './three.core.js';"));
}

#[test]
fn the_vendored_files_are_the_pinned_release() {
    let minor = THREE_VERSION.split('.').nth(1).expect("minor");
    assert!(THREE_CORE_JS.contains(&format!("const REVISION = '{minor}';")));
    assert!(THREE_LICENSE.starts_with("The MIT License"));
}

#[test]
fn the_vendored_build_reaches_no_other_origin_at_load() {
    for source in [THREE_MODULE_JS, THREE_CORE_JS] {
        assert!(!source.contains("import('http"), "no remote dynamic import");
        assert!(!source.contains("from 'http"), "no remote static import");
    }
}

//! Dark-only, self-contained CSS contract with zero 2D WebGL fallbacks and unthrottled motion.

use krewos_web::styles::{APP_CSS, APP_CSS_PARTS};

#[test]
fn webgl_is_mandatory_and_no_2d_fallback_css_remains() {
    assert!(
        !APP_CSS.contains("prefers-reduced-motion"),
        "OS prefers-reduced-motion must never disable CSS animations or transitions"
    );
    assert!(
        !APP_CSS.contains("content: \"○\""),
        "no presence glyph symbols in CSS"
    );
    for forbidden in [
        "mc-ember-pulse",
        "mc-thread-flow",
        ".orbit-track",
        "\n.thread {",
        ".genesis__preview",
        ":has(.orrery[data-ready])",
        ":has(> .orrery[data-ready])",
        ":not(:has(> .orrery[data-ready]))",
        ":not(:has(.orrery[data-ready]))",
        "--cam-x",
        "--cam-y",
        "--cam-scale",
        "--orbit-pin",
        "--mc-sigil-size",
        "@keyframes mc-idle ",
        "@keyframes mc-queued ",
        "@keyframes mc-speaking ",
        "@keyframes mc-ripple ",
        "@keyframes mc-tool ",
        "@keyframes mc-awaiting_approval ",
        "@keyframes mc-dreaming ",
        "@keyframes mc-error ",
        "@keyframes mc-beat ",
        "@keyframes mc-glow ",
    ] {
        assert!(
            !APP_CSS.contains(forbidden),
            "2D WebGL fallback CSS must be completely removed: {forbidden}"
        );
    }
    assert!(
        APP_CSS.contains("@keyframes mc-birth "),
        "entry animation remains"
    );
}

#[test]
fn css_is_dark_only_self_contained_and_ordered() {
    assert!(
        APP_CSS.contains("--void:") && APP_CSS.contains("--ink:") && APP_CSS.contains("--glow:")
    );
    assert!(
        !APP_CSS.contains("prefers-color-scheme"),
        "the cosmos is always night: no light theme"
    );
    assert!(APP_CSS.contains("color-scheme: dark;"));
    for forbidden in ["@import", "url(http", "url(//", "!important"] {
        assert!(!APP_CSS.contains(forbidden), "{forbidden}");
    }
    let names: Vec<&str> = APP_CSS_PARTS.iter().map(|(name, _)| *name).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "parts are concatenated in file order");
    assert_eq!(
        APP_CSS,
        APP_CSS_PARTS
            .iter()
            .map(|(_, css)| *css)
            .collect::<String>()
    );
}

#[test]
fn focus_is_always_visible() {
    for selector in [".sigil:focus-visible", ".murmur__summary:focus-visible"] {
        assert!(APP_CSS.contains(selector), "{selector}");
    }
}

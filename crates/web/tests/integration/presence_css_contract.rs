//! Every server presence has a look and motion; reduced motion disables animation.

use krewos_events::Presence;
use krewos_web::styles::{APP_CSS, APP_CSS_PARTS};

fn keyframes(presence: Presence) -> &'static str {
    match presence {
        Presence::Idle => "mc-idle",
        Presence::Queued => "mc-queued",
        Presence::Thinking => "mc-thinking",
        Presence::Speaking => "mc-speaking",
        Presence::Tool => "mc-tool",
        Presence::AwaitingApproval => "mc-awaiting_approval",
        Presence::Dreaming => "mc-dreaming",
        Presence::Error => "mc-error",
    }
}

/// Body of the first `@media (prefers-reduced-motion: reduce)` block (brace matched).
fn reduced_motion_block(css: &str) -> &str {
    let start = css
        .find("@media (prefers-reduced-motion: reduce)")
        .expect("reduced-motion block");
    let open = start + css[start..].find('{').expect("block opens");
    let mut depth = 0usize;
    for (i, ch) in css[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &css[open..open + i];
                }
            }
            _ => {}
        }
    }
    panic!("reduced-motion block never closes");
}

#[test]
fn every_presence_has_a_selector_keyframes_and_reduced_motion_stillness() {
    let reduced = reduced_motion_block(APP_CSS);
    for presence in Presence::ALL {
        let selector = format!("[data-agent-state=\"{}\"]", presence.as_str());
        assert!(APP_CSS.contains(&selector), "{selector}");
        let name = keyframes(presence);
        assert!(
            APP_CSS.contains(&format!("@keyframes {name} ")),
            "@keyframes {name}"
        );
        assert!(
            APP_CSS.contains(&format!("animation: {name} ")),
            "{name} is used"
        );
    }
    assert!(reduced.contains("animation: none"));
    assert!(
        !APP_CSS.contains("content: \"○\""),
        "no presence glyph symbols in CSS"
    );
    for name in ["mc-birth", "mc-ripple"] {
        assert!(APP_CSS.contains(&format!("@keyframes {name} ")), "{name}");
    }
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

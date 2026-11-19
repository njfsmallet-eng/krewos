//! Every server presence has a look and motion; OS reduced-motion flags are intentionally bypassed.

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

#[test]
fn every_presence_has_a_selector_keyframes_and_unthrottled_motion() {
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
    assert!(
        !APP_CSS.contains("prefers-reduced-motion"),
        "OS prefers-reduced-motion must never disable CSS animations or transitions"
    );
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

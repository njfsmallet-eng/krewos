//! SSR shell progressive enhancement (no Leptos WASM hydrate).
//!
//! The page is complete without script. [`SHELL_PROGRESSIVE_JS`] only animates server facts,
//! patches the DOM from server events and `/ui/*` HTML fragments, and previews the user's own
//! unsaved input. Sources live in `src/js/` in numbered modules; the served bundle is their
//! concatenation in file order inside one strict-mode scope opened by the prelude and closed by
//! boot. `tests/shell_js_modules.rs` enforces which module owns each capability.

/// `<script>` element `id` — tests assert served HTML includes this marker.
pub const SHELL_PROGRESSIVE_SCRIPT_ID: &str = "krewos-shell-progressive";

/// Body attribute marking that shell progressive JS is enabled.
pub const SHELL_PROGRESSIVE_BODY_ATTR: &str = "data-shell-progressive";

macro_rules! js_modules {
    ($($name:literal),+ $(,)?) => {
        /// `(file name, contents)` in concatenation order (source modules for contract tests).
        pub const SHELL_JS_MODULES: &[(&str, &str)] = &[$(($name, include_str!(concat!("js/", $name)))),+];

        /// Served at [`SHELL_PROGRESSIVE_SCRIPT_PATH`]: compile-time minified & GLSL-obfuscated bundle.
        pub const SHELL_PROGRESSIVE_JS: &str =
            include_str!(concat!(env!("OUT_DIR"), "/shell_progressive_bundle.js"));
    };
}

js_modules!(
    "00_prelude.js",
    "10_core.js",
    "20_api.js",
    "30_events.js",
    "40_presence.js",
    "50_sigil.js",
    "60_constellation.js",
    "62_orrery.js",
    "70_stream.js",
    "72_lightbox.js",
    "75_composer_souffle.js",
    "78_composer_attachments.js",
    "80_souffle.js",
    "85_genesis.js",
    "90_circles.js",
    "92_workspace.js",
    "93_browser.js",
    "94_routines.js",
    "95_vault.js",
    "96_terminal.js",
    "97_permissions.js",
    "98_diff.js",
    "99_boot.js",
);

/// Browser script URL (Axum static route — not inlined in Leptos SSR).
pub const SHELL_PROGRESSIVE_SCRIPT_PATH: &str = "/shell-progressive.js";

/// Progressive-enhancement script tag for the HTML shell.
pub fn shell_progressive_script_element() -> impl leptos::IntoView {
    use leptos::prelude::*;
    view! {
        <script
            id=SHELL_PROGRESSIVE_SCRIPT_ID
            type="text/javascript"
            src=SHELL_PROGRESSIVE_SCRIPT_PATH
            defer
            data-shell-progressive-script="true"
        ></script>
    }
}

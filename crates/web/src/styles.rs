//! The shell stylesheet, served inline as one `<style>`.
//!
//! Sources live in `src/css/` in numbered files (tokens → base → regions → motion) so each
//! concern stays small; [`APP_CSS`] is their concatenation in file order.

macro_rules! css_parts {
    ($($name:literal),+ $(,)?) => {
        /// `(file name, contents)` in concatenation order.
        pub const APP_CSS_PARTS: &[(&str, &str)] = &[$(($name, include_str!(concat!("css/", $name)))),+];

        /// Every part joined; this is what the page inlines.
        pub const APP_CSS: &str = concat!($(include_str!(concat!("css/", $name))),+);
    };
}

css_parts!(
    "00_tokens.css",
    "10_base.css",
    "15_inscriptions.css",
    "20_cosmos.css",
    "25_conversation.css",
    "30_sigil_states.css",
    "40_stream.css",
    "45_whispers.css",
    "50_souffle.css",
    "60_genesis.css",
    "70_circles.css",
    "75_workspace.css",
    "76_routines.css",
    "77_browser.css",
    "78_vault.css",
    "79_diff.css",
    "79_permissions.css",
    "79_terminal.css",
    "80_login.css",
    "85_orrery_loader.css",
    "90_a11y_motion.css",
);

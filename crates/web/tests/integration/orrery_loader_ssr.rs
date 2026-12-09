//! SSR, CSS, and JS contract tests for the Eclipse & Horizon shader preloading veil.

use krewos_domain::persona::{Hue, Persona, PersonaTraits, TraitLevel};
use krewos_web::bootstrap::ShellBootstrap;
use krewos_web::cosmos::cosmos_html;
use krewos_web::login::{login_page_html, login_page_with_sun_html};
use krewos_web::orrery::{ORRERY_LOADER_NOSCRIPT_CSS, orrery_loader_html};
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;

fn orrery_js() -> &'static str {
    SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "62_orrery.js")
        .map(|(_, src)| *src)
        .expect("62_orrery.js module")
}

#[test]
fn orrery_loader_renders_eclipse_horizon_markup_with_helios_hue_and_progressbar() {
    let html = orrery_loader_html(28);
    assert!(
        html.contains("class=\"orrery-loader\"")
            && html.contains("data-orrery-loader")
            && html.contains("data-state=\"veil\"")
            && html.contains("--sigil-hue:28;"),
        "loader veil must carry Helios hue and start in veil state: {html}"
    );
    assert!(
        html.contains("role=\"status\"")
            && html.contains("aria-live=\"polite\"")
            && html.contains("class=\"orrery-loader__eclipse\"")
            && html.contains("orrery-loader__ring--outer")
            && html.contains("orrery-loader__ring--inner")
            && html.contains("orrery-loader__corona")
            && html.contains("orrery-loader__core")
            && html.contains("class=\"orrery-loader__wordmark\"")
            && html.contains(">KrewOS<"),
        "Eclipse & Horizon emblem and KrewOS wordmark must be present: {html}"
    );
    assert!(
        html.contains("role=\"progressbar\"")
            && html.contains("aria-valuemin=\"0\"")
            && html.contains("aria-valuemax=\"100\"")
            && html.contains("aria-valuenow=\"0\"")
            && html.contains("data-orrery-loader-bar")
            && html.contains("data-orrery-loader-fill")
            && html.contains("orrery-loader__comet")
            && html.contains("data-orrery-loader-label")
            && html.contains("data-orrery-loader-pct")
            && html.contains(">0%<")
            && html.contains("<noscript>")
            && html.contains("orrery-loader__error")
            && html.contains("WebGL2 and JavaScript are required"),
        "luminous filament progress bar, telemetry, and fail-closed noscript notice must be rendered: {html}"
    );
}

#[test]
fn login_page_includes_orrery_loader_and_noscript_requirement_while_cosmos_fragment_omits_it() {
    let default_login = login_page_html(None, "");
    assert!(
        default_login.contains("data-orrery-loader")
            && default_login.contains("--sigil-hue:180;")
            && default_login.contains("<noscript><style>")
            && default_login.contains(ORRERY_LOADER_NOSCRIPT_CSS)
            && !ORRERY_LOADER_NOSCRIPT_CSS.contains(".orrery-loader{display:none"),
        "login page must embed SSR veil + noscript fail-closed error reveal (no 2D fallback): {default_login}"
    );

    let custom_sun = Persona::new(
        "helios",
        PersonaTraits {
            hue: Hue::try_from(42).expect("hue"),
            energy: TraitLevel::try_from(70).expect("energy"),
            warmth: TraitLevel::try_from(75).expect("warmth"),
            rigor: TraitLevel::try_from(60).expect("rigor"),
            body: None,
            moons: None,
            variant: None,
        },
    );
    let themed_login = login_page_with_sun_html(None, "", Some(&custom_sun));
    let loader_slice = &themed_login[themed_login
        .find("data-orrery-loader")
        .expect("loader on themed login")..];
    assert!(
        loader_slice.contains("--sigil-hue:42;"),
        "loader must adopt primary agent hue on /login: {loader_slice}"
    );

    // `/ui/cosmos` fragment navigation must NOT re-insert the full-page loader veil.
    let fragment = cosmos_html(&ShellBootstrap::default());
    assert!(
        !fragment.contains("data-orrery-loader"),
        "cosmos fragment must not embed the boot loader veil: {fragment}"
    );
}

#[test]
fn orrery_loader_css_defines_eclipse_horizon_states_and_compositor_motion() {
    for needle in [
        ".orrery-loader {",
        ".orrery-loader__stage {",
        ".orrery-loader[data-stage=\"visible\"] .orrery-loader__stage",
        ".orrery-loader[data-state=\"complete\"]",
        ".orrery-loader[data-state=\"exiting\"]",
        ".orrery-loader[data-state=\"fast-exit\"]",
        ".orrery-loader[data-state=\"unsupported\"]",
        ".orrery-loader__error",
        ".orrery-loader__eclipse",
        ".orrery-loader__ring--outer",
        ".orrery-loader__ring--inner",
        ".orrery-loader__corona",
        ".orrery-loader__core",
        ".orrery-loader__track",
        ".orrery-loader__fill",
        ".orrery-loader__comet",
        "font-variant-numeric: tabular-nums",
    ] {
        assert!(
            APP_CSS.contains(needle),
            "APP_CSS missing Eclipse & Horizon loader rule: {needle}"
        );
    }
}

#[test]
fn orrery_js_owns_async_shader_precompiler_and_loader_lifecycle() {
    let js = orrery_js();
    for needle in [
        "warmShaders",
        "compileAsync",
        "acquireWebGL2Context",
        "data-orrery-loader",
        "data-orrery-loader-bar",
        "data-orrery-loader-label",
        "data-orrery-loader-pct",
        "GRACE_MS = 280",
        "MIN_VISIBLE_MS = 400",
        "COMPLETE_PULSE_MS = 140",
        "SAFETY_TIMEOUT_MS = 45000",
        "Promise.all",
        "Loading renderer…",
        "Igniting deep sky…",
        "Weaving orbital dust…",
        "Scattering asteroid belt…",
        "Forging celestial bodies…",
        "Tuning resonance arcs…",
        "Calibrating atmosphere…",
        "failOrreryLoader",
        "WebGL2 is required to run KrewOS.",
    ] {
        assert!(
            js.contains(needle),
            "62_orrery.js missing shader preloader contract token: {needle}"
        );
    }
    assert!(
        !js.contains("webglAvailable"),
        "62_orrery.js must reuse a single WebGL2 context via acquireWebGL2Context instead of a throwaway probe context"
    );
    assert!(
        !js.contains("releaseOrreryLoader"),
        "62_orrery.js must fail closed instead of releasing the veil to a 2D fallback"
    );
}

//! The vendored Three.js build behind the cosmos's WebGL orrery and its SSR shader preloading veil.
//!
//! The page never depends on WebGL: the field is complete HTML, `<noscript>` hides the preloading
//! veil when JavaScript is disabled, and the shell script loads Three.js on demand (`import()`) to
//! pre-compile all 9 procedural GLSL shaders asynchronously before revealing the live 3D sky.

use leptos::prelude::*;

use crate::ssr_render::ssr_render_to_html;

/// Upstream release vendored in `assets/vendor/three/` (MIT, see `LICENSE` there).
pub const THREE_VERSION: &str = "0.186.1";

/// ES module the script imports; it imports [`THREE_CORE_PATH`] by the relative specifier
/// `./three.core.js`, so both must share a directory.
pub const THREE_MODULE_PATH: &str = "/vendor/three-0.186.1/three.module.js";
pub const THREE_CORE_PATH: &str = "/vendor/three-0.186.1/three.core.js";

pub const THREE_MODULE_JS: &str = include_str!("../assets/vendor/three/three.module.js");
pub const THREE_CORE_JS: &str = include_str!("../assets/vendor/three/three.core.js");
pub const THREE_LICENSE: &str = include_str!("../assets/vendor/three/LICENSE");

/// Inline `<noscript>` stylesheet rule that hides the SSR shader preloader when JS is unavailable.
pub const ORRERY_LOADER_NOSCRIPT_CSS: &str = ".orrery-loader{display:none!important}";

/// Server-rendered Eclipse & Horizon shader preloading veil.
///
/// Painted on first byte in pure abyssal `--void` so the user never sees a flash of unshaded UI
/// or a main-thread shader freeze. Hidden automatically via `<noscript>` when JavaScript is off.
pub fn orrery_loader(sun_hue: u16) -> impl IntoView + use<> {
    view! {
        <div
            class="orrery-loader"
            data-orrery-loader
            data-state="veil"
            style=format!("--sigil-hue:{sun_hue};")
            role="status"
            aria-live="polite"
            aria-label="Loading cosmos"
        >
            <div class="orrery-loader__ambient" aria-hidden="true"></div>
            <div class="orrery-loader__stage" data-orrery-loader-stage>
                <div class="orrery-loader__eclipse" aria-hidden="true">
                    <span class="orrery-loader__corona"></span>
                    <span class="orrery-loader__ring orrery-loader__ring--outer"></span>
                    <span class="orrery-loader__ring orrery-loader__ring--inner"></span>
                    <span class="orrery-loader__core"></span>
                </div>
                <p class="orrery-loader__wordmark">"KrewOS"</p>
                <div
                    class="orrery-loader__track"
                    role="progressbar"
                    aria-label="Shader compilation progress"
                    aria-valuemin="0"
                    aria-valuemax="100"
                    aria-valuenow="0"
                    data-orrery-loader-bar
                >
                    <div class="orrery-loader__fill" data-orrery-loader-fill></div>
                    <div class="orrery-loader__comet-rail" aria-hidden="true">
                        <span class="orrery-loader__comet"></span>
                    </div>
                </div>
                <div class="orrery-loader__meta">
                    <span class="orrery-loader__label" data-orrery-loader-label>
                        "Initializing observatory…"
                    </span>
                    <span class="orrery-loader__pct" data-orrery-loader-pct>"0%"</span>
                </div>
            </div>
        </div>
    }
}

/// Rendered HTML string of [`orrery_loader`] (SSR contract tests).
pub fn orrery_loader_html(sun_hue: u16) -> String {
    ssr_render_to_html(move || orrery_loader(sun_hue))
}

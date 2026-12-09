//! The vendored Three.js build behind the cosmos's WebGL2 orrery and its SSR shader preloading veil.
//!
//! KrewOS strictly requires WebGL2 (no 2D fallback): `<noscript>` reveals an explicit WebGL2 &
//! JavaScript requirement notice inside the veil when scripts are disabled, and the shell script
//! loads Three.js on demand (`import()`) to pre-compile all 13 procedural GLSL shaders
//! asynchronously before revealing the live 3D sky.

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

/// Inline `<noscript>` stylesheet rule that reveals the WebGL2/JavaScript requirement notice inside
/// the veil instead of falling back to an unrendered 2D stage.
pub const ORRERY_LOADER_NOSCRIPT_CSS: &str = ".orrery-loader__ambient,.orrery-loader__stage{opacity:1;transform:none}.orrery-loader__track,.orrery-loader__meta{display:none}";

/// Server-rendered Eclipse & Horizon shader preloading veil.
///
/// Painted on first byte in pure abyssal `--void` so the user never sees a flash of unshaded UI
/// or a main-thread shader freeze. Fails closed when JavaScript or WebGL2 is unavailable.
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
                <noscript>
                    <p class="orrery-loader__error">
                        "WebGL2 and JavaScript are required to run KrewOS."
                    </p>
                </noscript>
            </div>
        </div>
    }
}

/// Rendered HTML string of [`orrery_loader`] (SSR contract tests).
pub fn orrery_loader_html(sun_hue: u16) -> String {
    ssr_render_to_html(move || orrery_loader(sun_hue))
}

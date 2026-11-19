//! The vendored Three.js build behind the cosmos's WebGL orrery.
//!
//! The page never depends on it: the field is complete HTML, and the shell script loads this
//! module on demand (`import()`) to paint the deep sky, the sun's corona and the rings around
//! the server-placed sigils. Both files are served by the runtime from the binary, under a
//! versioned path so browsers may cache them forever.

/// Upstream release vendored in `assets/vendor/three/` (MIT, see `LICENSE` there).
pub const THREE_VERSION: &str = "0.186.1";

/// ES module the script imports; it imports [`THREE_CORE_PATH`] by the relative specifier
/// `./three.core.js`, so both must share a directory.
pub const THREE_MODULE_PATH: &str = "/vendor/three-0.186.1/three.module.js";
pub const THREE_CORE_PATH: &str = "/vendor/three-0.186.1/three.core.js";

pub const THREE_MODULE_JS: &str = include_str!("../assets/vendor/three/three.module.js");
pub const THREE_CORE_JS: &str = include_str!("../assets/vendor/three/three.core.js");
pub const THREE_LICENSE: &str = include_str!("../assets/vendor/three/LICENSE");

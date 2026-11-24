//! The meridian: the hub as a line of glyph stations paired with Sora labels.
//!
//! Every station is an inert SVG glyph (pole star, orbits, nova) followed by an
//! [`inscription`] label in plain Sora (`data-inscription` on the wrapper).
//!
//! ```mermaid
//! flowchart TB
//!     P[pole star: Cosmos] --> O1[orbit: circle]
//!     O1 --> O2[orbit: circle]
//!     O2 --> N[nova: create]
//!     N --> A[new agent]
//!     N --> C[new circle]
//! ```

use std::f64::consts::TAU;
use std::fmt::Write;

use leptos::prelude::*;

use crate::persona::{Hue, fnv1a_64};

/// Where the runtime serves [`TEXT_FONT_TTF`], the face of everything meant to be read.
pub const TEXT_FONT_PATH: &str = "/fonts/sora.ttf";

/// "Sora" by the Sora Project Authors (SIL Open Font License 1.1, see `assets/fonts/`): wide and
/// geometric, readable at length.
pub const TEXT_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/sora.ttf");

/// Where the runtime serves [`MONO_FONT_TTF`], the fixed-width face for the terminal and code.
pub const MONO_FONT_PATH: &str = "/fonts/iosevka-term.ttf";

/// "Iosevka Term" by Belleve Invis (SIL Open Font License 1.1, see `assets/fonts/`): condensed
/// `0.5em` terminal monospace with exact box-drawing and symbol cell alignment.
pub const MONO_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/iosevka-term.ttf");

/// Shared `<svg>` attributes of every glyph: decorative, never focusable.
const GLYPH_OPEN: &str = "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\"";

/// Rays of the pole star used by [`POLE_GLYPH`] (a macro so `concat!` can splice the literal).
macro_rules! pole_rays {
    () => {
        concat!(
            "<path class=\"glyph__ray\" d=\"M0 -11L1.6 -1.6L11 0L1.6 1.6L0 11L-1.6 1.6L-11 0L-1.6 -1.6Z\"></path>",
            "<path class=\"glyph__ray glyph__ray--short\" d=\"M4.6 -4.6L1.3 0L4.6 4.6L0 1.3L-4.6 4.6L-1.3 0L-4.6 -4.6L0 -1.3Z\"></path>",
        )
    };
}

#[cfg(test)]
const POLE_RAYS: &str = pole_rays!();

/// Pole star (the Cosmos home): four long rays over four short diagonal ones.
pub const POLE_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--pole\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    pole_rays!(),
    "</svg>"
);

/// Where the runtime serves [`FAVICON_SVG`]; the shell's `<link rel="icon">` points here.
pub const FAVICON_PATH: &str = "/favicon.svg";

/// Browser tab icon and KrewOS emblem (`assets/logo.svg`): the 3D Orrery centered on Helios with
/// three inclined orbital rings and orbiting planets inside a dark rounded-square frame.
pub const FAVICON_SVG: &str = include_str!("../assets/logo.svg");

/// Nova (the create trigger): a four-point flare inside a faint halo.
pub const NOVA_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--nova\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8\"></circle>",
    "<path class=\"glyph__ray\" d=\"M0 -10Q1.4 -1.4 10 0Q1.4 1.4 0 10Q-1.4 1.4 -10 0Q-1.4 -1.4 0 -10Z\"></path>",
    "</svg>"
);

/// Newborn star (new agent): a core inside its first ring.
pub const SPARK_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--spark\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"7\"></circle>",
    "<circle class=\"glyph__core\" r=\"3.2\"></circle>",
    "</svg>"
);

/// Seed orbit (new circle): an empty orbit waiting for its moons.
pub const SEED_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--seed\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<g transform=\"rotate(-24)\">",
    "<ellipse class=\"orbit__path\" rx=\"10\" ry=\"4.2\"></ellipse>",
    "<circle class=\"glyph__core\" cx=\"10\" r=\"1.6\"></circle>",
    "<circle class=\"glyph__core\" cx=\"-10\" r=\"1.6\"></circle>",
    "</g>",
    "<circle class=\"glyph__core\" r=\"1.4\"></circle>",
    "</svg>"
);

/// Project Staircase (send): a 3-sided concave catenary solar sail tethered by 3 gossamer
/// nanofibers to a radial-glow micro-probe, oriented 45° up-right inside a static `<g>` frame
/// framed by an elliptical Orbital Chamber launch ring, with dual cross-fade canopy layers,
/// an isolated equilibrium breathe layer, and 3 laminar slip-stream trails.
pub const STAIRCASE_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--staircase staircase-icon\" ",
    "xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 28 28\" width=\"40\" height=\"40\" ",
    "fill=\"none\" aria-hidden=\"true\" focusable=\"false\">",
    "<defs>",
    "<linearGradient id=\"krewos-staircase-sail\" x1=\"0\" y1=\"-10\" x2=\"0\" y2=\"-24\" gradientUnits=\"userSpaceOnUse\">",
    "<stop class=\"staircase-sail-stop staircase-sail-stop--base\" offset=\"0%\" stop-color=\"currentColor\" stop-opacity=\"0.24\"/>",
    "<stop class=\"staircase-sail-stop staircase-sail-stop--mid\" offset=\"58%\" stop-color=\"currentColor\" stop-opacity=\"0.76\"/>",
    "<stop class=\"staircase-sail-stop staircase-sail-stop--tip\" offset=\"100%\" stop-color=\"#E0F2FE\" stop-opacity=\"0.98\"/>",
    "</linearGradient>",
    "<radialGradient id=\"krewos-staircase-probe-glow\" cx=\"0\" cy=\"0\" r=\"4.8\" gradientUnits=\"userSpaceOnUse\">",
    "<stop class=\"staircase-probe-stop staircase-probe-stop--inner\" offset=\"0%\" stop-color=\"#F8FAFC\" stop-opacity=\"0.95\"/>",
    "<stop class=\"staircase-probe-stop staircase-probe-stop--mid\" offset=\"38%\" stop-color=\"currentColor\" stop-opacity=\"0.62\"/>",
    "<stop class=\"staircase-probe-stop staircase-probe-stop--outer\" offset=\"100%\" stop-color=\"currentColor\" stop-opacity=\"0\"/>",
    "</radialGradient>",
    "<linearGradient id=\"krewos-staircase-trail\" x1=\"0\" y1=\"2\" x2=\"0\" y2=\"-26\" gradientUnits=\"userSpaceOnUse\">",
    "<stop offset=\"0%\" stop-color=\"currentColor\" stop-opacity=\"0\"/>",
    "<stop offset=\"55%\" stop-color=\"currentColor\" stop-opacity=\"0.68\"/>",
    "<stop class=\"staircase-sail-stop staircase-sail-stop--tip\" offset=\"100%\" stop-color=\"#E0F2FE\" stop-opacity=\"0.95\"/>",
    "</linearGradient>",
    "</defs>",
    "<g class=\"staircase-chamber-orbit\">",
    "<ellipse class=\"staircase-chamber-ring\" cx=\"14\" cy=\"14\" rx=\"12.6\" ry=\"6.4\" transform=\"rotate(-38 14 14)\" vector-effect=\"non-scaling-stroke\"/>",
    "</g>",
    "<g transform=\"translate(5.4 22.6) rotate(45)\">",
    "<g class=\"staircase-slip-trails\">",
    "<line class=\"staircase-trail staircase-trail--wing\" x1=\"-9.0\" y1=\"-13.2\" x2=\"-9.0\" y2=\"-26.2\" vector-effect=\"non-scaling-stroke\"/>",
    "<line class=\"staircase-trail staircase-trail--core\" x1=\"0\" y1=\"0.8\" x2=\"0\" y2=\"-27.0\" vector-effect=\"non-scaling-stroke\"/>",
    "<line class=\"staircase-trail staircase-trail--wing\" x1=\"9.0\" y1=\"-13.2\" x2=\"9.0\" y2=\"-26.2\" vector-effect=\"non-scaling-stroke\"/>",
    "</g>",
    "<g class=\"staircase-glide\">",
    "<g class=\"staircase-breathe\">",
    "<g class=\"staircase-rig\">",
    "<line class=\"staircase-fiber\" x1=\"0\" y1=\"0\" x2=\"-9.2\" y2=\"-13.2\" vector-effect=\"non-scaling-stroke\"/>",
    "<line class=\"staircase-fiber\" x1=\"0\" y1=\"0\" x2=\"9.2\" y2=\"-13.2\" vector-effect=\"non-scaling-stroke\"/>",
    "<line class=\"staircase-fiber staircase-fiber--center\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"-14.7\" vector-effect=\"non-scaling-stroke\"/>",
    "<path class=\"staircase-canopy staircase-canopy--dormant\" d=\"M -9.2 -13.2 Q -2.2 -17.8 0 -24.4 Q 2.2 -17.8 9.2 -13.2 Q 0 -16.2 -9.2 -13.2 Z\" vector-effect=\"non-scaling-stroke\"/>",
    "<path class=\"staircase-canopy staircase-canopy--lit\" d=\"M -9.2 -13.2 Q -2.2 -17.8 0 -24.4 Q 2.2 -17.8 9.2 -13.2 Q 0 -16.2 -9.2 -13.2 Z\" vector-effect=\"non-scaling-stroke\"/>",
    "<path class=\"staircase-crease\" d=\"M 0 -14.7 L 0 -23.9 M -4.6 -14.33 Q -1.6 -18.6 0 -23.9 M 4.6 -14.33 Q 1.6 -18.6 0 -23.9\" vector-effect=\"non-scaling-stroke\"/>",
    "<path class=\"staircase-rim\" d=\"M -9.2 -13.2 Q -2.2 -17.8 0 -24.4 Q 2.2 -17.8 9.2 -13.2\" vector-effect=\"non-scaling-stroke\"/>",
    "<path class=\"staircase-trailing-rim\" d=\"M -9.2 -13.2 Q 0 -16.2 9.2 -13.2\" vector-effect=\"non-scaling-stroke\"/>",
    "</g>",
    "<circle class=\"staircase-probe-halo\" cx=\"0\" cy=\"0\" r=\"4.8\"/>",
    "<circle class=\"staircase-probe\" cx=\"0\" cy=\"0\" r=\"1.3\"/>",
    "</g>",
    "</g>",
    "</g>",
    "</svg>"
);

/// Stop (interrupt in-flight turn): a crisp rounded square inside a quiet orbital halo.
pub const STOP_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--stop\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<rect class=\"glyph__core\" x=\"-4\" y=\"-4\" width=\"8\" height=\"8\" rx=\"1.8\"></rect>",
    "</svg>"
);

/// Frame (attach images): a window onto the sky, a star over a gentle horizon.
pub const FRAME_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--frame\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<rect class=\"glyph__frame\" x=\"-9\" y=\"-9\" width=\"18\" height=\"18\" rx=\"4.5\"></rect>",
    "<path class=\"glyph__horizon\" d=\"M-6 5.2Q-2.4 1.4 0.8 3.9Q3.6 2.2 6 4.4\"></path>",
    "<path class=\"glyph__ray\" d=\"M2.6 -7Q3.1 -3.9 6.2 -3.4Q3.1 -2.9 2.6 0.2Q2.1 -2.9 -1 -3.4Q2.1 -3.9 2.6 -7Z\"></path>",
    "</svg>"
);

/// Descent (jump to latest messages): a crisp downward arrow inside the circle.
pub const DESCENT_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--descent\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"glyph__arrow\" d=\"M0 -6.5L0 6.5M-5.2 1.3L0 6.5L5.2 1.3\"></path>",
    "</svg>"
);

/// Copy (duplicate an agent's reply): two overlapping sheets that yield to a checkmark once copied.
pub const COPY_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--copy\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"glyph__sheet-back\" d=\"M-3.5 4.5H-5.2A2.3 2.3 0 0 1 -7.5 2.2V-6.2A2.3 2.3 0 0 1 -5.2 -8.5H2A2.3 2.3 0 0 1 4.3 -6.2V-4.5\"></path>",
    "<rect class=\"glyph__sheet\" x=\"-3.5\" y=\"-4.5\" width=\"11\" height=\"13\" rx=\"2.3\"></rect>",
    "<path class=\"glyph__check\" d=\"M-5.5 0.5L-1.5 4.5L6 -4\"></path>",
    "</svg>"
);

/// Whisper: an arc from the sender's bead to the recipient's (hues from `--from-hue`/`--to-hue`).
pub const WHISPER_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--whisper\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"whisper-arc__path\" d=\"M-8 4Q0 -10 8 4\"></path>",
    "<circle class=\"whisper-arc__from\" cx=\"-8\" cy=\"4\" r=\"2.6\"></circle>",
    "<circle class=\"whisper-arc__to\" cx=\"8\" cy=\"4\" r=\"2.6\"></circle>",
    "</svg>"
);

/// Eclipse (sign out): a waning crescent inside a faint halo, closing the meridian thread.
pub const ECLIPSE_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--eclipse\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.2\"></circle>",
    "<path class=\"glyph__ray\" d=\"M2.4 -6A6.3 6.3 0 1 0 2.4 6A5 5 0 1 1 2.4 -6Z\"></path>",
    "</svg>"
);

/// Where the reverse proxy serves the interactive noVNC browser observatory.
pub const BROWSER_PATH: &str = "/browser/";

/// Browser observatory: a stellar compass needle tilted inside a faint halo.
pub const BROWSER_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--browser\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<g transform=\"rotate(38)\">",
    "<path class=\"glyph__ray\" d=\"M0 -9.6L2.4 0L1.25 0A1.25 1.25 0 0 0 -1.25 0L-2.4 0Z\"></path>",
    "<path class=\"glyph__ray glyph__ray--short\" d=\"M0 9.6L2.4 0L1.25 0A1.25 1.25 0 0 1 -1.25 0L-2.4 0Z\"></path>",
    "</g>",
    "</svg>"
);

/// Workspace archive: an astral folder prism with a four-point core inside a faint halo.
pub const WORKSPACE_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--workspace\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<path class=\"glyph__frame\" d=\"M-5.8 -4.4H-1.8L-0.4 -2.6H5.8A1.4 1.4 0 0 1 7.2 -1.2V4.4A1.4 1.4 0 0 1 5.8 5.8H-5.8A1.4 1.4 0 0 1 -7.2 4.4V-3A1.4 1.4 0 0 1 -5.8 -4.4Z\"></path>",
    "<path class=\"glyph__ray\" d=\"M0 -1.2L0.9 0.9L3 1.8L0.9 2.7L0 4.8L-0.9 2.7L-3 1.8L-0.9 0.9Z\"></path>",
    "</svg>"
);

/// Routines cadence: an orbital chronometer ring with clock hands and an apogee bead inside a faint halo.
pub const ROUTINES_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--routines\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<circle class=\"orbit__path\" r=\"5.6\"></circle>",
    "<path class=\"glyph__horizon\" d=\"M0 -3.4V0L2.5 1.6\"></path>",
    "<circle class=\"glyph__core\" cx=\"0\" cy=\"-8.5\" r=\"1.6\"></circle>",
    "</svg>"
);

/// Vault (encrypted secrets): a stellar keyhole shield inside a faint halo.
pub const VAULT_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--vault\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<path class=\"glyph__frame\" d=\"M0 -6.4L5.6 -3.8V1.2C5.6 4.4 3.2 6.5 0 7.4C-3.2 6.5 -5.6 4.4 -5.6 1.2V-3.8Z\"></path>",
    "<circle class=\"glyph__core\" cx=\"0\" cy=\"-1.1\" r=\"1.5\"></circle>",
    "<path class=\"glyph__horizon\" d=\"M0 0.4V3.4\"></path>",
    "</svg>"
);

/// Terminal console: an astral command prompt (`>_`) inside a rounded obsidian frame and faint halo.
pub const TERMINAL_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--terminal\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<rect class=\"glyph__frame\" x=\"-6.4\" y=\"-4.8\" width=\"12.8\" height=\"9.6\" rx=\"1.8\"></rect>",
    "<path class=\"glyph__horizon\" d=\"M-3.8 -2.1L-1.1 0L-3.8 2.1M0.5 2.1H3.8\"></path>",
    "</svg>"
);

/// Permissions governance: an equilibrium balance beam and central fulcrum inside a faint halo.
pub const PERMISSIONS_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--permissions\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<circle class=\"glyph__halo\" r=\"8.5\"></circle>",
    "<path class=\"glyph__frame\" d=\"M-5.8 -1.4H5.8M0 -5.6V4.8M-3.2 4.8H3.2\"></path>",
    "<circle class=\"glyph__core\" cx=\"-5.2\" cy=\"1.8\" r=\"1.4\"></circle>",
    "<circle class=\"glyph__core\" cx=\"5.2\" cy=\"1.8\" r=\"1.4\"></circle>",
    "</svg>"
);

/// Agent activity pulse: a crisp monochrome wireframe lightning/signal glyph (`stroke-width: 1.5`)
/// matching the wireframe language of Routines and Permissions.
pub const ACTIVITY_GLYPH: &str = concat!(
    "<svg class=\"meridian__glyph meridian__glyph--activity\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"glyph__activity\" d=\"M1.2 -8.2L-6.2 0.8H-0.4L-1.2 8.2L6.2 -0.8H0.4Z\"></path>",
    "</svg>"
);

const ORBIT_RX: f64 = 10.0;
const ORBIT_RY: f64 = 4.2;
const MAX_TILT_DEGREES: u64 = 60;
const MOON_RADIUS: f64 = 2.3;
/// Tilt of the ritual's seed orbit, matching [`SEED_GLYPH`].
const SEED_TILT_DEGREES: i64 = -24;

/// `span.inscription`: station label rendered in plain Sora with a `data-inscription` attribute.
pub fn inscription(label: String) -> impl IntoView {
    let plain = label.clone();
    view! {
        <span class="inscription" data-inscription=label>
            <span class="inscription__plain">{plain}</span>
        </span>
    }
}

/// Orbit glyph of a circle: a tilted orbit (tilt from `seed`) with one moon per member hue.
pub fn orbit_svg(seed: &str, moons: &[Hue]) -> String {
    let hash = fnv1a_64(seed.as_bytes());
    let tilt = (hash % (2 * MAX_TILT_DEGREES + 1)) as i64 - MAX_TILT_DEGREES as i64;
    let phase = ((hash >> 16) % 360) as f64 / 360.0 * TAU;
    let moons: Vec<(Option<&str>, bool, Hue)> =
        moons.iter().map(|hue| (None, false, *hue)).collect();
    orbit_with_moons(
        "meridian__glyph meridian__glyph--orbit",
        "",
        tilt,
        phase,
        &moons,
    )
}

/// Circle orbit on the meridian header while editing: keeps `seed`'s tilt and phase, with one
/// `data-moon-of` moon per roster agent (`data-chosen` on `chosen_ids`).
pub fn orbit_with_chosen_svg(seed: &str, agents: &[(&str, Hue)], chosen_ids: &[String]) -> String {
    let hash = fnv1a_64(seed.as_bytes());
    let tilt = (hash % (2 * MAX_TILT_DEGREES + 1)) as i64 - MAX_TILT_DEGREES as i64;
    let phase = ((hash >> 16) % 360) as f64 / 360.0 * TAU;
    let moons: Vec<(Option<&str>, bool, Hue)> = agents
        .iter()
        .map(|(id, hue)| (Some(*id), chosen_ids.iter().any(|c| c == id), *hue))
        .collect();
    orbit_with_moons(
        "meridian__glyph meridian__glyph--orbit",
        " data-circle-seed",
        tilt,
        phase,
        &moons,
    )
}

/// Seed orbit of the circle ritual: one moon per agent (`data-moon-of`), with the crew chief
/// (Helios, first agent) chosen by default and orbiters hidden until picked.
pub fn seed_orbit_svg(agents: &[(&str, Hue)]) -> String {
    let moons: Vec<(Option<&str>, bool, Hue)> = agents
        .iter()
        .enumerate()
        .map(|(idx, (id, hue))| (Some(*id), idx == 0, *hue))
        .collect();
    orbit_with_moons(
        "meridian__glyph meridian__glyph--orbit meridian__glyph--seed-orbit",
        " data-circle-seed",
        SEED_TILT_DEGREES,
        0.0,
        &moons,
    )
}

fn xml_attr_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn orbit_with_moons(
    class: &str,
    marker: &str,
    tilt: i64,
    phase: f64,
    moons: &[(Option<&str>, bool, Hue)],
) -> String {
    let mut svg = format!(
        "<svg class=\"{class}\"{marker} {GLYPH_OPEN}>\
         <g transform=\"rotate({tilt})\">\
         <ellipse class=\"orbit__path\" rx=\"{ORBIT_RX}\" ry=\"{ORBIT_RY}\"></ellipse>"
    );
    for (index, (agent_id, chosen, hue)) in moons.iter().enumerate() {
        let angle = phase + index as f64 * TAU / moons.len() as f64;
        let moon_of = agent_id.map_or_else(String::new, |id| {
            format!(" data-moon-of=\"{}\"", xml_attr_escape(id))
        });
        let chosen_attr = if *chosen { " data-chosen" } else { "" };
        let _ = write!(
            svg,
            "<circle class=\"orbit__moon\"{moon_of}{chosen_attr} cx=\"{:.2}\" cy=\"{:.2}\" r=\"{MOON_RADIUS}\" \
             style=\"--sigil-hue:{}\"></circle>",
            ORBIT_RX * angle.cos(),
            ORBIT_RY * angle.sin(),
            hue.get()
        );
    }
    svg.push_str("</g><circle class=\"orbit__core\" r=\"1.4\"></circle></svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hues(values: &[u16]) -> Vec<Hue> {
        values
            .iter()
            .map(|v| Hue::try_from(*v).expect("hue"))
            .collect()
    }

    #[test]
    fn orbit_is_an_inert_decorative_svg() {
        let svg = orbit_svg("t1", &hues(&[10, 200]));
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.contains("aria-hidden=\"true\""));
        assert!(svg.contains("class=\"meridian__glyph meridian__glyph--orbit\""));
        for forbidden in ["<a ", "<text", "href=", " on"] {
            assert!(!svg.contains(forbidden), "{forbidden}: {svg}");
        }
    }

    #[test]
    fn orbit_has_one_moon_per_member_with_its_hue() {
        let svg = orbit_svg("t1", &hues(&[10, 200, 359]));
        assert_eq!(svg.matches("class=\"orbit__moon\"").count(), 3);
        for hue in [10, 200, 359] {
            assert!(
                svg.contains(&format!("style=\"--sigil-hue:{hue}\"")),
                "{svg}"
            );
        }
        assert_eq!(orbit_svg("t1", &[]).matches("orbit__moon").count(), 0);
    }

    #[test]
    fn orbit_tilt_is_stable_per_seed_and_varies_across_seeds() {
        let moons = hues(&[10, 200]);
        assert_eq!(orbit_svg("t1", &moons), orbit_svg("t1", &moons));
        let tilts: std::collections::BTreeSet<String> = ["t1", "t2", "t3", "t4", "t5"]
            .iter()
            .map(|seed| orbit_svg(seed, &moons))
            .collect();
        assert!(tilts.len() > 1, "different circles get different orbits");
    }

    #[test]
    fn favicon_is_the_krewos_orrery_logo_and_pole_glyph_keeps_pole_rays() {
        assert!(
            FAVICON_SVG
                .starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 512 512\""),
            "{FAVICON_SVG}"
        );
        assert!(FAVICON_SVG.contains("id=\"heliosCore\""), "{FAVICON_SVG}");
        assert!(
            FAVICON_SVG.contains("fill=\"url(#heliosCore)\""),
            "{FAVICON_SVG}"
        );
        assert!(FAVICON_SVG.contains("id=\"orbitGold\""), "{FAVICON_SVG}");
        assert!(!FAVICON_SVG.contains("morganCore"), "{FAVICON_SVG}");
        assert!(!FAVICON_SVG.contains("<!--"), "{FAVICON_SVG}");
        assert!(POLE_GLYPH.contains(POLE_RAYS), "{POLE_GLYPH}");
    }

    #[test]
    fn orbit_moon_of_attribute_escapes_xml_special_chars() {
        let h = Hue::try_from(120u16).expect("hue");
        let svg = seed_orbit_svg(&[("a\"b<c>&'d", h)]);
        assert!(
            svg.contains("data-moon-of=\"a&quot;b&lt;c&gt;&amp;&#39;d\""),
            "expected XML-escaped data-moon-of attribute, got: {svg}"
        );
    }
}

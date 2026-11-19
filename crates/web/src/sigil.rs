//! Generative sigil: each agent is a celestial body drawn as an inline, inert SVG.
//!
//! Structure (star, ringed planet, banded giant or cratered moon; its size, ring, bands, craters,
//! and moons; how regular it is) comes from the persona seed and its rigor dial, through a
//! SplitMix64 stream seeded with FNV-1a, so an agent keeps its face forever. Its rank in the crew
//! bounds the kind: the first agent is the crew's star, every later one a planet or moon.
//! Hue, energy, and warmth never touch the geometry: they are CSS variables
//! ([`sigil_style_vars`]) that colour and animate the named layers, so genesis sliders morph a
//! sigil without a re-render. The markup carries no user text, links, or handlers.

use std::f64::consts::TAU;
use std::fmt::Write;

use crate::persona::Persona;
pub use krewos_domain::sigil::{
    CelestialBody, CrewRank, ORBIT_BASE_RADIUS, SigilShape, Surface, sigil_body,
};

/// Rendered box of a sigil; the geometry (`viewBox="-50 -50 100 100"`) is size-independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigilSize {
    /// Floating in the constellation field.
    Field,
    /// Genesis preview while the user shapes a new agent.
    Genesis,
    /// The large reacting sigil of a DM view.
    Intimate,
}

impl SigilSize {
    pub fn pixels(self) -> u16 {
        match self {
            Self::Field => 88,
            Self::Genesis => 144,
            Self::Intimate => 240,
        }
    }
}

const ORBIT_STEP: f64 = 4.0;
const SATELLITE_RADIUS: f64 = 46.0;
/// The light falls from the upper left: the terminator shadow sits lower right.
const LIGHT: (f64, f64) = (
    -std::f64::consts::FRAC_1_SQRT_2,
    -std::f64::consts::FRAC_1_SQRT_2,
);

/// Downward shift (field px) from the sigil box centre to the painted body's visual centre on
/// the orbit. The Kepler point targets the sphere in the viewBox; rings, bands, and the field
/// hoop pull the eye slightly lower.
pub fn field_orbit_pin_y(
    persona: &Persona,
    rank: CrewRank,
    world_scale: f64,
    field_rings: bool,
) -> f64 {
    let shape = SigilShape::from_persona(persona, rank);
    let px_per_unit = (SigilSize::Field.pixels() as f64 * world_scale) / 100.0;
    let mut shift = 0.0;
    if field_rings {
        shift += 3.5;
    }
    match shape.body() {
        CelestialBody::Ringed => {
            let tilt = match shape.surface() {
                Surface::Ring { tilt, .. } => tilt.abs(),
                _ => 0.0,
            };
            shift += 2.0 + px_per_unit * shape.radius() * 0.08 * tilt.to_radians().sin();
        }
        CelestialBody::Banded => {
            let compact = (1.0 - shape.radius() / 28.0).clamp(0.0, 1.0);
            shift += 2.0 + 2.5 * compact;
        }
        _ => {}
    }
    shift
}

/// Two-decimal coordinate without a negative zero, so the markup is byte-stable.
pub(crate) fn num(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    format!("{rounded:.2}")
}

fn pair(x: f64, y: f64) -> String {
    format!("{},{}", num(x), num(y))
}

/// Star-shaped corona: spike tips at the given radii, evenly spaced.
fn corona_path(tips: &[f64]) -> String {
    let step = TAU / tips.len() as f64;
    let points: Vec<String> = tips
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let angle = step * i as f64;
            pair(r * angle.sin(), -r * angle.cos())
        })
        .collect();
    format!("M{}Z", points.join(" L"))
}

/// A horizontal band of the disc of `radius`, between `top` and `bottom`.
fn band_path(radius: f64, top: f64, bottom: f64) -> String {
    let top = top.clamp(-radius + 0.5, radius - 0.5);
    let bottom = bottom.clamp(-radius + 0.5, radius - 0.5);
    let half = |y: f64| (radius * radius - y * y).max(0.0).sqrt();
    let (x1, x2) = (half(top), half(bottom));
    let r = num(radius);
    format!(
        "M{} L{} A{r} {r} 0 0 1 {} L{} A{r} {r} 0 0 1 {}Z",
        pair(-x1, top),
        pair(x1, top),
        pair(x2, bottom),
        pair(-x2, bottom),
        pair(-x1, top)
    )
}

/// Night side of the disc: the disc minus a copy shifted toward the light by `offset`.
fn shade_path(radius: f64, offset: f64) -> String {
    let (ux, uy) = LIGHT;
    let (mx, my) = (ux * offset / 2.0, uy * offset / 2.0);
    let chord = (radius * radius - (offset / 2.0).powi(2)).max(0.0).sqrt();
    let (vx, vy) = (-uy, ux);
    let (p1x, p1y) = (mx - vx * chord, my - vy * chord);
    let (p2x, p2y) = (mx + vx * chord, my + vy * chord);
    let r = num(radius);
    format!(
        "M{} A{r} {r} 0 1 1 {} A{r} {r} 0 0 0 {}Z",
        pair(p2x, p2y),
        pair(p1x, p1y),
        pair(p2x, p2y)
    )
}

/// Inline SVG for `persona` of `rank` at `size` (`aria-hidden`: the agent's name is the
/// accessible label).
pub fn sigil_svg(persona: &Persona, rank: CrewRank, size: SigilSize) -> String {
    let shape = SigilShape::from_persona(persona, rank);
    let px = size.pixels();
    let radius = shape.radius();
    let r = num(radius);
    let mut svg = format!(
        "<svg class=\"sigil__svg\" data-body=\"{}\" viewBox=\"-50 -50 100 100\" width=\"{px}\" \
         height=\"{px}\" aria-hidden=\"true\" focusable=\"false\">",
        shape.body().name()
    );
    svg.push_str("<g class=\"sigil__ripples\">");
    for _ in 0..2 {
        svg.push_str("<circle class=\"sigil__ripple\" r=\"12.00\"/>");
    }
    svg.push_str("</g><g class=\"sigil__rings\">");
    for (i, dash) in shape.orbits().iter().enumerate() {
        let orbit = ORBIT_BASE_RADIUS + ORBIT_STEP * i as f64;
        let _ = write!(
            svg,
            "<circle class=\"sigil__ring\" r=\"{}\" stroke-dasharray=\"{dash} {}\"/>",
            num(orbit),
            dash + 3
        );
    }
    for (x, y, moon) in shape.moons() {
        let _ = write!(
            svg,
            "<circle class=\"sigil__moon\" cx=\"{}\" cy=\"{}\" r=\"{}\"/>",
            num(*x),
            num(*y),
            num(*moon)
        );
    }
    svg.push_str("</g><g class=\"sigil__body\">");
    match shape.surface() {
        Surface::Corona(tips) => {
            let _ = write!(
                svg,
                "<path class=\"sigil__corona\" d=\"{}\"/><circle class=\"sigil__halo\" r=\"{}\"/>",
                corona_path(tips),
                num(radius + 3.0)
            );
        }
        Surface::Ring { tilt, rx, ry } => {
            let _ = write!(
                svg,
                "<path class=\"sigil__ring-back\" transform=\"rotate({})\" \
                 d=\"M{} A{} {} 0 0 1 {}\"/>",
                num(*tilt),
                pair(-rx, 0.0),
                num(*rx),
                num(*ry),
                pair(*rx, 0.0)
            );
        }
        Surface::Bands { .. } | Surface::Craters(_) => {}
    }
    let _ = write!(
        svg,
        "<g class=\"sigil__core\"><circle class=\"sigil__sphere\" r=\"{r}\"/>"
    );
    match shape.surface() {
        Surface::Bands { edges, tilt } => {
            let _ = write!(svg, "<g transform=\"rotate({})\">", num(*tilt));
            for (top, bottom) in edges {
                let _ = write!(
                    svg,
                    "<path class=\"sigil__band\" d=\"{}\"/>",
                    band_path(radius, *top, *bottom)
                );
            }
            svg.push_str("</g>");
        }
        Surface::Craters(craters) => {
            for (x, y, crater) in craters {
                let _ = write!(
                    svg,
                    "<circle class=\"sigil__crater\" cx=\"{}\" cy=\"{}\" r=\"{}\"/>",
                    num(*x),
                    num(*y),
                    num(*crater)
                );
            }
        }
        Surface::Corona(_) | Surface::Ring { .. } => {}
    }
    if shape.body() != CelestialBody::Star {
        let _ = write!(
            svg,
            "<path class=\"sigil__shade\" d=\"{}\"/>",
            shade_path(radius, radius * shape.shade())
        );
    }
    let (lx, ly) = (LIGHT.0 * radius * 0.45, LIGHT.1 * radius * 0.45);
    let _ = write!(
        svg,
        "<ellipse class=\"sigil__glint\" cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" \
         transform=\"rotate(-45 {})\"/></g>",
        num(lx),
        num(ly),
        num(radius * 0.3),
        num(radius * 0.17),
        pair(lx, ly)
    );
    if let Surface::Ring { tilt, rx, ry } = shape.surface() {
        let _ = write!(
            svg,
            "<path class=\"sigil__ring-front\" transform=\"rotate({})\" \
             d=\"M{} A{} {} 0 0 1 {}\"/>",
            num(*tilt),
            pair(*rx, 0.0),
            num(*rx),
            num(*ry),
            pair(-rx, 0.0)
        );
    }
    svg.push_str("</g><g class=\"sigil__orbit\">");
    let _ = write!(
        svg,
        "<circle class=\"sigil__satellite\" cy=\"{}\" r=\"2.50\"/>",
        num(-SATELLITE_RADIUS)
    );
    svg.push_str("</g><g class=\"sigil__dream\">");
    for (x, y, r) in *shape.motes() {
        let _ = write!(
            svg,
            "<circle class=\"sigil__mote\" cx=\"{}\" cy=\"{}\" r=\"{}\"/>",
            num(x),
            num(y),
            num(r)
        );
    }
    svg.push_str("</g></svg>");
    svg
}

/// Inline style carrying the continuous dials (`--sigil-hue` in degrees, the rest in `0..=1`).
pub fn sigil_style_vars(persona: &Persona) -> String {
    format!(
        "--sigil-hue:{};--sigil-energy:{:.2};--sigil-warmth:{:.2};--sigil-rigor:{:.2}",
        persona.hue().get(),
        persona.energy().unit(),
        persona.warmth().unit(),
        persona.rigor().unit()
    )
}

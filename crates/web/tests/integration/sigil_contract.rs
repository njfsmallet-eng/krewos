//! Generative sigil: deterministic SVG identity per persona, safe to inline in SSR.

use krewos_web::persona::{Persona, PersonaTraits};
use krewos_web::sigil::{
    CelestialBody, CrewRank, SigilSize, sigil_body, sigil_style_vars, sigil_svg,
};

fn persona(seed: &str, rigor: u8) -> Persona {
    let traits: PersonaTraits = serde_json::from_value(serde_json::json!({
        "hue": 210, "energy": 80, "warmth": 35, "rigor": rigor
    }))
    .expect("traits");
    Persona::new(seed, traits)
}

/// Every number in the SVG markup (attributes and path data).
/// A crew of 64: the first agent is its sun, every other one circles it.
fn rank(i: usize) -> CrewRank {
    if i == 0 {
        CrewRank::Sun
    } else {
        CrewRank::Orbiter
    }
}

fn numbers(svg: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in svg.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == '.' || (ch == '-' && current.is_empty()) {
            current.push(ch);
        } else {
            if current.chars().any(|c| c.is_ascii_digit()) {
                out.push(current.parse().expect("number"));
            }
            current.clear();
        }
    }
    out
}

#[test]
fn same_persona_renders_the_same_sigil() {
    let nova = persona("nova", 90);
    assert_eq!(
        sigil_svg(&nova, CrewRank::Orbiter, SigilSize::Field),
        sigil_svg(&nova, CrewRank::Orbiter, SigilSize::Field)
    );
}

#[test]
fn seed_and_rigor_shape_the_structure() {
    let nova = sigil_svg(&persona("nova", 90), CrewRank::Orbiter, SigilSize::Field);
    assert_ne!(
        nova,
        sigil_svg(&persona("rook", 90), CrewRank::Orbiter, SigilSize::Field)
    );
    assert_ne!(
        nova,
        sigil_svg(&persona("nova", 10), CrewRank::Orbiter, SigilSize::Field),
        "low rigor roughens the body"
    );
}

#[test]
fn hue_energy_and_warmth_are_css_variables_not_geometry() {
    let a = persona("nova", 90);
    let mut b_traits = a.traits();
    b_traits.hue = 5.try_into().expect("hue");
    b_traits.energy = 1.try_into().expect("energy");
    b_traits.warmth = 99.try_into().expect("warmth");
    let b = Persona::new(a.seed(), b_traits);
    assert_eq!(
        sigil_svg(&a, CrewRank::Orbiter, SigilSize::Field),
        sigil_svg(&b, CrewRank::Orbiter, SigilSize::Field),
        "slider previews morph through CSS, never through a re-render"
    );
    assert_eq!(
        sigil_style_vars(&a),
        "--sigil-hue:210;--sigil-energy:0.80;--sigil-warmth:0.35;--sigil-rigor:0.90"
    );
}

#[test]
fn every_kind_of_celestial_body_is_reachable_and_named_in_the_markup() {
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..64 {
        let p = persona(&format!("agent-{i}"), 50);
        let body = sigil_body(&p, rank(i));
        let svg = sigil_svg(&p, rank(i), SigilSize::Field);
        assert!(
            svg.contains(&format!("data-body=\"{}\"", body.name())),
            "{svg}"
        );
        seen.insert(body.name());
    }
    let all: std::collections::BTreeSet<&str> =
        CelestialBody::ALL.iter().map(|b| b.name()).collect();
    assert_eq!(seen, all, "every kind appears across a crew");
}

#[test]
fn each_kind_draws_its_own_features() {
    for i in 0..64 {
        let p = persona(&format!("agent-{i}"), 50);
        let svg = sigil_svg(&p, rank(i), SigilSize::Field);
        let count = |class: &str| svg.matches(&format!("class=\"{class}\"")).count();
        match sigil_body(&p, rank(i)) {
            CelestialBody::Star => {
                assert_eq!(count("sigil__corona"), 1, "{svg}");
                assert_eq!(count("sigil__shade"), 0, "a star shines on its own: {svg}");
            }
            CelestialBody::Ringed => {
                assert_eq!(count("sigil__ring-back"), 1, "{svg}");
                assert_eq!(count("sigil__ring-front"), 1, "{svg}");
                assert_eq!(count("sigil__shade"), 1, "{svg}");
            }
            CelestialBody::Banded => {
                assert!(count("sigil__band") >= 3, "{svg}");
                assert_eq!(count("sigil__shade"), 1, "{svg}");
            }
            CelestialBody::Cratered => {
                assert!(count("sigil__crater") >= 3, "{svg}");
                assert_eq!(count("sigil__shade"), 1, "{svg}");
            }
        }
        assert!(count("sigil__moon") <= 2, "{svg}");
    }
}

#[test]
fn markup_has_named_layers_and_stays_inside_the_view_box() {
    for seed in ["nova", "rook", "iris", "vex", "kai"] {
        for (rigor, rank) in [0, 50, 100]
            .into_iter()
            .flat_map(|rigor| [(rigor, CrewRank::Sun), (rigor, CrewRank::Orbiter)])
        {
            let svg = sigil_svg(&persona(seed, rigor), rank, SigilSize::Intimate);
            for layer in [
                "sigil__rings",
                "sigil__body",
                "sigil__core",
                "sigil__orbit",
                "sigil__dream",
                "sigil__ripples",
            ] {
                assert!(
                    svg.contains(&format!("class=\"{layer}\"")),
                    "{layer} in {svg}"
                );
            }
            assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
            let geometry = svg.split_once('>').map_or("", |(_, body)| body);
            for n in numbers(geometry) {
                assert!(n.is_finite() && n.abs() <= 50.0, "{n} in {svg}");
            }
        }
    }
}

#[test]
fn markup_is_inert_and_carries_no_user_text() {
    let svg = sigil_svg(
        &persona("nova-secret-name", 40),
        CrewRank::Orbiter,
        SigilSize::Genesis,
    );
    assert!(!svg.contains("<script"));
    assert!(!svg.contains(" on"), "no event handler attributes: {svg}");
    assert!(!svg.contains("href"));
    assert!(!svg.contains("nova-secret-name"));
    assert!(svg.contains("aria-hidden=\"true\""));
}

#[test]
fn sizes_only_change_the_rendered_box() {
    let nova = persona("nova", 90);
    let field = sigil_svg(&nova, CrewRank::Orbiter, SigilSize::Field);
    let intimate = sigil_svg(&nova, CrewRank::Orbiter, SigilSize::Intimate);
    assert_ne!(field, intimate);
    let strip = |svg: &str| svg.split_once('>').map(|(_, body)| body.to_string());
    assert_eq!(strip(&field), strip(&intimate));
}

/// Sigils must never reshuffle across releases: an agent keeps its face forever.
#[test]
fn nova_sigil_matches_the_golden_file() {
    let svg = sigil_svg(&persona("nova", 90), CrewRank::Orbiter, SigilSize::Field);
    assert_eq!(svg, include_str!("../fixtures/sigil_nova.svg").trim_end());
}

#[test]
fn the_crew_sun_is_always_a_star() {
    for i in 0..64 {
        let p = persona(&format!("agent-{i}"), 50);
        assert_eq!(
            sigil_body(&p, CrewRank::Sun),
            CelestialBody::Star,
            "agent-{i}"
        );
        let svg = sigil_svg(&p, CrewRank::Sun, SigilSize::Field);
        assert!(svg.contains("data-body=\"star\""), "{svg}");
    }
}

#[test]
fn an_orbiter_is_never_a_star_and_every_planet_kind_still_appears() {
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..64 {
        let p = persona(&format!("agent-{i}"), 50);
        let body = sigil_body(&p, CrewRank::Orbiter);
        assert_ne!(body, CelestialBody::Star, "agent-{i}");
        seen.insert(body.name());
    }
    assert_eq!(
        seen,
        ["banded", "cratered", "ringed"].into_iter().collect(),
        "every planet kind appears across a crew"
    );
}

#[test]
fn the_first_of_the_roster_is_the_sun() {
    assert_eq!(CrewRank::of_roster_index(0), CrewRank::Sun);
    for index in 1..12 {
        assert_eq!(CrewRank::of_roster_index(index), CrewRank::Orbiter);
    }
}

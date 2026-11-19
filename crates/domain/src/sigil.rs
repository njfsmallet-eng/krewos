//! Deterministic celestial geometry and rank rules for agent sigils.
//!
//! Structure (star, ringed planet, banded giant, or cratered moon; its size, ring, bands, craters,
//! and moons; how regular it is) comes from the persona seed and its rigor dial, through a
//! SplitMix64 stream seeded with FNV-1a, so an agent keeps its face forever. Its rank in the crew
//! bounds the kind: the first agent is the crew's star, every later one a planet or moon.

use std::f64::consts::TAU;
use std::num::NonZeroU64;

use crate::persona::{MoonCount, Persona, PlanetBody, TraitLevel, fnv1a_64};

/// Base orbital ring radius in sigil viewBox coordinates (`-50..=50`).
pub const ORBIT_BASE_RADIUS: f64 = 38.0;
const MAX_BANDS: usize = 5;
const MAX_CRATERS: usize = 7;
const MAX_ORBITS: usize = 2;

const fn non_zero(n: u64) -> NonZeroU64 {
    match NonZeroU64::new(n) {
        Some(v) => v,
        None => NonZeroU64::MIN,
    }
}

const N2: NonZeroU64 = non_zero(2);
const N3: NonZeroU64 = non_zero(3);
const N_BODIES: NonZeroU64 = non_zero(CelestialBody::ALL.len() as u64);
const N5: NonZeroU64 = non_zero(5);
const N9: NonZeroU64 = non_zero(9);
const N_MOONS: NonZeroU64 = non_zero((MoonCount::MAX as u64) + 1);

/// Kind of celestial body an agent is, fixed by its seed and its [`CrewRank`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CelestialBody {
    /// A self-luminous star crowned by a corona.
    Star,
    /// A planet girdled by a tilted ring.
    Ringed,
    /// A gas giant striped with cloud bands.
    Banded,
    /// A rocky moon pitted with craters.
    Cratered,
}

impl CelestialBody {
    pub const ALL: [Self; 4] = [Self::Star, Self::Ringed, Self::Banded, Self::Cratered];
    /// Every kind an orbiter may be.
    pub const PLANETS: [Self; 3] = [Self::Ringed, Self::Banded, Self::Cratered];

    /// `data-body` value, so CSS can light each kind its own way.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Star => "star",
            Self::Ringed => "ringed",
            Self::Banded => "banded",
            Self::Cratered => "cratered",
        }
    }

    /// Convert an orbiter's celestial body into its [`PlanetBody`] archetype (`None` for [`Self::Star`]).
    #[must_use]
    pub fn as_planet_body(self) -> Option<PlanetBody> {
        match self {
            Self::Star => None,
            Self::Ringed => Some(PlanetBody::Ringed),
            Self::Banded => Some(PlanetBody::Banded),
            Self::Cratered => Some(PlanetBody::Cratered),
        }
    }
}

impl From<PlanetBody> for CelestialBody {
    fn from(planet: PlanetBody) -> Self {
        match planet {
            PlanetBody::Ringed => Self::Ringed,
            PlanetBody::Banded => Self::Banded,
            PlanetBody::Cratered => Self::Cratered,
        }
    }
}

/// An agent's place in its crew, which bounds the kind of body it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrewRank {
    /// The first agent of the roster: the crew's star, at the centre of the field's orbit.
    Sun,
    /// Every later agent: a planet or moon circling the sun, never a star.
    Orbiter,
}

impl CrewRank {
    /// Rank of the agent at `index` in roster order (oldest first).
    #[must_use]
    pub fn of_roster_index(index: usize) -> Self {
        if index == 0 { Self::Sun } else { Self::Orbiter }
    }

    /// `data-genesis-rank` / `rank=` value.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sun => "sun",
            Self::Orbiter => "orbiter",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        [Self::Sun, Self::Orbiter]
            .into_iter()
            .find(|rank| rank.name() == trimmed)
    }
}

/// `SplitMix64`: tiny, well-distributed, and identical on every platform (matching `62_orrery.js`).
pub(crate) struct SplitMix64(pub(crate) u64);

impl SplitMix64 {
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub(crate) fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[-1, 1)`.
    pub(crate) fn signed(&mut self) -> f64 {
        self.unit() * 2.0 - 1.0
    }

    pub(crate) fn below(&mut self, n: NonZeroU64) -> u64 {
        self.next_u64() % n
    }

    /// Uniform in `[low, high)`.
    pub(crate) fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }
}

/// Stack-allocated orbiter surface features used during morphology search without heap allocation.
enum StackOrbiterSurface {
    Ring {
        tilt: f64,
        rx: f64,
        ry: f64,
    },
    Bands {
        edges: [(f64, f64); MAX_BANDS],
        len: usize,
        tilt: f64,
    },
    Craters {
        items: [(f64, f64, f64); MAX_CRATERS],
        len: usize,
    },
}

pub(crate) struct OrbiterCore {
    pub(crate) body: PlanetBody,
    radius: f64,
    surface: StackOrbiterSurface,
    shade: f64,
    orbits: [u64; MAX_ORBITS],
    orbit_len: usize,
    pub(crate) moon_count: MoonCount,
    rng: SplitMix64,
}

fn orbiter_planet_body_from_hash(hash: u64, rng: &mut SplitMix64) -> PlanetBody {
    match rng.below(N_BODIES) {
        0 => PlanetBody::ALL[((hash >> 32) % (PlanetBody::ALL.len() as u64)) as usize],
        1 => PlanetBody::Ringed,
        2 => PlanetBody::Banded,
        _ => PlanetBody::Cratered,
    }
}

/// Shared zero-allocation RNG progression for an orbiter up through its moon count.
pub(crate) fn draw_orbiter_core(seed: &str, rigor: TraitLevel) -> OrbiterCore {
    draw_orbiter_core_from_hash(fnv1a_64(seed.as_bytes()), rigor)
}

pub(crate) fn draw_orbiter_core_from_hash(hash: u64, rigor: TraitLevel) -> OrbiterCore {
    let mut rng = SplitMix64(hash);
    let body = orbiter_planet_body_from_hash(hash, &mut rng);
    let looseness = f64::from(TraitLevel::MAX - rigor.get()) / f64::from(TraitLevel::MAX);
    let (radius, surface) = match body {
        PlanetBody::Ringed => {
            let radius = rng.between(15.5, 18.0);
            let surface = StackOrbiterSurface::Ring {
                tilt: rng.between(-28.0, 28.0),
                rx: radius * rng.between(1.75, 2.0),
                ry: radius * rng.between(0.32, 0.5),
            };
            (radius, surface)
        }
        PlanetBody::Banded => {
            let radius = rng.between(22.0, 27.0);
            let count = (3 + rng.below(N3) as usize).min(MAX_BANDS);
            let step = 2.0 * radius / (count as f64 + 1.0);
            let mut edges = [(0.0, 0.0); MAX_BANDS];
            for (i, slot) in edges.iter_mut().enumerate().take(count) {
                let centre =
                    -radius + step * (i as f64 + 1.0) + step * 0.35 * looseness * rng.signed();
                let half = step * (0.22 + 0.18 * looseness * rng.unit());
                *slot = (centre - half, centre + half);
            }
            let surface = StackOrbiterSurface::Bands {
                edges,
                len: count,
                tilt: rng.between(-18.0, 18.0),
            };
            (radius, surface)
        }
        PlanetBody::Cratered => {
            let radius = rng.between(21.0, 26.0);
            let count =
                (3 + rng.below(N2) as usize + (looseness * 3.0).round() as usize).min(MAX_CRATERS);
            let mut items = [(0.0, 0.0, 0.0); MAX_CRATERS];
            let mut len = 0usize;
            for _ in 0..count * 8 {
                if len == count {
                    break;
                }
                let r = radius * rng.between(0.1, 0.12 + 0.12 * (1.0 - looseness * 0.5));
                let reach = (radius - r - 1.5) * rng.unit().sqrt();
                let angle = rng.unit() * TAU;
                let (x, y) = (reach * angle.cos(), reach * angle.sin());
                let clear = items[..len].iter().all(|(cx, cy, cr)| {
                    ((cx - x).powi(2) + (cy - y).powi(2)).sqrt() > cr + r + 1.0
                });
                if clear {
                    items[len] = (x, y, r);
                    len += 1;
                }
            }
            (radius, StackOrbiterSurface::Craters { items, len })
        }
    };
    let shade = rng.between(0.45, 0.75);
    let orbit_len = (1 + rng.below(N2) as usize).min(MAX_ORBITS);
    let mut orbits = [0u64; MAX_ORBITS];
    for slot in orbits.iter_mut().take(orbit_len) {
        *slot = 2 + rng.below(N9);
    }
    let moons_raw = rng.below(N_MOONS) as u8;
    let moon_count = MoonCount::try_from(moons_raw).unwrap_or(MoonCount::ZERO);
    OrbiterCore {
        body,
        radius,
        surface,
        shade,
        orbits,
        orbit_len,
        moon_count,
        rng,
    }
}

/// Surface features of a celestial sigil, by kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Surface {
    /// Corona: alternating spike radii around the star.
    Corona(Vec<f64>),
    /// Ring tilt (degrees) and its radii along and across.
    Ring { tilt: f64, rx: f64, ry: f64 },
    /// Band edges (top, bottom) in body coordinates, and the band tilt (degrees).
    Bands { edges: Vec<(f64, f64)>, tilt: f64 },
    /// Craters `(x, y, r)`.
    Craters(Vec<(f64, f64, f64)>),
}

/// Deterministic geometry of an agent sigil in `viewBox="-50 -50 100 100"` coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct SigilShape {
    body: CelestialBody,
    radius: f64,
    surface: Surface,
    /// Depth of the terminator shadow, as the offset of the lit disc (fraction of the radius).
    shade: f64,
    orbits: Vec<u64>,
    moons: Vec<(f64, f64, f64)>,
    motes: [(f64, f64, f64); 3],
}

impl SigilShape {
    /// Compute the deterministic sigil geometry for `persona` at `rank`.
    #[must_use]
    pub fn from_persona(persona: &Persona, rank: CrewRank) -> Self {
        match rank {
            CrewRank::Orbiter => {
                let mut core = draw_orbiter_core(persona.seed(), persona.rigor());
                let surface = match core.surface {
                    StackOrbiterSurface::Ring { tilt, rx, ry } => Surface::Ring { tilt, rx, ry },
                    StackOrbiterSurface::Bands { edges, len, tilt } => Surface::Bands {
                        edges: edges[..len].to_vec(),
                        tilt,
                    },
                    StackOrbiterSurface::Craters { items, len } => {
                        Surface::Craters(items[..len].to_vec())
                    }
                };
                let orbits = core.orbits[..core.orbit_len].to_vec();
                let moons = draw_moons(&mut core.rng, core.moon_count.get());
                let motes = draw_motes(&mut core.rng);
                Self {
                    body: CelestialBody::from(core.body),
                    radius: core.radius,
                    surface,
                    shade: core.shade,
                    orbits,
                    moons,
                    motes,
                }
            }
            CrewRank::Sun => {
                let hash = fnv1a_64(persona.seed().as_bytes());
                let mut rng = SplitMix64(hash);
                let _seeded = rng.below(N_BODIES);
                let looseness =
                    f64::from(TraitLevel::MAX - persona.rigor().get()) / f64::from(TraitLevel::MAX);
                let radius = rng.between(16.0, 20.0);
                let spikes = 2 * (7 + rng.below(N5) as usize);
                let reach = rng.between(7.0, 11.0);
                let corona = (0..spikes)
                    .map(|i| {
                        let tip = if i % 2 == 0 { reach } else { reach * 0.35 };
                        radius + tip * (1.0 + 0.45 * looseness * rng.signed())
                    })
                    .collect();
                let shade = rng.between(0.45, 0.75);
                let orbits = (0..=rng.below(N2)).map(|_| 2 + rng.below(N9)).collect();
                let moon_count = rng.below(N_MOONS) as u8;
                let moons = draw_moons(&mut rng, moon_count);
                let motes = draw_motes(&mut rng);
                Self {
                    body: CelestialBody::Star,
                    radius,
                    surface: Surface::Corona(corona),
                    shade,
                    orbits,
                    moons,
                    motes,
                }
            }
        }
    }

    #[must_use]
    pub fn body(&self) -> CelestialBody {
        self.body
    }

    #[must_use]
    pub fn radius(&self) -> f64 {
        self.radius
    }

    #[must_use]
    pub fn surface(&self) -> &Surface {
        &self.surface
    }

    #[must_use]
    pub fn shade(&self) -> f64 {
        self.shade
    }

    #[must_use]
    pub fn orbits(&self) -> &[u64] {
        &self.orbits
    }

    #[must_use]
    pub fn moons(&self) -> &[(f64, f64, f64)] {
        &self.moons
    }

    #[must_use]
    pub fn motes(&self) -> &[(f64, f64, f64); 3] {
        &self.motes
    }
}

fn draw_moons(rng: &mut SplitMix64, moon_count: u8) -> Vec<(f64, f64, f64)> {
    (0..moon_count)
        .map(|_| {
            let angle = rng.unit() * TAU;
            (
                ORBIT_BASE_RADIUS * angle.cos(),
                ORBIT_BASE_RADIUS * angle.sin(),
                rng.between(2.2, 3.4),
            )
        })
        .collect()
}

fn draw_motes(rng: &mut SplitMix64) -> [(f64, f64, f64); 3] {
    let mut mote = || {
        let angle = rng.unit() * TAU;
        let radius = 12.0 + 20.0 * rng.unit();
        (radius * angle.cos(), radius * angle.sin(), 1.0 + rng.unit())
    };
    [mote(), mote(), mote()]
}

/// The celestial body a persona's sigil draws, fixed by its seed and its rank in the crew.
#[must_use]
pub fn sigil_body(persona: &Persona, rank: CrewRank) -> CelestialBody {
    match rank {
        CrewRank::Sun => CelestialBody::Star,
        CrewRank::Orbiter => {
            let hash = fnv1a_64(persona.seed().as_bytes());
            let mut rng = SplitMix64(hash);
            CelestialBody::from(orbiter_planet_body_from_hash(hash, &mut rng))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persona::{PersonaTraits, TraitLevel};

    #[test]
    fn sun_rank_always_produces_valid_star_corona_geometry() {
        for seed in ["helios", "nova", "", "agent#42"] {
            for rigor_raw in [0u8, 50, 100] {
                let mut traits = PersonaTraits::BALANCED;
                traits.rigor = TraitLevel::try_from(rigor_raw).expect("rigor");
                let persona = Persona::new(seed, traits);
                let shape = SigilShape::from_persona(&persona, CrewRank::Sun);
                assert_eq!(shape.body(), CelestialBody::Star);
                assert_eq!(shape.body().as_planet_body(), None);
                assert!(shape.radius().is_finite() && shape.radius() >= 16.0);
                assert!((0.45..0.75).contains(&shape.shade()));
                assert!((1..=2).contains(&shape.orbits().len()));
                assert!(shape.moons().len() <= usize::from(MoonCount::MAX));
                assert_eq!(shape.motes().len(), 3);
                match shape.surface() {
                    Surface::Corona(tips) => {
                        assert!((14..=22).contains(&tips.len()));
                        assert_eq!(tips.len() % 2, 0);
                        assert!(tips.iter().all(|r| r.is_finite() && *r > 0.0));
                    }
                    other => panic!("expected star corona surface, got {other:?}"),
                }
            }
        }
    }

    #[test]
    fn sigil_body_matches_sigil_shape_body_for_all_ranks_and_seeds() {
        for i in 0..128 {
            let persona = Persona::derived_from_seed(format!("agent-{i}"));
            for rank in [CrewRank::Sun, CrewRank::Orbiter] {
                let shape = SigilShape::from_persona(&persona, rank);
                assert_eq!(sigil_body(&persona, rank), shape.body());
            }
        }
    }

    #[test]
    fn crew_rank_roster_and_trimmed_name_parsing() {
        assert_eq!(CrewRank::of_roster_index(0), CrewRank::Sun);
        assert_eq!(CrewRank::of_roster_index(1), CrewRank::Orbiter);
        assert_eq!(CrewRank::of_roster_index(99), CrewRank::Orbiter);

        assert_eq!(CrewRank::from_name("sun"), Some(CrewRank::Sun));
        assert_eq!(CrewRank::from_name("  sun\n"), Some(CrewRank::Sun));
        assert_eq!(CrewRank::from_name(" orbiter "), Some(CrewRank::Orbiter));
        assert_eq!(CrewRank::from_name("comet"), None);
    }
}

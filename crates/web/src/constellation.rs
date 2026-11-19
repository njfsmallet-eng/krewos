//! Constellation geometry: where each sigil sits and how circle threads join them.
//!
//! Coordinates are percentages of the cosmos box (`0..=100`). CSS places sigils with `--x`/`--y`,
//! so the server alone decides initial rest positions with or without JavaScript.
//!
//! The free field is a stylised orrery, not a model of the solar system. The first agent is the
//! sun at the centre; every later agent rides one of a few concentric rings in a common plane,
//! seen from above at [`FIELD_ELEVATION`]. Rings are [`RING_GAP`] apart and each turns as one
//! with its bodies evenly spread, so no two bodies ever come closer than [`RING_BODY_SPACING`],
//! whatever the time and however long the roster.
//!
//! ```mermaid
//! flowchart LR
//!     R[roster order] --> S[sun: index 0]
//!     R --> O[orbiters] --> C[ring capacity grows with radius]
//!     C --> D[orbiters shared out over the fewest rings]
//!     D --> W[world point on the ring plane]
//!     W --> P[projection: cosmos percent + depth]
//! ```

use std::f64::consts::TAU;

use crate::persona::fnv1a_64;

/// Distance kept between a canal row's end sigils and the cosmos edge (percent).
pub const LAYOUT_MARGIN: f64 = 8.0;

const CENTRE: Point = Point { x: 50.0, y: 50.0 };

/// Smallest distance between any two body centres, in world units (the ring plane's unit).
pub const RING_BODY_SPACING: f64 = 0.76;
/// Radius of the innermost ring, in world units.
pub const RING_INNER_RADIUS: f64 = 3.25;
/// Radial step between neighbouring rings, in world units.
pub const RING_GAP: f64 = 1.4;
/// Arc a body is given on its ring when the ring is full: roomier than [`RING_BODY_SPACING`] so
/// a full ring still reads as separate bodies.
const RING_COMFORT_ARC: f64 = 1.9;
/// Every ring completes one lap in this many seconds (ten minutes, slow enough to rest
/// the eye); all rings share the same angular velocity so relative angles stay invariant
/// and linear speed (`v = ω·r`) grows with distance from the sun.
pub const RING_INNER_PERIOD: f64 = 600.0;
/// Rest angle of the first body of the innermost ring: straight in front of the sun.
const RING_FIRST_OFFSET: f64 = 90.0;
/// Each ring's rest pose turns by the golden angle from the previous one, so the bodies of
/// neighbouring rings never line up along a ray.
const RING_OFFSET_STEP: f64 = 137.507_764_050_037_85;

/// Maximum number of orbiters that each receive their own dedicated orbit
/// (matching `MAX_PLANETS` in the WebGL dust-disc shader). Larger crews share outer rings.
pub const MAX_INDIVIDUAL_ORBITS: usize = 12;

/// Drawn diameter of the sun and of every orbiter, in world units.
pub const SUN_DIAMETER: f64 = 1.4;
pub const ORBITER_DIAMETER: f64 = 0.72;

/// Angle between the ring plane and the line of sight.
pub const FIELD_ELEVATION: Degrees = Degrees(38.0);
/// The field never zooms in past this half-extent (world units), so a tiny crew is not blown up.
pub const FIELD_MIN_EXTENT: f64 = RING_INNER_RADIUS + RING_GAP * 1.5;

/// Reference free field the server lays the rest pose out on: a desktop workspace beside the
/// hub, wider than it is tall. The script re-fits the scene to the real box.
pub const FIELD_REF_WIDTH_PX: f64 = 1354.0;
pub const FIELD_REF_HEIGHT_PX: f64 = 992.0;
/// Room kept between the outermost body and the field edge.
pub const FIELD_EDGE_PX: f64 = 56.0;
/// Extra room under the lowest body for the name and title hanging below it.
pub const FIELD_LABEL_PX: f64 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// An angle in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Degrees(pub f64);

/// A point on the ring plane, world units, sun at the origin. `+x` is to the right of the
/// screen and `+z` toward the viewer (low on the screen).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldPoint {
    pub x: f64,
    pub z: f64,
}

/// How many bodies ring `index` (0 = innermost) holds when full.
pub fn ring_capacity(index: usize) -> usize {
    let radius = ring_radius(index);
    (TAU * radius / RING_COMFORT_ARC).floor() as usize
}

fn ring_radius(index: usize) -> f64 {
    RING_INNER_RADIUS + RING_GAP * index as f64
}

/// One ring of the orrery, with the bodies it carries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ring {
    pub index: usize,
    pub radius: f64,
    /// Seconds per lap.
    pub period: f64,
    pub bodies: usize,
    /// Rest angle of the ring's first body.
    pub offset: Degrees,
}

/// The rings for `orbiter_ids`: up to [`MAX_INDIVIDUAL_ORBITS`], each orbiter rides its own
/// dedicated orbit with deterministic FNV-1a radial and angular offsets; larger rosters
/// share concentric rings proportional to capacity. All rings share [`RING_INNER_PERIOD`]
/// so angular spacing stays invariant and linear speed grows with distance from Helios.
fn rings_for_roster(orbiter_ids: &[String]) -> Vec<Ring> {
    let orbiters = orbiter_ids.len();
    if orbiters == 0 {
        return Vec::new();
    }
    if orbiters <= MAX_INDIVIDUAL_ORBITS {
        let sector = 360.0 / orbiters as f64;
        let max_jitter = if orbiters > 1 {
            (sector * 0.22).min(12.0)
        } else {
            10.0
        };
        let mut prev_radius = RING_INNER_RADIUS;
        return orbiter_ids
            .iter()
            .enumerate()
            .map(|(index, agent_id)| {
                let hash = fnv1a_64(agent_id.as_bytes());
                let radial_unit = ((hash >> 11) % 1000) as f64 / 1000.0;
                let angle_signed = (((hash >> 29) % 2001) as f64 / 1000.0) - 1.0;
                let radius = if index == 0 {
                    RING_INNER_RADIUS + 0.08 * radial_unit
                } else {
                    prev_radius + RING_BODY_SPACING + 0.02 + 0.08 * radial_unit
                };
                prev_radius = radius;
                let offset = Degrees(
                    (RING_FIRST_OFFSET + sector * index as f64 + angle_signed * max_jitter)
                        .rem_euclid(360.0),
                );
                Ring {
                    index,
                    radius,
                    period: RING_INNER_PERIOD,
                    bodies: 1,
                    offset,
                }
            })
            .collect();
    }
    rings_for_shared(orbiters)
}

/// The fewest rings that hold `orbiters`, each carrying a share proportional to its capacity
/// (largest remainder, inner rings first on ties).
fn rings_for_shared(orbiters: usize) -> Vec<Ring> {
    if orbiters == 0 {
        return Vec::new();
    }
    let mut capacities = Vec::new();
    while capacities.iter().sum::<usize>() < orbiters {
        capacities.push(ring_capacity(capacities.len()));
    }
    let total: usize = capacities.iter().sum();
    let mut shares: Vec<usize> = capacities
        .iter()
        .map(|capacity| orbiters * capacity / total)
        .collect();
    let mut by_remainder: Vec<usize> = (0..capacities.len()).collect();
    by_remainder.sort_by_key(|&index| std::cmp::Reverse(orbiters * capacities[index] % total));
    let short = orbiters - shares.iter().sum::<usize>();
    for &index in by_remainder.iter().take(short) {
        shares[index] += 1;
    }
    shares
        .into_iter()
        .enumerate()
        .map(|(index, bodies)| {
            let radius = ring_radius(index);
            Ring {
                index,
                radius,
                period: RING_INNER_PERIOD,
                bodies,
                offset: Degrees(
                    (RING_FIRST_OFFSET + RING_OFFSET_STEP * index as f64).rem_euclid(360.0),
                ),
            }
        })
        .collect()
}

/// One orbiter's seat on its ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingOrbit {
    pub ring: usize,
    pub radius: f64,
    /// Angle at the epoch (the rest pose).
    pub phase: Degrees,
    /// Seconds per lap, shared by the whole ring.
    pub period: f64,
}

impl RingOrbit {
    /// Angle on the ring plane, radians, `seconds` after the epoch. Rings turn counter-clockwise
    /// on the screen.
    pub fn angle_at(self, seconds: f64) -> f64 {
        self.phase.0.to_radians() - TAU * seconds / self.period
    }

    pub fn world_at(self, seconds: f64) -> WorldPoint {
        let (sin, cos) = self.angle_at(seconds).sin_cos();
        WorldPoint {
            x: self.radius * cos,
            z: self.radius * sin,
        }
    }
}

/// Where a body shows at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sighting {
    pub point: Point,
    /// `0` at the far edge of the field, `1` at the near edge; the sun's plane is `0.5`.
    pub depth: f64,
}

/// Orthographic view of the ring plane fitted into the reference field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldProjection {
    /// Half-extent of the scene that must fit, world units.
    pub extent: f64,
    pub px_per_unit: f64,
}

impl FieldProjection {
    fn fitting(outer_radius: f64) -> Self {
        let extent = (outer_radius + RING_GAP / 2.0).max(FIELD_MIN_EXTENT);
        let squash = FIELD_ELEVATION.0.to_radians().sin();
        let across = (FIELD_REF_WIDTH_PX / 2.0 - FIELD_EDGE_PX) / extent;
        let down = (FIELD_REF_HEIGHT_PX / 2.0 - FIELD_EDGE_PX - FIELD_LABEL_PX) / (extent * squash);
        Self {
            extent,
            px_per_unit: across.min(down),
        }
    }

    /// Cosmos percent per world unit across the screen.
    pub fn scale_x(self) -> f64 {
        self.px_per_unit / FIELD_REF_WIDTH_PX * 100.0
    }

    /// Cosmos percent per world unit of `z`, squashed by the view angle.
    pub fn scale_y(self) -> f64 {
        self.px_per_unit * FIELD_ELEVATION.0.to_radians().sin() / FIELD_REF_HEIGHT_PX * 100.0
    }

    pub fn project(self, world: WorldPoint) -> Sighting {
        Sighting {
            point: Point {
                x: CENTRE.x + world.x * self.scale_x(),
                y: CENTRE.y + world.z * self.scale_y(),
            },
            depth: ((world.z / self.extent + 1.0) / 2.0).clamp(0.0, 1.0),
        }
    }

    /// Reference-field pixels of a body `diameter` world units across.
    pub fn body_px(self, diameter: f64) -> f64 {
        diameter * self.px_per_unit
    }
}

/// How a field rank is drawn. `roster_index` 0 is the sun. This is a silhouette, not a
/// catalogue of names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Silhouette {
    /// World units across.
    pub diameter: f64,
    /// A bright hoop around the body.
    pub rings: bool,
}

pub fn silhouette(roster_index: usize) -> Silhouette {
    if roster_index == 0 {
        return Silhouette {
            diameter: SUN_DIAMETER,
            rings: false,
        };
    }
    Silhouette {
        diameter: ORBITER_DIAMETER,
        rings: roster_index % 7 == 3,
    }
}

/// One agent's place in the free field.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSlot {
    pub agent_id: String,
    /// Rest pose: where the star sits with no script, and at the epoch before motion.
    pub point: Point,
    /// `None` for the crew's sun, which holds the centre.
    pub orbit: Option<RingOrbit>,
    /// `0..1` offset of the idle drift cycle, fixed by the agent id so sigils never sync up.
    pub drift_phase: f64,
}

/// The whole free field: every agent, the rings they ride, and the view that fits them.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldLayout {
    pub slots: Vec<FieldSlot>,
    pub rings: Vec<Ring>,
    pub projection: FieldProjection,
}

/// Places the whole roster on the free field, in order: the sun first, then the rings from the
/// inside out.
pub fn field_layout(agent_ids: &[String]) -> FieldLayout {
    let orbiter_ids = agent_ids.get(1..).unwrap_or(&[]);
    let rings = rings_for_roster(orbiter_ids);
    let projection = FieldProjection::fitting(rings.last().map_or(0.0, |ring| ring.radius));
    let seats: Vec<RingOrbit> = rings
        .iter()
        .flat_map(|ring| {
            let step = 360.0 / ring.bodies as f64;
            (0..ring.bodies).map(move |k| RingOrbit {
                ring: ring.index,
                radius: ring.radius,
                phase: Degrees(ring.offset.0 + step * k as f64),
                period: ring.period,
            })
        })
        .collect();
    let slots = agent_ids
        .iter()
        .enumerate()
        .map(|(index, agent_id)| {
            let orbit = index
                .checked_sub(1)
                .and_then(|seat| seats.get(seat).copied());
            let point = orbit.map_or(CENTRE, |orbit| {
                projection.project(orbit.world_at(0.0)).point
            });
            FieldSlot {
                agent_id: agent_id.clone(),
                point,
                orbit,
                drift_phase: (fnv1a_64(agent_id.as_bytes()) % 1000) as f64 / 1000.0,
            }
        })
        .collect();
    FieldLayout {
        slots,
        rings,
        projection,
    }
}

/// [`field_layout`]'s slots alone.
pub fn field_positions(agent_ids: &[String]) -> Vec<FieldSlot> {
    field_layout(agent_ids).slots
}

/// `n` canal members in a single horizontal row, evenly spaced, leaving the field's full height
/// free for the conversation below.
pub fn row_positions(n: usize) -> Vec<Point> {
    match n {
        0 => Vec::new(),
        1 => vec![CENTRE],
        _ => {
            let span = 100.0 - 2.0 * LAYOUT_MARGIN;
            (0..n)
                .map(|i| Point {
                    x: LAYOUT_MARGIN + span * i as f64 / (n as f64 - 1.0),
                    y: CENTRE.y,
                })
                .collect()
        }
    }
}

use crate::sigil::num;

/// Indices of `points` in thread order: from the first, always on to the nearest point not yet
/// joined.
pub fn thread_order(points: &[Point]) -> Vec<usize> {
    let Some(first) = points.first() else {
        return Vec::new();
    };
    let mut left: Vec<usize> = (1..points.len()).collect();
    let mut order = vec![0];
    let mut at = *first;
    while !left.is_empty() {
        let squared = |i: &usize| (points[*i].x - at.x).powi(2) + (points[*i].y - at.y).powi(2);
        let next = left
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| squared(a).total_cmp(&squared(b)))
            .map_or(0, |(index, _)| index);
        let i = left.remove(next);
        at = points[i];
        order.push(i);
    }
    order
}

/// Constellation thread through `points` (cosmos percent), in [`thread_order`]. `None` below two
/// points.
pub fn thread_path(points: &[Point]) -> Option<String> {
    if points.len() < 2 {
        return None;
    }
    let mut d = String::new();
    for (step, i) in thread_order(points).into_iter().enumerate() {
        let command = if step == 0 { "M" } else { " L" };
        d.push_str(&format!(
            "{command}{},{}",
            num(points[i].x),
            num(points[i].y)
        ));
    }
    Some(d)
}

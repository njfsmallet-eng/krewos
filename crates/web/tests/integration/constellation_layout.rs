//! Constellation geometry: server-computed sigil positions and circle thread paths.
//!
//! Coordinates are percentages of the cosmos box (`0..=100`), shared by CSS `--x`/`--y`.
//! The free field is an orrery of concentric rings in world units; any roster size fits.

use krewos_web::constellation::{
    FIELD_EDGE_PX, FIELD_REF_HEIGHT_PX, FIELD_REF_WIDTH_PX, FieldLayout, LAYOUT_MARGIN,
    MAX_INDIVIDUAL_ORBITS, ORBITER_DIAMETER, Point, RING_BODY_SPACING, RING_GAP, RING_INNER_RADIUS,
    SUN_DIAMETER, WorldPoint, field_layout, field_positions, ring_capacity, row_positions,
    silhouette, thread_order,
};

fn ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("agent-{i}")).collect()
}

fn in_bounds(p: Point) -> bool {
    (LAYOUT_MARGIN..=100.0 - LAYOUT_MARGIN).contains(&p.x)
        && (LAYOUT_MARGIN..=100.0 - LAYOUT_MARGIN).contains(&p.y)
}

#[test]
fn drift_phase_follows_the_agent_not_its_rank() {
    let a = field_positions(&["nova".to_string(), "rook".to_string()]);
    let b = field_positions(&["rook".to_string(), "nova".to_string()]);
    assert_eq!(a[0].drift_phase, b[1].drift_phase);
}

#[test]
fn circle_members_sit_evenly_in_a_row() {
    assert!(row_positions(0).is_empty());
    let single = row_positions(1);
    assert_eq!(
        single,
        vec![Point { x: 50.0, y: 50.0 }],
        "a lone member is centred"
    );
    for n in 2..=9 {
        let points = row_positions(n);
        assert_eq!(points.len(), n);
        for p in &points {
            assert_eq!(p.y, 50.0, "the row sits on the vertical centre line");
            assert!(in_bounds(*p));
        }
        assert_eq!(
            points[0].x, LAYOUT_MARGIN,
            "first member at the left margin"
        );
        assert_eq!(
            points[n - 1].x,
            100.0 - LAYOUT_MARGIN,
            "last member at the right margin"
        );
        for i in 1..points.len() {
            assert!(
                points[i].x > points[i - 1].x,
                "{n}: members are ordered left to right"
            );
        }
    }
}

#[test]
fn a_constellation_thread_visits_every_member_once_from_the_first() {
    use krewos_web::constellation::thread_path;
    assert_eq!(thread_path(&[]), None);
    assert_eq!(thread_path(&[Point { x: 10.0, y: 10.0 }]), None);
    let points = [
        Point { x: 10.0, y: 10.0 },
        Point { x: 90.0, y: 90.0 },
        Point { x: 20.0, y: 12.0 },
    ];
    // Nearest neighbour first: 0 → 2 → 1.
    assert_eq!(
        thread_path(&points).as_deref(),
        Some("M10.00,10.00 L20.00,12.00 L90.00,90.00")
    );
    assert_eq!(thread_path(&points), thread_path(&points));
}

#[test]
fn a_thread_order_is_the_nearest_neighbour_walk_from_the_first_member() {
    assert!(thread_order(&[]).is_empty());
    let points = [
        Point { x: 10.0, y: 10.0 },
        Point { x: 90.0, y: 90.0 },
        Point { x: 20.0, y: 12.0 },
    ];
    assert_eq!(thread_order(&points), [0, 2, 1]);
}

fn crew_layout(n: usize) -> FieldLayout {
    field_layout(&ids(n))
}

const ROSTERS: [usize; 12] = [1, 2, 3, 5, 8, 9, 14, 15, 40, 99, 160, 300];

/// Every body's centre at `seconds`, the sun first.
fn world_points(layout: &FieldLayout, seconds: f64) -> Vec<WorldPoint> {
    layout
        .slots
        .iter()
        .map(|slot| {
            slot.orbit.map_or(WorldPoint { x: 0.0, z: 0.0 }, |orbit| {
                orbit.world_at(seconds)
            })
        })
        .collect()
}

fn distance(a: WorldPoint, b: WorldPoint) -> f64 {
    (a.x - b.x).hypot(a.z - b.z)
}

#[test]
fn a_lone_agent_is_the_sun_at_the_centre_without_an_orbit() {
    let layout = crew_layout(1);
    assert_eq!(layout.slots.len(), 1);
    assert_eq!(layout.slots[0].orbit, None, "nothing to orbit alone");
    assert_eq!(layout.slots[0].point, Point { x: 50.0, y: 50.0 });
    assert!(layout.rings.is_empty());
}

#[test]
fn every_agent_is_placed_however_long_the_roster() {
    for n in ROSTERS {
        let layout = crew_layout(n);
        assert_eq!(layout.slots.len(), n, "{n}: no agent is left off the field");
        assert!(layout.slots[0].orbit.is_none(), "{n}: the sun holds still");
        assert!(
            layout.slots[1..].iter().all(|slot| slot.orbit.is_some()),
            "{n}: every later agent rides a ring"
        );
        let placed: Vec<String> = layout.slots.iter().map(|s| s.agent_id.clone()).collect();
        assert_eq!(placed, ids(n), "{n}: roster order is kept");
    }
}

#[test]
fn rings_fill_from_the_inside_and_never_exceed_their_capacity() {
    for n in ROSTERS.into_iter().filter(|n| *n > 1) {
        let layout = crew_layout(n);
        let orbiters = n - 1;
        let carried: usize = layout.rings.iter().map(|ring| ring.bodies).sum();
        assert_eq!(carried, orbiters, "{n}: every orbiter on exactly one ring");
        for (index, ring) in layout.rings.iter().enumerate() {
            assert_eq!(ring.index, index);
            assert!(ring.bodies >= 1, "{n}: no empty ring");
            assert!(
                ring.bodies <= ring_capacity(index),
                "{n}: ring {index} holds {} of {}",
                ring.bodies,
                ring_capacity(index)
            );
        }
        if orbiters <= MAX_INDIVIDUAL_ORBITS {
            assert_eq!(
                layout.rings.len(),
                orbiters,
                "{n}: each orbiter up to MAX_INDIVIDUAL_ORBITS gets its own Keplerian orbit"
            );
            assert!(
                layout.rings.iter().all(|ring| ring.bodies == 1),
                "{n}: individual Keplerian orbits carry one planet each"
            );
        } else {
            let all_but_last: usize = (0..layout.rings.len() - 1).map(ring_capacity).sum();
            assert!(
                all_but_last < orbiters,
                "{n}: no ring is opened while the inner ones could hold the crew"
            );
        }
        let mut on_ring = vec![0usize; layout.rings.len()];
        let mut last_ring = 0;
        for slot in &layout.slots[1..] {
            let orbit = slot.orbit.expect("orbit");
            assert!(orbit.ring >= last_ring, "{n}: roster order runs outward");
            last_ring = orbit.ring;
            on_ring[orbit.ring] += 1;
        }
        let counts: Vec<usize> = layout.rings.iter().map(|ring| ring.bodies).collect();
        assert_eq!(on_ring, counts, "{n}");
    }
}

#[test]
fn individual_orbits_derive_radius_and_phase_from_agent_id_and_share_synchronous_period() {
    let crew_a = field_layout(&[
        "morgan".into(),
        "jamie".into(),
        "riley".into(),
        "jordan".into(),
        "casey".into(),
        "quinn".into(),
    ]);
    let crew_b = field_layout(&[
        "morgan".into(),
        "atlas".into(),
        "vega".into(),
        "lyra".into(),
        "orion".into(),
        "cygnus".into(),
    ]);
    assert_eq!(crew_a.rings.len(), 5);
    for pair in crew_a.rings.windows(2) {
        assert!(
            pair[1].radius - pair[0].radius >= RING_BODY_SPACING,
            "consecutive individual orbits stay at least RING_BODY_SPACING apart"
        );
        assert_eq!(
            pair[1].period, pair[0].period,
            "all orbits share the same revolution period so relative angular spacing is invariant"
        );
        let v_inner = std::f64::consts::TAU * pair[0].radius / pair[0].period;
        let v_outer = std::f64::consts::TAU * pair[1].radius / pair[1].period;
        assert!(
            v_inner < v_outer,
            "a body near Helios has a lower linear speed than a distant body"
        );
    }
    // Different agent IDs produce deterministically different jittered radii and initial phases.
    assert_ne!(crew_a.rings[0].radius, crew_b.rings[0].radius);
    assert_ne!(crew_a.rings[0].offset, crew_b.rings[0].offset);
}

#[test]
fn bodies_preserve_their_relative_angular_spacing_and_linear_speed_grows_with_radius() {
    for n in [3, 6, 12, 40] {
        let layout = crew_layout(n);
        let orbits: Vec<_> = layout.slots.iter().filter_map(|slot| slot.orbit).collect();
        for pair in orbits.windows(2) {
            if pair[1].radius > pair[0].radius {
                let v_near = std::f64::consts::TAU * pair[0].radius / pair[0].period;
                let v_far = std::f64::consts::TAU * pair[1].radius / pair[1].period;
                assert!(
                    v_near < v_far,
                    "{n}: nearer body (r={}) must move slower linearly than distant body (r={})",
                    pair[0].radius,
                    pair[1].radius
                );
            }
        }
        for i in 0..orbits.len() {
            for j in (i + 1)..orbits.len() {
                let initial_delta = (orbits[j].angle_at(0.0) - orbits[i].angle_at(0.0))
                    .rem_euclid(std::f64::consts::TAU);
                for seconds in [15.0, 150.0, 300.0, 600.0, 1_987.5, 86_400.0] {
                    let delta = (orbits[j].angle_at(seconds) - orbits[i].angle_at(seconds))
                        .rem_euclid(std::f64::consts::TAU);
                    assert!(
                        (delta - initial_delta).abs() < 1e-9,
                        "{n} at {seconds}s: angular separation between orbiters {i} and {j} drifted from {initial_delta} to {delta}"
                    );
                }
            }
        }
    }
}

#[test]
fn ring_capacity_grows_outward() {
    for index in 1..20 {
        assert!(ring_capacity(index) > ring_capacity(index - 1), "{index}");
    }
    assert!(ring_capacity(0) >= 3);
}

#[test]
fn rings_are_evenly_spaced_and_further_apart_than_two_bodies_must_be() {
    const {
        assert!(RING_GAP >= RING_BODY_SPACING);
        assert!(
            RING_INNER_RADIUS >= RING_BODY_SPACING + SUN_DIAMETER / 2.0,
            "the inner ring clears the sun"
        );
        assert!(ORBITER_DIAMETER < RING_BODY_SPACING && ORBITER_DIAMETER < SUN_DIAMETER);
    }
    let layout = crew_layout(300);
    for ring in &layout.rings {
        let expected = RING_INNER_RADIUS + RING_GAP * ring.index as f64;
        assert!((ring.radius - expected).abs() < 1e-9, "{}", ring.index);
    }
    for pair in layout.rings.windows(2) {
        assert_eq!(
            pair[1].period, pair[0].period,
            "all rings share the same angular period so linear speed grows with distance"
        );
    }
}

#[test]
fn no_two_bodies_ever_come_closer_than_the_body_spacing() {
    for n in ROSTERS {
        let layout = crew_layout(n);
        for seconds in [0.0, 0.7, 17.3, 1_234.5, 86_400.0 * 3.7, 9.9e6] {
            let points = world_points(&layout, seconds);
            for i in 0..points.len() {
                for j in i + 1..points.len() {
                    let gap = distance(points[i], points[j]);
                    assert!(
                        gap >= RING_BODY_SPACING - 1e-9,
                        "{n} at {seconds}s: bodies {i} and {j} only {gap} apart"
                    );
                }
            }
        }
    }
}

#[test]
fn a_ring_turns_as_one_with_its_bodies_evenly_spread() {
    let layout = crew_layout(40);
    for ring in &layout.rings {
        let members: Vec<_> = layout
            .slots
            .iter()
            .filter_map(|slot| slot.orbit)
            .filter(|orbit| orbit.ring == ring.index)
            .collect();
        assert_eq!(members.len(), ring.bodies);
        let step = 360.0 / ring.bodies as f64;
        for (k, orbit) in members.iter().enumerate() {
            assert_eq!(orbit.period, ring.period);
            assert_eq!(orbit.radius, ring.radius);
            let expected = ring.offset.0 + step * k as f64;
            assert!((orbit.phase.0 - expected).abs() < 1e-9, "{}", ring.index);
            let turned = orbit.angle_at(ring.period / 4.0) - orbit.angle_at(0.0);
            assert!(
                (turned.abs() - std::f64::consts::FRAC_PI_2).abs() < 1e-9,
                "a quarter period turns a quarter lap"
            );
        }
    }
}

#[test]
fn neighbouring_rings_do_not_line_their_bodies_up() {
    let layout = crew_layout(40);
    for pair in layout.rings.windows(2) {
        assert_ne!(pair[0].offset, pair[1].offset);
    }
}

#[test]
fn the_rest_pose_is_the_projection_at_the_epoch_and_stays_in_the_field() {
    let edge_x = FIELD_EDGE_PX / FIELD_REF_WIDTH_PX * 100.0;
    let edge_y = FIELD_EDGE_PX / FIELD_REF_HEIGHT_PX * 100.0;
    for n in ROSTERS {
        let layout = crew_layout(n);
        for slot in &layout.slots {
            let Some(orbit) = slot.orbit else {
                assert_eq!(slot.point, Point { x: 50.0, y: 50.0 });
                continue;
            };
            let seen = layout.projection.project(orbit.world_at(0.0));
            assert_eq!(slot.point, seen.point, "{n}");
            assert!(
                (edge_x..=100.0 - edge_x).contains(&seen.point.x)
                    && (edge_y..=100.0 - edge_y).contains(&seen.point.y),
                "{n}: {:?} leaves the field",
                seen.point
            );
        }
    }
}

#[test]
fn the_near_side_is_low_and_in_front_the_far_side_high_and_behind() {
    let layout = crew_layout(14);
    let near = layout.projection.project(WorldPoint { x: 0.0, z: 3.0 });
    let far = layout.projection.project(WorldPoint { x: 0.0, z: -3.0 });
    let side = layout.projection.project(WorldPoint { x: 3.0, z: 0.0 });
    assert!(near.point.y > 50.0 && far.point.y < 50.0);
    assert!(near.depth > side.depth && side.depth > far.depth);
    assert!((side.depth - 0.5).abs() < 1e-9);
    assert!((0.0..=1.0).contains(&near.depth) && (0.0..=1.0).contains(&far.depth));
    assert!(side.point.x > 50.0 && (side.point.y - 50.0).abs() < 1e-9);
    let squash =
        (near.point.y - 50.0) / FIELD_REF_WIDTH_PX * FIELD_REF_HEIGHT_PX / (side.point.x - 50.0);
    assert!(
        squash > 0.2 && squash < 0.9,
        "rings are seen from above at an angle: {squash}"
    );
}

#[test]
fn a_larger_crew_zooms_out_so_the_outer_ring_still_fits() {
    let small = crew_layout(9).projection.px_per_unit;
    let large = crew_layout(300).projection.px_per_unit;
    assert!(large < small);
    assert_eq!(
        crew_layout(2).projection.px_per_unit,
        crew_layout(3).projection.px_per_unit,
        "a tiny crew is not blown up past the minimum extent"
    );
}

#[test]
fn the_layout_follows_the_roster_alone() {
    assert_eq!(crew_layout(40), crew_layout(40));
    assert_eq!(field_positions(&ids(40)), crew_layout(40).slots);
}

#[test]
fn silhouettes_follow_rank_without_naming_anyone() {
    assert_eq!(silhouette(0).diameter, SUN_DIAMETER);
    assert!(!silhouette(0).rings, "the sun wears no hoop");
    for index in 1..60 {
        assert_eq!(silhouette(index).diameter, ORBITER_DIAMETER);
    }
    let ringed: Vec<usize> = (1..60).filter(|i| silhouette(*i).rings).collect();
    assert!(!ringed.is_empty() && ringed.len() < 15, "{ringed:?}");
}

#[test]
fn the_rings_turn_slowly_enough_to_rest_the_eye() {
    let layout = crew_layout(40);
    assert!(
        layout.rings[0].period >= 600.0,
        "the innermost ring takes at least ten minutes per lap: {}",
        layout.rings[0].period
    );
    let inner = layout.rings[0];
    let speed = std::f64::consts::TAU * inner.radius / inner.period;
    assert!(
        speed * layout.projection.px_per_unit < 4.0,
        "a body drifts by less than a few pixels a second: {speed}"
    );
}

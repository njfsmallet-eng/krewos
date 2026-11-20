//! Constellation threads: in the field, each circle's members are joined by a faint thread that
//! the meridian lights up when its orbit is pointed at.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::constellation::{FIELD_ELEVATION, ORBITER_DIAMETER, field_layout};
use krewos_web::cosmos::cosmos_html;
use krewos_web::orrery::THREE_MODULE_PATH;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;

fn agent(id: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: id.into(),
        title: String::new(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    }
}

fn circle(id: &str, members: &[&str]) -> CircleSummary {
    CircleSummary {
        id: id.into(),
        title: String::new(),
        member_ids: members.iter().map(|m| m.to_string()).collect(),
    }
}

fn crew(view: CosmosView) -> ShellBootstrap {
    ShellBootstrap {
        view,
        agents: ["nova", "rook", "iris", "vega"]
            .into_iter()
            .map(agent)
            .collect(),
        circles: vec![
            circle("t1", &["rook", "iris", "vega"]),
            circle("t2", &["nova", "ghost"]),
        ],
        ..Default::default()
    }
}

#[test]
fn the_field_draws_one_inert_thread_per_circle_under_the_stars() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let layer = html.find("data-threads").expect("thread layer");
    let stars = html.find("data-constellation").expect("stars");
    assert!(layer < stars, "threads lie under the stars");
    let svg_start = html[..layer].rfind("<svg").expect("svg");
    let svg = &html[svg_start..html[svg_start..].find("</svg>").expect("svg end") + svg_start];
    assert!(svg.contains("viewBox=\"0 0 100 100\""), "{svg}");
    assert!(svg.contains("aria-hidden=\"true\""), "{svg}");
    assert_eq!(
        svg.matches("class=\"orbit-track\"").count(),
        3,
        "three orbiters each ride their own Keplerian orbit track: {svg}"
    );
    assert_eq!(
        svg.matches("class=\"thread\"").count(),
        1,
        "one polyline per circle: {svg}"
    );
    assert!(svg.contains("data-circle-id=\"t1\""), "{svg}");
    let thread = svg
        .split("data-circle-id=\"t1\"")
        .nth(1)
        .and_then(|chunk| chunk.split('>').next())
        .expect("t1 thread");
    assert_eq!(
        thread.matches(" L").count(),
        2,
        "three members, two segments: {thread}"
    );
}

#[test]
fn threads_belong_to_the_field_only() {
    for view in [
        CosmosView::Circle("t1".into()),
        CosmosView::Intimate("rook".into()),
    ] {
        assert!(!cosmos_html(&crew(view)).contains("data-threads"));
    }
}

#[test]
fn a_thread_is_faint_until_lit_and_keeps_its_width_when_stretched() {
    let at = APP_CSS.find("\n.thread {").expect("thread rule");
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(rule.contains("vector-effect: non-scaling-stroke"), "{rule}");
    assert!(APP_CSS.contains(".thread[data-lit]"));
    assert!(APP_CSS.contains(".orbit-track[data-lit]"));
}

#[test]
fn field_stars_place_the_sigil_centre_on_the_orbit_point() {
    let selector = ".cosmos[data-view=\"field\"] .star {";
    let at = APP_CSS.find(selector).expect(selector);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(rule.contains("--sigil-anchor-y"), "{rule}");
    assert!(
        rule.contains("var(--sigil-anchor-y)") && rule.contains("var(--orbit-pin"),
        "{rule}"
    );
    assert!(
        rule.contains("var(--star-px,") && rule.contains("var(--body-px)"),
        "the script sizes the body from the camera, the server from its rest pose: {rule}"
    );
    let orbit = ".cosmos[data-view=\"field\"] .star[data-orbit] {";
    let at = APP_CSS.find(orbit).expect(orbit);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("transform-origin: 50% var(--sigil-anchor-y)"),
        "{rule}"
    );
}

#[test]
fn pointing_at_an_orbit_lights_its_thread() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    assert!(constellation.contains("data-lit"));
    assert!(constellation.contains("[data-threads]"));
    assert!(constellation.contains("[data-circle-link]"));
    assert!(constellation.contains(".orbit-track[data-ring="));
    assert!(constellation.contains("lightMemberRing"));
    assert!(constellation.contains(".star[data-orbit]"));
}

#[test]
fn navigating_away_from_or_back_to_field_clears_lit_rings() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    assert!(
        constellation.contains("function clearLitRings()")
            && constellation.contains("orreryView()?.lightRing(null, false)"),
        "60_constellation.js must define clearLitRings() calling orreryView()?.lightRing(null, false)"
    );
    let nav_start = constellation
        .find("async function navigate(")
        .expect("navigate");
    let nav_body = &constellation
        [nav_start..nav_start + constellation[nav_start..].find("\n  }\n").expect("nav end")];
    assert!(
        nav_body.contains("clearLitRings()"),
        "navigate() must call clearLitRings() so lit orbits never persist across 1:1 or circle navigation: {nav_body}"
    );
}

#[test]
fn the_field_view_gives_the_constellation_all_the_free_height() {
    let selector = ".cosmos[data-crew-empty=\"false\"][data-view=\"field\"] {";
    let at = APP_CSS.find(selector).expect(selector);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("grid-template-rows: auto minmax(22rem, 1fr)"),
        "empty rows must not steal the field's height: {rule}"
    );
}

fn star_markup<'a>(html: &'a str, id: &str) -> &'a str {
    let at = html.find(&format!("data-agent-id=\"{id}\"")).expect("star");
    let start = html[..at].rfind("<li").expect("li");
    &html[start..at + html[at..].find('>').expect("tag end")]
}

#[test]
fn field_stars_ride_their_rings_from_server_facts_alone() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let layout = field_layout(&["nova", "rook", "iris", "vega"].map(String::from));
    for (id, slot) in ["rook", "iris", "vega"].into_iter().zip(&layout.slots[1..]) {
        let star = star_markup(&html, id);
        let orbit = slot.orbit.expect("orbit");
        assert!(star.contains("data-orbit"), "{star}");
        assert!(
            star.contains(&format!("data-ring=\"{}\"", orbit.ring)),
            "{star}"
        );
        for var in [
            format!("--ring-r:{:.4};", orbit.radius),
            format!("--ring-phase:{:.4};", orbit.phase.0),
            format!("--ring-period:{:.2};", orbit.period),
            format!("--body-d:{:.4};", ORBITER_DIAMETER),
            format!("--x:{:.2};--y:{:.2};", slot.point.x, slot.point.y),
            "--orbit-depth:".to_string(),
            "--body-px:".to_string(),
            "--orbit-pin:".to_string(),
        ] {
            assert!(star.contains(&var), "{var} on {star}");
        }
    }
    assert_ne!(
        star_markup(&html, "rook").split("--ring-phase:").nth(1),
        star_markup(&html, "iris").split("--ring-phase:").nth(1),
        "bodies of a ring are spread around it"
    );
}

#[test]
fn every_agent_of_a_large_crew_shows_on_the_field() {
    let names: Vec<String> = (0..120).map(|i| format!("agent-{i}")).collect();
    let html = cosmos_html(&ShellBootstrap {
        view: CosmosView::Field,
        agents: names.iter().map(|id| agent(id)).collect(),
        ..Default::default()
    });
    assert_eq!(html.matches("class=\"star\"").count(), 120);
    let rings = field_layout(&names).rings.len();
    assert!(rings > 3, "{rings}");
    let layer = &html[html.find("data-threads").expect("layer")..];
    let svg = &layer[..layer.find("</svg>").expect("svg end")];
    assert_eq!(svg.matches("class=\"orbit-track\"").count(), rings);
}

#[test]
fn the_field_names_the_scene_for_the_script() {
    use krewos_web::bootstrap::WhisperView;

    let layout = field_layout(&["nova", "rook", "iris", "vega"].map(String::from));
    for view in [
        CosmosView::Field,
        CosmosView::Circle("t1".into()),
        CosmosView::Intimate("rook".into()),
    ] {
        let mut bootstrap = crew(view.clone());
        if matches!(view, CosmosView::Circle(_)) {
            bootstrap.whispers.push(WhisperView {
                id: "w1".into(),
                from_agent_id: "rook".into(),
                to_agent_id: "iris".into(),
                body: "Ready.".into(),
                created_at: "10.0Z".into(),
            });
        }
        let html = cosmos_html(&bootstrap);
        let at = html.find("data-field").expect("field");
        let field = &html[html[..at].rfind("<section").expect("section")..];
        let field = &field[..field.find('>').expect("tag end")];
        assert!(
            field.contains(&format!("data-three-module=\"{THREE_MODULE_PATH}\"")),
            "{field}"
        );
        assert!(
            field.contains(&format!(
                "data-orrery-elevation=\"{:.2}\"",
                FIELD_ELEVATION.0
            )),
            "3D elevation stays present in {view:?}: {field}"
        );
        assert!(
            field.contains(&format!(
                "data-orrery-extent=\"{:.4}\"",
                layout.projection.extent
            )),
            "3D extent stays present in {view:?}: {field}"
        );
        let raw_scene = field
            .split("data-orrery-scene=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("data-orrery-scene on field")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">");
        let scene: serde_json::Value =
            serde_json::from_str(&raw_scene).expect("valid orrery scene JSON");
        let agents = scene["agents"].as_array().expect("agents array");
        assert_eq!(agents.len(), 4, "all 4 roster agents in {view:?}");
        assert_eq!(agents[0]["id"], "nova");
        assert_eq!(agents[0]["rank"], "sun");
        assert_eq!(agents[0]["body"], "star");
        assert!(agents[0]["orbit"].is_null());
        assert_eq!(agents[1]["id"], "rook");
        assert_eq!(agents[1]["rank"], "orbiter");
        assert!(agents[1]["orbit"]["radius"].as_f64().is_some());
        for a in agents {
            let is_ringed = a["body"] == "ringed";
            assert_eq!(
                a["hoop"].as_bool(),
                Some(is_ringed),
                "hoop in data-orrery-scene must match body == ringed for {a}"
            );
            if matches!(view, CosmosView::Field) {
                let id = a["id"].as_str().expect("agent id");
                assert_eq!(
                    star_markup(&html, id).contains("data-rings"),
                    is_ringed,
                    "data-rings on .star must match body == ringed for {id}"
                );
            }
        }
        let circles = scene["circles"].as_array().expect("circles array");
        assert_eq!(circles.len(), 1, "valid circles in scene");
        assert_eq!(circles[0]["id"], "t1");
        if matches!(view, CosmosView::Circle(_)) {
            let whispers = scene["whispers"].as_array().expect("whispers array");
            assert_eq!(whispers.len(), 1);
            assert_eq!(whispers[0]["from"], "rook");
            assert_eq!(whispers[0]["to"], "iris");
        }
    }
}

#[test]
fn the_first_agent_is_the_sun_still_at_the_heart_of_the_field() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let sun = star_markup(&html, "nova");
    assert!(sun.contains("data-sun"), "{sun}");
    assert!(!sun.contains("data-orbit"), "the sun holds still: {sun}");
    assert!(
        sun.contains("--x:50.00;--y:50.00;"),
        "the common focus sits at the centre of the field: {sun}"
    );
    for id in ["rook", "iris", "vega"] {
        assert!(!star_markup(&html, id).contains("data-sun"), "{id}");
    }
    let rule = ".cosmos[data-view=\"field\"] .star[data-sun] {";
    let at = APP_CSS.find(rule).expect(rule);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("z-index: 51"),
        "the sun lies between the near and far sides of the ring: {rule}"
    );
}

#[test]
fn the_field_layers_centre_the_sun_on_the_page_not_beside_the_hub() {
    let rule = ".cosmos[data-crew-empty=\"false\"][data-view=\"field\"] > .field > :is(.threads, .constellation) {";
    let at = APP_CSS.find(rule).expect(rule);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("width: calc(100% - var(--mc-hub-width) - var(--mc-hub-gap));"),
        "the layers give back the hub column so their 50% is the page's 50%: {rule}"
    );
    let cosmos = ".cosmos {";
    let at = APP_CSS.find(cosmos).expect(cosmos);
    let cosmos = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(cosmos.contains("--mc-hub-gap: 1rem;"), "{cosmos}");
    assert!(cosmos.contains("gap: var(--mc-hub-gap);"), "{cosmos}");
}

#[test]
fn the_conversation_is_centred_on_the_page_not_beside_the_hub() {
    let rule_of = |selector: &str| {
        let at = APP_CSS
            .find(selector)
            .unwrap_or_else(|| panic!("{selector}"));
        &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")]
    };
    let views = rule_of(".cosmos[data-view=\"intimate\"],\n.cosmos[data-view=\"circle\"] {");
    assert!(views.contains("--mc-hub-gap: clamp("), "{views}");
    assert!(views.contains("gap: var(--mc-hub-gap);"), "{views}");
    assert!(
        views.contains("--mc-conv-width: 80rem;"),
        "spacious conversation lane wider than legacy 52rem/54rem cap: {views}"
    );
    let spatial = rule_of(
        ".cosmos[data-view=\"intimate\"],\n.cosmos[data-view=\"circle\"],\n.cosmos[data-view=\"intimate\"]:has(.orrery[data-ready]),\n.cosmos[data-view=\"circle\"]:has(.orrery[data-ready]) {",
    );
    assert!(
        spatial.contains("80rem")
            && spatial
                .contains("calc(100vw - 2 * (var(--mc-hub-width) + var(--mc-hub-gap)) - 2.5rem)")
            && spatial.contains("calc(100vw - var(--mc-hub-width) - var(--mc-hub-gap) - 2.5rem)"),
        "spatial conversation width must expand up to 80rem centered on wide screens while keeping a readable floor on compact/split viewports: {spatial}"
    );
    // Lanes start after the hub and the gap: an inset of half the free width beyond that
    // puts their centre on the page centre, and shrinks to zero rather than slide under the hub.
    let inset = "margin-left: max(\n    0px,\n    calc((100% - var(--mc-hub-width) - var(--mc-hub-gap) - var(--mc-conv-width)) / 2)\n  );";
    for lane in ["stream", "souffle"] {
        let rule = rule_of(&format!(
            ".cosmos[data-view=\"intimate\"] .{lane},\n.cosmos[data-view=\"circle\"] .{lane} {{"
        ));
        assert!(rule.contains("max-width: var(--mc-conv-width);"), "{rule}");
        assert!(rule.contains("box-sizing: border-box;"), "{rule}");
        assert!(rule.contains(inset), "{lane} centred on the page: {rule}");
    }
    let stage =
        rule_of(".cosmos[data-view=\"intimate\"] .field,\n.cosmos[data-view=\"circle\"] .field {");
    assert!(
        stage.contains("margin-right: clamp(\n    0px,\n    calc(var(--mc-hub-width) + var(--mc-hub-gap)),\n    calc(100% - var(--mc-conv-width))\n  );"),
        "the stage gives back the hub width so the sigil sits on the same axis: {stage}"
    );
}

fn star_body<'a>(html: &'a str, id: &str) -> &'a str {
    let at = html.find(&format!("data-agent-id=\"{id}\"")).expect("star");
    let body = &html[at..];
    let body = &body[body.find("data-body=\"").expect("body") + "data-body=\"".len()..];
    &body[..body.find('"').expect("end")]
}

#[test]
fn the_sun_shines_as_a_star_and_no_other_agent_ever_does() {
    for view in [
        CosmosView::Field,
        CosmosView::Circle("t1".into()),
        CosmosView::Intimate("nova".into()),
    ] {
        let html = cosmos_html(&crew(view.clone()));
        if html.contains("data-agent-id=\"nova\"") {
            assert_eq!(star_body(&html, "nova"), "star", "{view:?}");
        }
        for id in ["rook", "iris", "vega"] {
            if html.contains(&format!("data-agent-id=\"{id}\"")) {
                assert_ne!(star_body(&html, id), "star", "{id} in {view:?}");
            }
        }
    }
}

#[test]
fn only_the_field_turns_and_a_lone_agent_stays_still() {
    for view in [
        CosmosView::Circle("t1".into()),
        CosmosView::Intimate("rook".into()),
    ] {
        assert!(!cosmos_html(&crew(view)).contains("data-orbit"));
    }
    let alone = ShellBootstrap {
        agents: vec![agent("nova")],
        ..crew(CosmosView::Field)
    };
    assert!(!cosmos_html(&alone).contains("data-orbit"));
}

#[test]
fn the_field_draws_one_dotted_track_per_ring_in_the_suns_hue() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let layer = &html[html.find("data-threads").expect("layer")..];
    let svg = &layer[..layer.find("</svg>").expect("svg end")];
    let layout = field_layout(&["nova", "rook", "iris", "vega"].map(String::from));
    let ring = layout.rings[0];
    let track = svg
        .split("<ellipse")
        .nth(1)
        .and_then(|rest| rest.split('>').next())
        .expect("ring track");
    let hue = Persona::derived_from_seed("nova").hue().get();
    for attr in [
        "class=\"orbit-track\"".to_string(),
        "data-ring=\"0\"".to_string(),
        format!("data-radius=\"{:.4}\"", ring.radius),
        format!("data-period=\"{:.2}\"", ring.period),
        format!("data-bodies=\"{}\"", ring.bodies),
        format!("data-offset=\"{:.4}\"", ring.offset.0),
        "cx=\"50\"".to_string(),
        "cy=\"50\"".to_string(),
        format!("rx=\"{:.4}\"", ring.radius * layout.projection.scale_x()),
        format!("ry=\"{:.4}\"", ring.radius * layout.projection.scale_y()),
        format!("--sigil-hue:{hue};"),
    ] {
        assert!(track.contains(&attr), "{attr} on {track}");
    }
}

#[test]
fn a_thread_names_its_members_in_drawing_order_so_it_can_follow_them() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let layer = &html[html.find("data-threads").expect("layer")..];
    let at = layer.find("data-circle-id=\"t1\"").expect("t1 thread");
    let path = &layer[layer[..at].rfind("<path").expect("path")..];
    let path = &path[..path.find('>').expect("tag end")];
    let members = path
        .split("data-members=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("data-members");
    let mut names: Vec<&str> = members.split(' ').collect();
    assert_eq!(names.len(), 3, "{path}");
    names.sort_unstable();
    assert_eq!(names, ["iris", "rook", "vega"], "{path}");
}

#[test]
fn the_rings_turn_once_the_script_runs_their_clock() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    for needle in [
        "--ring-r",
        "--ring-phase",
        "--ring-period",
        "--ring-sx",
        "--ring-sy",
        "requestAnimationFrame",
    ] {
        assert!(constellation.contains(needle), "{needle}");
    }
    assert!(
        constellation.contains("(phase * Math.PI) / 180 - (Math.PI * 2 * seconds) / period"),
        "the script turns a ring the way the server does"
    );
    let star = ".cosmos[data-view=\"field\"] .star[data-orbit] {";
    let at = APP_CSS.find(star).expect(star);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    for needle in ["z-index", "--orbit-depth"] {
        assert!(rule.contains(needle), "{needle} in {rule}");
    }
    assert!(
        APP_CSS.contains("[data-rings]"),
        "some ranks wear a hoop on the field"
    );
    assert!(
        constellation.contains(":has(.star:hover, .star:focus-within)"),
        "a star pointed at holds the clock so it can be clicked"
    );
}

#[test]
fn threads_follow_their_orbiting_members() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    assert!(constellation.contains("data-members"));
    assert!(constellation.contains("requestAnimationFrame"));
}

/// The `@media (<query>) { … }` blocks of the stylesheet, braces balanced.
fn media_blocks<'a>(css: &'a str, query: &str) -> Vec<&'a str> {
    let opener = format!("@media ({query})");
    let mut blocks = Vec::new();
    let mut from = 0;
    while let Some(offset) = css[from..].find(&opener) {
        let start = from + offset;
        let mut depth = 0usize;
        let mut end = start;
        for (i, ch) in css[start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        blocks.push(&css[start..end]);
        from = end.max(start + 1);
    }
    blocks
}

#[test]
fn the_orrery_ignores_reduced_motion_and_keeps_wall_clock_pace() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    let at = constellation.find("function stepOrbit").expect("stepOrbit");
    let body = &constellation[at..at + constellation[at..].find("\n  }\n").expect("end")];
    assert!(
        body.contains("orbitSeconds += (now - orbitStamp) / 1000"),
        "wall-clock advance: {body}"
    );
    assert!(
        !body.contains("reducedMotion"),
        "orrery pace must not depend on motion preference: {body}"
    );
    assert!(
        media_blocks(APP_CSS, "prefers-reduced-motion: reduce")
            .iter()
            .all(|block| !block.contains("animation-duration: 480s")),
        "the pace lives in the script, which reduced motion cannot freeze"
    );
}

#[test]
fn threads_follow_the_orrery_whatever_the_motion_preference() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    let at = constellation
        .find("function followOrbit()")
        .expect("followOrbit");
    let body = &constellation[at..at + constellation[at..].find("\n  }\n").expect("end")];
    assert!(!body.contains("reducedMotion"), "{body}");
}

/// Custom properties of an inline `style` as a browser reads them: `name:value` pairs split on `;`.
fn declarations(star: &str) -> Vec<(String, String)> {
    let style = star
        .split("style=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("style");
    style
        .split(';')
        .filter(|declaration| !declaration.trim().is_empty())
        .map(|declaration| {
            let (name, value) = declaration.split_once(':').expect("name:value");
            (name.trim().to_string(), value.trim().to_string())
        })
        .collect()
}

#[test]
fn every_field_star_declaration_parses_on_its_own() {
    let html = cosmos_html(&crew(CosmosView::Field));
    for id in ["nova", "rook", "iris", "vega"] {
        let star = star_markup(&html, id);
        for (name, value) in declarations(star) {
            assert!(name.starts_with("--"), "{name} on {star}");
            assert!(
                !value.contains("--") && !value.contains(':'),
                "{name} swallowed the next declaration: {value}"
            );
        }
        let names: Vec<String> = declarations(star).into_iter().map(|(n, _)| n).collect();
        for needed in [
            "--x",
            "--y",
            "--sigil-rigor",
            "--body-d",
            "--body-px",
            "--orbit-depth",
        ] {
            assert!(names.iter().any(|n| n == needed), "{needed} on {star}");
        }
        if id != "nova" {
            for needed in ["--ring-r", "--ring-phase", "--ring-period"] {
                assert!(names.iter().any(|n| n == needed), "{needed} on {star}");
            }
        }
    }
}

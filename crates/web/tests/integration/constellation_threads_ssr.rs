//! WebGL2 constellation field & scene manifest contract (zero 2D SVG threads/sigils in `.field`).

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
fn the_field_emits_no_2d_svg_threads_or_star_sigils() {
    for view in [
        CosmosView::Field,
        CosmosView::Circle("t1".into()),
        CosmosView::Intimate("rook".into()),
    ] {
        let html = cosmos_html(&crew(view.clone()));
        assert!(
            !html.contains("data-threads")
                && !html.contains("class=\"orbit-track\"")
                && !html.contains("class=\"thread\"")
                && !html.contains("--ring-sx:")
                && !html.contains("--ring-sy:")
                && !html.contains("--orbit-pin:"),
            "2D fallback thread layer and flat projection vars must not appear in {view:?}: {html}"
        );
        let const_at = html.find("data-constellation").expect("constellation");
        let constellation =
            &html[const_at..const_at + html[const_at..].find("</ul>").expect("end")];
        assert!(
            !constellation.contains("<svg"),
            "constellation star anchors in {view:?} must not embed 2D SVG sigils: {constellation}"
        );
        assert!(
            constellation.contains("<span class=\"sigil__art\" aria-hidden=\"true\"></span>"),
            "constellation stars keep empty transparent 3D hitbox anchors in {view:?}"
        );
    }
}

#[test]
fn field_stars_anchor_their_hitbox_centre_on_the_projected_3d_body() {
    let selector = "\n.star {";
    let at = APP_CSS.find(selector).expect(selector);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(rule.contains("--sigil-anchor-y"), "{rule}");
    assert!(
        rule.contains("transform: translate(-50%, calc(-1 * var(--sigil-anchor-y)));"),
        "3D star anchor centres hitbox directly without legacy 2D --orbit-pin: {rule}"
    );
    assert!(
        rule.contains("var(--star-px,") && rule.contains("var(--body-px"),
        "the script sizes the body from the 3D camera, with initial rest reference: {rule}"
    );
    let orbit = ".cosmos[data-view=\"field\"] .star[data-orbit] {";
    let at = APP_CSS.find(orbit).expect(orbit);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("transform-origin: 50% var(--sigil-anchor-y)"),
        "{rule}"
    );
    assert!(
        APP_CSS.contains(".field .sigil__art {\n  position: relative;\n  width: var(--body);\n  height: var(--body);\n}"),
        "transparent .sigil__art hitbox must size to --body in all views"
    );
}

#[test]
fn pointing_at_an_orbit_lights_3d_rings_and_petrova_arcs_without_2d_threads() {
    let constellation = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    assert!(constellation.contains("data-circle-members"));
    assert!(constellation.contains("[data-circle-link]"));
    assert!(constellation.contains("lightMemberRing"));
    assert!(constellation.contains("lightCircle("));
    assert!(constellation.contains("lightRing("));
    assert!(constellation.contains(".star[data-orbit]"));
    for forbidden in [
        "[data-threads]",
        ".orbit-track",
        "flatSighting",
        "retraceThreads",
        "sigilPoint",
        "--cam-x",
        "--cam-y",
        "--cam-scale",
    ] {
        assert!(
            !constellation.contains(forbidden),
            "60_constellation.js must not retain 2D fallback token: {forbidden}"
        );
    }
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
fn the_constellation_layer_centres_the_sun_on_the_page_not_beside_the_hub() {
    let rule = "\n.constellation {";
    let at = APP_CSS.find(rule).expect(rule);
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("left: calc(var(--mc-hub-width) + var(--mc-hub-gap));")
            && rule.contains("right: calc(var(--mc-hub-width) + var(--mc-hub-gap));"),
        "the constellation layer mirrors the hub margin on both sides so 50% sits on the page's 50%: {rule}"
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
        views.contains("80rem")
            && views
                .contains("calc(100vw - 2 * (var(--mc-hub-width) + var(--mc-hub-gap)) - 2.5rem)")
            && views.contains("calc(100vw - var(--mc-hub-width) - var(--mc-hub-gap) - 2.5rem)"),
        "spatial conversation width must expand up to 80rem centered on wide screens while keeping a readable floor on compact/split viewports: {views}"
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
        "ringed planets reserve vertical label clearance"
    );
    assert!(
        constellation.contains(":has(.star:hover, .star:focus-within)"),
        "a star pointed at holds the clock so it can be clicked"
    );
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

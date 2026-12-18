//! The meridian hub: glyph stations paired with Sora inscriptions instead of a text sidebar.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::meridian::{TEXT_FONT_PATH, TEXT_FONT_TTF};
use krewos_web::persona::Persona;
use krewos_web::styles::APP_CSS;

fn agent(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: name.into(),
        title: String::new(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    }
}

fn crew(view: CosmosView) -> ShellBootstrap {
    ShellBootstrap {
        view,
        agents: vec![
            agent("nova", "Nova"),
            agent("rook", "Rook"),
            agent("iris", "Iris"),
        ],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        ..Default::default()
    }
}

/// The `<nav data-circles>` region only.
fn nav(html: &str) -> &str {
    let start = html.find("<nav").expect("nav");
    let end = html[start..].find("</nav>").expect("nav end") + start;
    &html[start..end]
}

fn hue_of(id: &str) -> u16 {
    Persona::derived_from_seed(id).hue().get()
}

/// Rule body of the first CSS block whose selector list contains `selector`.
fn css_rule<'a>(selector: &str) -> &'a str {
    let at = APP_CSS
        .find(selector)
        .unwrap_or_else(|| panic!("css selector {selector}"));
    let body = &APP_CSS[at..];
    let open = body.find('{').expect("rule open") + 1;
    let close = body[open..].find('}').expect("rule close") + open;
    &body[open..close]
}

#[test]
fn every_hub_label_is_an_inscription_carrying_its_plain_text() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let nav = nav(&html);
    for label in [
        "Cosmos",
        "Rook · Iris",
        "Create",
        "New agent",
        "New circle",
        "Browser",
        "Explorer",
        "Routines",
        "Sign out",
    ] {
        let marker = format!("<span data-inscription=\"{label}\" class=\"inscription\">");
        let at = nav
            .find(&marker)
            .unwrap_or_else(|| panic!("inscription {label}: {nav}"));
        assert!(
            nav[at + marker.len()..].starts_with(&format!(
                "<span class=\"inscription__plain\">{label}</span>"
            )),
            "plain text stays in the DOM for assistive tech and scripts: {label}"
        );
    }
    assert!(
        !nav.contains("data-inscription=\"Workspace\""),
        "Meridian station inscription must say Explorer instead of Workspace: {nav}"
    );
}

#[test]
fn hub_stations_are_glyphs_not_pills() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let nav = nav(&html);
    assert!(nav.contains("class=\"meridian__glyph meridian__glyph--pole\""));
    assert!(nav.contains("class=\"meridian__glyph meridian__glyph--nova\""));
    assert!(nav.contains("class=\"meridian__glyph meridian__glyph--orbit\""));
    assert!(nav.contains("class=\"meridian__glyph meridian__glyph--browser\""));
    assert!(nav.contains("class=\"meridian__glyph meridian__glyph--eclipse\""));
    assert_eq!(
        nav.matches("aria-hidden=\"true\"").count(),
        nav.matches("<svg").count(),
        "every glyph is decorative; the inscription names the station"
    );
    assert!(!nav.contains(">+<"), "the create trigger is a nova glyph");
}

#[test]
fn a_circle_orbit_shows_one_moon_per_member_in_its_hue() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let nav = nav(&html);
    let row = &nav[nav.find("data-circle-row").expect("circle row")..];
    let orbit_end = row.find("</svg>").expect("orbit svg");
    let orbit = &row[..orbit_end];
    assert_eq!(orbit.matches("class=\"orbit__moon\"").count(), 2, "{orbit}");
    for id in ["rook", "iris"] {
        assert!(
            orbit.contains(&format!("--sigil-hue:{}", hue_of(id))),
            "moon of {id} carries its sigil hue: {orbit}"
        );
    }
}

#[test]
fn the_nova_ends_the_meridian_after_the_circles_and_sign_out_closes_the_thread() {
    let html = cosmos_html(&crew(CosmosView::Field));
    let nav = nav(&html);
    let rows = nav.find("data-circles-list").expect("rows");
    let create = nav.find("data-circles-create").expect("create");
    let form = nav.find("id=\"circle-form\"").expect("circle form");
    let tools = nav.find("data-circles-tools").expect("tools group");
    let workspace = nav
        .find("data-circles-workspace")
        .expect("workspace station");
    let browser = nav.find("data-circles-browser").expect("browser station");
    let routines = nav.find("data-circles-routines").expect("routines station");
    let logout = nav.find("action=\"/logout\"").expect("logout form");
    assert!(
        rows < create
            && create < form
            && form < tools
            && tools < browser
            && browser < workspace
            && workspace < routines
            && routines < logout,
        "pole, orbits, nova, ritual, then bottom-anchored tools (Browser -> Explorer -> Routines), then Sign out"
    );
    let browser_start = nav[..browser].rfind("<button").expect("browser button");
    let browser_end = nav[browser..].find("</button>").expect("browser end") + browser + 9;
    let browser_block = &nav[browser_start..browser_end];
    assert!(browser_block.contains("type=\"button\""), "{browser_block}");
    assert!(
        browser_block.contains("class=\"glyph__halo\"")
            && browser_block.contains("class=\"glyph__ray\"")
            && browser_block.contains("class=\"glyph__ray glyph__ray--short\""),
        "browser glyph is a stellar compass with filled north/south rays inside a halo: {browser_block}"
    );
    assert!(
        browser_block.contains("meridian__glyph--browser"),
        "{browser_block}"
    );
    assert!(
        browser_block.contains("data-inscription=\"Browser\""),
        "{browser_block}"
    );
    let logout_block = &nav[logout..];
    assert!(logout_block.contains("method=\"post\""), "{logout_block}");
    assert!(
        logout_block.contains("meridian__glyph--eclipse"),
        "{logout_block}"
    );
    assert!(
        logout_block.contains("data-inscription=\"Sign out\""),
        "{logout_block}"
    );
}

#[test]
fn agent_names_in_the_field_are_inscriptions_too() {
    let html = cosmos_html(&crew(CosmosView::Field));
    assert!(
        html.contains(
            "<span data-agent-name data-inscription=\"Nova\" class=\"sigil__name inscription\">\
             <span class=\"inscription__plain\">Nova</span></span>"
        ),
        "{html}"
    );
}

#[test]
fn inscriptions_render_in_plain_sora_by_default() {
    let face = css_rule("@font-face");
    assert!(face.contains("font-family: \"Sora\""), "{face}");
    assert!(
        face.contains(&format!("url(\"{TEXT_FONT_PATH}\") format(\"truetype\")")),
        "{face}"
    );
    let cipher = css_rule("\n.inscription::before {");
    assert!(
        cipher.contains("display: none"),
        "inscriptions suppress any ::before cipher layer: {cipher}"
    );
    let plain = css_rule("\n.inscription__plain {");
    assert!(
        plain.contains("opacity: 1") && plain.contains("clip-path: none"),
        "inscriptions are immediately legible in Sora: {plain}"
    );
}

#[test]
fn the_text_font_is_the_bundled_truetype_file() {
    assert!(TEXT_FONT_PATH.starts_with("/fonts/"));
    assert!(TEXT_FONT_PATH.ends_with(".ttf"));
    assert!(
        TEXT_FONT_TTF.starts_with(&[0x00, 0x01, 0x00, 0x00]),
        "sfnt header"
    );
}

#[test]
fn a_star_shows_its_name_and_title_but_not_its_description() {
    let mut bootstrap = crew(CosmosView::Field);
    bootstrap.agents[0].title = "Cartographer".into();
    bootstrap.agents[0].description = "Maps unknown codebases.".into();
    let html = cosmos_html(&bootstrap);
    let star = &html[html.find("data-agent-id=\"nova\"").expect("nova star")..];
    let star = &star[..star.find("</li>").expect("star end")];
    assert!(star.contains("data-inscription=\"Nova\""), "{star}");
    assert!(star.contains("Cartographer</span></span></p>"), "{star}");
    assert!(!star.contains("Maps unknown codebases."), "{star}");
    assert!(!star.contains("sigil__description"), "{star}");
}

#[test]
fn meridian_labels_always_render_in_plain_sora() {
    let plain = css_rule("\n.circles .inscription__plain {");
    assert!(
        plain.contains("opacity: 1") && plain.contains("clip-path: none"),
        "meridian labels must always render in plain Sora: {plain}"
    );
    let cipher = css_rule("\n.circles .inscription::before {");
    assert!(
        cipher.contains("display: none"),
        "meridian suppresses ::before layer completely: {cipher}"
    );
}

#[test]
fn meridian_expands_on_hover_and_anchors_sign_out_at_bottom_in_obsidian_palette() {
    let circles = css_rule("\n.circles {");
    assert!(
        circles.contains("--meridian-expand-width:") && circles.contains("overflow: visible"),
        "meridian rail must allow smooth label & card expansion: {circles}"
    );
    let slot = css_rule("\n.meridian__glyph-slot {");
    assert!(
        !slot.contains("var(--void-2)"),
        "glyph slot must not paint a navy --void-2 disc over the black sky: {slot}"
    );
    let tools = css_rule("\n.circles__tools {");
    assert!(
        tools.contains("margin-top: auto") && tools.contains("gap: var(--meridian-gap)"),
        "tools trio (Browser -> Explorer -> Routines) anchors at the bottom of the meridian thread: {tools}"
    );
    let logout = css_rule("\n.circles__logout {");
    assert!(
        logout.contains("margin-top: 2.375rem"),
        "eclipse sign-out station sits below the tools trio with a 38px breathing gap: {logout}"
    );
}

fn station_tag<'a>(nav_html: &'a str, attr: &str) -> &'a str {
    let at = nav_html
        .find(attr)
        .unwrap_or_else(|| panic!("missing {attr}"));
    let start = nav_html[..at].rfind('<').expect("tag start");
    let end = at + nav_html[at..].find('>').expect("tag end");
    &nav_html[start..=end]
}

#[test]
fn meridian_tools_reflect_live_tool_and_routine_activity_states() {
    use krewos_events::Presence;
    use krewos_web::bootstrap::PresenceView;

    let mut field = crew(CosmosView::Field);
    field.running_routine_agent_ids.insert("rook".into());
    field.pending_vault_request_agent_ids.insert("rook".into());
    field.presence.insert(
        "rook".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("browser_navigate".into()),
        },
    );
    field.presence.insert(
        "iris".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("shell_exec".into()),
        },
    );
    field.presence.insert(
        "nova".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("edit_file".into()),
        },
    );

    let field_nav = nav(&cosmos_html(&field)).to_string();
    for attr in [
        "data-circles-browser",
        "data-circles-workspace",
        "data-circles-permissions",
        "data-circles-routines",
        "data-circles-terminal",
        "data-circles-vault",
    ] {
        let tag = station_tag(&field_nav, attr);
        assert!(
            !tag.contains("data-tool-state"),
            "Cosmos (field) view must never show notification badges on {attr}: {tag}"
        );
    }

    let mut circle = crew(CosmosView::Circle("t1".into()));
    circle.presence = field.presence.clone();
    circle.running_routine_agent_ids = field.running_routine_agent_ids.clone();
    circle.pending_vault_request_agent_ids = field.pending_vault_request_agent_ids.clone();
    let circle_nav = nav(&cosmos_html(&circle)).to_string();
    for attr in [
        "data-circles-browser",
        "data-circles-workspace",
        "data-circles-permissions",
        "data-circles-routines",
        "data-circles-terminal",
        "data-circles-vault",
    ] {
        let tag = station_tag(&circle_nav, attr);
        assert!(
            !tag.contains("data-tool-state"),
            "Circle view must never show notification badges on {attr}: {tag}"
        );
    }

    let mut intimate_iris = crew(CosmosView::Intimate("iris".into()));
    intimate_iris.presence = field.presence.clone();
    intimate_iris.running_routine_agent_ids = field.running_routine_agent_ids.clone();
    intimate_iris.pending_vault_request_agent_ids = field.pending_vault_request_agent_ids.clone();
    let iris_nav = nav(&cosmos_html(&intimate_iris)).to_string();

    for quiet_attr in [
        "data-circles-browser",
        "data-circles-workspace",
        "data-circles-permissions",
        "data-circles-routines",
        "data-circles-vault",
    ] {
        let tag = station_tag(&iris_nav, quiet_attr);
        assert!(
            !tag.contains("data-tool-state"),
            "Iris intimate view must ignore Rook/Nova activity on {quiet_attr}: {tag}"
        );
    }
    let iris_term = station_tag(&iris_nav, "data-circles-terminal");
    assert!(
        iris_term.contains("data-tool-state=\"busy\""),
        "Iris running shell_exec must light Terminal in Iris view: {iris_term}"
    );
    assert!(
        iris_term.contains(&format!("--sigil-hue:{}", hue_of("iris"))),
        "{iris_term}"
    );

    let mut intimate_rook = crew(CosmosView::Intimate("rook".into()));
    intimate_rook.presence = field.presence.clone();
    intimate_rook.running_routine_agent_ids = field.running_routine_agent_ids.clone();
    intimate_rook.pending_vault_request_agent_ids = field.pending_vault_request_agent_ids.clone();
    let rook_html = cosmos_html(&intimate_rook);
    let rook_nav = nav(&rook_html);

    let br_tag = station_tag(rook_nav, "data-circles-browser");
    assert!(br_tag.contains("data-tool-state=\"busy\""), "{br_tag}");
    assert!(
        br_tag.contains(&format!("--sigil-hue:{}", hue_of("rook"))),
        "{br_tag}"
    );
    let rt_tag = station_tag(rook_nav, "data-circles-routines");
    assert!(rt_tag.contains("data-tool-state=\"busy\""), "{rt_tag}");
    assert!(
        rt_tag.contains(&format!("--sigil-hue:{}", hue_of("rook"))),
        "{rt_tag}"
    );
    let vt_tag = station_tag(rook_nav, "data-circles-vault");
    assert!(vt_tag.contains("data-tool-state=\"busy\""), "{vt_tag}");
    assert!(
        vt_tag.contains(&format!("--sigil-hue:{}", hue_of("rook"))),
        "{vt_tag}"
    );
    assert!(
        !station_tag(rook_nav, "data-circles-terminal").contains("data-tool-state"),
        "Rook intimate view must not show Iris's shell_exec on Terminal"
    );

    let mut rook_idle_routines = crew(CosmosView::Intimate("rook".into()));
    rook_idle_routines.presence.insert(
        "rook".into(),
        PresenceView {
            presence: Presence::Idle,
            tool_name: None,
        },
    );
    let rook_idle_nav = nav(&cosmos_html(&rook_idle_routines)).to_string();
    assert!(
        !station_tag(&rook_idle_nav, "data-circles-routines").contains("data-tool-state"),
        "Routines station must stay quiet when Rook has no running routine"
    );

    let busy_after =
        css_rule("\n.circles__tools .meridian__station[data-tool-state=\"busy\"]::after {");
    assert!(
        busy_after.contains("order: 1") && busy_after.contains("mc-tool-bead-pulse"),
        "busy tool dot must sit immediately after label (order: 1) and pulse: {busy_after}"
    );
    let shortcut = css_rule("\n.meridian__shortcut {");
    assert!(
        shortcut.contains("order: 2") && shortcut.contains("margin-left: auto"),
        "shortcut keycap must stay flush right after the dot: {shortcut}"
    );
    for forbidden in [
        "data-tool-state=\"scheduled\"",
        "data-tool-state=\"attention\"",
        "mc-tool-core-pulse",
        "mc-browser-compass",
        "[data-tool-state=\"busy\"] .meridian__glyph",
    ] {
        assert!(
            !APP_CSS.contains(forbidden),
            "obsolete tool badge CSS rule must be removed: {forbidden}"
        );
    }
}

#[test]
fn circle_labels_dissolve_softly_when_truncated_even_when_active_or_hovered() {
    let label = css_rule("\n.circles__link .inscription__plain {");
    assert!(
        label.contains("text-overflow: clip") && label.contains("mask-image: linear-gradient("),
        "circle labels must dissolve with a fade mask instead of cutting off with '...': {label}"
    );
    assert!(
        !APP_CSS.contains(".circles__link[aria-current=\"page\"] {\n  mask-image: none;"),
        "active circle must keep the truncation fade effect"
    );
    assert!(
        !APP_CSS.contains(".circles__row:has([aria-current=\"page\"])")
            && !APP_CSS.contains("max-width: var(--meridian-expand-width)"),
        "active and hovered circles must stay bounded to the meridian hub column instead of overflowing into the group conversation"
    );
}

#[test]
fn circle_rows_normalize_width_across_the_meridian_column_so_edit_icons_align_vertically() {
    let station = css_rule("\n.meridian__station {");
    assert!(
        station.contains("width: 100%;") && !station.contains("width: fit-content;"),
        "every Meridian station (Cosmos, circles, Create, tools, Sign out) must standardize to 100% column width: {station}"
    );
    let create_trigger = css_rule("\n.circles__create-trigger {");
    assert!(
        !create_trigger.contains("width: fit-content;"),
        "Create station must inherit the standardized 100% Meridian width: {create_trigger}"
    );
    let tool_reset = css_rule(
        "\n.circles__workspace,\n.circles__terminal,\n.circles__browser,\n.circles__routines,\n.circles__vault,\n.circles__permissions,\n.circles__logout-button {",
    );
    assert!(
        tool_reset.contains("width: 100%;") && !tool_reset.contains("width: fit-content;"),
        "tools and Sign out stations must standardize to 100% Meridian width: {tool_reset}"
    );
    let row = css_rule("\n.circles__row {");
    assert!(
        row.contains("width: 100%;") && !row.contains("width: fit-content;"),
        "circle rows span the full meridian column width so edit icons align vertically: {row}"
    );
    let link = css_rule("\n.circles__link {");
    assert!(
        link.contains("width: 100%;"),
        "circle pills span the full row width regardless of label length: {link}"
    );
}

#[test]
fn circle_rows_touch_contiguously_with_zero_inter_row_dead_zone_for_petrova_sweep() {
    let rows = css_rule("\n.circles__rows {");
    assert!(
        rows.contains("gap: 0;") && rows.contains("align-content: start;"),
        "circles list must have zero grid gap and start-aligned tracks so no dead space appears between rows at any viewport height: {rows}"
    );
    let row = css_rule("\n.circles__row {");
    assert!(
        row.contains("padding-block:"),
        "each circle row carries its own vertical padding so contiguous row hit-boxes keep pill breathing room: {row}"
    );
    let constellation = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("60_constellation"))
        .map(|(_, src)| *src)
        .expect("constellation module");
    assert!(
        constellation.contains("circleRowFromTarget")
            && constellation.contains("[data-circles-list]"),
        "circle hover lighting must resolve from the full [data-circle-row] hit-box and stay continuous across [data-circles-list] sweeps"
    );
}

#[test]
fn meridian_stations_share_uniform_vertical_spacing_without_phantom_gaps() {
    let circles = css_rule("\n.circles {");
    assert!(
        circles.contains("--meridian-gap:") && circles.contains("gap: var(--meridian-gap);"),
        "meridian must drive station spacing from a single --meridian-gap token: {circles}"
    );
    let bar = css_rule("\n.circles__bar {");
    assert!(
        bar.contains("margin-bottom: 0;"),
        "Cosmos bar must not add extra bottom margin on top of --meridian-gap: {bar}"
    );
    let rows = css_rule("\n.circles__rows {");
    let row = css_rule("\n.circles__row {");
    assert!(
        rows.contains("margin: calc(var(--meridian-gap) / -2) 0;")
            && row.contains("padding-block: calc(var(--meridian-gap) / 2);"),
        "circle rows must keep contiguous hit-boxes while matching --meridian-gap at the edges and between rows: {rows} / {row}"
    );
    let create = css_rule("\n.circles__create {");
    let menu = css_rule("\n.circles__create-menu {");
    assert!(
        create.contains("margin-top: 0;")
            && menu.contains("gap: var(--meridian-gap);")
            && menu.contains("margin: var(--meridian-gap) 0 0;"),
        "Create and its submenu items must use the same --meridian-gap spacing: {create} / {menu}"
    );
    let closed_form = css_rule("\n.circle-form:not([open]):not(:target) {");
    assert!(
        closed_form.contains("display: none;"),
        "closed #circle-form details must not occupy a flex slot or create a double gap above Workspace: {closed_form}"
    );
    let hover = css_rule("\n.meridian__station:not(.circles__rename-form):hover,");
    assert!(
        hover.contains("z-index: 1;"),
        "hovered meridian station must sit at z-index 1: {hover}"
    );
    let focus = css_rule("\n.meridian__station:not(.circles__rename-form):focus-visible {");
    assert!(
        focus.contains("outline-offset: -1px;") && focus.contains("z-index: 2;"),
        "focused meridian station must hug its 1px pill border (outline-offset: -1px) and sit above hovered neighbors (z-index: 2) so hovering Create never overlaps Cosmos's blue outline: {focus}"
    );
}

#[test]
fn many_circles_scroll_inside_the_meridian_without_clipping_the_circle_creation_card() {
    let circles = css_rule("\n.circles {");
    assert!(
        circles.contains("box-sizing: border-box;")
            && circles.contains("height: calc(100dvh - 2.5rem);")
            && circles.contains("max-height: calc(100dvh - 2.5rem);"),
        "meridian nav must bound its height to the viewport so fixed stations stay on screen: {circles}"
    );
    let rows = css_rule("\n.circles__rows {");
    assert!(
        rows.contains("flex: 0 1 auto;")
            && rows.contains("min-height: 0;")
            && rows.contains("overflow-y: auto;"),
        "circles list must shrink and scroll vertically when many circles exist: {rows}"
    );
    let open_form = css_rule("\n.circle-form {");
    assert!(
        open_form.contains("position: absolute;")
            && !APP_CSS
                .contains(".circles:has(.circle-form[open], .circle-form:target) .circles__rows")
            && !APP_CSS.contains(".circles:has(.circle-form[open]) .circles__create"),
        "opening #circle-form must not hide Create, shrink .circles__rows, or add a flex gap in the meridian: {open_form}"
    );
    let ritual_form = css_rule("\n.circle-form__form {");
    assert!(
        ritual_form.contains("max-height:") && ritual_form.contains("overflow-y: auto;"),
        "circle creation card must stay scrollable inside the viewport even with many agents: {ritual_form}"
    );
}

#[test]
fn meridian_circles_snap_and_quantize_to_whole_rows_so_station_spacing_stays_uniform() {
    let circles = css_rule("\n.circles {");
    assert!(
        circles.contains("--circle-row-step:"),
        "meridian must define the single-row step token for quantized circle slots: {circles}"
    );
    let rows = css_rule("\n.circles__rows {");
    assert!(
        rows.contains("scroll-snap-type: y mandatory;"),
        "circles list must magnetically snap vertically row by row: {rows}"
    );
    let row = css_rule("\n.circles__row {");
    assert!(
        row.contains("scroll-snap-align: start;"),
        "each circle row must snap cleanly to the top edge of the meridian list: {row}"
    );
    assert!(
        !APP_CSS.contains(".circles__rows:has(.circles__rename-form:not([hidden]))")
            && !APP_CSS.contains(".circles__row:has(.circles__rename-form:not([hidden]))")
            && !APP_CSS.contains(".circles:has(.circle-form[open], .circle-form:target, .circles__rename-form:not([hidden]))"),
        "centered circle creation and reshape modals must never mutate meridian row width, snapping, or Sign out spacing"
    );
    let circles_js = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    for needle in ["syncCirclesMagnet", "snapCircleRowIntoView"] {
        assert!(
            circles_js.contains(needle),
            "90_circles.js must quantize visible circle rows and snap active rows via {needle}"
        );
    }
}

#[test]
fn create_and_circle_reshape_keep_meridian_stations_visible_active_and_toggleable() {
    let circles_js = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    let genesis_js = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("85_genesis"))
        .map(|(_, src)| *src)
        .expect("genesis module");
    assert!(
        !circles_js.contains("link.hidden = true"),
        "reshaping a circle must keep its meridian station link visible"
    );
    assert!(
        circles_js.contains("forwardMeridianBackdropClick(event, \"[data-circles-create]\")")
            && genesis_js
                .contains("forwardMeridianBackdropClick(event, \"[data-circles-create]\")"),
        "backdrop clicks on Create while New agent or New circle is open must close the modal without reopening the Create submenu"
    );
    assert!(
        APP_CSS.contains(
            ".circles__row:has([data-circle-rename-form]:not([hidden])) > a.meridian__station"
        ),
        "reshaping a circle must highlight its station pill in the meridian"
    );
}

#[test]
fn clicking_a_meridian_station_while_a_tool_panel_is_open_switches_in_one_click() {
    let circles_js = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    for needle in [
        "closeOtherConsoles",
        "forwardMeridianBackdropClick",
        "syncMeridianBackdropHover",
        "meridianTargetAtPoint",
        "data-meridian-hover",
        "data-meridian-pointer",
        "elementFromPoint",
    ] {
        assert!(
            circles_js.contains(needle),
            "90_circles.js must provide one-click meridian switch and hover/cursor helper {needle}"
        );
    }
    assert!(
        APP_CSS.contains(".genesis__dialog:modal[data-meridian-pointer]")
            && APP_CSS.contains("cursor: pointer")
            && APP_CSS.contains("[data-meridian-hover]"),
        "CSS must mirror meridian station hover state and pointer cursor when a modal dialog is open"
    );
    for prefix in [
        "92_workspace",
        "93_browser",
        "94_routines",
        "95_vault",
        "96_terminal",
    ] {
        let src = krewos_web::shell_progressive::SHELL_JS_MODULES
            .iter()
            .find(|(file, _)| file.starts_with(prefix))
            .map(|(_, src)| *src)
            .unwrap_or_else(|| panic!("module {prefix}"));
        assert!(
            src.contains("closeOtherConsoles") && src.contains("forwardMeridianBackdropClick"),
            "{prefix} must close other consoles on open and forward backdrop clicks to the meridian"
        );
    }
}

#[test]
fn open_panel_fades_cosmos_background_under_meridian_without_dimming_meridian_tools() {
    let backdrop_selector = ".genesis__dialog::backdrop {";
    let backdrop_start = APP_CSS
        .find(backdrop_selector)
        .expect(".genesis__dialog::backdrop rule must exist");
    let backdrop_rest = &APP_CSS[backdrop_start..];
    let backdrop_end = backdrop_rest.find('}').expect("closing brace");
    let backdrop_block = &backdrop_rest[..=backdrop_end];
    assert!(
        backdrop_block.contains("background: transparent;"),
        ".genesis__dialog::backdrop must stay transparent in the top layer so it never dims the meridian: {backdrop_block}"
    );

    let field_after_selector = ".field::after {";
    let field_after_start = APP_CSS
        .find(field_after_selector)
        .expect(".field::after background fade rule must exist");
    let field_after_rest = &APP_CSS[field_after_start..];
    let field_after_end = field_after_rest.find('}').expect("closing brace");
    let field_after_block = &field_after_rest[..=field_after_end];
    assert!(
        field_after_block.contains("linear-gradient")
            && field_after_block.contains("rgb(4 5 10 / 0.72)")
            && field_after_block.contains("pointer-events: none"),
        ".field::after must render the vertical obsidian fade over the 3D background under the meridian: {field_after_block}"
    );
    assert!(
        APP_CSS.contains("> .field::after {")
            && APP_CSS.contains(".genesis__dialog:modal")
            && APP_CSS.contains(".circle-form:is([open], :target)"),
        "opening any modal panel or circle ritual must activate .field::after background fade"
    );
}

#[test]
fn meridian_tool_badges_js_scopes_to_intimate_agent_only_and_clears_field_and_circle() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const circlesSrc = fs.readFileSync(path.join(process.cwd(), "src/js/90_circles.js"), "utf8");

function makeEl(attrs = {}) {
  const map = new Map(Object.entries(attrs).map(([k, v]) => [k, String(v)]));
  return {
    attrs: map,
    style: {},
    children: [],
    getAttribute(k) { return map.has(k) ? map.get(k) : null; },
    setAttribute(k, v) { map.set(k, String(v)); },
    removeAttribute(k) { map.delete(k); },
    hasAttribute(k) { return map.has(k); },
    toggleAttribute(k, force) {
      const on = force === undefined ? !map.has(k) : Boolean(force);
      if (on) map.set(k, ""); else map.delete(k);
      return on;
    },
    matches() { return false; },
    closest() { return null; },
  };
}

const stars = {
  alice: makeEl({ "data-agent-id": "alice", "data-agent-state": "idle", "data-in-view": "true", style: "--sigil-hue: 120;" }),
  bob: makeEl({ "data-agent-id": "bob", "data-agent-state": "idle", "data-in-view": "true", style: "--sigil-hue: 240;" }),
};
const stations = {
  browser: makeEl({ "data-circles-browser": "", "data-meridian-tool": "browser" }),
  workspace: makeEl({ "data-circles-workspace": "", "data-meridian-tool": "workspace" }),
  permissions: makeEl({ "data-circles-permissions": "", "data-meridian-tool": "permissions" }),
  routines: makeEl({ "data-circles-routines": "", "data-meridian-tool": "routines" }),
  terminal: makeEl({ "data-circles-terminal": "", "data-meridian-tool": "terminal" }),
  vault: makeEl({ "data-circles-vault": "", "data-meridian-tool": "vault" }),
};
const pills = {
  wsAlice: makeEl({ "data-workspace-agent": "alice" }),
  brAlice: makeEl({ "data-browser-agent": "alice" }),
  wsBob: makeEl({ "data-workspace-agent": "bob" }),
  brBob: makeEl({ "data-browser-agent": "bob" }),
};
const routinesConsole = makeEl({ "data-routines-console": "" });
const vaultConsole = makeEl({ "data-vault-console": "" });
const toolsGroup = makeEl({ "data-circles-tools": "" });

let viewKind = "field";
let viewId = "";
let visibleStars = [stars.alice, stars.bob];
const eventHandlers = new Map();

const sandbox = {
  console,
  Map,
  Set,
  URLSearchParams,
  Element: Object,
  HTMLDetailsElement: function() {},
  navigator: { platform: "Win32" },
  localStorage: { getItem: () => null, removeItem: () => {} },
  sessionStorage: { getItem: () => null, setItem: () => {} },
  document: { addEventListener: () => {} },
  window: { addEventListener: () => {} },
  cssEscape: (v) => String(v),
  cosmosData: (attr) => {
    if (attr === "data-view") return viewKind;
    if (attr === "data-view-id") return viewId;
    if (attr === "data-presence-labels") return JSON.stringify({ idle: "idle", tool: "using tool" });
    return "";
  },
  starOf: (id) => visibleStars.find((s) => s.getAttribute("data-agent-id") === id) || null,
  orreryView: () => ({ setPresence: () => {} }),
  onEvent: (name, fn) => {
    if (!eventHandlers.has(name)) eventHandlers.set(name, []);
    eventHandlers.get(name).push(fn);
  },
  $: (sel) => {
    if (sel === "[data-circles-browser]") return stations.browser;
    if (sel === "[data-circles-workspace]") return stations.workspace;
    if (sel === "[data-circles-permissions]") return stations.permissions;
    if (sel === "[data-circles-routines]") return stations.routines;
    if (sel === "[data-circles-terminal]") return stations.terminal;
    if (sel === "[data-circles-vault]") return stations.vault;
    if (sel === "[data-routines-console]") return routinesConsole;
    if (sel === "[data-vault-console]") return vaultConsole;
    if (sel === "[data-circles-tools]") return toolsGroup;
    return null;
  },
  $$: (sel) => {
    if (sel === "[data-constellation] [data-agent-id]") return visibleStars;
    if (sel === "[data-meridian-tool]") return Object.values(stations);
    if (sel.includes('workspace__agent-pill[data-workspace-agent="alice"]')) return [pills.wsAlice];
    if (sel.includes('browser__agent-pill[data-browser-agent="alice"]')) return [pills.brAlice];
    if (sel.includes('workspace__agent-pill[data-workspace-agent="bob"]')) return [pills.wsBob];
    if (sel.includes('browser__agent-pill[data-browser-agent="bob"]')) return [pills.brBob];
    return [];
  },
};

function emit(name, payload) {
  for (const fn of eventHandlers.get(name) || []) fn(payload);
}

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${circlesSrc}\nwireCircles();\nglobalThis.__test = { hydrateVisibleAgentTools, syncMeridianToolStations };\n})();`,
  sandbox,
);

// 1. Alice uses browser in Cosmos (field) view: NO Meridian dots, but Alice's browser pill lights up.
emit("presence.changed", { agent_id: "alice", presence: "tool", tool_name: "browser_navigate" });
routinesConsole.setAttribute("data-routines-running-agents", "alice");
vaultConsole.setAttribute("data-vault-pending-agents", "alice");
sandbox.__test.syncMeridianToolStations();
for (const [k, st] of Object.entries(stations)) {
  assert.equal(st.getAttribute("data-tool-state"), null, `field view must keep ${k} quiet`);
}
assert.equal(pills.brAlice.hasAttribute("data-lit"), true, "console browser pill for Alice stays lit");

// 2. Circle view: still zero Meridian dots even when Alice is active.
viewKind = "circle";
viewId = "c1";
sandbox.__test.syncMeridianToolStations();
for (const [k, st] of Object.entries(stations)) {
  assert.equal(st.getAttribute("data-tool-state"), null, `circle view must keep ${k} quiet`);
}

// 3. Switch to Bob's 1:1 view (SSR hydration with Alice still running browser): Alice's activity must NOT bleed into Bob's view.
viewKind = "intimate";
viewId = "bob";
visibleStars = [stars.bob];
toolsGroup.setAttribute("data-active-agent-tools", JSON.stringify({ alice: "browser_navigate" }));
sandbox.__test.hydrateVisibleAgentTools();
sandbox.__test.syncMeridianToolStations();
for (const [k, st] of Object.entries(stations)) {
  assert.equal(st.getAttribute("data-tool-state"), null, `Bob view must ignore Alice activity on ${k}`);
}

// 4. Bob runs shell_exec -> Terminal lights up with Bob's hue (240).
emit("presence.changed", { agent_id: "bob", presence: "tool", tool_name: "shell_exec" });
assert.equal(stations.terminal.getAttribute("data-tool-state"), "busy");
assert.equal(stations.terminal.getAttribute("style"), "--sigil-hue: 240;");
assert.equal(stations.browser.getAttribute("data-tool-state"), null);

// 5. Bob runs edit_file -> Explorer lights up, Terminal turns off.
emit("presence.changed", { agent_id: "bob", presence: "tool", tool_name: "edit_file" });
assert.equal(stations.workspace.getAttribute("data-tool-state"), "busy");
assert.equal(stations.workspace.getAttribute("style"), "--sigil-hue: 240;");
assert.equal(stations.terminal.getAttribute("data-tool-state"), null);

// 6. Bob returns to idle, but has running routine + pending vault request -> Routines & Vault light up, Permissions stays quiet.
emit("presence.changed", { agent_id: "bob", presence: "idle" });
routinesConsole.setAttribute("data-routines-running-agents", "alice bob");
vaultConsole.setAttribute("data-vault-pending-agents", "bob");
sandbox.__test.syncMeridianToolStations();
assert.equal(stations.routines.getAttribute("data-tool-state"), "busy");
assert.equal(stations.routines.getAttribute("style"), "--sigil-hue: 240;");
assert.equal(stations.vault.getAttribute("data-tool-state"), "busy");
assert.equal(stations.vault.getAttribute("style"), "--sigil-hue: 240;");
assert.equal(stations.permissions.getAttribute("data-tool-state"), null);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "meridian tool badges JS harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

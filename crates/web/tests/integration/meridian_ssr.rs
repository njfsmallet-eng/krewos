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

#[test]
fn meridian_tools_reflect_live_tool_and_routine_activity_states() {
    use krewos_events::Presence;
    use krewos_web::bootstrap::PresenceView;

    let mut bootstrap = crew(CosmosView::Field);
    bootstrap.active_routines_count = 2;
    bootstrap.routines_hue = Some(Persona::derived_from_seed("nova").hue());
    bootstrap.presence.insert(
        "rook".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("browser_navigate".into()),
        },
    );
    bootstrap.presence.insert(
        "iris".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("shell_exec".into()),
        },
    );

    let html = cosmos_html(&bootstrap);
    let nav = nav(&html);

    let ws_at = nav.find("data-circles-workspace").expect("workspace");
    let ws_tag = &nav[nav[..ws_at].rfind('<').unwrap()..ws_at + nav[ws_at..].find('>').unwrap()];
    assert!(
        !ws_tag.contains("data-tool-state"),
        "Explorer station must stay quiet during shell_exec: {ws_tag}"
    );

    let term_at = nav.find("data-circles-terminal").expect("terminal");
    let term_tag =
        &nav[nav[..term_at].rfind('<').unwrap()..term_at + nav[term_at..].find('>').unwrap()];
    assert!(
        !term_tag.contains("data-tool-state"),
        "Terminal station must stay quiet during shell_exec: {term_tag}"
    );

    let br_at = nav.find("data-circles-browser").expect("browser");
    let br_tag = &nav[nav[..br_at].rfind('<').unwrap()..br_at + nav[br_at..].find('>').unwrap()];
    assert!(br_tag.contains("data-tool-state=\"busy\""), "{br_tag}");
    assert!(
        br_tag.contains(&format!("--sigil-hue:{}", hue_of("rook"))),
        "{br_tag}"
    );

    let rt_at = nav.find("data-circles-routines").expect("routines");
    let rt_tag = &nav[nav[..rt_at].rfind('<').unwrap()..rt_at + nav[rt_at..].find('>').unwrap()];
    assert!(rt_tag.contains("data-tool-state=\"scheduled\""), "{rt_tag}");
    assert!(
        rt_tag.contains(&format!("--sigil-hue:{}", hue_of("nova"))),
        "{rt_tag}"
    );

    assert!(
        APP_CSS.contains(".circles__tools .meridian__station[data-tool-state]::after"),
        "active tool stations must render a luminous bead via ::after"
    );
    assert!(
        APP_CSS.contains("mc-browser-compass")
            && APP_CSS.contains("mc-tool-core-pulse")
            && APP_CSS.contains(".circles__routines[data-tool-state=\"busy\"]"),
        "active tool glyphs must have dedicated micro-animations"
    );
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

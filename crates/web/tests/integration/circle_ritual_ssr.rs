//! The circle ritual: members are chosen by their sigils, each choice a moon on the seed orbit.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;

fn agent(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: name.into(),
        title: format!("{name} Architect"),
        description: format!("{name} designs resilient distributed systems."),
        persona: Persona::derived_from_seed(id),
    }
}

fn crew() -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Field,
        agents: vec![
            agent("rook", "Rook"),
            agent("iris", "Iris"),
            agent("vega", "Vega"),
        ],
        ..Default::default()
    }
}

fn ritual(html: &str) -> &str {
    let start = html.find("id=\"circle-form\"").expect("circle ritual");
    let end = html[start..].find("</details>").expect("ritual end") + start;
    &html[start..end]
}

fn member<'a>(ritual: &'a str, id: &str) -> &'a str {
    let at = ritual
        .find(&format!("value=\"{id}\""))
        .unwrap_or_else(|| panic!("{id}: {ritual}"));
    let start = ritual[..at].rfind("<label").expect("label");
    let end = ritual[start..].find("</label>").expect("label end") + start;
    &ritual[start..end]
}

#[test]
fn each_member_is_chosen_by_its_sigil_and_named_by_an_inscription() {
    let html = cosmos_html(&crew());
    let ritual = ritual(&html);
    for (id, name) in [("rook", "Rook"), ("iris", "Iris"), ("vega", "Vega")] {
        let member = member(ritual, id);
        assert!(member.contains("class=\"circle-form__member\""), "{member}");
        assert!(
            member.contains("type=\"checkbox\" name=\"members\""),
            "a real checkbox: {member}"
        );
        assert!(member.contains("class=\"sigil__svg"), "{member}");
        assert!(
            member.contains(&format!("data-inscription=\"{name}\"")),
            "{member}"
        );
    }
    let sun_member = member(ritual, "rook");
    assert!(
        sun_member.contains("checked") && sun_member.contains("data-sun-member"),
        "Helios (first agent) is pre-selected and locked in every circle: {sun_member}"
    );
    for orbiter in ["iris", "vega"] {
        let orb = member(ritual, orbiter);
        assert!(!orb.contains("checked"), "orbiter starts unchecked: {orb}");
        assert!(
            !orb.contains("data-sun-member"),
            "orbiter is not sun: {orb}"
        );
    }
}

#[test]
fn the_seed_orbit_holds_one_hidden_moon_per_agent_in_its_hue() {
    let html = cosmos_html(&crew());
    let ritual = ritual(&html);
    let at = ritual.find("data-circle-seed").expect("seed orbit");
    let svg = &ritual[ritual[..at].rfind("<span").expect("slot")..];
    let svg = &svg[..svg.find("</svg>").expect("svg end")];
    assert!(svg.contains("aria-hidden=\"true\""), "{svg}");
    for id in ["rook", "iris", "vega"] {
        let hue = Persona::derived_from_seed(id).hue().get();
        let moon = format!("data-moon-of=\"{id}\"");
        let at = svg.find(&moon).unwrap_or_else(|| panic!("{moon}: {svg}"));
        let tag = &svg[svg[..at].rfind('<').expect("tag")..];
        let tag = &tag[..tag.find('>').expect("tag end")];
        assert!(tag.contains(&format!("--sigil-hue:{hue}")), "{tag}");
    }
}

#[test]
fn forming_the_circle_is_the_seed_glyph() {
    let html = cosmos_html(&crew());
    let ritual = ritual(&html);
    let at = ritual
        .find("class=\"circle-form__submit\"")
        .expect("submit");
    let button = &ritual[ritual[..at].rfind("<button").expect("button")..];
    let button = &button[..button.find("</button>").expect("button end")];
    assert!(button.contains("type=\"submit\""), "{button}");
    assert!(
        button.contains("class=\"meridian__glyph meridian__glyph--seed\""),
        "{button}"
    );
    assert!(
        button.contains("data-inscription=\"Form circle\""),
        "{button}"
    );
}

#[test]
fn a_chosen_sigil_lights_up_and_its_moon_rises() {
    for rule in [
        ".circle-form__member:has(input:checked)",
        ".circle-form__member:has(input:focus-visible)",
        ".orbit__moon[data-chosen]",
    ] {
        assert!(APP_CSS.contains(rule), "{rule}");
    }
    let circles = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    assert!(circles.contains("data-moon-of"));
    assert!(circles.contains("data-chosen"));
}

#[test]
fn the_seed_glyph_kindles_once_two_agents_are_picked() {
    let two = ".circle-form__form:has(li:has(input:checked) ~ li:has(input:checked)) .circle-form__submit";
    assert!(APP_CSS.contains(two), "{two}");
}

fn module(prefix: &str) -> &'static str {
    SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with(prefix))
        .map(|(_, src)| *src)
        .unwrap_or_else(|| panic!("module {prefix}"))
}

#[test]
fn the_ritual_has_a_cross_the_script_reveals_to_cancel_it() {
    let html = cosmos_html(&crew());
    let ritual = ritual(&html);
    let at = ritual.find("data-circle-form-close").expect("close button");
    let tag = &ritual[ritual[..at].rfind('<').expect("tag")..];
    let tag = &tag[..tag.find('>').expect("tag end")];
    assert!(tag.starts_with("<button"), "{tag}");
    assert!(tag.contains("type=\"button\""), "never submits: {tag}");
    assert!(tag.contains("aria-label=\"Cancel circle\""), "{tag}");
    assert!(
        tag.contains("hidden"),
        "only the script can fold the ritual: {tag}"
    );
    assert!(APP_CSS.contains(".circle-form__close"));
}

#[test]
fn the_cross_or_escape_cancels_the_ritual_without_leaving_the_view() {
    let circles = module("90_circles");
    for needle in [
        "data-circle-form-close",
        "\"Escape\"",
        ".reset()",
        "data-chosen",
    ] {
        assert!(circles.contains(needle), "{needle}");
    }
    assert!(
        module("60_constellation").contains("event.defaultPrevented"),
        "an Escape the ritual consumed must not also navigate home"
    );
}

#[test]
fn the_creation_ritual_matches_the_edit_card_header_and_title_field() {
    use krewos_web::group_threads::CIRCLE_TITLE_MAX_CHARS;

    let html = cosmos_html(&crew());
    let ritual = ritual(&html);
    assert!(
        ritual.contains("class=\"circles__rename-form meridian__station\""),
        "creation card shares the edit station shell: {ritual}"
    );
    assert!(
        ritual.contains("class=\"circles__rename-head\""),
        "creation card has the meridian header: {ritual}"
    );
    assert!(
        ritual.contains("circles__rename-drawer circle-form__form"),
        "creation card uses the same drawer layout as edit: {ritual}"
    );
    assert!(
        !ritual.contains("circle-form__seed"),
        "the flat 2D central diagram is replaced by the live 3D Petrova Line in the cosmos: {ritual}"
    );
    assert_eq!(
        ritual.matches("data-circle-seed").count(),
        1,
        "only the meridian header glyph carries seed moons inside the card: {ritual}"
    );
    let at = ritual
        .find("data-circle-create-input")
        .expect("title input");
    let start = ritual[..at].rfind("<input").expect("input tag");
    let input = &ritual[start..at + ritual[at..].find('>').expect("tag end")];
    assert!(input.contains("name=\"title\""), "{input}");
    assert!(input.contains("value=\"\""), "{input}");
    assert!(input.contains("placeholder=\"Circle name\""), "{input}");
    assert!(
        input.contains(&format!("maxlength=\"{CIRCLE_TITLE_MAX_CHARS}\"")),
        "{input}"
    );
    assert!(input.contains("aria-label=\"Circle name\""), "{input}");
    assert!(
        !ritual.contains("circle-create-hint") && !ritual.contains("form · esc cancel"),
        "circle creation omits the keyboard hint under the circle name input: {ritual}"
    );
}

#[test]
fn opening_creation_keeps_create_station_visible_and_active_focuses_title_syncs_placeholder_and_stays_open_on_refusal()
 {
    assert!(
        !APP_CSS.contains(".circles:has(.circle-form[open]) .circles__create"),
        "the Create station must remain visible in the meridian while the circle creation console is open"
    );
    assert!(
        APP_CSS.contains(
            ".cosmos:has(.circle-form:is([open], :target), [data-genesis-dialog]:modal) .circles__create-trigger"
        ) && APP_CSS.contains(".meridian__station[data-tool-open]"),
        "the Create station must display the active meridian pill while New agent or New circle is open"
    );
    assert!(
        APP_CSS.contains("[data-circle-seed] .orbit__moon"),
        "both the header seed orbit and the central seed orbit hide unchosen moons"
    );
    let circles = module("90_circles");
    for needle in [
        "data-circle-create-input",
        "\"Circle name\"",
        "\" · \"",
        "cancelCircleRename",
        "cancelCircleRitual",
    ] {
        assert!(circles.contains(needle), "{needle}");
    }
    assert!(
        !circles.contains("form.submit()"),
        "refused circle creation must stay inline with aria-invalid instead of reloading"
    );
    let sigil_at = APP_CSS
        .find("\n.circle-form__sigil {")
        .expect("circle-form__sigil rule");
    let sigil_rule = &APP_CSS[sigil_at..sigil_at + APP_CSS[sigil_at..].find('}').expect("end")];
    assert!(
        !sigil_rule.contains("saturate(0.5)"),
        "unselected dark-hued planets must not be blackened by desaturation: {sigil_rule}"
    );
    assert!(
        APP_CSS.contains(".circle-form__sigil .sigil__shade"),
        "miniature grid planets soften their night terminator so dark hues stay legible"
    );
    let orrery = module("62_orrery");
    for needle in [
        "PETROVA_VERTEX",
        "PETROVA_FRAGMENT",
        "isPetrovaArc",
        "previewCircle",
        "previewCouncil",
        "lightCircle",
    ] {
        assert!(orrery.contains(needle), "3D Orrery missing {needle}");
    }
}

#[test]
fn circle_creation_is_a_two_column_obsidian_glass_console_modal_with_council_slots_and_rich_agent_cards()
 {
    let html = cosmos_html(&crew());
    let ritual = ritual(&html);

    assert!(
        ritual.contains("class=\"genesis__dialog circle-form__dialog\"")
            && ritual.contains("data-circle-dialog"),
        "circle ritual must render inside a Golden Ratio genesis__dialog modal: {ritual}"
    );
    assert!(
        ritual.contains("class=\"genesis__console")
            && ritual.contains("class=\"genesis__columns\"")
            && ritual.contains("class=\"genesis__identity")
            && ritual.contains("class=\"genesis__forge"),
        "circle ritual must use the two-column Obsidian Glass Console layout: {ritual}"
    );
    assert!(
        ritual.contains("<span class=\"genesis__title\">New Circle</span>")
            && ritual.contains(">Council<")
            && ritual.contains("class=\"circle-form__stage\"")
            && ritual.contains("data-circle-viewport")
            && ritual.contains("data-circle-summary=")
            && ritual.contains("data-circle-count=\"1 / 6\"")
            && ritual.contains("data-circle-select-all")
            && ritual.contains("data-circle-select-reset"),
        "circle console header exposes clean Sora title, integrated Council 3D viewport + summary, 1 / 6 readout, and quick roster actions: {ritual}"
    );
    let identity_at = ritual
        .find("class=\"genesis__identity circle-form__identity\"")
        .expect("identity");
    let stage_at = ritual
        .find("class=\"circle-form__stage\"")
        .expect("circle stage");
    let slots_at = ritual
        .find("class=\"circle-form__slots\"")
        .expect("circle slots");
    assert!(
        identity_at < stage_at && stage_at < slots_at,
        "circle 3D council stage must sit at the top of the left Council column above slots"
    );
    assert!(
        APP_CSS.contains(".circle-form__slot-remove {")
            && APP_CSS.contains(".circle-form__slot:hover .circle-form__slot-remove")
            && APP_CSS.contains("grid-template-columns: repeat(3, minmax(0, 1fr));")
            && APP_CSS.contains("height: clamp(6.5rem, 13.5dvh, 8.25rem);")
            && APP_CSS.contains(".circle-form__viewport::after {")
            && APP_CSS.contains(
                ".circle-form__stage-bar {\n  display: flex;\n  align-items: center;\n  justify-content: center;"
            )
            && APP_CSS.contains(
                ".circle-form__identity > .genesis__pane-body {\n  flex: 1 1 0%;\n  padding: 0.75rem 1.25rem 0.9rem;\n  gap: 0.55rem;"
            ),
        "Circle console must hide Council × at rest, cap Crew grid to 3 balanced columns on desktop, use refined centered Council 3D stage with subtle aura, and keep tight rhythm under Circle name"
    );
    assert!(
        !ritual.contains("data-circle-stage-caption")
            && !ritual.contains("Unnamed Circle")
            && !ritual.contains("Pick two to six agents")
            && !ritual.contains("Select at least one Specialist")
            && !ritual.contains("Circle Lead · Required"),
        "circle console must omit redundant header/slot instructions: {ritual}"
    );

    // Left pane: Active Council slots for each roster agent + remove action on orbiters.
    for id in ["rook", "iris", "vega"] {
        assert!(
            ritual.contains(&format!("data-circle-slot=\"{id}\"")),
            "missing council slot for {id}: {ritual}"
        );
    }
    assert!(
        !ritual.contains("data-circle-slot-remove=\"rook\"")
            && ritual.contains("data-circle-slot-remove=\"iris\"")
            && ritual.contains("data-circle-slot-remove=\"vega\""),
        "only orbiters (not Helios) have a quick remove button in Active Council slots: {ritual}"
    );

    // Right pane: Minimalist agent cards show only Sigil, Name, and Title (no traits, no descriptions, no role badges).
    let rook_card = member(ritual, "rook");
    assert!(
        rook_card.contains("Rook")
            && rook_card.contains("Rook Architect")
            && !rook_card.contains("Rook designs resilient distributed systems.")
            && !rook_card.contains("circle-form__traits")
            && !rook_card.contains("circle-form__role-badge")
            && !rook_card.contains("Circle Lead"),
        "Helios card must display only Sigil, Name, and Title: {rook_card}"
    );
    let iris_card = member(ritual, "iris");
    assert!(
        iris_card.contains("Iris")
            && iris_card.contains("Iris Architect")
            && !iris_card.contains("Iris designs resilient distributed systems.")
            && !iris_card.contains("circle-form__traits")
            && !iris_card.contains("circle-form__role-badge")
            && !iris_card.contains("Specialist"),
        "Orbiter card must display only Sigil, Name, and Title: {iris_card}"
    );

    let circles = module("90_circles");
    for needle in [
        "data-circle-dialog",
        "previewCouncil",
        "data-circle-slot",
        "data-circle-slot-remove",
        "data-circle-select-all",
        "data-circle-select-reset",
        "data-circle-count",
    ] {
        assert!(
            circles.contains(needle),
            "90_circles.js missing {needle} for Circle Observatory Console"
        );
    }
    assert!(
        !APP_CSS.contains(".cosmos[data-cosmos]:has(.circle-form:is([open], :target), .circles__rename-form:not([hidden]))"),
        "closed #circle-form contains a non-hidden .circles__rename-form; hiding .constellation must scope to [data-circle-rename-form]:not([hidden]) so field star names/titles stay visible at rest"
    );
    assert!(
        APP_CSS.contains(".cosmos[data-cosmos]:has(.circle-form:is([open], :target), [data-circle-rename-form]:not([hidden])) :is(.stream, .souffle, .constellation)"),
        "circle console open state must hide background constellation/stream only when open"
    );
}

#[test]
fn navigating_to_cosmos_or_closing_circle_console_clears_council_preview_and_resyncs_field_halos() {
    let constellation = module("60_constellation");
    let nav_start = constellation
        .find("async function navigate(")
        .expect("navigate function in 60_constellation.js");
    let nav_body = &constellation[nav_start..];
    assert!(
        nav_body.contains("orreryView()?.previewCircle(null);")
            && nav_body.contains("orreryView()?.previewCouncil(null);"),
        "navigate() must clear both previewCircle and previewCouncil so the 3D Orrery never stays stuck in council conjunction mode when returning to Cosmos: {nav_body}"
    );

    let circles = module("90_circles");
    assert!(
        !circles.contains("target.matches(\"dialog[data-circle-dialog]\")")
            && !circles.contains("target.matches(\"dialog[data-circle-rename-dialog]\")")
            && circles.contains("target.matches(\"[data-circle-dialog]\")")
            && circles.contains("target.matches(\"[data-circle-rename-dialog]\")"),
        "backdrop click handlers in 90_circles.js must match [data-circle-dialog] and [data-circle-rename-dialog] elements"
    );

    let orrery = module("62_orrery");
    assert!(
        orrery.contains("needFieldHalos")
            && orrery.contains("!circleRitualEl.open")
            && orrery.contains("councilPreviewMembers = null;"),
        "62_orrery.js must self-heal stale councilPreviewMembers when #circle-form is closed and resync field haloStars after intimate navigation"
    );
}

#[test]
fn circle_forms_render_inline_alerts_for_member_count_and_title_refusals() {
    use krewos_web::bootstrap::{CircleSummary, UiNotice};

    let mut bootstrap = crew();
    bootstrap.circles.push(CircleSummary {
        id: "t1".into(),
        title: "Lab".into(),
        member_ids: vec!["rook".into(), "iris".into()],
    });
    let html = cosmos_html(&bootstrap);

    // Check both New Circle (#circle-form) and Reshape Circle (data-circle-rename-form).
    for (label, section_marker) in [
        ("new circle", "data-group-create-form"),
        ("reshape circle", "data-circle-rename-form"),
    ] {
        let start = html
            .find(section_marker)
            .unwrap_or_else(|| panic!("missing {label}"));
        let end = html[start..].find("</form>").expect("form end") + start;
        let form = &html[start..end];
        for (kind, needle) in [
            ("members", UiNotice::CircleRejected.message()),
            ("title", "Circle name is invalid"),
            ("rejected", "This circle could not be saved"),
        ] {
            let marker = format!("data-circle-form-error=\"{kind}\"");
            let at = form
                .find(&marker)
                .unwrap_or_else(|| panic!("{label} missing {marker}: {form}"));
            let p_start = form[..at].rfind("<p").expect("p start");
            let p_end = form[at..].find("</p>").expect("p end") + at + 4;
            let alert = &form[p_start..p_end];
            assert!(
                alert.contains("class=\"genesis__error\"")
                    && alert.contains("role=\"alert\"")
                    && alert.contains("hidden")
                    && alert.contains(needle),
                "{label} alert {kind} mismatch: {alert}"
            );
        }
    }

    let circles = module("90_circles");
    assert!(
        circles.contains("data-circle-form-error")
            && circles.contains("clearCircleFormError")
            && circles.contains("showCircleFormError"),
        "90_circles.js must toggle server-rendered inline error alerts for circle create/rename refusals"
    );
}

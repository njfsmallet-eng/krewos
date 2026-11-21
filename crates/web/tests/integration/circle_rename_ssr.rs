//! Renaming a circle in place: the orbit stays on the meridian, the name becomes a horizon line.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::group_threads::CIRCLE_TITLE_MAX_CHARS;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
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

fn crew(title: &str) -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Field,
        agents: vec![
            agent("rook", "Rook"),
            agent("iris", "Iris"),
            agent("vega", "Vega"),
        ],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: title.into(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        ..Default::default()
    }
}

fn rename_form(html: &str) -> &str {
    let at = html.find("data-circle-rename-form").expect("rename form");
    let start = html[..at].rfind("<form").expect("form");
    let end = html[start..].find("</form>").expect("form end") + start;
    &html[start..end]
}

fn input_tag(form: &str) -> &str {
    let at = form.find("data-circle-rename-input").expect("input");
    let start = form[..at].rfind("<input").expect("input tag");
    &form[start..at + form[at..].find('>').expect("tag end")]
}

fn member_label<'a>(form: &'a str, id: &str) -> &'a str {
    let at = form
        .find(&format!("name=\"members\" value=\"{id}\""))
        .unwrap_or_else(|| panic!("member checkbox {id}: {form}"));
    let start = form[..at].rfind("<label").expect("label");
    let end = form[start..].find("</label>").expect("label end") + start;
    &form[start..end]
}

fn moon_tag<'a>(form: &'a str, id: &str) -> &'a str {
    let needle = format!("data-moon-of=\"{id}\"");
    let at = form
        .find(&needle)
        .unwrap_or_else(|| panic!("moon {id}: {form}"));
    let start = form[..at].rfind('<').expect("moon tag start");
    let end = form[start..].find('>').expect("moon tag end") + start;
    &form[start..=end]
}

#[test]
fn the_rename_station_keeps_the_circle_orbit_on_the_meridian() {
    let html = cosmos_html(&crew("Release crew"));
    let form = rename_form(&html);
    assert!(form.contains("meridian__station"), "{form}");
    assert!(
        form.contains("class=\"meridian__glyph meridian__glyph--orbit\""),
        "{form}"
    );
    assert!(
        !form.contains("circle-form__seed"),
        "the flat 2D central diagram is replaced by the live 3D Petrova Line: {form}"
    );
    assert_eq!(
        form.matches("data-circle-seed").count(),
        1,
        "only the meridian header orbit carries live member moons inside the card: {form}"
    );
}

#[test]
fn the_name_field_knows_its_limit_and_the_automatic_name_it_falls_back_to() {
    let html = cosmos_html(&crew("Release crew"));
    let input = input_tag(rename_form(&html));
    assert!(input.contains("value=\"Release crew\""), "{input}");
    assert!(
        input.contains("placeholder=\"Rook · Iris\""),
        "clearing the name falls back to the members: {input}"
    );
    assert!(
        input.contains(&format!("maxlength=\"{CIRCLE_TITLE_MAX_CHARS}\"")),
        "{input}"
    );
    assert!(input.contains("aria-label=\"Circle name\""), "{input}");

    let untitled_html = cosmos_html(&crew(""));
    let untitled_input = input_tag(rename_form(&untitled_html));
    assert!(
        untitled_input.contains("value=\"\""),
        "an untitled circle keeps value empty so auto-label updates with members: {untitled_input}"
    );
    assert!(
        untitled_input.contains("placeholder=\"Rook · Iris\""),
        "{untitled_input}"
    );
}

#[test]
fn editing_a_circle_preselects_its_current_members_and_lights_their_moons() {
    let html = cosmos_html(&crew("Release crew"));
    let form = rename_form(&html);
    assert!(
        form.contains("type=\"hidden\" name=\"thread_id\" value=\"t1\""),
        "{form}"
    );
    assert!(form.contains("data-circle-rename-close"), "{form}");
    assert!(form.contains("class=\"circle-form__submit\""), "{form}");

    for present in ["rook", "iris"] {
        let label = member_label(form, present);
        assert!(
            label.contains("checked"),
            "{present} should be checked: {label}"
        );
        let moon = moon_tag(form, present);
        assert!(
            moon.contains("data-chosen"),
            "{present} moon should start chosen: {moon}"
        );
    }

    let absent_label = member_label(form, "vega");
    assert!(
        !absent_label.contains("checked"),
        "vega is not a member yet: {absent_label}"
    );
    let absent_moon = moon_tag(form, "vega");
    assert!(
        !absent_moon.contains("data-chosen"),
        "vega moon should start unchosen: {absent_moon}"
    );
}

#[test]
fn a_hint_tells_how_to_save_or_cancel() {
    let html = cosmos_html(&crew(""));
    let form = rename_form(&html);
    assert!(
        !form.contains("circle-rename-hint") && !form.contains("save · esc cancel"),
        "circle edit omits keyboard hint under the circle name input: {form}"
    );
}

#[test]
fn the_name_yields_its_place_to_the_field_while_renaming() {
    assert!(
        APP_CSS.contains(".circles__link[hidden],\n.circles__rename-form[hidden] {"),
        "a meridian station must honour `hidden`"
    );
    // Scoped to the form so it outranks the base `input[type="text"]` rule with a recessed obsidian well.
    let at = APP_CSS
        .find("\n.circles__rename-form .circles__rename-input {")
        .expect("input rule");
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("end")];
    assert!(
        rule.contains("border: 1px solid var(--border-subtle)")
            && rule.contains("border-radius: 8px")
            && rule.contains("background: var(--bg-recessed)"),
        "recessed obsidian editable input matching Vault / Genesis: {rule}"
    );
    assert!(
        APP_CSS.contains(".circles__rename-form .circles__rename-input[aria-invalid=\"true\"]")
    );
    assert!(APP_CSS.contains(".circles__row[aria-busy=\"true\"] .orbit__path"));
}

#[test]
fn escape_cancels_and_failures_stay_open() {
    let circles = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    for needle in [
        "cancelCircleRename",
        "data-circle-rename-close",
        "aria-invalid",
        "aria-busy",
        "members",
    ] {
        assert!(circles.contains(needle), "{needle}");
    }
}

#[test]
fn other_tabs_follow_circle_renames_and_deletions_from_the_bus() {
    let circles = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    let updated = circles
        .find("onEvent(\"thread.updated\"")
        .expect("thread.updated handler");
    let deleted = circles
        .find("onEvent(\"thread.deleted\"")
        .expect("thread.deleted handler");
    let handlers = &circles[updated.min(deleted)..];
    for needle in [
        "refreshView()",
        "navigate(\"/\", \"push\")",
        "circleSubmitting",
    ] {
        assert!(handlers.contains(needle), "{needle}");
    }
    // The tab that issued the PATCH / DELETE already re-reads; its own echo is skipped.
    assert!(circles.contains("row.dataset.circleSubmitting = \"true\""));
    for owner in SHELL_JS_MODULES
        .iter()
        .filter(|(_, src)| src.contains("\"thread.updated\"") || src.contains("\"thread.deleted\""))
    {
        assert_eq!(
            owner.0, "90_circles.js",
            "circles own thread lifecycle events"
        );
    }
}

#[test]
fn deleting_a_circle_asks_twice_inside_the_edit_card_without_browser_confirm() {
    let html = cosmos_html(&crew("Release crew"));
    let row_start = html.find("data-circle-row").expect("circle row");
    let row_end = html[row_start..].find("</li>").expect("row end") + row_start;
    let row = &html[row_start..row_end];
    assert_eq!(
        row.matches("class=\"circles__icon\"").count(),
        1,
        "only the edit trigger icon sits on the row; delete lives inside the edit card: {row}"
    );
    let form = rename_form(&html);
    for attr in [
        "data-circle-delete",
        "data-circle-delete-confirm",
        "data-circle-delete-yes",
        "data-circle-delete-keep",
    ] {
        assert!(
            form.contains(attr),
            "two-step dissolution control {attr} must be inside the edit form: {form}"
        );
    }
    let circles = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("90_circles"))
        .map(|(_, src)| *src)
        .expect("circles module");
    assert!(
        !circles.contains("window.confirm"),
        "circle deletion must use the inline two-step confirmation, not window.confirm"
    );
}

#[test]
fn the_edit_card_keeps_a_stable_width_whether_the_meridian_is_hovered_or_not() {
    assert!(
        APP_CSS.contains(".meridian__station:not(.circles__rename-form)"),
        "station pill hover/focus width rules must not override the rename card width"
    );
    let drawer_at = APP_CSS
        .find(".circles__rename-drawer.circle-form__form {")
        .expect("rename drawer rule");
    let drawer_rule = &APP_CSS[drawer_at..drawer_at + APP_CSS[drawer_at..].find('}').expect("end")];
    assert!(
        drawer_rule.contains("position: static"),
        "the close button inside the drawer must anchor to the top-right of the rename card: {drawer_rule}"
    );
}

#[test]
fn reshaping_a_circle_uses_the_two_column_obsidian_glass_console_modal_with_edit_footer() {
    let html = cosmos_html(&crew("Release crew"));
    let row_start = html.find("data-circle-row").expect("circle row");
    let row_end = html[row_start..]
        .find("data-circles-create")
        .expect("after rows")
        + row_start;
    let row = &html[row_start..row_end];
    assert!(
        row.contains("data-circle-rename-dialog")
            && row.contains("class=\"genesis__dialog circle-form__dialog"),
        "circle edit form must sit inside a modal genesis__dialog: {row}"
    );
    let form = rename_form(&html);
    assert!(
        form.contains("class=\"genesis__console")
            && form.contains("class=\"genesis__columns\"")
            && form.contains("genesis__footer--edit")
            && form.contains("<span class=\"genesis__title\">Reshape · Release crew</span>")
            && form.contains(">Council<")
            && form.contains("class=\"circle-form__stage\"")
            && form.contains("data-circle-viewport")
            && form.contains("data-circle-summary=")
            && form.contains("data-circle-count=\"2 / 6\"")
            && !form.contains("data-circle-stage-caption")
            && !form.contains("circle-form__traits"),
        "circle edit form must use the full-width obsidian Inset Panel with clean Sora title, integrated Council 3D stage, and edit footer: {form}"
    );
}

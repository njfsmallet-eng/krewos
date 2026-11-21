//! Reshaping or letting an agent fade, from its own view: the genesis compass, pre-filled.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap};
use krewos_web::cosmos::{GenesisTrait, cosmos_html};
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::sigil::{CrewRank, sigil_body};
use krewos_web::styles::APP_CSS;

fn crew(view: CosmosView) -> ShellBootstrap {
    ShellBootstrap {
        view,
        agents: vec![
            AgentListItem {
                id: "rook".into(),
                name: "Rook".into(),
                title: "Release captain".into(),
                description: "Owns the release train.".into(),
                persona: Persona::derived_from_seed("rook"),
            },
            AgentListItem {
                id: "iris".into(),
                name: "Iris".into(),
                title: String::new(),
                description: String::new(),
                persona: Persona::derived_from_seed("iris"),
            },
        ],
        ..Default::default()
    }
}

fn intimate() -> String {
    cosmos_html(&crew(CosmosView::Intimate("rook".into())))
}

fn edit_form(html: &str) -> &str {
    let at = html.find("data-agent-edit-form").expect("edit form");
    let start = html[..at].rfind("<form").expect("form");
    let end = html[start..].find("</form>").expect("form end") + start;
    &html[start..end]
}

fn tag_with<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker}: {html}"));
    let start = html[..at].rfind('<').expect("tag");
    &html[start..at + html[at..].find('>').expect("tag end")]
}

fn module(prefix: &str) -> &'static str {
    SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with(prefix))
        .map(|(_, src)| *src)
        .unwrap_or_else(|| panic!("module {prefix}"))
}

#[test]
fn the_agent_view_offers_to_reshape_its_own_star_only() {
    let html = intimate();
    let star = &html[html.find("data-agent-id=\"rook\"").expect("rook")..];
    let star = &star[..star.find("</li>").expect("star end")];
    let button = tag_with(star, "data-agent-edit");
    assert!(button.starts_with("<button"), "{button}");
    assert!(button.contains("type=\"button\""), "{button}");
    assert!(button.contains("aria-label=\"Edit Rook\""), "{button}");
    assert_eq!(
        html.matches("data-agent-edit ").count() + html.matches("data-agent-edit>").count(),
        1
    );
    assert!(!cosmos_html(&crew(CosmosView::Field)).contains("data-agent-edit-dialog"));
}

#[test]
fn the_edit_ritual_is_the_genesis_compass_prefilled_with_the_agent() {
    let html = intimate();
    let dialog = tag_with(&html, "data-agent-edit-dialog");
    assert!(dialog.starts_with("<dialog"), "{dialog}");
    assert!(
        !dialog.contains(" open"),
        "opened by the script only: {dialog}"
    );
    assert!(dialog.contains("aria-label=\"Reshape Rook\""), "{dialog}");
    let form = edit_form(&html);
    let tag = &form[..form.find('>').expect("form tag")];
    assert!(
        tag.contains("data-genesis-form"),
        "previews like genesis: {tag}"
    );
    assert!(
        tag.contains("data-agent-edit-path=\"/api/agents/rook\""),
        "{tag}"
    );
    assert!(
        tag.contains("data-genesis-seed=\"rook\""),
        "the body keeps its seed: {tag}"
    );
    assert!(form.contains("value=\"Release captain\""), "{form}");
    assert!(
        form.contains(">Owns the release train.</textarea>"),
        "{form}"
    );
    let persona = Persona::derived_from_seed("rook");
    let traits = persona.traits();
    for dial in GenesisTrait::ALL {
        let input = tag_with(form, &format!("data-genesis-trait=\"{}\"", dial.name()));
        assert!(
            input.contains(&format!("value=\"{}\"", dial.value(&traits))),
            "{input}"
        );
        assert!(
            input.contains(&format!("id=\"agent-edit-{}\"", dial.name())),
            "ids never clash with the genesis form: {input}"
        );
    }
    assert!(
        form.contains(&format!(
            "data-body=\"{}\"",
            sigil_body(&persona, CrewRank::Sun).name()
        )),
        "the preview is the agent's own body: rook, first of the crew, is its sun"
    );
    assert!(form.contains("data-genesis-rank=\"sun\""), "{form}");
    assert!(
        form.contains("<span class=\"genesis__title\">Reshape · Rook</span>"),
        "edit header shows clean Sora title with agent name: {form}"
    );
    let forge_at = form.find("class=\"genesis__forge\"").expect("forge");
    let stage_at = form.find("class=\"genesis__stage\"").expect("stage");
    let morph_at = form.find("data-genesis-morphology").expect("morphology");
    assert!(
        forge_at < stage_at && stage_at < morph_at,
        "edit sigil inspector stage must sit inside the right Persona column above morphology & dials"
    );
    assert!(
        form.contains("data-genesis-viewport")
            && form.contains("data-genesis-summary=\"")
            && form.contains(&format!(
                "data-genesis-temperament=\"{}\"",
                krewos_web::persona::temperament_sentence(&traits)
            ))
            && form.contains("/workspace/rook"),
        "edit sigil inspector carries 3D viewport cutout, summary, live temperament preview, and workspace path: {form}"
    );
    assert!(form.contains("data-inscription=\"Reshape\""), "{form}");
}

#[test]
fn the_name_is_shown_but_never_reshaped() {
    let html = intimate();
    let form = edit_form(&html);
    let name = tag_with(form, "data-agent-edit-name");
    assert!(!name.starts_with("<input"), "read only: {name}");
    assert!(form.contains(">Rook</"), "{form}");
    assert!(!form.contains("name=\"name\""), "no rename field: {form}");
    let genesis = module("85_genesis");
    let reshape = &genesis[genesis.find("async function reshape").expect("reshape")..];
    let reshape = &reshape[..reshape.find("\n  }\n").expect("reshape end")];
    assert!(!reshape.contains("name:"), "the PATCH never sends a name");
    assert!(
        reshape.contains("persona:"),
        "the PATCH reshapes the persona"
    );
}

#[test]
fn letting_an_agent_fade_asks_twice() {
    let html = intimate();
    let ask = tag_with(&html, "data-agent-fade-ask");
    assert!(ask.contains("type=\"button\""), "{ask}");
    let confirm = tag_with(&html, "data-agent-fade-confirm");
    assert!(confirm.contains("hidden"), "{confirm}");
    for marker in ["data-agent-fade-yes", "data-agent-fade-keep"] {
        let button = tag_with(&html, marker);
        assert!(button.contains("type=\"button\""), "{button}");
    }
    assert!(html.contains("data-agent-delete-path=\"/api/agents/rook\""));
    assert!(html.contains("Fade Rook forever?"));
}

#[test]
fn the_edit_entry_shows_only_where_the_script_runs() {
    assert!(APP_CSS.contains(":root:not([data-scripted]) .star__edit"));
    assert!(module("99_boot").contains("data-scripted"));
}

#[test]
fn the_script_reshapes_with_patch_and_fades_with_delete() {
    let genesis = module("85_genesis");
    for needle in [
        "data-agent-edit-form",
        "\"PATCH\"",
        "\"DELETE\"",
        "data-genesis-seed",
        "data-agent-fade-confirm",
        "data-agent-edit-error",
    ] {
        assert!(genesis.contains(needle), "{needle}");
    }
}

#[test]
fn the_edit_entry_sits_under_the_title_when_there_is_one() {
    let html = intimate();
    let star = &html[html.find("data-agent-id=\"rook\"").expect("rook")..];
    let star = &star[..star.find("</li>").expect("star end")];
    let name = star.find("data-agent-name").expect("name");
    let title = star
        .find("Release captain</span></span></p>")
        .expect("title");
    let edit = star.find("data-agent-edit").expect("edit");
    assert!(
        name < title && title < edit,
        "name, title, then the edit entry: {star}"
    );
}

//! Typography: Sora carries all station labels, agent names, and prose across the observatory.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::meridian::{MONO_FONT_PATH, MONO_FONT_TTF, TEXT_FONT_PATH, TEXT_FONT_TTF};
use krewos_web::persona::Persona;
use krewos_web::styles::APP_CSS;

fn crew(view: CosmosView) -> ShellBootstrap {
    let agent = |id: &str, name: &str, title: &str| AgentListItem {
        id: id.into(),
        name: name.into(),
        title: title.into(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    };
    ShellBootstrap {
        view,
        agents: vec![
            agent("rook", "Rook", "Release captain"),
            agent("iris", "Iris", ""),
        ],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        ..Default::default()
    }
}

#[test]
fn text_is_set_in_sora_bundled_with_the_app() {
    assert!(TEXT_FONT_PATH.starts_with("/fonts/") && TEXT_FONT_PATH.ends_with(".ttf"));
    assert!(
        TEXT_FONT_TTF.starts_with(&[0x00, 0x01, 0x00, 0x00]),
        "sfnt header"
    );
    assert!(APP_CSS.contains(&format!(
        "font-family: \"Sora\";\n  src: url(\"{TEXT_FONT_PATH}\") format(\"truetype\");"
    )));
    assert!(
        APP_CSS.contains("--font: \"Sora\", "),
        "Sora leads the text stack"
    );
}

#[test]
fn mono_text_is_set_in_iosevka_term_bundled_with_the_app() {
    assert_eq!(MONO_FONT_PATH, "/fonts/iosevka-term.ttf");
    assert!(
        MONO_FONT_TTF.starts_with(&[0x00, 0x01, 0x00, 0x00]),
        "sfnt header"
    );
    assert!(APP_CSS.contains(&format!(
        "font-family: \"Iosevka Term\";\n  src: url(\"{MONO_FONT_PATH}\") format(\"truetype\");"
    )));
    assert!(
        APP_CSS.contains("--font-mono: \"Iosevka Term\", "),
        "Iosevka Term leads the monospace stack"
    );
}

#[test]
fn inscriptions_always_render_in_plain_sora() {
    assert!(
        APP_CSS.contains(".inscription::before {\n  display: none;\n  opacity: 0;\n}"),
        "inscription ::before cipher layer is disabled globally"
    );
    assert!(
        APP_CSS.contains(".inscription__plain {")
            && APP_CSS.contains("opacity: 1;\n  clip-path: none;"),
        "inscription__plain is always visible in Sora"
    );
}

#[test]
fn star_titles_are_inscriptions_too() {
    let html = cosmos_html(&crew(CosmosView::Field));
    assert!(
        html.contains(
            "<p data-agent-title class=\"sigil__title\"><span data-inscription=\"Release captain\" \
             class=\"inscription\"><span class=\"inscription__plain\">Release captain</span></span></p>"
        ),
        "{html}"
    );
    assert!(
        html.contains("<p data-agent-title class=\"sigil__title\"><!></p>"),
        "no title, no inscription: {html}"
    );
}

#[test]
fn menu_hints_and_choices_are_inscriptions() {
    let field = cosmos_html(&crew(CosmosView::Field));
    for label in ["Form circle", "Save circle", "Dissolve circle"] {
        assert!(
            field.contains(&format!("data-inscription=\"{label}\"")),
            "{label}"
        );
    }
    let intimate = cosmos_html(&crew(CosmosView::Intimate("rook".into())));
    for label in ["Fade", "Keep"] {
        assert!(
            intimate.contains(&format!("data-inscription=\"{label}\"")),
            "{label}"
        );
    }
    assert!(
        intimate.contains("Fade Rook forever?</span>"),
        "the farewell question itself stays plain"
    );
    let empty = cosmos_html(&ShellBootstrap::default());
    assert!(empty.contains("data-inscription=\"Give birth to an agent\""));
}

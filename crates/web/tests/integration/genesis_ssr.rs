//! Genesis sliders mirror the persona bounds, so the form can never offer an invalid dial.

use krewos_web::bootstrap::ShellBootstrap;
use krewos_web::cosmos::{GenesisTrait, cosmos_html};
use krewos_web::persona::{Hue, PersonaTraits, TraitLevel};

#[test]
fn one_slider_per_trait_with_persona_bounds() {
    let html = cosmos_html(&ShellBootstrap::default());
    for dial in GenesisTrait::ALL {
        let marker = format!("data-genesis-trait=\"{}\"", dial.name());
        assert_eq!(html.matches(&marker).count(), 1, "{marker}");
        let at = html.find(&marker).expect("slider");
        let input = &html[html[..at].rfind("<input").expect("input")..at];
        assert!(input.contains("type=\"range\""), "{input}");
        assert!(input.contains("min=\"0\""));
        assert!(
            input.contains(&format!("max=\"{}\"", dial.max())),
            "{input}"
        );
        assert!(input.contains(&format!("name=\"{}\"", dial.name())));
    }
    assert_eq!(GenesisTrait::Hue.max(), Hue::MAX);
    assert_eq!(GenesisTrait::Rigor.max(), u16::from(TraitLevel::MAX));
    assert_eq!(PersonaTraits::BALANCED.hue.get(), 180);
    assert!(html.contains("data-dial-readout=\"180°\""));
}

#[test]
fn slider_names_are_the_persona_json_keys() {
    let json = serde_json::to_value(PersonaTraits::BALANCED).expect("traits");
    let mut keys: Vec<&str> = json
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut names: Vec<&str> = GenesisTrait::ALL.iter().map(|d| d.name()).collect();
    names.sort_unstable();
    assert_eq!(keys, names);
}

#[test]
fn profile_fields_carry_the_store_caps() {
    let html = cosmos_html(&ShellBootstrap::default());
    assert!(html.contains("maxlength=\"80\""));
    assert!(html.contains("maxlength=\"600\""));
    assert!(html.contains("action=\"/ui/agents\""));
}

/// The tag text (`<name …>`) of the first tag carrying `marker`.
fn tag_of<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html.find(marker).unwrap_or_else(|| panic!("{marker}"));
    let start = html[..at].rfind('<').expect("tag start");
    &html[start..at + html[at..].find('>').expect("tag end")]
}

#[test]
fn genesis_form_lives_in_a_dialog_shown_inline_without_script() {
    let html = cosmos_html(&ShellBootstrap::default());
    let dialog = tag_of(&html, "data-genesis-dialog");
    assert!(dialog.starts_with("<dialog"), "{dialog}");
    assert!(dialog.contains(" open"), "visible without script: {dialog}");
    assert!(dialog.contains("aria-label=\"Genesis\""), "{dialog}");
    let details = html.find("genesis__ritual").expect("details");
    let opened = html.find("data-genesis-dialog").expect("dialog");
    let form = html.find("data-genesis-form").expect("form");
    let closed = html.find("</dialog>").expect("dialog end");
    assert!(details < opened && opened < form && form < closed);

    let close = tag_of(&html, "data-genesis-close");
    assert!(close.starts_with("<button"), "{close}");
    assert!(close.contains("type=\"button\""), "{close}");
    assert!(
        close.contains("hidden"),
        "only the script can close a modal: {close}"
    );
    assert!(close.contains("aria-label="), "{close}");
}

/// The `<fieldset>` holding the persona dials.
fn compass(html: &str) -> &str {
    let start = html.find("<fieldset").expect("fieldset");
    let end = html[start..].find("</fieldset>").expect("fieldset end") + start;
    &html[start..end]
}

#[test]
fn the_observatory_stage_and_console_frame_the_newborn_and_its_dials() {
    use krewos_web::persona::temperament_sentence;

    let html = cosmos_html(&ShellBootstrap::default());
    assert!(html.contains("class=\"genesis__stage\""));
    assert!(html.contains("data-genesis-viewport"));
    assert!(
        !html.contains("data-genesis-preview") && !html.contains("genesis__preview"),
        "Genesis viewport must not embed a 2D SVG fallback: {html}"
    );
    assert!(html.contains("data-genesis-summary=\"Helios · Primary Star · 180° · Steady 50%\""));
    assert!(html.contains(&format!(
        "data-genesis-temperament=\"{}\"",
        temperament_sentence(&PersonaTraits::BALANCED)
    )));
    assert!(html.contains("class=\"genesis__identity-notes\""));
    assert!(html.contains("class=\"genesis__footer-note\""));
    assert!(html.contains("<span class=\"genesis__title\">New Agent</span>"));
    assert!(html.contains(">Identity<"));
    assert!(html.contains(">Persona<"));
    assert!(!html.contains("data-genesis-stage-caption"));
    assert!(!html.contains("Celestial Forge"));
    assert!(!html.contains("Morphology &amp; Persona Spectrum"));
    assert!(html.contains("class=\"genesis__console\""));
    assert!(html.contains("class=\"genesis__identity\""));
    assert!(html.contains("class=\"genesis__forge\""));
    // Option A: Sigil Inspector stage sits at the top of the right Persona column with the 3D viewport
    // directly above its centered caption, followed by morphology, dials, and live behavioral profile.
    let forge_at = html.find("class=\"genesis__forge\"").expect("forge");
    let stage_at = html.find("class=\"genesis__stage\"").expect("stage");
    let viewport_at = html.find("data-genesis-viewport").expect("viewport");
    let summary_at = html.find("data-genesis-summary=").expect("summary");
    let morph_at = html.find("data-genesis-morphology").expect("morphology");
    let temp_at = html.find("data-genesis-temperament=").expect("temperament");
    assert!(
        forge_at < stage_at
            && stage_at < viewport_at
            && viewport_at < summary_at
            && summary_at < morph_at
            && morph_at < temp_at,
        "Persona column must order 3D viewport -> centered sigil caption -> morphology & dials -> live behavioral temperament preview"
    );
    assert!(html.contains("data-genesis-reroll"));
    assert!(html.contains("data-genesis-variant"));
    for body in ["ringed", "banded", "cratered"] {
        assert!(
            html.contains(&format!("data-genesis-body=\"{body}\"")),
            "missing planetary class {body}"
        );
    }
    for moons in ["0", "1"] {
        assert!(
            html.contains(&format!("data-genesis-moons=\"{moons}\"")),
            "missing moon count {moons}"
        );
    }
    assert!(
        !html.contains("data-genesis-moons=\"2\""),
        "2 moons must no longer be offered"
    );
    let compass = compass(&html);
    assert!(
        compass.contains("class=\"genesis__dials genesis__compass\""),
        "{compass}"
    );
    assert!(
        compass.contains("<legend class=\"sr-only\">Persona</legend>"),
        "{compass}"
    );
    let traits = PersonaTraits::BALANCED;
    for dial in GenesisTrait::ALL {
        let ray = format!("class=\"genesis__dial genesis__dial--{}\"", dial.name());
        let at = compass
            .find(&ray)
            .unwrap_or_else(|| panic!("{ray}: {compass}"));
        let label_start = compass[..at].rfind("<label").expect("label start");
        let ray_end = compass[at..].find("</label>").expect("ray end") + at;
        let segment = &compass[label_start..ray_end];
        assert!(
            segment.contains(&format!("data-inscription=\"{}\"", dial.label())),
            "the dial is named by an inscription: {segment}"
        );
        assert!(
            segment.contains(&format!("data-dial-readout=\"{}\"", dial.readout(&traits))),
            "the dial shows its live temperament readout: {segment}"
        );
    }
}

#[test]
fn profile_fields_are_named_by_spoken_labels_and_plain_placeholders() {
    let html = cosmos_html(&ShellBootstrap::default());
    let genesis = &html[html.find("data-genesis").expect("genesis")..];
    for (label, field) in [
        ("Name", "name"),
        ("Title", "title"),
        ("Description", "description"),
    ] {
        assert!(
            genesis.contains(&format!("<span class=\"sr-only\">{label}</span>")),
            "{label}"
        );
        assert!(
            genesis.contains(&format!("data-field-label=\"{label}\"")),
            "visible field header for {label}"
        );
        let at = genesis
            .find(&format!("name=\"{field}\""))
            .unwrap_or_else(|| panic!("{field}"));
        let tag_start = genesis[..at].rfind('<').expect("tag");
        let tag = &genesis[tag_start..at + genesis[at..].find('>').expect(">")];
        assert!(tag.contains(&format!("placeholder=\"{label}\"")), "{tag}");
    }
}

#[test]
fn breathing_life_is_the_nova() {
    let html = cosmos_html(&ShellBootstrap::default());
    let at = html.find("data-agent-create-submit").expect("submit");
    let button = &html[html[..at].rfind('<').expect("tag")..];
    let button = &button[..button.find("</button>").expect("button end")];
    assert!(button.contains("type=\"submit\""), "{button}");
    assert!(
        button.contains("class=\"meridian__glyph meridian__glyph--nova\""),
        "{button}"
    );
    assert!(
        button.contains("data-inscription=\"Breathe life\""),
        "{button}"
    );
}

#[test]
fn genesis_console_uses_horizontal_dials_and_plain_sora_typography() {
    use krewos_web::styles::APP_CSS;
    assert!(
        !APP_CSS.contains("writing-mode: vertical-lr"),
        "all genesis dials are horizontal"
    );
    let typed = ".genesis__field :is(input, textarea):not(:focus):not(:placeholder-shown) {";
    let at = APP_CSS.find(typed).expect("typed name rule");
    let rule = &APP_CSS[at..at + APP_CSS[at..].find('}').expect("rule end")];
    assert!(
        rule.contains("var(--font)"),
        "typed inputs stay in readable Sora: {rule}"
    );
    assert!(
        APP_CSS.contains(".genesis .inscription__plain")
            && APP_CSS.contains(".genesis .inscription::before"),
        "all console inscriptions are plain Sora without hover"
    );
    assert!(
        APP_CSS.contains(".genesis__console {")
            && APP_CSS.contains("border-radius: 12px;")
            && APP_CSS.contains("border: 1px solid var(--border-panel);")
            && APP_CSS.contains("background: var(--bg-recessed);")
            && APP_CSS.contains("height: clamp(10.5rem, 23dvh, 14.5rem);")
            && APP_CSS.contains(".genesis__stage-caption {\n  display: flex;\n  align-items: center;\n  justify-content: center;")
            && !APP_CSS.contains("backdrop-filter: blur(18px);"),
        "Genesis console uses the anchored neutral obsidian Inset Panel with generous 3D specimen viewport, centered caption below the body, recessed inputs, and no frosted blue glass"
    );
    assert!(
        APP_CSS.contains("letter-spacing: 0.15em"),
        "Astronomical micro-caps labels"
    );
}

#[test]
fn the_first_agent_born_is_the_crew_sun_and_every_later_one_a_planet() {
    use krewos_web::agents_model::AgentListItem;
    use krewos_web::persona::Persona;

    let preview = |html: &str| {
        let at = html.find("data-agent-create-form").expect("create form");
        let form = &html[at..];
        let rank = form
            .split("data-genesis-rank=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("data-genesis-rank")
            .to_string();
        let summary = form
            .split("data-genesis-summary=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("data-genesis-summary")
            .to_string();
        (rank, summary)
    };
    let (sun_rank, sun_summary) = preview(&cosmos_html(&ShellBootstrap::default()));
    assert_eq!(sun_rank, "sun");
    assert!(
        sun_summary.starts_with("Helios · Primary Star"),
        "{sun_summary}"
    );
    let crew = ShellBootstrap {
        agents: vec![AgentListItem {
            id: "nova".into(),
            name: "Nova".into(),
            title: String::new(),
            description: String::new(),
            persona: Persona::derived_from_seed("nova"),
        }],
        ..Default::default()
    };
    let (rank, summary) = preview(&cosmos_html(&crew));
    assert_eq!(rank, "orbiter");
    assert!(
        !summary.contains("Primary Star"),
        "only the first agent is a star: {summary}"
    );
}

fn crew_of(size: usize) -> ShellBootstrap {
    use krewos_web::agents_model::AgentListItem;
    use krewos_web::persona::Persona;

    let agents = (0..size)
        .map(|i| {
            let id = format!("agent-{i}");
            AgentListItem {
                persona: Persona::derived_from_seed(&id),
                name: format!("Agent {i}"),
                title: String::new(),
                description: String::new(),
                id,
            }
        })
        .collect();
    ShellBootstrap {
        agents,
        ..ShellBootstrap::default()
    }
}

#[test]
fn genesis_is_always_offered_however_large_the_crew() {
    for n in [0, 13, 14, 60] {
        let html = cosmos_html(&crew_of(n));
        assert!(html.contains("data-genesis-form"), "{n}");
        assert!(html.contains("action=\"/ui/agents\""), "{n}");
        assert!(html.contains("data-circles-create-agent") || n == 0, "{n}");
        assert!(!html.contains("data-genesis-full"), "{n}");
    }
}

#[test]
fn empty_crew_genesis_ritual_cannot_be_closed() {
    use krewos_web::shell_progressive::SHELL_JS_MODULES;
    use krewos_web::styles::APP_CSS;

    let genesis_js = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("85_genesis"))
        .map(|(_, src)| *src)
        .expect("85_genesis.js");
    assert!(
        genesis_js.contains("cosmosData(\"data-crew-empty\") === \"true\""),
        "genesis script must guard against closing when the crew is empty"
    );
    assert!(
        genesis_js.contains("cosmosData(\"data-crew-empty\") !== \"true\""),
        "backdrop/close button only closes genesis when a crew exists"
    );
    assert!(
        APP_CSS.contains(".cosmos[data-crew-empty=\"true\"] .genesis__summary")
            && APP_CSS.contains("cursor: default"),
        "empty crew genesis summary must not look collapsible"
    );
    assert!(
        APP_CSS.contains(".genesis__summary::-webkit-details-marker"),
        "genesis summary hides the disclosure triangle"
    );
}

#[test]
fn genesis_and_reshape_offer_profile_refine_button_wired_to_optimize_api() {
    use krewos_web::agents_model::AgentListItem;
    use krewos_web::bootstrap::CosmosView;
    use krewos_web::persona::Persona;
    use krewos_web::shell_progressive::SHELL_JS_MODULES;

    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        agents: vec![AgentListItem {
            id: "nova".into(),
            name: "Nova".into(),
            title: "Star".into(),
            description: "Leads the crew.".into(),
            persona: Persona::derived_from_seed("nova"),
        }],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    assert_eq!(
        html.matches("data-genesis-optimize-path=\"/api/agents/optimize-profile\"")
            .count(),
        2,
        "both genesis and reshape forms carry the optimize-profile endpoint"
    );
    assert_eq!(
        html.matches("data-genesis-optimize").count()
            - html
                .matches("data-genesis-optimize-path=\"/api/agents/optimize-profile\"")
                .count(),
        2,
        "both genesis and reshape identity panes offer the Refine button"
    );
    let btn = tag_of(&html, "data-genesis-optimize ");
    assert!(btn.starts_with("<button"), "{btn}");
    assert!(btn.contains("type=\"button\""), "{btn}");

    let genesis_js = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("85_genesis"))
        .map(|(_, src)| *src)
        .expect("85_genesis.js");
    assert!(
        genesis_js.contains("data-genesis-optimize")
            && genesis_js.contains("data-genesis-optimize-path"),
        "85_genesis.js must handle the profile refine button and POST to data-genesis-optimize-path"
    );
}

#[test]
fn genesis_form_renders_inline_alerts_and_stays_open_on_refusal() {
    use krewos_web::bootstrap::UiNotice;
    use krewos_web::shell_progressive::SHELL_JS_MODULES;
    use krewos_web::styles::APP_CSS;

    let html = cosmos_html(&ShellBootstrap::default());
    let start = html.find("data-agent-create-form").expect("create form");
    let end = html[start..].find("</form>").expect("form end") + start;
    let form = &html[start..end];

    for (kind, expected_msg) in [
        ("name-taken", UiNotice::AgentNameTaken.message()),
        ("rejected", UiNotice::AgentRejected.message()),
        (
            "unavailable",
            "Could not create the agent right now. Try again in a moment.",
        ),
    ] {
        let marker = format!("data-agent-create-error=\"{kind}\"");
        let at = form
            .find(&marker)
            .unwrap_or_else(|| panic!("missing {marker} in genesis form: {form}"));
        let p_start = form[..at].rfind("<p").expect("p start");
        let p_end = form[at..].find("</p>").expect("p end") + at + 4;
        let alert = &form[p_start..p_end];
        assert!(
            alert.contains("class=\"genesis__error\"")
                && alert.contains("role=\"alert\"")
                && alert.contains("hidden")
                && alert.contains(expected_msg),
            "inline genesis alert {kind} mismatch: {alert}"
        );
    }

    let genesis_js = SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with("85_genesis"))
        .map(|(_, src)| *src)
        .expect("85_genesis.js");
    assert!(
        genesis_js.contains("data-agent-create-error")
            && genesis_js.contains("agent_name_taken")
            && genesis_js.contains("aria-invalid"),
        "85_genesis.js must display inline alerts and keep Genesis open on 409/400 refusals"
    );
    assert!(
        APP_CSS.contains(".genesis__field input[aria-invalid=\"true\"]"),
        "60_genesis.css must style invalid genesis inputs"
    );
}

//! The souffle and the stream speak the cosmic grammar: glyphs for actions, inscriptions for
//! names, plain text for the user's words (agent replies render as Markdown).

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, ComposerSkillView, CosmosView, LiveTurnView, ShellBootstrap, TranscriptRole,
    TranscriptRow,
};
use krewos_web::cosmos::cosmos_html;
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

fn circle_with_transcript() -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Circle("t1".into()),
        agents: vec![agent("rook", "Rook"), agent("iris", "Iris")],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        transcript: vec![
            TranscriptRow {
                id: "m1".into(),
                role: TranscriptRole::User,
                agent_id: None,
                created_at: "0.000000000Z".into(),
                body: "Who owns the release?".into(),
                turn_status: None,
                attachments: Vec::new(),
            },
            TranscriptRow {
                id: "m2".into(),
                role: TranscriptRole::Assistant,
                agent_id: Some("rook".into()),
                created_at: "0.000000000Z".into(),
                body: "I do.".into(),
                turn_status: None,
                attachments: Vec::new(),
            },
        ],
        skills: vec![ComposerSkillView {
            id: "env-setup".into(),
            description: "Configure pod".into(),
            member_names: vec!["Rook".into(), "Iris".into()],
        }],
        ..Default::default()
    }
}

/// The element opened by the first tag carrying `marker`, up to `close`.
fn region<'a>(html: &'a str, marker: &str, close: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} in {html}"));
    let start = html[..at].rfind('<').expect("tag start");
    let end = html[start..].find(close).expect("region end") + start;
    &html[start..end]
}

/// Rule body of the first CSS block whose selector list starts with `selector`.
fn css_rule(selector: &str) -> &'static str {
    let at = APP_CSS
        .find(selector)
        .unwrap_or_else(|| panic!("css selector {selector}"));
    let body = &APP_CSS[at..];
    let open = body.find('{').expect("rule open") + 1;
    let close = body[open..].find('}').expect("rule close") + open;
    &body[open..close]
}

#[test]
fn the_souffle_label_is_spoken_not_shown() {
    let html = cosmos_html(&circle_with_transcript());
    let souffle = region(&html, "data-souffle", "</form>");
    assert!(
        souffle.contains(
            "for=\"souffle-message\" class=\"souffle__label sr-only\">Message to the circle</label>"
        ),
        "{souffle}"
    );
}

#[test]
fn the_souffle_renders_discovered_skills_for_slash_completion() {
    let html = cosmos_html(&circle_with_transcript());
    let souffle = region(&html, "data-souffle", "</form>");
    assert!(
        souffle.contains("data-composer-command-prefix=\"/\""),
        "{souffle}"
    );
    assert!(
        souffle.contains("data-composer-skills-path=\"/api/skills\""),
        "{souffle}"
    );
    let listbox = region(souffle, "data-composer-skills ", "</div>");
    assert!(listbox.contains("role=\"listbox\""), "{listbox}");
    assert!(listbox.contains("hidden"), "{listbox}");
    assert!(
        listbox.contains("data-composer-skill=\"env-setup\""),
        "{listbox}"
    );
    assert!(
        listbox.contains("data-skill-description=\"Configure pod\""),
        "{listbox}"
    );
    assert!(
        listbox.contains("data-skill-members=\"Rook · Iris\""),
        "{listbox}"
    );
    assert!(listbox.contains(">/env-setup</span>"), "{listbox}");
    assert!(listbox.contains(">Configure pod</span>"), "{listbox}");
}

#[test]
fn the_send_button_is_a_comet_glyph_with_a_spoken_name() {
    let html = cosmos_html(&circle_with_transcript());
    let button = region(&html, "data-composer-submit", "</button>");
    assert!(button.contains("type=\"submit\""), "{button}");
    assert!(
        button.contains("class=\"meridian__glyph meridian__glyph--comet\""),
        "{button}"
    );
    assert!(button.contains("aria-hidden=\"true\""), "{button}");
    assert!(
        button.ends_with("<span class=\"sr-only\">Send</span>"),
        "the accessible name stays Send: {button}"
    );
}

#[test]
fn the_souffle_carries_a_hidden_jump_to_latest_button_with_a_descent_glyph() {
    let html = cosmos_html(&circle_with_transcript());
    let souffle = region(&html, "data-souffle", "</form>");
    let button = region(souffle, "data-stream-latest", "</button>");
    assert!(button.contains("type=\"button\""), "{button}");
    assert!(button.contains("class=\"souffle__latest\""), "{button}");
    assert!(
        button.contains("aria-label=\"Jump to latest messages\""),
        "{button}"
    );
    assert!(button.contains("hidden"), "{button}");
    assert!(
        button.contains("class=\"meridian__glyph meridian__glyph--descent\""),
        "{button}"
    );
    assert!(button.contains("aria-hidden=\"true\""), "{button}");
    let latest_css = css_rule(".souffle__latest {");
    assert!(
        latest_css.contains("position: absolute")
            && latest_css.contains("left: 50%")
            && latest_css.contains("bottom: calc(100% + 1.25rem)"),
        "button floats centered above the souffle bar: {latest_css}"
    );
    let hidden_css = css_rule(".souffle__latest[hidden] {");
    assert!(
        hidden_css.contains("opacity: 0") && hidden_css.contains("pointer-events: none"),
        "fades out progressively when hidden: {hidden_css}"
    );
}

#[test]
fn the_placeholder_renders_in_plain_sora() {
    let placeholder = css_rule(".souffle__message::placeholder {");
    assert!(placeholder.contains("var(--font)"), "{placeholder}");
    let focus_placeholder = css_rule(".souffle__message:focus::placeholder {");
    assert!(
        focus_placeholder.contains("var(--font)"),
        "{focus_placeholder}"
    );
}

#[test]
fn a_speaker_is_named_by_an_inscription_and_marked_by_a_bead_of_its_hue() {
    let html = cosmos_html(&circle_with_transcript());
    let rook = region(&html, "data-assistant-agent-id=\"rook\"", "</article>");
    assert!(
        rook.contains(
            "<h3 data-inscription=\"Rook\" class=\"utterance__speaker inscription\">\
             <span class=\"inscription__plain\">Rook</span></h3>"
        ),
        "{rook}"
    );
    assert!(
        rook.contains(">I do.</p>"),
        "what was said stays plain: {rook}"
    );
    let bead = css_rule(".utterance--agent::after {");
    assert!(bead.contains("--sigil-hue"), "{bead}");
}

#[test]
fn the_user_speaks_without_a_visible_name() {
    let html = cosmos_html(&circle_with_transcript());
    let user = region(&html, "data-user-message", "</article>");
    assert!(
        user.contains("<h3 class=\"utterance__speaker sr-only\">You</h3>"),
        "{user}"
    );
}

#[test]
fn utterances_are_stations_on_a_thread_not_bubbles() {
    let utterance = css_rule(".utterance {");
    for bubble in ["background: var(--panel)", "border: 1px solid"] {
        assert!(!utterance.contains(bubble), "{bubble}: {utterance}");
    }
    let thread = css_rule(".utterance::before {");
    assert!(thread.contains("width: 1px"), "{thread}");
}

#[test]
fn a_speaker_is_always_legible_in_plain_sora() {
    let plain = css_rule(".utterance__speaker > .inscription__plain {");
    assert!(
        plain.contains("opacity: 1") && plain.contains("clip-path: none"),
        "{plain}"
    );
}

#[test]
fn an_agent_utterance_offers_a_discreet_copy_button_carrying_its_markdown() {
    let mut bootstrap = circle_with_transcript();
    bootstrap.transcript[0].created_at = "1790880853.423903916Z".into();
    bootstrap.transcript[1].created_at = "1790880915.000000000Z".into();
    bootstrap.transcript[1].body = "Here is `code` and **bold**.".into();
    let html = cosmos_html(&bootstrap);
    let rook = region(&html, "data-assistant-agent-id=\"rook\"", "</article>");
    let button = region(rook, "data-utterance-copy", "</button>");
    assert!(button.contains("type=\"button\""), "{button}");
    assert!(button.contains("class=\"utterance__copy\""), "{button}");
    assert!(button.contains("aria-label=\"Copy reply\""), "{button}");
    assert!(
        button.contains("data-utterance-markdown=\"Here is `code` and **bold**.\""),
        "{button}"
    );
    assert!(
        button.contains("class=\"meridian__glyph meridian__glyph--copy\""),
        "{button}"
    );
    assert!(
        button.contains("glyph__sheet") && button.contains("glyph__check"),
        "{button}"
    );
    assert!(
        rook.contains(
            "<time datetime=\"2026-10-01T18:55:15Z\" class=\"utterance__time\">2026-10-01 · 18:55 UTC</time>"
        ),
        "agent utterance footer shows discreet UTC date and time: {rook}"
    );
    let user = region(&html, "data-user-message", "</article>");
    let user_button = region(user, "data-utterance-copy", "</button>");
    assert!(
        user_button.contains("class=\"utterance__copy\""),
        "{user_button}"
    );
    assert!(
        user_button.contains("aria-label=\"Copy message\""),
        "{user_button}"
    );
    assert!(
        user_button.contains("data-utterance-markdown=\"Who owns the release?\""),
        "{user_button}"
    );
    assert!(
        user.contains(
            "<time datetime=\"2026-10-01T18:54:13Z\" class=\"utterance__time\">2026-10-01 · 18:54 UTC</time>"
        ),
        "user utterance footer shows discreet UTC date and time alongside copy control: {user}"
    );
    let stream_css = css_rule("\n.stream {");
    assert!(
        stream_css.contains("--stream-gap: 1.5rem;"),
        "stream uses a balanced uniform 1.5rem gap between all utterances: {stream_css}"
    );
    let actions_css = css_rule(".utterance__actions {");
    assert!(
        actions_css.contains("position: absolute;") && !actions_css.contains("min-height:"),
        "copy action sits in the inter-message gap without inflating agent utterance height: {actions_css}"
    );
    let copy_css = css_rule(".utterance__copy {");
    assert!(
        copy_css.contains("width: 1.45rem;") && copy_css.contains("height: 1.45rem;"),
        "compact 1.45rem copy target fits inside the 1.5rem inter-message gap: {copy_css}"
    );
    assert!(
        copy_css.contains("opacity: 0") && copy_css.contains("opacity 360ms ease-in-out"),
        "discreet at rest and fades in/out progressively: {copy_css}"
    );
    let time_css = css_rule(".utterance__time {");
    assert!(
        time_css.contains("opacity: 0")
            && time_css.contains("opacity 360ms ease-in-out")
            && time_css.contains("tabular-nums"),
        "timestamp is discreet at rest and fades in smoothly like the copy glyph: {time_css}"
    );
    let copied_css = css_rule(".utterance__copy[data-copied] {");
    assert!(
        copied_css.contains("--sigil-hue") && copied_css.contains("mc-copied-hold"),
        "copied state lights in the agent's sigil hue: {copied_css}"
    );
}

#[test]
fn utterance_actions_and_thread_are_never_paint_clipped_by_article_containment_or_hidden_templates()
{
    let mut bootstrap = circle_with_transcript();
    bootstrap.transcript[0].created_at = "1790880853.423903916Z".into();
    bootstrap.transcript[1].created_at = "1790880915.000000000Z".into();
    let stream_fragment = krewos_web::cosmos::stream_html(&bootstrap);
    assert!(
        stream_fragment.contains("data-stream-pinned"),
        "SSR stream must start with data-stream-pinned so overflow-anchor: none applies from frame 0: {stream_fragment}"
    );
    assert!(
        !stream_fragment.contains("data-workspace-edit-pill")
            && !stream_fragment.contains("wedit_0"),
        "stream without workspace edits must not append a hidden template pill after utterances: {stream_fragment}"
    );
    let without_markers = stream_fragment.replace("<!>", "");
    assert!(
        without_markers.trim_end().ends_with("</article></section>"),
        "the final utterance must remain :last-child of section.stream when no cards or live runs follow: {stream_fragment}"
    );

    // Every rule containing `content-visibility` in APP_CSS must target `.utterance__text`, never
    // `article` / `.utterance` directly (where `contain: paint` clips `top: calc(100% - 0.1rem)`
    // `.utterance__actions` and `bottom: calc(-1 * var(--stream-gap))` `.utterance::before`).
    let mut cv_rules = 0usize;
    for block in APP_CSS.split('}') {
        let Some((selectors, declarations)) = block.rsplit_once('{') else {
            continue;
        };
        if declarations.contains("content-visibility") {
            cv_rules += 1;
            let trimmed_sel = selectors
                .rsplit_once('\n')
                .map_or(selectors, |(_, s)| s)
                .trim();
            assert!(
                trimmed_sel.ends_with("> .utterance__text"),
                "content-visibility must target > .utterance__text rather than article/.utterance so .utterance__actions and ::before are never paint-clipped: {trimmed_sel}"
            );
        }
    }
    assert_eq!(
        cv_rules, 1,
        "expected settled utterance__text content-visibility rule"
    );
}

#[test]
fn the_stop_button_replaces_send_when_a_turn_is_live_and_hides_when_idle() {
    let idle_html = cosmos_html(&circle_with_transcript());
    let idle_souffle = region(&idle_html, "data-souffle", "</form>");
    assert!(
        idle_souffle.contains("data-composer-stop-path=\"/api/turns/stop\""),
        "{idle_souffle}"
    );
    assert!(
        !idle_souffle.contains("data-composer-turn-active"),
        "{idle_souffle}"
    );
    let idle_stop = region(idle_souffle, "data-composer-stop ", "</button>");
    assert!(
        idle_stop.contains("formaction=\"/ui/turns/stop\""),
        "{idle_stop}"
    );
    assert!(idle_stop.contains("formnovalidate"), "{idle_stop}");
    assert!(idle_stop.contains("class=\"souffle__stop\""), "{idle_stop}");
    let idle_stop_open = &idle_stop[..idle_stop.find('>').expect("stop tag end")];
    assert!(idle_stop_open.contains("hidden"), "{idle_stop_open}");
    assert!(
        idle_stop.contains("class=\"meridian__glyph meridian__glyph--stop\""),
        "{idle_stop}"
    );
    assert!(
        idle_stop.ends_with("<span class=\"sr-only\">Stop</span>"),
        "{idle_stop}"
    );
    let idle_send = region(idle_souffle, "data-composer-submit", "</button>");
    let idle_send_open = &idle_send[..idle_send.find('>').expect("send tag end")];
    assert!(!idle_send_open.contains("hidden"), "{idle_send_open}");

    let mut active_bootstrap = circle_with_transcript();
    active_bootstrap.live = vec![LiveTurnView {
        agent_id: "rook".into(),
        draft: None,
        tool_name: None,
    }];
    let active_html = cosmos_html(&active_bootstrap);
    let active_souffle = region(&active_html, "data-souffle", "</form>");
    assert!(
        active_souffle.contains("data-composer-turn-active"),
        "{active_souffle}"
    );
    let active_stop = region(active_souffle, "data-composer-stop ", "</button>");
    let active_stop_open = &active_stop[..active_stop.find('>').expect("stop tag end")];
    assert!(!active_stop_open.contains("hidden"), "{active_stop_open}");
    let active_send = region(active_souffle, "data-composer-submit", "</button>");
    let active_send_open = &active_send[..active_send.find('>').expect("send tag end")];
    assert!(active_send_open.contains("hidden"), "{active_send_open}");
}

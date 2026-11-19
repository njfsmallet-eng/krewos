//! Whispers woven into the stream: each run of private peer messages between two canal lines is
//! one folded murmur on the thread of light; opened, every whisper shows its two-bead arc in the
//! sigil hues of sender and recipient, the names as inscriptions, and the words plain.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, ShellBootstrap, TranscriptRole, TranscriptRow, WhisperView,
};
use krewos_web::cosmos::{cosmos_html, stream_html};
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

fn hue_of(id: &str) -> u16 {
    Persona::derived_from_seed(id).hue().get()
}

fn row(id: &str, role: TranscriptRole, body: &str, at: &str) -> TranscriptRow {
    TranscriptRow {
        id: id.into(),
        role,
        body: body.into(),
        agent_id: matches!(role, TranscriptRole::Assistant).then(|| "rook".into()),
        created_at: at.into(),
        turn_status: None,
        attachments: Vec::new(),
    }
}

fn whisper(id: &str, from: &str, to: &str, body: &str, at: &str) -> WhisperView {
    WhisperView {
        id: id.into(),
        from_agent_id: from.into(),
        to_agent_id: to.into(),
        body: body.into(),
        created_at: at.into(),
    }
}

fn whispering_circle() -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Circle("t1".into()),
        agents: vec![agent("rook", "Rook"), agent("iris", "Iris")],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        transcript: vec![
            row(
                "m1",
                TranscriptRole::User,
                "Ship it?",
                "1790880850.000000000Z",
            ),
            row(
                "m2",
                TranscriptRole::Assistant,
                "Canary is green.",
                "1790880860.000000000Z",
            ),
        ],
        whispers: vec![whisper(
            "w1",
            "rook",
            "iris",
            "Check the canary first.",
            "1790880853.423903916Z",
        )],
        ..Default::default()
    }
}

fn note(html: &str) -> &str {
    let at = html.find("data-whisper-id=\"w1\"").expect("whisper note");
    let start = html[..at].rfind('<').expect("tag start");
    let end = html[start..].find("</li>").expect("note end") + start;
    &html[start..end]
}

fn murmur_tag(html: &str) -> &str {
    let at = html.find("data-murmur-id=").expect("murmur");
    let start = html[..at].rfind('<').expect("tag start");
    let end = html[start..].find('>').expect("tag end") + start;
    &html[start..end]
}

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
fn a_whisper_sits_in_the_stream_between_the_lines_it_happened_between() {
    let html = stream_html(&whispering_circle());
    let user = html.find("Ship it?").expect("user line");
    let murmur = html.find("data-murmur-id=\"w1\"").expect("murmur");
    let reply = html.find("Canary is green.").expect("agent reply");
    assert!(user < murmur && murmur < reply, "{html}");
}

#[test]
fn the_separate_whisper_lane_is_gone() {
    let html = cosmos_html(&whispering_circle());
    assert!(!html.contains("data-whisper-notes"), "{html}");
    assert!(!html.contains("data-whispers-populated"), "{html}");
    assert!(!html.contains("data-ui-whispers-path"), "{html}");
    assert!(!APP_CSS.contains(".whisper-notes"), "no lane styles remain");
}

#[test]
fn a_murmur_is_folded_by_default() {
    let html = stream_html(&whispering_circle());
    let tag = murmur_tag(&html);
    assert!(tag.starts_with("<details"), "{tag}");
    assert!(tag.contains("class=\"murmur\""), "{tag}");
    assert!(
        !tag.contains(" open"),
        "folded until the user opens it: {tag}"
    );
}

#[test]
fn consecutive_whispers_fold_into_one_murmur_that_counts_them() {
    let mut bootstrap = whispering_circle();
    bootstrap.whispers.push(whisper(
        "w2",
        "iris",
        "rook",
        "Canary is green.",
        "1790880855.000000000Z",
    ));
    let html = stream_html(&bootstrap);
    assert_eq!(html.matches("data-murmur-id=").count(), 1, "{html}");
    assert_eq!(html.matches("data-whisper-id=").count(), 2, "{html}");
    assert!(html.contains("2 whispers"), "{html}");
    let first = html.find("data-whisper-id=\"w1\"").expect("w1");
    let second = html.find("data-whisper-id=\"w2\"").expect("w2");
    assert!(first < second, "oldest first inside a murmur");
}

#[test]
fn whispers_on_both_sides_of_a_canal_line_are_two_murmurs() {
    let mut bootstrap = whispering_circle();
    bootstrap.whispers.push(whisper(
        "w3",
        "iris",
        "rook",
        "Archive the runbook.",
        "1790880870.000000000Z",
    ));
    let html = stream_html(&bootstrap);
    assert_eq!(html.matches("data-murmur-id=").count(), 2, "{html}");
    let reply = html.find("Canary is green.").expect("reply");
    let later = html.find("data-murmur-id=\"w3\"").expect("later murmur");
    assert!(reply < later, "{html}");
}

#[test]
fn a_folded_murmur_shows_one_bead_per_participant() {
    let html = stream_html(&whispering_circle());
    for id in ["rook", "iris"] {
        assert!(
            html.contains(&format!(
                "<span class=\"murmur__bead\" style=\"--hue:{};\"></span>",
                hue_of(id)
            )),
            "{id}: {html}"
        );
    }
}

#[test]
fn a_whisper_carries_the_hues_of_its_sender_and_recipient() {
    let html = stream_html(&whispering_circle());
    let note = note(&html);
    assert!(
        note.contains(&format!(
            "style=\"--from-hue:{};--to-hue:{};\"",
            hue_of("rook"),
            hue_of("iris")
        )),
        "{note}"
    );
    let from = css_rule(".whisper-arc__from {");
    assert!(from.contains("var(--from-hue"), "{from}");
    let to = css_rule(".whisper-arc__to {");
    assert!(to.contains("var(--to-hue"), "{to}");
}

#[test]
fn in_a_run_each_whisper_head_is_an_arc_glyph_between_two_inscriptions() {
    let mut bootstrap = whispering_circle();
    bootstrap.whispers.push(whisper(
        "w2",
        "iris",
        "rook",
        "Canary is green.",
        "1790880855.000000000Z",
    ));
    let html = stream_html(&bootstrap);
    let note = note(&html);
    assert!(
        note.contains("class=\"meridian__glyph meridian__glyph--whisper\""),
        "{note}"
    );
    assert!(note.contains("aria-hidden=\"true\""), "{note}");
    let from = note
        .find("data-inscription=\"Rook\"")
        .expect("sender inscription");
    let to = note
        .find("data-inscription=\"Iris\"")
        .expect("recipient inscription");
    assert!(from < to, "sender before recipient: {note}");
    assert!(note.contains("<time datetime="), "{note}");
}

#[test]
fn the_whispered_words_stay_plain() {
    let html = stream_html(&whispering_circle());
    assert!(
        note(&html).contains("<p class=\"whisper-note__body\">Check the canary first.</p>"),
        "{html}"
    );
}

#[test]
fn whisper_names_render_in_sender_and_recipient_hues() {
    assert!(APP_CSS.contains(".whisper-note__names > .inscription:first-child"));
    assert!(APP_CSS.contains(".whisper-note__names > .inscription:last-child"));
}

#[test]
fn the_thread_of_light_runs_dotted_through_a_murmur() {
    let thread = css_rule(".murmur::before {");
    assert!(thread.contains("left: var(--thread-x)"), "{thread}");
    assert!(
        thread.contains("dashed") || thread.contains("repeating-linear-gradient"),
        "{thread}"
    );
}

#[test]
fn a_stream_without_whispers_has_no_murmur() {
    let mut bootstrap = whispering_circle();
    bootstrap.whispers.clear();
    let html = stream_html(&bootstrap);
    assert!(!html.contains("murmur"), "{html}");
}

#[test]
fn a_lone_whisper_names_its_agents_once() {
    let page = stream_html(&whispering_circle());
    let start = page.find("<details data-murmur").expect("murmur");
    let end = page[start..].find("</details>").expect("murmur end") + start;
    let html = &page[start..end];
    for name in ["Rook", "Iris"] {
        assert_eq!(
            html.matches(&format!("data-inscription=\"{name}\""))
                .count(),
            1,
            "{name} is named by the murmur summary only: {html}"
        );
    }
    assert_eq!(html.matches("<time datetime=").count(), 1, "{html}");
    assert!(!note(html).contains("whisper-note__head"), "{html}");
}

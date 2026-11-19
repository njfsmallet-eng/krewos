//! Assistant replies are Markdown: the stream renders them as safe HTML; user words stay plain.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CosmosView, DraftView, LiveTurnView, ShellBootstrap, TranscriptRole, TranscriptRow,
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

fn dm_with(user: &str, assistant: &str) -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Intimate("rook".into()),
        agents: vec![agent("rook", "Rook")],
        transcript: vec![
            TranscriptRow {
                id: "m1".into(),
                role: TranscriptRole::User,
                agent_id: None,
                created_at: "0.000000000Z".into(),
                body: user.into(),
                turn_status: None,
                attachments: Vec::new(),
            },
            TranscriptRow {
                id: "m2".into(),
                role: TranscriptRole::Assistant,
                agent_id: Some("rook".into()),
                created_at: "0.000000000Z".into(),
                body: assistant.into(),
                turn_status: None,
                attachments: Vec::new(),
            },
        ],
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

#[test]
fn assistant_markdown_is_rendered_as_html() {
    let html = cosmos_html(&dm_with(
        "hi",
        "# Plan\n\n- **bold** item\n- `code`\n\n```rust\nfn main() {}\n```",
    ));
    let reply = region(&html, "data-assistant-message", "</article>");
    assert!(reply.contains("utterance__text--markdown"), "{reply}");
    assert!(reply.contains("<h1>Plan</h1>"), "{reply}");
    assert!(
        reply.contains("<li><strong>bold</strong> item</li>"),
        "{reply}"
    );
    assert!(reply.contains("<code>code</code>"), "{reply}");
    assert!(
        reply.contains("<pre><code class=\"language-rust\">fn main() {}"),
        "{reply}"
    );
}

#[test]
fn assistant_raw_html_is_escaped_not_injected() {
    let html = cosmos_html(&dm_with("hi", "<script>alert(1)</script> and <b>x</b>"));
    let reply = region(&html, "data-assistant-message", "</article>");
    assert!(!reply.contains("<script>"), "{reply}");
    assert!(!reply.contains("<b>"), "{reply}");
    assert!(reply.contains("&lt;script&gt;"), "{reply}");
}

#[test]
fn user_words_stay_plain_text() {
    let html = cosmos_html(&dm_with("**not bold**", "ok"));
    let mine = region(&html, "data-user-message", "</article>");
    assert!(mine.contains("**not bold**"), "{mine}");
    assert!(!mine.contains("<strong>"), "{mine}");
}

#[test]
fn live_drafts_render_full_markdown_in_ssr_and_carry_raw_source_for_deltas() {
    let raw = "# Live Plan\n\n- **bold** step\n- `inline`\n\n```rust\nlet x = 1;\n```\n\n<script>nope()</script>";
    let bootstrap = ShellBootstrap {
        live: vec![LiveTurnView {
            agent_id: "rook".into(),
            draft: Some(DraftView {
                message_id: "d1".into(),
                text: raw.into(),
            }),
            tool_name: None,
        }],
        ..dm_with("hi", "ok")
    };
    let html = cosmos_html(&bootstrap);
    let draft = region(&html, "data-draft-text", "</div>");
    assert!(draft.contains("utterance__text--markdown"), "{draft}");
    assert!(draft.contains("data-draft-markdown="), "{draft}");
    assert!(draft.contains("<h1>Live Plan</h1>"), "{draft}");
    assert!(
        draft.contains("<li><strong>bold</strong> step</li>"),
        "{draft}"
    );
    assert!(draft.contains("<code>inline</code>"), "{draft}");
    assert!(
        draft.contains("<pre><code class=\"language-rust\">let x = 1;"),
        "{draft}"
    );
    assert!(!draft.contains("<script>"), "{draft}");
    assert!(
        draft.contains("&lt;script&gt;nope()&lt;/script&gt;"),
        "{draft}"
    );
}

#[test]
fn markdown_bodies_do_not_keep_preformatted_whitespace() {
    let at = APP_CSS
        .find(".utterance__text--markdown {")
        .expect("markdown text rule");
    let body = &APP_CSS[at..];
    let rule = &body[..body.find('}').expect("rule close")];
    assert!(rule.contains("white-space: normal"), "{rule}");
}

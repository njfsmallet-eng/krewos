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
    let draft = region(&html, "data-live-agent", "</article>");
    assert!(draft.contains("data-draft-text"), "{draft}");
    assert!(draft.contains("utterance__text--markdown"), "{draft}");
    assert!(draft.contains("data-draft-markdown="), "{draft}");
    assert!(draft.contains("<h1>Live Plan</h1>"), "{draft}");
    assert!(
        draft.contains("<li><strong>bold</strong> step</li>"),
        "{draft}"
    );
    assert!(draft.contains("<code>inline</code>"), "{draft}");
    assert!(
        draft.contains(
            "<div class=\"markdown-code\">\n<pre><code class=\"language-rust\">let x = 1;"
        ),
        "{draft}"
    );
    assert!(draft.contains("data-code-copy"), "{draft}");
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

#[test]
fn markdown_tables_wrap_in_scroll_container_for_replies_and_drafts() {
    let md = "| Composant | Proposition | Justification |\n| --- | ---: | --- |\n| Store-gateway | **100 GiB** | Marge de croissance. |";
    let bootstrap = ShellBootstrap {
        live: vec![LiveTurnView {
            agent_id: "rook".into(),
            draft: Some(DraftView {
                message_id: "d-tbl".into(),
                text: md.into(),
            }),
            tool_name: None,
        }],
        ..dm_with("hi", md)
    };
    let html = cosmos_html(&bootstrap);
    let reply = region(&html, "data-assistant-message", "</article>");
    assert!(
        reply.contains("<div class=\"markdown-table\"><table>")
            && reply.contains("style=\"text-align: right\""),
        "persisted reply table must be wrapped in .markdown-table with column alignment intact: {reply}"
    );
    let draft = region(&html, "data-live-agent", "</article>");
    assert!(
        draft.contains("data-draft-text")
            && draft.contains("<div class=\"markdown-table\"><table>"),
        "live draft table must be wrapped in .markdown-table: {draft}"
    );
}

#[test]
fn markdown_tables_reset_overflow_wrap_and_use_real_table_layout() {
    let rule_of = |selector: &str| {
        let at = APP_CSS
            .find(selector)
            .unwrap_or_else(|| panic!("missing selector: {selector}"));
        &APP_CSS[at..at + APP_CSS[at..].find('}').expect("rule close")]
    };
    let wrap = rule_of(".utterance__text--markdown .markdown-table {");
    assert!(
        wrap.contains("overflow-x: auto;") && wrap.contains("max-width: 100%;"),
        "table wrapper must provide horizontal scrolling within the lane: {wrap}"
    );
    let table = rule_of(".utterance__text--markdown table {");
    assert!(
        table.contains("display: table;")
            && table.contains("width: 100%;")
            && table.contains("table-layout: auto;")
            && table.contains("overflow-wrap: break-word;")
            && table.contains("word-break: normal;"),
        "table must stay display:table at 100% width and override parent overflow-wrap:anywhere so column min-content never collapses to 1ch: {table}"
    );
    let cell = rule_of(".utterance__text--markdown :is(th, td) {");
    assert!(
        cell.contains("overflow-wrap: break-word;")
            && cell.contains("word-break: normal;")
            && cell.contains("vertical-align: top;"),
        "table cells must protect whole-word min-content sizing and align multi-line rows at top: {cell}"
    );
    assert!(
        APP_CSS.contains(
            ".utterance--live[data-live-phase=\"speaking\"] .utterance__text > :last-child:not(ul, ol, pre, blockquote, table, .markdown-table, .markdown-code, hr)::after"
        ),
        "live speaking cursor must not attach after a wrapped markdown table or code block"
    );
    assert!(
        APP_CSS.contains(
            ".utterance__text--markdown :is(p, ul, ol, blockquote, pre, table),\n.utterance__text--markdown :where(.markdown-table, .markdown-code) {"
        ),
        "table and code wrappers must use :where() so > :last-child margin-bottom:0 keeps higher specificity"
    );
}

#[test]
fn markdown_code_blocks_render_copy_button_and_discreet_styles() {
    let md = "```bash\nkubectl get pods\n```";
    let bootstrap = ShellBootstrap {
        live: vec![LiveTurnView {
            agent_id: "rook".into(),
            draft: Some(DraftView {
                message_id: "d-code".into(),
                text: md.into(),
            }),
            tool_name: None,
        }],
        ..dm_with("hi", md)
    };
    let html = cosmos_html(&bootstrap);
    for (label, section) in [
        (
            "persisted reply",
            region(&html, "data-assistant-message", "</article>"),
        ),
        ("live draft", region(&html, "data-live-agent", "</article>")),
    ] {
        assert!(
            section.contains("<div class=\"markdown-code\">\n<pre><code class=\"language-bash\">kubectl get pods\n</code></pre>"),
            "{label} code block must be wrapped in .markdown-code: {section}"
        );
        let button = region(section, "data-code-copy", "</button>");
        assert!(button.contains("type=\"button\""), "{label}: {button}");
        assert!(
            button.contains("class=\"markdown-code__copy\""),
            "{label}: {button}"
        );
        assert!(
            button.contains("aria-label=\"Copy code\""),
            "{label}: {button}"
        );
        assert!(button.contains("title=\"Copy code\""), "{label}: {button}");
        assert!(
            button.contains("class=\"meridian__glyph meridian__glyph--copy\""),
            "{label}: {button}"
        );
        assert!(
            button.contains("glyph__sheet") && button.contains("glyph__check"),
            "{label}: {button}"
        );
    }

    let rule_of = |selector: &str| {
        let at = APP_CSS
            .find(selector)
            .unwrap_or_else(|| panic!("missing selector: {selector}"));
        &APP_CSS[at..at + APP_CSS[at..].find('}').expect("rule close")]
    };
    let wrap = rule_of(".utterance__text--markdown .markdown-code {");
    assert!(
        wrap.contains("position: relative;") && wrap.contains("max-width: 100%;"),
        "code block wrapper must establish positioning context without overflowing lane: {wrap}"
    );
    let pre = rule_of(".utterance__text--markdown .markdown-code > pre {");
    assert!(
        pre.contains("margin: 0;") && pre.contains("padding-right:"),
        "wrapped pre must clear its margin and reserve right clearance for the copy button: {pre}"
    );
    let copy = rule_of(".markdown-code__copy {");
    assert!(
        copy.contains("position: absolute;")
            && copy.contains("top:")
            && copy.contains("right:")
            && copy.contains("cursor: pointer;"),
        "code copy button must anchor cleanly to top-right outside the horizontal pre scroller: {copy}"
    );
    let copied = rule_of(".markdown-code__copy[data-copied] {");
    assert!(
        copied.contains("--sigil-hue") && copied.contains("mc-copied-hold"),
        "copied code button must glow in the speaker's sigil hue like utterance copy: {copied}"
    );
    assert!(
        APP_CSS.contains(".markdown-code__copy[data-copied] .glyph__check")
            && APP_CSS.contains(
                ".utterance--live[data-live-phase=\"speaking\"] .utterance__text > .markdown-code:last-child > pre > code::after"
            ),
        "copied state must flip copy glyph to checkmark and speaking cursor must stay inside wrapped code blocks"
    );
}

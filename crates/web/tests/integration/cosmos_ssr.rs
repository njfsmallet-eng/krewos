//! Cosmos SSR from a hand-built bootstrap: layout, links, and the empty crew.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, DraftView, LiveTurnView, ShellBootstrap, UiNotice,
};
use krewos_web::cosmos::{cosmos_html, placements};
use krewos_web::group_threads::thread_item_api_path;
use krewos_web::persona::Persona;

fn agent(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: name.into(),
        title: format!("{name} title"),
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

#[test]
fn empty_crew_opens_the_genesis_ritual() {
    let html = cosmos_html(&ShellBootstrap::default());
    assert!(html.contains("data-view=\"field\""));
    assert!(
        html.contains("data-crew-empty=\"true\""),
        "empty roster must mark the cosmos for first-visit layout"
    );
    let genesis = &html[html.find("data-genesis").expect("genesis")..];
    assert!(genesis.contains("<details open"), "{genesis}");
    assert!(
        !html.contains("data-souffle"),
        "no composer without a target"
    );
}

#[test]
fn populated_crew_keeps_genesis_folded_and_sigils_are_real_links() {
    let html = cosmos_html(&crew(CosmosView::Field));
    assert!(!html.contains("<details open"));
    for id in ["nova", "rook", "iris"] {
        assert!(html.contains(&format!("href=\"/?agent={id}\"")), "{id}");
    }
    assert!(html.contains("href=\"/?circle=t1\""));
    assert!(html.contains(">Rook · Iris<"), "circle named after members");
}

#[test]
fn circle_shows_only_members_not_the_full_roster() {
    let layout = placements(&crew(CosmosView::Circle("t1".into())));
    let ids: Vec<&str> = layout.iter().map(|p| p.agent_id.as_str()).collect();
    assert_eq!(ids, ["rook", "iris"], "only circle members, roster order");
    assert!(layout.iter().all(|p| p.in_view));
    let rook = &layout[0];
    let iris = &layout[1];
    assert_eq!(
        rook.point.y, 50.0,
        "members sit on the vertical centre line"
    );
    assert_eq!(
        iris.point.y, 50.0,
        "members sit on the vertical centre line"
    );
    assert!(
        rook.point.x < iris.point.x,
        "members are ordered left to right"
    );
    let html = cosmos_html(&crew(CosmosView::Circle("t1".into())));
    assert!(
        !html.contains("data-agent-id=\"nova\""),
        "circle must not render agents outside the thread"
    );
}

#[test]
fn circles_bar_offers_a_create_menu_and_rows_can_be_renamed_or_deleted() {
    let html = cosmos_html(&crew(CosmosView::Field));
    assert!(html.contains("data-circles-create"));
    assert!(html.contains("data-circles-create-agent"));
    assert!(html.contains("data-circles-create-circle"));
    assert!(html.contains("href=\"#genesis-ritual\""));
    assert!(html.contains("href=\"#circle-form\""));
    assert!(html.contains("id=\"genesis-ritual\""));
    assert!(html.contains("id=\"circle-form\""));

    let row_marker = format!(
        "data-circle-id=\"t1\" data-circle-members=\"rook iris\" data-circle-thread-path=\"{}\"",
        thread_item_api_path("t1")
    );
    assert!(html.contains(&row_marker), "{html}");
    let row = &html[html.find(&row_marker).expect("circle row")..];
    let row = &row[..row.find("</li>").expect("row end")];
    assert!(row.contains("data-circle-rename"));
    assert!(row.contains("data-circle-delete"));
    assert!(row.contains("data-circle-rename-form"));
}

#[test]
fn intimate_agent_is_centred_with_empty_3d_hitbox_anchor() {
    let layout = placements(&crew(CosmosView::Intimate("rook".into())));
    assert_eq!(
        layout.len(),
        1,
        "a DM shows only the agent it's with, nobody else"
    );
    let rook = layout.iter().find(|p| p.agent_id == "rook").expect("rook");
    assert_eq!((rook.point.x, rook.point.y), (50.0, 50.0));
    let html = cosmos_html(&crew(CosmosView::Intimate("rook".into())));
    let constellation = &html[html.find("data-constellation").expect("constellation")..];
    let constellation = &constellation[..constellation.find("</ul>").expect("constellation end")];
    assert!(
        constellation.contains("<span class=\"sigil__art\" aria-hidden=\"true\"></span>")
            && !constellation.contains("<svg"),
        "intimate star anchor must not embed a 2D fallback SVG: {constellation}"
    );
    assert!(html.contains("aria-current=\"page\""));
    assert!(html.contains("Message to Rook"));
    for id in ["nova", "iris"] {
        assert!(
            !html.contains(&format!("data-agent-id=\"{id}\"")),
            "DM must not render other agents' avatars ({id})"
        );
    }
}

#[test]
fn notice_renders_as_alert_with_fixed_text() {
    let mut bootstrap = crew(CosmosView::Field);
    bootstrap.notice = Some(UiNotice::CircleRejected);
    let html = cosmos_html(&bootstrap);
    assert!(html.contains("role=\"alert\""));
    assert!(html.contains(UiNotice::CircleRejected.message()));
}

#[test]
fn user_text_is_escaped() {
    let mut bootstrap = crew(CosmosView::Field);
    bootstrap.agents[0].name = "<img src=x onerror=alert(1)>".into();
    bootstrap.agents[0].description = "\"quoted\" & <b>bold</b>".into();
    let html = cosmos_html(&bootstrap);
    assert!(!html.contains("<img src=x"));
    assert!(!html.contains("<b>bold"));
    assert!(html.contains("&lt;img"));
}

/// Value of `attr="…"` on the first tag carrying `marker`.
fn attr_of<'a>(html: &'a str, marker: &str, attr: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} in {html}"));
    let start = html[..at].rfind('<').expect("tag start");
    let end = start + html[start..].find('>').expect("tag end");
    let tag = &html[start..end];
    let key = format!("{attr}=\"");
    let from = tag.find(&key).unwrap_or_else(|| panic!("{attr} in {tag}")) + key.len();
    let len = tag[from..].find('"').expect("closing quote");
    &tag[from..from + len]
}

#[test]
fn cosmos_publishes_presence_labels_so_scripts_never_spell_states() {
    use krewos_events::Presence;
    use krewos_web::presence::presence_label;
    let html = cosmos_html(&crew(CosmosView::Field));
    let raw = attr_of(&html, "data-cosmos", "data-presence-labels").replace("&quot;", "\"");
    let labels: serde_json::Value = serde_json::from_str(&raw).expect("labels json");
    for presence in Presence::ALL {
        assert_eq!(
            labels[presence.as_str()],
            presence_label(presence),
            "{presence:?}"
        );
    }
    assert_eq!(
        labels.as_object().map(|o| o.len()),
        Some(Presence::ALL.len())
    );
}

#[test]
fn constellation_does_not_render_presence_words_next_to_sigils() {
    use krewos_events::Presence;
    use krewos_web::presence::presence_label;

    let html = cosmos_html(&crew(CosmosView::Field));
    for presence in Presence::ALL {
        let label = presence_label(presence);
        assert!(
            !html.contains(&format!("data-sigil-state>{label}")),
            "visible presence text must not appear on sigils: {label}"
        );
    }
    assert!(
        !html.contains("sigil__state"),
        "no presence glyph or label slot under stars"
    );
}

#[test]
fn cosmos_publishes_fragment_paths_and_the_view_href() {
    let html = cosmos_html(&crew(CosmosView::Intimate("rook".into())));
    for (attr, path) in [
        ("data-ui-cosmos-path", "/ui/cosmos"),
        ("data-ui-stream-path", "/ui/stream"),
        ("data-ui-plan-path", "/ui/plan"),
        ("data-view-href", "/?agent=rook"),
    ] {
        assert_eq!(attr_of(&html, "data-cosmos", attr), path, "{attr}");
    }
    assert!(
        !html.contains("data-ui-sigil-path"),
        "2D SVG sigil preview path must not be published: {html}"
    );
}

#[test]
fn every_form_names_its_rejection_code_and_json_endpoint() {
    let html = cosmos_html(&crew(CosmosView::Circle("t1".into())));
    assert_eq!(
        attr_of(&html, "data-souffle", "data-ui-error-code"),
        "turn-rejected"
    );
    assert_eq!(
        attr_of(&html, "data-souffle", "data-ui-rejected-href"),
        "/?circle=t1&amp;error=turn-rejected"
    );
    assert_eq!(
        attr_of(&html, "data-souffle", "data-composer-command-prefix"),
        krewos_web::composer::SKILL_COMMAND_PREFIX
    );
    assert_eq!(
        attr_of(&html, "data-genesis-form", "data-ui-error-code"),
        "agent-rejected"
    );
    assert_eq!(
        attr_of(&html, "data-group-create-form", "data-ui-error-code"),
        "circle-rejected"
    );
    assert_eq!(
        attr_of(
            &html,
            "data-group-create-form",
            "data-group-create-post-path"
        ),
        "/api/threads"
    );
}

/// The live line of `agent_id` in `html`, through its `</article>`.
fn live_line<'a>(html: &'a str, agent_id: &str) -> &'a str {
    let marker = format!("<article data-live-agent=\"{agent_id}\"");
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no live line for {agent_id} in:\n{html}"));
    &html[at..at + html[at..].find("</article>").expect("end")]
}

fn at_work(agent_id: &str, draft: Option<(&str, &str)>, tool: Option<&str>) -> LiveTurnView {
    LiveTurnView {
        agent_id: agent_id.into(),
        draft: draft.map(|(message_id, text)| DraftView {
            message_id: message_id.into(),
            text: text.into(),
        }),
        tool_name: tool.map(str::to_string),
    }
}

#[test]
fn a_tool_in_use_is_named_on_the_agents_live_line_while_its_sigil_keeps_moving() {
    use krewos_events::Presence;
    use krewos_web::bootstrap::PresenceView;
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.presence.insert(
        "rook".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("memory_write".into()),
        },
    );
    bootstrap.live = vec![at_work("rook", None, Some("memory_write"))];
    let html = cosmos_html(&bootstrap);
    let star = {
        let at = html.find("data-agent-id=\"rook\"").expect("star");
        &html[at..at + html[at..].find("</li>").expect("end")]
    };
    assert!(star.contains("data-agent-state=\"tool\""), "{star}");
    assert!(
        !star.contains("memory_write"),
        "no tool label under the sigil: {star}"
    );
    assert!(!html.contains("data-sigil-tool") && !html.contains("sigil__presence"));
    let stream = &html[html.find("data-stream").expect("stream")..];
    let run = live_line(stream, "rook");
    assert!(run.contains("data-live-phase=\"tool\""), "{run}");
    assert!(run.contains("data-assistant-agent-id=\"rook\""), "{run}");
    assert!(run.contains(">Rook<"), "speaker named: {run}");
    assert!(run.contains(">memory_write<"), "{run}");
    assert!(run.contains("aria-busy=\"true\""), "{run}");
    assert!(!run.contains("data-draft"), "no words yet: {run}");
}

#[test]
fn a_thinking_agent_holds_its_place_without_words() {
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.live = vec![at_work("rook", None, None)];
    let html = cosmos_html(&bootstrap);
    let run = live_line(&html, "rook");
    assert!(run.contains("data-live-phase=\"thinking\""), "{run}");
    assert!(run.contains("utterance__thinking"), "{run}");
    assert!(
        !run.contains("utterance__text") && !run.contains("utterance__tool"),
        "{run}"
    );
    assert!(html.contains("data-stream-empty=\"false\""));
}

#[test]
fn a_speaking_agent_streams_into_its_live_line() {
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.live = vec![at_work("rook", Some(("d1", "Half a")), None)];
    let html = cosmos_html(&bootstrap);
    let run = live_line(&html, "rook");
    assert!(run.contains("data-live-phase=\"speaking\""), "{run}");
    assert!(run.contains("data-draft"), "{run}");
    assert!(run.contains("data-message-id=\"d1\""), "{run}");
    assert!(run.contains("data-draft-text"), "{run}");
    assert!(run.contains("Half a"), "{run}");
    assert!(!run.contains("utterance__thinking"), "{run}");
}

#[test]
fn words_then_a_tool_share_one_live_line() {
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.live = vec![at_work(
        "rook",
        Some(("d1", "Let me check")),
        Some("web_search"),
    )];
    let html = cosmos_html(&bootstrap);
    assert_eq!(html.matches("<article data-live-agent=").count(), 1);
    let run = live_line(&html, "rook");
    assert!(run.contains("data-live-phase=\"tool\""), "{run}");
    let words = run.find("Let me check").expect("words");
    let tool = run.find(">web_search<").expect("tool");
    assert!(words < tool, "the tool runs under what was said: {run}");
}

#[test]
fn live_lines_follow_the_transcript_one_per_agent() {
    use krewos_web::bootstrap::{TranscriptRole, TranscriptRow};
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.transcript = vec![TranscriptRow {
        id: "m1".into(),
        role: TranscriptRole::User,
        body: "Go".into(),
        agent_id: None,
        created_at: "1.0Z".into(),
        turn_status: None,
        attachments: Vec::new(),
    }];
    bootstrap.live = vec![
        at_work("rook", None, Some("memory_write")),
        at_work("iris", Some(("d2", "On it")), None),
    ];
    let html = cosmos_html(&bootstrap);
    let user = html.find("data-message-id=\"m1\"").expect("user row");
    let rook = html
        .find("<article data-live-agent=\"rook\"")
        .expect("rook");
    let iris = html
        .find("<article data-live-agent=\"iris\"")
        .expect("iris");
    assert!(user < rook && rook < iris, "in the order the server gave");
}

#[test]
fn a_reply_already_stored_is_not_shown_twice() {
    use krewos_web::bootstrap::{TranscriptRole, TranscriptRow};
    let stored = TranscriptRow {
        id: "d1".into(),
        role: TranscriptRole::Assistant,
        body: "Done.".into(),
        agent_id: Some("rook".into()),
        created_at: "1.0Z".into(),
        turn_status: None,
        attachments: Vec::new(),
    };
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.transcript = vec![stored];
    bootstrap.live = vec![at_work("rook", Some(("d1", "Done.")), None)];
    let html = cosmos_html(&bootstrap);
    assert_eq!(html.matches("data-message-id=\"d1\"").count(), 1, "{html}");
    assert!(
        !html.contains("<article data-live-agent="),
        "the stored reply ends the live line"
    );
    bootstrap.live = vec![at_work("rook", Some(("d1", "Done.")), Some("memory_write"))];
    let html = cosmos_html(&bootstrap);
    let run = live_line(&html, "rook");
    assert!(!run.contains("data-draft"), "only the tool is left: {run}");
    assert!(run.contains(">memory_write<"), "{run}");
}

#[test]
fn no_live_line_while_no_agent_works() {
    let html = cosmos_html(&crew(CosmosView::Circle("t1".into())));
    assert!(!html.contains("data-live-agent"));
}

#[test]
fn regions_follow_the_reading_and_focus_order() {
    let html = cosmos_html(&crew(CosmosView::Circle("t1".into())));
    let order: Vec<usize> = [
        "data-circles",
        "data-field",
        "data-stream",
        "data-souffle",
        "data-genesis",
    ]
    .iter()
    .map(|marker| html.find(marker).unwrap_or_else(|| panic!("{marker}")))
    .collect();
    assert!(
        order.is_sorted(),
        "circles, field, stream, souffle, genesis: {order:?}"
    );
    let positive_tabindex = html
        .match_indices("tabindex=\"")
        .any(|(at, key)| !html[at + key.len()..].starts_with(['0', '-']));
    assert!(!positive_tabindex, "DOM order is the focus order");
}

#[test]
fn intimate_view_omits_murmurs() {
    let html = cosmos_html(&crew(CosmosView::Intimate("nova".into())));
    assert!(
        !html.contains("data-murmur"),
        "DM view has no peer whispers"
    );
}

#[test]
fn field_view_omits_murmurs() {
    let html = cosmos_html(&crew(CosmosView::Field));
    assert!(!html.contains("data-murmur"), "whispers are circle-only");
}

#[test]
fn circle_whispers_are_woven_into_its_stream() {
    use krewos_web::bootstrap::{CosmosView, WhisperView};
    let mut bootstrap = crew(CosmosView::Circle("t1".into()));
    bootstrap.whispers.push(WhisperView {
        id: "w1".into(),
        from_agent_id: "nova".into(),
        to_agent_id: "rook".into(),
        body: "Check the canary.".into(),
        created_at: "1790880853.423903916Z".into(),
    });
    let html = cosmos_html(&bootstrap);
    let stream = html.find("data-stream").expect("stream");
    let murmur = html.find("data-murmur-id=\"w1\"").expect("murmur");
    let souffle = html.find("data-souffle").expect("souffle");
    assert!(
        stream < murmur && murmur < souffle,
        "the murmur lives in the stream"
    );
    assert!(html.contains("Check the canary."));
}

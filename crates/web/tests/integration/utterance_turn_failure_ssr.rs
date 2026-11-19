//! User lines whose turn failed upstream render a discreet failure marker on SSR reload.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CosmosView, MessageAttachmentView, ShellBootstrap, TranscriptRole, TranscriptRow,
};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;

fn agent(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: name.into(),
        title: String::new(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    }
}

fn region<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} in {html}"));
    let start = html[..at].rfind('<').expect("tag start");
    let end = start + html[start..].find("</article>").expect("article end") + "</article>".len();
    &html[start..end]
}

fn user_line(html: &str, message_id: &str) -> String {
    region(html, &format!("data-message-id=\"{message_id}\"")).to_string()
}

fn assert_plain_user_line(line: &str, label: &str) {
    assert!(
        !line.contains("utterance--failed"),
        "{label} must not be marked failed: {line}"
    );
    assert!(
        !line.contains("data-turn-status"),
        "{label} must not expose data-turn-status: {line}"
    );
    assert!(
        !line.contains("Not delivered"),
        "{label} must not show Not delivered: {line}"
    );
}

#[test]
fn dm_user_upstream_unreachable_renders_failure_marker() {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        agents: vec![agent("nova", "Nova")],
        transcript: vec![
            TranscriptRow {
                id: "u-fail".into(),
                role: TranscriptRole::User,
                body: "hello upstream".into(),
                agent_id: None,
                created_at: "0.000000000Z".into(),
                turn_status: Some("upstream_unreachable".into()),
                attachments: Vec::new(),
            },
            TranscriptRow {
                id: "u-ok".into(),
                role: TranscriptRole::User,
                body: "delivered".into(),
                agent_id: None,
                created_at: "1.000000000Z".into(),
                turn_status: None,
                attachments: Vec::new(),
            },
        ],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    let failed = user_line(&html, "u-fail");
    assert!(
        failed.contains("utterance--failed"),
        "failed line: {failed}"
    );
    assert!(
        failed.contains("data-turn-status=\"upstream_unreachable\""),
        "failed line: {failed}"
    );
    assert!(
        failed.contains("class=\"utterance__failed\">Not delivered</span>"),
        "failed line: {failed}"
    );

    let ok = user_line(&html, "u-ok");
    assert!(
        !ok.contains("utterance--failed"),
        "completed line must be unchanged: {ok}"
    );
    assert!(
        !ok.contains("Not delivered"),
        "completed line must be unchanged: {ok}"
    );
}

#[test]
fn group_user_upstream_failed_renders_failure_marker() {
    use krewos_web::bootstrap::CircleSummary;

    let bootstrap = ShellBootstrap {
        view: CosmosView::Circle("t1".into()),
        agents: vec![agent("rook", "Rook"), agent("iris", "Iris")],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }],
        transcript: vec![TranscriptRow {
            id: "g-fail".into(),
            role: TranscriptRole::User,
            body: "circle send".into(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: Some("upstream_failed".into()),
            attachments: Vec::new(),
        }],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    let failed = user_line(&html, "g-fail");
    assert!(
        failed.contains("utterance--failed"),
        "group failed line: {failed}"
    );
    assert!(
        failed.contains("data-turn-status=\"upstream_failed\""),
        "group failed line: {failed}"
    );
    assert!(
        failed.contains("Not delivered"),
        "group failed line: {failed}"
    );
}

#[test]
fn dm_user_upstream_rejected_images_renders_failure_marker_with_attachments() {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        agents: vec![agent("nova", "Nova")],
        transcript: vec![TranscriptRow {
            id: "u-img-fail".into(),
            role: TranscriptRole::User,
            body: String::new(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: Some("upstream_rejected_images".into()),
            attachments: vec![MessageAttachmentView {
                id: "att_test1".into(),
                mime: "image/png".into(),
            }],
        }],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    let failed = user_line(&html, "u-img-fail");
    assert!(
        failed.contains("utterance--failed"),
        "failed line: {failed}"
    );
    assert!(
        failed.contains("data-turn-status=\"upstream_rejected_images\""),
        "failed line: {failed}"
    );
    assert!(
        failed.contains("/api/attachments/att_test1"),
        "attachments must render on failed line: {failed}"
    );
    assert!(
        !failed.contains("utterance__text"),
        "image-only line must not add empty text paragraph: {failed}"
    );
}

#[test]
fn non_upstream_turn_status_renders_plain_user_line() {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        agents: vec![agent("nova", "Nova")],
        transcript: vec![
            TranscriptRow {
                id: "u-byok".into(),
                role: TranscriptRole::User,
                body: "never sent".into(),
                agent_id: None,
                created_at: "0.000000000Z".into(),
                turn_status: Some("missing_byok".into()),
                attachments: Vec::new(),
            },
            TranscriptRow {
                id: "u-unknown".into(),
                role: TranscriptRole::User,
                body: "mystery".into(),
                agent_id: None,
                created_at: "1.000000000Z".into(),
                turn_status: Some("some_unknown_status".into()),
                attachments: Vec::new(),
            },
        ],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    assert_plain_user_line(&user_line(&html, "u-byok"), "missing_byok");
    assert_plain_user_line(&user_line(&html, "u-unknown"), "some_unknown_status");
}

#[test]
fn interrupted_user_turn_renders_failure_marker_and_retry_form() {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        agents: vec![agent("nova", "Nova")],
        transcript: vec![TranscriptRow {
            id: "u-interrupted".into(),
            role: TranscriptRole::User,
            body: "interrupted on restart".into(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: Some("interrupted".into()),
            attachments: Vec::new(),
        }],
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    let line = user_line(&html, "u-interrupted");
    assert!(
        line.contains("utterance--failed"),
        "interrupted line must be marked failed: {line}"
    );
    assert!(
        line.contains("data-turn-status=\"interrupted\""),
        "interrupted line must expose data-turn-status: {line}"
    );
    assert!(
        line.contains("class=\"utterance__failed\">Not delivered</span>"),
        "interrupted line must show Not delivered: {line}"
    );
    assert!(
        line.contains("action=\"/ui/turns/retry\"") && line.contains("data-turn-retry"),
        "interrupted line must render retry form: {line}"
    );
}

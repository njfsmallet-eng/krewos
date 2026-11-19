//! Image attachments: composer markup (SSR) and thread rendering from bootstrap rows.

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, MessageAttachmentView, ShellBootstrap, TranscriptRole, TranscriptRow,
};
use krewos_web::composer::{
    COMPOSER_SENDING_STATUS, COMPOSER_UPLOADING_STATUS, IMAGE_ATTACHMENT_ALT_LABEL,
    IMAGE_ATTACHMENT_BUSY_NOTICE, IMAGE_ATTACHMENT_COMMAND_NOTICE, IMAGE_ATTACHMENT_MAX_COUNT,
    IMAGE_ATTACHMENT_MAX_TOTAL_BYTES, IMAGE_ATTACHMENT_REMOVE_LABEL,
    IMAGE_ATTACHMENT_TOO_HEAVY_NOTICE, IMAGE_ATTACHMENT_UNREADABLE_NOTICE,
    composer_refuses_another_attachment, composer_submit_enabled_with_attachments,
};
use krewos_web::cosmos::{USER_LINE_NOT_DELIVERED, USER_SPEAKER_LABEL, cosmos_html};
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

fn souffle_row_region(souffle: &str) -> &str {
    let row = souffle
        .find("class=\"souffle__row\"")
        .or_else(|| souffle.find("souffle__row"))
        .expect("souffle__row in composer");
    let row_open = souffle[..row].rfind('<').expect("row open tag");
    let after_row = &souffle[row_open..];
    let row_close = after_row.find("</div>").expect("souffle__row close");
    &after_row[..row_close]
}

fn souffle_region(html: &str) -> &str {
    let at = html
        .find("data-souffle")
        .expect("souffle form in cosmos HTML");
    let start = html[..at].rfind('<').expect("form open");
    let end = start + html[start..].find("</form>").expect("form close") + "</form>".len();
    &html[start..end]
}

fn transcript_bootstrap(view: CosmosView, rows: Vec<TranscriptRow>) -> ShellBootstrap {
    let is_circle = matches!(view, CosmosView::Circle(_));
    let is_intimate = matches!(view, CosmosView::Intimate(_));
    let mut bootstrap = ShellBootstrap {
        view,
        agents: vec![agent("rook", "Rook"), agent("iris", "Iris")],
        ..Default::default()
    };
    if is_circle {
        bootstrap.circles = vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["rook".into(), "iris".into()],
        }];
    } else if is_intimate {
        bootstrap.agents = vec![agent("rook", "Rook")];
    }
    bootstrap.transcript = rows;
    bootstrap
}

#[test]
fn souffle_row_places_attach_control_before_message_field() {
    for view in [
        CosmosView::Intimate("rook".into()),
        CosmosView::Circle("t1".into()),
    ] {
        let bootstrap = transcript_bootstrap(view, Vec::new());
        let html = cosmos_html(&bootstrap);
        let souffle = souffle_region(&html);
        let row = souffle_row_region(souffle);
        let attach = row
            .find("data-composer-attach")
            .expect("attach in souffle__row");
        let file_input = row
            .find("data-composer-file-input")
            .expect("file input in souffle__row");
        let message = row
            .find("data-composer-message")
            .expect("message field in souffle__row");
        assert!(
            attach < message && file_input < message,
            "attach and file input must precede textarea in souffle__row: {row}"
        );
    }
}

#[test]
fn souffle_exposes_attach_button_and_file_input() {
    for view in [
        CosmosView::Intimate("rook".into()),
        CosmosView::Circle("t1".into()),
    ] {
        let bootstrap = transcript_bootstrap(view, Vec::new());
        let html = cosmos_html(&bootstrap);
        let souffle = souffle_region(&html);
        assert!(
            souffle.contains("data-composer-attach")
                && souffle.contains("aria-label=\"Attach images\""),
            "attach control: {souffle}"
        );
        assert!(
            souffle.contains("data-composer-file-input")
                && souffle.contains("accept=\"image/png,image/jpeg,image/gif,image/webp\"")
                && souffle.contains("multiple")
                && souffle.contains("aria-hidden=\"true\""),
            "file input: {souffle}"
        );
        assert!(
            souffle.contains("Images must be 5 MiB or smaller."),
            "too-large notice: {souffle}"
        );
        assert!(
            souffle.contains("data-composer-attach") && souffle.contains(" hidden"),
            "attach hidden until script runs: {souffle}"
        );
    }
}

#[test]
fn seventh_pending_attachment_refused_client_side() {
    assert!(composer_refuses_another_attachment(
        IMAGE_ATTACHMENT_MAX_COUNT
    ));
    assert!(!composer_refuses_another_attachment(
        IMAGE_ATTACHMENT_MAX_COUNT - 1
    ));
}

#[test]
fn submit_enabled_with_attachments_only() {
    assert!(composer_submit_enabled_with_attachments("", 1));
    assert!(!composer_submit_enabled_with_attachments("   ", 0));
}

#[test]
fn dm_thread_renders_user_attachments_from_server_data() {
    let bootstrap = transcript_bootstrap(
        CosmosView::Intimate("rook".into()),
        vec![TranscriptRow {
            id: "m1".into(),
            role: TranscriptRole::User,
            body: "see this".into(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: None,
            attachments: vec![MessageAttachmentView {
                id: "att_dm".into(),
                mime: "image/png".into(),
            }],
        }],
    );
    let html = cosmos_html(&bootstrap);
    assert!(html.contains("src=\"/api/attachments/att_dm\""), "{html}");
    assert!(html.contains("alt=\"Attached image 1\""), "{html}");
    assert!(
        html.contains("data-attachment-id=\"att_dm\""),
        "the live stream matches previews by attachment id: {html}"
    );
}

#[test]
fn circle_thread_renders_empty_text_image_only_message() {
    let bootstrap = transcript_bootstrap(
        CosmosView::Circle("t1".into()),
        vec![TranscriptRow {
            id: "m-img".into(),
            role: TranscriptRole::User,
            body: String::new(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: None,
            attachments: vec![MessageAttachmentView {
                id: "att_circle".into(),
                mime: "image/webp".into(),
            }],
        }],
    );
    let html = cosmos_html(&bootstrap);
    assert!(html.contains("/api/attachments/att_circle"), "{html}");
    let article = html
        .split("data-message-id=\"m-img\"")
        .nth(1)
        .expect("message");
    assert!(
        !article.contains("utterance__text"),
        "image-only message must not render empty text: {article}"
    );
}

#[test]
fn no_js_souffle_keeps_text_only_composer_shape() {
    let bootstrap = transcript_bootstrap(CosmosView::Intimate("rook".into()), Vec::new());
    let html = cosmos_html(&bootstrap);
    let souffle = souffle_region(&html);
    assert!(
        souffle.contains("name=\"message\"") && souffle.contains("required"),
        "{souffle}"
    );
    assert!(
        !souffle.contains("name=\"attachment\""),
        "no native attachment field for no-JS: {souffle}"
    );
}

#[test]
fn attach_control_is_a_glyph_like_the_send_comet() {
    let bootstrap = transcript_bootstrap(CosmosView::Intimate("rook".into()), Vec::new());
    let html = cosmos_html(&bootstrap);
    let row = souffle_row_region(souffle_region(&html));
    assert!(
        row.contains("class=\"meridian__glyph meridian__glyph--frame\""),
        "attach draws the frame glyph: {row}"
    );
    assert!(!row.contains(">+<"), "no bare text plus: {row}");
}

#[test]
fn composer_carries_its_image_words_and_a_live_status() {
    let bootstrap = transcript_bootstrap(CosmosView::Intimate("rook".into()), Vec::new());
    let html = cosmos_html(&bootstrap);
    let souffle = souffle_region(&html);
    let total_bytes = IMAGE_ATTACHMENT_MAX_TOTAL_BYTES.to_string();
    for (attribute, words) in [
        ("data-composer-image-label", IMAGE_ATTACHMENT_ALT_LABEL),
        ("data-composer-remove-label", IMAGE_ATTACHMENT_REMOVE_LABEL),
        ("data-composer-status-sending", COMPOSER_SENDING_STATUS),
        ("data-composer-status-uploading", COMPOSER_UPLOADING_STATUS),
        ("data-composer-notice-busy", IMAGE_ATTACHMENT_BUSY_NOTICE),
        (
            "data-composer-notice-command",
            IMAGE_ATTACHMENT_COMMAND_NOTICE,
        ),
        (
            "data-composer-notice-too-heavy",
            IMAGE_ATTACHMENT_TOO_HEAVY_NOTICE,
        ),
        (
            "data-composer-notice-unreadable",
            IMAGE_ATTACHMENT_UNREADABLE_NOTICE,
        ),
        ("data-composer-max-total-bytes", &total_bytes),
    ] {
        assert!(
            souffle.contains(&format!("{attribute}=\"{words}\"")),
            "{attribute}: {souffle}"
        );
    }
    assert!(
        souffle.contains("role=\"status\"") && souffle.contains("data-composer-status"),
        "sending and uploads are announced: {souffle}"
    );
}

#[test]
fn conversation_views_render_one_image_lightbox() {
    for view in [
        CosmosView::Intimate("rook".into()),
        CosmosView::Circle("t1".into()),
    ] {
        let html = cosmos_html(&transcript_bootstrap(view, Vec::new()));
        assert_eq!(html.matches("data-lightbox ").count(), 1, "{html}");
        for part in [
            "data-lightbox-image",
            "data-lightbox-close",
            "data-lightbox-prev",
            "data-lightbox-next",
        ] {
            assert!(html.contains(part), "{part}: {html}");
        }
    }
    let field = cosmos_html(&transcript_bootstrap(CosmosView::Field, Vec::new()));
    assert!(
        !field.contains("data-lightbox"),
        "no transcript, no lightbox"
    );
}

#[test]
fn stream_names_an_undelivered_line_for_the_script() {
    let html = cosmos_html(&transcript_bootstrap(
        CosmosView::Intimate("rook".into()),
        Vec::new(),
    ));
    assert!(
        html.contains(&format!(
            "data-stream-failed-label=\"{USER_LINE_NOT_DELIVERED}\""
        )),
        "{html}"
    );
}

#[test]
fn user_line_images_reserve_their_tile_and_sit_above_the_words() {
    let bootstrap = transcript_bootstrap(
        CosmosView::Intimate("rook".into()),
        vec![TranscriptRow {
            id: "m2".into(),
            role: TranscriptRole::User,
            body: "two views".into(),
            agent_id: None,
            created_at: "0.000000000Z".into(),
            turn_status: None,
            attachments: vec![
                MessageAttachmentView {
                    id: "att_a".into(),
                    mime: "image/png".into(),
                },
                MessageAttachmentView {
                    id: "att_b".into(),
                    mime: "image/png".into(),
                },
            ],
        }],
    );
    let html = cosmos_html(&bootstrap);
    assert!(
        html.contains("data-attachment-count=\"2\" class=\"utterance__attachments\""),
        "the mosaic lays out by count: {html}"
    );
    let images = html.find("utterance__attachments").expect("images");
    let words = html.find("two views").expect("words");
    assert!(images < words, "images above the words");
}

#[test]
fn stream_hands_the_script_the_words_of_a_user_line() {
    let html = cosmos_html(&transcript_bootstrap(
        CosmosView::Intimate("rook".into()),
        Vec::new(),
    ));
    assert!(
        html.contains(&format!(
            "data-stream-image-label=\"{IMAGE_ATTACHMENT_ALT_LABEL}\""
        )) && html.contains(&format!("data-stream-user-label=\"{USER_SPEAKER_LABEL}\"")),
        "{html}"
    );
}

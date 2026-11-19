//! Chat composer `POST /api/turns` contract: souffle markup, `skill_id`, `thread_id`, and allowed request body.

use krewos_web::composer::{
    FORBIDDEN_POST_TURN_BODY_KEYS, POST_TURNS_API_PATH, SKILL_BLOB_FORBIDDEN_POST_TURN_BODY_KEYS,
    build_post_turn_request_body, composer_submit_enabled, composer_submit_enabled_for_draft,
    composer_turn_skill_id_and_message, cosmos_souffle_html_circle, cosmos_souffle_html_intimate,
    post_turn_request_json, post_turn_request_json_has_allowed_keys_only,
    post_turn_request_json_has_no_skill_blob_keys,
    post_turn_request_json_is_agent_id_and_message_only,
};

const COMPOSER_ROOT: &str = "data-chat-composer";
const COMPOSER_MESSAGE: &str = "data-composer-message";
const COMPOSER_AGENT: &str = "data-composer-agent-id";
const COMPOSER_THREAD_ID: &str = "data-composer-thread-id";
const COMPOSER_SUBMIT: &str = "data-composer-submit";
const COMPOSER_POST_PATH: &str = "data-composer-post-path";
const SOUFFLE: &str = "data-souffle";

const AGENT_ID: &str = "nova";
const SKILL_ID: &str = "env-setup";
const THREAD_ID: &str = "thread-circle-42";

#[test]
fn post_turns_api_path_matches_runtime_route() {
    assert_eq!(
        POST_TURNS_API_PATH, "/api/turns",
        "composer must POST to the runtime ingress route"
    );
}

#[test]
fn cosmos_souffle_surfaces_composer_with_message_agent_and_submit() {
    let html = cosmos_souffle_html_intimate(AGENT_ID);
    assert!(
        html.contains(SOUFFLE) && html.contains(COMPOSER_ROOT),
        "cosmos intimate view must include souffle composer, got:\n{html}"
    );
    assert!(
        html.contains(COMPOSER_MESSAGE) && html.contains("<textarea"),
        "composer should expose `{COMPOSER_MESSAGE}`, got:\n{html}"
    );
    assert!(
        html.contains(&format!("{COMPOSER_AGENT}=\"{AGENT_ID}\"")),
        "composer agent target must reflect selected agent via `{COMPOSER_AGENT}`, got:\n{html}"
    );
    assert!(
        html.contains(COMPOSER_SUBMIT) && html.contains("type=\"submit\""),
        "composer should expose submit via `{COMPOSER_SUBMIT}`, got:\n{html}"
    );
    assert!(
        html.contains(&format!("{COMPOSER_POST_PATH}=\"{POST_TURNS_API_PATH}\"")),
        "composer should declare POST target `{POST_TURNS_API_PATH}`, got:\n{html}"
    );
}

#[test]
fn submit_builds_json_with_only_agent_id_and_message() {
    let message = "hello crew";
    let body = build_post_turn_request_body(AGENT_ID, message, None, None, None);
    let json = post_turn_request_json(&body);

    assert_eq!(body.agent_id, AGENT_ID);
    assert_eq!(body.message, message);
    assert!(post_turn_request_json_is_agent_id_and_message_only(&json));

    let obj = json.as_object().expect("POST body must be a JSON object");
    for forbidden in FORBIDDEN_POST_TURN_BODY_KEYS {
        assert!(!obj.contains_key(*forbidden));
    }
}

#[test]
fn empty_message_blocks_submit_in_composer_api() {
    assert!(!composer_submit_enabled(""));
    assert!(!composer_submit_enabled("   \n\t  "));
}

#[test]
fn post_turn_request_json_omits_skill_id_key_when_none() {
    let body = build_post_turn_request_body(AGENT_ID, "hello", None, None, None);
    let json = post_turn_request_json(&body);

    assert!(
        post_turn_request_json_is_agent_id_and_message_only(&json),
        "no skill selected: body must be exactly agent_id + message, got: {json}"
    );
    assert!(
        !json.as_object().unwrap().contains_key("skill_id"),
        "skill_id must be omitted from JSON when None, got: {json}"
    );
}

#[test]
fn post_turn_request_json_includes_skill_id_when_selected() {
    let body = build_post_turn_request_body(AGENT_ID, "invoke skill", None, Some(SKILL_ID), None);
    let json = post_turn_request_json(&body);

    assert!(
        post_turn_request_json_has_allowed_keys_only(&json),
        "POST body must use only allowed ingress keys, got: {json}"
    );
    assert_eq!(json.as_object().unwrap().len(), 3);
    assert_eq!(json["skill_id"], SKILL_ID);
    assert!(
        post_turn_request_json_has_no_skill_blob_keys(&json),
        "wire must not contain skill instruction blob keys, got: {json}"
    );
    let wire = json.to_string();
    for forbidden in SKILL_BLOB_FORBIDDEN_POST_TURN_BODY_KEYS {
        assert!(
            !wire.contains(forbidden),
            "POST wire must not contain forbidden skill blob key `{forbidden}`, got: {wire}"
        );
    }
}

#[test]
fn skill_slash_composer_sugar_sets_skill_id_and_keeps_slash_in_message() {
    let (skill_id, message) =
        composer_turn_skill_id_and_message("/env-setup please configure the pod", None);
    assert_eq!(skill_id.as_deref(), Some(SKILL_ID));
    assert_eq!(message, "/env-setup please configure the pod");

    let body = build_post_turn_request_body(AGENT_ID, &message, None, skill_id.as_deref(), None);
    let json = post_turn_request_json(&body);
    assert_eq!(json["skill_id"], SKILL_ID);
    assert_eq!(json["message"], "/env-setup please configure the pod");
    assert!(
        post_turn_request_json_has_no_skill_blob_keys(&json),
        "slash skill POST must not include instruction blobs, got: {json}"
    );
}

#[test]
fn skill_slash_alone_is_allowed_and_keeps_slash_skill_as_message() {
    let (skill_id, message) = composer_turn_skill_id_and_message("  /env-setup   ", None);
    assert_eq!(skill_id.as_deref(), Some(SKILL_ID));
    assert_eq!(message, "/env-setup");
    assert!(
        composer_submit_enabled_for_draft("/env-setup", None, 0),
        "standalone /<skill> must allow submit"
    );
    assert!(
        composer_submit_enabled_for_draft("/env-setup   ", None, 0),
        "standalone /<skill> with trailing whitespace must allow submit"
    );
}

#[test]
fn bare_slash_blocks_submit_and_file_paths_stay_plain_messages() {
    assert!(
        !composer_submit_enabled_for_draft("/", None, 0),
        "bare / must block submit while picking a skill"
    );
    assert!(
        !composer_submit_enabled_for_draft("   /   ", None, 0),
        "bare / with spaces must block submit"
    );

    let (skill_id, message) =
        composer_turn_skill_id_and_message("/workspace/bob/notes.md check this", None);
    assert_eq!(skill_id, None, "Unix path must not be parsed as a skill id");
    assert_eq!(message, "/workspace/bob/notes.md check this");
}

#[test]
fn post_turn_request_json_omits_thread_id_key_when_none() {
    let body = build_post_turn_request_body(AGENT_ID, "hello", None, None, None);
    let json = post_turn_request_json(&body);

    assert!(
        post_turn_request_json_is_agent_id_and_message_only(&json),
        "no thread selected: body must be exactly agent_id + message, got: {json}"
    );
    assert!(
        !json.as_object().unwrap().contains_key("thread_id"),
        "thread_id must be omitted from JSON when None, got: {json}"
    );
}

#[test]
fn post_turn_request_json_includes_thread_id_when_selected() {
    let body =
        build_post_turn_request_body(AGENT_ID, "append to thread", Some(THREAD_ID), None, None);
    let json = post_turn_request_json(&body);

    assert!(
        post_turn_request_json_has_allowed_keys_only(&json),
        "POST body must use only allowed ingress keys, got: {json}"
    );
    assert_eq!(json.as_object().unwrap().len(), 3);
    assert_eq!(json["thread_id"], THREAD_ID);
}

#[test]
fn cosmos_circle_souffle_surfaces_thread_id_for_group_post() {
    let html = cosmos_souffle_html_circle(THREAD_ID, &["rook", "iris"]);
    assert!(
        html.contains(&format!("{COMPOSER_THREAD_ID}=\"{THREAD_ID}\"")),
        "circle souffle must expose `{COMPOSER_THREAD_ID}` for group POST, got:\n{html}"
    );
}

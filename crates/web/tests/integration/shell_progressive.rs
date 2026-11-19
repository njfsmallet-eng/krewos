//! Progressive shell script tag and group thread wire contract.

use krewos_web::group_threads::{
    GROUP_MEMBERS_MAX, GROUP_MEMBERS_MIN, group_composer_submit_enabled,
    group_create_member_count_valid, group_create_request_json, group_turn_request_json,
};
use krewos_web::shell_progressive::{
    SHELL_PROGRESSIVE_SCRIPT_ID, SHELL_PROGRESSIVE_SCRIPT_PATH, shell_progressive_script_element,
};
use krewos_web::ssr_render::ssr_render_to_html;
use leptos::prelude::*;

#[test]
fn group_create_request_json_matches_frozen_api() {
    let members = vec!["a".to_string(), "b".to_string()];
    let value = group_create_request_json(&members);
    assert_eq!(value.get("kind").and_then(|v| v.as_str()), Some("group"));
    assert_eq!(
        value
            .get("members")
            .and_then(|v| v.as_array())
            .map(|a| a.len()),
        Some(2)
    );
}

#[test]
fn group_composer_submit_enabled_with_thread_and_message_only() {
    assert!(!group_composer_submit_enabled("", "thread-1"));
    assert!(!group_composer_submit_enabled("hello", ""));
    assert!(group_composer_submit_enabled("hello", "thread-1"));
    assert!(group_composer_submit_enabled("  hi  ", "g1"));
}

#[test]
fn group_turn_request_json_is_thread_id_and_message_only() {
    let value = group_turn_request_json("thread-1", "hello");
    assert_eq!(
        value.as_object().map(|o| o.len()),
        Some(2),
        "group turn must not include agent_id, got: {value}"
    );
    assert_eq!(
        value.get("thread_id").and_then(|v| v.as_str()),
        Some("thread-1")
    );
    assert_eq!(value.get("message").and_then(|v| v.as_str()), Some("hello"));
    assert!(value.get("agent_id").is_none());
}

#[test]
fn group_member_count_contract_matches_api() {
    assert!(!group_create_member_count_valid(GROUP_MEMBERS_MIN - 1));
    assert!(group_create_member_count_valid(GROUP_MEMBERS_MIN));
    assert!(group_create_member_count_valid(GROUP_MEMBERS_MAX));
    assert!(!group_create_member_count_valid(GROUP_MEMBERS_MAX + 1));
}

#[test]
fn shell_progressive_script_tag_links_external_bundle() {
    let html = ssr_render_to_html(|| {
        view! {
            <body data-shell-progressive="enabled">
                {shell_progressive_script_element()}
            </body>
        }
    });
    assert!(
        html.contains(&format!("id=\"{SHELL_PROGRESSIVE_SCRIPT_ID}\""))
            && html.contains(&format!("src=\"{SHELL_PROGRESSIVE_SCRIPT_PATH}\""))
            && html.contains("data-shell-progressive-script=\"true\""),
        "shell must link progressive enhancement script (no WASM hydrate), got:\n{html}"
    );
}

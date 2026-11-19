//! Group canal continuation hint and canal silence detection.

use crate::store::{Message, MessageRole};

/// Soft system hint on canal continuation turns (no new user message; the crew's sun, when a
/// member, leads the circle — see [`crate::group_mentions::CircleRank`]).
pub const GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT: &str = "Another member just posted; there is no new user message. Read the canal since the user's last message. Post only if you add value: answer a question addressed to you or take on a part the circle lead handed you; build on, correct, or complete another member's post; or move the shared task to its next step, following the circle lead's plan when there is one. If the ask is already done, or your post would repeat, approve, or summarize what is there, call stay_silent instead of posting. Do not restart the task from the beginning. Do not split one contribution into several posts. Call send_to_agent only for a new private message this wake requires; never resend one listed as already sent.";

/// True when an assistant reply should not be persisted (trim-empty or model meta-silence).
pub fn group_canal_assistant_reply_is_silent(assistant_text: &str) -> bool {
    let trimmed = assistant_text.trim();
    if trimmed.is_empty() {
        return true;
    }
    is_meta_silent_assistant_reply(trimmed) || is_raw_tool_call_markup_only(trimmed)
}

/// True when `assistant_text` repeats an earlier canal post by the same agent since `user_message_id`.
pub fn group_canal_assistant_reply_duplicates_prior_post(
    history: &[Message],
    user_message_id: &str,
    acting_agent_id: &str,
    assistant_text: &str,
) -> bool {
    let candidate = assistant_text.trim();
    if candidate.is_empty() {
        return false;
    }
    let Some(user_idx) = history.iter().position(|m| m.id == user_message_id) else {
        return false;
    };
    history[user_idx + 1..].iter().any(|row| {
        row.role == MessageRole::Assistant
            && row.agent_id.as_deref() == Some(acting_agent_id)
            && row.body.trim() == candidate
    })
}

/// Explicit model meta-silence forms (lowercase, single-spaced). Bare words such as "empty" or
/// "no response" are deliberately absent: they are legitimate one-word answers.
const META_SILENT_LITERALS: &[&str] = &[
    "[return empty text]",
    "(return empty text)",
    "return empty text",
    "[empty]",
    "(empty)",
    "[empty text]",
    "(empty text)",
    "[no response]",
    "(no response)",
    "[silence]",
    "(silence)",
];

/// Keys a raw JSON tool call may carry when a model leaks it as plain text.
const RAW_TOOL_CALL_JSON_KEYS: &[&str] = &["name", "arguments", "parameters"];

/// True while a streamed reply prefix may still turn out to be exactly a meta-silence literal,
/// so a live stream must hold it back instead of publishing it.
pub fn group_canal_reply_could_still_be_silent(prefix: &str) -> bool {
    let norm = collapse_lowercase(prefix);
    if norm.is_empty() {
        return true;
    }
    META_SILENT_LITERALS
        .iter()
        .any(|literal| literal.starts_with(norm.as_str()))
}

fn is_meta_silent_assistant_reply(trimmed: &str) -> bool {
    let collapsed = collapse_lowercase(trimmed);
    let norm = collapsed.trim_end_matches(['.', '!']).trim_end();
    META_SILENT_LITERALS.contains(&norm)
}

/// Lowercase, trim, collapse whitespace runs, and drop spaces just inside brackets.
fn collapse_lowercase(text: &str) -> String {
    let joined = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    joined
        .replace("( ", "(")
        .replace("[ ", "[")
        .replace(" )", ")")
        .replace(" ]", "]")
}

/// True only when the whole reply is leaked tool-call markup, never a reply that merely starts
/// like it (e.g. a JSON example whose first key is `name`).
fn is_raw_tool_call_markup_only(text: &str) -> bool {
    let t = text.trim();
    if t.starts_with("<tool_call>") {
        return t.ends_with("</tool_call>");
    }
    if t.starts_with("<function=") {
        return t.ends_with("</function>");
    }
    is_raw_tool_call_json(t)
}

fn is_raw_tool_call_json(text: &str) -> bool {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    map.get("name").is_some_and(serde_json::Value::is_string)
        && map
            .keys()
            .all(|key| RAW_TOOL_CALL_JSON_KEYS.contains(&key.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_hint_contract_exact_text() {
        assert_eq!(
            GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT,
            "Another member just posted; there is no new user message. Read the canal since the user's last message. Post only if you add value: answer a question addressed to you or take on a part the circle lead handed you; build on, correct, or complete another member's post; or move the shared task to its next step, following the circle lead's plan when there is one. If the ask is already done, or your post would repeat, approve, or summarize what is there, call stay_silent instead of posting. Do not restart the task from the beginning. Do not split one contribution into several posts. Call send_to_agent only for a new private message this wake requires; never resend one listed as already sent."
        );
    }

    #[test]
    fn meta_silence_is_not_persisted() {
        assert!(group_canal_assistant_reply_is_silent("[Return empty text]"));
        assert!(group_canal_assistant_reply_is_silent("(Empty text)"));
        assert!(group_canal_assistant_reply_is_silent("[empty]."));
        assert!(group_canal_assistant_reply_is_silent("Return empty text."));
        assert!(group_canal_assistant_reply_is_silent(
            "  ( No   response ) "
        ));
        assert!(!group_canal_assistant_reply_is_silent("hello"));
        assert!(!group_canal_assistant_reply_is_silent(
            "Is the file empty (empty)?"
        ));
    }

    #[test]
    fn plain_one_word_answers_are_not_silence() {
        assert!(!group_canal_assistant_reply_is_silent("Empty."));
        assert!(!group_canal_assistant_reply_is_silent("Empty text"));
        assert!(!group_canal_assistant_reply_is_silent("No response."));
        assert!(!group_canal_assistant_reply_is_silent("Silence!"));
    }

    #[test]
    fn silence_prefix_holds_while_a_literal_is_still_possible() {
        assert!(group_canal_reply_could_still_be_silent("["));
        assert!(group_canal_reply_could_still_be_silent("("));
        assert!(group_canal_reply_could_still_be_silent("[em"));
        assert!(group_canal_reply_could_still_be_silent("[sil"));
        assert!(group_canal_reply_could_still_be_silent("(No Resp"));
        assert!(group_canal_reply_could_still_be_silent("  [empty] "));
        assert!(!group_canal_reply_could_still_be_silent("[sigh]"));
        assert!(!group_canal_reply_could_still_be_silent("hello"));
        assert!(!group_canal_reply_could_still_be_silent("Empty the"));
        assert!(!group_canal_reply_could_still_be_silent("Empty the cache"));
        assert!(!group_canal_reply_could_still_be_silent("👍"));
        assert!(!group_canal_reply_could_still_be_silent("こんにちは"));
    }

    #[test]
    fn raw_tool_markup_is_silent() {
        assert!(group_canal_assistant_reply_is_silent(
            "<tool_call>stay_silent</tool_call>"
        ));
        assert!(group_canal_assistant_reply_is_silent(
            "<tool_call>{\"name\":\"stay_silent\",\"arguments\":{}}</tool_call>"
        ));
        assert!(group_canal_assistant_reply_is_silent(
            "<function=stay_silent>{}</function>"
        ));
        assert!(group_canal_assistant_reply_is_silent(
            "{\"name\":\"stay_silent\"}"
        ));
        assert!(group_canal_assistant_reply_is_silent(
            "{\"name\":\"stay_silent\",\"arguments\":{}}"
        ));
    }

    #[test]
    fn replies_that_only_start_like_tool_markup_are_not_silent() {
        assert!(!group_canal_assistant_reply_is_silent(
            "{\"name\": \"build-01\", \"status\": \"ok\"}"
        ));
        assert!(!group_canal_assistant_reply_is_silent(
            "{\"name\": \"build-01\"} is the host you asked about."
        ));
        assert!(!group_canal_assistant_reply_is_silent(
            "<tool_call> is how the model wraps calls; here is why."
        ));
        assert!(!group_canal_assistant_reply_is_silent(
            "<function=x> blocks look like this in the raw output."
        ));
    }
}

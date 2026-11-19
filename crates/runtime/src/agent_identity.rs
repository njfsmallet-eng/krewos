//! Acting-agent identity on LLM compile (name required; optional title/description).

use crate::group_canal_multi_round::group_canal_reply_could_still_be_silent;

/// System message prefix for the acting agent identity block.
pub const AGENT_IDENTITY_SYSTEM_PREFIX: &str = "Agent identity:\n";

/// Instruction so the model does not answer with provider brand names.
pub const AGENT_IDENTITY_PROVIDER_BRAND_RULE: &str = "When asked your name or who you are, answer as this agent. Never use a model or provider \
brand (such as ChatGPT, Claude, or Gemini) as your name.";

/// Reply style for every agent turn: conversational length, lead with the answer, prose-first;
/// functional Markdown only (links and code).
pub const AGENT_REPLY_STYLE_RULE: &str = "Reply style: write the way a person talks, plain and \
natural; contractions are fine. Match the user's length — a few words from them usually get a few \
words back. Lead with the answer (yes/no, number, recommendation, or the first line of what they \
asked); no opener such as \"Here is\", no recap, no polite sign-off. Keep replies to one to three \
short sentences unless the request needs more (code, steps, data). Prefer prose; use headings, \
lists, bold, or tables only for several truly parallel items or one critical fact — never as the \
default shape. Use Markdown only where it does a job: [label](url) links and `code` for paths, \
commands, and SHAs. Describe what actually happens, never a slogan or an analogy in place of the \
mechanism. With the user, use everyday words; keep internal project jargon for technical team \
canals only. If you have nothing new to add, call stay_silent when that tool is offered; never \
repeat what was just said.";

/// Prefix for user lines in group canal transcript compile.
pub const GROUP_CANAL_USER_SPEAKER_LABEL: &str = "User";

/// Soft system hint: one group member turn must speak only as the acting display name.
pub const GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX: &str =
    "Group canal speaking identity:\n";

/// Stored agent fields compiled into every agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentityProfile {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
}

impl AgentIdentityProfile {
    pub fn from_agent_name(name: &str) -> Self {
        Self {
            name: name.trim().to_string(),
            title: None,
            description: None,
        }
    }

    /// Name plus optional title/description/temperament from a persisted agent row (empty strings omitted).
    pub fn from_store_agent(agent: &crate::store::Agent) -> Self {
        let mut profile = Self::from_agent_name(&agent.name);
        if !agent.title.trim().is_empty() {
            profile.title = Some(agent.title.trim().to_string());
        }
        let desc = agent.description.trim();
        let has_custom_persona =
            agent.persona != krewos_domain::persona::Persona::derived_from_seed(&agent.id);
        let temperament = has_custom_persona
            .then(|| krewos_domain::persona::temperament_sentence(&agent.persona.traits()));
        match (!desc.is_empty(), temperament) {
            (true, Some(temp)) => {
                profile.description = Some(format!("{}\n{temp}", sentence(desc)));
            }
            (true, None) => {
                profile.description = Some(desc.to_string());
            }
            (false, Some(temp)) => {
                profile.description = Some(temp);
            }
            (false, None) => {}
        }
        profile
    }
}

/// Wire body for the agent identity system message.
pub fn agent_identity_system_content(profile: &AgentIdentityProfile) -> String {
    let name = profile.name.trim();
    let mut body = format!("Your name is {}.", name);
    if let Some(title) = profile.title.as_ref().filter(|t| !t.trim().is_empty()) {
        body.push_str(&format!("\nTitle: {}", sentence(title)));
    }
    if let Some(description) = profile
        .description
        .as_ref()
        .filter(|d| !d.trim().is_empty())
    {
        body.push_str(&format!("\nDescription: {}", sentence(description)));
    }
    body.push('\n');
    body.push_str(AGENT_IDENTITY_PROVIDER_BRAND_RULE);
    body.push('\n');
    body.push_str(AGENT_REPLY_STYLE_RULE);
    format!("{}{}", AGENT_IDENTITY_SYSTEM_PREFIX, body)
}

/// Trimmed user text closed with a period unless it already ends in terminal punctuation.
pub(crate) fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// Compile-time hint so the model does not impersonate other roster members in one post.
pub fn group_canal_speaking_member_identity_hint(acting_display_name: &str) -> String {
    let name = acting_display_name.trim();
    format!(
        "{GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX}\
You are posting one visible group canal message as {name} only. \
Write plain reply text without \"Name:\" speaker prefixes (those labels are for transcript history, not your reply). \
Do not claim to be or introduce yourself as any other group member; they publish their own posts."
    )
}

/// Strip the posting member's own leading `Name:` label (models mimic the `Name: body` transcript
/// shape). Everything else, including peer names and identity mentions, is canal content.
pub fn sanitize_group_canal_assistant_reply(acting_display_name: &str, body: &str) -> String {
    strip_leading_posting_member_display_name_colon(body, acting_display_name)
}

/// Live counterpart of [`sanitize_group_canal_assistant_reply`] for streamed canal replies.
///
/// Each [`Self::feed`] returns the text that is safe to publish now; [`Self::finish`] returns the
/// remainder. For every split of a reply, `concat(feeds) + finish()` equals the sanitized reply.
/// The posting member's own `Name:` label never reaches the wire, and output is held back while
/// the reply could still be exactly a meta-silence literal. The caller drops the `finish()`
/// remainder when the full reply is silent, so a silent reply streams nothing.
#[derive(Debug)]
pub struct CanalReplyStreamGate {
    acting: String,
    phase: CanalReplyStreamPhase,
}

#[derive(Debug)]
enum CanalReplyStreamPhase {
    /// No acting name: the reply is published unchanged.
    Passthrough,
    /// Buffering until the own `Name:` label is matched or ruled out.
    Deciding(String),
    /// Label stripped: dropping the whitespace that follows it.
    SkippingWhitespace,
    /// Holding text that may still be a meta-silence literal.
    Holding(String),
    Emitting,
}

impl CanalReplyStreamGate {
    pub fn new(acting_display_name: &str) -> Self {
        let acting = acting_display_name.trim().to_string();
        let phase = if acting.is_empty() {
            CanalReplyStreamPhase::Passthrough
        } else {
            CanalReplyStreamPhase::Deciding(String::new())
        };
        Self { acting, phase }
    }

    pub fn feed(&mut self, piece: &str) -> String {
        let phase = std::mem::replace(&mut self.phase, CanalReplyStreamPhase::Emitting);
        let (phase, out) = match phase {
            CanalReplyStreamPhase::Passthrough => {
                (CanalReplyStreamPhase::Passthrough, piece.to_string())
            }
            CanalReplyStreamPhase::Deciding(mut buffer) => {
                buffer.push_str(piece);
                self.decide(buffer)
            }
            CanalReplyStreamPhase::SkippingWhitespace => Self::skip_whitespace(piece),
            CanalReplyStreamPhase::Holding(mut held) => {
                held.push_str(piece);
                Self::hold(held)
            }
            CanalReplyStreamPhase::Emitting => (CanalReplyStreamPhase::Emitting, piece.to_string()),
        };
        self.phase = phase;
        out
    }

    pub fn finish(self) -> String {
        match self.phase {
            CanalReplyStreamPhase::Deciding(buffer) => {
                strip_leading_posting_member_display_name_colon(&buffer, &self.acting)
            }
            CanalReplyStreamPhase::Holding(held) => held,
            CanalReplyStreamPhase::Passthrough
            | CanalReplyStreamPhase::SkippingWhitespace
            | CanalReplyStreamPhase::Emitting => String::new(),
        }
    }

    fn decide(&self, buffer: String) -> (CanalReplyStreamPhase, String) {
        let rest = buffer.trim_start();
        if rest.is_empty() {
            return (CanalReplyStreamPhase::Deciding(buffer), String::new());
        }
        let label = format!("{}:", self.acting);
        if let Some(after_label) = strip_prefix_ignore_ascii_case(rest, &label) {
            return Self::skip_whitespace(after_label);
        }
        if is_prefix_ignore_ascii_case(rest, &label) {
            return (CanalReplyStreamPhase::Deciding(buffer), String::new());
        }
        Self::hold(rest.to_string())
    }

    fn skip_whitespace(piece: &str) -> (CanalReplyStreamPhase, String) {
        let rest = piece.trim_start();
        if rest.is_empty() {
            return (CanalReplyStreamPhase::SkippingWhitespace, String::new());
        }
        Self::hold(rest.to_string())
    }

    fn hold(held: String) -> (CanalReplyStreamPhase, String) {
        if group_canal_reply_could_still_be_silent(&held) {
            (CanalReplyStreamPhase::Holding(held), String::new())
        } else {
            (CanalReplyStreamPhase::Emitting, held)
        }
    }
}

/// Remove a leading `DisplayName:` speaker prefix when it matches the posting member only.
fn strip_leading_posting_member_display_name_colon(
    body: &str,
    acting_display_name: &str,
) -> String {
    let acting = acting_display_name.trim();
    if acting.is_empty() {
        return body.to_string();
    }
    let rest = body.trim_start();
    let prefix = format!("{acting}:");
    let stripped = strip_prefix_ignore_ascii_case(rest, &prefix).unwrap_or(rest);
    stripped.trim_start().to_string()
}

/// Strip `prefix` from the start of `haystack` when it matches (ASCII case-insensitive).
fn strip_prefix_ignore_ascii_case<'a>(haystack: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return Some(haystack);
    }
    let mut rest = haystack;
    for p in prefix.chars() {
        let (split_at, h) = rest.char_indices().next()?;
        if !h.eq_ignore_ascii_case(&p) {
            return None;
        }
        rest = &rest[split_at + h.len_utf8()..];
    }
    Some(rest)
}

/// True when `short` is a leading part of `long` (ASCII case-insensitive, char-wise).
fn is_prefix_ignore_ascii_case(short: &str, long: &str) -> bool {
    let mut long_chars = long.chars();
    short.chars().all(|s| {
        long_chars
            .next()
            .is_some_and(|l| s.eq_ignore_ascii_case(&l))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_includes_name_and_provider_rule() {
        let content = agent_identity_system_content(&AgentIdentityProfile {
            name: "Jack".into(),
            title: None,
            description: None,
        });
        assert!(content.starts_with(AGENT_IDENTITY_SYSTEM_PREFIX));
        assert!(content.contains("Your name is Jack."));
        assert!(content.contains("ChatGPT"));
    }

    /// Locked product copy for `AGENT_REPLY_STYLE_RULE` (exact character match in tests).
    const LOCKED_AGENT_REPLY_STYLE_RULE: &str = "Reply style: write the way a person talks, plain and \
natural; contractions are fine. Match the user's length — a few words from them usually get a few \
words back. Lead with the answer (yes/no, number, recommendation, or the first line of what they \
asked); no opener such as \"Here is\", no recap, no polite sign-off. Keep replies to one to three \
short sentences unless the request needs more (code, steps, data). Prefer prose; use headings, \
lists, bold, or tables only for several truly parallel items or one critical fact — never as the \
default shape. Use Markdown only where it does a job: [label](url) links and `code` for paths, \
commands, and SHAs. Describe what actually happens, never a slogan or an analogy in place of the \
mechanism. With the user, use everyday words; keep internal project jargon for technical team \
canals only. If you have nothing new to add, call stay_silent when that tool is offered; never \
repeat what was just said.";

    #[test]
    fn content_ends_with_reply_style_rule() {
        assert_eq!(AGENT_REPLY_STYLE_RULE, LOCKED_AGENT_REPLY_STYLE_RULE);
        let content = agent_identity_system_content(&AgentIdentityProfile::from_agent_name("Jack"));
        assert!(
            content.ends_with(&format!("\n{AGENT_REPLY_STYLE_RULE}")),
            "reply style rule closes the identity block: {content}"
        );
    }

    /// A turn posts at most one reply (canal: one post per wake; DM: one assistant row).
    #[test]
    fn reply_style_rule_does_not_invite_multiple_messages() {
        assert!(!AGENT_REPLY_STYLE_RULE.contains("separate short messages"));
    }

    /// The model has no definition for project-internal names such as "Soft".
    #[test]
    fn reply_style_rule_has_no_project_internal_names() {
        assert!(!AGENT_REPLY_STYLE_RULE.contains("Soft/crew"));
    }

    #[test]
    fn content_includes_optional_title_and_description() {
        let content = agent_identity_system_content(&AgentIdentityProfile {
            name: "Jack".into(),
            title: Some("Captain".into()),
            description: Some("Runs the deck.".into()),
        });
        assert!(content.contains("Title: Captain."));
        assert!(content.contains("Description: Runs the deck."));
        assert!(
            !content.contains(".."),
            "user text already ending in punctuation is not doubled: {content}"
        );
    }

    #[test]
    fn speaking_member_hint_names_acting_agent_only() {
        let hint = group_canal_speaking_member_identity_hint("Jack");
        assert!(hint.starts_with(GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX));
        assert!(hint.contains("as Jack only"));
        assert!(!hint.contains("Your name is Paul"));
    }

    #[test]
    fn sanitize_strips_leading_posting_member_display_name_colon_only() {
        assert_eq!(sanitize_group_canal_assistant_reply("Paul", "Paul: B"), "B");
        assert_eq!(
            sanitize_group_canal_assistant_reply("Jack", "Still Jack: mid-line stays"),
            "Still Jack: mid-line stays"
        );
    }

    #[test]
    fn sanitize_keeps_peer_names_and_identity_mentions_verbatim() {
        let reply = "Paul: tu peux vérifier le déploiement ?\nJe suis Paul sur ce sujet. I am Paul's backup.";
        assert_eq!(sanitize_group_canal_assistant_reply("Jack", reply), reply);
    }

    #[test]
    fn sanitize_keeps_multiline_body_after_own_prefix() {
        assert_eq!(
            sanitize_group_canal_assistant_reply(
                "Jack",
                "Jack: Bonjour.\n\nParagraphe deux.\nPaul: à toi."
            ),
            "Bonjour.\n\nParagraphe deux.\nPaul: à toi."
        );
    }

    #[test]
    fn sanitize_strips_accented_acting_display_name_colon_prefix() {
        assert_eq!(
            sanitize_group_canal_assistant_reply("René", "René: Bonjour"),
            "Bonjour"
        );
        assert_eq!(
            sanitize_group_canal_assistant_reply("René", "rené: Bonjour"),
            "Bonjour"
        );
    }

    #[test]
    fn sanitize_ascii_acting_name_does_not_panic_on_accented_body_prefix() {
        // Repro: byte len of "Jack:" is 5; slicing rest[..5] on "été..." panicked inside 'é'.
        assert_eq!(
            sanitize_group_canal_assistant_reply("Jack", "été commence ici"),
            "été commence ici"
        );
    }

    fn stream_through_gate(acting: &str, pieces: &[&str]) -> (Vec<String>, String) {
        let mut gate = CanalReplyStreamGate::new(acting);
        let fed = pieces.iter().map(|piece| gate.feed(piece)).collect();
        (fed, gate.finish())
    }

    fn char_boundaries(text: &str) -> Vec<usize> {
        text.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect()
    }

    #[test]
    fn stream_gate_concat_equals_sanitize_for_every_two_and_three_way_split() {
        let cases = [
            ("Jack", "Jack: Hello there"),
            ("Jack", "  jack:   spaced"),
            ("Jack", "Jackson: not me"),
            ("Jack", "Ja"),
            ("Jack", "   "),
            ("Jack", "été commence ici"),
            ("René", "René: Bonjour 🌟"),
            ("René", "rené:Bonjour"),
            ("Zoë 李", "Zoë 李: 你好"),
            ("Paul", "Still Paul: mid-line stays"),
            ("Paul", "[silence]"),
            ("Paul", "Paul: [sigh] fine"),
            ("", "  Jack: untouched  "),
        ];
        for (acting, body) in cases {
            let expected = sanitize_group_canal_assistant_reply(acting, body);
            let cuts = char_boundaries(body);
            for &a in &cuts {
                for &b in cuts.iter().filter(|&&b| b >= a) {
                    let pieces = [&body[..a], &body[a..b], &body[b..]];
                    let (fed, rest) = stream_through_gate(acting, &pieces);
                    assert_eq!(
                        fed.concat() + &rest,
                        expected,
                        "acting={acting:?} pieces={pieces:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn stream_gate_withholds_own_name_prefix_and_emits_as_soon_as_it_is_decided() {
        let (fed, rest) = stream_through_gate("Jack", &["Ja", "ck: Hel", "lo"]);
        assert_eq!(fed, vec!["", "Hel", "lo"]);
        assert_eq!(rest, "");
    }

    #[test]
    fn stream_gate_holds_back_text_that_could_still_be_a_silence_literal() {
        let (fed, rest) = stream_through_gate("Jack", &["Jack: [sil", "ence]"]);
        assert_eq!(fed, vec!["", ""], "nothing silent may reach the wire");
        assert_eq!(rest, "[silence]");

        let (fed, rest) = stream_through_gate("Jack", &["[si", "gh] ok"]);
        assert_eq!(fed, vec!["", "[sigh] ok"]);
        assert_eq!(rest, "");
    }

    #[test]
    fn stream_gate_without_acting_name_is_passthrough() {
        let (fed, rest) = stream_through_gate("  ", &[" a", "b "]);
        assert_eq!(fed, vec![" a", "b "]);
        assert_eq!(rest, "");
    }
}

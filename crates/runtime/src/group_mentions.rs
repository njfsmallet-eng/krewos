//! Group canal `@display_name` addressing (runtime gate + soft prompts).

use std::collections::HashSet;
use std::path::Path;

use crate::agent_identity::{AgentIdentityProfile, sentence};
use crate::skills::discover_agent_skills;
use crate::store::{
    Message, MessageRole, SqliteStore, StoreError, is_agent_name_combining_diacritic,
    normalize_agent_name, normalize_agent_name_no_trim,
};

/// Soft system hint when this member was explicitly `@mentioned`.
pub const GROUP_MENTIONED_SYSTEM_HINT: &str = "You were @mentioned: the user is asking you directly. If the request requires a workspace skill (/...) owned by another member in Group members and not by you, do not execute their skill's task yourself—delegate it to that member with send_to_agent (priority true) or build on their reply if they already posted. Otherwise answer the request yourself. Stay silent only if another member has already fully answered it.";

/// Soft system hint on broadcast (no `@` mentions in the user message).
pub const GROUP_BROADCAST_SOFT_SYSTEM_HINT: &str = "This message has no @mentions: it is addressed to the whole group, and members reply one after another. First read the replies already posted since this message: if they answer it, call stay_silent. If another member listed in Group members owns a skill (/...) that covers this request and you do not, do not run tools or answer it in their place—call stay_silent so they handle it. Otherwise reply if your role, skills, or memory make you useful for it, or to add what the other replies are missing. If others are better placed, call stay_silent.";

/// Prefix for the group roster system hint (multi-line member profiles follow).
pub const GROUP_MEMBERS_ROSTER_PREFIX: &str = "Group members:\n";

/// Soft system hint for the circle lead (the crew's sun) on every group canal wake.
pub const GROUP_CIRCLE_LEAD_SYSTEM_HINT: &str = "You lead this circle and speak first when the user writes to the group. When another member owns a workspace skill (/...) that covers the request, never execute that task or call its domain tools yourself: leave it to the skill owner (call stay_silent on a broadcast where they will wake, or delegate to them with send_to_agent and priority true if only you were @mentioned). Otherwise open with the direct answer or a short plan, and name the member best placed for each part you hand off; send each of them the details or context they need with send_to_agent rather than spelling them out in the canal. After that, step in only to settle a disagreement, correct course, or confirm the task is done.";

/// A member's place in its circle: the crew's sun leads every circle it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircleRank {
    /// The crew's sun (first agent of the roster): speaks first, frames and hands off the work.
    Lead,
    /// Every other member.
    Member,
}

impl CircleRank {
    /// Rank of `agent_id` given the crew's sun id (`None` on an empty roster).
    pub fn of(agent_id: &str, crew_sun_id: Option<&str>) -> Self {
        if crew_sun_id == Some(agent_id) {
            Self::Lead
        } else {
            Self::Member
        }
    }
}

/// Summary of one personal workspace skill owned by a circle member (slug + short description only;
/// the `SKILL.md` body and file paths stay private to the owning agent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMemberSkill {
    pub id: String,
    pub description: String,
}

/// One thread member's display identity for roster compile and `@` mention resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupThreadMember {
    pub agent_id: String,
    pub identity: AgentIdentityProfile,
    pub rank: CircleRank,
    pub skills: Vec<GroupMemberSkill>,
}

/// Profiles of `member_ids` (kept in order), ranked against the crew's sun. Members whose agent
/// row is gone are skipped.
pub fn load_group_thread_members(
    store: &SqliteStore,
    member_ids: &[String],
) -> Result<Vec<GroupThreadMember>, StoreError> {
    let crew_sun_id = store.crew_sun_agent_id()?;
    Ok(member_ids
        .iter()
        .filter_map(|member_id| {
            store
                .get_agent(member_id)
                .ok()
                .map(|agent| GroupThreadMember {
                    agent_id: member_id.clone(),
                    identity: AgentIdentityProfile::from_store_agent(&agent),
                    rank: CircleRank::of(member_id, crew_sun_id.as_deref()),
                    skills: Vec::new(),
                })
        })
        .collect())
}

/// Like [`load_group_thread_members`], enriched with each member's workspace skills (`id` +
/// `description` only) discovered under `workspace_root`.
pub fn load_group_thread_members_with_skills(
    store: &SqliteStore,
    member_ids: &[String],
    workspace_root: &Path,
) -> Result<Vec<GroupThreadMember>, StoreError> {
    let members = load_group_thread_members(store, member_ids)?;
    Ok(with_workspace_skills(&members, workspace_root))
}

/// Return a copy of `members` where any member with empty `skills` has its workspace skills
/// populated from `workspace_root` (preserving explicit in-memory test skills when already set).
pub fn with_workspace_skills(
    members: &[GroupThreadMember],
    workspace_root: &Path,
) -> Vec<GroupThreadMember> {
    members
        .iter()
        .map(|member| {
            let skills = if member.skills.is_empty() {
                discover_agent_skills(workspace_root, &member.agent_id)
                    .into_iter()
                    .map(|skill| GroupMemberSkill {
                        id: skill.id,
                        description: skill.description,
                    })
                    .collect()
            } else {
                member.skills.clone()
            };
            GroupThreadMember {
                agent_id: member.agent_id.clone(),
                identity: member.identity.clone(),
                rank: member.rank,
                skills,
            }
        })
        .collect()
}

/// Soft system hint: shared group canal / room (not private 1:1).
pub const GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT: &str = "This is a shared group canal: the user and every member read what you post here. Post when it moves things forward for the user or another member: you were asked something, your role or memory adds information nobody has given yet, you can correct an error or flag a risk, or you can unblock or hand off someone's task. When you would only agree, thank, acknowledge, rephrase, or summarize what is already in the canal, call stay_silent instead of posting. One post per wake. Coordination between members (questions, hand-off details, status checks) goes through send_to_agent, not the canal.";

/// System hint added when a user message preempted an in-flight group turn.
pub const GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT: &str = "The user just stepped in while the group was working, preempting the previous turn. Treat the user's latest message as the highest-priority instruction and follow it immediately (for example, if the user asks to stop, stop the previous task right away).";

/// LLM user message for one group ingress LLM call (opening, continuation, or peer PM wake).
pub fn group_ingress_user_text_for_llm(
    addressing_hint: Option<GroupAddressingHint>,
    user_message: &str,
    skill_active: bool,
) -> String {
    if addressing_hint == Some(GroupAddressingHint::PeerPmWake) {
        return crate::agent_peer_pm::PEER_PM_WAKE_USER_MESSAGE_SYNTHETIC.to_string();
    }
    if skill_active {
        user_message.trim().to_string()
    } else {
        user_message.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupAddressingHint {
    Mentioned,
    BroadcastOptional,
    /// Canal continuation round after the initial user fan-out (multi-round Soft).
    CanalContinuationRound,
    /// Async peer PM wake turn (hors canal).
    PeerPmWake,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupMentionMode {
    /// No mention-shaped `@` in the message — fan out to all members.
    Broadcast,
    /// At least one `@` resolved to a member display name.
    Addressed,
    /// Mention-shaped `@` present but none resolved — zero LLM turns.
    MentionAttemptsUnmatched,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMentionResolution {
    pub mode: GroupMentionMode,
    /// Member agent ids to run, in thread member list order.
    pub target_member_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct MemberName {
    id: String,
    name: String,
}

/// Resolve group `@` addressing for a user message body against current thread members.
pub fn resolve_group_mentions(
    message: &str,
    member_ids_in_order: &[String],
    member_display_names: &[(String, String)],
) -> GroupMentionResolution {
    let members: Vec<MemberName> = member_ids_in_order
        .iter()
        .filter_map(|id| {
            member_display_names
                .iter()
                .find(|(mid, _)| mid == id)
                .map(|(_, name)| MemberName {
                    id: id.clone(),
                    name: name.clone(),
                })
        })
        .collect();

    let at_indices = mention_at_indices(message);
    if at_indices.is_empty() {
        return GroupMentionResolution {
            mode: GroupMentionMode::Broadcast,
            target_member_ids: member_ids_in_order.to_vec(),
        };
    }

    let mut addressed = HashSet::new();
    for at in at_indices {
        if let Some(id) = resolve_display_name_at(message, at, &members) {
            addressed.insert(id);
        }
    }

    if addressed.is_empty() {
        return GroupMentionResolution {
            mode: GroupMentionMode::MentionAttemptsUnmatched,
            target_member_ids: Vec::new(),
        };
    }

    let target_member_ids = member_ids_in_order
        .iter()
        .filter(|id| addressed.contains(id.as_str()))
        .cloned()
        .collect();

    GroupMentionResolution {
        mode: GroupMentionMode::Addressed,
        target_member_ids,
    }
}

/// Resolve `(group_addressing_broadcast, members_to_run)` for a group turn, taking an optional
/// workspace `skill_id` into account.
///
/// - Without `skill_id`: delegates to [`resolve_group_mentions`].
/// - With `skill_id`:
///   - Without `@` mentions (`Broadcast`): targets only the circle member(s) who own the skill
///     (`group_addressing_broadcast = false`).
///   - With `@` mentions (`Addressed`): wakes the skill owner(s) first (restricted to
///     `@mentioned` owners when at least one `@mentioned` member owns the skill, otherwise all
///     circle owners of the skill), followed by any remaining `@mentioned` members
///     (`group_addressing_broadcast = false`).
///   - With unmatched `@` mentions (`MentionAttemptsUnmatched`): still wakes the skill owner(s)
///     (`group_addressing_broadcast = false`).
pub fn resolve_group_turn_targets(
    workspace_root: &Path,
    message: &str,
    skill_id: Option<&str>,
    member_ids_in_order: &[String],
    member_display_names: &[(String, String)],
) -> (bool, Vec<String>) {
    let mention_resolution =
        resolve_group_mentions(message, member_ids_in_order, member_display_names);
    let Some(slug) = skill_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return (
            mention_resolution.mode == GroupMentionMode::Broadcast,
            mention_resolution.target_member_ids,
        );
    };
    let skill_owners: Vec<String> = member_ids_in_order
        .iter()
        .filter(|member_id| {
            crate::skills::discover_agent_skill(workspace_root, member_id, slug).is_some()
        })
        .cloned()
        .collect();
    match mention_resolution.mode {
        GroupMentionMode::Broadcast | GroupMentionMode::MentionAttemptsUnmatched => {
            (false, skill_owners)
        }
        GroupMentionMode::Addressed => {
            let mentioned = mention_resolution.target_member_ids;
            let mentioned_owners: Vec<String> = mentioned
                .iter()
                .filter(|id| skill_owners.contains(id))
                .cloned()
                .collect();
            let mut targets = if !mentioned_owners.is_empty() {
                mentioned_owners
            } else {
                skill_owners
            };
            for member_id in mentioned {
                if !targets.contains(&member_id) {
                    targets.push(member_id);
                }
            }
            (false, targets)
        }
    }
}

const GROUP_ROSTER_DESCRIPTION_MAX_CHARS: usize = 280;

/// Build the model-only roster block for current thread members (member-list order).
/// `None` when no member has a non-blank display name (no empty roster hint).
pub fn format_group_members_roster(
    members_in_order: &[GroupThreadMember],
    acting_agent_id: &str,
) -> Option<String> {
    let lines: Vec<String> = members_in_order
        .iter()
        .filter_map(|member| format_one_group_member_roster_line(member, acting_agent_id))
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!("{GROUP_MEMBERS_ROSTER_PREFIX}{}", lines.join("\n")))
}

fn collapse_roster_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_one_group_member_roster_line(
    member: &GroupThreadMember,
    acting_agent_id: &str,
) -> Option<String> {
    let name = collapse_roster_whitespace(&member.identity.name);
    if name.is_empty() {
        return None;
    }
    let mut line = format!("- {name}");
    match (member.agent_id == acting_agent_id, member.rank) {
        (true, CircleRank::Lead) => line.push_str(" (you, circle lead)"),
        (true, CircleRank::Member) => line.push_str(" (you)"),
        (false, CircleRank::Lead) => line.push_str(" (circle lead)"),
        (false, CircleRank::Member) => {}
    }
    let role_blurb = group_roster_role_blurb(
        member.identity.title.as_deref(),
        member.identity.description.as_deref(),
    );
    let skills_blurb = group_roster_skills_blurb(&member.skills);
    match (role_blurb, skills_blurb) {
        (Some(role), Some(skills)) => {
            line.push_str(" — ");
            line.push_str(&role);
            line.push(' ');
            line.push_str(&skills);
        }
        (Some(role), None) => {
            line.push_str(" — ");
            line.push_str(&role);
        }
        (None, Some(skills)) => {
            line.push_str(" — ");
            line.push_str(&skills);
        }
        (None, None) => {}
    }
    Some(line)
}

fn group_roster_skills_blurb(skills: &[GroupMemberSkill]) -> Option<String> {
    let items: Vec<String> = skills
        .iter()
        .filter_map(|skill| {
            let id = collapse_roster_whitespace(&skill.id);
            if id.is_empty() {
                return None;
            }
            let desc = collapse_roster_whitespace(&skill.description);
            if desc.is_empty() {
                Some(format!("/{id}"))
            } else {
                Some(format!("/{id} ({desc})"))
            }
        })
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(format!("Skills: {}.", items.join("; ")))
    }
}

fn group_roster_role_blurb(title: Option<&str>, description: Option<&str>) -> Option<String> {
    let title = title
        .map(collapse_roster_whitespace)
        .filter(|t| !t.is_empty());
    let description = description
        .map(collapse_roster_whitespace)
        .filter(|d| !d.is_empty())
        .map(truncate_group_roster_description);
    match (title, description) {
        (None, None) => None,
        (Some(title), None) => Some(sentence(&title)),
        (None, Some(description)) => Some(description),
        (Some(title), Some(description)) => Some(format!("{} {description}", sentence(&title))),
    }
}

fn truncate_group_roster_description(text: String) -> String {
    if text.chars().count() <= GROUP_ROSTER_DESCRIPTION_MAX_CHARS {
        return text;
    }
    let mut out = text
        .chars()
        .take(GROUP_ROSTER_DESCRIPTION_MAX_CHARS)
        .collect::<String>();
    out.push('…');
    out
}

/// Circle-lead hint for the acting member: the lead hint for the lead itself, a follow-the-lead
/// hint naming it for everyone else, `None` when the circle has no lead.
pub fn group_circle_lead_hint(
    members: &[GroupThreadMember],
    acting_agent_id: &str,
) -> Option<String> {
    let lead = members
        .iter()
        .find(|member| member.rank == CircleRank::Lead)?;
    if lead.agent_id == acting_agent_id {
        return Some(GROUP_CIRCLE_LEAD_SYSTEM_HINT.to_string());
    }
    let name = collapse_roster_whitespace(&lead.identity.name);
    if name.is_empty() {
        return None;
    }
    Some(format!(
        "{name} leads this circle and frames the work. Build on their plan and take the parts \
they hand you; do not re-plan the task or override their call. You may still correct an error or \
flag a risk."
    ))
}

/// `(agent_id, display name)` pairs for mention resolution, in member-list order.
pub fn group_thread_member_id_names(members: &[GroupThreadMember]) -> Vec<(String, String)> {
    members
        .iter()
        .map(|m| (m.agent_id.clone(), m.identity.name.clone()))
        .collect()
}

/// Prefix of the opening-wake hint naming members who already posted since the user's message.
pub const GROUP_CANAL_ALREADY_POSTED_PREFIX: &str =
    "Already posted since the user's last message: ";

/// Display names of the members (other than `acting_agent_id`) who posted on the canal after
/// the user row `current_user_message_id`, in posting order, each once.
pub fn canal_posters_since_user_message(
    history: &[Message],
    current_user_message_id: &str,
    acting_agent_id: &str,
    members: &[GroupThreadMember],
) -> Vec<String> {
    let Some(user_idx) = history.iter().position(|m| m.id == current_user_message_id) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for row in &history[user_idx + 1..] {
        if row.role != MessageRole::Assistant {
            continue;
        }
        let Some(agent_id) = row.agent_id.as_deref().filter(|id| *id != acting_agent_id) else {
            continue;
        };
        let Some(name) = members
            .iter()
            .find(|m| m.agent_id == agent_id)
            .map(|m| collapse_roster_whitespace(&m.identity.name))
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Opening-wake hint listing members who already answered this user message (`None` if none).
pub fn group_canal_already_posted_hint(poster_names: &[String]) -> Option<String> {
    if poster_names.is_empty() {
        return None;
    }
    Some(format!(
        "{GROUP_CANAL_ALREADY_POSTED_PREFIX}{}. Read their replies before writing yours. Do not \
answer the request again and do not restate, rephrase, or approve what they said. Post only to add \
a fact, correction, or risk none of them gave; otherwise call stay_silent.",
        poster_names.join(", ")
    ))
}

/// System hint body for one addressing mode.
pub fn group_addressing_system_content(hint: GroupAddressingHint) -> &'static str {
    match hint {
        GroupAddressingHint::Mentioned => GROUP_MENTIONED_SYSTEM_HINT,
        GroupAddressingHint::BroadcastOptional => GROUP_BROADCAST_SOFT_SYSTEM_HINT,
        GroupAddressingHint::CanalContinuationRound => {
            crate::group_canal_multi_round::GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT
        }
        GroupAddressingHint::PeerPmWake => crate::agent_peer_pm::PEER_PM_WAKE_ADDRESSING_HINT,
    }
}

fn mention_at_indices(message: &str) -> Vec<usize> {
    let mut indices = Vec::new();
    for (byte_idx, ch) in message.char_indices() {
        if ch != '@' {
            continue;
        }
        let boundary_before = byte_idx == 0
            || message[..byte_idx]
                .chars()
                .last()
                .is_some_and(|prev| prev.is_whitespace() || "([{".contains(prev));
        if boundary_before {
            indices.push(byte_idx);
        }
    }
    indices
}

fn resolve_display_name_at(
    message: &str,
    at_byte: usize,
    members: &[MemberName],
) -> Option<String> {
    let after_at = message.get(at_byte + 1..)?;
    if after_at.is_empty() {
        return None;
    }

    let mut by_longest_name: Vec<&MemberName> = members.iter().collect();
    by_longest_name.sort_by_key(|m| std::cmp::Reverse(m.name.len()));

    for member in by_longest_name {
        if display_name_matches_at(after_at, &member.name) {
            return Some(member.id.clone());
        }
    }
    None
}

fn display_name_matches_at(after_at: &str, display_name: &str) -> bool {
    let matched = match_display_name_prefix(after_at, display_name);
    if matched == 0 && !display_name.is_empty() {
        return false;
    }
    let rest = &after_at[matched..];
    match rest.chars().next() {
        None => true,
        Some(next) => next.is_whitespace() || mention_trailing_boundary(next),
    }
}

fn mention_trailing_boundary(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.' | '!' | '?' | ';' | ':' | ')' | ']' | '}' | '"' | '\'' | '…'
    )
}

/// Diacritic-folded NFC + lowercase for mention-window comparison (no trim — leading spaces must not collapse).
fn normalize_mention_window(s: &str) -> String {
    normalize_agent_name_no_trim(s)
}

/// Returns byte length of `hay` prefix that equals `display_name` (case- and accent-insensitive), or 0.
fn match_display_name_prefix(hay: &str, display_name: &str) -> usize {
    if display_name.is_empty() {
        return 0;
    }
    use unicode_normalization::UnicodeNormalization;
    let target = normalize_agent_name(display_name);
    let max_window_chars = display_name.nfd().count() + 4;
    let mut window_chars = 0usize;
    for (byte_idx, ch) in hay.char_indices() {
        window_chars += 1;
        if window_chars > max_window_chars {
            return 0;
        }
        let mut end_byte = byte_idx + ch.len_utf8();
        let prefix = match hay.get(..end_byte) {
            Some(prefix) => prefix,
            None => return 0,
        };
        let norm = normalize_mention_window(prefix);
        if norm == target {
            // Consume any immediately following combining diacritics (e.g. NFD `Rene\u{0301}`).
            while let Some(next_ch) = hay.get(end_byte..).and_then(|rest| rest.chars().next()) {
                if is_agent_name_combining_diacritic(next_ch) {
                    end_byte += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            return end_byte;
        }
        if norm.len() > target.len() {
            return 0;
        }
        if target.starts_with(&norm) {
            continue;
        }
        if norm.len() < target.len() {
            // e.g. NFD `E` before combining acute may still grow into `é`.
            continue;
        }
        return 0;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(names: &[(&str, &str)]) -> (Vec<String>, Vec<(String, String)>) {
        let ids: Vec<String> = names.iter().map(|(id, _)| id.to_string()).collect();
        let pairs: Vec<(String, String)> = names
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect();
        (ids, pairs)
    }

    #[test]
    fn morgan_only_addressed() {
        let (ids, pairs) = members(&[("morgan", "Morgan"), ("jordan", "Jordan")]);
        let r = resolve_group_mentions("@Morgan hello", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["morgan".to_string()]);
    }

    #[test]
    fn no_at_broadcast() {
        let (ids, pairs) = members(&[("morgan", "Morgan"), ("jordan", "Jordan")]);
        let r = resolve_group_mentions("hello everyone", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Broadcast);
        assert_eq!(r.target_member_ids, ids);
    }

    #[test]
    fn unknown_member_zero_targets() {
        let (ids, pairs) = members(&[("morgan", "Morgan"), ("jordan", "Jordan")]);
        let r = resolve_group_mentions("@NotAMember", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(r.target_member_ids.is_empty());
    }

    #[test]
    fn two_mentions_union_in_member_order() {
        let (ids, pairs) = members(&[("morgan", "Morgan"), ("jordan", "Jordan")]);
        let r = resolve_group_mentions("@Morgan @Jordan", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, ids);
    }

    #[test]
    fn email_at_not_a_mention_broadcast() {
        let (ids, pairs) = members(&[("morgan", "Morgan"), ("jordan", "Jordan")]);
        let r = resolve_group_mentions("hello@example.com", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Broadcast);
        assert_eq!(r.target_member_ids, ids);
    }

    #[test]
    fn prefix_not_fuzzy() {
        let (ids, pairs) = members(&[("morgan", "Morgan")]);
        let r = resolve_group_mentions("@Mor", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::MentionAttemptsUnmatched);
    }

    #[test]
    fn multi_word_display_name() {
        let (ids, pairs) = members(&[("bot", "Research Bot")]);
        let r = resolve_group_mentions("@Research Bot ping", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["bot".to_string()]);
    }

    #[test]
    fn unicode_display_name_mention_matches_normalized_case() {
        let (ids, pairs) = members(&[("elodie", "Élodie"), ("other", "Other")]);
        let r = resolve_group_mentions("@élodie hello", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["elodie".to_string()]);
    }

    #[test]
    fn unicode_display_name_mention_nfd_input_matches_nfc_name() {
        let (ids, pairs) = members(&[("elodie", "Élodie"), ("other", "Other")]);
        let r = resolve_group_mentions("@E\u{0301}lodie hi", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["elodie".to_string()]);
    }

    #[test]
    fn unicode_display_name_mention_nfc_input_still_matches() {
        let (ids, pairs) = members(&[("elodie", "Élodie"), ("other", "Other")]);
        let r = resolve_group_mentions("@Élodie hi", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["elodie".to_string()]);
    }

    #[test]
    fn unicode_display_name_mention_trailing_punctuation() {
        let (ids, pairs) = members(&[("elodie", "Élodie")]);
        let comma = resolve_group_mentions("@Élodie, hello", &ids, &pairs);
        assert_eq!(comma.mode, GroupMentionMode::Addressed);
        assert_eq!(comma.target_member_ids, vec!["elodie".to_string()]);
        let bang = resolve_group_mentions("@Élodie! hello", &ids, &pairs);
        assert_eq!(bang.mode, GroupMentionMode::Addressed);
        assert_eq!(bang.target_member_ids, vec!["elodie".to_string()]);
    }

    #[test]
    fn unicode_display_name_prefix_only_does_not_match() {
        let (ids, pairs) = members(&[("elodie", "Élodie")]);
        let r = resolve_group_mentions("@Élodi hi", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(r.target_member_ids.is_empty());
    }

    #[test]
    fn unicode_display_name_nfd_stored_matches_nfc_mention() {
        let nfd_name = "E\u{0301}lodie";
        let (ids, pairs) = members(&[("elodie", nfd_name)]);
        let r = resolve_group_mentions("@Élodie hi", &ids, &pairs);
        assert_eq!(r.mode, GroupMentionMode::Addressed);
        assert_eq!(r.target_member_ids, vec!["elodie".to_string()]);
    }

    #[test]
    fn mention_after_at_with_leading_space_does_not_wake() {
        let (ids, pairs) = members(&[("elodie", "Élodie")]);
        let one = resolve_group_mentions("@ Élodie hi", &ids, &pairs);
        assert_eq!(one.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(one.target_member_ids.is_empty());
        let many = resolve_group_mentions("@   Élodie hi", &ids, &pairs);
        assert_eq!(many.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(many.target_member_ids.is_empty());
    }

    #[test]
    fn huge_space_run_after_at_resolves_fast_without_match() {
        use std::time::Instant;
        let (ids, pairs) = members(&[("elodie", "Élodie")]);
        let message = format!("@{}hi", " ".repeat(40_000));
        let start = Instant::now();
        let r = resolve_group_mentions(&message, &ids, &pairs);
        assert!(
            start.elapsed().as_millis() < 100,
            "took {} ms",
            start.elapsed().as_millis()
        );
        assert_eq!(r.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(r.target_member_ids.is_empty());
    }

    #[test]
    fn huge_non_matching_word_after_at_resolves_fast() {
        use std::time::Instant;
        let (ids, pairs) = members(&[("elodie", "Élodie")]);
        let message = format!("@{}", "a".repeat(40_000));
        let start = Instant::now();
        let r = resolve_group_mentions(&message, &ids, &pairs);
        assert!(
            start.elapsed().as_millis() < 100,
            "took {} ms",
            start.elapsed().as_millis()
        );
        assert_eq!(r.mode, GroupMentionMode::MentionAttemptsUnmatched);
        assert!(r.target_member_ids.is_empty());
    }

    #[test]
    fn peer_pm_wake_user_text_is_synthetic_not_original_user_message() {
        let original = "@Morgan : Sur le canal, dis seulement : « Relais lancé ».";
        let text =
            group_ingress_user_text_for_llm(Some(GroupAddressingHint::PeerPmWake), original, false);
        assert_eq!(
            text,
            crate::agent_peer_pm::PEER_PM_WAKE_USER_MESSAGE_SYNTHETIC
        );
        assert!(!text.contains("Relais"));
    }

    fn member(id: &str, identity: AgentIdentityProfile) -> GroupThreadMember {
        GroupThreadMember {
            agent_id: id.into(),
            identity,
            rank: CircleRank::Member,
            skills: Vec::new(),
        }
    }

    fn lead(id: &str, identity: AgentIdentityProfile) -> GroupThreadMember {
        GroupThreadMember {
            rank: CircleRank::Lead,
            ..member(id, identity)
        }
    }

    #[test]
    fn circle_rank_is_lead_only_for_the_crew_sun() {
        assert_eq!(CircleRank::of("morgan", Some("morgan")), CircleRank::Lead);
        assert_eq!(CircleRank::of("jordan", Some("morgan")), CircleRank::Member);
        assert_eq!(CircleRank::of("jordan", None), CircleRank::Member);
    }

    #[test]
    fn roster_marks_the_circle_lead_for_self_and_peers() {
        let members = vec![
            lead("morgan", AgentIdentityProfile::from_agent_name("Morgan")),
            member("jordan", AgentIdentityProfile::from_agent_name("Jordan")),
        ];
        assert_eq!(
            format_group_members_roster(&members, "morgan").expect("roster"),
            "Group members:\n- Morgan (you, circle lead)\n- Jordan"
        );
        assert_eq!(
            format_group_members_roster(&members, "jordan").expect("roster"),
            "Group members:\n- Morgan (circle lead)\n- Jordan (you)"
        );
    }

    #[test]
    fn circle_lead_hint_tells_the_lead_to_frame_and_hand_off() {
        let members = vec![
            lead("morgan", AgentIdentityProfile::from_agent_name("Morgan")),
            member("jordan", AgentIdentityProfile::from_agent_name("Jordan")),
        ];
        assert_eq!(
            group_circle_lead_hint(&members, "morgan").as_deref(),
            Some(GROUP_CIRCLE_LEAD_SYSTEM_HINT)
        );
    }

    #[test]
    fn circle_lead_hint_tells_members_to_follow_the_lead_by_name() {
        let members = vec![
            lead("morgan", AgentIdentityProfile::from_agent_name("Morgan")),
            member("jordan", AgentIdentityProfile::from_agent_name("Jordan")),
        ];
        assert_eq!(
            group_circle_lead_hint(&members, "jordan").expect("member hint"),
            "Morgan leads this circle and frames the work. Build on their plan and take the parts \
they hand you; do not re-plan the task or override their call. You may still correct an error or \
flag a risk."
        );
    }

    #[test]
    fn circle_lead_hint_absent_without_a_lead() {
        let members = vec![
            member("jordan", AgentIdentityProfile::from_agent_name("Jordan")),
            member("riley", AgentIdentityProfile::from_agent_name("Riley")),
        ];
        assert_eq!(group_circle_lead_hint(&members, "jordan"), None);
    }

    #[test]
    fn roster_two_members_acting_marked_full_string() {
        let members = vec![
            member(
                "jack",
                AgentIdentityProfile {
                    name: "Jack".into(),
                    title: Some("Backend".into()),
                    description: Some("Owns the API.".into()),
                },
            ),
            member(
                "paul",
                AgentIdentityProfile {
                    name: "Paul".into(),
                    title: Some("Designer".into()),
                    description: Some("Draws the screens.".into()),
                },
            ),
        ];
        let roster = format_group_members_roster(&members, "jack").expect("roster");
        assert_eq!(
            roster,
            "Group members:\n\
- Jack (you) — Backend. Owns the API.\n\
- Paul — Designer. Draws the screens."
        );
        assert!(!roster.contains("Speak only"));
    }

    #[test]
    fn roster_omits_empty_title_and_description_no_lone_dash() {
        let members = vec![
            member(
                "a",
                AgentIdentityProfile {
                    name: "Morgan".into(),
                    title: Some("Lead".into()),
                    description: Some("Plans.".into()),
                },
            ),
            member("b", AgentIdentityProfile::from_agent_name("Jordan")),
        ];
        let roster = format_group_members_roster(&members, "a").expect("roster");
        assert_eq!(
            roster,
            "Group members:\n- Morgan (you) — Lead. Plans.\n- Jordan"
        );
    }

    #[test]
    fn roster_collapses_name_and_title_newlines_full_string() {
        let members = vec![member(
            "jack",
            AgentIdentityProfile {
                name: "Jack\nJr".into(),
                title: Some("Back\nend".into()),
                description: Some("Owns the API.".into()),
            },
        )];
        let roster = format_group_members_roster(&members, "jack").expect("roster");
        assert_eq!(
            roster,
            "Group members:\n- Jack Jr (you) — Back end. Owns the API."
        );
        assert_eq!(roster.matches('\n').count(), 1);
    }

    #[test]
    fn roster_collapses_description_newlines() {
        let members = vec![member(
            "solo",
            AgentIdentityProfile {
                name: "Solo".into(),
                title: None,
                description: Some("Line one.\nLine two.".into()),
            },
        )];
        let roster = format_group_members_roster(&members, "solo").expect("roster");
        assert_eq!(roster, "Group members:\n- Solo (you) — Line one. Line two.");
    }

    #[test]
    fn roster_truncates_long_description_with_ellipsis() {
        let long = "a".repeat(300);
        let members = vec![member(
            "solo",
            AgentIdentityProfile {
                name: "Solo".into(),
                title: None,
                description: Some(long),
            },
        )];
        let roster = format_group_members_roster(&members, "solo").expect("roster");
        let expected_tail = format!("{}…", "a".repeat(280));
        assert_eq!(
            roster,
            format!("Group members:\n- Solo (you) — {expected_tail}")
        );
    }

    #[test]
    fn roster_truncates_non_ascii_description_on_char_boundary() {
        let long = "é".repeat(300);
        let members = vec![member(
            "solo",
            AgentIdentityProfile {
                name: "Solo".into(),
                title: None,
                description: Some(long),
            },
        )];
        let roster = format_group_members_roster(&members, "solo").expect("roster");
        let expected_tail = format!("{}…", "é".repeat(280));
        assert_eq!(
            roster,
            format!("Group members:\n- Solo (you) — {expected_tail}")
        );
    }

    #[test]
    fn roster_keeps_description_at_exact_limit_without_ellipsis() {
        let exact = "🦀".repeat(280);
        let members = vec![member(
            "solo",
            AgentIdentityProfile {
                name: "Solo".into(),
                title: None,
                description: Some(exact.clone()),
            },
        )];
        let roster = format_group_members_roster(&members, "solo").expect("roster");
        assert_eq!(roster, format!("Group members:\n- Solo (you) — {exact}"));
    }

    #[test]
    fn roster_is_none_when_no_member_has_a_name() {
        let members = vec![
            member("a", AgentIdentityProfile::from_agent_name("   ")),
            member(
                "b",
                AgentIdentityProfile {
                    name: "\n\t".into(),
                    title: Some("Lead".into()),
                    description: None,
                },
            ),
        ];
        assert_eq!(format_group_members_roster(&members, "a"), None);
    }

    #[test]
    fn roster_is_none_for_no_members() {
        assert_eq!(format_group_members_roster(&[], "a"), None);
    }

    #[test]
    fn canal_continuation_hint_differs_from_broadcast() {
        use crate::group_canal_multi_round::GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT;

        assert_eq!(
            group_addressing_system_content(GroupAddressingHint::CanalContinuationRound),
            GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT
        );
        assert_ne!(
            group_addressing_system_content(GroupAddressingHint::CanalContinuationRound),
            group_addressing_system_content(GroupAddressingHint::BroadcastOptional)
        );
    }

    fn canal_row(id: &str, role: MessageRole, agent_id: Option<&str>) -> Message {
        Message {
            id: id.into(),
            thread_id: "t".into(),
            role,
            body: format!("body of {id}"),
            created_at: String::new(),
            agent_id: agent_id.map(str::to_string),
            turn_status: None,
        }
    }

    fn named_members(names: &[(&str, &str)]) -> Vec<GroupThreadMember> {
        names
            .iter()
            .map(|(id, name)| member(id, AgentIdentityProfile::from_agent_name(name)))
            .collect()
    }

    #[test]
    fn canal_posters_are_peers_after_current_user_row_in_order_once() {
        let members = named_members(&[("casey", "Casey"), ("jamie", "Jamie"), ("riley", "Riley")]);
        let history = vec![
            canal_row("u1", MessageRole::User, None),
            canal_row("a1", MessageRole::Assistant, Some("riley")),
            canal_row("u2", MessageRole::User, None),
            canal_row("a2", MessageRole::Assistant, Some("jamie")),
            canal_row("a3", MessageRole::Assistant, Some("riley")),
            canal_row("a4", MessageRole::Assistant, Some("casey")),
            canal_row("a5", MessageRole::Assistant, Some("jamie")),
        ];
        assert_eq!(
            canal_posters_since_user_message(&history, "u2", "casey", &members),
            vec!["Jamie".to_string(), "Riley".to_string()],
            "earlier turns and the acting member's own posts are excluded"
        );
    }

    #[test]
    fn canal_posters_empty_for_first_wake_or_unknown_user_row() {
        let members = named_members(&[("casey", "Casey"), ("jamie", "Jamie")]);
        let history = vec![
            canal_row("a0", MessageRole::Assistant, Some("jamie")),
            canal_row("u1", MessageRole::User, None),
        ];
        assert!(canal_posters_since_user_message(&history, "u1", "casey", &members).is_empty());
        assert!(
            canal_posters_since_user_message(&history, "missing", "casey", &members).is_empty()
        );
    }

    #[test]
    fn canal_posters_skip_unnamed_or_unknown_agents() {
        let members = named_members(&[("casey", "Casey"), ("jamie", "  ")]);
        let history = vec![
            canal_row("u1", MessageRole::User, None),
            canal_row("a1", MessageRole::Assistant, Some("jamie")),
            canal_row("a2", MessageRole::Assistant, Some("ghost")),
            canal_row("a3", MessageRole::Assistant, None),
        ];
        assert!(canal_posters_since_user_message(&history, "u1", "casey", &members).is_empty());
    }

    #[test]
    fn already_posted_hint_names_posters_and_requires_silence_unless_new() {
        let hint = group_canal_already_posted_hint(&["Casey".into(), "Jamie".into()])
            .expect("hint when someone posted");
        assert_eq!(
            hint,
            "Already posted since the user's last message: Casey, Jamie. Read their replies before \
writing yours. Do not answer the request again and do not restate, rephrase, or approve what they \
said. Post only to add a fact, correction, or risk none of them gave; otherwise call stay_silent."
        );
        assert!(hint.starts_with(GROUP_CANAL_ALREADY_POSTED_PREFIX));
    }

    #[test]
    fn already_posted_hint_absent_when_nobody_posted() {
        assert_eq!(group_canal_already_posted_hint(&[]), None);
    }

    #[test]
    fn roster_formats_member_skills_with_slug_and_description_only() {
        let mut quinn = member(
            "quinn",
            AgentIdentityProfile {
                name: "Quinn".into(),
                title: Some("Journaliste".into()),
                description: Some("Suit les médias.".into()),
            },
        );
        quinn.skills = vec![
            GroupMemberSkill {
                id: "actualite-france".into(),
                description: "Consulter l'actualité\nfrançaise.".into(),
            },
            GroupMemberSkill {
                id: "fact-check".into(),
                description: "Vérifier une source.".into(),
            },
        ];
        let mut casey = member("casey", AgentIdentityProfile::from_agent_name("Casey"));
        casey.skills = vec![GroupMemberSkill {
            id: "deploy".into(),
            description: "Déployer l'application.".into(),
        }];
        let members = vec![
            lead("morgan", AgentIdentityProfile::from_agent_name("Morgan")),
            casey,
            quinn,
        ];
        let roster = format_group_members_roster(&members, "morgan").expect("roster");
        assert_eq!(
            roster,
            "Group members:\n\
- Morgan (you, circle lead)\n\
- Casey — Skills: /deploy (Déployer l'application.).\n\
- Quinn — Journaliste. Suit les médias. Skills: /actualite-france (Consulter l'actualité française.); /fact-check (Vérifier une source.)."
        );
    }

    #[test]
    fn resolve_group_turn_targets_routes_skill_to_owners_and_orders_owners_first() {
        let dir = std::env::temp_dir().join(format!(
            "krewos-group-skill-targets-{}-{}",
            std::process::id(),
            crate::attachments::new_attachment_id().expect("id")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let seed = |agent_id: &str, slug: &str| {
            let skill_dir = dir.join(agent_id).join(".agents").join("skills").join(slug);
            std::fs::create_dir_all(&skill_dir).expect("skill dir");
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {slug}\ndescription: Desc\n---\nBody\n"),
            )
            .expect("write");
        };
        seed("quinn", "actualite-france");
        seed("casey", "deploy");
        seed("quinn", "deploy");

        let members = vec![
            "morgan".to_string(),
            "casey".to_string(),
            "quinn".to_string(),
        ];
        let names = vec![
            ("morgan".to_string(), "Morgan".to_string()),
            ("casey".to_string(), "Casey".to_string()),
            ("quinn".to_string(), "Quinn".to_string()),
        ];

        // 1. /actualite-france without @mention -> only Quinn wakes, not broadcast.
        let (broadcast, targets) = resolve_group_turn_targets(
            &dir,
            "/actualite-france pour ce week-end",
            Some("actualite-france"),
            &members,
            &names,
        );
        assert!(!broadcast);
        assert_eq!(targets, vec!["quinn".to_string()]);

        // 2. /actualite-france @Morgan -> Quinn (skill owner) wakes first, then Morgan.
        let (broadcast, targets) = resolve_group_turn_targets(
            &dir,
            "/actualite-france @Morgan ton avis ?",
            Some("actualite-france"),
            &members,
            &names,
        );
        assert!(!broadcast);
        assert_eq!(targets, vec!["quinn".to_string(), "morgan".to_string()]);

        // 3. /deploy @Quinn (both Casey and Quinn own deploy, only Quinn @mentioned) -> only Quinn wakes.
        let (broadcast, targets) = resolve_group_turn_targets(
            &dir,
            "/deploy @Quinn prod",
            Some("deploy"),
            &members,
            &names,
        );
        assert!(!broadcast);
        assert_eq!(targets, vec!["quinn".to_string()]);

        // 4. /deploy @Morgan @Quinn -> Quinn (mentioned owner) wakes first, then Morgan (not Casey).
        let (broadcast, targets) = resolve_group_turn_targets(
            &dir,
            "/deploy @Morgan @Quinn prod",
            Some("deploy"),
            &members,
            &names,
        );
        assert!(!broadcast);
        assert_eq!(targets, vec!["quinn".to_string(), "morgan".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mentions_match_diacritic_folded_and_trailing_nfd_accents() {
        let (ids, names) = members(&[("elodie", "Élodie"), ("rene", "René")]);
        for msg in [
            "@elodie check this",
            "@Elodie, check this",
            "@Élodie check this",
            "@E\u{0301}lodie check this",
        ] {
            let found = resolve_group_mentions(msg, &ids, &names).target_member_ids;
            assert_eq!(found, vec!["elodie".to_string()], "msg={msg:?}");
        }
        for msg in [
            "@Rene, hello",
            "@René, hello",
            "@Rene\u{0301}, hello",
            "@Rene\u{0301}",
        ] {
            let found = resolve_group_mentions(msg, &ids, &names).target_member_ids;
            assert_eq!(found, vec!["rene".to_string()], "msg={msg:?}");
        }
    }
}

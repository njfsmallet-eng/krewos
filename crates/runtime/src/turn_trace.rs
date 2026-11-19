//! Structured tracing for `POST /api/turns` ingress (terminal DEBUG).
//!
//! Never log message bodies, API keys, or unredacted upstream payloads.

use std::sync::atomic::{AtomicUsize, Ordering};

use tracing::Level;

use crate::agent_loop::OneTurnOutcome;

/// Env var: when `1`, default log filter includes `krewos_runtime=debug` (unless `RUST_LOG` is set).
pub const KREWOS_DEBUG_ENV: &str = "KREWOS_DEBUG";

const UPSTREAM_DETAIL_MAX_LEN: usize = 120;
const TURN_END_UPSTREAM_DETAIL_MAX_SCALARS: usize = 512;

static TURN_ID_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// Correlates all log lines for one ingress invocation.
#[derive(Debug)]
pub struct TurnTrace {
    turn_id: String,
    llm_invocations: AtomicUsize,
}

/// Distinguishes why an LLM call ran (canal opening vs nested peer-PM priority wake).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmWakePhase {
    AgentDm,
    GroupCanalOpening,
    GroupCanalContinuation,
    GroupPeerPmPriority,
}

impl LlmWakePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentDm => "agent_dm",
            Self::GroupCanalOpening => "group_canal_opening",
            Self::GroupCanalContinuation => "group_canal_continuation",
            Self::GroupPeerPmPriority => "group_peer_pm_priority",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
    Agent,
    Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupCanalStopReason {
    Quiescence,
    CapReached,
    UserPreempted,
}

/// Stable wire-style HTTP outcome label for `turn.end` (matches JSON snake_case variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpTurnOutcome {
    Completed,
    RefusedMissingByok,
    RefusedProviderUnauthorized,
    FailedUpstream,
    RefusedSkillNotFound,
    StorePrecondition,
    Persist,
    TurnInProgress,
    RuntimeBusy,
}

impl HttpTurnOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::RefusedMissingByok => "refused_missing_byok",
            Self::RefusedProviderUnauthorized => "refused_provider_unauthorized",
            Self::FailedUpstream => "failed_upstream",
            Self::RefusedSkillNotFound => "refused_skill_not_found",
            Self::StorePrecondition => "store_precondition",
            Self::Persist => "persist",
            Self::TurnInProgress => "turn_in_progress",
            Self::RuntimeBusy => "runtime_busy",
        }
    }
}

/// Stable code for per-LLM `turn.llm` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmTraceOutcome {
    Completed,
    Silent,
    RefusedMissingByok,
    RefusedProvider,
    FailedUpstream,
}

impl LlmTraceOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Silent => "silent",
            Self::RefusedMissingByok => "refused_missing_byok",
            Self::RefusedProvider => "refused_provider",
            Self::FailedUpstream => "failed_upstream",
        }
    }
}

/// Terminal DEBUG for one tool invocation (`turn.tool`).
pub fn log_tool_call_with_turn_id(
    turn_id: &str,
    agent_id: &str,
    call_id: &str,
    tool_name: &str,
    status: &'static str,
    refuse_reason: &'static str,
    ok: Option<bool>,
) {
    tracing::event!(
        Level::DEBUG,
        turn_id,
        agent_id,
        call_id,
        tool_name,
        status,
        refuse_reason,
        ok,
        "turn.tool"
    );
}

/// `true` only for `1`, `true`, or `TRUE`; any other value (including `0`) keeps debug off.
fn debug_flag_enabled(value: Option<&str>) -> bool {
    matches!(value, Some("1") | Some("true") | Some("TRUE"))
}

/// `KREWOS_DEBUG` toggle shared by tracing and MCP stdio child stderr.
pub fn krewos_debug_enabled() -> bool {
    debug_flag_enabled(std::env::var(KREWOS_DEBUG_ENV).ok().as_deref())
}

/// Default `tracing_subscriber` filter (honours `RUST_LOG`, then `KREWOS_DEBUG`).
pub fn subscriber_env_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if krewos_debug_enabled() {
            tracing_subscriber::EnvFilter::new("krewos_runtime=debug,info")
        } else {
            tracing_subscriber::EnvFilter::new("krewos_runtime=info,info")
        }
    })
}

pub fn new_turn_id() -> String {
    let n = TURN_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("turn-{n}")
}

/// Bump the in-process turn id counter so newly allocated `turn-N` ids never collide with
/// durable `turns.id` rows loaded from SQLite across restarts.
pub fn seed_turn_id_counter(min_next: u64) {
    let target = usize::try_from(min_next.max(1)).unwrap_or(usize::MAX);
    TURN_ID_COUNTER.fetch_max(target, Ordering::SeqCst);
}

impl Default for TurnTrace {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnTrace {
    pub fn new() -> Self {
        Self::with_turn_id(new_turn_id())
    }

    pub fn with_turn_id(turn_id: String) -> Self {
        Self {
            turn_id,
            llm_invocations: AtomicUsize::new(0),
        }
    }

    pub fn id(&self) -> &str {
        &self.turn_id
    }

    /// Copy turn correlation for a detached DM turn task (same `turn_id`, fresh invocation counter).
    pub fn clone_for_detached_task(&self) -> Self {
        Self {
            turn_id: self.turn_id.clone(),
            llm_invocations: AtomicUsize::new(self.llm_invocation_count()),
        }
    }

    pub fn llm_invocation_count(&self) -> usize {
        self.llm_invocations.load(Ordering::Relaxed)
    }

    fn record_llm_invocation(&self) {
        self.llm_invocations.fetch_add(1, Ordering::Relaxed);
    }

    /// After find-or-create: wire `thread_id` on ingress may be empty while DM exists.
    pub fn log_agent_dm_resolved(&self, agent_id: &str, dm_thread_id: &str) {
        tracing::event!(
            Level::INFO,
            turn_id = self.turn_id.as_str(),
            agent_id,
            dm_thread_id,
            "turn.dm_resolved"
        );
    }

    pub fn log_start(&self, kind: TurnKind, thread_id: Option<&str>, message_len: usize) {
        let kind_str = match kind {
            TurnKind::Agent => "agent",
            TurnKind::Group => "group",
        };
        tracing::event!(
            Level::INFO,
            turn_id = self.turn_id.as_str(),
            thread_id = thread_id.unwrap_or(""),
            kind = kind_str,
            message_len,
            "turn.start"
        );
    }

    /// Per-turn `~/AGENTS.md` auto-load trace (`KREWOS_DEBUG=1` / `RUST_LOG=debug`).
    pub fn log_workspace_agents_md(&self, agent_id: &str, chars: usize, truncated: bool) {
        tracing::event!(
            Level::DEBUG,
            turn_id = self.turn_id.as_str(),
            agent_id,
            chars,
            truncated,
            "turn.workspace_agents_md"
        );
    }

    pub fn log_group_wake(&self, wake_index: usize, member_id: &str, posted: bool) {
        tracing::event!(
            Level::DEBUG,
            turn_id = self.turn_id.as_str(),
            wake_index,
            member_id,
            posted,
            "turn.group_wake"
        );
    }

    /// Priority peer-PM wake (its own `wake_index` in the per-turn scheduler; depth 1..=`KREWOS_PEER_PM_MAX_HOP_DEPTH`, default 5, max 16).
    pub fn log_peer_pm_wake(
        &self,
        wake_index: usize,
        from_agent_id: &str,
        to_agent_id: &str,
        hop_depth: u8,
        posted: bool,
    ) {
        tracing::event!(
            Level::DEBUG,
            turn_id = self.turn_id.as_str(),
            wake_index,
            from_agent_id,
            to_agent_id,
            hop_depth,
            posted,
            "turn.peer_pm_wake"
        );
    }

    #[allow(clippy::too_many_arguments)]
    /// One agent or MCP tool invocation inside a turn (`KREWOS_DEBUG` / `RUST_LOG=debug`).
    pub fn log_tool_call(
        &self,
        agent_id: &str,
        call_id: &str,
        tool_name: &str,
        status: &'static str,
        refuse_reason: &'static str,
        ok: Option<bool>,
    ) {
        log_tool_call_with_turn_id(
            self.turn_id.as_str(),
            agent_id,
            call_id,
            tool_name,
            status,
            refuse_reason,
            ok,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn log_llm(
        &self,
        agent_id: &str,
        phase: LlmWakePhase,
        group_wake: bool,
        continuation: bool,
        duration_ms: u64,
        outcome: LlmTraceOutcome,
        upstream_detail: Option<&str>,
    ) {
        self.record_llm_invocation();
        let detail = upstream_detail.map(redact_upstream_detail);
        tracing::event!(
            Level::DEBUG,
            turn_id = self.turn_id.as_str(),
            agent_id,
            phase = phase.as_str(),
            group_wake,
            continuation,
            duration_ms,
            outcome = outcome.as_str(),
            upstream_detail = detail.as_deref().unwrap_or(""),
            "turn.llm"
        );
    }

    pub fn log_end_agent(
        &self,
        http_outcome: HttpTurnOutcome,
        last_llm_outcome: &str,
        assistant_rows_delta: usize,
        upstream_detail: &str,
    ) {
        tracing::event!(
            Level::INFO,
            turn_id = self.turn_id.as_str(),
            http_outcome = http_outcome.as_str(),
            last_llm_outcome,
            assistant_rows_delta,
            wake_turns = 0usize,
            llm_invocations = self.llm_invocation_count(),
            canal_stop = "",
            upstream_detail,
            "turn.end"
        );
    }

    pub fn log_end_group(
        &self,
        http_outcome: HttpTurnOutcome,
        last_llm_outcome: &str,
        assistant_rows_delta: usize,
        wake_turns: usize,
        canal_stop: GroupCanalStopReason,
        upstream_detail: &str,
    ) {
        let stop = match canal_stop {
            GroupCanalStopReason::Quiescence => "quiescence_stop",
            GroupCanalStopReason::CapReached => "cap_stop",
            GroupCanalStopReason::UserPreempted => "user_preempted",
        };
        tracing::event!(
            Level::INFO,
            turn_id = self.turn_id.as_str(),
            http_outcome = http_outcome.as_str(),
            last_llm_outcome,
            assistant_rows_delta,
            wake_turns,
            llm_invocations = self.llm_invocation_count(),
            canal_stop = stop,
            upstream_detail,
            "turn.end"
        );
    }
}

pub fn http_outcome_from_one_turn(outcome: &OneTurnOutcome) -> HttpTurnOutcome {
    match outcome {
        OneTurnOutcome::Completed { .. } => HttpTurnOutcome::Completed,
        OneTurnOutcome::RefusedMissingByok => HttpTurnOutcome::RefusedMissingByok,
        OneTurnOutcome::FailedUpstream {
            kind: crate::openai_compat::UpstreamFailureKind::Unauthorized,
            ..
        } => HttpTurnOutcome::RefusedProviderUnauthorized,
        OneTurnOutcome::FailedUpstream { .. } => HttpTurnOutcome::FailedUpstream,
        OneTurnOutcome::RefusedSkillNotFound | OneTurnOutcome::RefusedAgentNotFound => {
            HttpTurnOutcome::RefusedSkillNotFound
        }
    }
}

pub fn one_turn_outcome_code(outcome: &OneTurnOutcome) -> &'static str {
    match outcome {
        OneTurnOutcome::Completed { .. } => "completed",
        OneTurnOutcome::RefusedMissingByok => "refused_missing_byok",
        OneTurnOutcome::FailedUpstream {
            kind: crate::openai_compat::UpstreamFailureKind::Unauthorized,
            ..
        } => "refused_provider_unauthorized",
        OneTurnOutcome::FailedUpstream { .. } => "failed_upstream",
        OneTurnOutcome::RefusedSkillNotFound => "refused_skill_not_found",
        OneTurnOutcome::RefusedAgentNotFound => "refused_agent_not_found",
    }
}

pub fn llm_trace_outcome(outcome: &OneTurnOutcome, silent: bool) -> LlmTraceOutcome {
    match outcome {
        OneTurnOutcome::RefusedMissingByok => LlmTraceOutcome::RefusedMissingByok,
        OneTurnOutcome::FailedUpstream {
            kind: crate::openai_compat::UpstreamFailureKind::Unauthorized,
            ..
        } => LlmTraceOutcome::RefusedProvider,
        OneTurnOutcome::FailedUpstream { .. } => LlmTraceOutcome::FailedUpstream,
        OneTurnOutcome::RefusedSkillNotFound | OneTurnOutcome::RefusedAgentNotFound => {
            LlmTraceOutcome::RefusedProvider
        }
        OneTurnOutcome::Completed { .. } => {
            if silent {
                LlmTraceOutcome::Silent
            } else {
                LlmTraceOutcome::Completed
            }
        }
    }
}

fn is_credential_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn word_has_credential_prefix(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    lower.starts_with("sk-") || lower.starts_with("gsk_") || lower.starts_with("aiza")
}

/// One linear pass: tokenize into words (`[A-Za-z0-9_-]+`), redact credential-shaped words and Bearer tokens.
///
/// `bearer` redacts the next non-whitespace run only when spaces or tabs (no line break) separate
/// them; otherwise the word is kept verbatim.
fn redact_word_tokenized_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if !is_credential_word_char(c) {
            out.push(c);
            continue;
        }
        let mut word = String::from(c);
        while let Some(next) = chars.next_if(|&next| is_credential_word_char(next)) {
            word.push(next);
        }
        if word.eq_ignore_ascii_case("bearer") {
            let mut gap = String::new();
            while let Some(ws) = chars.next_if(|&ws| ws == ' ' || ws == '\t') {
                gap.push(ws);
            }
            let has_token = !gap.is_empty() && chars.peek().is_some_and(|t| !t.is_whitespace());
            if has_token {
                while chars.next_if(|t| !t.is_whitespace()).is_some() {}
                out.push_str("Bearer");
                out.push_str(&gap);
                out.push_str("[redacted]");
            } else {
                out.push_str(&word);
                out.push_str(&gap);
            }
        } else if word_has_credential_prefix(&word) {
            out.push_str("[redacted]");
        } else {
            out.push_str(&word);
        }
    }
    out
}

/// Replace one configured LLM API key literal when it is long enough to avoid `[redacted]` substring loops.
fn redact_llm_api_key_literal(s: &mut String, raw_key: &str) {
    let key = raw_key.trim();
    if key.is_empty() || key.chars().count() < 8 {
        return;
    }
    if s.contains(key) {
        *s = s.replace(key, "[redacted]");
    }
}

/// Redact credential-shaped substrings (no length limit).
pub fn redact_upstream_secrets(detail: &str) -> String {
    let mut s = redact_word_tokenized_secrets(detail);
    if let Some(key) = crate::server_settings::llm_api_key_from_env() {
        redact_llm_api_key_literal(&mut s, &key);
    }
    s
}

fn take_unicode_scalars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Bounded `upstream_detail` for info-level `turn.end` (redact, then scalar limit; no ellipsis).
pub fn upstream_detail_for_turn_end(raw: &str) -> String {
    let redacted = redact_upstream_secrets(raw);
    if let Some(rest) = redacted.strip_prefix("http ") {
        let status: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if status.is_empty() {
            return take_unicode_scalars(&redacted, TURN_END_UPSTREAM_DETAIL_MAX_SCALARS);
        }
        let body: String = rest.chars().skip(status.len()).collect();
        let body = body.trim_start();
        let prefix = format!("http {status}");
        if body.is_empty() {
            return prefix;
        }
        return format!(
            "{} {}",
            prefix,
            take_unicode_scalars(body, TURN_END_UPSTREAM_DETAIL_MAX_SCALARS)
        );
    }
    take_unicode_scalars(&redacted, TURN_END_UPSTREAM_DETAIL_MAX_SCALARS)
}

/// `turn.end` `upstream_detail`: non-empty only when HTTP outcome is `failed_upstream`.
pub fn turn_end_upstream_detail(
    http_outcome: HttpTurnOutcome,
    outcome: Option<&OneTurnOutcome>,
) -> String {
    if http_outcome != HttpTurnOutcome::FailedUpstream {
        return String::new();
    }
    match outcome {
        Some(OneTurnOutcome::FailedUpstream { detail, .. }) => upstream_detail_for_turn_end(detail),
        _ => String::new(),
    }
}

/// Truncate and redact credential-shaped substrings from upstream error text (DEBUG only).
pub fn redact_upstream_detail(detail: &str) -> String {
    let s = redact_upstream_secrets(detail);
    if s.chars().count() > UPSTREAM_DETAIL_MAX_LEN {
        let mut truncated = s.chars().take(UPSTREAM_DETAIL_MAX_LEN).collect::<String>();
        truncated.push('…');
        truncated
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_upstream_detail_strips_sk_prefix() {
        let raw = "rate limit sk-secretkey1234567890 exceeded";
        let redacted = redact_upstream_detail(raw);
        assert!(!redacted.contains("secretkey"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn redact_upstream_secrets_idempotent_on_bearer_redacted() {
        let raw = "http 500 err Bearer abcdef";
        let once = redact_upstream_secrets(raw);
        let twice = redact_upstream_secrets(&once);
        assert_eq!(once, twice);
        assert!(once.contains("Bearer [redacted]"));
    }

    #[test]
    fn redact_upstream_secrets_redacts_every_bearer_token() {
        let raw = "Bearer aaa1 then bearer bbb2";
        let redacted = redact_upstream_secrets(raw);
        assert!(!redacted.contains("aaa1"));
        assert!(!redacted.contains("bbb2"));
        assert_eq!(redacted.matches("Bearer [redacted]").count(), 2);
    }

    #[test]
    fn redact_upstream_secrets_sk_prefix_respects_word_boundary() {
        let raw = "risk-based approach";
        assert_eq!(redact_upstream_secrets(raw), raw);
    }

    #[test]
    fn redact_upstream_secrets_redacts_multiple_sk_tokens() {
        let raw = "key sk-abc123 and sk-def456";
        let redacted = redact_upstream_secrets(raw);
        assert!(!redacted.contains("sk-abc"));
        assert!(!redacted.contains("sk-def"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("def456"));
        assert_eq!(redacted.matches("[redacted]").count(), 2);
    }

    #[test]
    fn redact_upstream_secrets_risk_a_and_adjacent_prefix_words() {
        let raw = "risk-a sk-SECRET1 gsk_abc";
        let redacted = redact_upstream_secrets(raw);
        assert!(redacted.contains("risk-a"));
        assert!(!redacted.contains("SECRET1"));
        assert!(!redacted.contains("gsk_abc"));
        assert!(!redacted.contains("abc"));
        assert_eq!(redacted.matches("[redacted]").count(), 2);
    }

    #[test]
    fn redact_upstream_secrets_bearer_never_crosses_a_line_break() {
        let raw = "the bearer\nfoo stays";
        assert_eq!(redact_upstream_secrets(raw), raw);
    }

    #[test]
    fn redact_upstream_secrets_bearer_needs_a_space_before_the_token() {
        for raw in ["bearer, foo", "trailing bearer", "bearer:token"] {
            assert_eq!(redact_upstream_secrets(raw), raw);
        }
    }

    #[test]
    fn redact_upstream_secrets_bearer_followed_by_a_word_fails_closed() {
        // Prose is indistinguishable from a short token, so the word after `bearer ` is redacted.
        assert_eq!(
            redact_upstream_secrets("bearer of bad news"),
            "Bearer [redacted] bad news"
        );
    }

    #[test]
    fn redact_upstream_secrets_bearer_jwt_non_word_chars() {
        let raw = "Authorization: bearer eyJhbGc.eyJzdWI.sig+/= rest";
        let redacted = redact_upstream_secrets(raw);
        assert!(!redacted.contains("eyJ"));
        assert!(!redacted.contains("sig"));
        assert!(redacted.ends_with(" rest"));
        assert!(redacted.contains("Bearer"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn redact_upstream_secrets_redacts_multiple_aiza_words() {
        let raw = "AIzaXYZ and AIzaQRS";
        let redacted = redact_upstream_secrets(raw);
        assert!(!redacted.contains("AIzaXYZ"));
        assert!(!redacted.contains("AIzaQRS"));
        assert_eq!(redacted.matches("[redacted]").count(), 2);
    }

    #[test]
    fn redact_upstream_secrets_preserves_non_ascii_except_token() {
        let raw = "Élodie sk-x1";
        let redacted = redact_upstream_secrets(raw);
        assert!(redacted.starts_with("Élodie"));
        assert!(!redacted.contains("sk-x1"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn redact_upstream_secrets_strips_every_sk_and_other_prefixes() {
        let raw = "sk-one and sk-two AIzaSyAbCdEfG gsk_abc123";
        let redacted = redact_upstream_secrets(raw);
        assert!(!redacted.contains("sk-one"));
        assert!(!redacted.contains("sk-two"));
        assert!(!redacted.contains("AIzaSy"));
        assert!(!redacted.contains("gsk_abc"));
        assert_eq!(redacted.matches("[redacted]").count(), 4);
    }

    #[test]
    fn redact_llm_api_key_literal_skips_empty_whitespace_and_short_keys() {
        let raw = "creed [redacted] red sk-shortkey12";
        let mut s = raw.to_string();
        redact_llm_api_key_literal(&mut s, "");
        assert_eq!(s, raw);
        redact_llm_api_key_literal(&mut s, "   \t  ");
        assert_eq!(s, raw);
        redact_llm_api_key_literal(&mut s, "red");
        assert_eq!(s, raw);
        redact_upstream_secrets(raw);
    }

    #[test]
    fn redact_upstream_secrets_strips_configured_llm_api_key_literal() {
        let _guard = crate::server_settings::llm_env_test_serial_guard();
        let key = "krewos-test-redact-key-unique-42";
        let previous = std::env::var(crate::server_settings::KREWOS_LLM_API_KEY_ENV).ok();
        unsafe { std::env::set_var(crate::server_settings::KREWOS_LLM_API_KEY_ENV, key) };
        let raw = format!("upstream said {key} twice: {key}");
        let redacted = redact_upstream_secrets(&raw);
        assert!(!redacted.contains(key));
        assert_eq!(redacted.matches("[redacted]").count(), 2);
        match previous {
            Some(value) => unsafe {
                std::env::set_var(crate::server_settings::KREWOS_LLM_API_KEY_ENV, value);
            },
            None => unsafe {
                std::env::remove_var(crate::server_settings::KREWOS_LLM_API_KEY_ENV);
            },
        }
    }

    #[test]
    fn redact_upstream_detail_truncates_long_text() {
        let raw = "x".repeat(200);
        let redacted = redact_upstream_detail(&raw);
        assert!(redacted.len() <= UPSTREAM_DETAIL_MAX_LEN + 4);
    }

    #[test]
    fn one_turn_outcome_codes_are_stable() {
        assert_eq!(
            one_turn_outcome_code(&OneTurnOutcome::RefusedMissingByok),
            "refused_missing_byok"
        );
        assert_eq!(
            http_outcome_from_one_turn(&OneTurnOutcome::FailedUpstream {
                kind: crate::openai_compat::UpstreamFailureKind::Unauthorized,
                detail: String::new(),
            }),
            HttpTurnOutcome::RefusedProviderUnauthorized
        );
    }

    #[test]
    fn llm_wake_phase_labels_are_stable() {
        assert_eq!(
            LlmWakePhase::GroupPeerPmPriority.as_str(),
            "group_peer_pm_priority"
        );
        assert_eq!(LlmWakePhase::AgentDm.as_str(), "agent_dm");
    }

    #[test]
    fn upstream_detail_for_turn_end_limits_http_body_to_512_scalars() {
        let body = "é".repeat(513);
        let raw = format!("http 503 {body}");
        let bounded = upstream_detail_for_turn_end(&raw);
        assert!(bounded.starts_with("http 503 "));
        let after = bounded.strip_prefix("http 503 ").expect("prefix");
        assert_eq!(after.chars().count(), 512);
        assert_eq!(after, "é".repeat(512));
    }

    #[test]
    fn upstream_detail_for_turn_end_keeps_invalid_sse_line_not_serde_message() {
        let line = "x".repeat(600);
        let serde_msg = "expected value at line 1 column 1";
        let bounded = upstream_detail_for_turn_end(&line);
        assert_eq!(bounded.chars().count(), 512);
        assert!(!bounded.contains(serde_msg));
        assert_eq!(bounded, "x".repeat(512));
    }

    #[test]
    fn upstream_detail_for_turn_end_redacts_secrets() {
        let raw = "http 500 err sk-secretkey1234567890 Bearer abcdef";
        let bounded = upstream_detail_for_turn_end(raw);
        assert!(!bounded.contains("secretkey"));
        assert!(!bounded.contains("abcdef"));
        assert!(bounded.contains("[redacted]"));
        assert!(bounded.contains("Bearer [redacted]"));
        assert!(!bounded.contains("Authorization"));
    }

    #[test]
    fn turn_end_upstream_detail_empty_unless_failed_upstream() {
        let completed = OneTurnOutcome::Completed {
            assistant_message_id: "m".into(),
            assistant_text: String::new(),
            assistant_message_created_at: None,
        };
        assert_eq!(
            turn_end_upstream_detail(HttpTurnOutcome::Completed, Some(&completed)),
            ""
        );
        let failed = OneTurnOutcome::FailedUpstream {
            kind: crate::openai_compat::UpstreamFailureKind::Other,
            detail: "http 503 service unavailable".into(),
        };
        assert!(
            turn_end_upstream_detail(HttpTurnOutcome::FailedUpstream, Some(&failed))
                .contains("http 503")
        );
    }

    #[test]
    fn llm_trace_outcome_marks_silent_completed() {
        let completed = OneTurnOutcome::Completed {
            assistant_message_id: "m".into(),
            assistant_text: String::new(),
            assistant_message_created_at: None,
        };
        assert_eq!(llm_trace_outcome(&completed, true), LlmTraceOutcome::Silent);
        assert_eq!(
            llm_trace_outcome(&completed, false),
            LlmTraceOutcome::Completed
        );
    }

    #[test]
    fn debug_flag_accepts_only_one_and_true() {
        for value in ["1", "true", "TRUE"] {
            assert!(debug_flag_enabled(Some(value)), "{value} enables debug");
        }
        for value in ["0", "", "false", "yes", " 1"] {
            assert!(
                !debug_flag_enabled(Some(value)),
                "{value:?} keeps debug off"
            );
        }
        assert!(!debug_flag_enabled(None));
    }
}

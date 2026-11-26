//! Safety ceilings for one conversation turn: LLM↔tool round-trips per wake, group wakes per
//! user message, and peer-PM hop depth. Defaults apply when the env knobs are unset; these are
//! loop guards only, quiescence (agents falling silent) is the normal stop.

use thiserror::Error;

use crate::group_turn_orchestrator::HopDepth;

/// Env override for [`ToolLoopMax`].
pub const KREWOS_AGENT_TOOL_LOOP_MAX_ENV: &str = "KREWOS_AGENT_TOOL_LOOP_MAX";
/// Env override for [`WakesPerMemberMax`].
pub const KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV: &str = "KREWOS_GROUP_WAKES_PER_MEMBER_MAX";
/// Env override for [`PeerPmMaxHopDepth`].
pub const KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV: &str = "KREWOS_PEER_PM_MAX_HOP_DEPTH";
/// Env override for max MCP tool-result characters injected into the model loop.
pub const KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV: &str = "KREWOS_MCP_TOOL_RESULT_MAX_CHARS";
/// Env override for cumulative tool execution wall time per agent wake (seconds).
pub const KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV: &str = "KREWOS_AGENT_TOOL_TIME_BUDGET_SECS";

pub const MCP_TOOL_RESULT_MAX_CHARS_DEFAULT: usize = 48_000;
pub const MCP_TOOL_RESULT_MAX_CHARS_MIN: usize = 256;
pub const MCP_TOOL_RESULT_MAX_CHARS_MAX: usize = 100_000;

/// Max LLM↔tool round-trips per agent wake; one final tool-less pass follows when reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolLoopMax(usize);

impl ToolLoopMax {
    pub const DEFAULT: Self = Self(50);
    pub const MIN: usize = 1;
    pub const MAX: usize = 500;

    /// `None` outside [`Self::MIN`]..=[`Self::MAX`].
    pub const fn new(value: usize) -> Option<Self> {
        if value >= Self::MIN && value <= Self::MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for ToolLoopMax {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Cumulative wall time allowed for tool executions during one agent wake (seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentToolTimeBudgetSecs(u64);

impl AgentToolTimeBudgetSecs {
    pub const DEFAULT: Self = Self(600);
    pub const MIN: u64 = 30;
    pub const MAX: u64 = 3600;

    /// `None` outside [`Self::MIN`]..=[`Self::MAX`].
    pub const fn new(value: u64) -> Option<Self> {
        if value >= Self::MIN && value <= Self::MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Default for AgentToolTimeBudgetSecs {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Wake budget per active member for one user message (opening + continuation + peer PM wakes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakesPerMemberMax(usize);

impl WakesPerMemberMax {
    pub const DEFAULT: Self = Self(10);
    pub const MIN: usize = 1;
    pub const MAX: usize = 100;

    /// `None` outside [`Self::MIN`]..=[`Self::MAX`].
    pub const fn new(value: usize) -> Option<Self> {
        if value >= Self::MIN && value <= Self::MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for WakesPerMemberMax {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Deepest peer-PM hop that may still wake its recipient; deeper priority PMs are stored held.
/// `0` disables priority wakes entirely (PMs are sent from depth 0, so they land at depth 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerPmMaxHopDepth(HopDepth);

impl PeerPmMaxHopDepth {
    pub const DEFAULT: Self = Self(HopDepth::new(5));
    pub const MIN: usize = 0;
    pub const MAX: usize = 16;

    /// `None` above [`Self::MAX`].
    pub const fn new(value: usize) -> Option<Self> {
        if value <= Self::MAX {
            Some(Self(HopDepth::new(value as u8)))
        } else {
            None
        }
    }

    pub const fn get(self) -> HopDepth {
        self.0
    }

    /// Whether a priority PM at `depth` may still wake its recipient.
    pub fn allows_priority_wake(self, depth: HopDepth) -> bool {
        depth <= self.0
    }
}

impl Default for PeerPmMaxHopDepth {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Env override for [`GroupQueueMax`].
pub const KREWOS_GROUP_QUEUE_MAX_ENV: &str = "KREWOS_GROUP_QUEUE_MAX";
/// Env override for [`MaxConcurrentTurns`].
pub const KREWOS_MAX_CONCURRENT_TURNS_ENV: &str = "KREWOS_MAX_CONCURRENT_TURNS";
/// Env override for [`MaxConcurrentToolCalls`].
pub const KREWOS_MAX_CONCURRENT_TOOL_CALLS_ENV: &str = "KREWOS_MAX_CONCURRENT_TOOL_CALLS";
/// Env override for [`TurnToolCallsMax`].
pub const KREWOS_TURN_TOOL_CALLS_MAX_ENV: &str = "KREWOS_TURN_TOOL_CALLS_MAX";
/// Env override for [`ContextMaxChars`].
pub const KREWOS_CONTEXT_MAX_CHARS_ENV: &str = "KREWOS_CONTEXT_MAX_CHARS";
/// Env override for [`ToolLoopMaxChars`].
pub const KREWOS_TOOL_LOOP_MAX_CHARS_ENV: &str = "KREWOS_TOOL_LOOP_MAX_CHARS";

macro_rules! bounded_usize_limit {
    ($(#[$doc:meta])* $name:ident, default = $default:expr, min = $min:expr, max = $max:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $name(usize);

        impl $name {
            pub const DEFAULT: Self = Self($default);
            pub const MIN: usize = $min;
            pub const MAX: usize = $max;

            /// `None` outside [`Self::MIN`]..=[`Self::MAX`].
            pub const fn new(value: usize) -> Option<Self> {
                if value >= Self::MIN && value <= Self::MAX {
                    Some(Self(value))
                } else {
                    None
                }
            }

            pub const fn get(self) -> usize {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::DEFAULT
            }
        }
    };
}

bounded_usize_limit!(
    /// Queued (not yet running) turns per group thread; more are refused with `429`.
    GroupQueueMax,
    default = 64,
    min = 1,
    max = 1000
);
bounded_usize_limit!(
    /// Turns executing at once across DMs and groups (DM admission refuses with `503`;
    /// group workers wait for a slot before claiming their next queued turn).
    MaxConcurrentTurns,
    default = 8,
    min = 1,
    max = 256
);
bounded_usize_limit!(
    /// Tool executions at once across every running turn.
    MaxConcurrentToolCalls,
    default = 8,
    min = 1,
    max = 256
);
bounded_usize_limit!(
    /// Individual tool calls per user turn, shared by every wake of that turn.
    TurnToolCallsMax,
    default = 200,
    min = 1,
    max = 5000
);
bounded_usize_limit!(
    /// Soft UTF-8 character budget for compiled inter-turn prompt context (system + history).
    ContextMaxChars,
    default = 160_000,
    min = 16_000,
    max = 2_000_000
);
bounded_usize_limit!(
    /// Soft UTF-8 character budget for compiled prompt + accumulated intra-turn tool rounds.
    ToolLoopMaxChars,
    default = 320_000,
    min = 32_000,
    max = 4_000_000
);

/// All turn ceilings, resolved once at startup and carried by [`crate::RuntimeApiState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnLimits {
    pub tool_loop_max: ToolLoopMax,
    pub agent_tool_time_budget_secs: AgentToolTimeBudgetSecs,
    pub group_wakes_per_member_max: WakesPerMemberMax,
    pub peer_pm_max_hop_depth: PeerPmMaxHopDepth,
    pub mcp_tool_result_max_chars: usize,
    pub group_queue_max: GroupQueueMax,
    pub max_concurrent_turns: MaxConcurrentTurns,
    pub max_concurrent_tool_calls: MaxConcurrentToolCalls,
    pub turn_tool_calls_max: TurnToolCallsMax,
    pub context_max_chars: ContextMaxChars,
    pub tool_loop_max_chars: ToolLoopMaxChars,
}

impl TurnLimits {
    /// Effective intra-turn tool-loop character budget (never smaller than `context_max_chars`).
    #[must_use]
    pub const fn effective_tool_loop_max_chars(&self) -> usize {
        let ctx = self.context_max_chars.get();
        let loop_max = self.tool_loop_max_chars.get();
        if loop_max >= ctx { loop_max } else { ctx }
    }
}

/// Truncate one MCP tool result before the next model message while preserving head + tail
/// and explicit omission volume metadata (UTF-8 scalar safe, always ending with `\n[truncated]`).
pub fn truncate_mcp_tool_result_text(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_string();
    }
    let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(text, max_chars);
    format!("{bounded}\n[truncated]")
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TurnLimitsError {
    #[error("{var} must be an integer between {min} and {max}, got {value:?}")]
    OutOfRange {
        var: &'static str,
        value: String,
        min: usize,
        max: usize,
    },
}

impl Default for TurnLimits {
    fn default() -> Self {
        Self {
            tool_loop_max: ToolLoopMax::DEFAULT,
            agent_tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
            group_wakes_per_member_max: WakesPerMemberMax::DEFAULT,
            peer_pm_max_hop_depth: PeerPmMaxHopDepth::DEFAULT,
            mcp_tool_result_max_chars: MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
            group_queue_max: GroupQueueMax::DEFAULT,
            max_concurrent_turns: MaxConcurrentTurns::DEFAULT,
            max_concurrent_tool_calls: MaxConcurrentToolCalls::DEFAULT,
            turn_tool_calls_max: TurnToolCallsMax::DEFAULT,
            context_max_chars: ContextMaxChars::DEFAULT,
            tool_loop_max_chars: ToolLoopMaxChars::DEFAULT,
        }
    }
}

impl TurnLimits {
    /// Resolve every limit through `lookup` (env in production); unset or blank keeps the default.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, TurnLimitsError> {
        let defaults = Self::default();
        Ok(Self {
            tool_loop_max: parse_limit(
                &lookup,
                KREWOS_AGENT_TOOL_LOOP_MAX_ENV,
                ToolLoopMax::MIN,
                ToolLoopMax::MAX,
                ToolLoopMax::new,
            )?
            .unwrap_or(defaults.tool_loop_max),
            agent_tool_time_budget_secs: parse_limit_u64(
                &lookup,
                KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV,
                AgentToolTimeBudgetSecs::MIN,
                AgentToolTimeBudgetSecs::MAX,
                AgentToolTimeBudgetSecs::new,
            )?
            .unwrap_or(defaults.agent_tool_time_budget_secs),
            group_wakes_per_member_max: parse_limit(
                &lookup,
                KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV,
                WakesPerMemberMax::MIN,
                WakesPerMemberMax::MAX,
                WakesPerMemberMax::new,
            )?
            .unwrap_or(defaults.group_wakes_per_member_max),
            peer_pm_max_hop_depth: parse_limit(
                &lookup,
                KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV,
                PeerPmMaxHopDepth::MIN,
                PeerPmMaxHopDepth::MAX,
                PeerPmMaxHopDepth::new,
            )?
            .unwrap_or(defaults.peer_pm_max_hop_depth),
            mcp_tool_result_max_chars: parse_mcp_tool_result_max(&lookup)?,
            group_queue_max: parse_limit(
                &lookup,
                KREWOS_GROUP_QUEUE_MAX_ENV,
                GroupQueueMax::MIN,
                GroupQueueMax::MAX,
                GroupQueueMax::new,
            )?
            .unwrap_or(defaults.group_queue_max),
            max_concurrent_turns: parse_limit(
                &lookup,
                KREWOS_MAX_CONCURRENT_TURNS_ENV,
                MaxConcurrentTurns::MIN,
                MaxConcurrentTurns::MAX,
                MaxConcurrentTurns::new,
            )?
            .unwrap_or(defaults.max_concurrent_turns),
            max_concurrent_tool_calls: parse_limit(
                &lookup,
                KREWOS_MAX_CONCURRENT_TOOL_CALLS_ENV,
                MaxConcurrentToolCalls::MIN,
                MaxConcurrentToolCalls::MAX,
                MaxConcurrentToolCalls::new,
            )?
            .unwrap_or(defaults.max_concurrent_tool_calls),
            turn_tool_calls_max: parse_limit(
                &lookup,
                KREWOS_TURN_TOOL_CALLS_MAX_ENV,
                TurnToolCallsMax::MIN,
                TurnToolCallsMax::MAX,
                TurnToolCallsMax::new,
            )?
            .unwrap_or(defaults.turn_tool_calls_max),
            context_max_chars: parse_limit(
                &lookup,
                KREWOS_CONTEXT_MAX_CHARS_ENV,
                ContextMaxChars::MIN,
                ContextMaxChars::MAX,
                ContextMaxChars::new,
            )?
            .unwrap_or(defaults.context_max_chars),
            tool_loop_max_chars: parse_limit(
                &lookup,
                KREWOS_TOOL_LOOP_MAX_CHARS_ENV,
                ToolLoopMaxChars::MIN,
                ToolLoopMaxChars::MAX,
                ToolLoopMaxChars::new,
            )?
            .unwrap_or(defaults.tool_loop_max_chars),
        })
    }
}

fn parse_mcp_tool_result_max(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<usize, TurnLimitsError> {
    let Some(raw) = lookup(KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV) else {
        return Ok(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
    }
    let value = trimmed
        .parse::<usize>()
        .ok()
        .filter(|v| *v >= MCP_TOOL_RESULT_MAX_CHARS_MIN && *v <= MCP_TOOL_RESULT_MAX_CHARS_MAX)
        .ok_or_else(|| TurnLimitsError::OutOfRange {
            var: KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
            value: trimmed.to_string(),
            min: MCP_TOOL_RESULT_MAX_CHARS_MIN,
            max: MCP_TOOL_RESULT_MAX_CHARS_MAX,
        })?;
    Ok(value)
}

fn parse_limit_u64<T>(
    lookup: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    min: u64,
    max: u64,
    build: fn(u64) -> Option<T>,
) -> Result<Option<T>, TurnLimitsError> {
    let Some(raw) = lookup(var) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .ok()
        .and_then(build)
        .map(Some)
        .ok_or_else(|| TurnLimitsError::OutOfRange {
            var,
            value: trimmed.to_string(),
            min: min as usize,
            max: max as usize,
        })
}

fn parse_limit<T>(
    lookup: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    min: usize,
    max: usize,
    build: fn(usize) -> Option<T>,
) -> Result<Option<T>, TurnLimitsError> {
    let Some(raw) = lookup(var) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<usize>()
        .ok()
        .and_then(build)
        .map(Some)
        .ok_or_else(|| TurnLimitsError::OutOfRange {
            var,
            value: trimmed.to_string(),
            min,
            max,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| {
            owned
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        let limits = TurnLimits::from_lookup(lookup_from(&[])).expect("defaults");
        assert_eq!(limits, TurnLimits::default());
        assert_eq!(limits.tool_loop_max.get(), 50);
        assert_eq!(limits.group_wakes_per_member_max.get(), 10);
        assert_eq!(limits.peer_pm_max_hop_depth.get(), HopDepth::new(5));
        assert_eq!(limits.mcp_tool_result_max_chars, 48_000);
    }

    #[test]
    fn env_values_override_defaults_and_are_trimmed() {
        let limits = TurnLimits::from_lookup(lookup_from(&[
            (KREWOS_AGENT_TOOL_LOOP_MAX_ENV, " 90 "),
            (KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV, "20"),
            (KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV, "2"),
        ]))
        .expect("valid");
        assert_eq!(limits.tool_loop_max.get(), 90);
        assert_eq!(limits.group_wakes_per_member_max.get(), 20);
        assert_eq!(limits.peer_pm_max_hop_depth.get(), HopDepth::new(2));
    }

    #[test]
    fn blank_value_keeps_default() {
        let limits =
            TurnLimits::from_lookup(lookup_from(&[(KREWOS_AGENT_TOOL_LOOP_MAX_ENV, "  ")]))
                .expect("blank is unset");
        assert_eq!(limits.tool_loop_max, ToolLoopMax::DEFAULT);
    }

    #[test]
    fn zero_tool_loop_is_rejected() {
        let err = TurnLimits::from_lookup(lookup_from(&[(KREWOS_AGENT_TOOL_LOOP_MAX_ENV, "0")]))
            .expect_err("zero would disable the model");
        assert_eq!(
            err,
            TurnLimitsError::OutOfRange {
                var: KREWOS_AGENT_TOOL_LOOP_MAX_ENV,
                value: "0".into(),
                min: 1,
                max: 500,
            }
        );
    }

    #[test]
    fn above_upper_bound_is_rejected() {
        let err = TurnLimits::from_lookup(lookup_from(&[(
            KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV,
            "101",
        )]))
        .expect_err("too high");
        assert!(matches!(
            err,
            TurnLimitsError::OutOfRange {
                var: KREWOS_GROUP_WAKES_PER_MEMBER_MAX_ENV,
                ..
            }
        ));
    }

    #[test]
    fn non_numeric_is_rejected_with_readable_message() {
        let err =
            TurnLimits::from_lookup(lookup_from(&[(KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV, "lots")]))
                .expect_err("not a number");
        assert_eq!(
            err.to_string(),
            "KREWOS_PEER_PM_MAX_HOP_DEPTH must be an integer between 0 and 16, got \"lots\""
        );
    }

    #[test]
    fn zero_hop_depth_disables_priority_wakes() {
        let limits =
            TurnLimits::from_lookup(lookup_from(&[(KREWOS_PEER_PM_MAX_HOP_DEPTH_ENV, "0")]))
                .expect("zero is allowed");
        let max = limits.peer_pm_max_hop_depth;
        assert!(max.allows_priority_wake(HopDepth::ZERO));
        assert!(!max.allows_priority_wake(HopDepth::ZERO.next()));
    }

    #[test]
    fn default_hop_depth_allows_up_to_five() {
        let max = PeerPmMaxHopDepth::DEFAULT;
        assert!(max.allows_priority_wake(HopDepth::new(5)));
        assert!(!max.allows_priority_wake(HopDepth::new(6)));
    }

    #[test]
    fn truncate_unicode_scalar_count() {
        let exact = "é".repeat(8000);
        assert!(!truncate_mcp_tool_result_text(&exact, 8000).contains("[truncated]"));
        let cut = truncate_mcp_tool_result_text(&"é".repeat(8001), 8000);
        assert!(cut.ends_with("\n[truncated]"));
        assert!(cut.contains("truncated"));
        assert!(cut.contains("8001 chars"));
        assert!(cut.chars().count() <= 8000 + "\n[truncated]".chars().count());
    }

    #[test]
    fn context_and_tool_loop_char_budgets_parse_and_validate() {
        let defaults = TurnLimits::from_lookup(lookup_from(&[])).expect("defaults");
        assert_eq!(defaults.context_max_chars.get(), 160_000);
        assert_eq!(defaults.tool_loop_max_chars.get(), 320_000);
        assert_eq!(defaults.effective_tool_loop_max_chars(), 320_000);

        let custom = TurnLimits::from_lookup(lookup_from(&[
            (KREWOS_CONTEXT_MAX_CHARS_ENV, "240000"),
            (KREWOS_TOOL_LOOP_MAX_CHARS_ENV, "180000"),
        ]))
        .expect("valid custom");
        assert_eq!(custom.context_max_chars.get(), 240_000);
        assert_eq!(custom.tool_loop_max_chars.get(), 180_000);
        assert_eq!(custom.effective_tool_loop_max_chars(), 240_000);

        for (var, bad) in [
            (KREWOS_CONTEXT_MAX_CHARS_ENV, "15999"),
            (KREWOS_CONTEXT_MAX_CHARS_ENV, "2000001"),
            (KREWOS_TOOL_LOOP_MAX_CHARS_ENV, "31999"),
            (KREWOS_TOOL_LOOP_MAX_CHARS_ENV, "4000001"),
        ] {
            let err = TurnLimits::from_lookup(lookup_from(&[(var, bad)])).expect_err(bad);
            assert!(matches!(err, TurnLimitsError::OutOfRange { var: v, .. } if v == var));
        }
    }

    #[test]
    fn tool_time_budget_default_covers_shell_exec_timeout() {
        use crate::shell_exec::SHELL_EXEC_TIMEOUT_SECS_DEFAULT;

        let limits = TurnLimits::from_lookup(lookup_from(&[])).expect("defaults");
        assert_eq!(
            limits.agent_tool_time_budget_secs,
            AgentToolTimeBudgetSecs::DEFAULT
        );
        assert_eq!(limits.agent_tool_time_budget_secs.get(), 600);
        assert!(
            limits.agent_tool_time_budget_secs.get() >= SHELL_EXEC_TIMEOUT_SECS_DEFAULT,
            "per-wake tool budget must allow one shell_exec at default timeout"
        );
    }

    #[test]
    fn tool_time_budget_bounds_accepted_at_edges() {
        for (raw, expected) in [("30", 30), ("3600", 3600)] {
            let limits = TurnLimits::from_lookup(lookup_from(&[(
                KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV,
                raw,
            )]))
            .expect("in range");
            assert_eq!(limits.agent_tool_time_budget_secs.get(), expected);
        }
    }

    #[test]
    fn tool_time_budget_out_of_range_rejected() {
        for value in ["29", "3601", "nope"] {
            let err = TurnLimits::from_lookup(lookup_from(&[(
                KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV,
                value,
            )]))
            .expect_err("invalid");
            assert_eq!(
                err,
                TurnLimitsError::OutOfRange {
                    var: KREWOS_AGENT_TOOL_TIME_BUDGET_SECS_ENV,
                    value: value.into(),
                    min: 30,
                    max: 3600,
                }
            );
        }
    }

    #[test]
    fn admission_and_shared_budget_defaults() {
        let limits = TurnLimits::from_lookup(lookup_from(&[])).expect("defaults");
        assert_eq!(limits.group_queue_max.get(), 64);
        assert_eq!(limits.max_concurrent_turns.get(), 8);
        assert_eq!(limits.max_concurrent_tool_calls.get(), 8);
        assert_eq!(limits.turn_tool_calls_max.get(), 200);
    }

    #[test]
    fn admission_knobs_parse_and_reject_out_of_range() {
        let limits = TurnLimits::from_lookup(lookup_from(&[
            (KREWOS_GROUP_QUEUE_MAX_ENV, "4"),
            (KREWOS_MAX_CONCURRENT_TURNS_ENV, "2"),
            (KREWOS_MAX_CONCURRENT_TOOL_CALLS_ENV, "3"),
            (KREWOS_TURN_TOOL_CALLS_MAX_ENV, "12"),
        ]))
        .expect("valid");
        assert_eq!(limits.group_queue_max.get(), 4);
        assert_eq!(limits.max_concurrent_turns.get(), 2);
        assert_eq!(limits.max_concurrent_tool_calls.get(), 3);
        assert_eq!(limits.turn_tool_calls_max.get(), 12);
        for (var, bad) in [
            (KREWOS_GROUP_QUEUE_MAX_ENV, "0"),
            (KREWOS_GROUP_QUEUE_MAX_ENV, "1001"),
            (KREWOS_MAX_CONCURRENT_TURNS_ENV, "0"),
            (KREWOS_MAX_CONCURRENT_TURNS_ENV, "257"),
            (KREWOS_MAX_CONCURRENT_TOOL_CALLS_ENV, "x"),
            (KREWOS_TURN_TOOL_CALLS_MAX_ENV, "5001"),
        ] {
            let err = TurnLimits::from_lookup(lookup_from(&[(var, bad)])).expect_err(bad);
            assert!(matches!(err, TurnLimitsError::OutOfRange { var: v, .. } if v == var));
        }
    }
}

//! Readable words for server-computed presence (live announcer and `data-presence-labels`).

use krewos_events::Presence;

/// Human-readable state for screen readers and the presence JSON map (not shown on sigils).
pub fn presence_label(presence: Presence) -> &'static str {
    match presence {
        Presence::Idle => "idle",
        Presence::Queued => "waiting its turn",
        Presence::Thinking => "thinking",
        Presence::Speaking => "speaking",
        Presence::Tool => "using a tool",
        Presence::AwaitingApproval => "awaiting approval",
        Presence::Dreaming => "dreaming",
        Presence::Error => "in trouble",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_presence_has_a_distinct_label() {
        let mut labels: Vec<_> = Presence::ALL.into_iter().map(presence_label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), Presence::ALL.len());
    }
}

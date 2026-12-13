//! Per-user-message wake scheduler for group canal turns.
//!
//! One queue drives every member wake of a group turn: the opening fan-out, canal continuation
//! wakes after each post, and priority peer-PM wakes. Pure state machine — the async runner in
//! `turns.rs` executes wakes and reports what each one produced.

use std::collections::VecDeque;

use crate::turn_limits::WakesPerMemberMax;
use crate::turn_trace::GroupCanalStopReason;

/// Peer-PM chain depth: hops counted from a canal wake (opening / continuation = 0).
/// Priority PMs deeper than [`crate::PeerPmMaxHopDepth`] are stored as held (no wake).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct HopDepth(u8);

impl HopDepth {
    pub const ZERO: HopDepth = HopDepth(0);

    pub const fn new(depth: u8) -> Self {
        HopDepth(depth)
    }

    pub const fn get(self) -> u8 {
        self.0
    }

    /// Depth of a PM sent from a wake at `self` (saturating).
    pub const fn next(self) -> HopDepth {
        HopDepth(self.0.saturating_add(1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeKind {
    /// First fan-out over the addressed members.
    Opening,
    /// Canal continuation after another member posted.
    Continuation,
    /// Woken by a priority `send_to_agent` from `from_agent_id`.
    PeerPm {
        from_agent_id: String,
        depth: HopDepth,
    },
}

impl WakeKind {
    /// Depth of the acting wake (PMs it sends are one hop deeper).
    pub fn hop_depth(&self) -> HopDepth {
        match self {
            WakeKind::Opening | WakeKind::Continuation => HopDepth::ZERO,
            WakeKind::PeerPm { depth, .. } => *depth,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake {
    pub member_id: String,
    pub kind: WakeKind,
}

/// Priority PM persisted during a wake that still wakes its recipient (not downgraded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityPmSent {
    pub to_agent_id: String,
    pub depth: HopDepth,
}

/// What one executed wake produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WakeReport {
    pub posted: bool,
    pub priority_pms: Vec<PriorityPmSent>,
}

#[derive(Debug)]
pub struct GroupWakeScheduler {
    queue: VecDeque<Wake>,
    active: Vec<String>,
    frozen: Vec<String>,
    wakes_run: usize,
    wakes_per_member: WakesPerMemberMax,
    last_opening_poster: Option<String>,
    cap_reached: bool,
    user_preempted: bool,
}

impl GroupWakeScheduler {
    pub fn new(members_to_run: &[String], wakes_per_member: WakesPerMemberMax) -> Self {
        let mut active: Vec<String> = Vec::with_capacity(members_to_run.len());
        for member_id in members_to_run {
            if !active.contains(member_id) {
                active.push(member_id.clone());
            }
        }
        let queue = active
            .iter()
            .map(|member_id| Wake {
                member_id: member_id.clone(),
                kind: WakeKind::Opening,
            })
            .collect();
        Self {
            queue,
            active,
            frozen: Vec::new(),
            wakes_run: 0,
            wakes_per_member,
            last_opening_poster: None,
            cap_reached: false,
            user_preempted: false,
        }
    }

    pub fn with_frozen_members<I>(mut self, frozen_members: I) -> Self
    where
        I: IntoIterator<Item = String>,
    {
        for member_id in frozen_members {
            self.freeze_member(&member_id);
        }
        self
    }

    /// Freeze `member_id` for the remainder of this group turn while awaiting operator approval
    /// or Vault input: removes any pending wakes for `member_id` and ignores subsequent
    /// `Continuation` or `PeerPm` wakes targeting it while peers finish their own wakes.
    pub fn freeze_member(&mut self, member_id: &str) {
        if !self.frozen.iter().any(|m| m == member_id) {
            self.frozen.push(member_id.to_string());
        }
        self.queue.retain(|pending| pending.member_id != member_id);
    }

    pub fn is_frozen(&self, member_id: &str) -> bool {
        self.frozen.iter().any(|m| m == member_id)
    }

    /// Recomputed as PM-woken members join the active set.
    pub fn cap(&self) -> usize {
        self.wakes_per_member.get() * self.active.len().max(1)
    }

    pub fn wakes_run(&self) -> usize {
        self.wakes_run
    }

    /// Addressed members plus every member woken by a priority PM during this turn.
    #[cfg(test)]
    pub fn active_members(&self) -> &[String] {
        &self.active
    }

    pub fn next_wake(&mut self) -> Option<Wake> {
        while let Some(front) = self.queue.front() {
            if self.is_frozen(&front.member_id) {
                self.queue.pop_front();
                continue;
            }
            break;
        }
        if self.queue.is_empty() {
            return None;
        }
        if self.wakes_run >= self.cap() {
            self.cap_reached = true;
            return None;
        }
        self.queue.pop_front()
    }

    pub fn record(&mut self, wake: &Wake, report: WakeReport) {
        self.wakes_run += 1;
        // Recipients run next, in send order, ahead of pending canal wakes (unless frozen).
        for pm in report.priority_pms.iter().rev() {
            if self.is_frozen(&pm.to_agent_id) {
                continue;
            }
            if !self.active.contains(&pm.to_agent_id) {
                self.active.push(pm.to_agent_id.clone());
            }
            let already_pending = self.queue.iter().any(|pending| {
                pending.member_id == pm.to_agent_id
                    && matches!(&pending.kind, WakeKind::PeerPm { from_agent_id, .. }
                        if *from_agent_id == wake.member_id)
            });
            if !already_pending {
                self.queue.push_front(Wake {
                    member_id: pm.to_agent_id.clone(),
                    kind: WakeKind::PeerPm {
                        from_agent_id: wake.member_id.clone(),
                        depth: pm.depth,
                    },
                });
            }
        }
        match &wake.kind {
            WakeKind::Opening => {
                if report.posted {
                    self.last_opening_poster = Some(wake.member_id.clone());
                }
                let opening_batch_done = !self
                    .queue
                    .iter()
                    .any(|pending| pending.kind == WakeKind::Opening);
                if opening_batch_done && let Some(poster) = self.last_opening_poster.take() {
                    self.enqueue_continuations_after_post(&poster);
                }
            }
            WakeKind::Continuation | WakeKind::PeerPm { .. } => {
                if report.posted {
                    self.enqueue_continuations_after_post(&wake.member_id);
                }
            }
        }
    }

    /// Drop all pending wakes because a newer user message preempted this group turn.
    pub fn preempt(&mut self) {
        self.queue.clear();
        self.last_opening_poster = None;
        self.user_preempted = true;
    }

    pub fn is_preempted(&self) -> bool {
        self.user_preempted
    }

    pub fn stop_reason(&self) -> GroupCanalStopReason {
        if self.user_preempted {
            GroupCanalStopReason::UserPreempted
        } else if self.cap_reached {
            GroupCanalStopReason::CapReached
        } else {
            GroupCanalStopReason::Quiescence
        }
    }

    /// Wake every other active non-frozen member after `poster_id` posts on the canal.
    fn enqueue_continuations_after_post(&mut self, poster_id: &str) {
        for member_id in &self.active {
            if member_id.as_str() == poster_id || self.is_frozen(member_id) {
                continue;
            }
            if !self
                .queue
                .iter()
                .any(|pending| pending.member_id == *member_id)
            {
                self.queue.push_back(Wake {
                    member_id: member_id.clone(),
                    kind: WakeKind::Continuation,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn posted() -> WakeReport {
        WakeReport {
            posted: true,
            priority_pms: Vec::new(),
        }
    }

    fn silent() -> WakeReport {
        WakeReport::default()
    }

    fn pm_to(to: &str, depth: u8) -> WakeReport {
        WakeReport {
            posted: false,
            priority_pms: vec![PriorityPmSent {
                to_agent_id: to.into(),
                depth: HopDepth::new(depth),
            }],
        }
    }

    /// Run the scheduler with scripted reports; returns `(member, kind)` in execution order.
    fn drive(
        members: &[&str],
        report_for: impl FnMut(&Wake) -> WakeReport,
    ) -> (Vec<Wake>, GroupWakeScheduler) {
        drive_with_cap(members, WakesPerMemberMax::DEFAULT, report_for)
    }

    fn drive_with_cap(
        members: &[&str],
        wakes_per_member: WakesPerMemberMax,
        mut report_for: impl FnMut(&Wake) -> WakeReport,
    ) -> (Vec<Wake>, GroupWakeScheduler) {
        let mut scheduler = GroupWakeScheduler::new(&ids(members), wakes_per_member);
        let mut ran = Vec::new();
        while let Some(wake) = scheduler.next_wake() {
            let report = report_for(&wake);
            scheduler.record(&wake, report);
            ran.push(wake);
        }
        (ran, scheduler)
    }

    fn members_of(ran: &[Wake]) -> Vec<&str> {
        ran.iter().map(|w| w.member_id.as_str()).collect()
    }

    #[test]
    fn hop_depth_next_saturates() {
        assert_eq!(HopDepth::new(1).next(), HopDepth::new(2));
        assert_eq!(HopDepth::new(255).next(), HopDepth::new(255));
    }

    #[test]
    fn opening_batch_then_continuation_excluding_last_poster() {
        let mut posts = 0;
        let (ran, scheduler) = drive(&["a", "b", "c"], |wake| match wake.kind {
            WakeKind::Opening if posts < 3 => {
                posts += 1;
                posted()
            }
            _ => silent(),
        });
        assert_eq!(members_of(&ran), vec!["a", "b", "c", "a", "b"]);
        assert!(matches!(ran[3].kind, WakeKind::Continuation));
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::Quiescence);
    }

    #[test]
    fn silent_opening_batch_is_quiescent() {
        let (ran, scheduler) = drive(&["a", "b"], |_| silent());
        assert_eq!(members_of(&ran), vec!["a", "b"]);
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::Quiescence);
    }

    #[test]
    fn single_active_member_does_not_requeue_itself_after_a_post() {
        let mut replies = vec![posted(), posted(), silent()].into_iter();
        let (ran, scheduler) = drive(&["morgan"], |_| replies.next().unwrap_or_default());
        assert_eq!(members_of(&ran), vec!["morgan"]);
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::Quiescence);
    }

    #[test]
    fn priority_pm_wakes_recipient_next_and_joins_active() {
        let (ran, scheduler) = drive(&["morgan", "riley"], |wake| {
            match (wake.member_id.as_str(), &wake.kind) {
                ("morgan", WakeKind::Opening) => pm_to("jordan", 1),
                _ => silent(),
            }
        });
        assert_eq!(members_of(&ran), vec!["morgan", "jordan", "riley"]);
        assert_eq!(
            ran[1].kind,
            WakeKind::PeerPm {
                from_agent_id: "morgan".into(),
                depth: HopDepth::new(1)
            }
        );
        assert_eq!(
            scheduler.active_members(),
            ids(&["morgan", "riley", "jordan"])
        );
        assert_eq!(scheduler.cap(), 3 * WakesPerMemberMax::DEFAULT.get());
    }

    #[test]
    fn post_from_a_pm_woken_member_triggers_continuation_of_others() {
        let (ran, _) = drive(&["morgan"], |wake| {
            match (wake.member_id.as_str(), &wake.kind) {
                ("morgan", WakeKind::Opening) => pm_to("jordan", 1),
                ("jordan", WakeKind::PeerPm { .. }) => posted(),
                _ => silent(),
            }
        });
        assert_eq!(members_of(&ran), vec!["morgan", "jordan", "morgan"]);
        assert_eq!(ran[2].kind, WakeKind::Continuation);
    }

    #[test]
    fn continuation_is_not_queued_twice_for_a_pending_member() {
        let (ran, _) = drive(&["a", "b", "c"], |wake| match wake.kind {
            WakeKind::Opening => posted(),
            _ => silent(),
        });
        let continuations: Vec<&str> = ran
            .iter()
            .filter(|w| w.kind == WakeKind::Continuation)
            .map(|w| w.member_id.as_str())
            .collect();
        assert_eq!(continuations, vec!["a", "b"]);
    }

    #[test]
    fn wake_cap_stops_a_never_silent_canal() {
        let (ran, scheduler) = drive(&["a", "b"], |_| posted());
        assert_eq!(ran.len(), 2 * WakesPerMemberMax::DEFAULT.get());
        assert_eq!(scheduler.wakes_run(), ran.len());
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::CapReached);
    }

    #[test]
    fn configured_wake_budget_sets_the_cap() {
        let three = WakesPerMemberMax::new(3).expect("in range");
        let (ran, scheduler) = drive_with_cap(&["a", "b"], three, |_| posted());
        assert_eq!(ran.len(), 6);
        assert_eq!(scheduler.cap(), 6);
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::CapReached);
    }

    #[test]
    fn each_member_receives_at_most_one_opening_wake() {
        let (ran, _) = drive(&["a", "b", "c", "d"], |wake| match wake.kind {
            WakeKind::Opening => posted(),
            _ => silent(),
        });
        let mut opening_per_member: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for wake in &ran {
            if wake.kind == WakeKind::Opening {
                *opening_per_member
                    .entry(wake.member_id.as_str())
                    .or_insert(0) += 1;
            }
        }
        for member in ["a", "b", "c", "d"] {
            assert_eq!(
                opening_per_member.get(member).copied().unwrap_or(0),
                1,
                "member {member} opening wake count"
            );
        }
    }

    #[test]
    fn duplicate_priority_pm_pair_wakes_once() {
        let (ran, _) = drive(&["morgan"], |wake| {
            match (wake.member_id.as_str(), &wake.kind) {
                ("morgan", WakeKind::Opening) => WakeReport {
                    posted: false,
                    priority_pms: vec![
                        PriorityPmSent {
                            to_agent_id: "jordan".into(),
                            depth: HopDepth::new(1),
                        },
                        PriorityPmSent {
                            to_agent_id: "jordan".into(),
                            depth: HopDepth::new(1),
                        },
                    ],
                },
                _ => silent(),
            }
        });
        assert_eq!(members_of(&ran), vec!["morgan", "jordan"]);
    }

    #[test]
    fn preempt_clears_pending_wakes_and_sets_user_preempted_stop_reason() {
        let mut scheduler =
            GroupWakeScheduler::new(&ids(&["a", "b", "c"]), WakesPerMemberMax::DEFAULT);
        let first = scheduler.next_wake().expect("first wake");
        assert_eq!(first.member_id, "a");
        scheduler.record(&first, posted());
        scheduler.preempt();
        assert!(scheduler.is_preempted());
        assert_eq!(scheduler.next_wake(), None);
        assert_eq!(scheduler.stop_reason(), GroupCanalStopReason::UserPreempted);
    }

    #[test]
    fn frozen_member_ignores_continuations_and_priority_pms_while_peers_finish() {
        let mut scheduler =
            GroupWakeScheduler::new(&ids(&["a", "b", "c"]), WakesPerMemberMax::DEFAULT);
        let mut ran = Vec::new();
        while let Some(wake) = scheduler.next_wake() {
            let report = match (wake.member_id.as_str(), &wake.kind) {
                ("a", WakeKind::Opening) => {
                    scheduler.freeze_member("a");
                    silent()
                }
                ("b", WakeKind::Opening) => WakeReport {
                    posted: true,
                    priority_pms: vec![PriorityPmSent {
                        to_agent_id: "a".into(),
                        depth: HopDepth::new(1),
                    }],
                },
                ("c", WakeKind::Opening) => posted(),
                _ => silent(),
            };
            scheduler.record(&wake, report);
            ran.push(wake);
        }
        assert_eq!(
            members_of(&ran),
            vec!["a", "b", "c", "b"],
            "frozen member `a` must never wake again while `b` and `c` complete their turn"
        );
    }

    #[test]
    fn pre_seeded_frozen_members_do_not_wake_on_opening_or_peer_pm() {
        let mut scheduler = GroupWakeScheduler::new(&ids(&["a", "b"]), WakesPerMemberMax::DEFAULT)
            .with_frozen_members(vec!["a".into()]);
        let mut ran = Vec::new();
        while let Some(wake) = scheduler.next_wake() {
            let report = match wake.member_id.as_str() {
                "b" => pm_to("a", 1),
                _ => silent(),
            };
            scheduler.record(&wake, report);
            ran.push(wake);
        }
        assert_eq!(members_of(&ran), vec!["b"]);
    }
}

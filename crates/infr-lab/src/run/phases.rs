//! When things happen in a run, and what the lab's own client saw in each phase.

use std::time::Duration;

use crate::label::{Symptom, Window, onset};
use crate::traffic::DriveOutcome;

const S: u64 = 1_000_000_000;
/// The alert fires this long after the fault slot starts, and the predictor is asked this long after it.
pub const ALERT_AFTER_SLOT: Duration = Duration::from_secs(60);
pub const DECISION_AFTER_SLOT: Duration = Duration::from_secs(240);
/// A distractor happens this long before the fault. A benign change only distracts if it is close.
pub const DISTRACTOR_BEFORE_SLOT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhaseDurations {
    /// How long to wait for the target to be healthy before giving up.
    pub settle_timeout: Duration,
    pub baseline: Duration,
    pub fault: Duration,
    pub recovery: Duration,
}

impl PhaseDurations {
    /// How long after the slot the alert fires: 60 seconds, or a fifth of a fault phase shorter than five minutes.
    pub fn alert_after_slot(&self) -> Duration {
        ALERT_AFTER_SLOT.min(self.fault / 5)
    }

    /// How long after the slot the predictor is asked: 240 seconds, or four fifths of a shorter fault phase.
    /// It always falls inside the fault phase, so the fault is still active when the case is cut.
    pub fn decision_after_slot(&self) -> Duration {
        DECISION_AFTER_SLOT.min(self.fault * 4 / 5)
    }
}

impl Default for PhaseDurations {
    fn default() -> PhaseDurations {
        PhaseDurations { settle_timeout: Duration::from_secs(600), baseline: Duration::from_secs(600), fault: Duration::from_secs(300), recovery: Duration::from_secs(180) }
    }
}

/// The moments of one run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Times {
    pub baseline_start_ns: u64,
    pub slot_ns: u64,
    pub removed_at_ns: u64,
    pub end_ns: u64,
}

fn window(outcomes: &[&DriveOutcome]) -> Window {
    let mut latencies: Vec<u64> = outcomes.iter().map(|o| o.latency_us).collect();
    latencies.sort_unstable();
    let p95_ms = match latencies.len() {
        0 => 0.0,
        n => latencies[((0.95 * n as f64).ceil() as usize).clamp(1, n) - 1] as f64 / 1_000.0,
    };
    Window { requests: outcomes.len() as u64, failed: outcomes.iter().filter(|o| o.failed()).count() as u64, timeouts: outcomes.iter().filter(|o| o.timed_out).count() as u64, p95_ms }
}

/// The symptom as the lab's own driver saw it: the baseline against the fault window, and when
/// it began. The onset is the moment the first bad answer was known, in the first ten-second
/// stretch of the fault window that shows the symptom: a request is dated when it was sent, and
/// its failure or its slowness is known when it ends. No stretch reaches past the fault's removal.
pub fn symptom_from_outcomes(outcomes: &[DriveOutcome], times: &Times) -> Symptom {
    let between = |from: u64, to: u64| -> Vec<&DriveOutcome> { outcomes.iter().filter(|o| from <= o.ts_ns && o.ts_ns < to).collect() };
    let baseline = window(&between(times.baseline_start_ns, times.slot_ns));
    let fault = window(&between(times.slot_ns, times.removed_at_ns));
    let until = |from: u64| (from + 10 * S).min(times.removed_at_ns);
    let stretches: Vec<(u64, Window)> = (times.slot_ns..times.removed_at_ns).step_by((10 * S) as usize).map(|from| (from, window(&between(from, until(from))))).collect();
    let onset_ns = onset(&baseline, &stretches).map(|from| {
        let slow_us = (1.5 * baseline.p95_ms * 1_000.0) as u64;
        let bad = |o: &&DriveOutcome| o.failed() || (baseline.p95_ms > 0.0 && o.latency_us >= slow_us);
        between(from, until(from)).into_iter().filter(bad).map(|o| o.ts_ns + o.latency_us * 1_000).min().unwrap_or(from)
    });
    Symptom { baseline, fault, onset_ns }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(ts_s: u64, status: u16, latency_ms: u64) -> DriveOutcome {
        DriveOutcome { ts_ns: ts_s * S, status, timed_out: status == 0, latency_us: latency_ms * 1_000, served_by: None, route: None }
    }

    #[test]
    fn windows_onset_and_timeouts_come_from_the_drivers_own_outcomes() {
        let times = Times { baseline_start_ns: 0, slot_ns: 600 * S, removed_at_ns: 900 * S, end_ns: 1_080 * S };
        let mut outcomes: Vec<DriveOutcome> = (0..600).map(|t| outcome(t, 200, 10)).collect();
        // The fault starts to bite 40 seconds into the slot: half the requests time out after 2 s.
        outcomes.extend((600..900).map(|t| if t >= 640 && t % 2 == 0 { outcome(t, 0, 2_000) } else { outcome(t, 200, 10) }));
        // Recovery traffic is in neither window.
        outcomes.extend((900..1_080).map(|t| outcome(t, 500, 10)));
        let s = symptom_from_outcomes(&outcomes, &times);
        assert_eq!((s.baseline.requests, s.baseline.failed, s.baseline.p95_ms), (600, 0, 10.0));
        assert_eq!((s.fault.requests, s.fault.failed, s.fault.timeouts), (300, 130, 130));
        assert_eq!(s.fault.p95_ms, 2_000.0);
        // The first bad request was sent at 640 s and its timeout was known two seconds later.
        assert_eq!(s.onset_ns, Some(642 * S));
    }

    #[test]
    fn alert_and_decision_keep_their_offsets_and_shrink_with_a_short_fault_phase() {
        let standard = PhaseDurations::default();
        assert_eq!((standard.alert_after_slot().as_secs(), standard.decision_after_slot().as_secs()), (60, 240));
        // A five-second fault phase, as the runner's own tests use: the decision still falls inside it.
        let short = PhaseDurations { fault: Duration::from_secs(5), ..standard };
        assert_eq!((short.alert_after_slot().as_secs(), short.decision_after_slot().as_secs()), (1, 4));
    }

    #[test]
    fn a_driver_that_recorded_nothing_gives_empty_windows_and_no_onset() {
        let times = Times { baseline_start_ns: 0, slot_ns: 600 * S, removed_at_ns: 900 * S, end_ns: 1_080 * S };
        let s = symptom_from_outcomes(&[], &times);
        assert_eq!((s.baseline.requests, s.fault.requests, s.onset_ns), (0, 0, None));
    }

    #[test]
    fn the_onset_is_when_the_first_bad_answer_was_known_and_not_the_start_of_its_stretch() {
        // A 45-second fault whose decision time is 36 s in. Requests are fine until 37 s in.
        let times = Times { baseline_start_ns: 0, slot_ns: 30 * S, removed_at_ns: 75 * S, end_ns: 95 * S };
        let mut outcomes: Vec<DriveOutcome> = (0..30).flat_map(|t| (0..20).map(move |_| outcome(t, 200, 10))).collect();
        outcomes.extend((30..75).flat_map(|t| (0..20).map(move |_| if t >= 67 { outcome(t, 502, 10) } else { outcome(t, 200, 10) })));
        let s = symptom_from_outcomes(&outcomes, &times);
        let decision_ns = (30 + 36) * S;
        assert!(s.onset_ns.is_some_and(|onset| onset > decision_ns && onset >= 67 * S), "{:?}", s.onset_ns);
    }

    #[test]
    fn traffic_after_the_fault_was_removed_gives_no_onset() {
        // The fault window ends at 75 s, in the middle of a ten-second stretch. Nothing failed
        // before that. Requests failed afterwards, during recovery.
        let times = Times { baseline_start_ns: 0, slot_ns: 30 * S, removed_at_ns: 75 * S, end_ns: 95 * S };
        let mut outcomes: Vec<DriveOutcome> = (0..75).flat_map(|t| (0..20).map(move |_| outcome(t, 200, 10))).collect();
        outcomes.extend((75..80).flat_map(|t| (0..20).map(move |_| outcome(t, 502, 10))));
        assert_eq!(symptom_from_outcomes(&outcomes, &times).onset_ns, None);
    }
}

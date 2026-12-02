//! The answer key of one run: what was injected, whether it took effect, and what the lab's
//! own client saw. A predictor never reads this. Only the scorer does.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::scenario::{Cause, Split, Target};

/// A window with fewer requests than this says nothing about the system. It says the driver
/// was not measuring.
pub const MIN_REQUESTS: u64 = 200;

/// What the lab's own client saw over a stretch of time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub requests: u64,
    /// Requests that timed out or returned a status outside 200 to 399.
    pub failed: u64,
    /// The part of `failed` that timed out.
    pub timeouts: u64,
    /// A timeout counts at the timeout value.
    pub p95_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Symptom {
    pub baseline: Window,
    pub fault: Window,
    /// The start of the first ten-second stretch of the fault window that already shows the symptom.
    pub onset_ns: Option<u64>,
}

/// What became of one action.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionResult {
    pub entity: String,
    pub mechanism: String,
    pub attempted_ns: u64,
    pub effective_from_ns: Option<u64>,
    pub reverted_ns: Option<u64>,
    pub verified_effect: bool,
    pub verified_revert: bool,
    /// What was actually hit, such as the pod names.
    pub scope: String,
    /// Why verification failed, when it did.
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// The run can be scored: a fault with a symptom, or a quiet control.
    Valid,
    /// The fault was delivered and the system absorbed it.
    Silent,
    /// The lab did not deliver the fault.
    InjectionFailed,
    /// The lab was not measuring.
    HarnessFailed,
    /// A control that showed a symptom of its own.
    ControlSymptomatic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub case_id: String,
    pub scenario_id: String,
    pub scenario_version: u32,
    pub attempt: u32,
    pub target: Target,
    pub split: Split,
    pub causes: Vec<Cause>,
    pub is_control: bool,
    pub observed: bool,
    pub baseline_start_ns: u64,
    /// When the fault slot begins. For a control, the moment a fault would have begun.
    pub slot_ns: u64,
    pub alert_ns: u64,
    /// The moment a predictor is asked. A case holds nothing that was not known by then.
    pub decision_ns: u64,
    pub removed_at_ns: u64,
    pub end_ns: u64,
    pub faults: Vec<ActionResult>,
    pub distractors: Vec<ActionResult>,
    pub symptom: Symptom,
    pub status: Status,
    /// Per data source: whether it delivered anything for this run.
    pub coverage: BTreeMap<String, bool>,
}

impl Label {
    /// Whether the symptom had begun by the decision time. A fault that first shows in the last
    /// minute of its window counts in the totals of the run, and not among the cases a predictor
    /// could have diagnosed when it was asked.
    pub fn diagnosable_at_decision(&self) -> bool {
        self.status == Status::Valid && !self.is_control && self.symptom.onset_ns.is_some_and(|onset| onset <= self.decision_ns)
    }
}

/// Whether the fault window is worse than the baseline: the failure share is up by at least two
/// percentage points, from the request counts themselves, or the p95 latency is up by at least half.
pub fn symptom_present(s: &Symptom) -> bool {
    worse(&s.baseline, &s.fault)
}

fn worse(baseline: &Window, fault: &Window) -> bool {
    let (b_requests, b_failed, f_requests, f_failed) = (u128::from(baseline.requests), u128::from(baseline.failed), u128::from(fault.requests), u128::from(fault.failed));
    if b_requests == 0 || f_requests == 0 {
        return false;
    }
    let failures_up = f_failed * b_requests * 100 >= b_failed * f_requests * 100 + 2 * b_requests * f_requests;
    let slower = baseline.p95_ms > 0.0 && fault.p95_ms >= 1.5 * baseline.p95_ms;
    failures_up || slower
}

/// The start of the first stretch that already shows the symptom against the baseline. `stretches`
/// are the fault window cut into ten-second pieces, each with its start time.
pub fn onset(baseline: &Window, stretches: &[(u64, Window)]) -> Option<u64> {
    stretches.iter().find(|(_, window)| worse(baseline, window)).map(|(start_ns, _)| *start_ns)
}

/// What a run amounts to. The order of the rules matters: a run that was not measured is
/// never anything else, and an injection that was not verified is never a silent fault.
pub fn judge(symptom: &Symptom, is_control: bool, faults: &[ActionResult]) -> Status {
    if symptom.baseline.requests < MIN_REQUESTS || symptom.fault.requests < MIN_REQUESTS {
        return Status::HarnessFailed;
    }
    let present = symptom_present(symptom);
    if is_control {
        return if present { Status::ControlSymptomatic } else { Status::Valid };
    }
    if faults.is_empty() || faults.iter().any(|f| !f.verified_effect) {
        return Status::InjectionFailed;
    }
    if present { Status::Valid } else { Status::Silent }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(requests: u64, failed: u64, p95_ms: f64) -> Window {
        Window { requests, failed, timeouts: 0, p95_ms }
    }

    fn symptom(baseline: Window, fault: Window) -> Symptom {
        Symptom { baseline, fault, onset_ns: None }
    }

    fn verified(entity: &str) -> ActionResult {
        ActionResult { entity: entity.into(), verified_effect: true, verified_revert: true, ..ActionResult::default() }
    }

    fn unverified(entity: &str) -> ActionResult {
        ActionResult { entity: entity.into(), note: "the fingerprint did not change".into(), ..ActionResult::default() }
    }

    #[test]
    fn rise_of_exactly_two_points_from_counts_is_a_symptom() {
        assert!(symptom_present(&symptom(win(1000, 10, 100.0), win(1000, 30, 100.0))));
        assert!(!symptom_present(&symptom(win(1000, 10, 100.0), win(1000, 29, 100.0))));
        // Windows of different sizes: 1 percent of 3,000 against 3 percent of 700.
        assert!(symptom_present(&symptom(win(3000, 30, 100.0), win(700, 21, 100.0))));
        assert!(!symptom_present(&symptom(win(3000, 30, 100.0), win(700, 20, 100.0))));
    }

    #[test]
    fn p95_rise_of_half_is_a_symptom() {
        assert!(symptom_present(&symptom(win(1000, 0, 100.0), win(1000, 0, 150.0))));
        assert!(!symptom_present(&symptom(win(1000, 0, 100.0), win(1000, 0, 149.0))));
    }

    #[test]
    fn two_windows_with_nothing_measured_show_no_symptom() {
        assert!(!symptom_present(&symptom(win(0, 0, 0.0), win(0, 0, 0.0))));
        assert!(!symptom_present(&symptom(win(1000, 0, 0.0), win(1000, 0, 0.0))));
    }

    #[test]
    fn verified_fault_without_symptom_is_silent() {
        assert_eq!(judge(&symptom(win(1000, 10, 100.0), win(1000, 20, 120.0)), false, &[verified("cart")]), Status::Silent);
    }

    #[test]
    fn unverified_fault_is_a_failed_injection_even_with_a_symptom() {
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(1000, 500, 100.0)), false, &[unverified("cart")]), Status::InjectionFailed);
    }

    #[test]
    fn compound_with_one_unverified_arm_is_a_failed_injection() {
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(1000, 500, 100.0)), false, &[verified("cart"), unverified("payment")]), Status::InjectionFailed);
    }

    #[test]
    fn a_fault_run_with_no_recorded_action_is_a_failed_injection() {
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(1000, 500, 100.0)), false, &[]), Status::InjectionFailed);
    }

    #[test]
    fn too_few_requests_is_a_harness_failure_not_a_quiet_run() {
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(0, 0, 0.0)), false, &[verified("cart")]), Status::HarnessFailed);
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(0, 0, 0.0)), true, &[]), Status::HarnessFailed);
        assert_eq!(judge(&symptom(win(199, 0, 100.0), win(1000, 0, 100.0)), true, &[]), Status::HarnessFailed);
    }

    #[test]
    fn control_with_symptom_is_kept_under_its_own_status() {
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(1000, 50, 100.0)), true, &[]), Status::ControlSymptomatic);
        assert_eq!(judge(&symptom(win(1000, 0, 100.0), win(1000, 5, 100.0)), true, &[]), Status::Valid);
    }

    #[test]
    fn onset_is_the_first_stretch_that_already_shows_the_symptom() {
        let baseline = win(6000, 6, 100.0);
        let stretches = [(1_000, win(100, 0, 100.0)), (2_000, win(100, 1, 110.0)), (3_000, win(100, 9, 100.0)), (4_000, win(100, 30, 400.0))];
        assert_eq!(onset(&baseline, &stretches), Some(3_000));
        assert_eq!(onset(&baseline, &stretches[..2]), None);
    }

    fn label(onset_ns: Option<u64>, status: Status, is_control: bool) -> Label {
        Label {
            case_id: "c1".into(),
            scenario_id: "s".into(),
            scenario_version: 1,
            attempt: 1,
            target: Target::OtelDemo,
            split: Split::Dev,
            causes: vec![],
            is_control,
            observed: true,
            baseline_start_ns: 0,
            slot_ns: 600,
            alert_ns: 660,
            decision_ns: 840,
            removed_at_ns: 900,
            end_ns: 1080,
            faults: vec![],
            distractors: vec![],
            symptom: Symptom { onset_ns, ..Symptom::default() },
            status,
            coverage: BTreeMap::new(),
        }
    }

    #[test]
    fn a_fault_that_first_shows_after_the_decision_time_was_not_diagnosable_when_asked() {
        assert!(label(Some(700), Status::Valid, false).diagnosable_at_decision());
        assert!(label(Some(840), Status::Valid, false).diagnosable_at_decision());
        assert!(!label(Some(850), Status::Valid, false).diagnosable_at_decision());
        assert!(!label(None, Status::Silent, false).diagnosable_at_decision());
        assert!(!label(Some(700), Status::Valid, true).diagnosable_at_decision());
    }

    #[test]
    fn a_label_survives_a_trip_through_json() {
        let l = label(Some(700), Status::Valid, false);
        assert_eq!(serde_json::from_str::<Label>(&serde_json::to_string(&l).unwrap()).unwrap(), l);
    }
}

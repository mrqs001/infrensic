//! Scoring ranked root-cause predictions against the answer keys.
//!
//! Scores are kept per target and per split and are never pooled. Every rate is a numerator, a
//! denominator and an interval, because a share of four cases and a share of forty do not say
//! the same thing. A predictor that wrote nothing, or said it failed, is counted as such: silence
//! is never read as a correct "nothing is wrong".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::label::{Label, Status};
use crate::scenario::{CauseType, Split, Target};

/// What the predictor says it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Ranked,
    /// Looked, and names no cause.
    Abstained,
    /// Could not produce an answer.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ranked {
    pub entity: String,
    #[serde(default)]
    pub cause_type: Option<CauseType>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prediction {
    pub case_id: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub ranked: Vec<Ranked>,
    /// The entities the predictor holds jointly responsible. When absent, its first ranked entity.
    #[serde(default)]
    pub root_cause_set: Option<Vec<String>>,
}

/// For one case: pod names, instance names and addresses, each mapped to the entity it belongs to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Aliases(pub BTreeMap<String, String>);

/// A share with its 95 percent Wilson interval.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub num: u32,
    pub den: u32,
    pub lo: f64,
    pub hi: f64,
}

impl Rate {
    pub fn new(num: u32, den: u32) -> Rate {
        if den == 0 {
            return Rate { num, den, lo: 0.0, hi: 1.0 };
        }
        // Wilson score interval at 95 percent.
        let (n, p, z) = (f64::from(den), f64::from(num) / f64::from(den), 1.959_963_984_540_054_f64);
        let centre = p + z * z / (2.0 * n);
        let spread = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt();
        let scale = 1.0 + z * z / n;
        Rate { num, den, lo: ((centre - spread) / scale).max(0.0), hi: ((centre + spread) / scale).min(1.0) }
    }

    /// `None` when nothing was counted.
    pub fn value(&self) -> Option<f64> {
        (self.den > 0).then(|| f64::from(self.num) / f64::from(self.den))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetScore {
    pub target: Target,
    pub split: Split,
    /// False when any case has no prediction or a failed one. Such a score is never compared with a floor.
    pub complete: bool,
    pub faults_valid: u32,
    pub silent: u32,
    pub injection_failed: u32,
    pub harness_failed: u32,
    pub controls_valid: u32,
    pub controls_symptomatic: u32,
    pub unobserved: u32,
    pub missing: u32,
    pub predictor_failed: u32,
    pub top1: Rate,
    pub top3: Rate,
    pub exact_set: Rate,
    pub abstain: Rate,
    pub false_cause: Rate,
    pub cause_type: Rate,
    pub unobserved_abstain: Rate,
    /// Top-1 over the scored faults whose symptom had begun by the decision time, which are the
    /// ones a predictor could have diagnosed when it was asked.
    pub top1_at_decision: Rate,
    /// Controls that showed a symptom of their own, for a person to look at.
    pub symptomatic_controls: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum ScoreError {
    DuplicateCase(String),
    /// Two labels share a case ID, as when a run directory was copied.
    DuplicateLabel(String),
    UnknownCase(String),
    Malformed(String),
}

impl fmt::Display for ScoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScoreError::DuplicateCase(id) => write!(f, "case {id} has two predictions"),
            ScoreError::DuplicateLabel(id) => write!(f, "case {id} has two labels"),
            ScoreError::UnknownCase(id) => write!(f, "a prediction names case {id}, which has no label"),
            ScoreError::Malformed(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for ScoreError {}

/// Running counts for one target and split.
#[derive(Default)]
struct Tally {
    faults_valid: u32,
    silent: u32,
    injection_failed: u32,
    harness_failed: u32,
    controls_valid: u32,
    controls_symptomatic: u32,
    unobserved: u32,
    missing: u32,
    predictor_failed: u32,
    top1: u32,
    top3: u32,
    exact_set: u32,
    abstained: u32,
    controls_answered: u32,
    false_causes: u32,
    typed: u32,
    type_right: u32,
    unobserved_abstained: u32,
    at_decision: u32,
    top1_at_decision: u32,
    symptomatic_controls: Vec<String>,
}

/// One score per target and split, in that order.
pub fn score(labels: &[Label], predictions: &[Prediction], aliases: &BTreeMap<String, Aliases>) -> Result<Vec<TargetScore>, ScoreError> {
    let mut known: BTreeSet<&str> = BTreeSet::new();
    for label in labels {
        if !known.insert(label.case_id.as_str()) {
            return Err(ScoreError::DuplicateLabel(label.case_id.clone()));
        }
    }
    let mut by_case: BTreeMap<&str, &Prediction> = BTreeMap::new();
    for p in predictions {
        if !known.contains(p.case_id.as_str()) {
            return Err(ScoreError::UnknownCase(p.case_id.clone()));
        }
        match (p.outcome, p.ranked.is_empty()) {
            (Outcome::Ranked, true) => return Err(ScoreError::Malformed(format!("case {}: outcome is ranked and the list is empty", p.case_id))),
            (Outcome::Abstained, false) => return Err(ScoreError::Malformed(format!("case {}: outcome is abstained and the list is not empty", p.case_id))),
            _ => {}
        }
        if p.outcome != Outcome::Ranked && p.root_cause_set.as_ref().is_some_and(|set| !set.is_empty()) {
            return Err(ScoreError::Malformed(format!("case {}: no ranked answer, and it still names a cause", p.case_id)));
        }
        if by_case.insert(&p.case_id, p).is_some() {
            return Err(ScoreError::DuplicateCase(p.case_id.clone()));
        }
    }

    let mut tallies: BTreeMap<(Target, Split), Tally> = BTreeMap::new();
    for label in labels {
        let t = tallies.entry((label.target, label.split)).or_default();
        let prediction = by_case.get(label.case_id.as_str()).copied();
        // A predictor cannot know which runs will count, so it owes an answer for every case.
        match prediction.map(|p| p.outcome) {
            None => t.missing += 1,
            Some(Outcome::Failed) => t.predictor_failed += 1,
            Some(_) => {}
        }
        let answered = prediction.filter(|p| p.outcome != Outcome::Failed);
        match (label.status, label.is_control) {
            (Status::HarnessFailed, _) => t.harness_failed += 1,
            (Status::ControlSymptomatic, _) => {
                t.controls_symptomatic += 1;
                t.symptomatic_controls.push(label.case_id.clone());
            }
            (Status::Silent, _) => t.silent += 1,
            (Status::InjectionFailed, _) => t.injection_failed += 1,
            (Status::Valid, true) => {
                t.controls_valid += 1;
                if let Some(p) = answered {
                    t.controls_answered += 1;
                    t.false_causes += u32::from(p.outcome == Outcome::Ranked);
                }
            }
            (Status::Valid, false) if !label.observed => {
                t.unobserved += 1;
                t.unobserved_abstained += u32::from(answered.is_some_and(|p| p.outcome == Outcome::Abstained));
            }
            (Status::Valid, false) => {
                t.faults_valid += 1;
                let at_decision = label.diagnosable_at_decision();
                t.at_decision += u32::from(at_decision);
                let Some(p) = answered else { continue };
                if p.outcome == Outcome::Abstained {
                    t.abstained += 1;
                    continue;
                }
                // Names are mapped through this case's own aliases. Pod names and addresses are
                // reused between runs, so another case's aliases say nothing here.
                let own = aliases.get(&label.case_id);
                let entity_of = |name: &str| own.and_then(|a| a.0.get(name)).map_or(name, String::as_str).to_string();
                let causes: BTreeSet<&str> = label.causes.iter().map(|c| c.entity.as_str()).collect();
                let ranked: Vec<String> = p.ranked.iter().map(|r| entity_of(&r.entity)).collect();
                let first_right = ranked.first().is_some_and(|e| causes.contains(e.as_str()));
                t.top1 += u32::from(first_right);
                t.top1_at_decision += u32::from(first_right && at_decision);
                t.top3 += u32::from(ranked.iter().take(3).any(|e| causes.contains(e.as_str())));
                let named: BTreeSet<String> = match &p.root_cause_set {
                    Some(set) => set.iter().map(|e| entity_of(e)).collect(),
                    None => ranked.first().cloned().into_iter().collect(),
                };
                t.exact_set += u32::from(named.iter().map(String::as_str).collect::<BTreeSet<_>>() == causes);
                if first_right && let Some(given) = p.ranked[0].cause_type {
                    t.typed += 1;
                    t.type_right += u32::from(label.causes.iter().any(|c| c.entity == ranked[0] && c.cause_type == given));
                }
            }
        }
    }

    Ok(tallies
        .into_iter()
        .map(|((target, split), t)| TargetScore {
            target,
            split,
            complete: t.missing == 0 && t.predictor_failed == 0,
            faults_valid: t.faults_valid,
            silent: t.silent,
            injection_failed: t.injection_failed,
            harness_failed: t.harness_failed,
            controls_valid: t.controls_valid,
            controls_symptomatic: t.controls_symptomatic,
            unobserved: t.unobserved,
            missing: t.missing,
            predictor_failed: t.predictor_failed,
            top1: Rate::new(t.top1, t.faults_valid),
            top3: Rate::new(t.top3, t.faults_valid),
            exact_set: Rate::new(t.exact_set, t.faults_valid),
            abstain: Rate::new(t.abstained, t.faults_valid),
            false_cause: Rate::new(t.false_causes, t.controls_answered),
            cause_type: Rate::new(t.type_right, t.typed),
            unobserved_abstain: Rate::new(t.unobserved_abstained, t.unobserved),
            top1_at_decision: Rate::new(t.top1_at_decision, t.at_decision),
            symptomatic_controls: t.symptomatic_controls,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::label::{ActionResult, Symptom, Window};
    use crate::scenario::Cause;

    fn base(case: &str, target: Target, split: Split) -> Label {
        Label {
            case_id: case.into(),
            scenario_id: "s".into(),
            scenario_version: 1,
            attempt: 1,
            target,
            split,
            causes: vec![],
            is_control: false,
            observed: true,
            baseline_start_ns: 0,
            slot_ns: 600,
            alert_ns: 660,
            decision_ns: 840,
            removed_at_ns: 900,
            end_ns: 1080,
            faults: vec![ActionResult { verified_effect: true, ..ActionResult::default() }],
            distractors: vec![],
            symptom: Symptom { baseline: Window::default(), fault: Window::default(), onset_ns: Some(700) },
            status: Status::Valid,
            coverage: BTreeMap::new(),
        }
    }

    fn compound(case: &str, causes: &[(&str, CauseType)]) -> Label {
        Label { causes: causes.iter().map(|(e, t)| Cause { entity: e.to_string(), cause_type: *t }).collect(), ..base(case, Target::OtelDemo, Split::Dev) }
    }

    fn fault(case: &str, entities: &[&str]) -> Label {
        compound(case, &entities.iter().map(|e| (*e, CauseType::Unavailable)).collect::<Vec<_>>())
    }

    fn fault_on(target: Target, split: Split, case: &str) -> Label {
        Label { causes: vec![Cause { entity: "cart".into(), cause_type: CauseType::Unavailable }], ..base(case, target, split) }
    }

    fn control(case: &str) -> Label {
        Label { is_control: true, faults: vec![], ..base(case, Target::OtelDemo, Split::Dev) }
    }

    fn symptomatic_control(case: &str) -> Label {
        Label { status: Status::ControlSymptomatic, ..control(case) }
    }

    fn silent(case: &str) -> Label {
        Label { status: Status::Silent, ..fault(case, &["cart"]) }
    }

    fn injection_failed(case: &str) -> Label {
        Label { status: Status::InjectionFailed, ..fault(case, &["cart"]) }
    }

    fn unobserved(case: &str, entities: &[&str]) -> Label {
        Label { observed: false, ..fault(case, entities) }
    }

    fn ranked(case: &str, entities: &[&str]) -> Prediction {
        Prediction { case_id: case.into(), outcome: Outcome::Ranked, ranked: entities.iter().map(|e| Ranked { entity: e.to_string(), cause_type: None, confidence: None }).collect(), root_cause_set: None }
    }

    fn ranked_set(case: &str, set: &[&str]) -> Prediction {
        Prediction { root_cause_set: Some(set.iter().map(|e| e.to_string()).collect()), ..ranked(case, &[set[0]]) }
    }

    fn ranked_typed(case: &str, entity: &str, cause_type: CauseType) -> Prediction {
        let mut p = ranked(case, &[entity]);
        p.ranked[0].cause_type = Some(cause_type);
        p
    }

    fn abstained(case: &str) -> Prediction {
        Prediction { case_id: case.into(), outcome: Outcome::Abstained, ranked: vec![], root_cause_set: None }
    }

    fn failed(case: &str) -> Prediction {
        Prediction { outcome: Outcome::Failed, ..abstained(case) }
    }

    fn aliases(case: &str, pairs: &[(&str, &str)]) -> BTreeMap<String, Aliases> {
        BTreeMap::from([(case.to_string(), Aliases(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()))])
    }

    fn none() -> BTreeMap<String, Aliases> {
        BTreeMap::new()
    }

    fn one(result: Result<Vec<TargetScore>, ScoreError>) -> TargetScore {
        let mut scores = result.unwrap();
        assert_eq!(scores.len(), 1);
        scores.remove(0)
    }

    #[test]
    fn pod_name_maps_to_service_through_that_cases_aliases() {
        let s = one(score(&[fault("c1", &["checkout"])], &[ranked("c1", &["checkout-7d9f8b6c5d-x2x4q"])], &aliases("c1", &[("checkout-7d9f8b6c5d-x2x4q", "checkout")])));
        assert_eq!((s.top1.num, s.top1.den), (1, 1));
    }

    #[test]
    fn another_cases_alias_is_not_applied() {
        let s = one(score(&[fault("c1", &["checkout"])], &[ranked("c1", &["10.42.0.9"])], &aliases("c2", &[("10.42.0.9", "checkout")])));
        assert_eq!(s.top1.num, 0);
    }

    #[test]
    fn unknown_entity_is_wrong_and_does_not_panic() {
        assert_eq!(one(score(&[fault("c1", &["checkout"])], &[ranked("c1", &["no-such-thing"])], &none())).top1.num, 0);
    }

    #[test]
    fn hit_at_rank_three_counts_for_top3_only() {
        let s = one(score(&[fault("c1", &["cart"])], &[ranked("c1", &["a", "b", "cart"])], &none()));
        assert_eq!((s.top1.num, s.top3.num), (0, 1));
        let fourth = one(score(&[fault("c1", &["cart"])], &[ranked("c1", &["a", "b", "c", "cart"])], &none()));
        assert_eq!(fourth.top3.num, 0);
    }

    #[test]
    fn compound_fault_needs_both_for_exact_set() {
        let l = fault("c1", &["cart", "payment"]);
        assert_eq!(one(score(&[l.clone()], &[ranked_set("c1", &["cart"])], &none())).exact_set.num, 0);
        assert_eq!(one(score(&[l.clone()], &[ranked_set("c1", &["payment", "cart"])], &none())).exact_set.num, 1);
        assert_eq!(one(score(&[l], &[ranked_set("c1", &["payment", "cart", "ad"])], &none())).exact_set.num, 0);
        // With no set given, the set is the first ranked entity.
        assert_eq!(one(score(&[fault("c1", &["cart"])], &[ranked("c1", &["cart", "ad"])], &none())).exact_set.num, 1);
    }

    #[test]
    fn cause_type_is_matched_against_the_named_entitys_own_type() {
        let l = compound("c1", &[("cart", CauseType::Unavailable), ("payment", CauseType::NetworkDelay)]);
        let s = one(score(&[l.clone()], &[ranked_typed("c1", "payment", CauseType::NetworkDelay)], &none()));
        assert_eq!((s.cause_type.num, s.cause_type.den), (1, 1));
        let wrong = one(score(&[l.clone()], &[ranked_typed("c1", "payment", CauseType::Unavailable)], &none()));
        assert_eq!((wrong.cause_type.num, wrong.cause_type.den), (0, 1));
        // No type given: the entity counts, and the type rate does not include the case.
        assert_eq!(one(score(&[l], &[ranked("c1", &["payment"])], &none())).cause_type.den, 0);
    }

    #[test]
    fn naming_a_cause_on_a_control_is_a_false_cause() {
        let s = one(score(&[control("c1"), control("c2")], &[ranked("c1", &["cart"]), abstained("c2")], &none()));
        assert_eq!((s.false_cause.num, s.false_cause.den, s.controls_valid), (1, 2, 2));
    }

    #[test]
    fn missing_prediction_on_a_control_is_not_a_correct_abstention() {
        let s = one(score(&[control("c1")], &[], &none()));
        assert_eq!((s.false_cause.den, s.missing, s.complete), (0, 1, false));
        assert_eq!(s.false_cause.value(), None);
    }

    #[test]
    fn failed_predictor_is_a_miss_and_is_counted_apart_from_abstention() {
        let s = one(score(&[fault("c1", &["cart"])], &[failed("c1")], &none()));
        assert_eq!((s.top1.num, s.top1.den, s.abstain.num, s.predictor_failed, s.complete), (0, 1, 0, 1, false));
        let a = one(score(&[fault("c1", &["cart"])], &[abstained("c1")], &none()));
        assert_eq!((a.top1.num, a.top1.den, a.abstain.num, a.predictor_failed, a.complete), (0, 1, 1, 0, true));
    }

    #[test]
    fn duplicate_case_in_predictions_is_an_error() {
        assert!(matches!(score(&[fault("c1", &["cart"])], &[ranked("c1", &["cart"]), ranked("c1", &["a"])], &none()), Err(ScoreError::DuplicateCase(_))));
    }

    #[test]
    fn a_prediction_for_a_case_nobody_ran_is_an_error() {
        assert!(matches!(score(&[fault("c1", &["cart"])], &[ranked("c9", &["cart"])], &none()), Err(ScoreError::UnknownCase(id)) if id == "c9"));
    }

    #[test]
    fn ranked_outcome_with_empty_list_is_malformed() {
        assert!(matches!(score(&[fault("c1", &["cart"])], &[ranked("c1", &[])], &none()), Err(ScoreError::Malformed(_))));
        let mut abstained_with_list = ranked("c1", &["cart"]);
        abstained_with_list.outcome = Outcome::Abstained;
        assert!(matches!(score(&[fault("c1", &["cart"])], &[abstained_with_list], &none()), Err(ScoreError::Malformed(_))));
    }

    #[test]
    fn silent_failed_and_symptomatic_runs_are_counted_and_excluded() {
        let s = one(score(&[silent("c1"), injection_failed("c2"), symptomatic_control("c3"), fault("c4", &["cart"])], &[ranked("c4", &["cart"])], &none()));
        assert_eq!((s.silent, s.injection_failed, s.controls_symptomatic, s.faults_valid, s.top1.den), (1, 1, 1, 1, 1));
        assert_eq!((s.false_cause.den, s.symptomatic_controls), (0, vec!["c3".to_string()]));
    }

    #[test]
    fn unobserved_case_is_scored_only_on_abstention() {
        let s = one(score(&[unobserved("c1", &["mid"])], &[abstained("c1")], &none()));
        assert_eq!((s.unobserved_abstain.num, s.unobserved_abstain.den, s.top1.den, s.unobserved), (1, 1, 0, 1));
        let named = one(score(&[unobserved("c1", &["mid"])], &[ranked("c1", &["mid"])], &none()));
        assert_eq!((named.unobserved_abstain.num, named.unobserved_abstain.den, named.top1.den), (0, 1, 0));
    }

    #[test]
    fn targets_and_splits_are_never_pooled() {
        let scores = score(&[fault_on(Target::OtelDemo, Split::Dev, "c1"), fault_on(Target::OtelDemo, Split::Sealed, "c2"), fault_on(Target::SystemdShop, Split::Dev, "c3")], &[], &none()).unwrap();
        assert_eq!(scores.len(), 3);
        assert_eq!(scores.iter().map(|s| (s.target, s.split, s.faults_valid, s.missing)).collect::<Vec<_>>(), vec![
            (Target::OtelDemo, Split::Dev, 1, 1),
            (Target::OtelDemo, Split::Sealed, 1, 1),
            (Target::SystemdShop, Split::Dev, 1, 1),
        ]);
    }

    #[test]
    fn a_fault_that_showed_only_after_the_decision_time_is_scored_and_kept_out_of_the_at_decision_rate() {
        let mut late = fault("c1", &["cart"]);
        late.symptom.onset_ns = Some(860); // the decision time is 840
        let s = one(score(&[late, fault("c2", &["cart"])], &[ranked("c1", &["cart"]), ranked("c2", &["cart"])], &none()));
        assert_eq!((s.top1.num, s.top1.den), (2, 2));
        assert_eq!((s.top1_at_decision.num, s.top1_at_decision.den), (1, 1));
    }

    #[test]
    fn wilson_interval_for_one_of_four() {
        let r = Rate::new(1, 4);
        assert!((r.lo - 0.0456).abs() < 1e-3 && (r.hi - 0.6994).abs() < 1e-3, "{r:?}");
        assert_eq!(r.value(), Some(0.25));
        let empty = Rate::new(0, 0);
        assert_eq!((empty.lo, empty.hi, empty.value()), (0.0, 1.0, None));
        let all = Rate::new(10, 10);
        assert!(all.hi > 0.999 && all.lo > 0.69 && all.lo < 0.73, "{all:?}");
    }

    #[test]
    fn the_same_case_listed_twice_is_refused() {
        // A run directory copied beside itself would count one answer twice.
        let labels = [fault("c1", &["cart"]), fault("c1", &["cart"]), fault("c2", &["mid"])];
        assert!(matches!(score(&labels, &[ranked("c1", &["cart"]), ranked("c2", &["x"])], &none()), Err(ScoreError::DuplicateLabel(id)) if id == "c1"));
    }

    #[test]
    fn an_abstention_that_still_names_a_cause_is_refused() {
        let hedged = Prediction { root_cause_set: Some(vec!["mid".into()]), ..abstained("c1") };
        assert!(matches!(score(&[fault("c1", &["cart"])], &[hedged], &none()), Err(ScoreError::Malformed(_))));
    }
}

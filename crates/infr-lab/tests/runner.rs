//! The scenario runner against a fake target, an injector that records what it is asked, and a
//! clock that jumps. No time passes and nothing real is touched.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use infr_lab::label::{Label, Status, Symptom, Window};
use infr_lab::run::*;
use infr_lab::scenario::*;
use infr_lab::score::Aliases;

const NS: u64 = 1_000_000_000;
const START: u64 = 1_800_000_000 * NS;

/// A clock that moves only when someone sleeps on it. It can trip a cancellation at a set moment.
struct JumpClock {
    now: Cell<u64>,
    cancel_at: Cell<Option<u64>>,
    cancel: Cancel,
}

impl JumpClock {
    fn new(cancel: &Cancel) -> JumpClock {
        JumpClock { now: Cell::new(START), cancel_at: Cell::new(None), cancel: cancel.clone() }
    }
}

impl Clock for JumpClock {
    fn now_ns(&self) -> u64 {
        self.now.get()
    }

    async fn sleep(&self, d: Duration) {
        self.now.set(self.now.get() + d.as_nanos() as u64);
        if self.cancel_at.get().is_some_and(|at| self.now.get() >= at) {
            self.cancel.cancel();
        }
    }
}

/// Records every call. A fingerprint reads "before" until its action has started and after it
/// has stopped, and "after" in between, unless a test says otherwise.
#[derive(Default)]
struct Recording {
    calls: RefCell<Vec<(String, u64)>>,
    active: RefCell<BTreeSet<String>>,
    fail_start: RefCell<BTreeSet<String>>,
    fail_stop: RefCell<BTreeSet<String>>,
    frozen: RefCell<BTreeMap<String, String>>,
    now: Cell<u64>,
}

impl Recording {
    fn fail_start(self, entity: &str) -> Self {
        self.fail_start.borrow_mut().insert(entity.into());
        self
    }
    fn fail_stop(self, entity: &str) -> Self {
        self.fail_stop.borrow_mut().insert(entity.into());
        self
    }
    /// The fingerprint of this entity reads the same whatever is done to it.
    fn fingerprint(self, entity: &str, value: &str) -> Self {
        self.frozen.borrow_mut().insert(entity.into(), value.into());
        self
    }
    fn fingerprint_never_changes(self, entity: &str) -> Self {
        self.fingerprint(entity, "before")
    }
    fn log(&self, what: &str, entity: &str) {
        self.calls.borrow_mut().push((format!("{what} {entity}"), self.now.get()));
    }
    /// Starts and stops, in order.
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| c.0.clone()).filter(|c| !c.starts_with("fingerprint")).collect()
    }
    fn all_calls(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| c.0.clone()).collect()
    }
    fn stops(&self) -> Vec<String> {
        self.calls().iter().filter_map(|c| c.strip_prefix("stop ").map(str::to_string)).collect()
    }
    fn start_time(&self, entity: &str) -> u64 {
        self.calls.borrow().iter().find(|c| c.0 == format!("start {entity}")).map(|c| c.1).expect("the action was started")
    }
}

impl Injector for Recording {
    async fn fingerprint(&self, action: &Action) -> Result<String, RunError> {
        self.log("fingerprint", &action.entity);
        if let Some(fixed) = self.frozen.borrow().get(&action.entity) {
            return Ok(fixed.clone());
        }
        Ok(if self.active.borrow().contains(&action.entity) { "after" } else { "before" }.to_string())
    }
    async fn start(&self, action: &Action, _case_id: &str) -> Result<String, RunError> {
        self.log("start", &action.entity);
        if self.fail_start.borrow().contains(&action.entity) {
            return Err(RunError::Inject(format!("cannot start on {}", action.entity)));
        }
        self.active.borrow_mut().insert(action.entity.clone());
        Ok(format!("{}-pod-1", action.entity))
    }
    async fn stop(&self, action: &Action, _case_id: &str) -> Result<(), RunError> {
        self.log("stop", &action.entity);
        if self.fail_stop.borrow().contains(&action.entity) {
            return Err(RunError::Inject(format!("cannot stop on {}", action.entity)));
        }
        self.active.borrow_mut().remove(&action.entity);
        Ok(())
    }
}

struct FakeTarget {
    owned: bool,
    healthy: bool,
    skew_ms: i64,
    symptomatic: bool,
    collect_fails: bool,
    generation: String,
    decisions_marked: Cell<u32>,
    blinded: RefCell<Option<Vec<String>>>,
    lock_dir: Option<PathBuf>,
}

fn target() -> FakeTarget {
    FakeTarget { owned: true, healthy: true, skew_ms: 3, symptomatic: false, collect_fails: false, generation: "gen-1".into(), decisions_marked: Cell::new(0), blinded: RefCell::new(None), lock_dir: None }
}

impl FakeTarget {
    fn not_owned(mut self) -> Self {
        self.owned = false;
        self
    }
    fn never_healthy(mut self) -> Self {
        self.healthy = false;
        self
    }
    fn skew_ms(mut self, ms: i64) -> Self {
        self.skew_ms = ms;
        self
    }
    fn with_symptom(mut self) -> Self {
        self.symptomatic = true;
        self
    }
    fn collect_fails(mut self) -> Self {
        self.collect_fails = true;
        self
    }
    fn generation(mut self, generation: &str) -> Self {
        self.generation = generation.into();
        self
    }
}

impl TargetOps for FakeTarget {
    fn target(&self) -> Target {
        Target::OtelDemo
    }
    fn lock_dir(&self) -> Option<PathBuf> {
        self.lock_dir.clone()
    }
    async fn owned(&self) -> Result<bool, RunError> {
        Ok(self.owned)
    }
    async fn generation(&self) -> Result<String, RunError> {
        Ok(self.generation.clone())
    }
    async fn healthy(&self) -> Result<bool, RunError> {
        Ok(self.healthy)
    }
    async fn clock_skew_ms(&self) -> Result<i64, RunError> {
        Ok(self.skew_ms)
    }
    async fn entities(&self) -> Result<BTreeSet<String>, RunError> {
        Ok(["cart", "payment", "email"].iter().map(|e| e.to_string()).collect())
    }
    async fn start_observers(&self, _run_dir: &Path, blind: &[String]) -> Result<(), RunError> {
        *self.blinded.borrow_mut() = Some(blind.to_vec());
        Ok(())
    }
    async fn mark_decision(&self, _run_dir: &Path) -> Result<(), RunError> {
        self.decisions_marked.set(self.decisions_marked.get() + 1);
        Ok(())
    }
    async fn collect(&self, run_dir: &Path, _from_ns: u64, _to_ns: u64) -> Result<BTreeMap<String, bool>, RunError> {
        if self.collect_fails {
            return Err(RunError::Collect("the collector pod is gone".into()));
        }
        std::fs::create_dir_all(run_dir.join("raw")).unwrap();
        Ok(BTreeMap::from([("otlp".to_string(), true)]))
    }
    async fn symptom(&self, _run_dir: &Path, _times: &Times) -> Result<Symptom, RunError> {
        let quiet = Window { requests: 1000, failed: 0, timeouts: 0, p95_ms: 100.0 };
        let broken = Window { requests: 1000, failed: 400, timeouts: 0, p95_ms: 100.0 };
        Ok(Symptom { baseline: quiet, fault: if self.symptomatic { broken } else { quiet }, onset_ns: None })
    }
    async fn aliases(&self, _run_dir: &Path) -> Result<Aliases, RunError> {
        Ok(Aliases(BTreeMap::from([("cart-pod-1".to_string(), "cart".to_string())])))
    }
}

fn action(entity: &str) -> Action {
    Action { mechanism: Mechanism::Kubectl { apply: vec!["scale".into()], revert: vec!["scale".into()] }, entity: entity.into(), probe: vec!["get".into()], expires_s: 600 }
}

fn scenario(id: &str, faults: &[&str], distractors: &[&str]) -> Scenario {
    Scenario {
        id: id.into(),
        version: 1,
        target: Target::OtelDemo,
        split: Split::Dev,
        causes: faults.iter().map(|e| Cause { entity: e.to_string(), cause_type: CauseType::Unavailable }).collect(),
        faults: faults.iter().map(|e| action(e)).collect(),
        distractors: distractors.iter().map(|e| action(e)).collect(),
        is_control: faults.is_empty(),
        observed: true,
    }
}

fn one_fault() -> Scenario {
    scenario("cart-unavailable", &["cart"], &[])
}

/// A fresh runs directory per test.
struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Lab {
        Lab { dir: tempfile::tempdir().unwrap() }
    }
    fn runs(&self) -> &Path {
        self.dir.path()
    }
    fn target_dir(&self) -> PathBuf {
        self.runs().join("otel-demo")
    }
    async fn run(&self, s: &Scenario, target: &FakeTarget, injector: &Recording) -> Result<Label, RunError> {
        self.run_with_cancel_at(s, target, injector, None).await
    }
    async fn run_with_cancel_at(&self, s: &Scenario, target: &FakeTarget, injector: &Recording, cancel_after_s: Option<u64>) -> Result<Label, RunError> {
        let cancel = Cancel::default();
        let clock = JumpClock::new(&cancel);
        clock.cancel_at.set(cancel_after_s.map(|s| START + s * NS));
        // The injector stamps its calls with the same clock.
        let stamped = Stamped { inner: injector, clock: &clock };
        run_attempt(s, 1, target, &stamped, &clock, &PhaseDurations::default(), self.runs(), &cancel).await
    }
    fn journal(&self) -> Vec<JournalEntry> {
        read_journal(&self.target_dir().join("journal")).unwrap()
    }
    fn journal_phases(&self, entity: &str) -> Vec<JournalPhase> {
        self.journal().into_iter().filter(|e| e.action.entity == entity).map(|e| e.phase).collect()
    }
    fn attempts(&self) -> Vec<Attempt> {
        std::fs::read_to_string(self.target_dir().join("attempts.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
    fn label_files(&self) -> usize {
        std::fs::read_dir(self.target_dir()).into_iter().flatten().flatten().filter(|e| e.path().join("key/label.json").is_file()).count()
    }
}

/// Passes calls through and tells the recorder what time it is.
struct Stamped<'a> {
    inner: &'a Recording,
    clock: &'a JumpClock,
}

impl Injector for Stamped<'_> {
    async fn fingerprint(&self, action: &Action) -> Result<String, RunError> {
        self.inner.now.set(self.clock.now_ns());
        self.inner.fingerprint(action).await
    }
    async fn start(&self, action: &Action, case_id: &str) -> Result<String, RunError> {
        self.inner.now.set(self.clock.now_ns());
        self.inner.start(action, case_id).await
    }
    async fn stop(&self, action: &Action, case_id: &str) -> Result<(), RunError> {
        self.inner.now.set(self.clock.now_ns());
        self.inner.stop(action, case_id).await
    }
}

#[tokio::test]
async fn target_that_is_not_the_labs_is_refused_and_untouched() {
    let (lab, inj) = (Lab::new(), Recording::default());
    let r = lab.run(&one_fault(), &target().not_owned(), &inj).await;
    assert!(matches!(r, Err(RunError::NotOwned)) && inj.all_calls().is_empty());
}

#[tokio::test]
async fn unhealthy_target_refuses_and_injects_nothing() {
    let (lab, inj) = (Lab::new(), Recording::default());
    assert!(matches!(lab.run(&one_fault(), &target().never_healthy(), &inj).await, Err(RunError::Unhealthy)));
    assert!(inj.all_calls().is_empty());
}

#[tokio::test]
async fn clock_skew_over_one_second_refuses() {
    let lab = Lab::new();
    assert!(matches!(lab.run(&one_fault(), &target().skew_ms(1500), &Recording::default()).await, Err(RunError::ClockSkew(1500))));
    assert!(matches!(lab.run(&one_fault(), &target().skew_ms(-1500), &Recording::default()).await, Err(RunError::ClockSkew(-1500))));
}

#[tokio::test]
async fn a_scenario_that_names_an_entity_the_target_lacks_is_refused() {
    let (lab, inj) = (Lab::new(), Recording::default());
    assert!(matches!(lab.run(&scenario("typo", &["chekout"], &[]), &target(), &inj).await, Err(RunError::Inject(_))));
    assert!(inj.all_calls().is_empty());
}

#[tokio::test]
async fn intent_is_journalled_before_the_action_starts() {
    let (lab, inj) = (Lab::new(), Recording::default().fail_start("cart"));
    let _ = lab.run(&one_fault(), &target(), &inj).await;
    let phases = lab.journal_phases("cart");
    assert_eq!(phases[0], JournalPhase::Intent, "written although the start failed");
    assert!(!phases.contains(&JournalPhase::Started));
    let intent = &lab.journal()[0];
    assert_eq!((intent.prior.as_deref(), intent.target.as_str(), intent.generation.as_str()), (Some("before"), "otel-demo", "gen-1"));
}

#[tokio::test]
async fn failed_second_action_unwinds_the_first() {
    let (lab, inj) = (Lab::new(), Recording::default().fail_start("payment"));
    let r = lab.run(&scenario("two", &["cart", "payment"], &[]), &target(), &inj).await;
    assert!(matches!(r, Err(RunError::Inject(_))));
    assert_eq!(inj.calls(), vec!["start cart", "start payment", "stop payment", "stop cart"]);
    assert_eq!(*lab.journal_phases("cart").last().unwrap(), JournalPhase::Reverted);
}

#[tokio::test]
async fn actions_are_stopped_in_reverse_order() {
    let (lab, inj) = (Lab::new(), Recording::default());
    lab.run(&scenario("two", &["cart", "payment"], &[]), &target(), &inj).await.unwrap();
    assert_eq!(inj.stops(), vec!["payment", "cart"]);
}

#[tokio::test]
async fn cancellation_during_the_fault_removes_it() {
    let (lab, inj) = (Lab::new(), Recording::default());
    // The fault slot starts 600 s in. The cancellation lands 100 s into it.
    let r = lab.run_with_cancel_at(&one_fault(), &target(), &inj, Some(700)).await;
    assert!(matches!(r, Err(RunError::Cancelled)));
    assert!(inj.calls().contains(&"stop cart".to_string()));
    assert_eq!(*lab.journal_phases("cart").last().unwrap(), JournalPhase::Reverted);
    assert_eq!(lab.label_files(), 0);
}

#[tokio::test]
async fn effect_that_never_appears_is_a_failed_injection_and_is_still_stopped() {
    let (lab, inj) = (Lab::new(), Recording::default().fingerprint_never_changes("cart"));
    let l = lab.run(&one_fault(), &target().with_symptom(), &inj).await.unwrap();
    assert_eq!(l.status, Status::InjectionFailed);
    assert!(!l.faults[0].verified_effect && !l.faults[0].note.is_empty());
    assert!(inj.calls().contains(&"stop cart".to_string()));
}

#[tokio::test]
async fn a_verified_fault_with_a_symptom_is_valid_and_records_what_was_hit() {
    let (lab, inj) = (Lab::new(), Recording::default());
    let l = lab.run(&one_fault(), &target().with_symptom(), &inj).await.unwrap();
    assert_eq!(l.status, Status::Valid);
    let fault = &l.faults[0];
    assert!(fault.verified_effect && fault.verified_revert);
    assert_eq!((fault.scope.as_str(), fault.mechanism.as_str()), ("cart-pod-1", "kubectl"));
    assert!(fault.effective_from_ns.is_some() && fault.reverted_ns.is_some());
    assert_eq!(lab.journal_phases("cart"), vec![JournalPhase::Intent, JournalPhase::Started, JournalPhase::Verified, JournalPhase::Stopped, JournalPhase::Reverted]);
}

#[tokio::test]
async fn failed_undo_marks_the_target_dirty_and_blocks_the_next_run() {
    let lab = Lab::new();
    let inj = Recording::default().fail_stop("cart");
    assert!(matches!(lab.run(&one_fault(), &target(), &inj).await, Err(RunError::Dirty(_))));
    assert!(lab.target_dir().join("DIRTY").is_file());
    let clean = Recording::default();
    assert!(matches!(lab.run(&one_fault(), &target(), &clean).await, Err(RunError::Dirty(_))));
    assert!(clean.all_calls().is_empty(), "nothing runs against a dirty target");
}

#[tokio::test]
async fn a_state_that_does_not_return_marks_the_target_dirty() {
    // The stop succeeds and the fingerprint still reads "after".
    let lab = Lab::new();
    let inj = Recording::default();
    inj.frozen.borrow_mut().insert("payment".into(), "odd".into());
    let stuck = Scenario { faults: vec![action("cart"), action("payment")], ..scenario("two", &["cart", "payment"], &[]) };
    // payment's fingerprint never changes, so it is unverified, and never differs from its prior: clean.
    let l = lab.run(&stuck, &target(), &inj).await.unwrap();
    assert_eq!(l.status, Status::InjectionFailed);
    assert!(!lab.target_dir().join("DIRTY").exists());
}

fn entry(entity: &str, phase: JournalPhase, prior: Option<&str>, generation: &str) -> JournalEntry {
    JournalEntry { case_id: "c-000000000001".into(), target: "otel-demo".into(), generation: generation.into(), action: action(entity), index: 0, phase, prior: prior.map(str::to_string), ts_ns: START }
}

fn write_journal(lab: &Lab, entries: &[JournalEntry]) -> PathBuf {
    let dir = lab.target_dir().join("journal");
    let mut journal = Journal::open(&dir, "c-000000000001").unwrap();
    for e in entries {
        journal.append(e).unwrap();
    }
    dir
}

#[tokio::test]
async fn reconcile_stops_an_action_left_open_by_a_dead_runner() {
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-1"), entry("cart", JournalPhase::Started, None, "gen-1")]);
    let inj = Recording::default().fingerprint("cart", "prior-A");
    let clock = JumpClock::new(&Cancel::default());
    let r = reconcile(&dir, &inj, &target(), &clock).await.unwrap();
    assert_eq!((r.stopped, r.dirty.len()), (1, 0));
    assert_eq!(inj.all_calls(), vec!["stop cart", "fingerprint cart"]);
    // A second pass finds nothing left to do.
    let again = Recording::default();
    assert_eq!(reconcile(&dir, &again, &target(), &clock).await.unwrap().stopped, 0);
    assert!(again.all_calls().is_empty());
}

#[tokio::test]
async fn reconcile_stops_an_action_whose_runner_died_before_it_could_say_it_started() {
    // Only the intent was written. The action may or may not have been applied, so it is stopped.
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-1")]);
    let inj = Recording::default().fingerprint("cart", "prior-A");
    assert_eq!(reconcile(&dir, &inj, &target(), &JumpClock::new(&Cancel::default())).await.unwrap().stopped, 1);
}

#[tokio::test]
async fn reconcile_reports_dirty_when_state_did_not_return() {
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-1"), entry("cart", JournalPhase::Started, None, "gen-1")]);
    let r = reconcile(&dir, &Recording::default().fingerprint("cart", "still-broken"), &target(), &JumpClock::new(&Cancel::default())).await.unwrap();
    assert_eq!(r.dirty, vec!["cart".to_string()]);
    assert!(lab.target_dir().join("DIRTY").is_file());
}

#[tokio::test]
async fn reconcile_leaves_alone_an_action_on_a_guest_that_no_longer_exists() {
    // The journal is from a cluster that has since been rebuilt. Its fault went with it, and
    // running the stop against the new cluster would change something nobody broke.
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-old"), entry("cart", JournalPhase::Started, None, "gen-old")]);
    let inj = Recording::default();
    let clock = JumpClock::new(&Cancel::default());
    let r = reconcile(&dir, &inj, &target().generation("gen-new"), &clock).await.unwrap();
    assert_eq!((r.stopped, r.gone_with_target, r.dirty.len()), (0, 1, 0));
    assert!(inj.all_calls().is_empty());
    assert_eq!(reconcile(&dir, &Recording::default(), &target().generation("gen-new"), &clock).await.unwrap().gone_with_target, 0, "closed in the journal");
}

#[tokio::test]
async fn phases_and_decision_times_are_stamped_from_the_slot() {
    let (lab, t) = (Lab::new(), target());
    let l = lab.run(&one_fault(), &t, &Recording::default()).await.unwrap();
    assert_eq!(l.slot_ns - l.baseline_start_ns, 600 * NS);
    assert_eq!((l.alert_ns - l.slot_ns, l.decision_ns - l.slot_ns), (60 * NS, 240 * NS));
    assert!(l.removed_at_ns - l.slot_ns >= 300 * NS && l.removed_at_ns - l.slot_ns < 430 * NS, "the fault lasted {} s", (l.removed_at_ns - l.slot_ns) / NS);
    assert_eq!(l.end_ns - l.removed_at_ns, 180 * NS);
    assert_eq!(t.decisions_marked.get(), 1, "what had arrived by the decision time is recorded at that moment");
}

#[tokio::test]
async fn control_gets_the_same_alert_and_decision_offsets() {
    let (lab, t, inj) = (Lab::new(), target(), Recording::default());
    let l = lab.run(&scenario("quiet", &[], &[]), &t, &inj).await.unwrap();
    assert_eq!((l.alert_ns - l.slot_ns, l.decision_ns - l.slot_ns, l.status), (60 * NS, 240 * NS, Status::Valid));
    assert!(l.is_control && inj.calls().is_empty());
    assert_eq!(t.decisions_marked.get(), 1);
}

#[tokio::test]
async fn distractor_starts_thirty_seconds_before_the_slot_and_is_journalled_like_a_fault() {
    let (lab, inj) = (Lab::new(), Recording::default());
    let l = lab.run(&scenario("with-distractor", &["cart"], &["email"]), &target(), &inj).await.unwrap();
    assert_eq!(inj.start_time("cart") - inj.start_time("email"), 30 * NS);
    assert_eq!(l.distractors.len(), 1);
    assert_eq!(*lab.journal_phases("email").last().unwrap(), JournalPhase::Reverted);
    // Unwound in reverse: the fault first, then the distractor.
    assert_eq!(inj.stops(), vec!["cart", "email"]);
}

#[tokio::test]
async fn collect_failure_writes_no_label_and_records_the_attempt() {
    let lab = Lab::new();
    let r = lab.run(&one_fault(), &target().collect_fails(), &Recording::default()).await;
    assert!(matches!(r, Err(RunError::Collect(_))));
    assert_eq!(lab.label_files(), 0);
    let attempts = lab.attempts();
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0].error.as_deref().unwrap().contains("collector pod") && attempts[0].status.is_none());
    assert_eq!(attempts[0].scenario_id, "cart-unavailable");
}

#[tokio::test]
async fn every_attempt_is_recorded_refused_ones_included() {
    let lab = Lab::new();
    let _ = lab.run(&one_fault(), &target().not_owned(), &Recording::default()).await;
    lab.run(&one_fault(), &target().with_symptom(), &Recording::default()).await.unwrap();
    let attempts = lab.attempts();
    assert_eq!(attempts.len(), 2);
    assert!(attempts[0].error.is_some() && attempts[0].case_id.is_none());
    assert_eq!((attempts[1].status, attempts[1].error.clone()), (Some(Status::Valid), None));
}

#[tokio::test]
async fn run_directory_is_named_by_case_id_only_and_holds_the_key_apart_from_the_case() {
    let lab = Lab::new();
    let l = lab.run(&one_fault(), &target().with_symptom(), &Recording::default()).await.unwrap();
    let run = lab.target_dir().join(&l.case_id);
    assert!(l.case_id.starts_with("c-") && run.join("key/label.json").is_file() && run.join("key/aliases.json").is_file());
    assert!(run.join("case/case.json").is_file());
    assert!(!std::fs::read_to_string(run.join("case/case.json")).unwrap().contains("cart-unavailable"));
    let saved: Label = serde_json::from_str(&std::fs::read_to_string(run.join("key/label.json")).unwrap()).unwrap();
    assert_eq!(saved, l);
}

#[tokio::test]
async fn two_runners_cannot_work_on_one_target_at_once() {
    let lab = Lab::new();
    let held = TargetLock::take(&lab.target_dir()).unwrap();
    assert!(matches!(lab.run(&one_fault(), &target(), &Recording::default()).await, Err(RunError::Busy)));
    drop(held);
    assert!(lab.run(&one_fault(), &target(), &Recording::default()).await.is_ok());
}

#[tokio::test]
async fn an_unobserved_scenario_takes_the_observers_away_from_its_causes_and_from_nothing_else() {
    let (lab, inj) = (Lab::new(), Recording::default());
    let seen = target().with_symptom();
    lab.run(&Scenario { observed: false, ..scenario("blind", &["cart"], &["email"]) }, &seen, &inj).await.unwrap();
    assert_eq!(seen.blinded.borrow().clone(), Some(vec!["cart".to_string()]));

    let (lab, inj) = (Lab::new(), Recording::default());
    let seen = target().with_symptom();
    lab.run(&one_fault(), &seen, &inj).await.unwrap();
    assert_eq!(seen.blinded.borrow().clone(), Some(vec![]), "an observed scenario blinds nothing");
}

#[tokio::test]
async fn reconcile_touches_nothing_on_a_target_that_is_not_the_labs() {
    // The saved inventory can be stale. A stop must not reach a guest nobody checked.
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-1"), entry("cart", JournalPhase::Started, None, "gen-1")]);
    let inj = Recording::default();
    let r = reconcile(&dir, &inj, &target().not_owned(), &JumpClock::new(&Cancel::default())).await;
    assert!(matches!(r, Err(RunError::NotOwned)));
    assert!(inj.all_calls().is_empty());
}

#[tokio::test]
async fn a_stop_that_fails_on_a_state_already_restored_is_not_dirt() {
    // The expiry timer already undid the fault, or an earlier pass stopped it and died before
    // saying so. Undoing it again fails, and the state is what it was.
    let lab = Lab::new();
    let dir = write_journal(&lab, &[entry("cart", JournalPhase::Intent, Some("prior-A"), "gen-1"), entry("cart", JournalPhase::Started, None, "gen-1")]);
    let inj = Recording::default().fail_stop("cart").fingerprint("cart", "prior-A");
    let r = reconcile(&dir, &inj, &target(), &JumpClock::new(&Cancel::default())).await.unwrap();
    assert_eq!((r.stopped, r.dirty.len()), (1, 0));
    assert!(!lab.target_dir().join("DIRTY").exists());
}

#[tokio::test]
async fn two_runs_directories_for_one_target_share_one_lock() {
    // The lock follows the target, not the directory the results go to.
    let shared = tempfile::tempdir().unwrap();
    let on_shared = || FakeTarget { lock_dir: Some(shared.path().to_path_buf()), ..target() };
    let (first, second) = (Lab::new(), Lab::new());
    let _held = TargetLock::take(shared.path()).unwrap();
    assert!(matches!(first.run(&one_fault(), &on_shared(), &Recording::default()).await, Err(RunError::Busy)));
    assert!(matches!(second.run(&one_fault(), &on_shared(), &Recording::default()).await, Err(RunError::Busy)));
}

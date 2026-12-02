//! Running one scenario against a target: baseline, fault, recovery, and a labelled case at the end.
//!
//! Three parties stay apart. The injector makes the fault happen and owns the answer key. The
//! target's observers measure. Only the runner joins them, and what it hands a predictor holds
//! nothing of the first.

mod inject;
mod journal;
mod phases;
mod systemd_shop;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::future::Future;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use inject::CommandInjector;
pub use journal::{Journal, JournalEntry, JournalPhase, Reconciled, open_actions, read_journal, reconcile};
pub use systemd_shop::SystemdShop;
pub use target::LocalTestTarget;
pub use phases::{ALERT_AFTER_SLOT, DECISION_AFTER_SLOT, DISTRACTOR_BEFORE_SLOT, PhaseDurations, Times, symptom_from_outcomes};

use crate::label::{ActionResult, Label, Status, Symptom, judge};
use crate::scenario::{Action, Scenario, Target, validate};
use crate::score::Aliases;
use crate::snapshot::{CaseMeta, build_case, new_case_id};

#[derive(Debug)]
pub enum RunError {
    /// The target did not prove it is the lab's own.
    NotOwned,
    /// Another runner holds the target.
    Busy,
    /// A guest's clock is this many milliseconds from the workstation's, over the limit of one second.
    ClockSkew(i64),
    Unhealthy,
    /// An earlier fault could not be undone. The target has to be rebuilt.
    Dirty(String),
    Cancelled,
    Inject(String),
    Collect(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::NotOwned => write!(f, "the target did not prove it is the lab's own"),
            RunError::Busy => write!(f, "another runner is working on this target"),
            RunError::ClockSkew(ms) => write!(f, "a guest's clock is {ms} ms off the workstation's"),
            RunError::Unhealthy => write!(f, "the target is not healthy"),
            RunError::Dirty(what) => write!(f, "the target is dirty and has to be rebuilt: {what}"),
            RunError::Cancelled => write!(f, "cancelled"),
            RunError::Inject(why) => write!(f, "injection: {why}"),
            RunError::Collect(why) => write!(f, "collection: {why}"),
        }
    }
}

impl std::error::Error for RunError {}

/// Makes faults happen and undoes them.
pub trait Injector {
    /// Runs the action's probe. The output identifies the state the action changes.
    fn fingerprint(&self, action: &Action) -> impl Future<Output = Result<String, RunError>>;
    /// Applies the action. Returns what was actually hit, such as pod names.
    fn start(&self, action: &Action, case_id: &str) -> impl Future<Output = Result<String, RunError>>;
    /// Undoes the action. Safe to call on an action that never started.
    fn stop(&self, action: &Action, case_id: &str) -> impl Future<Output = Result<(), RunError>>;
}

/// What the runner needs from a test system.
pub trait TargetOps {
    fn target(&self) -> Target;
    /// Where this target's lock lives, when that is not the directory its runs go to. Two
    /// runners with different run directories still share one target.
    fn lock_dir(&self) -> Option<PathBuf> {
        None
    }
    /// Whether this really is the lab's own disposable target.
    fn owned(&self) -> impl Future<Output = Result<bool, RunError>>;
    /// The identity of this build of the target. It changes when the target is rebuilt.
    fn generation(&self) -> impl Future<Output = Result<String, RunError>>;
    fn healthy(&self) -> impl Future<Output = Result<bool, RunError>>;
    /// The worst guest clock against the workstation's.
    fn clock_skew_ms(&self) -> impl Future<Output = Result<i64, RunError>>;
    fn entities(&self) -> impl Future<Output = Result<BTreeSet<String>, RunError>>;
    /// Starts the driver and the change watcher. The same on every run, controls included.
    /// `blind` names the entities whose observers must be down for this run: the causes of a
    /// scenario that is deliberately unobserved. Every other observer must be up.
    fn start_observers(&self, run_dir: &Path, blind: &[String]) -> impl Future<Output = Result<(), RunError>>;
    /// Called at the decision time: records how much of each raw input had arrived by now.
    fn mark_decision(&self, run_dir: &Path) -> impl Future<Output = Result<(), RunError>>;
    /// Stops the observers and brings their output into `run_dir/raw`. Returns, per source, whether it delivered.
    fn collect(&self, run_dir: &Path, from_ns: u64, to_ns: u64) -> impl Future<Output = Result<BTreeMap<String, bool>, RunError>>;
    fn symptom(&self, run_dir: &Path, times: &Times) -> impl Future<Output = Result<Symptom, RunError>>;
    /// Pod names, instance names and addresses of this run, each mapped to its entity.
    fn aliases(&self, run_dir: &Path) -> impl Future<Output = Result<Aliases, RunError>>;
}

pub trait Clock {
    fn now_ns(&self) -> u64;
    fn sleep(&self, d: Duration) -> impl Future<Output = ()>;
}

/// The real clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ns(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
    }

    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d).await;
    }
}

/// A request to stop, shared between the runner and whoever handles Ctrl-C.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// One runner at a time per target. Held for a whole run or a whole reconciliation.
pub struct TargetLock {
    _file: File,
}

impl TargetLock {
    pub fn take(target_dir: &Path) -> Result<TargetLock, RunError> {
        std::fs::create_dir_all(target_dir).map_err(|e| RunError::Inject(format!("{}: {e}", target_dir.display())))?;
        let path = target_dir.join("LOCK");
        let file = File::create(&path).map_err(|e| RunError::Inject(format!("{}: {e}", path.display())))?;
        // SAFETY: the descriptor is this file's own and stays open for as long as the lock is held.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(RunError::Busy);
        }
        Ok(TargetLock { _file: file })
    }
}

/// Marks a target as needing a rebuild, with the reason. Nothing runs against it until then.
pub(crate) fn mark_dirty(target_dir: &Path, what: &str) {
    let _ = std::fs::create_dir_all(target_dir);
    let _ = std::fs::write(target_dir.join("DIRTY"), format!("{what}\n"));
}

pub fn target_name(target: Target) -> &'static str {
    match target {
        Target::OtelDemo => "otel-demo",
        Target::SystemdShop => "systemd-shop",
    }
}

/// One line of `attempts.jsonl`. Every attempt is recorded, refused and failed ones included.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub case_id: Option<String>,
    pub scenario_id: String,
    pub scenario_version: u32,
    pub attempt: u32,
    pub status: Option<Status>,
    pub error: Option<String>,
    pub started_ns: u64,
    pub ended_ns: u64,
}

/// An action that has been journalled, with what is known about it so far.
struct Applied {
    action: Action,
    index: u32,
    prior: String,
    result: ActionResult,
}

/// Everything one run needs while it is under way.
struct Run<'a, T, I, C> {
    target: &'a T,
    injector: &'a I,
    clock: &'a C,
    cancel: &'a Cancel,
    case_id: String,
    generation: String,
    target_dir: PathBuf,
    journal: Journal,
    /// In the order they were applied. Unwound from the back.
    applied: Vec<Applied>,
}

impl<T: TargetOps, I: Injector, C: Clock> Run<'_, T, I, C> {
    fn note(&mut self, action: &Action, index: u32, phase: JournalPhase, prior: Option<String>) -> Result<(), RunError> {
        let entry = JournalEntry { case_id: self.case_id.clone(), target: target_name(self.target.target()).to_string(), generation: self.generation.clone(), action: action.clone(), index, phase, prior, ts_ns: self.clock.now_ns() };
        self.journal.append(&entry)
    }

    /// Applies one action: fingerprint, intent, start, then wait for the fingerprint to change.
    /// An effect that never shows does not end the run. It is recorded, and the label says so.
    async fn apply(&mut self, action: &Action, index: u32, verify_for: Duration) -> Result<(), RunError> {
        let prior = self.injector.fingerprint(action).await?;
        self.note(action, index, JournalPhase::Intent, Some(prior.clone()))?;
        let mut result = ActionResult { entity: action.entity.clone(), mechanism: action.mechanism.name().to_string(), attempted_ns: self.clock.now_ns(), ..ActionResult::default() };
        // From here the action counts as applied, whatever happens next, so that it is unwound.
        let started = self.injector.start(action, &self.case_id).await;
        match started {
            Ok(scope) => result.scope = scope,
            Err(e) => {
                result.note = format!("{e}");
                self.applied.push(Applied { action: action.clone(), index, prior, result });
                return Err(e);
            }
        }
        // It is on the list of things to undo before anything else can fail, a journal write included.
        self.applied.push(Applied { action: action.clone(), index, prior: prior.clone(), result });
        let slot = self.applied.len() - 1;
        self.note(action, index, JournalPhase::Started, None)?;
        let give_up = self.clock.now_ns() + verify_for.as_nanos() as u64;
        loop {
            match self.injector.fingerprint(action).await {
                Ok(now) if now != prior => {
                    self.applied[slot].result.verified_effect = true;
                    self.applied[slot].result.effective_from_ns = Some(self.clock.now_ns());
                    self.note(action, index, JournalPhase::Verified, None)?;
                    break;
                }
                _ if self.clock.now_ns() >= give_up => {
                    self.applied[slot].result.note = format!("the fingerprint was still {prior:?} after {} s", verify_for.as_secs());
                    break;
                }
                _ => self.clock.sleep(Duration::from_secs(1)).await,
            }
        }
        Ok(())
    }

    /// Undoes everything applied, newest first. Returns what could not be undone.
    async fn unwind(&mut self) -> Result<(), RunError> {
        let mut dirty = Vec::new();
        for i in (0..self.applied.len()).rev() {
            let (action, index, prior) = (self.applied[i].action.clone(), self.applied[i].index, self.applied[i].prior.clone());
            if self.applied[i].result.reverted_ns.is_some() {
                continue;
            }
            // A journal that cannot be written does not stop the other actions from being undone.
            let stopped = self.injector.stop(&action, &self.case_id).await;
            let mut journalled = true;
            let returned = match stopped {
                Ok(()) => {
                    journalled &= self.note(&action, index, JournalPhase::Stopped, None).is_ok();
                    journal::returns_to(self.injector, self.clock, &action, Some(&prior)).await
                }
                // Undoing what is already undone fails. The state decides.
                Err(_) => journal::is_back(self.injector, &action, Some(&prior)).await,
            };
            if returned {
                journalled &= self.note(&action, index, JournalPhase::Reverted, None).is_ok();
                self.applied[i].result.verified_revert = true;
                self.applied[i].result.reverted_ns = Some(self.clock.now_ns());
            } else {
                journalled &= self.note(&action, index, JournalPhase::Dirty, None).is_ok();
                dirty.push(format!("{} ({})", action.entity, action.mechanism.name()));
            }
            if !journalled {
                dirty.push(format!("{} (its journal could not be written)", action.entity));
            }
        }
        if dirty.is_empty() {
            return Ok(());
        }
        let what = format!("could not undo {} in case {}", dirty.join(", "), self.case_id);
        mark_dirty(&self.target_dir, &what);
        Err(RunError::Dirty(what))
    }

    /// Sleeps until a moment, in short steps, so a cancellation is noticed within ten seconds.
    async fn sleep_until(&self, at_ns: u64) -> Result<(), RunError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(RunError::Cancelled);
            }
            let left = at_ns.saturating_sub(self.clock.now_ns());
            if left == 0 {
                return Ok(());
            }
            self.clock.sleep(Duration::from_nanos(left.min(10_000_000_000))).await;
        }
    }
}

/// Runs one scenario and returns its label. Use `run_attempt`, which also records the attempt.
#[allow(clippy::too_many_arguments)]
pub async fn run_scenario<T: TargetOps, I: Injector, C: Clock>(
    s: &Scenario,
    attempt: u32,
    target: &T,
    injector: &I,
    clock: &C,
    d: &PhaseDurations,
    runs_dir: &Path,
    cancel: &Cancel,
    case_id_out: &mut Option<String>,
) -> Result<Label, RunError> {
    if !target.owned().await? {
        return Err(RunError::NotOwned);
    }
    let target_dir = runs_dir.join(target_name(target.target()));
    let _lock = TargetLock::take(target.lock_dir().as_deref().unwrap_or(&target_dir))?;
    if let Ok(what) = std::fs::read_to_string(target_dir.join("DIRTY")) {
        return Err(RunError::Dirty(what.trim().to_string()));
    }
    // Whatever a dead runner left behind is undone before anything new is started.
    let journal_dir = target_dir.join("journal");
    let left = reconcile(&journal_dir, injector, target, clock).await?;
    if let Some(entity) = left.dirty.first() {
        return Err(RunError::Dirty(format!("{entity}, left by an earlier run")));
    }
    let skew = target.clock_skew_ms().await?;
    if skew.abs() > 1_000 {
        return Err(RunError::ClockSkew(skew));
    }
    validate(s, &target.entities().await?).map_err(|e| RunError::Inject(e.to_string()))?;
    let settle_by = clock.now_ns() + d.settle_timeout.as_nanos() as u64;
    while !target.healthy().await? {
        if clock.now_ns() >= settle_by {
            return Err(RunError::Unhealthy);
        }
        clock.sleep(Duration::from_secs(5)).await;
    }

    let case_id = new_case_id();
    *case_id_out = Some(case_id.clone());
    let run_dir = target_dir.join(&case_id);
    std::fs::create_dir_all(run_dir.join("key")).map_err(|e| RunError::Collect(format!("{}: {e}", run_dir.display())))?;
    let mut run = Run { target, injector, clock, cancel, case_id: case_id.clone(), generation: target.generation().await?, target_dir: target_dir.clone(), journal: Journal::open(&journal_dir, &case_id)?, applied: Vec::new() };

    // An unobserved scenario takes the observers away from where the fault will be.
    let blind: Vec<String> = if s.observed { Vec::new() } else { s.causes.iter().map(|c| c.entity.clone()).collect() };
    target.start_observers(&run_dir, &blind).await?;
    let baseline_start_ns = clock.now_ns();
    let slot_ns = baseline_start_ns + d.baseline.as_nanos() as u64;
    let decision_ns = slot_ns + d.decision_after_slot().as_nanos() as u64;

    // Everything from the first action on has one way out: through the unwinding below.
    let faulted: Result<(), RunError> = async {
        run.sleep_until(slot_ns.saturating_sub(DISTRACTOR_BEFORE_SLOT.as_nanos() as u64)).await?;
        for (i, action) in s.distractors.iter().enumerate() {
            run.apply(action, 1_000 + i as u32, Duration::from_secs(20)).await?;
        }
        run.sleep_until(slot_ns).await?;
        for (i, action) in s.faults.iter().enumerate() {
            run.apply(action, i as u32, Duration::from_secs(60)).await?;
        }
        run.sleep_until(decision_ns).await?;
        target.mark_decision(&run_dir).await?;
        run.sleep_until(slot_ns + d.fault.as_nanos() as u64).await
    }
    .await;
    let unwound = run.unwind().await;
    let removed_at_ns = clock.now_ns();
    // A target left dirty outranks whatever else went wrong: it decides what may run next.
    unwound?;
    faulted?;

    clock.sleep(d.recovery).await;
    let end_ns = clock.now_ns();
    if !target.healthy().await? {
        let what = format!("the target did not recover after case {case_id}");
        mark_dirty(&target_dir, &what);
        return Err(RunError::Dirty(what));
    }
    let times = Times { baseline_start_ns, slot_ns, removed_at_ns, end_ns };
    let coverage = target.collect(&run_dir, baseline_start_ns, end_ns).await?;
    let symptom = target.symptom(&run_dir, &times).await?;
    let (distractors, faults): (Vec<Applied>, Vec<Applied>) = run.applied.into_iter().partition(|a| a.index >= 1_000);
    let (faults, distractors): (Vec<ActionResult>, Vec<ActionResult>) = (faults.into_iter().map(|a| a.result).collect(), distractors.into_iter().map(|a| a.result).collect());
    let label = Label {
        case_id: case_id.clone(),
        scenario_id: s.id.clone(),
        scenario_version: s.version,
        attempt,
        target: s.target,
        split: s.split,
        causes: s.causes.clone(),
        is_control: s.is_control,
        observed: s.observed,
        baseline_start_ns,
        slot_ns,
        alert_ns: slot_ns + d.alert_after_slot().as_nanos() as u64,
        decision_ns,
        removed_at_ns,
        end_ns,
        status: judge(&symptom, s.is_control, &faults),
        faults,
        distractors,
        symptom,
        coverage,
    };

    let collect_error = |what: &str, e: &dyn fmt::Display| RunError::Collect(format!("{what}: {e}"));
    let raw = run_dir.join("raw");
    std::fs::create_dir_all(&raw).map_err(|e| collect_error("raw", &e))?;
    std::fs::write(raw.join("run.json"), format!("{{\"end_ns\":{end_ns}}}")).map_err(|e| collect_error("run.json", &e))?;
    let meta = CaseMeta { case_id: case_id.clone(), target: s.target, view_start_ns: baseline_start_ns, alert_ns: label.alert_ns, decision_ns };
    build_case(&run_dir, &meta).map_err(|e| collect_error("building the case", &e))?;
    let write = |name: &str, text: String| std::fs::write(run_dir.join("key").join(name), text).map_err(|e| collect_error(name, &e));
    write("aliases.json", serde_json::to_string_pretty(&target.aliases(&run_dir).await?).map_err(|e| collect_error("aliases", &e))?)?;
    let _ = std::fs::copy(run.journal.path(), run_dir.join("key/journal.jsonl"));
    // The label is written last: a run with a label is a run that finished.
    write("label.json", serde_json::to_string_pretty(&label).map_err(|e| collect_error("label", &e))?)?;
    Ok(label)
}

/// Runs one scenario and appends a line to the target's `attempts.jsonl`, whatever the outcome.
#[allow(clippy::too_many_arguments)]
pub async fn run_attempt<T: TargetOps, I: Injector, C: Clock>(s: &Scenario, attempt: u32, target: &T, injector: &I, clock: &C, d: &PhaseDurations, runs_dir: &Path, cancel: &Cancel) -> Result<Label, RunError> {
    let started_ns = clock.now_ns();
    let mut case_id = None;
    let outcome = run_scenario(s, attempt, target, injector, clock, d, runs_dir, cancel, &mut case_id).await;
    let line = Attempt {
        case_id,
        scenario_id: s.id.clone(),
        scenario_version: s.version,
        attempt,
        status: outcome.as_ref().ok().map(|label| label.status),
        error: outcome.as_ref().err().map(|e| e.to_string()),
        started_ns,
        ended_ns: clock.now_ns(),
    };
    let target_dir = runs_dir.join(target_name(target.target()));
    let _ = std::fs::create_dir_all(&target_dir);
    if let (Ok(mut file), Ok(text)) = (std::fs::OpenOptions::new().create(true).append(true).open(target_dir.join("attempts.jsonl")), serde_json::to_string(&line)) {
        use std::io::Write;
        let _ = writeln!(file, "{text}");
    }
    outcome
}

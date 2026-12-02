//! A record of every action, written before the action is taken.
//!
//! The journal is what lets a later process undo what a dead one left behind. An action is open
//! from its intent until a line says it was reverted, found dirty, or went away with its target.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Clock, Injector, RunError, TargetOps, mark_dirty};
use crate::scenario::Action;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JournalPhase {
    /// About to start. Carries the fingerprint from before.
    Intent,
    Started,
    /// The fingerprint changed, so the action took effect.
    Verified,
    Stopped,
    /// The fingerprint is back to what it was before.
    Reverted,
    /// The stop failed or the state did not return. The target has to be rebuilt.
    Dirty,
    /// The target was rebuilt since, and the action went with it.
    Gone,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub case_id: String,
    /// Which lab target the action was taken on.
    pub target: String,
    /// Which build of that target: a cluster's identity, or a guest's. A rebuilt target has another.
    pub generation: String,
    pub action: Action,
    /// The action's place in its run. Faults count from 0, distractors from 1,000.
    pub index: u32,
    pub phase: JournalPhase,
    /// The fingerprint before the action, on the intent line.
    pub prior: Option<String>,
    pub ts_ns: u64,
}

fn io(path: &Path, e: std::io::Error) -> RunError {
    RunError::Inject(format!("journal {}: {e}", path.display()))
}

/// One case's journal file. Every line is on disk before `append` returns.
pub struct Journal {
    path: PathBuf,
    file: File,
}

impl Journal {
    pub fn open(dir: &Path, case_id: &str) -> Result<Journal, RunError> {
        std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
        let path = dir.join(format!("{case_id}.jsonl"));
        let file = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| io(&path, e))?;
        Ok(Journal { path, file })
    }

    pub fn append(&mut self, entry: &JournalEntry) -> Result<(), RunError> {
        let mut line = serde_json::to_vec(entry).map_err(|e| RunError::Inject(e.to_string()))?;
        line.push(b'\n');
        self.file.write_all(&line).and_then(|()| self.file.sync_data()).map_err(|e| io(&self.path, e))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Every entry of every journal file in a directory, file by file in name order.
pub fn read_journal(dir: &Path) -> Result<Vec<JournalEntry>, RunError> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect();
    files.sort();
    let mut entries = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).map_err(|e| io(&file, e))?;
        // A line cut off by a crash is not an entry. Everything before it still counts.
        entries.extend(text.lines().filter_map(|line| serde_json::from_str::<JournalEntry>(line).ok()));
    }
    Ok(entries)
}

/// The intent line of every action that is still open, newest first.
pub fn open_actions(dir: &Path) -> Result<Vec<JournalEntry>, RunError> {
    let entries = read_journal(dir)?;
    let closed = |e: &JournalEntry| matches!(e.phase, JournalPhase::Reverted | JournalPhase::Dirty | JournalPhase::Gone);
    let mut open: Vec<JournalEntry> = entries
        .iter()
        .filter(|e| e.phase == JournalPhase::Intent)
        .filter(|intent| !entries.iter().any(|e| e.case_id == intent.case_id && e.index == intent.index && closed(e)))
        .cloned()
        .collect();
    open.sort_by(|a, b| (b.ts_ns, b.index).cmp(&(a.ts_ns, a.index)));
    Ok(open)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reconciled {
    /// Actions stopped and found back in their prior state.
    pub stopped: u32,
    /// Actions left alone because their target has been rebuilt since.
    pub gone_with_target: u32,
    /// Entities whose state did not return. The target is marked dirty.
    pub dirty: Vec<String>,
}

/// How long a state may take to return after a stop.
pub(crate) const REVERT_WAIT_S: u64 = 120;

/// Stops every action a dead runner left open, newest first, and checks each against the
/// fingerprint its intent recorded. An action from an earlier build of the target is closed
/// without being touched: its fault went away with that build, and stopping it now would change
/// something nobody broke.
pub async fn reconcile<I: Injector, T: TargetOps, C: Clock>(journal_dir: &Path, injector: &I, target: &T, clock: &C) -> Result<Reconciled, RunError> {
    let mut out = Reconciled::default();
    let open = open_actions(journal_dir)?;
    if open.is_empty() {
        return Ok(out);
    }
    // Nothing is stopped, and nothing is written off, on a target nobody has checked is the lab's.
    if !target.owned().await? {
        return Err(RunError::NotOwned);
    }
    let generation = target.generation().await?;
    let target_dir = journal_dir.parent().unwrap_or(journal_dir);
    for intent in open {
        let mut journal = Journal::open(journal_dir, &intent.case_id)?;
        let mut note = |phase: JournalPhase| journal.append(&JournalEntry { phase, prior: None, ts_ns: clock.now_ns(), ..intent.clone() });
        if intent.generation != generation {
            note(JournalPhase::Gone)?;
            out.gone_with_target += 1;
            continue;
        }
        let stopped = injector.stop(&intent.action, &intent.case_id).await;
        let returned = match stopped {
            Ok(()) => returns_to(injector, clock, &intent.action, intent.prior.as_deref()).await,
            // Undoing what is already undone fails: the expiry timer got there first, or an
            // earlier pass did and died before it could say so. The state decides.
            Err(_) => is_back(injector, &intent.action, intent.prior.as_deref()).await,
        };
        if returned {
            note(JournalPhase::Stopped)?;
            note(JournalPhase::Reverted)?;
            out.stopped += 1;
        } else {
            note(JournalPhase::Dirty)?;
            mark_dirty(target_dir, &format!("{} ({}), left by case {}", intent.action.entity, intent.action.mechanism.name(), intent.case_id));
            out.dirty.push(intent.action.entity.clone());
        }
    }
    Ok(out)
}

/// Whether an action's fingerprint equals `prior` right now.
pub(crate) async fn is_back<I: Injector>(injector: &I, action: &Action, prior: Option<&str>) -> bool {
    match prior {
        Some(prior) => injector.fingerprint(action).await.is_ok_and(|now| now == prior),
        None => false,
    }
}

/// Polls an action's fingerprint until it equals `prior`, for up to two minutes.
pub(crate) async fn returns_to<I: Injector, C: Clock>(injector: &I, clock: &C, action: &Action, prior: Option<&str>) -> bool {
    let Some(prior) = prior else { return false };
    let give_up = clock.now_ns() + REVERT_WAIT_S * 1_000_000_000;
    loop {
        if injector.fingerprint(action).await.is_ok_and(|now| now == prior) {
            return true;
        }
        if clock.now_ns() >= give_up {
            return false;
        }
        clock.sleep(std::time::Duration::from_secs(2)).await;
    }
}

//! Targets the runner can work on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{RunError, TargetOps, Times};
use crate::label::{Symptom, Window};
use crate::scenario::{Scenario, Target};
use crate::score::Aliases;

/// A stand-in target on this machine, for testing the runner itself. It has no services and no
/// observers. It exists so the real binary can be started, killed and reconciled in a test, and
/// is only handed out when `INFR_LAB_TEST=1`.
pub struct LocalTestTarget {
    pub target: Target,
    pub entities: BTreeSet<String>,
}

impl LocalTestTarget {
    /// `None` unless the lab's test switch is on.
    pub fn for_scenarios(target: Target, scenarios: &[Scenario]) -> Option<LocalTestTarget> {
        if std::env::var("INFR_LAB_TEST").as_deref() != Ok("1") {
            return None;
        }
        let entities = scenarios.iter().flat_map(|s| s.causes.iter().map(|c| c.entity.clone()).chain(s.faults.iter().chain(&s.distractors).map(|a| a.entity.clone()))).collect();
        Some(LocalTestTarget { target, entities })
    }
}

impl TargetOps for LocalTestTarget {
    fn target(&self) -> Target {
        self.target
    }
    async fn owned(&self) -> Result<bool, RunError> {
        Ok(true)
    }
    async fn generation(&self) -> Result<String, RunError> {
        Ok("local-test".to_string())
    }
    async fn healthy(&self) -> Result<bool, RunError> {
        Ok(true)
    }
    async fn clock_skew_ms(&self) -> Result<i64, RunError> {
        Ok(0)
    }
    async fn entities(&self) -> Result<BTreeSet<String>, RunError> {
        Ok(self.entities.clone())
    }
    async fn start_observers(&self, _run_dir: &Path, _blind: &[String]) -> Result<(), RunError> {
        Ok(())
    }
    async fn mark_decision(&self, _run_dir: &Path) -> Result<(), RunError> {
        Ok(())
    }
    async fn collect(&self, run_dir: &Path, _from_ns: u64, _to_ns: u64) -> Result<BTreeMap<String, bool>, RunError> {
        std::fs::create_dir_all(run_dir.join("raw")).map_err(|e| RunError::Collect(e.to_string()))?;
        Ok(BTreeMap::new())
    }
    async fn symptom(&self, _run_dir: &Path, _times: &Times) -> Result<Symptom, RunError> {
        let quiet = Window { requests: 1_000, failed: 0, timeouts: 0, p95_ms: 10.0 };
        Ok(Symptom { baseline: quiet, fault: quiet, onset_ns: None })
    }
    async fn aliases(&self, _run_dir: &Path) -> Result<Aliases, RunError> {
        Ok(Aliases::default())
    }
}

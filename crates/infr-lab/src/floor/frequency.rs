//! Guessing from history: the entities of a target, ranked by how often each was the cause before.

use std::collections::BTreeMap;

use crate::label::Label;
use crate::score::{Outcome, Prediction, Ranked};
use crate::snapshot::CaseMeta;

/// One prediction per case, the same for every case of a target. `training` is the valid,
/// observed fault labels of the dev split, and nothing else is read. The floor never abstains,
/// so on a control it always names a cause. That is the point of it: a predictor that cannot
/// beat it has learned nothing from the telemetry.
pub fn frequency_floor(cases: &[CaseMeta], training: &[Label]) -> Vec<Prediction> {
    cases
        .iter()
        .map(|case| {
            let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
            for cause in training.iter().filter(|label| label.target == case.target).flat_map(|label| &label.causes) {
                *counts.entry(cause.entity.as_str()).or_default() += 1;
            }
            let mut ranked: Vec<(&str, u32)> = counts.into_iter().collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            Prediction {
                case_id: case.case_id.clone(),
                // With nothing to learn from there is no guess to make, and saying so is not abstaining.
                outcome: if ranked.is_empty() { Outcome::Failed } else { Outcome::Ranked },
                ranked: ranked.into_iter().map(|(entity, _)| Ranked { entity: entity.to_string(), cause_type: None, confidence: None }).collect(),
                root_cause_set: None,
            }
        })
        .collect()
}

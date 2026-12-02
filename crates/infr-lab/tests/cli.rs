//! A hand-built set of cases with known answers, scored by the binary through files on disk.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use infr_lab::label::{ActionResult, Label, Status, Symptom, Window};
use infr_lab::scenario::{Cause, CauseType, Split, Target};
use infr_lab::score::TargetScore;

fn label(case: &str, cause: Option<&str>) -> Label {
    Label {
        case_id: case.into(),
        scenario_id: "hand-built".into(),
        scenario_version: 1,
        attempt: 1,
        target: Target::SystemdShop,
        split: Split::Sealed,
        causes: cause.iter().map(|e| Cause { entity: e.to_string(), cause_type: CauseType::ProcessKilled }).collect(),
        is_control: cause.is_none(),
        observed: true,
        baseline_start_ns: 0,
        slot_ns: 600,
        alert_ns: 660,
        decision_ns: 840,
        removed_at_ns: 900,
        end_ns: 1080,
        faults: cause.iter().map(|_| ActionResult { verified_effect: true, verified_revert: true, ..ActionResult::default() }).collect(),
        distractors: vec![],
        symptom: Symptom { baseline: Window::default(), fault: Window::default(), onset_ns: cause.map(|_| 700) },
        status: Status::Valid,
        coverage: BTreeMap::new(),
    }
}

/// Three cases on disk: `mid` at fault, `back` at fault, and a control.
fn runs(dir: &Path) {
    for (case, cause) in [("c-a", Some("mid")), ("c-b", Some("back")), ("c-c", None)] {
        let key = dir.join(case).join("key");
        std::fs::create_dir_all(&key).unwrap();
        std::fs::write(key.join("label.json"), serde_json::to_string(&label(case, cause)).unwrap()).unwrap();
        // A predictor may name a service by its address.
        std::fs::write(key.join("aliases.json"), r#"{"10.77.0.32:7002":"mid"}"#).unwrap();
    }
}

fn scored(dir: &Path, predictions: &str) -> TargetScore {
    let (file, out) = (dir.join("predictions.jsonl"), dir.join("score.json"));
    std::fs::write(&file, predictions).unwrap();
    let ran = Command::new(env!("CARGO_BIN_EXE_infr-lab")).arg("score").arg("--runs").arg(dir).arg("--predictions").arg(&file).arg("--out").arg(&out).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let mut scores: Vec<TargetScore> = serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap();
    assert_eq!(scores.len(), 1);
    scores.remove(0)
}

fn pair(rate: &infr_lab::score::Rate) -> (u32, u32) {
    (rate.num, rate.den)
}

#[test]
fn known_answers_score_as_expected_through_files() {
    let dir = tempfile::tempdir().unwrap();
    runs(dir.path());
    // The first by its address, the second in second place, the control left alone.
    let s = scored(
        dir.path(),
        r#"{"case_id":"c-a","outcome":"ranked","ranked":[{"entity":"10.77.0.32:7002"}]}
{"case_id":"c-b","outcome":"ranked","ranked":[{"entity":"front"},{"entity":"back"}]}
{"case_id":"c-c","outcome":"abstained"}
"#,
    );
    assert!(s.complete);
    assert_eq!((pair(&s.top1), pair(&s.top3), pair(&s.false_cause)), ((1, 2), (2, 2), (0, 1)));
    assert_eq!((s.target, s.split, s.faults_valid, s.controls_valid), (Target::SystemdShop, Split::Sealed, 2, 1));
}

#[test]
fn wrong_answers_on_the_same_cases_score_nothing_and_blame_the_control() {
    let dir = tempfile::tempdir().unwrap();
    runs(dir.path());
    let s = scored(
        dir.path(),
        r#"{"case_id":"c-a","outcome":"ranked","ranked":[{"entity":"front"}]}
{"case_id":"c-b","outcome":"ranked","ranked":[{"entity":"front"}]}
{"case_id":"c-c","outcome":"ranked","ranked":[{"entity":"front"}]}
"#,
    );
    assert!(s.complete);
    assert_eq!((pair(&s.top1), pair(&s.top3), pair(&s.false_cause)), ((0, 2), (0, 2), (1, 1)));
}

#[test]
fn a_case_without_a_prediction_makes_the_score_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    runs(dir.path());
    let s = scored(dir.path(), "{\"case_id\":\"c-a\",\"outcome\":\"ranked\",\"ranked\":[{\"entity\":\"mid\"}]}\n");
    assert!(!s.complete);
    assert_eq!(s.missing, 2);
}

#[test]
fn a_mistyped_split_is_refused_before_anything_runs() {
    let scenarios = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scenarios");
    let runs = tempfile::tempdir().unwrap();
    let ran = Command::new(env!("CARGO_BIN_EXE_infr-lab")).args(["run-suite", "--split", "deve", "--dir"]).arg(&scenarios).arg("--runs-dir").arg(runs.path()).output().unwrap();
    assert!(!ran.status.success());
    assert!(String::from_utf8_lossy(&ran.stderr).contains("unknown split \"deve\""), "{}", String::from_utf8_lossy(&ran.stderr));
}

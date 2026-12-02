//! A runner that is killed outright cannot undo its own fault. The next process has to.
//!
//! Run with `INFR_LAB_TEST=1`. It starts the real `infr-lab run` on a scenario whose fault is
//! "create a marker file on this machine", waits for the file, kills the process without warning,
//! and then runs `infr-lab reconcile`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use infr_lab::run::{JournalPhase, read_journal};

fn lab(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_infr-lab"));
    command.current_dir(dir).env("INFR_LAB_TEST", "1").env("INFR_LAB_TEST_PHASES", "1,120,1");
    command
}

#[test]
fn a_fault_left_by_a_killed_runner_is_removed_by_reconcile() {
    if std::env::var("INFR_LAB_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: set INFR_LAB_TEST=1 to run the kill test");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("fault-is-active");
    let scenario = format!(
        r#"
id = "marker-file"
version = 1
target = "systemd-shop"
split = "dev"

[[causes]]
entity = "node/local"
cause_type = "resource-disk"

[[faults]]
entity = "node/local"
probe = ["sh", "-c", "test -e {marker} && echo present || echo absent"]
expires_s = 600

[faults.mechanism]
kind = "node-shell"
host = "local"
start = ["touch", "{marker}"]
stop = ["rm", "-f", "{marker}"]
"#,
        marker = marker.display()
    );
    std::fs::write(dir.path().join("marker.toml"), scenario).unwrap();

    let mut runner = lab(dir.path()).args(["run", "--scenario", "marker.toml", "--runs-dir", "runs"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the fault never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Give the runner a moment to write its journal lines, then kill it without warning.
    std::thread::sleep(Duration::from_millis(300));
    runner.kill().unwrap();
    runner.wait().unwrap();
    assert!(marker.exists(), "a killed runner undoes nothing, so the fault is still there");

    let journal_dir = dir.path().join("runs/systemd-shop/journal");
    let before: Vec<JournalPhase> = read_journal(&journal_dir).unwrap().into_iter().map(|e| e.phase).collect();
    assert!(before.contains(&JournalPhase::Intent) && !before.contains(&JournalPhase::Reverted), "{before:?}");

    let out = lab(dir.path()).args(["reconcile", "--runs-dir", "runs"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 stopped"), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(!marker.exists(), "reconcile removed the fault");
    assert_eq!(read_journal(&journal_dir).unwrap().last().map(|e| e.phase), Some(JournalPhase::Reverted));
    assert!(!dir.path().join("runs/systemd-shop/DIRTY").exists());

    // With the target clean again, a whole run goes through: fault on, fault off, labelled.
    let out = lab(dir.path()).env("INFR_LAB_TEST_PHASES", "1,5,1").args(["run", "--scenario", "marker.toml", "--runs-dir", "runs"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!marker.exists());
    // The stand-in target reports a quiet system, so a delivered fault with no symptom is silent.
    assert!(String::from_utf8_lossy(&out.stdout).contains("Silent"), "{}", String::from_utf8_lossy(&out.stdout));
}

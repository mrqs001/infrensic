use std::fs;
use std::os::unix::fs::symlink;

use infr_agent::run::checked_dump_dir;

#[test]
fn directory_outside_the_state_directory_is_refused_and_not_created() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let outside = tmp.path().join("outside/raw");
    assert!(checked_dump_dir(&state, &outside).is_err());
    assert!(!tmp.path().join("outside").exists(), "a refused directory must not be created");
}

#[test]
fn directory_inside_the_state_directory_is_created() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let dir = checked_dump_dir(&state, &state.join("raw/deep")).unwrap();
    assert!(dir.is_dir() && dir.starts_with(state.canonicalize().unwrap()));
}

#[test]
fn dot_dot_cannot_climb_out() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    assert!(checked_dump_dir(&state, &state.join("raw/../../escaped")).is_err());
    assert!(!tmp.path().join("escaped").exists());
}

#[test]
fn symlink_inside_the_state_directory_cannot_lead_out() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let elsewhere = tmp.path().join("elsewhere");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    symlink(&elsewhere, state.join("link")).unwrap();
    assert!(checked_dump_dir(&state, &state.join("link/raw")).is_err());
    assert!(!elsewhere.join("raw").exists());
}

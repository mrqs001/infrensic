//! A guard on how kprobes are attached, checked against the source because the difference only
//! shows on a host where the test suite cannot run.
//!
//! libbpf's default way to attach a kprobe falls back to writing an event into tracefs when the
//! kernel's kprobe event source cannot be read. That is a write to the host, and it stays behind
//! if the agent is killed. Every kprobe must go through `attach::kprobe`, which forbids the fallback.

use std::fs;
use std::path::Path;

fn sources() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), fs::read_to_string(&p).unwrap()))
        .collect()
}

#[test]
fn no_kprobe_is_attached_in_libbpf_default_mode() {
    for (name, text) in sources() {
        assert!(!text.contains(".attach_kprobe("), "{name} attaches a kprobe in libbpf's default mode");
    }
}

#[test]
fn objects_that_hold_kprobes_are_not_auto_attached() {
    // A skeleton's own attach() uses the default mode for every kprobe in the object.
    for (name, text) in sources().into_iter().filter(|(n, _)| n != "lib.rs") {
        assert!(!text.contains("skel.attach()"), "{name} auto-attaches its programs");
    }
}

#[test]
fn the_helper_asks_for_the_perf_event_mode() {
    let (_, text) = sources().into_iter().find(|(n, _)| n == "attach.rs").expect("src/attach.rs");
    assert!(text.contains("PROBE_ATTACH_MODE_PERF"));
}

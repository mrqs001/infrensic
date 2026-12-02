//! A full disk, for real: the spools on a filesystem of 256 KiB, below both their budgets. When
//! the records spool cannot write, the samples spool's oldest segments go first, and every record
//! is kept. The filesystem is a tmpfs mounted in a user and mount namespace of a child process,
//! which needs no privilege. This file holds one test: the child is forked from this process.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::time::Duration;

use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::Sink;
use infr_agent::v2::spool::{Limits, Spool, sealed};
use infr_model::v2::{Body, Id128, Record, Samples, Subject, V2};

/// Exit codes of the child, each a different way of failing.
const UNSHARE: i32 = 77;
const MOUNT: i32 = 78;

fn write_file(path: &str, text: &str) -> bool {
    std::fs::write(path, text).is_ok()
}

/// The child: a namespace, the small filesystem, and the two spools on it. Returns what went wrong, if anything.
fn child(dir: &std::path::Path, uid: u32, gid: u32) -> i32 {
    // SAFETY: plain system calls on this single-threaded child's own namespaces.
    unsafe {
        if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) != 0 {
            return UNSHARE;
        }
    }
    if !(write_file("/proc/self/setgroups", "deny") && write_file("/proc/self/uid_map", &format!("0 {uid} 1")) && write_file("/proc/self/gid_map", &format!("0 {gid} 1"))) {
        return UNSHARE;
    }
    let (none, root, tmpfs, target, size) = (CString::new("none").unwrap(), CString::new("/").unwrap(), CString::new("tmpfs").unwrap(), CString::new(dir.to_str().unwrap()).unwrap(), CString::new("size=256k").unwrap());
    // SAFETY: valid C strings; the mounts are this namespace's own.
    unsafe {
        if libc::mount(none.as_ptr(), root.as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) != 0 || libc::mount(none.as_ptr(), target.as_ptr(), tmpfs.as_ptr(), 0, size.as_ptr().cast()) != 0 {
            return MOUNT;
        }
    }
    let limits = Limits { segment_bytes: 8 << 10, segment_age: Duration::from_secs(3_600), total_bytes: 1 << 30 };
    let (records_dir, samples_dir) = (dir.join("spool"), dir.join("spool-samples"));
    let (producer, epoch) = (Id128(1), Id128(7));
    // About 150 KiB of samples, in closed segments.
    let mut samples = Spool::open(&samples_dir, epoch, limits.clone()).unwrap();
    let mut seq = 0;
    while sealed(&samples_dir).unwrap().iter().map(|s| s.bytes).sum::<u64>() < 150 << 10 {
        let values: BTreeMap<String, f64> = (0..20).map(|i| (format!("metric_{i}_bytes"), 1e9 + i as f64)).collect();
        let line = Record { v: V2, producer, epoch, seq, boot_id: "boot-a".into(), boot_ns: seq, wall_ns: seq, body: Body::Samples(Samples { subject: Subject::Host, values }) };
        if !samples.write(&line) {
            return 10;
        }
        seq += 1;
    }
    samples.seal();
    let before = sealed(&samples_dir).unwrap().len();
    // Then about 150 KiB of records: together more than the disk holds.
    let mut records = Spool::open(&records_dir, epoch, limits).unwrap().relieved_by(&samples_dir);
    let mut ledger = Ledger::new(producer, epoch, "boot-a");
    let mut written = 0u64;
    while written < 150 << 10 {
        let record = ledger.heartbeat(Clock { boot_ns: 1, wall_ns: 1 });
        let size = serde_json::to_vec(&record).unwrap().len() as u64 + 1;
        if !records.write(&record) {
            return 11;
        }
        written += size;
    }
    records.seal();
    if records.dropped_records() != 0 {
        return 12;
    }
    if records.relieved() == 0 || sealed(&samples_dir).unwrap().len() >= before {
        return 13;
    }
    let kept: u64 = sealed(&records_dir).unwrap().iter().map(|s| s.count).sum();
    if kept != ledger_records(&ledger) {
        return 14;
    }
    0
}

fn ledger_records(ledger: &Ledger) -> u64 {
    ledger.next_seq()
}

#[test]
fn on_a_full_disk_samples_are_given_up_before_any_record() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: getuid and getgid have no preconditions; fork is followed in the child by plain
    // system calls and this test's own code, and the child never returns into the harness.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let code = child(dir.path(), uid, gid);
        // SAFETY: ends the child without running the parent's destructors.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just made.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let code = libc::WEXITSTATUS(status);
    assert!(code != UNSHARE && code != MOUNT, "this host does not let an unprivileged process make a user namespace and mount a tmpfs ({code}), so the test cannot run");
    assert_eq!(code, 0, "the child failed with {code}: 10 samples, 11 a record not written, 12 a record dropped, 13 no samples given up, 14 records missing");
}

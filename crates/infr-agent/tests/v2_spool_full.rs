//! The spool when a write fails part of the way, as on a full disk. This file holds one test
//! because it limits how large a file this process may write, which would reach any other test
//! running beside it.

use std::time::Duration;

use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::Sink;
use infr_agent::v2::spool::{Limits, Spool, read_segment, sealed};
use infr_model::v2::Id128;

#[test]
fn a_write_cut_short_leaves_no_half_line_and_the_record_goes_into_a_new_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    // Segments may grow large: what stops them is the file size this process is allowed.
    let mut spool = Spool::open(dir.path(), Id128(7), Limits { segment_bytes: 1 << 20, segment_age: Duration::from_secs(3_600), total_bytes: 1 << 30 }).unwrap();
    // SAFETY: setting this process's own limits and signal handling.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let limit = libc::rlimit { rlim_cur: 4_096, rlim_max: libc::RLIM_INFINITY };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
    let mut ok = 0;
    for _ in 0..100 {
        ok += usize::from(spool.write(&ledger.heartbeat(Clock { boot_ns: 1, wall_ns: 1 })));
        assert!(spool.flush());
    }
    assert!(spool.seal());
    // SAFETY: as above.
    unsafe {
        let limit = libc::rlimit { rlim_cur: libc::RLIM_INFINITY, rlim_max: libc::RLIM_INFINITY };
        libc::setrlimit(libc::RLIMIT_FSIZE, &limit);
    }
    assert_eq!(ok, 100, "every record found room");
    let segments = sealed(dir.path()).unwrap();
    assert!(segments.len() > 2, "{} segments", segments.len());
    let mut seqs = Vec::new();
    for s in &segments {
        let (records, bad) = read_segment(s).unwrap();
        assert_eq!(bad, 0, "no half line in {}", s.path.display());
        assert!(s.bytes <= 4_096);
        assert_eq!(s.count, records.len() as u64, "a segment's name says what it holds");
        seqs.extend(records.iter().map(|r| r.seq));
    }
    assert_eq!(seqs, (0..100).collect::<Vec<_>>());
}

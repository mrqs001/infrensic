//! The spool: the agent's records on disk, in segments, waiting to be sent.

use std::fs;
use std::os::unix::fs::symlink;
use std::time::Duration;

use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::Sink;
use infr_agent::v2::spool::{Limits, Segment, Spool, read_segment, sealed};
use infr_model::v2::{Id128, Record};

fn records(ledger: &mut Ledger, n: usize) -> Vec<Record> {
    (0..n).map(|_| ledger.heartbeat(Clock { boot_ns: 1, wall_ns: 1 })).collect()
}

fn put(spool: &mut Spool, records: &[Record]) {
    for r in records {
        assert!(spool.write(r));
    }
    assert!(spool.flush());
}

fn limits() -> Limits {
    Limits { segment_bytes: 1_000, segment_age: Duration::from_secs(3_600), total_bytes: 1 << 20 }
}

fn seqs(dir: &std::path::Path) -> Vec<u64> {
    sealed(dir).unwrap().iter().flat_map(|s| read_segment(s).unwrap().0).map(|r| r.seq).collect()
}

#[test]
fn records_come_back_from_segments_in_the_order_they_were_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    put(&mut spool, &records(&mut ledger, 40));
    spool.seal();
    let segments = sealed(dir.path()).unwrap();
    assert!(segments.len() >= 3, "a segment is closed when it reaches its size: {}", segments.len());
    assert_eq!(seqs(dir.path()), (0..40).collect::<Vec<_>>());
    // Each segment says what it holds without being opened.
    let first: &Segment = &segments[0];
    assert_eq!((first.epoch, first.first_seq), (Id128(7), 0));
    assert_eq!(first.last_seq + 1, segments[1].first_seq);
    assert_eq!(segments.iter().map(|s| s.count).sum::<u64>(), 40);
    // Acknowledged, a segment is gone.
    spool.acknowledge(first).unwrap();
    assert_eq!(seqs(dir.path()).first(), Some(&(first.last_seq + 1)));
}

#[test]
fn a_segment_is_also_closed_when_it_is_old_enough() {
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), Limits { segment_age: Duration::ZERO, ..limits() }).unwrap();
    put(&mut spool, &records(&mut ledger, 2));
    assert_eq!(seqs(dir.path()), vec![0, 1], "a flush closes a segment that has reached its age, so a quiet host still sends");
}

#[test]
fn above_its_size_the_spool_drops_the_oldest_segment_and_says_which_records_went() {
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), Limits { total_bytes: 3_000, ..limits() }).unwrap();
    put(&mut spool, &records(&mut ledger, 60));
    spool.seal();
    let kept = seqs(dir.path());
    let (from, to) = spool.take_dropped().expect("something had to go");
    assert_eq!(from, 0);
    assert_eq!(kept.first(), Some(&(to + 1)), "exactly the records before the first one kept");
    assert_eq!(kept.last(), Some(&59));
    assert_eq!(spool.take_dropped(), None, "reported once");
    assert!(sealed(dir.path()).unwrap().iter().map(|s| s.bytes).sum::<u64>() <= 3_000);
}

#[test]
fn a_restart_finds_what_the_last_run_had_not_sent_and_a_line_cut_short_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    put(&mut spool, &records(&mut ledger, 13));
    // The agent is killed with a segment still open, in the middle of writing a line.
    let open: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".open")).collect();
    assert_eq!(open.len(), 1);
    fs::write(open[0].path(), [fs::read(open[0].path()).unwrap(), b"{\"v\":2,\"producer\":\"00".to_vec()].concat()).unwrap();
    drop(spool);

    let mut next_run = Ledger::new(Id128(1), Id128(8), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(8), limits()).unwrap();
    assert_eq!(spool.torn(), 1);
    put(&mut spool, &records(&mut next_run, 3));
    spool.seal();
    let segments = sealed(dir.path()).unwrap();
    let by_epoch: Vec<(Id128, Vec<u64>)> = segments.iter().map(|s| (s.epoch, read_segment(s).unwrap().0.iter().map(|r| r.seq).collect())).collect();
    let of = |epoch: Id128| by_epoch.iter().filter(|(e, _)| *e == epoch).flat_map(|(_, s)| s.clone()).collect::<Vec<_>>();
    assert_eq!(of(Id128(7)), (0..13).collect::<Vec<_>>(), "the first run's records, whole, under the first run's epoch");
    assert_eq!(of(Id128(8)), vec![0, 1, 2]);
    assert!(segments.iter().position(|s| s.epoch == Id128(7)) < segments.iter().position(|s| s.epoch == Id128(8)), "and sent before the new run's");
}

#[test]
fn nothing_in_the_spool_directory_is_followed_out_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let victim = elsewhere.path().join("victim");
    fs::write(&victim, "keep me\n").unwrap();
    // Names a segment would have, planted as links.
    symlink(&victim, dir.path().join("00000000000000000001-00000000000000000000000000000007-00000000000000000000-00000000000000000000-1.seg")).unwrap();
    symlink(&victim, dir.path().join("00000000000000000002-00000000000000000000000000000007-00000000000000000000.open")).unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    put(&mut spool, &records(&mut ledger, 3));
    spool.seal();
    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
    assert_eq!(seqs(dir.path()), vec![0, 1, 2], "a link is not a segment");
}

#[test]
fn one_writer_at_a_time_on_a_spool() {
    // A live writer holds the lock until it closes its spool.
    let dir = tempfile::tempdir().unwrap();
    let first = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    assert!(Spool::open(dir.path(), Id128(8), limits()).is_err(), "a second writer is refused");
    drop(first);
    assert!(Spool::open(dir.path(), Id128(8), limits()).is_ok(), "and let in once the first is gone");
}

#[test]
fn an_epochs_segments_go_in_the_order_of_their_records_whatever_the_clock_said() {
    // Moving the clock back preserves sequence order within the epoch.
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let rs = records(&mut ledger, 4);
    let line = |r: &Record| serde_json::to_string(r).unwrap() + "\n";
    fs::write(dir.path().join(format!("{:020}-{}-{:020}-{:020}-2.seg", 900, Id128(7), 0, 1)), line(&rs[0]) + &line(&rs[1])).unwrap();
    fs::write(dir.path().join(format!("{:020}-{}-{:020}-{:020}-2.seg", 100, Id128(7), 2, 3)), line(&rs[2]) + &line(&rs[3])).unwrap();
    // An earlier run, begun before both.
    fs::write(dir.path().join(format!("{:020}-{}-{:020}-{:020}-1.seg", 50, Id128(6), 0, 0)), line(&rs[0])).unwrap();
    let order: Vec<(Id128, u64)> = sealed(dir.path()).unwrap().iter().map(|s| (s.epoch, s.first_seq)).collect();
    assert_eq!(order, vec![(Id128(6), 0), (Id128(7), 0), (Id128(7), 2)]);
}

#[test]
fn a_segment_left_open_that_is_also_somewhere_else_is_not_touched() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().join("theirs");
    fs::write(&outside, "{\"v\":2,\"whole line\"}\n{\"cut sh").unwrap();
    let name = dir.path().join(format!("{:020}-{}-{:020}.open", 1, Id128(7), 0));
    if fs::hard_link(&outside, &name).is_err() {
        return; // The two directories are on different file systems here.
    }
    drop(Spool::open(dir.path(), Id128(8), limits()).unwrap());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "{\"v\":2,\"whole line\"}\n{\"cut sh", "a file with another name too is not ours to cut");
}

#[test]
fn a_segment_that_cannot_be_closed_is_kept_and_closed_later() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), Limits { segment_bytes: 1 << 20, ..limits() }).unwrap();
    put(&mut spool, &records(&mut ledger, 5));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let closed = spool.seal();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    if closed {
        return; // Run as root, which a read-only directory does not stop.
    }
    assert!(sealed(dir.path()).unwrap().is_empty());
    put(&mut spool, &records(&mut ledger, 2));
    assert!(spool.seal(), "closed once it can be");
    assert_eq!(seqs(dir.path()), (0..7).collect::<Vec<_>>(), "with everything written to it, in one segment");
    assert_eq!(sealed(dir.path()).unwrap().len(), 1);
}

#[test]
fn what_the_last_close_of_a_run_drops_is_named_before_the_run_says_it_stopped() {
    // The final seal can evict a segment. Its gap precedes the stop record.
    use infr_agent::v2::observe::{Writer, finish};
    use infr_model::v2::Body;
    let dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::new(Id128(1), Id128(7), "boot-a");
    let spool = Spool::open(dir.path(), Id128(7), Limits { segment_bytes: 1 << 20, total_bytes: 6_000, ..limits() }).unwrap();
    let mut writer = Writer::new(spool);
    let at = Clock { boot_ns: 1, wall_ns: 1 };
    for _ in 0..30 {
        assert!(writer.write(&[ledger.heartbeat(at)]));
    }
    assert!(writer.out.seal());
    for _ in 0..20 {
        assert!(writer.write(&[ledger.heartbeat(at)]));
    }
    finish(&mut writer, &mut ledger, at);
    let all: Vec<Record> = sealed(dir.path()).unwrap().iter().flat_map(|s| read_segment(s).unwrap().0).collect();
    assert!(matches!(all.last().map(|r| &r.body), Some(Body::Stopped)));
    let gaps: Vec<(u64, u64)> = all.iter().filter_map(|r| if let Body::Gap(g) = &r.body { Some((g.from_seq, g.to_seq)) } else { None }).collect();
    assert_eq!(gaps, vec![(0, 29)], "the first thirty went, and that is said");
}

#[test]
fn another_producers_segments_are_moved_out_of_the_way() {
    // Pre-enrolment segments belong to a different producer.
    use infr_agent::v2::spool::set_aside_other_producers;
    let (dir, aside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    {
        let mut before = Ledger::new(Id128(1), Id128(6), "boot-a");
        let mut spool = Spool::open(dir.path(), Id128(6), limits()).unwrap();
        put(&mut spool, &records(&mut before, 3));
        spool.seal();
    }
    let mut now = Ledger::new(Id128(2), Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    put(&mut spool, &records(&mut now, 2));
    spool.seal();
    assert_eq!(set_aside_other_producers(dir.path(), Id128(2), aside.path()).unwrap(), 1);
    let left = sealed(dir.path()).unwrap();
    assert_eq!(left.iter().map(|s| s.epoch).collect::<Vec<_>>(), vec![Id128(7)]);
    assert_eq!(fs::read_dir(aside.path()).unwrap().count(), 1, "kept, not deleted");
}

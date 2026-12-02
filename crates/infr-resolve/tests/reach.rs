//! The reach: an answer at V uses the evidence within reach of V, and no other. Each test
//! names the record the reach leaves out, and says what the answer is without it.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::window::{Marks, ranges};
use infr_resolve::*;
use infr_resolve::testkit::graph;

fn ask(stored: &[Stored], v: u64, rules: &Rules) -> Graph {
    graph(&Evidence { records: stored, associations: &[] }, v, u64::MAX, rules)
}

/// Whether the record at this K is within reach of V.
fn in_reach(stored: &[Stored], k_of_record: u64, v: u64, rules: &Rules) -> bool {
    let record = &stored.iter().find(|s| s.k == k_of_record).unwrap().record;
    ranges(&Marks::from_records(stored, u64::MAX), v, rules)[&(record.producer, record.epoch)].keeps(record.seq)
}

#[test]
fn a_process_a_scan_could_first_read_long_after_v_informs_v_only_within_reach() {
    // The first readable scan at 800 s finds a process that starts before both query times.
    let mut h = Host::new(1);
    let mut t = 0.0;
    while t < 800.0 {
        h.at(t).scan_with(&[Scope::Processes]);
        t += 10.0;
    }
    h.at(800.0).scan();
    h.see(h.process(41, 300, "/usr/bin/late", "/system.slice/late.service"));
    // The sighting itself: the record just written.
    let sighting = h.records().iter().rposition(|r| matches!(&r.body, Body::Seen(s) if matches!(&s.object, Object::Process(p) if p.key.pid == 41))).unwrap() as u64 + 1;
    h.at(810.0).scan();
    let stored = deliver(h.records());
    let rules = Rules::default();

    // At 500 s the sighting is 300 s on, within six minutes: the process was there.
    assert!(in_reach(&stored, sighting, h.wall(500.0), &rules));
    assert_eq!(ask(&stored, h.wall(500.0), &rules).process(h.producer, 41), Some(Presence::Present));
    // At 420 s, after it started, the sighting is 380 s on, out of reach: nothing within reach says it was there.
    assert!(!in_reach(&stored, sighting, h.wall(420.0), &rules));
    assert_eq!(ask(&stored, h.wall(420.0), &rules).process(h.producer, 41), None);
}

#[test]
fn a_close_long_after_v_confirms_a_connection_only_within_reach() {
    // The namespace is unreadable after the opening. Checkpoints restate the connection
    // every five minutes and the close confirms its lifetime.
    let mut h = Host::new(1);
    h.at(10.0).scan();
    let process = h.process(100, 1, "/usr/bin/front", "/system.slice/front.service");
    h.see(process.clone());
    let front = h.pkey(100, 1);
    h.at(100.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.32:7002");
    let mut t = 105.0;
    while t < 1_000.0 {
        h.at(t).scan_with(&[Scope::Sockets { netns: 1 }]);
        if (t - 105.0) % 300.0 == 0.0 {
            // The process is in every scan. The connection was last found by none: only the scan current when it opened stands for it.
            let (row, now) = (h.open_row(1, End::Client, Some(front.clone()), "10.77.0.31:40001", "10.77.0.32:7002", 100.0, 1, None), h.current_scan());
            h.checkpoint(vec![(process.clone(), now), (row, 1)]);
        }
        t += 10.0;
    }
    h.at(1_000.0).closed(1, "10.77.0.31:40001", "10.77.0.32:7002");
    let close = h.records().len() as u64;
    h.at(1_005.0).scan();
    let stored = deliver(h.records());
    let rules = Rules { lookback_ns: 5 * S, ..Rules::default() };
    let counts = |v: f64| ask(&stored, h.wall(v), &rules).edges.iter().map(|e| (e.connections, e.possible)).collect::<Vec<_>>();

    // At 700 s the close is within reach: known open then.
    assert!(in_reach(&stored, close, h.wall(700.0), &rules));
    assert_eq!(counts(700.0), vec![(1, 0)]);
    // At 300 s it is out of reach: possibly open, and no more.
    assert!(!in_reach(&stored, close, h.wall(300.0), &rules));
    assert_eq!(counts(300.0), vec![(0, 1)]);
}

#[test]
fn a_range_runs_from_the_scan_before_its_start_to_the_scan_after_its_end() {
    let mut h = Host::new(1);
    for i in 0..720 {
        let t = i as f64 * 5.0;
        h.at(t).scan();
        h.at(t + 1.0).heartbeat();
    }
    h.at(3_600.0).scan();
    let stored = deliver(h.records());
    let (rules, v) = (Rules::default(), 1_800.0);
    let range = &ranges(&Marks::from_records(&stored, u64::MAX), h.wall(v), &rules)[&(h.producer, h.epoch)];
    let scan_began = |secs: f64| stored.iter().find_map(|s| if let Body::Scan(scan) = &s.record.body { (scan.started_boot_ns == (secs * S as f64) as u64).then_some((scan.first_seq, s.record.seq)) } else { None }).unwrap();
    // Start: 1,800 − 300 − 2 − 360 = 1,138 s, so the scan that began at 1,135 s, from its first record.
    assert_eq!(range.from_seq, scan_began(1_135.0).0);
    // End: 2,160 s, the record of the scan that began then.
    assert_eq!(range.to_seq, Some(scan_began(2_160.0).1));
    let fetched = stored.iter().filter(|s| range.keeps(s.record.seq)).count();
    assert!(fetched * 100 < stored.len() * 30, "{fetched} of {} records", stored.len());
    // And the answer from those alone is the answer: the test kit's graph checks it.
    assert_eq!(ask(&stored, h.wall(v), &rules).producer(h.producer).unwrap().coverage, Covered::Yes);
}

#[test]
fn runs_outside_the_range_are_on_the_roster_and_cover_nothing() {
    let mut old = Host::new(1);
    old.at(10.0).scan();
    old.see(old.process(100, 1, "/usr/bin/gone", "/system.slice/gone.service"));
    old.at(20.0).scan();
    let mut now = Host::new(2);
    for i in 0..200 {
        now.at(i as f64 * 10.0).scan();
    }
    let mut later = Host::new(3);
    later.at(1_990.0).scan();
    let mut records = old.records();
    records.extend(now.records());
    records.extend(later.records());
    let stored = deliver(records);
    let g = ask(&stored, now.wall(1_000.0), &Rules::default());
    assert_eq!(g.producer(old.producer).unwrap().coverage, Covered::No("no agent run covers this time".into()), "the run that ended long before");
    assert_eq!(g.producer(later.producer).unwrap().coverage, Covered::No("no agent run covers this time".into()), "the run that began long after");
    assert_eq!(g.producer(now.producer).unwrap().coverage, Covered::Yes);
    assert_eq!(g.process(old.producer, 100), None);
    let r = ranges(&Marks::from_records(&stored, u64::MAX), now.wall(1_000.0), &Rules::default());
    assert!(r[&(later.producer, later.epoch)].only_first);
    assert!(r[&(old.producer, old.epoch)].only_first, "its last record is long before the range");
}

#[test]
fn a_record_written_out_of_time_order_places_the_range_once() {
    // A queued event can arrive after a later timestamp. The range uses every record's marks.
    let mut h = Host::new(1);
    for i in 0..8 {
        h.at(i as f64).heartbeat();
    }
    h.at(100.1).heartbeat();
    h.at(99.9).closed(9, "10.77.0.31:40001", "10.77.0.32:7002");
    // The run's first eight records have not arrived: the first visible is the one stamped 100.1 s.
    let stored = deliver(h.records().into_iter().filter(|r| r.seq >= 8).collect());
    let rules = Rules::default();
    // The range starts at 100 s: the run's last record, by its sequence number, is before it.
    let v = h.wall(100.0) + rules.lookback_ns + rules.pair_skew_ns + rules.reach_ns;
    let ranges = ranges(&Marks::from_records(&stored, u64::MAX), v, &rules);
    let fetched: Vec<Stored> = stored.iter().filter(|s| ranges[&(s.record.producer, s.record.epoch)].keeps(s.record.seq)).cloned().collect();
    let full = graph(&Evidence { records: &stored, associations: &[] }, v, u64::MAX, &rules);
    let part = infr_resolve::graph_in(&Evidence { records: &fetched, associations: &[] }, &ranges, v, u64::MAX, &rules);
    assert_eq!(part, full);
    assert_eq!(part.producer(h.producer).unwrap().pending, 0, "nothing is missing: what was not read was not read");
}

#[test]
fn a_runs_first_record_outside_its_range_ties_its_clock_and_says_nothing_else() {
    // A sighting inside the range cannot undo a process end outside it.
    let mut h = Host::new(1);
    let gone = h.process(77, 1, "/usr/bin/gone", "/system.slice/gone.service");
    h.see(gone.clone());
    h.at(0.0).scan();
    h.at(10.0).scan();
    h.unsee(&gone, 1);
    for i in 2..200 {
        h.at(i as f64 * 10.0).scan();
    }
    let mut records = h.records();
    assert!(matches!(records[0].body, Body::Seen(_)), "the run's first record is the sighting");
    // Nothing before it, as when the agent's first record is the first it wrote.
    records.retain(|r| r.seq > 0 || matches!(r.body, Body::Seen(_)));
    let stored = deliver(records);
    let g = ask(&stored, h.wall(1_900.0), &Rules::default());
    assert_eq!(g.process(h.producer, 77), None, "{:?}", g.workloads);
    assert_eq!(g.producer(h.producer).unwrap().coverage, Covered::Yes);
}

#[test]
fn a_restatement_naming_a_scan_before_the_range_does_not_make_an_object_certain() {
    // Checkpoints restate the process from scan 1 while newer process scans are unreadable.
    let mut h = Host::new(1);
    h.at(0.0).scan();
    let p = h.process(55, 1, "/usr/bin/kept", "/system.slice/kept.service");
    h.see(p.clone());
    let mut t = 10.0;
    while t <= 1_500.0 {
        h.at(t).scan_with(&[Scope::Processes]);
        if (t as u64).is_multiple_of(300) {
            h.at(t + 5.0).checkpoint(vec![(p.clone(), 1)]);
        }
        t += 10.0;
    }
    let stored = deliver(h.records());
    // Just before the checkpoint written at 1,505 s, which names scan 1.
    let g = ask(&stored, h.wall(1_504.0), &Rules::default());
    assert_eq!(g.process(h.producer, 55), Some(Presence::Maybe), "known to the agent, confirmed by nothing in reach");
}

//! Workload presence across incomplete scans, late records and producer restarts.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::testkit::graph;

fn at(stored: &[Stored], v: u64, k: u64) -> Graph {
    graph(&Evidence { records: stored, associations: &[] }, v, k, &Rules::default())
}

fn now(stored: &[Stored], v: u64) -> Graph {
    at(stored, v, u64::MAX)
}

/// A host whose agent has been running for a while, with heartbeats, and two processes.
fn two_processes(h: &mut Host) -> (Object, Object) {
    let (a, b) = (h.process(100, 1, "/usr/bin/alpha", "/system.slice/alpha.service"), h.process(200, 2, "/usr/bin/beta", "/system.slice/beta.service"));
    h.at(10.0).scan();
    h.see(a.clone()).see(b.clone());
    (a, b)
}

#[test]
fn an_incomplete_scan_ends_nothing_and_what_it_did_see_counts() {
    let mut h = Host::new(1);
    let (_a, b) = two_processes(&mut h);
    // The second scan cannot list processes. Beta has in fact gone. Gamma is new, and is seen.
    h.at(20.0).scan_with(&[Scope::Processes]);
    let gamma = h.process(300, 15, "/usr/bin/gamma", "/system.slice/gamma.service");
    h.see(gamma);
    // The third scan can, and says beta is not there. It was last seen in the first.
    h.at(30.0).scan();
    h.unsee(&b, 1);
    h.at(40.0).scan();
    let stored = deliver(h.records());

    let g = now(&stored, h.wall(25.0));
    assert_eq!(g.process(h.producer, 100), Some(Presence::Present), "alpha was there in scan 1 and again in scan 3, and a process cannot stop and come back");
    assert_eq!(g.process(h.producer, 200), Some(Presence::Maybe), "beta ended somewhere between scan 1 and scan 3");
    assert_eq!(g.process(h.producer, 300), Some(Presence::Present), "a positive sighting counts whatever else the scan missed");

    let g = now(&stored, h.wall(35.0));
    assert_eq!(g.process(h.producer, 200), None, "after the scan that missed it");
    assert_eq!(g.process(h.producer, 100), Some(Presence::Present));
}

#[test]
fn a_process_is_there_from_its_own_start_time_and_other_objects_only_from_their_first_sighting() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.at(20.0).scan();
    // Seen first in scan 3, and it started at 12 s: before scan 2, which was complete and did not have it.
    let p = h.process(100, 12, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.at(30.0).scan();
    h.see(p);
    h.at(40.0).scan();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(25.0)).process(h.producer, 100), Some(Presence::Present), "its key holds its start time");
    assert_eq!(now(&stored, h.wall(11.0)).process(h.producer, 100), None, "it had not started");
}

#[test]
fn across_a_restart_the_same_process_is_the_same_and_the_time_between_was_not_watched() {
    let mut h = Host::new(1);
    let (a, _b) = two_processes(&mut h);
    h.at(20.0).scan();
    h.at(30.0).heartbeat();
    // The agent is down from 30 s to 120 s. Beta exits in that time and nobody sees it.
    h.restart();
    h.at(120.0).scan();
    let id = h.checkpoint_begin();
    h.restate(a);
    h.checkpoint_end(id, &[("process", 1)]);
    h.at(130.0).scan();
    h.at(150.0).heartbeat();
    let stored = deliver(h.records());

    let g = now(&stored, h.wall(80.0));
    assert_eq!(g.producer(h.producer).unwrap().coverage, Covered::No("no agent run covers this time".into()));
    assert_eq!(g.process(h.producer, 100), Some(Presence::Present), "a process cannot stop and come back with the same start time");
    assert_eq!(g.process(h.producer, 200), None, "nothing says beta was there at 80 s, and nothing was watching");

    let g = now(&stored, h.wall(125.0));
    assert_eq!(g.producer(h.producer).unwrap().coverage, Covered::Yes);
    assert_eq!((g.process(h.producer, 100), g.process(h.producer, 200)), (Some(Presence::Present), None));
}

#[test]
fn a_late_record_changes_what_is_true_and_not_what_was_known() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    let late = h.process(300, 5, "/usr/bin/gamma", "/system.slice/gamma.service");
    h.see(late);
    h.at(20.0).scan();
    h.at(30.0).scan();
    let mut records = h.records();
    // The sighting of gamma, sequence number 0, is the last thing to arrive.
    let gamma = records.remove(0);
    assert!(matches!(gamma.body, Body::Seen(_)));
    records.push(gamma);
    let stored = deliver(records);
    let before_it_arrived = stored.len() as u64 - 1;

    let early = at(&stored, h.wall(25.0), before_it_arrived);
    assert_eq!(early.process(h.producer, 300), None);
    assert_eq!(early.producer(h.producer).unwrap().pending, 1, "a hole that may still be filled");
    assert_eq!(early.producer(h.producer).unwrap().coverage, Covered::Uncertain("records are missing around this time".into()));

    let later = now(&stored, h.wall(25.0));
    assert_eq!(later.process(h.producer, 300), Some(Presence::Present));
    assert_eq!((later.producer(h.producer).unwrap().pending, &later.producer(h.producer).unwrap().coverage), (0, &Covered::Yes));

    assert_eq!(at(&stored, h.wall(25.0), before_it_arrived), early, "asking again with the same K gives the same answer");
}

#[test]
fn a_record_the_agent_says_it_discarded_is_a_loss_and_a_silent_tail_is_not_a_quiet_host() {
    let mut h = Host::new(1);
    let (a, b) = two_processes(&mut h);
    h.at(20.0).lose().lose();
    h.at(30.0).gap(3, 4);
    // A whole checkpoint restates everything, so from then on nothing is in doubt.
    h.at(40.0).scan();
    let id = h.checkpoint_begin();
    h.restate(a).restate(b);
    h.checkpoint_end(id, &[("process", 2)]);
    h.at(45.0).scan();
    h.at(60.0).heartbeat();
    let stored = deliver(h.records());

    let g = now(&stored, h.wall(25.0));
    let p = g.producer(h.producer).unwrap();
    assert_eq!((p.lost, p.pending, &p.coverage), (2, 0, &Covered::Uncertain("records were lost around this time".into())));
    assert_eq!(now(&stored, h.wall(50.0)).producer(h.producer).unwrap().coverage, Covered::Yes);
    // After its last record the producer is not known. It is not a host where nothing happens.
    let g = now(&stored, h.wall(61.0));
    assert_eq!(g.producer(h.producer).unwrap().coverage, Covered::No("no agent run covers this time".into()));
    assert!(g.workloads.is_empty());
}

#[test]
fn only_a_whole_checkpoint_can_say_that_something_is_gone() {
    // After a gap, a checkpoint restates alpha and not beta.
    let story = |damage: &str| {
        let mut h = Host::new(1);
        let (a, _b) = two_processes(&mut h);
        h.at(20.0).scan();
        h.at(21.0).lose();
        h.at(30.0).gap(4, 4);
        h.at(31.0).scan();
        let id = h.checkpoint_begin();
        let mut v = h.wall(35.0);
        match damage {
            "none" => {
                h.restate(a);
                h.checkpoint_end(id, &[("process", 1)]);
            }
            "a restatement is missing" => {
                h.restate(a).lose();
                h.checkpoint_end(id, &[("process", 2)]);
            }
            "the counts disagree" => {
                h.restate(a);
                h.checkpoint_end(id, &[("process", 2)]);
            }
            "it says it was cut short" => {
                h.restate(a);
                h.checkpoint_cut_short(id, &[("process", 1)]);
            }
            "alpha is restated twice to make the count" => {
                h.restate(a.clone()).restate(a);
                h.checkpoint_end(id, &[("process", 2)]);
            }
            "a row is from a scan after the one it was cut at" => {
                h.emit(Body::Seen(Seen { scan: 99, restated: true, object: a }));
                h.checkpoint_end(id, &[("process", 1)]);
            }
            _ => {
                // The agent restarts before it can write the end, and its next run sees alpha.
                h.restate(a.clone());
                v = h.wall(31.0);
                h.restart();
                h.at(38.0).scan();
                h.see(a);
            }
        }
        h.at(38.0).scan();
        h.at(40.0).heartbeat();
        (h.producer, v, deliver(h.records()))
    };
    let (producer, v, whole) = story("none");
    assert_eq!(now(&whole, v).process(producer, 200), None, "a whole checkpoint without beta: it ended in the gap");
    assert_eq!(now(&whole, v).process(producer, 100), Some(Presence::Present));
    for damage in ["a restatement is missing", "the counts disagree", "it says it was cut short", "alpha is restated twice to make the count", "a row is from a scan after the one it was cut at", "cut off by a restart"] {
        let (producer, v, stored) = story(damage);
        assert_eq!(now(&stored, v).process(producer, 200), Some(Presence::Maybe), "{damage}: beta is not removed");
        // What was restated counts. Where a record is missing after it, even that is in doubt.
        // A row that names a scan that never was is a sighting at the time it was written and
        // no anchor for anything later.
        let alpha = if damage == "a restatement is missing" || damage.starts_with("a row is from") { Presence::Maybe } else { Presence::Present };
        assert_eq!(now(&stored, v).process(producer, 100), Some(alpha), "{damage}");
    }
}

#[test]
fn a_checkpoint_settles_only_what_the_hole_before_it_hid_and_each_hole_has_its_own() {
    // Alpha is seen. The next scan cannot list processes. Then two records are lost, which
    // could have been a scan that could, and alpha's ending.
    let mut h = Host::new(1);
    let (_a, _b) = two_processes(&mut h);
    h.at(20.0).scan_with(&[Scope::Processes]);
    h.at(21.0).lose().lose();
    h.at(25.0).gap(4, 5);
    h.at(30.0).scan();
    let id = h.checkpoint_begin();
    h.checkpoint_end(id, &[]);
    h.at(40.0).scan();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(15.0)).process(h.producer, 100), Some(Presence::Maybe), "nothing that could list processes saw alpha after 10 s");
    assert_eq!(now(&stored, h.wall(35.0)).process(h.producer, 100), None, "the checkpoint is whole and empty");

    // A first hole, settled by an empty checkpoint. Then gamma appears, a second hole hides
    // its ending, and a second empty checkpoint settles that one.
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.at(11.0).lose();
    h.at(15.0).gap(1, 1);
    h.at(20.0).scan();
    let id = h.checkpoint_begin();
    h.checkpoint_end(id, &[]);
    h.at(30.0).scan();
    h.see(h.process(300, 25, "/usr/bin/gamma", "/system.slice/gamma.service"));
    h.at(40.0).lose();
    h.at(45.0).gap(8, 8);
    h.at(50.0).scan();
    let id = h.checkpoint_begin();
    h.checkpoint_end(id, &[]);
    h.at(60.0).scan();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(28.0)).process(h.producer, 300), Some(Presence::Present));
    assert_eq!(now(&stored, h.wall(45.0)).process(h.producer, 300), Some(Presence::Maybe), "after the scan that saw it, with a record missing before the next");
    assert_eq!(now(&stored, h.wall(55.0)).process(h.producer, 300), None, "the second checkpoint does not have it");
}

#[test]
fn a_producer_that_stops_sending_is_not_known_and_not_quiet() {
    let mut h = Host::new(1);
    two_processes(&mut h);
    h.at(30.0).heartbeat();
    h.at(60.0).heartbeat();
    // Then nothing for a long time, and one more heartbeat: the agent was stuck, not stopped.
    h.at(400.0).heartbeat();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(45.0)).producer(h.producer).unwrap().coverage, Covered::Yes);
    assert_eq!(now(&stored, h.wall(200.0)).producer(h.producer).unwrap().coverage, Covered::No("the agent wrote nothing around this time".into()));
}

#[test]
fn connections_the_kernel_keeps_reporting_do_not_show_that_the_agent_is_scanning() {
    let mut h = Host::new(1);
    two_processes(&mut h);
    h.at(30.0).heartbeat();
    // The scanning side of the agent is stuck. Its kernel programs keep reporting connections.
    for (n, secs) in [40.0, 100.0, 160.0, 220.0].into_iter().enumerate() {
        h.at(secs);
        h.opened(n as u64 + 1, None, &format!("10.77.0.31:4000{n}"), "10.77.0.32:7002");
    }
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(25.0)).producer(h.producer).unwrap().coverage, Covered::Yes);
    assert_eq!(now(&stored, h.wall(150.0)).producer(h.producer).unwrap().coverage, Covered::No("no heartbeat or scan after this time".into()));
}

#[test]
fn what_the_agent_could_see_is_reported_capability_by_capability() {
    let mut h = Host::new(1);
    h.at(10.0).coverage(&[("processes", CapState::Ok), ("live-events", CapState::Absent), ("docker", CapState::ExpectedMissing)]);
    h.at(15.0).scan();
    h.at(25.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(20.0));
    let p = g.producer(h.producer).unwrap();
    assert_eq!(p.coverage, Covered::Yes, "the agent was running");
    let states: Vec<(&str, CapState, Option<&str>)> = p.capabilities.iter().map(|c| (c.name.as_str(), c.state, c.reason.as_deref())).collect();
    assert_eq!(states, vec![("processes", CapState::Ok, None), ("live-events", CapState::Absent, Some("test")), ("docker", CapState::ExpectedMissing, Some("test"))], "and this is what it could and could not see");
    assert!(now(&stored, h.wall(9.0)).producer(h.producer).unwrap().capabilities.is_empty(), "before it had said");
}

#[test]
fn part_of_a_hole_can_be_lost_and_the_rest_still_expected_and_an_orderly_stop_settles_it() {
    let mut h = Host::new(1);
    h.at(10.0).heartbeat();
    h.at(11.0).lose().lose().lose();
    h.at(12.0).gap(2, 2);
    h.at(13.0).stopped();
    let stored = deliver(h.records());
    let before_the_stop = at(&stored, h.wall(11.0), 2);
    let p = before_the_stop.producer(h.producer).unwrap();
    assert_eq!((p.pending, p.lost), (2, 1), "one of the three was declared discarded");
    let p = now(&stored, h.wall(11.0));
    let p = p.producer(h.producer).unwrap();
    assert_eq!((p.pending, p.lost), (0, 3), "the agent stopped in good order: nothing more is coming");
}

#[test]
fn two_runs_of_one_producer_at_once_are_both_kept_and_flagged() {
    let mut first = Host::new(1);
    let (a, _b) = two_processes(&mut first);
    first.at(50.0).scan();
    first.at(100.0).heartbeat();
    // A second agent with the same enrolment starts at 50 s and sees only alpha.
    let mut second = first.second_agent();
    second.at(50.0).scan();
    let id = second.checkpoint_begin();
    second.restate(a);
    second.checkpoint_end(id, &[("process", 1)]);
    second.at(60.0).scan();
    second.see(second.process(300, 55, "/usr/bin/gamma", "/system.slice/gamma.service"));
    second.at(70.0).scan();
    second.at(150.0).heartbeat();
    let mut records = first.records();
    records.extend(second.records());
    let stored = deliver(records);

    let g = now(&stored, first.wall(80.0));
    assert!(g.flags.contains(&Flag::OverlappingEpochs { producer: first.producer }));
    assert_eq!(g.process(first.producer, 200), Some(Presence::Maybe), "the second run's checkpoint does not revoke what the first run saw");
    assert_eq!(now(&stored, first.wall(65.0)).process(first.producer, 300), Some(Presence::Present), "and what only the second run saw is kept");
}

#[test]
fn the_same_record_twice_is_a_retry_and_two_contents_under_one_number_are_a_conflict() {
    let mut h = Host::new(1);
    two_processes(&mut h);
    let mut records = h.records();
    records.push(records[1].clone());
    let retried = deliver(records.clone());
    assert!(now(&retried, h.wall(10.5)).flags.is_empty());
    let mut forged = records[2].clone();
    forged.seq = 1;
    records.push(forged);
    let g = now(&deliver(records), h.wall(10.5));
    assert!(g.flags.contains(&Flag::Conflict { producer: h.producer, epoch: h.epoch, seq: 1 }));
}

#[test]
fn a_wall_clock_that_steps_back_does_not_reorder_what_happened() {
    let mut h = Host::new(1);
    let (_a, b) = two_processes(&mut h);
    // At 20 s after boot the wall clock is set back an hour.
    h.at(20.0).step_wall(-3_600);
    h.scan();
    h.at(30.0).scan();
    h.unsee(&b, 2);
    h.at(40.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(25.0));
    assert!(g.flags.contains(&Flag::ClockStep { producer: h.producer, epoch: h.epoch }));
    assert_eq!(g.process(h.producer, 200), Some(Presence::Maybe), "seen in scan 2 at 20 s, unseen in scan 3 at 30 s, by the boot clock");
    assert_eq!(now(&stored, h.wall(35.0)).process(h.producer, 200), None);
}

// The scan's record is written last. Until it and everything before it have arrived, the scan
// says nothing about what it did not report.
#[test]
fn a_scan_proves_nothing_until_all_of_it_has_arrived() {
    let mut h = Host::new(1);
    let p = h.process(100, 5, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.at(10.0).scan();
    h.see(p.clone());
    h.at(20.0).scan();
    h.unsee(&p, 1);
    h.at(30.0).heartbeat();
    let stored = deliver(h.records());
    // Alpha may have exited at 11 s. No prefix of the stream makes it certain at 15 s.
    for k in 1..=stored.len() as u64 {
        assert_ne!(at(&stored, h.wall(15.0), k).process(h.producer, 100), Some(Presence::Present), "with the first {k} records");
    }
    assert_eq!(at(&stored, h.wall(10.02), 2).process(h.producer, 100), Some(Presence::Present), "seen, and its scan's record has arrived");
    assert_eq!(at(&stored, h.wall(15.0), 2).process(h.producer, 100), None, "nothing stored by then reaches as far as 15 s");
    assert_eq!(at(&stored, h.wall(15.0), 3).process(h.producer, 100), Some(Presence::Maybe));
    assert_eq!(now(&stored, h.wall(25.0)).process(h.producer, 100), None);
    assert_eq!(now(&stored, h.wall(20.04)).process(h.producer, 100), None, "at the end of the scan that missed it, it is not there");
    assert_eq!(now(&stored, h.wall(20.0)).process(h.producer, 100), Some(Presence::Maybe), "at its start, it may be");
}

#[test]
fn a_sighting_counts_whether_or_not_its_scan_could_list_everything() {
    // The last scan cannot list processes, and it did see gamma, which started at 15 s.
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.at(20.0).scan_with(&[Scope::Processes]);
    h.see(h.process(300, 15, "/usr/bin/gamma", "/system.slice/gamma.service"));
    h.at(25.0).heartbeat();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(19.0)).process(h.producer, 300), Some(Presence::Present), "alive from its start to the moment it was seen");
    assert_eq!(now(&stored, h.wall(22.0)).process(h.producer, 300), Some(Presence::Maybe));

    // Seen by a complete scan, then seen again, changed, by one that is not.
    let mut h = Host::new(1);
    let listener = h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[]);
    let Object::Listener(mut again) = listener.clone() else { unreachable!() };
    again.holders = vec![h.pkey(100, 1)];
    h.at(10.0).scan();
    h.see(listener);
    h.at(20.0).scan_with(&[Scope::Sockets { netns: 1 }]);
    h.see(Object::Listener(again));
    h.at(25.0).heartbeat();
    let stored = deliver(h.records());
    // A client reaches it between the two sightings: the socket was certainly there.
    let mut c = Host::new(2);
    c.at(10.0).scan();
    c.at(15.0);
    c.opened(1, None, "10.77.0.40:40001", "10.77.0.31:7002");
    c.at(20.0).scan();
    let mut records: Vec<Record> = stored.into_iter().map(|s| s.record).collect();
    records.extend(c.records());
    let g = now(&deliver(records), h.wall(18.0));
    assert_eq!(g.edges.len(), 1);
    assert_ne!(g.edges[0].basis, ServerBasis::Address, "the listening socket is known to have been there");
}

#[test]
fn a_start_time_the_kernel_could_not_vouch_for_backdates_nothing_and_an_impossible_one_is_flagged() {
    let mut h = Host::new(1);
    let Object::Process(mut p) = h.process(100, 5, "/usr/bin/alpha", "/system.slice/alpha.service") else { unreachable!() };
    p.start_uncertain = true;
    h.at(10.0).scan();
    h.at(20.0).scan();
    h.see(Object::Process(p));
    // Says it started at 50 s, and was seen at 20 s.
    h.see(h.process(200, 50, "/usr/bin/beta", "/system.slice/beta.service"));
    h.at(30.0).scan();
    h.at(40.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(15.0));
    assert_eq!(g.process(h.producer, 100), Some(Presence::Maybe), "another process may have had this PID in the same tick: only the sighting is certain");
    assert_eq!(now(&stored, h.wall(8.0)).process(h.producer, 100), None, "the scan at 10 s listed every process and did not have it");
    let g = now(&stored, h.wall(25.0));
    assert_eq!((g.process(h.producer, 100), g.process(h.producer, 200)), (Some(Presence::Present), Some(Presence::Present)));
    assert_eq!(g.flags, vec![Flag::ImpossibleStart { producer: h.producer, pid: 200 }]);
}

#[test]
fn a_new_process_with_the_same_pid_proves_the_old_one_had_gone() {
    let mut h = Host::new(1);
    let old = h.process(7, 1, "/usr/bin/zzz", "/system.slice/zzz.service");
    h.at(10.0).scan();
    h.see(old.clone());
    h.at(20.0).scan();
    h.unsee(&old, 1);
    h.see(h.process(7, 15, "/usr/bin/aaa", "/system.slice/aaa.service"));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(17.0));
    assert_eq!(g.workloads.iter().map(|w| w.key.name.as_str()).collect::<Vec<_>>(), vec!["aaa.service"], "the old one was unseen at 20 s, and the new one's start at 15 s is the earlier bound");
    assert_eq!(g.process(h.producer, 7), Some(Presence::Present));
    assert_eq!(now(&stored, h.wall(12.0)).workloads.iter().map(|w| w.key.name.as_str()).collect::<Vec<_>>(), vec!["zzz.service"]);
}

#[test]
fn the_sockets_of_one_namespace_say_nothing_about_another_and_nor_does_an_unseen_from_a_scan_that_could_not_look() {
    let story = |inner_readable: bool| {
        let mut h = Host::new(1);
        let Object::Listener(mut inner) = h.listener(12, "0.0.0.0:7360", &["10.74.1.29:7360"], &[]) else { unreachable!() };
        inner.key.netns = 77;
        h.at(10.0).scan();
        h.see(Object::Listener(inner.clone()));
        let unreadable = if inner_readable { vec![] } else { vec![Scope::Sockets { netns: 77 }] };
        h.at(20.0).scan_with(&unreadable);
        h.at(30.0).scan_with(&unreadable);
        // The agent should not write this from a scan that could not look. If it does, it is not believed.
        h.unsee(&Object::Listener(inner), 1);
        h.at(40.0).scan_with(&unreadable);
        let mut c = Host::new(2);
        c.at(10.0).scan();
        c.at(15.0);
        c.opened(1, None, "10.74.1.10:45101", "10.74.1.29:7360");
        c.at(16.0).closed(1, "10.74.1.10:45101", "10.74.1.29:7360");
        c.at(35.0);
        c.opened(2, None, "10.74.1.10:45102", "10.74.1.29:7360");
        c.at(40.0).scan();
        let mut records = h.records();
        records.extend(c.records());
        let stored = deliver(records);
        let g = |v: f64, lookback: u64| graph(&Evidence { records: &stored, associations: &[] }, T0 + (v * S as f64) as u64, u64::MAX, &Rules { lookback_ns: lookback * S, ..Rules::default() });
        (g(18.0, 5).edges[0].basis, g(38.0, 5).edges[0].basis)
    };
    // An empty holder list is a socket nobody was seen to hold: shown as its holders, none.
    assert_eq!(story(true), (ServerBasis::Listener, ServerBasis::Address), "confirmed by the scan at 20 s, and gone by the one at 30 s");
    assert_eq!(story(false), (ServerBasis::Candidates, ServerBasis::Candidates), "the host's own sockets were scanned and this namespace's were not: it may be there, before and after");
}

#[test]
fn an_unseen_says_which_scan_last_had_the_object_and_that_is_a_sighting() {
    let mut h = Host::new(1);
    let (a, _b) = two_processes(&mut h);
    // The scan at 20 s cannot list every process. It did have alpha, unchanged, so it wrote nothing.
    h.at(20.0).scan_with(&[Scope::Processes]);
    h.at(30.0).scan();
    h.unsee(&a, 2);
    h.at(40.0).scan();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(15.0)).process(h.producer, 100), Some(Presence::Present), "there at 10 s and still there when the scan at 20 s began");
    assert_eq!(now(&stored, h.wall(25.0)).process(h.producer, 100), Some(Presence::Maybe));
    assert_eq!(now(&stored, h.wall(35.0)).process(h.producer, 100), None);
}

#[test]
fn an_unseen_that_names_the_wrong_kind_of_thing_ends_nothing() {
    let mut h = Host::new(1);
    let (a, _b) = two_processes(&mut h);
    h.at(20.0).scan();
    let (scan, id) = (2, a.id(h.producer, h.epoch));
    h.emit(Body::Unseen(Unseen { scan, object: ObjectKind::Container, scope: Scope::Processes, id, last_seen_scan: 1 }));
    h.at(30.0).scan();
    assert_eq!(now(&deliver(h.records()), h.wall(25.0)).process(h.producer, 100), Some(Presence::Present));
}

#[test]
fn a_new_process_seen_with_a_pid_ends_the_old_one_even_when_its_start_cannot_be_relied_on() {
    let mut h = Host::new(1);
    let old = h.process(7, 1, "/usr/bin/zzz", "/system.slice/zzz.service");
    let Object::Process(mut new) = h.process(7, 15, "/usr/bin/aaa", "/system.slice/aaa.service") else { unreachable!() };
    new.start_uncertain = true;
    h.at(10.0).scan();
    h.see(old);
    // A scan that cannot list every process, and so writes no ending, does see the new one.
    h.at(20.0).scan_with(&[Scope::Processes]);
    h.see(Object::Process(new));
    h.at(30.0).heartbeat();
    let stored = deliver(h.records());
    assert_eq!(now(&stored, h.wall(25.0)).workloads.iter().map(|w| w.key.name.as_str()).collect::<Vec<_>>(), vec!["aaa.service"]);
    let between = now(&stored, h.wall(15.0));
    assert_eq!(between.workloads.iter().map(|w| (w.key.name.as_str(), w.members[0].presence)).collect::<Vec<_>>(), vec![("aaa.service", Presence::Maybe), ("zzz.service", Presence::Maybe)], "the PID changed hands somewhere between the two sightings");
}

#[test]
fn a_whole_checkpoint_without_an_object_ends_it_whatever_its_own_scan_could_list() {
    let mut h = Host::new(1);
    two_processes(&mut h);
    // The scan at 15 s finds beta gone and says so. That record is lost.
    h.at(15.0).scan();
    h.lose();
    // The agent no longer has beta in its picture. Its next checkpoint is cut at a scan that
    // could not list processes, and restates alpha as last seen in the scan before.
    h.at(20.0).scan_with(&[Scope::Processes]);
    let id = h.checkpoint_begin();
    let alpha = h.process(100, 1, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.emit(Body::Seen(Seen { scan: 2, restated: true, object: alpha }));
    h.checkpoint_end(id, &[("process", 1)]);
    h.at(30.0).heartbeat();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(25.0));
    assert_eq!(g.process(h.producer, 200), None, "the agent drops a thing from its picture only when a scan that could see did not have it");
    assert_eq!(g.process(h.producer, 100), Some(Presence::Maybe), "alpha was last seen at 15 s, and the checkpoint says no more than that");
    assert_eq!(now(&stored, h.wall(12.0)).process(h.producer, 100), Some(Presence::Present));
}

#[test]
fn the_default_time_to_ask_at_is_found_in_one_pass_over_the_records() {
    // Resolving the epoch start for each scan takes one pass over the shared record stream.
    let mut h = Host::new(1);
    for i in 0..2_000 {
        h.at(i as f64).scan();
        for _ in 0..100 {
            h.heartbeat();
        }
    }
    let stored = deliver(h.records());
    let began = std::time::Instant::now();
    let at = infr_resolve::last_scan(&stored);
    assert_eq!(at, Some(h.wall(1_999.0)));
    assert!(began.elapsed() < std::time::Duration::from_millis(500), "{:?}", began.elapsed());
}

//! Renaming producers and epochs preserves the graph of the recorded events.

use std::collections::HashMap;

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::testkit::graph;

/// The records under other identifiers: each run's ID replaced, and each `Unseen` naming the object by its ID under the new run.
fn relabel(records: &[Record], epochs: &HashMap<Id128, Id128>) -> Vec<Record> {
    let mut ids: HashMap<Id128, Id128> = HashMap::new();
    for r in records {
        if let Body::Seen(seen) = &r.body {
            ids.insert(seen.object.id(r.producer, r.epoch), seen.object.id(r.producer, epochs[&r.epoch]));
        }
    }
    records
        .iter()
        .map(|r| {
            let mut r = Record { epoch: epochs[&r.epoch], ..r.clone() };
            if let Body::Unseen(u) = &mut r.body {
                u.id = ids.get(&u.id).copied().unwrap_or(u.id);
            }
            r
        })
        .collect()
}

/// What the answer says, without anything that names a run.
fn said(g: &Graph) -> Vec<String> {
    let mut lines: Vec<String> = g.edges.iter().map(|e| format!("{:?} -> {:?}: {} known, {} possible, {:?}", e.client, e.server, e.connections, e.possible, e.basis)).collect();
    lines.extend(g.workloads.iter().map(|w| format!("{:?} {:?} {}", w.key, w.certainty, w.members.len())));
    lines.sort();
    lines
}

#[test]
fn a_socket_two_runs_found_open_is_one_connection_whatever_the_runs_are_called() {
    // front's connection to a.service was open before the agent started: no event saw it open.
    // The first run's first scan finds it, the agent restarts, and the next run's first scan
    // finds it again. Whichever run's row the resolver reaches first, it is one connection.
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
    let (front, a) = (h.pkey(100, 1), h.pkey(200, 1));
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a)));
    h.see(h.found(End::Client, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002", None));
    h.at(20.0).scan();
    h.at(25.0).heartbeat();
    h.restart();
    h.at(40.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.see(h.found(End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002", None));
    h.at(50.0).scan();
    let records = h.records();
    let runs: Vec<Id128> = records.iter().map(|r| r.epoch).fold(Vec::new(), |mut v, e| {
        if !v.contains(&e) {
            v.push(e);
        }
        v
    });
    assert_eq!(runs.len(), 2);
    let v = h.wall(45.0);
    let first = graph(&Evidence { records: &deliver(records.clone()), associations: &[] }, v, u64::MAX, &Rules::default());
    let connections: u32 = first.edges.iter().map(|e| e.connections + e.possible).sum();
    assert_eq!(connections, 1, "one socket, one connection: {:?}", first.edges);
    // The same records, the runs named sixteen other ways: their IDs in either order, near and far apart.
    for n in 0..16u128 {
        let names: HashMap<Id128, Id128> = runs.iter().enumerate().map(|(i, e)| (*e, Id128((n * 0x9e37_79b9_7f4a_7c15 + 1) ^ ((i as u128 + 1) << (n % 7 * 17))))).collect();
        let relabelled = relabel(&records, &names);
        let g = graph(&Evidence { records: &deliver(relabelled), associations: &[] }, v, u64::MAX, &Rules::default());
        assert_eq!(said(&g), said(&first), "the runs named {names:?}");
    }
}

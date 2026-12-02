//! The ledger turns scans into records. These tests read its records the way the server will:
//! through the resolver.

use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::snapshot::{Listening, Snapshot};
use infr_agent::v2::stores::StoreScan;
use infr_model::SockAddr;
use infr_model::v2::*;
use infr_resolve::{Evidence, Graph, Presence, Rules, Stored};
use infr_resolve::testkit::graph;

const S: u64 = 1_000_000_000;
const T0: u64 = 1_800_000_000 * S;
const HOST: u64 = 4_026_531_840;

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn process(pid: u32, start_s: u64, unit: &str, netns: u64) -> ProcessState {
    ProcessState {
        key: ProcessKey { boot_id: "boot-a".into(), pid, start_ticks: start_s * 100 },
        start_boot_ns: start_s * S,
        start_uncertain: false,
        exe: format!("/usr/bin/{}", unit.trim_end_matches(".service")),
        comm: unit.trim_end_matches(".service").into(),
        uid: 0,
        cgroup: format!("/system.slice/{unit}"),
        netns,
        host_netns: netns == HOST,
        container_id: None,
        published: vec![],
    }
}

fn listening(netns: u64, inode: u64, port: u16, holder: &ProcessState) -> Listening {
    Listening { netns, inode, bind: sa(&format!("0.0.0.0:{port}")), v6only: None, addresses: vec![sa(&format!("10.77.0.31:{port}"))], holders: vec![holder.key.clone()], holders_complete: true }
}

/// A host being scanned: a ledger, the records it has written, and a clock in seconds since boot.
struct Run {
    ledger: Ledger,
    records: Vec<Record>,
}

impl Run {
    fn new() -> Run {
        Run { ledger: Ledger::new(Id128(1), Id128(7), "boot-a"), records: Vec::new() }
    }

    fn clock(at_s: f64) -> Clock {
        let boot_ns = (at_s * S as f64) as u64;
        Clock { boot_ns, wall_ns: T0 + boot_ns }
    }

    fn snapshot(at_s: f64, processes: &[&ProcessState], listeners: &[&Listening], processes_complete: bool) -> Snapshot {
        let started = (at_s * S as f64) as u64;
        let mut scopes = vec![ScopeResult { scope: Scope::Processes, complete: processes_complete, reason: (!processes_complete).then(|| "test".to_string()) }];
        let mut namespaces: Vec<u64> = processes.iter().map(|p| p.netns).collect();
        namespaces.sort_unstable();
        namespaces.dedup();
        scopes.push(ScopeResult { scope: Scope::OpenFiles, complete: processes_complete, reason: None });
        scopes.extend(namespaces.into_iter().map(|netns| ScopeResult { scope: Scope::Sockets { netns }, complete: true, reason: None }));
        // Each listening socket is held by its holders, and by nobody else.
        let held_sockets = listeners.iter().filter(|l| l.holders.iter().any(|h| processes.iter().any(|p| &p.key == h))).map(|l| l.inode).collect();
        Snapshot { started_boot_ns: started, ended_boot_ns: started + 40_000_000, processes: processes.iter().map(|p| (*p).clone()).collect(), listeners: listeners.iter().map(|l| (*l).clone()).collect(), established: Vec::new(), table_read_at: Default::default(), held_sockets, scopes }
    }

    /// One scan at `at_s` that finds these processes and sockets, and no container store.
    fn scan(&mut self, at_s: f64, processes: &[&ProcessState], listeners: &[&Listening]) -> Vec<Record> {
        self.scan_with(Self::snapshot(at_s, processes, listeners, true), &StoreScan::default())
    }

    fn scan_with(&mut self, snapshot: Snapshot, stores: &StoreScan) -> Vec<Record> {
        let at = Clock { boot_ns: snapshot.ended_boot_ns, wall_ns: T0 + snapshot.ended_boot_ns };
        let units = (Vec::new(), ScopeResult { scope: Scope::SocketUnits, complete: true, reason: None });
        let written = self.ledger.scan(&snapshot, stores, &units, at);
        self.records.extend(written.clone());
        written
    }

    fn graph_of(records: &[Record], at_s: f64) -> Graph {
        let stored: Vec<Stored> = records.iter().cloned().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect();
        graph(&Evidence { records: &stored, associations: &[] }, T0 + (at_s * S as f64) as u64, u64::MAX, &Rules::default())
    }

    fn graph(&self, at_s: f64) -> Graph {
        Self::graph_of(&self.records, at_s)
    }
}

fn seen_pids(records: &[Record]) -> Vec<u32> {
    records.iter().filter_map(|r| if let Body::Seen(Seen { object: Object::Process(p), .. }) = &r.body { Some(p.key.pid) } else { None }).collect()
}

#[test]
fn an_unchanged_process_is_stated_once_and_is_there_through_every_scan() {
    let mut run = Run::new();
    let web = process(700, 1, "web.service", HOST);
    for at in [10.0, 15.0, 20.0, 25.0] {
        run.scan(at, &[&web], &[]);
    }
    assert_eq!(seen_pids(&run.records), vec![700], "four scans, one statement");
    assert_eq!(run.graph(22.0).process(Id128(1), 700), Some(Presence::Present));
    // Sequence numbers count from zero with none missing, and each scan's record closes its scan.
    assert_eq!(run.records.iter().map(|r| r.seq).collect::<Vec<_>>(), (0..run.records.len() as u64).collect::<Vec<_>>());
    let scans: Vec<(u64, u64, u64)> = run.records.iter().filter_map(|r| if let Body::Scan(s) = &r.body { Some((s.id, s.first_seq, r.seq)) } else { None }).collect();
    assert_eq!(scans, vec![(1, 0, 1), (2, 2, 2), (3, 3, 3), (4, 4, 4)], "(scan, its first record, its own record)");
    assert!(run.records.iter().all(|r| r.producer == Id128(1) && r.epoch == Id128(7) && r.boot_id == "boot-a" && r.wall_ns == T0 + r.boot_ns));
}

#[test]
fn a_change_is_stated_again_and_an_ending_only_by_a_scan_that_could_list_everything() {
    let mut run = Run::new();
    let (web, db) = (process(700, 1, "web.service", HOST), process(800, 1, "db.service", HOST));
    let moved = ProcessState { cgroup: "/system.slice/web-canary.service".into(), ..web.clone() };
    run.scan(10.0, &[&web, &db], &[]);
    // The next scan cannot list every process, and does not have the database.
    let cut = run.scan_with(Run::snapshot(20.0, &[&moved], &[], false), &StoreScan::default());
    assert_eq!(seen_pids(&cut), vec![700], "what changed is stated");
    assert!(!cut.iter().any(|r| matches!(r.body, Body::Unseen(_))), "and nothing is called gone");
    let whole = run.scan(30.0, &[&moved], &[]);
    let gone: Vec<(ObjectKind, Scope, u64)> = whole.iter().filter_map(|r| if let Body::Unseen(u) = &r.body { Some((u.object, u.scope.clone(), u.last_seen_scan)) } else { None }).collect();
    assert_eq!(gone, vec![(ObjectKind::Process, Scope::Processes, 1)]);
    run.scan(40.0, &[&moved], &[]);

    assert_eq!(run.graph(25.0).process(Id128(1), 800), Some(Presence::Maybe));
    assert_eq!(run.graph(35.0).process(Id128(1), 800), None);
    assert_eq!(run.graph(35.0).workloads.iter().map(|w| w.key.name.as_str()).collect::<Vec<_>>(), vec!["web-canary.service"]);
    assert_eq!(run.graph(10.04).workloads.iter().map(|w| w.key.name.as_str()).collect::<Vec<_>>(), vec!["db.service", "web.service"]);
}

#[test]
fn a_listening_socket_keeps_the_scan_that_first_saw_it_and_a_later_socket_with_its_number_is_another() {
    let mut run = Run::new();
    let web = process(700, 1, "web.service", HOST);
    let socket = listening(HOST, 5001, 80, &web);
    let first_scans = |records: &[Record]| records.iter().filter_map(|r| if let Body::Seen(Seen { object: Object::Listener(l), .. }) = &r.body { Some(l.key.first_scan) } else { None }).collect::<Vec<_>>();
    assert_eq!(first_scans(&run.scan(10.0, &[&web], &[&socket])), vec![1]);
    assert_eq!(first_scans(&run.scan(20.0, &[&web], &[&socket])), Vec::<u64>::new(), "unchanged: not stated again");
    // Its holders change: the same socket, stated again under the same key.
    let shared = Listening { holders: vec![web.key.clone(), ProcessKey { pid: 701, ..web.key.clone() }], ..socket.clone() };
    assert_eq!(first_scans(&run.scan(30.0, &[&web], &[&shared])), vec![1]);
    run.scan(40.0, &[&web], &[]);
    assert_eq!(first_scans(&run.scan(50.0, &[&web], &[&socket])), vec![5], "the number was free and was used again");
}

#[test]
fn a_socket_in_a_namespace_nobody_is_left_in_is_gone_only_when_no_process_anywhere_holds_it() {
    let (web, pod) = (process(700, 1, "web.service", HOST), process(900, 1, "pod.service", 77));
    let inner = listening(77, 6001, 8080, &pod);
    let gone = |records: &[Record]| {
        let mut gone: Vec<(ObjectKind, Scope)> = records.iter().filter_map(|r| if let Body::Unseen(u) = &r.body { Some((u.object, u.scope.clone())) } else { None }).collect();
        gone.sort();
        gone
    };

    // The pod's process exits and nothing else has the socket.
    let mut run = Run::new();
    run.scan(10.0, &[&web, &pod], &[&inner]);
    let after = run.scan(20.0, &[&web], &[]);
    assert_eq!(gone(&after), vec![(ObjectKind::Process, Scope::Processes), (ObjectKind::Listener, Scope::OpenFiles)]);
    let Some(Body::Scan(scan)) = after.last().map(|r| &r.body) else { panic!("a scan's record is its last") };
    assert!(!scan.scopes.iter().any(|s| s.scope == Scope::Sockets { netns: 77 }), "the scan does not vouch for a namespace it could not read");
    assert_eq!(run.graph(25.0).edges.len(), 0);

    // The pod's process exits, and a process on the host was handed the socket and still holds it.
    let mut run = Run::new();
    run.scan(10.0, &[&web, &pod], &[&inner]);
    let mut snapshot = Run::snapshot(20.0, &[&web], &[], true);
    snapshot.held_sockets.insert(6001);
    let after = run.scan_with(snapshot, &StoreScan::default());
    assert_eq!(gone(&after), vec![(ObjectKind::Process, Scope::Processes)], "the socket is still open somewhere");

    // The same, when not every process's files could be read: nobody can say it has no holder.
    let mut run = Run::new();
    run.scan(10.0, &[&web, &pod], &[&inner]);
    let mut snapshot = Run::snapshot(20.0, &[&web], &[], true);
    snapshot.scopes.iter_mut().filter(|s| s.scope == Scope::OpenFiles).for_each(|s| s.complete = false);
    assert_eq!(gone(&run.scan_with(snapshot, &StoreScan::default())), vec![(ObjectKind::Process, Scope::Processes)]);
}

#[test]
fn a_socket_number_used_again_for_another_address_is_another_socket() {
    let mut run = Run::new();
    let web = process(700, 1, "web.service", HOST);
    run.scan(10.0, &[&web], &[&listening(HOST, 5001, 80, &web)]);
    // No scan in between saw the number free.
    let after = run.scan(20.0, &[&web], &[&listening(HOST, 5001, 443, &web)]);
    let stated: Vec<(u16, u64)> = after.iter().filter_map(|r| if let Body::Seen(Seen { object: Object::Listener(l), .. }) = &r.body { Some((l.bind.port, l.key.first_scan)) } else { None }).collect();
    assert_eq!(stated, vec![(443, 2)]);
    assert_eq!(after.iter().filter(|r| matches!(&r.body, Body::Unseen(u) if u.object == ObjectKind::Listener && u.last_seen_scan == 1)).count(), 1, "the socket on port 80 is reported gone");
    // And it stays the socket of scan 2 afterwards.
    let later = run.scan(30.0, &[&web], &[&listening(HOST, 5001, 443, &web)]);
    assert!(!later.iter().any(|r| matches!(r.body, Body::Seen(_) | Body::Unseen(_))));
}

#[test]
fn a_checkpoint_does_not_claim_to_have_seen_what_its_scan_could_not_look_for() {
    let mut run = Run::new();
    let (web, db) = (process(700, 1, "web.service", HOST), process(800, 1, "db.service", HOST));
    run.scan(10.0, &[&web, &db], &[]);
    // The database exits at 11 s. The scan at 20 s runs out of budget before it gets that far.
    run.scan_with(Run::snapshot(20.0, &[&web], &[], false), &StoreScan::default());
    let checkpoint = run.ledger.checkpoint(Run::clock(21.0), usize::MAX);
    let mut restated: Vec<(u32, u64)> = checkpoint.iter().filter_map(|r| if let Body::Seen(Seen { scan, object: Object::Process(p), .. }) = &r.body { Some((p.key.pid, *scan)) } else { None }).collect();
    restated.sort();
    assert_eq!(restated, vec![(700, 2), (800, 1)], "each row names the last scan that had the process");
    run.records.extend(checkpoint);
    run.records.push(run.ledger.heartbeat(Run::clock(22.0)));
    assert_eq!(run.graph(15.0).process(Id128(1), 800), Some(Presence::Maybe), "last seen at 10 s. The checkpoint is the agent's memory, not a sighting");
    assert_eq!(run.graph(15.0).process(Id128(1), 700), Some(Presence::Present));
}

#[test]
fn a_checkpoint_is_whole_to_the_resolver_and_settles_what_a_lost_record_hid() {
    let mut run = Run::new();
    let (web, db) = (process(700, 1, "web.service", HOST), process(800, 1, "db.service", HOST));
    run.scan(10.0, &[&web, &db], &[&listening(HOST, 5001, 80, &web)]);
    run.scan(20.0, &[&web], &[&listening(HOST, 5001, 80, &web)]);
    let checkpoint = run.ledger.checkpoint(Run::clock(21.0), usize::MAX);
    run.records.extend(checkpoint.clone());
    run.scan(30.0, &[&web], &[&listening(HOST, 5001, 80, &web)]);
    run.records.push(run.ledger.heartbeat(Run::clock(31.0)));

    let Some(Body::CheckpointEnd(end)) = checkpoint.last().map(|r| &r.body) else { panic!("a checkpoint ends with its counts") };
    assert_eq!((end.counts.get("process"), end.counts.get("listener"), end.truncated), (Some(&1), Some(&1), false));
    assert!(matches!(run.records.last().map(|r| &r.body), Some(Body::Heartbeat(Heartbeat { last_complete_scan: Some(3) }))));

    // The record that said the database was gone never arrives.
    let lost = run.records.iter().position(|r| matches!(&r.body, Body::Unseen(_))).unwrap();
    let mut delivered = run.records.clone();
    delivered.remove(lost);
    assert_eq!(Run::graph_of(&delivered, 15.0).process(Id128(1), 800), Some(Presence::Maybe), "last seen at 10 s, and the record after that is missing");
    assert_eq!(Run::graph_of(&delivered, 25.0).process(Id128(1), 800), None, "the checkpoint does not have it");
    assert_eq!(Run::graph_of(&delivered, 25.0).process(Id128(1), 700), Some(Presence::Present));

    // Above the size limit a checkpoint says it was cut short, and then it settles nothing.
    let mut run = Run::new();
    run.scan(10.0, &[&web, &db], &[]);
    let cut = run.ledger.checkpoint(Run::clock(11.0), 1);
    assert!(matches!(cut.last().map(|r| &r.body), Some(Body::CheckpointEnd(CheckpointEnd { truncated: true, .. }))));
}

#[test]
fn a_store_that_is_gone_takes_its_containers_with_it_and_a_stop_is_the_last_word() {
    let mut run = Run::new();
    let web = process(700, 1, "web.service", HOST);
    let store = "/var/lib/docker/containers".to_string();
    let container = ContainerState { key: ContainerKey { runtime: Runtime::Docker, store: store.clone(), id: "a".repeat(64) }, name: Some("cache".into()), pod: None, container_name: None, compose: None };
    let there = StoreScan { containers: vec![container], pods: vec![], scopes: vec![ScopeResult { scope: Scope::Containers { store: store.clone() }, complete: true, reason: None }], absent: vec![] };
    run.scan_with(Run::snapshot(10.0, &[&web], &[], true), &there);
    // Docker is removed from the host.
    let after = run.scan_with(Run::snapshot(20.0, &[&web], &[], true), &StoreScan { absent: vec![store.clone()], ..StoreScan::default() });
    assert!(after.iter().any(|r| matches!(&r.body, Body::Unseen(u) if u.object == ObjectKind::Container && u.scope == Scope::Containers { store: store.clone() })));
    let stop = run.ledger.stopped(Run::clock(21.0));
    assert!(matches!(stop.body, Body::Stopped));
    assert_eq!(stop.seq, run.records.len() as u64, "the next sequence number");
}

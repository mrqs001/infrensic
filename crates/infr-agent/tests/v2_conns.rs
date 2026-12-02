//! Connections in the ledger: kernel events, the sockets each scan finds established, and what
//! the two together say. Read back through the resolver.

use infr_agent::v2::conns::{KernelConn, Kind};
use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::snapshot::{Established, Listening, Snapshot};
use infr_agent::v2::stores::StoreScan;
use infr_model::SockAddr;
use infr_model::v2::*;
use infr_resolve::{Evidence, Graph, Party, Rules, ServerBasis, Stored};
use infr_resolve::testkit::graph;

const S: u64 = 1_000_000_000;
const T0: u64 = 1_800_000_000 * S;
const HOST: u64 = 4_026_531_840;

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn clock(at_s: f64) -> Clock {
    let boot_ns = (at_s * S as f64) as u64;
    Clock { boot_ns, wall_ns: T0 + boot_ns }
}

fn process(pid: u32, unit: &str) -> ProcessState {
    ProcessState {
        key: ProcessKey { boot_id: "boot-a".into(), pid, start_ticks: 100 },
        start_boot_ns: S,
        start_uncertain: false,
        exe: format!("/usr/bin/{}", unit.trim_end_matches(".service")),
        comm: unit.trim_end_matches(".service").into(),
        uid: 0,
        cgroup: format!("/system.slice/{unit}"),
        netns: HOST,
        host_netns: true,
        container_id: None,
        published: vec![],
    }
}

const FRONT: &str = "10.77.0.31:40001";
const BACK: &str = "10.77.0.31:7002";

/// front.service and back.service on one host, back listening on port 7002.
struct Run {
    ledger: Ledger,
    records: Vec<Record>,
    front: ProcessState,
    back: ProcessState,
}

impl Run {
    fn new(max_open: usize) -> Run {
        Run { ledger: Ledger::with_capacity(Id128(1), Id128(7), "boot-a", max_open), records: Vec::new(), front: process(100, "front.service"), back: process(200, "back.service") }
    }

    fn event(&mut self, at_s: f64, sock: u64, kind: Kind, by: Option<&ProcessState>, local: &str, peer: &str) -> Vec<Record> {
        let written = self.ledger.conn(KernelConn { sock, kind, process: by.map(|p| p.key.clone()), netns: HOST, local: sa(local), peer: sa(peer), requested: None, backend: None }, clock(at_s));
        self.records.extend(written.clone());
        written
    }

    /// A scan at `at_s` that finds both processes, back's listening socket, and these established sockets.
    fn scan(&mut self, at_s: f64, established: &[(&str, &str, Option<&ProcessState>)], sockets_complete: bool) -> Vec<Record> {
        let started = (at_s * S as f64) as u64;
        let listening = Listening { netns: HOST, inode: 5001, bind: sa("0.0.0.0:7002"), v6only: None, addresses: vec![sa(BACK)], holders: vec![self.back.key.clone()], holders_complete: true };
        let snapshot = Snapshot {
            started_boot_ns: started,
            ended_boot_ns: started + 40_000_000,
            processes: vec![self.front.clone(), self.back.clone()],
            listeners: vec![listening],
            established: established.iter().enumerate().map(|(n, (local, peer, holder))| Established { netns: HOST, state: "established", inode: 9_000 + n as u64, local: sa(local), peer: sa(peer), holders: holder.iter().map(|p| p.key.clone()).collect() }).collect(),
            table_read_at: Default::default(),
            held_sockets: [5001].into(),
            scopes: vec![
                ScopeResult { scope: Scope::Processes, complete: true, reason: None },
                ScopeResult { scope: Scope::OpenFiles, complete: true, reason: None },
                ScopeResult { scope: Scope::Sockets { netns: HOST }, complete: sockets_complete, reason: None },
            ],
        };
        let units = (Vec::new(), ScopeResult { scope: Scope::SocketUnits, complete: true, reason: None });
        let at = Clock { boot_ns: snapshot.ended_boot_ns, wall_ns: T0 + snapshot.ended_boot_ns };
        let written = self.ledger.scan(&snapshot, &StoreScan::default(), &units, at);
        self.records.extend(written.clone());
        written
    }

    fn graph(&self, at_s: f64, lookback_s: u64) -> Graph {
        let stored: Vec<Stored> = self.records.iter().cloned().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect();
        graph(&Evidence { records: &stored, associations: &[] }, T0 + (at_s * S as f64) as u64, u64::MAX, &Rules { lookback_ns: lookback_s * S, ..Rules::default() })
    }
}

fn unit(name: &str) -> Party {
    Party::Workload(infr_resolve::WorkloadKey { authority: format!("host:{}", Id128(1)), kind: infr_resolve::WorkloadKind::Unit, namespace: "-".into(), name: name.into() })
}

fn edges(g: &Graph) -> Vec<(Party, Party, u32, u32, ServerBasis)> {
    g.edges.iter().map(|e| (e.client.clone(), e.server.clone(), e.connections, e.possible, e.basis)).collect()
}

fn conn_events(records: &[Record]) -> Vec<(ConnEventKind, u64)> {
    records.iter().filter_map(|r| if let Body::Conn(c) = &r.body { Some((c.event, c.occurrence)) } else { None }).collect()
}

#[test]
fn an_open_its_accept_and_their_closes_are_one_connection_between_the_two_processes() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let (front, back) = (run.front.clone(), run.back.clone());
    let opened = run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    run.event(12.0, 0xbbb, Kind::Accepted, Some(&back), BACK, FRONT);
    assert_eq!(opened[0].boot_ns, 12 * S, "a record carries the time the kernel reported, not the time it was read");
    let closed = run.event(13.0, 0xaaa, Kind::Closed, None, FRONT, BACK);
    run.event(13.0, 0xbbb, Kind::Closed, None, BACK, FRONT);
    run.scan(20.0, &[], true);
    assert_eq!(conn_events(&opened)[0].1, conn_events(&closed)[0].1, "the close names the connection its open did");
    assert_eq!(edges(&run.graph(12.5, 1)), vec![(unit("front.service"), unit("back.service"), 1, 0, ServerBasis::Accepted)]);
    assert_eq!(edges(&run.graph(15.0, 1)), vec![]);

    // The kernel uses a socket's address again for another socket. It is another connection.
    let again = run.event(21.0, 0xaaa, Kind::Opened, Some(&front), "10.77.0.31:40002", BACK);
    assert_ne!(conn_events(&again)[0].1, conn_events(&opened)[0].1);
    // An attempt that failed is written as that, and is no connection.
    let failed = run.event(22.0, 0xccc, Kind::Failed, Some(&front), "10.77.0.31:40003", "10.77.0.31:7099");
    assert_eq!(conn_events(&failed).iter().map(|e| e.0).collect::<Vec<_>>(), vec![ConnEventKind::Failed]);
    // An event that could not name its process names none.
    run.event(23.0, 0xddd, Kind::Opened, None, "10.77.0.31:40004", BACK);
    run.scan(30.0, &[("10.77.0.31:40002", BACK, Some(&front)), ("10.77.0.31:40004", BACK, None)], true);
    let g = run.graph(25.0, 3);
    assert_eq!(edges(&g), vec![(unit("front.service"), unit("back.service"), 1, 0, ServerBasis::Listener), (Party::UnknownProcess, unit("back.service"), 1, 0, ServerBasis::Listener)]);
}

#[test]
fn a_connection_open_before_the_agent_started_is_a_row_stated_once_and_both_ends_are_one_connection() {
    let mut run = Run::new(100);
    let (front, back) = (run.front.clone(), run.back.clone());
    // Each end is a socket of its own. The server's local port is one this host listens on.
    let both = [(FRONT, BACK, Some(&front)), (BACK, FRONT, Some(&back))];
    let first = run.scan(10.0, &both, true);
    let rows: Vec<(End, u16)> = first.iter().filter_map(|r| if let Body::Seen(Seen { object: Object::Conn(c), .. }) = &r.body { Some((c.end, c.key.local.port)) } else { None }).collect();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&(End::Server, 7002)) && rows.contains(&(End::Unknown, 40001)), "{rows:?}");
    let second = run.scan(20.0, &both, true);
    assert!(!second.iter().any(|r| matches!(r.body, Body::Seen(_))), "unchanged, so not stated again");
    assert_eq!(edges(&run.graph(15.0, 60)), vec![(unit("front.service"), unit("back.service"), 1, 0, ServerBasis::HeldAtDiscovery)]);
    // The client closes. The agent sees the close of a socket it never saw open.
    let closed = run.event(25.0, 0xaaa, Kind::Closed, None, FRONT, BACK);
    assert_eq!(conn_events(&closed).len(), 1);
    run.scan(30.0, &[], true);
    assert_eq!(run.graph(24.5, 1).edges.len(), 1);
    assert_eq!(run.graph(35.0, 1).edges.len(), 0);
}

#[test]
fn a_connection_the_agent_saw_open_is_not_written_again_when_a_scan_finds_it() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    let found = run.scan(20.0, &[(FRONT, BACK, Some(&front))], true);
    assert!(!found.iter().any(|r| matches!(&r.body, Body::Seen(Seen { object: Object::Conn(_), .. }))));
    run.scan(30.0, &[(FRONT, BACK, Some(&front))], true);
    assert_eq!(edges(&run.graph(25.0, 1)), vec![(unit("front.service"), unit("back.service"), 1, 0, ServerBasis::Listener)], "one connection, known open because the scans keep finding it");
}

#[test]
fn a_close_nobody_reported_is_found_by_the_next_scan_that_covers_the_namespace() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    run.scan(20.0, &[(FRONT, BACK, Some(&front))], true);
    // The connection closes at 21 s and the event is lost. A scan that cannot read the
    // namespace's sockets says nothing.
    let blind = run.scan(30.0, &[], false);
    assert_eq!(conn_events(&blind), vec![]);
    let seeing = run.scan(40.0, &[], true);
    let vanished: Vec<Vanished> = seeing.iter().filter_map(|r| if let Body::Conn(c) = &r.body { c.vanished } else { None }).collect();
    assert_eq!(vanished, vec![Vanished { last_seen_scan: 2, scan: 4 }]);
    assert_eq!(conn_events(&run.scan(50.0, &[], true)), vec![], "said once");
    assert_eq!(run.graph(35.0, 1).edges.iter().map(|e| (e.connections, e.possible)).collect::<Vec<_>>(), vec![(0, 1)], "last seen at 20 s, gone by 40 s");
    assert_eq!(run.graph(45.0, 1).edges.len(), 0);

    // A connection that opened after the scan began is not missing from it.
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    run.event(20.02, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    assert_eq!(conn_events(&run.scan(20.0, &[], true)), vec![]);
}

#[test]
fn the_same_addresses_opened_again_after_a_missed_close_are_two_connections() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    run.event(30.0, 0xbbb, Kind::Opened, Some(&front), FRONT, BACK);
    run.scan(40.0, &[(FRONT, BACK, Some(&front))], true);
    run.scan(50.0, &[(FRONT, BACK, Some(&front))], true);
    assert_eq!(run.graph(45.0, 60).edges[0].connections, 2);
    assert_eq!(run.graph(45.0, 1).edges[0].connections, 1, "the first ended when its addresses were used again");
    assert_eq!(run.ledger.open_connections(), 1);
}

#[test]
fn a_checkpoint_restates_open_connections_with_their_identity_and_a_full_table_says_it_forgot() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    let opened = run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    run.scan(20.0, &[(FRONT, BACK, Some(&front))], true);
    let checkpoint = run.ledger.checkpoint(clock(21.0), usize::MAX);
    let restated: Vec<Option<u64>> = checkpoint.iter().filter_map(|r| if let Body::Seen(Seen { restated: true, object: Object::Conn(c), .. }) = &r.body { Some(c.occurrence) } else { None }).collect();
    assert_eq!(restated, vec![Some(conn_events(&opened)[0].1)]);
    assert!(matches!(checkpoint.last().map(|r| &r.body), Some(Body::CheckpointEnd(end)) if end.counts.get("conn") == Some(&1) && !end.truncated));
    run.records.extend(checkpoint);
    run.scan(30.0, &[(FRONT, BACK, Some(&front))], true);
    assert_eq!(run.graph(25.0, 1).edges.iter().map(|e| e.connections).collect::<Vec<_>>(), vec![1]);

    // Room for two. The third pushes the oldest out, and the agent no longer knows whether that one is open.
    let mut run = Run::new(2);
    run.scan(10.0, &[], true);
    for (n, sock) in [0xa1u64, 0xa2, 0xa3].into_iter().enumerate() {
        run.event(12.0 + n as f64, sock, Kind::Opened, Some(&front), &format!("10.77.0.31:4000{n}"), BACK);
    }
    assert_eq!((run.ledger.open_connections(), run.ledger.forgotten_connections()), (2, 1));
    let checkpoint = run.ledger.checkpoint(clock(15.0), usize::MAX);
    assert!(matches!(checkpoint.last().map(|r| &r.body), Some(Body::CheckpointEnd(end)) if end.truncated), "an inventory with a connection missing from it proves nothing about what it leaves out");
    // The next scan finds all three. The one that was forgotten is a row now, and the inventory is whole again.
    run.scan(20.0, &[("10.77.0.31:40000", BACK, None), ("10.77.0.31:40001", BACK, None), ("10.77.0.31:40002", BACK, None)], true);
    let checkpoint = run.ledger.checkpoint(clock(21.0), usize::MAX);
    assert!(matches!(checkpoint.last().map(|r| &r.body), Some(Body::CheckpointEnd(end)) if !end.truncated && end.counts.get("conn") == Some(&3)));
}

#[test]
fn what_the_tracker_said_at_start_goes_on_the_first_scans_rows_and_on_no_others() {
    let mut run = Run::new(100);
    let front = run.front.clone();
    let service = "10.96.0.10:80";
    run.ledger.startup_translations(vec![(sa(FRONT), sa(service), sa(BACK)), (sa("10.77.0.31:40009"), sa(service), sa(BACK))]);
    let first = run.scan(10.0, &[(FRONT, service, Some(&front))], true);
    let later = run.scan(20.0, &[(FRONT, service, Some(&front)), ("10.77.0.31:40009", service, Some(&front))], true);
    let translations = |records: &[Record]| records.iter().filter_map(|r| if let Body::Seen(Seen { object: Object::Conn(c), .. }) = &r.body { Some((c.key.local.port, c.translation)) } else { None }).collect::<Vec<_>>();
    assert_eq!(translations(&first), vec![(40001, Some(Translation { backend: sa(BACK), source: TranslationSource::StartupDump }))]);
    assert_eq!(translations(&later), vec![(40009, None)], "found by a later scan: it may have opened since, to anywhere");
    run.scan(30.0, &[(FRONT, service, Some(&front))], true);
    assert_eq!(edges(&run.graph(15.0, 60))[0].1, unit("back.service"));
}

#[test]
fn a_connection_that_closed_after_the_scan_read_the_table_does_not_come_back_as_a_row() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    run.event(18.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    // The scan reads the socket table at 20 s and finds the connection. Before the scan's
    // records are made, the kernel reports its close, at 20.01 s.
    let closed = run.event(20.01, 0xaaa, Kind::Closed, None, FRONT, BACK);
    assert_eq!(conn_events(&closed).len(), 1);
    let after = run.scan(20.0, &[(FRONT, BACK, Some(&front))], true);
    assert!(!after.iter().any(|r| matches!(&r.body, Body::Seen(Seen { object: Object::Conn(_), .. }))), "it was open when the table was read and it is known to have closed since");
    run.scan(30.0, &[], true);
    assert_eq!(run.graph(25.0, 2).edges.len(), 0);
    assert_eq!(run.graph(19.0, 2).edges.iter().map(|e| e.connections).collect::<Vec<_>>(), vec![1]);
}

#[test]
fn a_process_an_event_names_is_described_at_once_and_not_at_the_next_scan() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    // A process that starts, connects and exits between two scans.
    let brief = ProcessState { key: ProcessKey { boot_id: "boot-a".into(), pid: 900, start_ticks: 1_250 }, start_boot_ns: 12_500_000_000, ..process(900, "job.service") };
    assert!(!run.ledger.knows_process(&brief.key));
    let seen = run.ledger.see_process(brief.clone(), clock(12.6)).expect("stated the first time");
    assert!(matches!(&seen.body, Body::Seen(Seen { scan: 0, restated: false, .. })), "seen between scans: no scan's number");
    run.records.push(seen);
    assert!(run.ledger.knows_process(&brief.key) && run.ledger.see_process(brief.clone(), clock(12.7)).is_none());
    run.event(12.6, 0xaaa, Kind::Opened, Some(&brief), FRONT, BACK);
    run.event(12.9, 0xaaa, Kind::Closed, None, FRONT, BACK);
    let after = run.scan(20.0, &[], true);
    assert!(after.iter().any(|r| matches!(&r.body, Body::Unseen(u) if u.object == ObjectKind::Process)), "and the next scan, which does not have it, says so");
    assert_eq!(edges(&run.graph(13.0, 2)), vec![(unit("job.service"), unit("back.service"), 1, 0, ServerBasis::Listener)]);
    // An identity for a connection stays a number that every reader of JSON can hold.
    assert!(run.records.iter().filter_map(|r| if let Body::Conn(c) = &r.body { Some(c.occurrence) } else { None }).all(|o| o < 1 << 53));
}

#[test]
fn a_row_in_a_namespace_nobody_is_left_in_is_gone_when_nobody_holds_its_socket() {
    // A pod is replaced while the agent runs. Its connections were open before the agent
    // started, so they are rows, and no close was seen for them.
    let pod_netns = 77u64;
    let story = |still_held: bool| {
        let mut run = Run::new(100);
        let pod = ProcessState { netns: pod_netns, host_netns: false, ..process(900, "pod.service") };
        let scan = |run: &mut Run, at_s: f64, pod_alive: bool, held: bool| {
            let started = (at_s * S as f64) as u64;
            let mut scopes = vec![ScopeResult { scope: Scope::Processes, complete: true, reason: None }, ScopeResult { scope: Scope::OpenFiles, complete: true, reason: None }, ScopeResult { scope: Scope::Sockets { netns: HOST }, complete: true, reason: None }];
            let mut processes = vec![run.front.clone()];
            let mut established = Vec::new();
            if pod_alive {
                scopes.push(ScopeResult { scope: Scope::Sockets { netns: pod_netns }, complete: true, reason: None });
                processes.push(pod.clone());
                established.push(Established { netns: pod_netns, state: "established", inode: 9_100, local: sa("10.74.1.70:47101"), peer: sa("10.75.3.60:7342"), holders: vec![pod.key.clone()] });
            }
            let snapshot = Snapshot { started_boot_ns: started, ended_boot_ns: started + 40_000_000, processes, listeners: vec![], established, table_read_at: Default::default(), held_sockets: if held { [9_100].into() } else { Default::default() }, scopes };
            let units = (Vec::new(), ScopeResult { scope: Scope::SocketUnits, complete: true, reason: None });
            let written = run.ledger.scan(&snapshot, &StoreScan::default(), &units, Clock { boot_ns: snapshot.ended_boot_ns, wall_ns: T0 + snapshot.ended_boot_ns });
            run.records.extend(written.clone());
            written
        };
        scan(&mut run, 10.0, true, true);
        scan(&mut run, 20.0, true, true);
        // The pod's last process exits. Its namespace can no longer be read.
        let after = scan(&mut run, 30.0, false, still_held);
        let gone: Vec<(ObjectKind, Scope)> = after.iter().filter_map(|r| if let Body::Unseen(u) = &r.body { Some((u.object, u.scope.clone())) } else { None }).filter(|(kind, _)| *kind == ObjectKind::Conn).collect();
        scan(&mut run, 40.0, false, still_held);
        (gone, run.graph(38.0, 2).edges.len())
    };
    assert_eq!(story(false), (vec![(ObjectKind::Conn, Scope::OpenFiles)], 0), "every process's files were read and none has the socket");
    assert_eq!(story(true).0, vec![], "a process somewhere else still holds it");
}

#[test]
fn two_runs_number_their_connections_alike_and_the_reader_keeps_them_apart() {
    // Each run counts its connections from one. The epoch on every record tells them apart.
    let front = process(100, "front.service");
    let mut records = Vec::new();
    for (epoch, at_s, port) in [(Id128(0x1), 10.0, 40001u16), (Id128(0x10_0001), 100.0, 40002)] {
        let mut run = Run::new(100);
        run.ledger = Ledger::with_capacity(Id128(1), epoch, "boot-a", 100);
        run.scan(at_s, &[], true);
        let opened = run.event(at_s + 2.0, 0xaaa, Kind::Opened, Some(&front), &format!("10.77.0.31:{port}"), BACK);
        assert_eq!(conn_events(&opened), vec![(ConnEventKind::Opened, 1)]);
        run.scan(at_s + 10.0, &[(&format!("10.77.0.31:{port}"), BACK, Some(&front))], true);
        run.scan(at_s + 20.0, &[(&format!("10.77.0.31:{port}"), BACK, Some(&front))], true);
        records.extend(run.records);
    }
    let stored: Vec<Stored> = records.into_iter().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect();
    let g = graph(&Evidence { records: &stored, associations: &[] }, T0 + 115 * S, u64::MAX, &Rules::default());
    assert_eq!(g.edges.iter().map(|e| e.connections).sum::<u32>(), 2, "two connections on two pairs of addresses, one in each run");
}

#[test]
fn a_close_on_a_socket_address_whose_open_was_another_connection_is_not_that_connections_close() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    let a = run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    // A's close is missed. The kernel gives its socket address to a new socket, whose open is
    // missed too, and whose close arrives.
    let b = run.event(15.0, 0xaaa, Kind::Closed, None, "10.77.0.31:40777", BACK);
    assert_ne!(conn_events(&b)[0].1, conn_events(&a)[0].1, "other addresses: another connection");
    assert_eq!(run.ledger.open_connections(), 0, "and the first is no longer believed open");
}

#[test]
fn a_connection_the_table_forgot_keeps_inventories_cut_short_until_a_scan_has_read_its_namespace() {
    let mut run = Run::new(1);
    let front = run.front.clone();
    run.scan(10.0, &[], true);
    run.event(12.0, 0xa1, Kind::Opened, Some(&front), FRONT, BACK);
    run.event(13.0, 0xa2, Kind::Opened, Some(&front), "10.77.0.31:40002", BACK);
    assert_eq!(run.ledger.forgotten_connections(), 1);
    // The next scan cannot read the namespace. The forgotten connection has not been looked for.
    run.scan(20.0, &[], false);
    let cut = |run: &mut Run, at_s: f64| matches!(run.ledger.checkpoint(clock(at_s), usize::MAX).last().map(|r| &r.body), Some(Body::CheckpointEnd(end)) if end.truncated);
    assert!(cut(&mut run, 21.0), "an inventory without it would end it");
    run.scan(30.0, &[(FRONT, BACK, Some(&front)), ("10.77.0.31:40002", BACK, Some(&front))], true);
    assert!(!cut(&mut run, 31.0), "found again, as a row");
}

#[test]
fn a_process_read_after_a_scan_began_is_not_called_gone_by_that_scan() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let brief = ProcessState { key: ProcessKey { boot_id: "boot-a".into(), pid: 900, start_ticks: 2_001 }, start_boot_ns: 20_010_000_000, ..process(900, "job.service") };
    // The scan at 20 s lists processes, then this one starts and an event names it.
    run.records.extend(run.ledger.see_process(brief.clone(), clock(20.02)));
    let during = run.scan(20.0, &[], true);
    assert!(!during.iter().any(|r| matches!(&r.body, Body::Unseen(u) if u.object == ObjectKind::Process)), "the scan had finished listing before it was there");
    let checkpoint = run.ledger.checkpoint(clock(21.0), usize::MAX);
    assert!(checkpoint.iter().any(|r| matches!(&r.body, Body::Seen(Seen { scan: 0, restated: true, object: Object::Process(p) }) if p.key.pid == 900)), "and no scan is said to have seen it");
    let after = run.scan(30.0, &[], true);
    assert!(after.iter().any(|r| matches!(&r.body, Body::Unseen(u) if u.object == ObjectKind::Process && u.last_seen_scan == 0)));
}

#[test]
fn a_connection_found_waiting_to_be_accepted_and_then_accepted_is_one_connection() {
    let mut run = Run::new(100);
    let back = run.back.clone();
    run.scan(10.0, &[], true);
    // Established and in the listening socket's queue when the scan reads the table.
    run.scan(20.0, &[(BACK, "10.77.0.40:51000", None)], true);
    run.event(21.0, 0xbbb, Kind::Accepted, Some(&back), BACK, "10.77.0.40:51000");
    run.scan(30.0, &[(BACK, "10.77.0.40:51000", Some(&back))], true);
    run.scan(40.0, &[(BACK, "10.77.0.40:51000", Some(&back))], true);
    let g = run.graph(35.0, 60);
    assert_eq!(g.edges.iter().map(|e| (e.connections, e.basis)).collect::<Vec<_>>(), vec![(1, ServerBasis::Accepted)]);
}

#[test]
fn a_close_that_was_waiting_to_be_read_when_a_scan_found_the_connection_gone_is_that_connections() {
    let mut run = Run::new(100);
    run.scan(10.0, &[], true);
    let front = run.front.clone();
    let opened = run.event(12.0, 0xaaa, Kind::Opened, Some(&front), FRONT, BACK);
    run.scan(20.0, &[(FRONT, BACK, Some(&front))], true);
    // It closes at 25 s. The scan at 30 s does not have it and says it vanished. Then the
    // kernel's close, which was still in the queue, is read.
    let scan = run.scan(30.0, &[], true);
    assert_eq!(conn_events(&scan).iter().map(|e| e.0).collect::<Vec<_>>(), vec![ConnEventKind::Vanished]);
    let late = run.event(25.0, 0xaaa, Kind::Closed, None, FRONT, BACK);
    assert_eq!(conn_events(&late)[0].1, conn_events(&opened)[0].1, "the same connection, now with its exact end");
    run.scan(40.0, &[], true);
    assert_eq!(run.graph(35.0, 60).edges.iter().map(|e| e.connections + e.possible).sum::<u32>(), 1);
    assert_eq!(run.graph(35.0, 5).edges.len(), 0, "it closed at 25 s");
}

#[test]
fn a_connection_opened_an_hour_before_keeps_its_basis_direction_and_backend_through_the_checkpoints() {
    // Its events are out of the resolver's reach an hour on. What they said comes from the
    // checkpoints, which restate the opening.
    use infr_resolve::window::{Marks, ranges};
    let mut run = Run::new(64);
    run.scan(1.0, &[], true);
    let front = run.front.clone();
    let opened = run.ledger.conn(KernelConn { sock: 1, kind: Kind::Opened, process: Some(front.key.clone()), netns: HOST, local: sa(FRONT), peer: sa("10.75.1.19:7002"), requested: None, backend: Some(sa(BACK)) }, clock(10.0));
    run.records.extend(opened.clone());
    let back = run.back.clone();
    run.event(10.1, 2, Kind::Accepted, Some(&back), BACK, FRONT);
    // Each scan finds both sockets established: front's to the service address, back's to front.
    let (front_p, back_p) = (run.front.clone(), run.back.clone());
    for i in 1..=720 {
        let t = 10.0 + i as f64 * 5.0;
        run.scan(t, &[(FRONT, "10.75.1.19:7002", Some(&front_p)), (BACK, FRONT, Some(&back_p))], true);
        if i % 60 == 0 {
            let written = run.ledger.checkpoint(clock(t + 0.5), 10_000);
            run.records.extend(written);
        }
    }
    let soon = edges(&run.graph(60.0, 300));
    let hour = edges(&run.graph(3_600.0, 300));
    assert_eq!(soon.len(), 1, "{soon:?}");
    assert_eq!(hour, soon, "an hour on, the same edge, the same basis");
    let g = run.graph(3_600.0, 300);
    assert!(g.edges[0].direction_known);

    let stored: Vec<Stored> = run.records.iter().cloned().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect();
    let r = ranges(&Marks::from_records(&stored, u64::MAX), T0 + 3_600 * S, &Rules::default());
    let opening = &opened[0];
    assert!(!r[&(opening.producer, opening.epoch)].keeps(opening.seq), "the opening event is out of reach, so the checkpoint carried it");
}

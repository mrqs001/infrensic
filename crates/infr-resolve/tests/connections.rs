//! Connection attribution, pairing and ambiguity across socket lifetimes.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::testkit::graph;

fn now(stored: &[Stored], v: u64) -> Graph {
    graph(&Evidence { records: stored, associations: &[] }, v, u64::MAX, &Rules::default())
}

fn unit(h: &Host, name: &str) -> Party {
    Party::Workload(WorkloadKey { authority: format!("host:{}", h.producer), kind: WorkloadKind::Unit, namespace: "-".into(), name: name.into() })
}

fn key(h: &Host, name: &str) -> WorkloadKey {
    WorkloadKey { authority: format!("host:{}", h.producer), kind: WorkloadKind::Unit, namespace: "-".into(), name: name.into() }
}

/// Edges as (client, server, connections, basis), which is what most replays assert on.
fn edges(g: &Graph) -> Vec<(Party, Party, u32, ServerBasis)> {
    g.edges.iter().map(|e| (e.client.clone(), e.server.clone(), e.connections, e.basis)).collect()
}

const IP: &str = "10.77.0.31";

/// front, and two servers that will hold port 7002 one after the other.
fn three(h: &mut Host) -> (ProcessKey, ProcessKey, ProcessKey) {
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
    (h.pkey(100, 1), h.pkey(200, 1), h.pkey(300, 20))
}

#[test]
fn a_port_that_changes_hands_gives_each_connection_the_server_that_accepted_it() {
    let mut h = Host::new(1);
    let (front, a, b) = three(&mut h);
    h.at(12.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
    h.accepted(2, Some(a.clone()), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(13.0).closed(1, "10.77.0.31:40001", "10.77.0.31:7002");
    h.closed(2, "10.77.0.31:7002", "10.77.0.31:40001");
    // a.service stops, b.service starts and binds the same port, between two scans.
    h.at(22.0).opened(3, Some(front), "10.77.0.31:40002", "10.77.0.31:7002");
    h.accepted(4, Some(b), "10.77.0.31:7002", "10.77.0.31:40002");
    h.at(30.0).scan();
    h.see(h.process(300, 20, "/usr/bin/b", "/system.slice/b.service"));
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(
        edges(&g),
        vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Accepted), (unit(&h, "front.service"), unit(&h, "b.service"), 1, ServerBasis::Accepted)],
        "each connection counted once, though both of its ends were seen"
    );
    assert_eq!(a.pid, 200);
}

#[test]
fn a_connection_between_two_scans_to_a_port_that_changed_hands_has_two_candidates_and_no_answer() {
    let mut h = Host::new(1);
    let (front, a, b) = three(&mut h);
    let old = h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]);
    h.see(old.clone());
    // Only the client end is observed: the server is on a path the agent did not see.
    h.at(22.0).opened(3, Some(front), "10.77.0.31:40002", "10.77.0.31:7002");
    h.at(30.0).scan();
    h.unsee(&old, 1);
    h.see(h.process(300, 20, "/usr/bin/b", "/system.slice/b.service"));
    h.see(h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[b]));
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Candidates(vec![key(&h, "a.service"), key(&h, "b.service")]), 1, ServerBasis::Candidates)]);
}

#[test]
fn a_listening_socket_seen_before_and_after_a_connection_decides_it() {
    let mut h = Host::new(1);
    let (front, a, _b) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(22.0).opened(3, Some(front), "10.77.0.31:40002", "10.77.0.31:7002");
    h.at(30.0).scan();
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Listener)]);
}

#[test]
fn a_connection_stays_with_the_process_that_accepted_it_after_another_takes_the_port() {
    let mut h = Host::new(1);
    let (front, a, b) = three(&mut h);
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    h.accepted(2, Some(a), "10.77.0.31:7002", "10.77.0.31:40001");
    // The connection stays open. The port goes to b.
    h.at(30.0).scan();
    h.see(h.process(300, 20, "/usr/bin/b", "/system.slice/b.service"));
    h.see(h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[b]));
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Accepted)]);
}

#[test]
fn a_socket_the_service_manager_holds_is_shown_as_that_and_a_unit_file_is_only_a_hint() {
    let story = |stage: &str| {
        let mut h = Host::new(1);
        let (init, sshd, client) = (h.pkey(1, 0), h.pkey(900, 5), h.pkey(100, 1));
        h.at(10.0).scan();
        h.see(h.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
        h.see(h.process(100, 1, "/usr/bin/probe", "/system.slice/probe.service"));
        h.see(h.socket_unit("/usr/lib/systemd/system/ssh.socket", &["0.0.0.0:22"], None, stage == "systemd accepts"));
        h.see(h.socket_unit("/usr/lib/systemd/system/rpcbind.socket", &["0.0.0.0:111"], Some("rpcbind.service"), false));
        h.see(h.listener(21, "0.0.0.0:111", &["10.77.0.31:111"], std::slice::from_ref(&init)));
        match stage {
            "the service has the socket" => {
                h.see(h.process(900, 5, "/usr/sbin/sshd", "/system.slice/ssh.service"));
                h.see(h.listener(20, "0.0.0.0:22", &["10.77.0.31:22"], &[init.clone(), sshd]));
            }
            _ => {
                h.see(h.listener(20, "0.0.0.0:22", &["10.77.0.31:22"], std::slice::from_ref(&init)));
            }
        }
        h.at(15.0).opened(1, Some(client.clone()), "10.77.0.31:40001", "10.77.0.31:22");
        if stage == "systemd accepts" {
            h.accepted(2, Some(init), "10.77.0.31:22", "10.77.0.31:40001");
        }
        h.at(16.0).opened(3, Some(client), "10.77.0.31:40002", "10.77.0.31:111");
        h.at(20.0).scan();
        h.at(30.0).scan();
        let g = now(&deliver(h.records()), h.wall(25.0));
        (h, g)
    };
    let manager = |h: &Host, port: u16, hint: &str| Party::ManagerSocket { authority: format!("host:{}", h.producer), addr: sa(&format!("0.0.0.0:{port}")), unit_hint: Some(hint.to_string()) };

    let (h, g) = story("before the service starts");
    assert_eq!(edges(&g), vec![(unit(&h, "probe.service"), manager(&h, 22, "ssh"), 1, ServerBasis::Listener), (unit(&h, "probe.service"), manager(&h, 111, "rpcbind"), 1, ServerBasis::Listener)]);

    let (h, g) = story("the service has the socket");
    assert_eq!(edges(&g)[0], (unit(&h, "probe.service"), unit(&h, "ssh.service"), 1, ServerBasis::Listener), "every holder that is not the service manager is in one workload");
    assert_eq!(edges(&g)[1].1, manager(&h, 111, "rpcbind"), "the other port of the same manager is still its own");

    let (h, g) = story("systemd accepts");
    assert_eq!(edges(&g)[0], (unit(&h, "probe.service"), manager(&h, 22, "ssh@"), 1, ServerBasis::Listener), "the service manager accepting is not the service manager serving");
}

#[test]
fn one_container_of_a_pod_calling_another_is_one_connection_inside_one_workload() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    let (Object::Process(mut nginx), Object::Process(mut node)) = (h.contained(100, 1, "/usr/sbin/nginx", &cid('a'), true), h.contained(200, 1, "/usr/bin/node", &cid('b'), true)) else { unreachable!() };
    // Containers of one pod share a network namespace.
    (nginx.netns, node.netns) = (77, 77);
    h.see(h.pod_container(&cid('a'), "web-ui-5c8bb4d77-r8q2j", "orchard", "static"));
    h.see(h.pod_container(&cid('b'), "web-ui-5c8bb4d77-r8q2j", "orchard", "frontend"));
    h.see(Object::Process(nginx.clone()));
    h.see(Object::Process(node.clone()));
    let event = |occurrence, event, process: &ProcessState, local: &str, peer: &str| ConnEvent { occurrence, event, process: Some(process.key.clone()), netns: 77, local: sa(local), peer: sa(peer), requested: None, translation: None, vanished: None };
    h.at(15.0).conn(event(1, ConnEventKind::Opened, &nginx, "127.0.0.1:40001", "127.0.0.1:7301"));
    h.conn(event(2, ConnEventKind::Accepted, &node, "127.0.0.1:7301", "127.0.0.1:40001"));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(18.0));
    assert_eq!(g.workloads.len(), 1);
    assert_eq!(g.edges.len(), 1);
    let e = &g.edges[0];
    assert_eq!((e.client == e.server, e.connections, e.basis), (true, 1, ServerBasis::Accepted));
    assert_eq!((e.client_container.as_deref(), e.server_container.as_deref()), (Some("static"), Some("frontend")), "the two ends are told apart by where they run");
}

#[test]
fn two_connections_from_one_k3s_process_to_one_pod_are_two_connections_of_one_class() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(50, 1, "/usr/local/bin/k3s", "/system.slice/k3s.service"));
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    let Object::Process(pod) = h.contained(200, 1, "/metrics-server", &cid('a'), true) else { unreachable!() };
    let Object::Listener(mut listening) = h.listener(11, "0.0.0.0:7350", &["10.74.1.18:7350"], std::slice::from_ref(&pod.key)) else { unreachable!() };
    listening.key.netns = pod.netns;
    h.see(h.pod_container(&cid('a'), "metrics-server-7c8bbdd658-v4q9m", "kube-system", "metrics-server"));
    h.see(Object::Process(pod));
    h.see(Object::Listener(listening));
    // One is a health check and one is an API call. Nothing in a connection says which.
    h.at(15.0);
    h.opened(1, Some(h.pkey(50, 1)), "10.74.1.10:45101", "10.74.1.18:7350");
    h.at(16.0);
    h.opened(2, Some(h.pkey(50, 1)), "10.74.1.10:45102", "10.74.1.18:7350");
    h.at(17.0);
    h.opened(3, Some(h.pkey(100, 1)), "10.74.1.10:45103", "10.74.1.18:7350");
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(18.0));
    let pod = Party::Workload(WorkloadKey { authority: format!("host:{}", h.producer), kind: WorkloadKind::K8s, namespace: "kube-system".into(), name: "metrics-server".into() });
    let whole: Vec<(Party, Party, u32, Class, ServerBasis)> = g.edges.iter().map(|e| (e.client.clone(), e.server.clone(), e.connections, e.class, e.basis)).collect();
    assert_eq!(
        whole,
        vec![(unit(&h, "front.service"), pod.clone(), 1, Class::Ordinary, ServerBasis::Listener), (unit(&h, "k3s.service"), pod, 2, Class::NodeAgent, ServerBasis::Listener)],
        "both of the node agent's connections are kept, as a class apart"
    );
}

#[test]
fn two_sockets_sharing_a_port_decide_only_when_their_holders_agree() {
    let story = |second_unit: &str, list_cut: bool| {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        h.see(h.process(300, 2, "/usr/bin/w", &format!("/system.slice/{second_unit}")));
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
        let Object::Listener(mut second) = h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[h.pkey(300, 2)]) else { unreachable!() };
        second.holders_complete = !list_cut;
        h.see(Object::Listener(second));
        h.at(15.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(20.0).scan();
        h.at(30.0).scan();
        let g = now(&deliver(h.records()), h.wall(25.0));
        (h, g)
    };
    let (h, g) = story("a.service", false);
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Listener)]);
    let (h, g) = story("other.service", false);
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Holders(vec![key(&h, "a.service"), key(&h, "other.service")]), 1, ServerBasis::Listener)]);
    let (h, g) = story("a.service", true);
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Holders(vec![key(&h, "a.service")]), 1, ServerBasis::Listener)], "every holder that was read is in one workload, and the list was cut");
}

#[test]
fn a_missed_close_followed_by_the_same_addresses_again_is_two_connections() {
    let story = |found_gone: bool| {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
        h.at(12.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
        // Its close is never reported.
        h.at(20.0).scan();
        if found_gone {
            h.at(30.0).scan();
            h.vanished(1, "10.77.0.31:40001", "10.77.0.31:7002", 2);
        }
        h.at(40.0).opened(2, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(50.0).scan();
        h.at(60.0).scan();
        let stored = deliver(h.records());
        let narrow = |v: f64, lookback: u64| graph(&Evidence { records: &stored, associations: &[] }, h.wall(v), u64::MAX, &Rules { lookback_ns: lookback * S, ..Rules::default() });
        // Between the first connection's last sighting and the second: was the first still open?
        let in_between: Vec<(u32, u32)> = narrow(35.0, 2).edges.iter().map(|e| (e.connections, e.possible)).collect();
        (now(&stored, h.wall(35.0)), now(&stored, h.wall(55.0)), narrow(55.0, 5), in_between)
    };
    assert_eq!(story(true).3, vec![], "the scan at 30 s found it gone");
    assert_eq!(story(false).3, vec![(0, 1)], "open at the scan at 20 s, ended by 40 s when its addresses were used again: at 33 to 35 s it may have been");
    for found_gone in [true, false] {
        let (between, after, just_now, _) = story(found_gone);
        assert_eq!(after.edges[0].connections, 2, "two connections in the last five minutes");
        assert_eq!(between.edges[0].connections, 1);
        // Looking only at the last five seconds: the first had ended, reported or not, because
        // the same four addresses cannot be two live connections.
        assert_eq!(just_now.edges[0].connections, 1, "found gone by a scan: {found_gone}");
    }
}

#[test]
fn a_loopback_address_means_its_own_namespace_and_nobody_elses() {
    // Two hosts each have something on 127.0.0.1:6379, and one host has a pod with its own.
    let (mut a, mut b) = (Host::new(1), Host::new(2));
    a.at(10.0).scan();
    a.see(a.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    a.see(a.process(200, 1, "/usr/bin/redis-server", "/system.slice/redis-server.service"));
    a.see(a.listener(11, "127.0.0.1:6379", &["127.0.0.1:6379"], &[a.pkey(200, 1)]));
    let (Object::Process(mut sidecar), Object::Listener(mut inner)) = (a.contained(300, 1, "/usr/bin/cache", &cid('a'), false), a.listener(12, "127.0.0.1:6379", &["127.0.0.1:6379"], &[a.pkey(300, 1)])) else { unreachable!() };
    (sidecar.netns, inner.key.netns) = (77, 77);
    a.see(a.docker_container(&cid('a'), "cache", None));
    a.see(Object::Process(sidecar));
    a.see(Object::Listener(inner));
    a.at(15.0);
    a.opened(1, Some(a.pkey(100, 1)), "127.0.0.1:40001", "127.0.0.1:6379");
    a.at(20.0).scan();
    a.at(30.0).scan();
    b.at(10.0).scan();
    b.see(b.process(200, 1, "/usr/bin/other", "/system.slice/other.service"));
    b.see(b.listener(11, "127.0.0.1:6379", &["127.0.0.1:6379"], &[b.pkey(200, 1)]));
    b.at(20.0).scan();
    b.at(30.0).scan();
    let mut records = a.records();
    records.extend(b.records());
    let g = now(&deliver(records), a.wall(25.0));
    assert_eq!(edges(&g), vec![(unit(&a, "front.service"), unit(&a, "redis-server.service"), 1, ServerBasis::Listener)]);
}

#[test]
fn what_the_startup_dump_says_belongs_to_the_connection_that_was_open_then_and_to_no_later_one() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/pg", "/system.slice/pg.service"));
    h.see(h.listener(11, "0.0.0.0:7342", &["10.74.1.18:7342"], &[h.pkey(200, 1)]));
    // Open before the agent started, to a service address, with its backend in the dump.
    let old = h.found(End::Client, Some(h.pkey(100, 1)), "10.74.1.70:47102", "10.75.3.60:7342", Some("10.74.1.18:7342"));
    h.see(old.clone());
    h.at(20.0).scan();
    h.unsee(&old, 1);
    // The same addresses again, on a connection the live probe did not resolve.
    // An agent that wrongly copied the dump's backend onto it would not be believed either.
    h.at(30.0);
    let stale = Translation { backend: sa("10.74.1.18:7342"), source: TranslationSource::StartupDump };
    h.conn(ConnEvent { occurrence: 1, event: ConnEventKind::Opened, process: Some(h.pkey(100, 1)), netns: 1, local: sa("10.74.1.70:47102"), peer: sa("10.75.3.60:7342"), requested: None, translation: Some(stale), vanished: None });
    h.at(40.0).scan();
    h.at(50.0).scan();
    let stored = deliver(h.records());
    // Found already open. The socket listening there now is the best there is, and the answer
    // says that it is not known to be the one that accepted.
    assert_eq!(edges(&now(&stored, h.wall(15.0))), vec![(unit(&h, "front.service"), unit(&h, "pg.service"), 1, ServerBasis::ListenerAtDiscovery)]);
    let later = graph(&Evidence { records: &stored, associations: &[] }, h.wall(45.0), u64::MAX, &Rules { lookback_ns: 10 * S, ..Rules::default() });
    assert_eq!(edges(&later), vec![(unit(&h, "front.service"), Party::Address(sa("10.75.3.60:7342")), 1, ServerBasis::Address)], "nothing is borrowed from the dump");
}

#[test]
fn a_connection_found_by_a_scan_with_nothing_to_say_which_end_it_is_has_no_direction() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.found(End::Unknown, Some(h.pkey(100, 1)), "10.77.0.31:7001", "203.0.113.9:51000", None));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(g.edges.len(), 1);
    assert!(!g.edges[0].direction_known);
    assert_eq!((g.edges[0].client.clone(), g.edges[0].server.clone()), (unit(&h, "front.service"), Party::Address(sa("203.0.113.9:51000"))));
}

#[test]
fn two_ends_on_two_hosts_are_one_connection_within_the_clocks_and_stay_apart_when_there_are_two_candidates() {
    let build = |skew_s: i64, third: bool| {
        let (mut a, mut b, mut c) = (Host::new(1), Host::new(2), Host::new(3));
        a.at(10.0).scan();
        a.see(a.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
        a.at(15.0);
        a.opened(1, Some(a.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.32:7002");
        a.at(20.0).scan();
        let mut records = a.records();
        for h in [&mut b, &mut c] {
            h.step_wall(skew_s);
            h.at(10.0).scan();
            h.see(h.process(200, 1, "/usr/bin/mid", "/system.slice/mid.service"));
            h.at(15.0);
            h.accepted(9, Some(h.pkey(200, 1)), "10.77.0.32:7002", "10.77.0.31:40001");
            h.at(20.0).scan();
        }
        records.extend(b.records());
        if third {
            // A second network where the same addresses mean other machines.
            records.extend(c.records());
        }
        // Asked late enough that both ends have happened on either clock.
        (a, b, now(&deliver(records), T0 + 50 * S))
    };
    let (a, b, g) = build(1, false);
    assert_eq!(edges(&g), vec![(unit(&a, "front.service"), unit(&b, "mid.service"), 1, ServerBasis::Accepted)], "a second apart on two clocks is one connection");

    let (_, _, g) = build(30, false);
    assert_eq!(g.edges.len(), 2, "half a minute apart is not the same connection");

    let (a, b, g) = build(1, true);
    let other = WorkloadKey { authority: "host:00000000000000000000000000000003".into(), ..key(&b, "mid.service") };
    assert_eq!(
        edges(&g),
        vec![
            (unit(&a, "front.service"), Party::Candidates(vec![key(&b, "mid.service"), other.clone()]), 1, ServerBasis::Candidates),
            (Party::Address(sa("10.77.0.31:0")), unit(&b, "mid.service"), 1, ServerBasis::Accepted),
            (Party::Address(sa("10.77.0.31:0")), Party::Workload(other), 1, ServerBasis::Accepted),
        ],
        "two servers could be the partner, so nobody is, and the answer names both"
    );
}

#[test]
fn an_event_from_a_process_nobody_could_identify_is_drawn_from_an_unknown_process() {
    let mut h = Host::new(1);
    let (_, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(15.0).opened(1, None, "10.77.0.31:40001", "10.77.0.31:7002");
    // And one from a process that has already gone, named by its full key.
    h.at(16.0);
    h.opened(2, Some(h.pkey(100, 1)), "10.77.0.31:40002", "10.77.0.31:7002");
    h.at(20.0).scan();
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    let clients: Vec<Party> = g.edges.iter().map(|e| e.client.clone()).collect();
    assert_eq!(clients, vec![unit(&h, "front.service"), Party::UnknownProcess]);
}

#[test]
fn a_process_nobody_could_identify_is_on_the_host_that_saw_it_never_the_other_ends() {
    // A client with no process identity still belongs to the host that observes it.
    let (mut a, mut b, mut c) = (Host::new(1), Host::new(2), Host::new(3));
    b.at(10.0).scan();
    b.see(b.process(200, 1, "/usr/bin/db", "/system.slice/db.service"));
    b.see(b.listener(11, "0.0.0.0:5432", &["10.77.0.32:5432"], &[b.pkey(200, 1)]));
    b.at(15.0);
    b.accepted(9, Some(b.pkey(200, 1)), "10.77.0.32:5432", "10.77.0.31:40001");
    b.accepted(10, Some(b.pkey(200, 1)), "10.77.0.32:5432", "10.77.0.33:40002");
    // An accept on a port nothing listens on, by a process the event could not name.
    b.accepted(11, None, "10.77.0.32:7003", "10.77.0.31:40003");
    b.at(20.0).scan();
    a.at(10.0).scan();
    a.see(a.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    a.at(15.0);
    a.opened(1, None, "10.77.0.31:40001", "10.77.0.32:5432");
    a.opened(2, Some(a.pkey(100, 1)), "10.77.0.31:40003", "10.77.0.32:7003");
    a.at(20.0).scan();
    c.at(10.0).scan();
    c.at(15.0).opened(1, None, "10.77.0.33:40002", "10.77.0.32:5432");
    c.at(20.0).scan();
    let mut records = a.records();
    records.extend(b.records());
    records.extend(c.records());
    let g = now(&deliver(records), T0 + 50 * S);
    // As the page reads them: each end nobody could name, with the host whose records saw it.
    let host = |h: &Host| serde_json::json!(h.producer.to_string());
    let mut seen: Vec<(Party, Party, u32, serde_json::Value, serde_json::Value)> = g
        .edges
        .iter()
        .map(|e| {
            let j = serde_json::to_value(e).unwrap();
            (e.client.clone(), e.server.clone(), e.connections, j["client_producer"].clone(), j["server_producer"].clone())
        })
        .collect();
    seen.sort_by_key(|e| format!("{e:?}"));
    let null = serde_json::Value::Null;
    let mut want = vec![
        (Party::UnknownProcess, unit(&b, "db.service"), 1, host(&a), null.clone()),
        (Party::UnknownProcess, unit(&b, "db.service"), 1, host(&c), null.clone()),
        (unit(&a, "front.service"), Party::UnknownProcess, 1, null.clone(), host(&b)),
    ];
    want.sort_by_key(|e| format!("{e:?}"));
    assert_eq!(seen, want, "two unnamed clients on two hosts are two edges, each on its own host");
}

#[test]
fn a_failed_attempt_is_not_a_connection() {
    let mut h = Host::new(1);
    let (front, _, _) = three(&mut h);
    let failed = ConnEvent { occurrence: 1, event: ConnEventKind::Failed, process: Some(front), netns: 1, local: sa("10.77.0.31:40001"), peer: sa("10.77.0.31:7099"), requested: None, translation: None, vanished: None };
    h.at(15.0).conn(failed);
    h.at(20.0).scan();
    assert!(now(&deliver(h.records()), h.wall(18.0)).edges.is_empty());
    let _ = IP;
}

#[test]
fn a_program_called_kubelet_inside_a_container_is_not_the_hosts_node_agent() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(50, 1, "/usr/bin/kubelet", "/system.slice/kubelet.service"));
    h.see(h.pod_container(&cid('a'), "tenant-7c8bbdd658-v4q9m", "tenant", "app"));
    h.see(h.contained(200, 1, "/app/kubelet", &cid('a'), true));
    h.at(15.0);
    h.opened(1, Some(h.pkey(50, 1)), "10.74.1.10:45101", "10.74.1.18:7370");
    h.opened(2, Some(h.pkey(200, 1)), "10.74.1.16:45101", "10.74.1.18:7370");
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(18.0));
    let classes: Vec<(WorkloadKind, Class)> = g.edges.iter().map(|e| (if let Party::Workload(key) = &e.client { key.kind } else { unreachable!() }, e.class)).collect();
    assert_eq!(classes, vec![(WorkloadKind::K8s, Class::Ordinary), (WorkloadKind::Unit, Class::NodeAgent)]);
}

#[test]
fn a_socket_that_may_have_been_there_or_a_holder_that_may_have_changed_leaves_candidates() {
    // The port is shared. One socket is there throughout. The other is first seen after the connection.
    let late_socket = |its_unit: &str| {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        h.see(h.process(300, 2, "/usr/bin/w", &format!("/system.slice/{its_unit}")));
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
        h.at(20.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(30.0).scan();
        h.see(h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[h.pkey(300, 2)]));
        h.at(40.0).scan();
        let g = now(&deliver(h.records()), h.wall(35.0));
        (h, g)
    };
    let (h, g) = late_socket("b.service");
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Candidates(vec![key(&h, "a.service"), key(&h, "b.service")]), 1, ServerBasis::Candidates)], "the second socket may have been bound by 20 s");
    let (h, g) = late_socket("a.service");
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Listener)], "whichever socket it was, it was a.service's");

    // One socket throughout. It is held by a at 10 s and by b at 30 s, and the connection is at 20 s.
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.process(300, 2, "/usr/bin/b", "/system.slice/b.service"));
    let Object::Listener(first) = h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]) else { unreachable!() };
    let mut handed_over = first.clone();
    handed_over.holders = vec![h.pkey(300, 2)];
    h.see(Object::Listener(first));
    h.at(20.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(30.0).scan();
    h.see(Object::Listener(handed_over));
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Candidates(vec![key(&h, "a.service"), key(&h, "b.service")]), 1, ServerBasis::Candidates)]);
}

#[test]
fn two_clients_that_could_each_be_the_one_an_accept_saw_are_both_left_unpaired() {
    // Two networks where the same address means two machines, and one server that accepted once.
    let (mut a, mut c, mut b) = (Host::new(1), Host::new(3), Host::new(2));
    let mut records = Vec::new();
    for h in [&mut a, &mut c] {
        h.at(10.0).scan();
        h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
        h.at(15.0);
        h.opened(1, Some(h.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.32:7002");
        h.at(20.0).scan();
        records.extend(h.records());
    }
    b.at(10.0).scan();
    b.see(b.process(200, 1, "/usr/bin/mid", "/system.slice/mid.service"));
    b.at(15.0);
    b.accepted(9, Some(b.pkey(200, 1)), "10.77.0.32:7002", "10.77.0.31:40001");
    b.at(20.0).scan();
    records.extend(b.records());
    let g = now(&deliver(records), T0 + 18 * S);
    let one_of = Party::Candidates(vec![key(&b, "mid.service")]);
    assert_eq!(
        edges(&g),
        vec![
            (unit(&a, "front.service"), one_of.clone(), 1, ServerBasis::Candidates),
            (unit(&c, "front.service"), one_of, 1, ServerBasis::Candidates),
            (Party::Address(sa("10.77.0.31:0")), unit(&b, "mid.service"), 1, ServerBasis::Accepted),
        ]
    );
}

#[test]
fn which_two_ends_are_one_connection_does_not_depend_on_how_far_back_the_map_looks() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.process(300, 2, "/usr/bin/w", "/system.slice/other.service"));
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    // Two accepts on the mirrored addresses, both close enough in time to be its other end.
    h.at(12.1).accepted(2, Some(a), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(12.3).closed(2, "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(13.0);
    h.accepted(3, Some(h.pkey(300, 2)), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(20.0).scan();
    let stored = deliver(h.records());
    let looking_back = |secs: u64| edges(&graph(&Evidence { records: &stored, associations: &[] }, h.wall(17.0), u64::MAX, &Rules { lookback_ns: secs * S, ..Rules::default() }));
    let unresolved = (unit(&h, "front.service"), Party::Candidates(vec![key(&h, "a.service"), key(&h, "other.service")]), 1, ServerBasis::Candidates);
    // One second back, the first accept's connection has closed and is out of the window. It
    // is still one of the two that this client's connection could be.
    assert_eq!(looking_back(1), vec![unresolved.clone(), (Party::Address(sa("10.77.0.31:0")), unit(&h, "other.service"), 1, ServerBasis::Accepted)]);
    assert_eq!(looking_back(300), vec![unresolved, (Party::Address(sa("10.77.0.31:0")), unit(&h, "a.service"), 1, ServerBasis::Accepted), (Party::Address(sa("10.77.0.31:0")), unit(&h, "other.service"), 1, ServerBasis::Accepted)]);
}

#[test]
fn an_end_that_was_over_or_already_there_before_the_other_opened_is_another_connection() {
    // Accepted and closed, and then a client opens on the mirrored addresses, all on one clock.
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.at(11.0).accepted(2, Some(a.clone()), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(11.2).closed(2, "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(12.5).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(20.0).scan();
    let nobody = (unit(&h, "front.service"), Party::Address(sa("10.77.0.31:7002")), 1, ServerBasis::Address);
    assert_eq!(edges(&now(&deliver(h.records()), h.wall(14.0))), vec![nobody.clone(), (Party::Address(sa("10.77.0.31:0")), unit(&h, "a.service"), 1, ServerBasis::Accepted)]);

    // A scan finds an established server end, before or after a client opens on the mirrored addresses.
    let story = |found_at: f64| {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        let row = h.found(End::Server, Some(a.clone()), "10.77.0.31:7002", "10.77.0.31:40001", None);
        if found_at == 10.0 {
            h.see(row.clone());
        }
        h.at(15.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(20.0).scan();
        if found_at == 20.0 {
            let Object::Conn(mut later) = row else { unreachable!() };
            later.key.first_scan = 2;
            h.see(Object::Conn(later));
        }
        h.at(30.0).scan();
        let g = now(&deliver(h.records()), h.wall(25.0));
        (h, g)
    };
    let (h, g) = story(10.0);
    assert_eq!(edges(&g), vec![nobody, (Party::Address(sa("10.77.0.31:0")), unit(&h, "a.service"), 1, ServerBasis::HeldAtDiscovery)], "it was established before its supposed client opened");
    // Found after the client opened, it can be its other end. Nobody saw the accept.
    let (h, g) = story(20.0);
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::HeldAtDiscovery)], "held by a.service when found, which is not the same as accepted by it");
}

#[test]
fn a_connection_an_event_opened_and_a_scan_or_checkpoint_then_found_is_one_connection() {
    for scan_reads_the_kernels_identity in [true, false] {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
        h.at(12.0).opened(7, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(20.0).scan();
        let id = h.checkpoint_begin();
        let row = if scan_reads_the_kernels_identity { h.row(7, End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002") } else { h.found(End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002", None) };
        h.restate(row);
        h.checkpoint_end(id, &[("conn", 1)]);
        h.at(30.0).closed(7, "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(40.0).scan();
        let g = graph(&Evidence { records: &deliver(h.records()), associations: &[] }, h.wall(25.0), u64::MAX, &Rules { lookback_ns: 20 * S, ..Rules::default() });
        assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Listener)], "identity read: {scan_reads_the_kernels_identity}");
        assert_eq!(g.edges[0].possible, 0);
    }
}

#[test]
fn a_connection_that_outlives_an_agent_restart_is_one_connection() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a)));
    h.at(12.0).opened(7, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(20.0).scan();
    h.at(25.0).heartbeat();
    h.restart();
    // The new run finds everything again, the connection among it, with the same kernel identity.
    h.at(60.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.see(h.row(7, End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002"));
    h.at(70.0).scan();
    let g = now(&deliver(h.records()), h.wall(65.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Listener)], "decided by what was there when it opened, and counted once");
}

#[test]
fn a_whole_checkpoint_without_a_connection_ends_it() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    // Its close is lost on the way.
    h.at(13.0).lose();
    h.at(20.0).scan();
    let id = h.checkpoint_begin();
    h.checkpoint_end(id, &[]);
    h.at(30.0).scan();
    h.at(40.0).heartbeat();
    let stored = deliver(h.records());
    let just_now = |v: f64| graph(&Evidence { records: &stored, associations: &[] }, h.wall(v), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() });
    assert_eq!(just_now(12.5).edges.len(), 1);
    assert_eq!(just_now(35.0).edges, vec![], "the checkpoint at 20 s listed every open connection and this was not one");
}

#[test]
fn a_close_with_no_open_in_sight_is_still_a_connection() {
    let mut h = Host::new(1);
    h.at(10.0).closed(9, "10.77.0.31:40001", "10.77.0.32:7002");
    h.at(11.0).scan();
    h.at(12.0).scan();
    let g = graph(&Evidence { records: &deliver(h.records()), associations: &[] }, h.wall(11.0), u64::MAX, &Rules { lookback_ns: 5 * S, ..Rules::default() });
    assert_eq!(edges(&g), vec![(Party::UnknownProcess, Party::Address(sa("10.77.0.32:7002")), 1, ServerBasis::Address)]);
    assert!(!g.edges[0].direction_known, "something was connected to that address. Which way, and whose it was, nobody saw");
}

#[test]
fn a_connection_last_seen_before_the_window_and_found_gone_after_it_is_only_possible() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(20.0).scan();
    h.at(40.0).scan();
    h.vanished(1, "10.77.0.31:40001", "10.77.0.31:7002", 2);
    h.at(50.0).scan();
    let stored = deliver(h.records());
    let counts = |v: f64| graph(&Evidence { records: &stored, associations: &[] }, h.wall(v), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() }).edges.iter().map(|e| (e.connections, e.possible)).collect::<Vec<_>>();
    assert_eq!(counts(20.5), vec![(1, 0)], "the scan at 20 s had it");
    assert_eq!(counts(35.0), vec![(0, 1)], "closing at 21 s fits the records as well as closing at 39 s");
    assert_eq!(counts(45.0), vec![]);
}

#[test]
fn two_machines_running_one_enrolment_do_not_end_each_others_connections() {
    let mut original = Host::new(1);
    let mut clone = original.second_agent();
    clone.boot_id = "boot-of-the-clone".into();
    let mut records = Vec::new();
    for (h, unit_name, opened_at) in [(&mut original, "front.service", 10.5), (&mut clone, "other.service", 20.0)] {
        h.at(10.0).scan();
        h.see(h.process(100, 1, "/usr/bin/p", &format!("/system.slice/{unit_name}")));
        h.at(opened_at);
        h.opened(1, Some(h.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.99:7002");
        h.at(50.0).scan();
        records.extend(h.records());
    }
    let g = graph(&Evidence { records: &deliver(records), associations: &[] }, original.wall(30.0), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() });
    assert_eq!(g.flags, vec![Flag::OverlappingEpochs { producer: original.producer }]);
    let nobody = Party::Address(sa("10.77.0.99:7002"));
    assert_eq!(edges(&g), vec![(unit(&original, "front.service"), nobody.clone(), 1, ServerBasis::Address), (unit(&original, "other.service"), nobody, 1, ServerBasis::Address)], "the same addresses and the same socket number on two machines are two connections");
}

#[test]
fn what_a_later_scan_learns_about_a_connection_is_true_of_it() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    let Object::Conn(first) = h.found(End::Unknown, None, "10.77.0.31:40001", "10.96.0.10:80", None) else { unreachable!() };
    let mut second = first.clone();
    (second.end, second.process, second.translation) = (End::Client, Some(front), Some(Translation { backend: sa("10.77.0.31:7002"), source: TranslationSource::StartupDump }));
    h.see(Object::Conn(first));
    h.at(20.0).scan();
    h.see(Object::Conn(second));
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::ListenerAtDiscovery)]);
    assert!(g.edges[0].direction_known);
}

#[test]
fn a_unit_file_is_a_hint_only_while_it_is_there_and_only_for_the_address_it_names() {
    let story = |file: &str| {
        let mut h = Host::new(1);
        let init = h.pkey(1, 0);
        h.at(10.0).scan();
        h.see(h.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
        h.see(h.process(100, 1, "/usr/bin/probe", "/system.slice/probe.service"));
        let holders = if file == "nobody holds the socket" { vec![] } else { vec![init] };
        h.see(h.listener(20, "0.0.0.0:22", &["192.0.2.8:22"], &holders));
        let unit_file = h.socket_unit("/etc/systemd/system/old.socket", &[if file == "names another address" { "127.0.0.1:22" } else { "0.0.0.0:22" }], None, false);
        h.see(unit_file.clone());
        h.at(20.0).scan();
        if file == "deleted" {
            h.unsee(&unit_file, 1);
        }
        h.at(30.0);
        h.opened(1, Some(h.pkey(100, 1)), "192.0.2.8:40001", "192.0.2.8:22");
        h.at(40.0).scan();
        h.at(50.0).scan();
        let g = now(&deliver(h.records()), h.wall(45.0));
        (h, g)
    };
    let socket = |h: &Host, hint: Option<&str>| Party::ManagerSocket { authority: format!("host:{}", h.producer), addr: sa("0.0.0.0:22"), unit_hint: hint.map(str::to_string) };
    let (h, g) = story("there");
    assert_eq!(edges(&g)[0].1, socket(&h, Some("old")));
    let (h, g) = story("deleted");
    assert_eq!(edges(&g)[0].1, socket(&h, None), "the file had gone ten seconds before the connection");
    let (h, g) = story("names another address");
    assert_eq!(edges(&g)[0].1, socket(&h, None), "a file for 127.0.0.1 says nothing about a socket bound to every address");
    let (_, g) = story("nobody holds the socket");
    assert_eq!(edges(&g)[0].1, Party::Holders(vec![]), "no record says the service manager holds it");
}

#[test]
fn an_address_is_believed_only_as_far_as_it_means_something() {
    // The service manager accepted on this host. A socket on another host with the same
    // address says nothing about it.
    let (mut a, mut b) = (Host::new(1), Host::new(2));
    a.at(10.0).scan();
    a.see(a.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
    a.see(a.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    a.at(15.0);
    a.accepted(2, Some(a.pkey(1, 0)), "10.77.0.31:22", "10.77.0.50:40001");
    // And a process here opens to a link-local address, which another host also has.
    a.opened(3, Some(a.pkey(100, 1)), "[fe80::9]:40002", "[fe80::1]:443");
    a.at(20.0).scan();
    b.at(10.0).scan();
    b.see(b.process(900, 1, "/usr/sbin/sshd", "/system.slice/ssh.service"));
    b.see(b.listener(20, "0.0.0.0:22", &["10.77.0.31:22"], &[b.pkey(900, 1)]));
    b.see(b.listener(21, "[::]:443", &["[fe80::1]:443"], &[b.pkey(900, 1)]));
    b.at(20.0).scan();
    let mut records = a.records();
    records.extend(b.records());
    let g = now(&deliver(records), a.wall(18.0));
    assert_eq!(
        edges(&g),
        vec![(unit(&a, "front.service"), Party::Address(sa("[fe80::1]:443")), 1, ServerBasis::Address), (Party::Address(sa("10.77.0.50:0")), Party::Address(sa("10.77.0.31:22")), 1, ServerBasis::Address)]
    );
}

#[test]
fn an_event_from_the_first_holder_of_a_pid_stays_with_it_after_the_pid_is_used_again() {
    let mut h = Host::new(1);
    let first = h.process(7, 1, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.at(10.0).scan();
    h.see(first.clone());
    h.at(12.0);
    h.accepted(1, Some(h.pkey(7, 1)), "10.77.0.31:7002", "10.77.0.40:40001");
    // An event the kernel could not put a start time to names no process at all.
    h.accepted(2, None, "10.77.0.31:7003", "10.77.0.40:40002");
    h.at(20.0).scan();
    h.unsee(&first, 1);
    h.see(h.process(7, 15, "/usr/bin/beta", "/system.slice/beta.service"));
    h.at(30.0).scan();
    let mut records = h.records();
    // The accept by the first process arrives after everything about the second.
    let late = records.remove(2);
    assert!(matches!(&late.body, Body::Conn(c) if c.occurrence == 1));
    records.push(late);
    let g = now(&deliver(records), h.wall(25.0));
    let from = Party::Address(sa("10.77.0.40:0"));
    assert_eq!(edges(&g), vec![(from.clone(), unit(&h, "alpha.service"), 1, ServerBasis::Accepted), (from, Party::UnknownProcess, 1, ServerBasis::Accepted)]);
}

// Socket activity between agent runs is unknown.
#[test]
fn a_connection_found_after_a_restart_names_the_socket_listening_then_and_says_that_is_all_it_is() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(20.0).scan();
    h.at(25.0).heartbeat();
    // While the agent is down, a.service stops, b.service takes the port, and front connects.
    // To which of the two, nobody saw.
    h.restart();
    h.at(60.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(300, 40, "/usr/bin/b", "/system.slice/b.service"));
    h.see(h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[h.pkey(300, 40)]));
    h.see(h.row(7, End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002"));
    h.at(70.0).scan();
    let g = now(&deliver(h.records()), h.wall(65.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "b.service"), 1, ServerBasis::ListenerAtDiscovery)]);
}

// A record that never arrived could have said anything about a socket: that it was first seen
// earlier than the first sighting that did arrive, or that it changed hands and changed back.
#[test]
fn a_missing_record_puts_in_doubt_what_a_socket_was_doing_around_it() {
    let client = |opened_at: f64| {
        let mut c = Host::new(2);
        c.at(10.0).scan();
        c.at(opened_at);
        c.opened(1, None, "10.77.0.40:40001", "10.77.0.31:7002");
        c.at(60.0).scan();
        c.records()
    };

    // Held by a.service at 10 s, and by a.service again in the checkpoint at 40 s. A record
    // between them is missing, and the connection is at 30 s.
    let mut h = Host::new(1);
    let (_, a, _) = three(&mut h);
    let listening = h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a));
    h.see(listening.clone());
    h.at(15.0).scan();
    h.at(25.0).lose();
    h.at(40.0).scan();
    let id = h.checkpoint_begin();
    h.restate(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.restate(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
    h.restate(listening);
    h.checkpoint_end(id, &[("process", 2), ("listener", 1)]);
    h.at(50.0).scan();
    let mut records = h.records();
    records.extend(client(30.0));
    let g = now(&deliver(records), h.wall(45.0));
    assert_eq!(edges(&g), vec![(Party::UnknownProcess, Party::Candidates(vec![key(&h, "a.service")]), 1, ServerBasis::Candidates)], "the socket was there throughout. Who held it at 30 s is the same before and after, and not known between");

    // No socket at 10 s. A record is missing. A socket is first stated at 30 s. The connection is at 15 s.
    let mut h = Host::new(1);
    let (_, a, _) = three(&mut h);
    h.at(12.0).lose();
    h.at(20.0).scan();
    h.at(30.0).scan();
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(40.0).scan();
    let mut records = h.records();
    records.extend(client(15.0));
    let g = now(&deliver(records), h.wall(45.0));
    assert_eq!(edges(&g), vec![(Party::UnknownProcess, Party::Candidates(vec![key(&h, "a.service")]), 1, ServerBasis::Candidates)], "the missing record may have been its first sighting, in the scan at 20 s or before");
}

#[test]
fn an_accept_by_a_process_the_event_could_not_name_is_not_credited_to_whoever_held_the_socket_later() {
    let mut h = Host::new(1);
    let (_, a, _) = three(&mut h);
    h.at(12.0).accepted(7, None, "10.77.0.31:7002", "10.77.0.40:40001");
    h.at(20.0).scan();
    h.see(h.row(7, End::Server, Some(a), "10.77.0.31:7002", "10.77.0.40:40001"));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    let from = Party::Address(sa("10.77.0.40:0"));
    assert_eq!(edges(&now(&stored, h.wall(25.0))), vec![(from.clone(), unit(&h, "a.service"), 1, ServerBasis::HeldAtDiscovery)], "a.service held it at 20 s. Who accepted it at 12 s is not known");
    // Before any scan found it, nobody is named at all.
    let early = graph(&Evidence { records: &stored, associations: &[] }, h.wall(15.0), 4, &Rules::default());
    assert_eq!(edges(&early), vec![(from, Party::UnknownProcess, 1, ServerBasis::Accepted)]);
}

#[test]
fn on_one_host_an_accept_a_second_before_the_open_is_another_connection() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.at(11.0).accepted(2, Some(a), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(g.edges.len(), 2, "both are still open, and the server end was there first: {:?}", edges(&g));
}

#[test]
fn a_connection_restated_without_its_identity_is_still_open_after_the_checkpoint() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(12.0).opened(7, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(20.0).scan();
    let id = h.checkpoint_begin();
    h.restate(h.found(End::Client, Some(front), "10.77.0.31:40001", "10.77.0.31:7002", None));
    h.checkpoint_end(id, &[("conn", 1)]);
    h.at(30.0).scan();
    h.at(40.0).scan();
    let g = graph(&Evidence { records: &deliver(h.records()), associations: &[] }, h.wall(35.0), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() });
    assert_eq!(g.edges.iter().map(|e| (e.connections, e.possible)).collect::<Vec<_>>(), vec![(1, 0)]);
}

#[test]
fn a_holder_that_was_in_two_workloads_on_either_side_of_a_connection_leaves_both() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(20.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    // The same process, in another unit's cgroup by the next scan.
    h.at(30.0).scan();
    h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/b.service"));
    h.at(40.0).scan();
    let g = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Candidates(vec![key(&h, "a.service"), key(&h, "b.service")]), 1, ServerBasis::Candidates)]);
}

#[test]
fn a_socket_found_in_one_processs_hands_and_later_in_anothers_was_held_by_the_first_when_found() {
    let mut h = Host::new(1);
    let (_, a, _) = three(&mut h);
    h.see(h.process(300, 2, "/usr/bin/b", "/system.slice/b.service"));
    let Object::Conn(first) = h.found(End::Server, Some(a), "10.77.0.31:7002", "10.77.0.40:40001", None) else { unreachable!() };
    let mut later = first.clone();
    later.process = Some(h.pkey(300, 2));
    h.see(Object::Conn(first));
    h.at(20.0).scan();
    h.see(Object::Conn(later));
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    assert_eq!(edges(&g), vec![(Party::Address(sa("10.77.0.40:0")), unit(&h, "a.service"), 1, ServerBasis::HeldAtDiscovery)]);
}

#[test]
fn the_dump_taken_at_start_says_nothing_about_a_connection_the_first_scan_did_not_find() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
    h.at(20.0).scan();
    // First found by the second scan, and carrying a backend from the dump all the same.
    h.see(h.found(End::Client, Some(front), "10.77.0.31:40001", "10.96.0.10:80", Some("10.77.0.31:7002")));
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), Party::Address(sa("10.96.0.10:80")), 1, ServerBasis::Address)]);
}

#[test]
fn a_cut_holder_list_with_only_the_manager_in_it_and_a_unit_file_of_the_other_family_decide_nothing() {
    let story = |cut: bool, file: &str| {
        let mut h = Host::new(1);
        h.at(10.0).scan();
        h.see(h.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
        h.see(h.process(100, 1, "/usr/bin/probe", "/system.slice/probe.service"));
        let Object::Listener(mut l) = h.listener(20, "0.0.0.0:22", &["192.0.2.8:22"], &[h.pkey(1, 0)]) else { unreachable!() };
        l.holders_complete = !cut;
        h.see(Object::Listener(l));
        h.see(h.socket_unit("/etc/systemd/system/ssh.socket", &[file], None, false));
        h.at(15.0);
        h.opened(1, Some(h.pkey(100, 1)), "192.0.2.8:40001", "192.0.2.8:22");
        h.at(20.0).scan();
        h.at(30.0).scan();
        let g = now(&deliver(h.records()), h.wall(25.0));
        (h, g)
    };
    let socket = |h: &Host, hint: Option<&str>| Party::ManagerSocket { authority: format!("host:{}", h.producer), addr: sa("0.0.0.0:22"), unit_hint: hint.map(str::to_string) };
    let (h, g) = story(false, "0.0.0.0:22");
    assert_eq!(edges(&g)[0].1, socket(&h, Some("ssh")));
    let (_, g) = story(true, "0.0.0.0:22");
    assert_eq!(edges(&g)[0].1, Party::Holders(vec![]), "the list was cut: something else may hold it too");
    let (h, g) = story(false, "[::]:22");
    assert_eq!(edges(&g)[0].1, socket(&h, None), "a file for every IPv6 address is not this socket's");
}

#[test]
fn one_hosts_records_stopping_does_not_end_a_connection_the_other_host_still_sees() {
    let (mut a, mut b) = (Host::new(1), Host::new(2));
    a.at(9.0).scan();
    a.see(a.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    a.at(10.0);
    a.opened(1, Some(a.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.32:7002");
    a.at(20.0).heartbeat();
    b.at(9.0).scan();
    b.see(b.process(200, 1, "/usr/bin/mid", "/system.slice/mid.service"));
    b.at(10.0);
    b.accepted(9, Some(b.pkey(200, 1)), "10.77.0.32:7002", "10.77.0.31:40001");
    b.at(60.0).closed(9, "10.77.0.32:7002", "10.77.0.31:40001");
    b.at(70.0).scan();
    let mut records = a.records();
    records.extend(b.records());
    let stored = deliver(records);
    let at = |v: u64| graph(&Evidence { records: &stored, associations: &[] }, T0 + v * S, u64::MAX, &Rules { lookback_ns: S, ..Rules::default() });
    assert_eq!(edges(&at(50)), vec![(unit(&a, "front.service"), unit(&b, "mid.service"), 1, ServerBasis::Accepted)], "the server saw it open until 60 s");
    assert_eq!(edges(&at(65)), vec![]);
}

#[test]
fn a_close_seen_by_a_later_run_ends_a_connection_an_earlier_run_only_found() {
    let mut h = Host::new(1);
    let (front, _, _) = three(&mut h);
    h.see(h.row(7, End::Client, Some(front), "10.77.0.31:40001", "10.77.0.99:7002"));
    h.at(20.0).heartbeat();
    h.restart();
    h.at(50.0).closed(7, "10.77.0.31:40001", "10.77.0.99:7002");
    h.at(60.0).scan();
    let stored = deliver(h.records());
    let at = |v: f64| graph(&Evidence { records: &stored, associations: &[] }, h.wall(v), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() }).edges.len();
    assert_eq!((at(50.5), at(55.0)), (1, 0), "open until its close at 50 s, which proves it outlived the first run");
}

#[test]
fn a_disappearance_reported_from_a_scan_that_did_not_cover_the_namespace_ends_nothing() {
    let mut h = Host::new(1);
    let (front, _, _) = three(&mut h);
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.99:7002");
    h.at(20.0).scan();
    h.at(40.0).scan_with(&[Scope::Sockets { netns: 1 }]);
    h.vanished(1, "10.77.0.31:40001", "10.77.0.99:7002", 2);
    h.at(50.0).heartbeat();
    let g = graph(&Evidence { records: &deliver(h.records()), associations: &[] }, h.wall(45.0), u64::MAX, &Rules { lookback_ns: S, ..Rules::default() });
    assert_eq!(g.edges.len(), 1, "the agent should not have written it, and it is not believed");
}

#[test]
fn a_loopback_socket_on_a_machine_that_shares_the_enrolment_is_not_this_machines() {
    let mut original = Host::new(1);
    let mut clone = original.second_agent();
    clone.boot_id = "boot-of-the-clone".into();
    original.at(10.0).scan();
    original.see(original.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    original.at(15.0);
    original.opened(1, Some(original.pkey(100, 1)), "127.0.0.1:40001", "127.0.0.1:6379");
    original.at(20.0).scan();
    clone.at(10.0).scan();
    clone.see(clone.process(200, 1, "/usr/bin/redis-server", "/system.slice/redis-server.service"));
    clone.see(clone.listener(11, "127.0.0.1:6379", &["127.0.0.1:6379"], &[clone.pkey(200, 1)]));
    clone.at(20.0).scan();
    let mut records = original.records();
    records.extend(clone.records());
    let g = now(&deliver(records), original.wall(18.0));
    assert_eq!(edges(&g), vec![(unit(&original, "front.service"), Party::Address(sa("127.0.0.1:6379")), 1, ServerBasis::Address)]);
}

#[test]
fn an_end_found_after_the_other_had_closed_is_another_connection() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    h.at(13.0).closed(1, "10.77.0.31:40001", "10.77.0.31:7002");
    // Seven seconds after that close, a scan finds a server end on the mirrored addresses.
    h.at(20.0).scan();
    h.see(h.found(End::Server, Some(a), "10.77.0.31:7002", "10.77.0.31:40001", None));
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    assert_eq!(g.edges.len(), 2, "the two were never open at the same time: {:?}", edges(&g));
}

// ---- What the agent's connection records need from the resolver.

#[test]
fn an_end_of_unknown_direction_is_the_client_of_the_server_end_that_mirrors_it() {
    // Both ends of a connection that was open before the agent started, found by one scan.
    // The server end is known as one because its port is listened on. The other is not known as anything.
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.see(h.found(End::Unknown, Some(front), "10.77.0.31:40001", "10.77.0.31:7002", None));
    h.see(h.found(End::Server, Some(a), "10.77.0.31:7002", "10.77.0.31:40001", None));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::HeldAtDiscovery)], "one connection, counted once");
    assert!(g.edges[0].direction_known, "the other end is a server end, so this one is the client");
}

#[test]
fn a_connection_still_open_when_one_run_stopped_and_found_by_the_next_runs_first_scan_is_one_connection() {
    let story = |found_in_scan: u64| {
        let mut h = Host::new(1);
        let (front, a, _) = three(&mut h);
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a)));
        h.at(12.0).opened(7, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7002");
        h.at(20.0).scan();
        h.at(25.0).heartbeat();
        h.restart();
        // The new run cannot read the kernel's identity for sockets, so its row has none.
        h.at(60.0).scan();
        h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
        h.see(h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"));
        h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], &[a]));
        let row = h.found(End::Unknown, Some(front), "10.77.0.31:40001", "10.77.0.31:7002", None);
        if found_in_scan == 1 {
            h.see(row.clone());
        }
        h.at(70.0).scan();
        if found_in_scan == 2 {
            let Object::Conn(mut later) = row else { unreachable!() };
            later.key.first_scan = 2;
            h.see(Object::Conn(later));
        }
        h.at(80.0).scan();
        let g = now(&deliver(h.records()), h.wall(75.0));
        g.edges.iter().map(|e| (e.connections, e.basis)).collect::<Vec<_>>()
    };
    assert_eq!(story(1), vec![(1, ServerBasis::Listener)], "the same addresses, open when the last run stopped and open when this one first looked");
    // First found by a later scan, it opened while this run was watching and no event said so.
    // That is another connection, and the earlier one is as far as the first run saw it.
    assert_eq!(story(2).len(), 2);
}

// With Accept=yes, a short-lived child can accept a socket while still running the manager's program.
#[test]
fn an_accept_by_a_child_of_the_service_manager_is_the_manager_accepting() {
  // The child lives a few milliseconds. Sometimes the agent reads it in time and sometimes not.
  for child_was_read in [true, false] {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
    h.see(h.process(100, 1, "/usr/bin/probe", "/system.slice/probe.service"));
    h.see(h.socket_unit("/etc/systemd/system/echo.socket", &["0.0.0.0:7030"], None, true));
    h.see(h.listener(20, "0.0.0.0:7030", &["10.77.0.31:7030"], &[h.pkey(1, 0)]));
    h.at(15.0);
    // The child, read when the event named it: the manager's program, and no unit of its own yet.
    if child_was_read {
        h.emit(Body::Seen(Seen { scan: 0, restated: false, object: h.process(500, 15, "/usr/lib/systemd/systemd", "/system.slice") }));
    }
    h.opened(1, Some(h.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.31:7030");
    h.accepted(2, Some(h.pkey(500, 15)), "10.77.0.31:7030", "10.77.0.31:40001");
    h.at(20.0).scan();
    h.at(30.0).scan();
    let g = now(&deliver(h.records()), h.wall(25.0));
    let socket = Party::ManagerSocket { authority: format!("host:{}", h.producer), addr: sa("0.0.0.0:7030"), unit_hint: Some("echo@".into()) };
    // Not read, it is a process nobody can name. Only a holder of the listening socket can
    // accept on it, and the socket's one holder is the service manager.
    assert_eq!(edges(&g), vec![(unit(&h, "probe.service"), socket, 1, ServerBasis::Listener)], "child read in time: {child_was_read}");
  }
}

// `k3s kubectl` in a user session runs the same executable as the node agent.
#[test]
fn the_node_agents_program_run_by_someone_else_is_not_the_node_agent() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(50, 1, "/usr/local/bin/k3s", "/system.slice/k3s.service"));
    h.see(h.process(60, 5, "/usr/local/bin/k3s", "/user.slice/user-1000.slice/session-7.scope"));
    h.at(15.0);
    h.opened(1, Some(h.pkey(50, 1)), "10.74.1.10:45101", "10.74.1.18:7370");
    h.opened(2, Some(h.pkey(60, 5)), "127.0.0.1:40002", "127.0.0.1:7443");
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(18.0));
    let classes: Vec<(Party, Class)> = g.edges.iter().map(|e| (e.client.clone(), e.class)).collect();
    assert_eq!(classes, vec![(unit(&h, "k3s.service"), Class::NodeAgent), (unit(&h, "session-7.scope"), Class::Ordinary)]);
}

#[test]
fn on_one_host_a_connection_can_wait_seconds_to_be_accepted_and_is_still_one_connection() {
    let mut h = Host::new(1);
    let (front, a, _) = three(&mut h);
    h.at(12.0).opened(1, Some(front), "10.77.0.31:40001", "10.77.0.31:7002");
    // The program is busy. It takes the connection from its queue three seconds later.
    h.at(15.0).accepted(2, Some(a), "10.77.0.31:7002", "10.77.0.31:40001");
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(18.0));
    assert_eq!(edges(&g), vec![(unit(&h, "front.service"), unit(&h, "a.service"), 1, ServerBasis::Accepted)]);
}

#[test]
fn two_identities_on_one_pair_of_addresses_are_two_connections_after_a_checkpoint() {
    // The first close arrives after a second accept on the same addresses.
    let mut h = Host::new(1);
    let (_front, a, _) = three(&mut h);
    h.see(h.listener(11, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a)));
    h.at(10.0).accepted(1, Some(a.clone()), "10.77.0.31:7002", "10.77.0.50:40001");
    let mut t = 20.0;
    while t < 1_200.0 {
        h.at(t).scan();
        if (t as u64).is_multiple_of(300) {
            let row = h.open_row(1, End::Server, Some(a.clone()), "10.77.0.31:7002", "10.77.0.50:40001", 10.0, 1, None);
            let (process, scan) = (h.process(200, 1, "/usr/bin/a", "/system.slice/a.service"), h.current_scan());
            h.at(t + 1.0).checkpoint(vec![(process, scan), (row, scan)]);
        }
        t += 10.0;
    }
    h.at(1_200.0).accepted(2, Some(a.clone()), "10.77.0.31:7002", "10.77.0.50:40001");
    // The first one's close, stamped before the second was accepted, written after it.
    h.at(1_199.0).closed(1, "10.77.0.31:7002", "10.77.0.50:40001");
    h.at(1_210.0).scan();
    let stored = deliver(h.records());
    let g = graph(&Evidence { records: &stored, associations: &[] }, h.wall(1_205.0), u64::MAX, &Rules { lookback_ns: 100 * S, ..Rules::default() });
    // Both accepted by a.service: one edge, two connections, neither of unknown direction.
    assert_eq!(g.edges.iter().map(|e| (e.server.clone(), e.connections + e.possible, e.basis, e.direction_known)).collect::<Vec<_>>(), vec![(unit(&h, "a.service"), 2, ServerBasis::Accepted, true)], "{:?}", g.edges);
}

#[test]
fn a_connection_known_from_a_checkpoint_ends_when_a_later_whole_checkpoint_leaves_it_out() {
    // A complete checkpoint omits a forgotten connection even when no close arrives.
    let mut h = Host::new(1);
    let (front, _a, _) = three(&mut h);
    h.at(10.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.32:7002");
    let mut t = 20.0;
    while t < 720.0 {
        h.at(t).scan();
        let (process, scan) = (h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"), h.current_scan());
        if t == 500.0 {
            let row = h.open_row(1, End::Client, Some(front.clone()), "10.77.0.31:40001", "10.77.0.32:7002", 10.0, 1, None);
            h.at(t + 1.0).checkpoint(vec![(process, scan), (row, scan)]);
        } else if t == 600.0 {
            h.at(t + 1.0).checkpoint(vec![(process, scan)]);
        }
        t += 10.0;
    }
    let stored = deliver(h.records());
    let g = graph(&Evidence { records: &stored, associations: &[] }, h.wall(700.0), u64::MAX, &Rules { lookback_ns: 30 * S, ..Rules::default() });
    assert!(g.edges.is_empty(), "{:?}", g.edges);
}

//! Workload and socket attribution on a lab node that runs orchard pods and systemd services.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::testkit::graph;

struct Fixture {
    h: Host,
    g: Graph,
}

fn k8s(h: &Host, namespace: &str, name: &str) -> Party {
    Party::Workload(WorkloadKey { authority: format!("host:{}", h.producer), kind: WorkloadKind::K8s, namespace: namespace.into(), name: name.into() })
}

fn unit(h: &Host, name: &str) -> Party {
    Party::Workload(WorkloadKey { authority: format!("host:{}", h.producer), kind: WorkloadKind::Unit, namespace: "-".into(), name: name.into() })
}

/// A pod's one process, with its container described from the kubelet's log directory.
fn pod(h: &mut Host, pid: u32, exe: &str, id: char, pod: &str, namespace: &str, container: &str, ip: &str, port: u16) -> ProcessKey {
    let Object::Process(mut p) = h.contained(pid, 1, exe, &cid(id), true) else { unreachable!() };
    p.netns = 5_000 + u64::from(pid);
    h.see(h.pod_container(&cid(id), pod, namespace, container));
    h.see(Object::Process(p.clone()));
    let Object::Listener(mut l) = h.listener(u64::from(pid), &format!("0.0.0.0:{port}"), &[&format!("{ip}:{port}")], &[p.key.clone()]) else { unreachable!() };
    l.key.netns = p.netns;
    h.see(Object::Listener(l));
    p.key
}

fn mixed_host() -> Fixture {
    let mut h = Host::new(12);
    h.at(10.0).scan();
    // The service manager, holding the sockets of two units that have not been started.
    h.see(h.process(1, 0, "/usr/lib/systemd/systemd", "/init.scope"));
    h.see(h.socket_unit("/usr/lib/systemd/system/notify.socket", &["0.0.0.0:7311"], None, false));
    h.see(h.socket_unit("/usr/lib/systemd/system/relay.socket", &["0.0.0.0:7312"], Some("relay.service"), false));
    h.see(h.listener(7311, "0.0.0.0:7311", &["192.0.2.31:7311"], &[h.pkey(1, 0)]));
    h.see(h.listener(7312, "0.0.0.0:7312", &["192.0.2.31:7312"], &[h.pkey(1, 0)]));
    // Plain units on the host.
    h.see(h.process(50, 1, "/usr/local/bin/k3s", "/system.slice/k3s.service"));
    h.see(h.process(60, 1, "/usr/bin/queue", "/system.slice/queue.service"));
    h.see(h.listener(7360, "127.0.0.1:7360", &["127.0.0.1:7360"], &[h.pkey(60, 1)]));
    h.see(h.process(70, 1, "/usr/bin/lab-shell", "/user.slice/user-1200.slice/session-12.scope"));
    // The catalog and ledger pods mount no service-account token.
    let api = pod(&mut h, 100, "/opt/orchard/bin/api", 'a', "api-674bd58cc-h7q2p", "orchard", "api", "10.74.1.68", 7330);
    pod(&mut h, 110, "/bin/catalog", 'b', "catalog-74975b6d84-z7mqv", "orchard", "catalog", "10.74.1.19", 7340);
    pod(&mut h, 120, "/opt/orchard/bin/ledger", 'c', "ledger-58c6dbb794-q6g4t", "orchard", "ledger", "10.74.1.18", 7342);
    pod(&mut h, 130, "/usr/local/bin/queue", 'd', "batch-queue-84bdc5576b-p4q8m", "jobs", "queue", "10.74.1.29", 7360);
    pod(&mut h, 140, "/node-stats", 'e', "node-stats-7c8bbdd658-v4q9m", "kube-system", "node-stats", "10.74.1.39", 7350);
    // The web process and its nginx sidecar share a network namespace.
    let Object::Process(mut node) = h.contained(150, 1, "/usr/local/bin/node", &cid('f'), true) else { unreachable!() };
    let Object::Process(mut nginx) = h.contained(151, 1, "/usr/sbin/nginx", &cid('9'), true) else { unreachable!() };
    (node.netns, nginx.netns) = (6_000, 6_000);
    h.see(h.pod_container(&cid('f'), "web-ui-5c8bb4d77-r8q2j", "orchard", "frontend"));
    h.see(h.pod_container(&cid('9'), "web-ui-5c8bb4d77-r8q2j", "orchard", "static"));
    h.see(Object::Process(node));
    h.see(Object::Process(nginx));
    // The startup scan finds an API connection to the ledger through its Service address.
    h.see(h.found(End::Client, Some(api.clone()), "10.74.1.68:47102", "10.75.3.60:7342", Some("10.74.1.18:7342")));

    h.at(15.0);
    h.opened(1, Some(api.clone()), "10.74.1.68:47103", "10.74.1.19:7340");
    // One k3s process: a health check of node-stats, and an API call to it. Same address.
    h.at(16.0);
    h.opened(2, Some(h.pkey(50, 1)), "10.74.1.10:47104", "10.74.1.39:7350");
    h.at(17.0);
    h.opened(3, Some(h.pkey(50, 1)), "10.74.1.10:47105", "10.74.1.39:7350");
    // The operator's shell reaches both sockets the service manager holds.
    h.at(18.0);
    h.opened(4, Some(h.pkey(70, 1)), "192.0.2.31:47106", "192.0.2.31:7311");
    h.opened(5, Some(h.pkey(70, 1)), "192.0.2.31:47107", "192.0.2.31:7312");
    // The host's queue listens on loopback only. The shell on the host reaches it there.
    h.opened(6, Some(h.pkey(70, 1)), "127.0.0.1:47108", "127.0.0.1:7360");
    h.at(20.0).scan();
    h.at(30.0).scan();
    h.at(40.0).scan();
    let g = graph(&Evidence { records: &deliver(h.records()), associations: &[] }, h.wall(35.0), u64::MAX, &Rules::default());
    Fixture { h, g }
}

fn workload<'a>(f: &'a Fixture, name: &str) -> &'a Workload {
    f.g.workloads.iter().find(|w| w.key.name == name).unwrap_or_else(|| panic!("no workload named {name}: {:?}", f.g.workloads.iter().map(|w| &w.key.name).collect::<Vec<_>>()))
}

fn edge<'a>(f: &'a Fixture, client: &Party, server: &Party) -> &'a Edge {
    f.g.edges.iter().find(|e| &e.client == client && &e.server == server).unwrap_or_else(|| panic!("no edge {client:?} -> {server:?} among {:#?}", f.g.edges))
}

#[test]
fn a_pod_without_a_service_account_token_has_its_namespace() {
    let f = mixed_host();
    for name in ["catalog", "ledger"] {
        assert_eq!((workload(&f, name).key.kind, workload(&f, name).key.namespace.as_str()), (WorkloadKind::K8s, "orchard"), "{name}");
    }
}

#[test]
fn the_frontends_nginx_is_part_of_the_frontend_and_told_apart_inside_it() {
    let f = mixed_host();
    let w = workload(&f, "web-ui");
    assert_eq!(w.members.iter().map(|m| (m.process.pid, m.container.as_deref())).collect::<Vec<_>>(), vec![(150, Some("frontend")), (151, Some("static"))]);
    assert!(f.g.workloads.iter().all(|w| w.key.name != "nginx"), "nothing in a container is named after its program");
}

#[test]
fn a_health_check_and_an_api_call_from_one_k3s_process_are_both_on_the_map() {
    let f = mixed_host();
    let e = edge(&f, &unit(&f.h, "k3s.service"), &k8s(&f.h, "kube-system", "node-stats"));
    assert_eq!((e.connections, e.class), (2, Class::NodeAgent));
    // An ordinary dependency is not in that class.
    assert_eq!(edge(&f, &k8s(&f.h, "orchard", "api"), &k8s(&f.h, "orchard", "catalog")).class, Class::Ordinary);
}

// One process sighting remains valid across complete scans that report no changes.
#[test]
fn a_service_stated_once_is_there_through_every_scan_that_says_nothing_new() {
    let mut f = mixed_host();
    let stated = f.h.records().iter().filter(|r| matches!(&r.body, Body::Seen(s) if matches!(&s.object, Object::Process(p) if p.key.pid == 110))).count();
    assert_eq!(stated, 1, "the fixture has four scans and one statement");
    assert_eq!(workload(&f, "catalog").members[0].presence, Presence::Present);
}

#[test]
fn a_connection_that_was_open_before_the_agent_started_reaches_its_translated_backend() {
    let f = mixed_host();
    let e = edge(&f, &k8s(&f.h, "orchard", "api"), &k8s(&f.h, "orchard", "ledger"));
    // The backend is from the tracker's table at start. Who accepted it, before the agent ran,
    // nobody saw: the answer is the socket listening there when the connection was found.
    assert_eq!((e.connections, e.basis), (1, ServerBasis::ListenerAtDiscovery));
}

#[test]
fn the_two_ports_the_service_manager_holds_are_two_sockets_and_not_a_service_called_systemd() {
    let f = mixed_host();
    let shell = unit(&f.h, "session-12.scope");
    let socket = |port: u16, hint: &str| Party::ManagerSocket { authority: format!("host:{}", f.h.producer), addr: sa(&format!("0.0.0.0:{port}")), unit_hint: Some(hint.to_string()) };
    assert_eq!(edge(&f, &shell, &socket(7311, "notify")).connections, 1);
    assert_eq!(edge(&f, &shell, &socket(7312, "relay")).connections, 1);
    assert!(f.g.edges.iter().all(|e| e.server != unit(&f.h, "init.scope")), "no connection is drawn to the service manager as if it served it");
}

#[test]
fn the_hosts_queue_and_the_pods_queue_are_two_things_and_a_loopback_call_reaches_the_hosts() {
    let f = mixed_host();
    assert_eq!(workload(&f, "queue.service").key.kind, WorkloadKind::Unit);
    assert_eq!((workload(&f, "batch-queue").key.kind, workload(&f, "batch-queue").key.namespace.as_str()), (WorkloadKind::K8s, "jobs"));
    assert_eq!(edge(&f, &unit(&f.h, "session-12.scope"), &unit(&f.h, "queue.service")).connections, 1);
}

#[test]
fn the_whole_answer_is_the_same_when_asked_again() {
    assert_eq!(mixed_host().g, mixed_host().g);
}

#[test]
fn the_map_has_these_connections_and_no_others() {
    let f = mixed_host();
    let h = &f.h;
    let shell = unit(h, "session-12.scope");
    let socket = |port: u16, hint: &str| Party::ManagerSocket { authority: format!("host:{}", h.producer), addr: sa(&format!("0.0.0.0:{port}")), unit_hint: Some(hint.to_string()) };
    let whole: Vec<(Party, Party, u32, u32, Class, ServerBasis)> = f.g.edges.iter().map(|e| (e.client.clone(), e.server.clone(), e.connections, e.possible, e.class, e.basis)).collect();
    assert_eq!(
        whole,
        vec![
            (k8s(h, "orchard", "api"), k8s(h, "orchard", "catalog"), 1, 0, Class::Ordinary, ServerBasis::Listener),
            (k8s(h, "orchard", "api"), k8s(h, "orchard", "ledger"), 1, 0, Class::Ordinary, ServerBasis::ListenerAtDiscovery),
            (unit(h, "k3s.service"), k8s(h, "kube-system", "node-stats"), 2, 0, Class::NodeAgent, ServerBasis::Listener),
            (shell.clone(), unit(h, "queue.service"), 1, 0, Class::Ordinary, ServerBasis::Listener),
            (shell.clone(), socket(7311, "notify"), 1, 0, Class::Ordinary, ServerBasis::Listener),
            (shell, socket(7312, "relay"), 1, 0, Class::Ordinary, ServerBasis::Listener),
        ]
    );
}

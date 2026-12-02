//! Listening sockets at V by K: where, in which namespace, held by whom and which workload that
//! is, from the records within reach of V, the same as the map is made from.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;

fn at(stored: &[Stored], v: u64) -> Listening {
    let ranges = window::ranges(&window::Marks::from_records(stored, u64::MAX), v, &Rules::default());
    listening_in(&Evidence { records: stored, associations: &[] }, &ranges, v, u64::MAX, &Rules::default())
}

fn workloads(l: &ListenerView) -> Vec<String> {
    let mut names: Vec<String> = l.holders.iter().filter_map(|h| h.workload.as_ref().map(|w| w.name.clone())).collect();
    names.sort();
    names
}

/// a.service and b.service, each a process of its own.
fn two(h: &mut Host) -> (ProcessKey, ProcessKey) {
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/a", "/system.slice/a.service"));
    h.see(h.process(200, 1, "/usr/bin/b", "/system.slice/b.service"));
    (h.pkey(100, 1), h.pkey(200, 1))
}

#[test]
fn a_socket_held_by_two_workloads_names_both() {
    let mut h = Host::new(1);
    let (a, b) = two(&mut h);
    h.see(h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], &[a, b]));
    h.at(20.0).scan();
    let l = at(&deliver(h.records()), h.wall(15.0));
    assert_eq!(l.listeners.len(), 1);
    assert_eq!(workloads(&l.listeners[0]), vec!["a.service", "b.service"]);
    assert_eq!(l.listeners[0].bind.port, 7001);
    assert!(l.listeners[0].holders_complete);
}

#[test]
fn a_socket_handed_from_one_holder_to_another_is_one_socket_with_its_holders_at_each_time() {
    let mut h = Host::new(1);
    let (a, b) = two(&mut h);
    let socket = h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], std::slice::from_ref(&a));
    h.see(socket.clone());
    h.at(20.0).scan();
    // The same socket, by its key, now held by b alone: a handed it on without closing it.
    let Object::Listener(mut handed) = socket else { unreachable!() };
    handed.holders = vec![b];
    h.at(30.0).scan();
    h.see(Object::Listener(handed));
    h.at(40.0).scan();
    let stored = deliver(h.records());
    let (before, after) = (at(&stored, h.wall(15.0)), at(&stored, h.wall(35.0)));
    assert_eq!(before.listeners[0].id, after.listeners[0].id, "one socket");
    assert_eq!(workloads(&before.listeners[0]), vec!["a.service"]);
    assert_eq!(workloads(&after.listeners[0]), vec!["b.service"]);
}

#[test]
fn a_port_given_up_and_taken_by_another_service_is_another_socket() {
    let mut h = Host::new(1);
    let (a, b) = two(&mut h);
    let first = h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], std::slice::from_ref(&a));
    h.see(first.clone());
    h.at(20.0).scan();
    // a gives the port up; b binds a socket of its own to it.
    h.at(30.0).scan();
    h.unsee(&first, 1);
    h.see(h.listener(12, "0.0.0.0:7001", &["10.77.0.31:7001"], std::slice::from_ref(&b)));
    h.at(40.0).scan();
    h.at(50.0).scan();
    let stored = deliver(h.records());
    let (before, after) = (at(&stored, h.wall(15.0)), at(&stored, h.wall(45.0)));
    assert_ne!(before.listeners.iter().find(|l| l.bind.port == 7001).unwrap().id, after.listeners.iter().find(|l| l.bind.port == 7001 && l.presence == Presence::Present).unwrap().id);
    assert!(after.listeners.iter().filter(|l| l.presence == Presence::Present).all(|l| workloads(l) == vec!["b.service"]));
}

#[test]
fn a_socket_units_address_is_given_as_a_hint_not_a_holder() {
    let mut h = Host::new(1);
    let (a, _) = two(&mut h);
    h.see(h.socket_unit("/etc/systemd/system/a.socket", &["0.0.0.0:7001"], Some("a.service"), false));
    h.see(h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], &[a]));
    h.at(20.0).scan();
    let l = at(&deliver(h.records()), h.wall(15.0));
    assert_eq!(l.listeners[0].socket_unit.as_deref(), Some("a.service"));
    assert_eq!(l.listeners[0].holders.len(), 1);
}

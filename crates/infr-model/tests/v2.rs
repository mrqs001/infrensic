//! The version 2 records: IDs that cannot be imitated, and a line format that round-trips.

use std::collections::BTreeMap;

use infr_model::SockAddr;
use infr_model::v2::*;

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn producer() -> Id128 {
    Id128(0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f)
}

fn process_key() -> ProcessKey {
    ProcessKey { boot_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(), pid: 2048, start_ticks: 12_345_600 }
}

#[test]
fn an_id_is_the_same_bytes_in_every_implementation() {
    // Computed independently: SHA-256 over length-prefixed, typed fields, first 16 bytes.
    assert_eq!(process_key().id(producer()).to_string(), "f7790a6aebd5adbae441ffb7dbc0756d");
    assert_eq!(IdBuilder::new("x").finish().to_string(), "e742abc7c8651d42db9d6572cba14b1c");
}

#[test]
fn an_id_reads_back_from_its_text_and_refuses_anything_else() {
    let id = process_key().id(producer());
    let text = serde_json::to_string(&id).unwrap();
    assert_eq!(text.len(), 34, "32 hex digits in quotes");
    assert_eq!(serde_json::from_str::<Id128>(&text).unwrap(), id);
    assert!(serde_json::from_str::<Id128>("\"abc\"").is_err());
    assert!(serde_json::from_str::<Id128>(&format!("\"{}\"", "g".repeat(32))).is_err());
}

#[test]
fn a_component_cannot_imitate_another_key() {
    // With fields joined by a separator, these two would be the same text.
    let a = ContainerKey { runtime: Runtime::Docker, store: "/var/lib/docker".into(), id: "ab/cd".into() };
    let b = ContainerKey { runtime: Runtime::Docker, store: "/var/lib/docker/ab".into(), id: "cd".into() };
    assert_ne!(a.id(producer()), b.id(producer()));
    // A number and the same digits as text differ too.
    assert_ne!(IdBuilder::new("k").num("n", 7).finish(), IdBuilder::new("k").text("n", "7").finish());
    // And the kind is part of the ID.
    assert_ne!(IdBuilder::new("process").num("n", 7).finish(), IdBuilder::new("listener").num("n", 7).finish());
}

#[test]
fn the_same_key_on_two_producers_is_two_objects() {
    assert_ne!(process_key().id(producer()), process_key().id(Id128(1)));
}

#[test]
fn a_listener_and_a_scanned_connection_belong_to_their_epoch_and_a_process_does_not() {
    let (e1, e2) = (Id128(10), Id128(11));
    let listener = ListenerKey { boot_id: "b".into(), netns: 1, inode: 9, first_scan: 3 };
    assert_ne!(listener.id(producer(), e1), listener.id(producer(), e2));
    let conn = ScannedConnKey { first_scan: 3, netns: 1, local: sa("10.0.0.1:40000"), remote: sa("10.0.0.2:5432") };
    assert_ne!(conn.id(producer(), e1), conn.id(producer(), e2));
    let object = Object::Process(process_state());
    assert_eq!(object.id(producer(), e1), object.id(producer(), e2), "a process outlives the agent's run");
}

fn process_state() -> ProcessState {
    ProcessState {
        key: process_key(),
        start_boot_ns: 123_456_000_000_000,
        start_uncertain: false,
        exe: "/bin/catalog".into(),
        comm: "catalog".into(),
        uid: 1200,
        cgroup: "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod5abc.slice/cri-containerd-ca7e.scope".into(),
        netns: 4_100_000_027,
        host_netns: false,
        container_id: Some("ca7e".repeat(16)),
        published: vec![Published { source: "env:OTEL_SERVICE_NAME".into(), name: "search".into() }],
    }
}

fn envelope(seq: u64, body: Body) -> Record {
    Record { v: V2, producer: producer(), epoch: Id128(77), seq, boot_id: "boot-1".into(), boot_ns: 5_000_000_000 + seq, wall_ns: 1_800_000_000_000_000_000 + seq, body }
}

fn every_kind() -> Vec<Record> {
    let container = ContainerState {
        key: ContainerKey { runtime: Runtime::Containerd, store: "/var/log/containers".into(), id: "ca7e".repeat(16) },
        name: None,
        pod: Some(PodRef { name: "catalog-74975b6d84-z7mqv".into(), namespace: "orchard".into(), uid: Some("5abc1234-5678-4abc-8123-456789abcdef".into()) }),
        container_name: Some("catalog".into()),
        compose: None,
    };
    let listener = ListenerState {
        key: ListenerKey { boot_id: "boot-1".into(), netns: 1, inode: 9, first_scan: 1 },
        bind: sa("0.0.0.0:7322"),
        v6only: None,
        addresses: vec![sa("192.0.2.31:7322"), sa("127.0.0.1:7322")],
        holders: vec![ProcessKey { boot_id: "boot-1".into(), pid: 1, start_ticks: 1 }],
        holders_complete: true,
    };
    let unit = SocketUnitState { key: SocketUnitKey { path: "/usr/lib/systemd/system/catalog.socket".into() }, listen: vec![sa("0.0.0.0:7322")], service: None, accept: false };
    let conn = ScannedConnState {
        key: ScannedConnKey { first_scan: 1, netns: 1, local: sa("10.74.1.70:47102"), remote: sa("10.75.3.241:7340") },
        occurrence: Some(4_321_000_000_000_027),
        tcp_state: "established".into(),
        end: End::Unknown,
        process: Some(process_key()),
        translation: Some(Translation { backend: sa("10.74.1.19:7340"), source: TranslationSource::StartupDump }),
        opened: None,
    };
    let event = ConnEvent {
        occurrence: 4_321_000_000_000_027,
        event: ConnEventKind::Opened,
        process: Some(process_key()),
        netns: 4_100_000_027,
        local: sa("10.74.1.70:47102"),
        peer: sa("10.75.3.241:7340"),
        requested: Some(sa("10.75.3.241:7340")),
        translation: Some(Translation { backend: sa("10.74.1.19:7340"), source: TranslationSource::Live }),
        vanished: None,
    };
    let vanished = ConnEvent { event: ConnEventKind::Vanished, vanished: Some(Vanished { last_seen_scan: 4, scan: 9 }), translation: None, requested: None, ..event.clone() };
    let seen = |object: Object| Body::Seen(Seen { scan: 1, restated: false, object });
    vec![
        envelope(0, Body::Producer(ProducerInfo { machine_id: "abcd".into(), hostname: "k3s-1".into(), kernel: "6.6.10-lab".into(), agent_version: "0.1.0".into() })),
        envelope(1, Body::Scan(Scan { id: 1, first_seq: 1, started_boot_ns: 5_000_000_000, ended_boot_ns: 5_040_000_000, scopes: vec![ScopeResult { scope: Scope::Processes, complete: true, reason: None }, ScopeResult { scope: Scope::Sockets { netns: 1 }, complete: true, reason: None }, ScopeResult { scope: Scope::Containers { store: "/var/lib/docker".into() }, complete: false, reason: Some("denied".into()) }] })),
        envelope(2, seen(Object::Process(process_state()))),
        envelope(3, seen(Object::Container(container))),
        envelope(4, seen(Object::Listener(listener))),
        envelope(5, seen(Object::SocketUnit(unit))),
        envelope(6, seen(Object::Conn(conn))),
        envelope(7, Body::Unseen(Unseen { scan: 9, object: ObjectKind::Process, scope: Scope::Processes, id: process_key().id(producer()), last_seen_scan: 4 })),
        envelope(8, Body::Conn(event)),
        envelope(9, Body::Conn(vanished)),
        envelope(10, Body::Coverage(Coverage { capabilities: vec![Capability { name: "translation_dump".into(), state: CapState::Degraded, reason: Some("module not loaded".into()) }] })),
        envelope(11, Body::Heartbeat(Heartbeat { last_complete_scan: Some(9) })),
        envelope(12, Body::Gap(Gap { from_seq: 20, to_seq: 29, kinds: BTreeMap::from([("conn".to_string(), 10)]) })),
        envelope(13, Body::CheckpointBegin(CheckpointBegin { id: 2, scan: 9 })),
        envelope(14, Body::CheckpointEnd(CheckpointEnd { id: 2, counts: BTreeMap::from([("process".to_string(), 74)]), truncated: false })),
        envelope(15, Body::Stopped),
    ]
}

#[test]
fn every_kind_of_record_survives_a_trip_through_a_line_of_json() {
    for record in every_kind() {
        let line = serde_json::to_string(&record).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(Record::parse(&line).unwrap(), record, "{line}");
    }
}

#[test]
fn a_line_says_its_kind_and_its_version_in_plain_fields() {
    let line = serde_json::to_string(&every_kind()[11]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((value["v"].as_u64(), value["kind"].as_str(), value["seq"].as_u64()), (Some(2), Some("heartbeat"), Some(11)));
    assert_eq!(value["producer"].as_str().map(str::len), Some(32));
}

#[test]
fn a_version_one_line_and_an_unknown_kind_are_refused_with_the_reason() {
    let v1 = r#"{"v":1,"kind":"stats","ts_ns":1}"#;
    assert!(Record::parse(v1).unwrap_err().contains("version 1"));
    let mut value = serde_json::to_value(&every_kind()[11]).unwrap();
    value["kind"] = "telepathy".into();
    assert!(Record::parse(&value.to_string()).is_err());
    value["kind"] = "heartbeat".into();
    value["v"] = 3.into();
    assert!(Record::parse(&value.to_string()).unwrap_err().contains("version 3"));
}

#[test]
fn an_address_written_in_two_forms_is_one_key() {
    // An IPv4 address inside an IPv6 one is read back as IPv4. The ID must not depend on which
    // form the producer happened to hold.
    let mapped: std::net::IpAddr = "::ffff:192.0.2.1".parse().unwrap();
    let raw = SockAddr { ip: mapped, port: 80 };
    let key = |local: SockAddr| ScannedConnKey { first_scan: 1, netns: 1, local, remote: sa("10.0.0.2:5432") };
    assert_eq!(key(raw).id(producer(), Id128(1)), key(sa("192.0.2.1:80")).id(producer(), Id128(1)));
}

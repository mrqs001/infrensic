use infr_model::*;

const MID: &str = "b0a1c2d3e4f5061728394a5b6c7d8e9f";
const BOOT: &str = "5f0c1e2d-3b4a-4c5d-8e9f-0a1b2c3d4e5f";

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn stats_with_queue_dropped(n: u64) -> AgentStats {
    AgentStats {
        ts_ns: 1,
        rss_kb: 2,
        cpu_ms_total: 3,
        bpf_map_bytes: 4,
        events_seen: 5,
        l7_raw_events: 6,
        kernel_dropped: 7,
        queue_dropped: n,
        output_dropped: 8,
        resolve_conflicts: 9,
        probes_attached: vec!["tracepoint/sock/inet_sock_set_state".into()],
        degraded: vec![],
        probe_missed: 0,
        probe_missed_by: vec![],
    }
}

#[test]
fn stats_written_before_skipped_runs_were_counted_still_parse() {
    let old = r#"{"v":1,"kind":"stats","ts_ns":1,"rss_kb":2,"cpu_ms_total":3,"bpf_map_bytes":4,"events_seen":5,"l7_raw_events":6,
        "kernel_dropped":7,"queue_dropped":0,"output_dropped":8,"resolve_conflicts":9,"probes_attached":[],"degraded":[]}"#;
    let Record::Stats(stats) = serde_json::from_str::<Record>(old).unwrap() else { panic!("not a stats record") };
    assert_eq!((stats.probe_missed, stats.probe_missed_by.len()), (0, 0));
}

fn conn() -> ConnRecord {
    ConnRecord {
        ts_ns: 1_700_000_000_000_000_000,
        host: EntityId::from_key(EntityKind::Host, &host_key(MID)),
        instance: EntityId::from_key(EntityKind::Instance, &instance_key(MID, BOOT, 4242, 918273)),
        pid: 4242,
        comm: "curl".into(),
        netns: 4026531840,
        sock_id: 77,
        role: Role::Client,
        event: ConnEvent::Open,
        local: sa("10.0.0.1:51234"),
        remote: sa("10.43.0.10:80"),
        requested: Some(sa("10.43.0.10:80")),
        resolved: Some(sa("10.42.1.7:7000")),
        resolved_by: Some(ResolvedBy::Conntrack),
        bytes_sent: 10,
        bytes_recv: 20,
        retransmits: 0,
        srtt_us: 150,
    }
}

fn conn_json_without(keys: &[&str]) -> String {
    let mut v = serde_json::to_value(conn()).unwrap();
    for k in keys {
        v.as_object_mut().unwrap().remove(*k);
    }
    v.to_string()
}

#[test]
fn entity_id_golden_vectors() {
    let id = |k, key: String| EntityId::from_key(k, &key).to_string();
    assert_eq!(id(EntityKind::Service, service_key("default", "shop", "checkout")), "9347b5ea5a760f2e");
    assert_eq!(id(EntityKind::Host, host_key(MID)), "6f68aa19ea7db3ed");
    assert_eq!(id(EntityKind::Instance, instance_key(MID, BOOT, 4242, 918273)), "d527a96c49b9f538");
}

#[test]
fn same_service_name_in_two_scopes_gets_two_ids() {
    let id = |s| EntityId::from_key(EntityKind::Service, &service_key(s, "shop", "checkout")).to_string();
    assert_eq!(id("prod-b"), "389f5242738abd28");
    assert_ne!(id("prod-b"), id("default"));
}

#[test]
fn reused_pid_with_new_start_time_is_a_new_instance() {
    let id = |t| EntityId::from_key(EntityKind::Instance, &instance_key(MID, BOOT, 4242, t)).to_string();
    assert_eq!(id(918999), "0f811555a163d85f");
    assert_ne!(id(918999), id(918273));
}

#[test]
fn entity_id_serialises_as_its_hex_string() {
    let id = EntityId::from_key(EntityKind::Host, &host_key(MID));
    assert_eq!(serde_json::to_string(&id).unwrap(), r#""6f68aa19ea7db3ed""#);
    assert_eq!(serde_json::from_str::<EntityId>(r#""6f68aa19ea7db3ed""#).unwrap(), id);
}

#[test]
fn ipv4_mapped_ipv6_equals_ipv4_after_a_json_round_trip() {
    let a: SockAddr = serde_json::from_str(r#"{"ip":"::ffff:10.0.0.5","port":5432}"#).unwrap();
    assert_eq!(a, SockAddr::new("10.0.0.5".parse().unwrap(), 5432));
    assert!(a.ip.is_ipv4());
}

#[test]
fn record_round_trips_with_kind_and_version() {
    let line = serde_json::to_string(&Record::Stats(stats_with_queue_dropped(5))).unwrap();
    assert!(line.contains(r#""kind":"stats""#) && line.contains(r#""v":1"#), "{line}");
    assert!(!line.contains('\n'));
    assert!(matches!(serde_json::from_str::<Record>(&line).unwrap(), Record::Stats(s) if s.queue_dropped == 5));
}

#[test]
fn unknown_schema_version_is_rejected() {
    let line = serde_json::to_string(&Record::Stats(stats_with_queue_dropped(5))).unwrap();
    let future = line.replace(r#""v":1"#, r#""v":99"#);
    assert_ne!(line, future);
    let err = serde_json::from_str::<Record>(&future).unwrap_err().to_string();
    assert!(err.contains("schema version 99"), "{err}");
}

#[test]
fn absent_optional_fields_stay_none() {
    let c: ConnRecord = serde_json::from_str(&conn_json_without(&["requested", "resolved", "resolved_by"])).unwrap();
    assert!(c.requested.is_none() && c.resolved.is_none() && c.resolved_by.is_none());
}

#[test]
fn conn_record_keeps_every_field_through_json() {
    let line = serde_json::to_string(&Record::Conn(conn())).unwrap();
    assert!(line.contains(r#""event":"open""#) && line.contains(r#""resolved_by":"conntrack""#), "{line}");
    match serde_json::from_str::<Record>(&line).unwrap() {
        Record::Conn(c) => assert_eq!(c, conn()),
        other => panic!("wrong kind: {other:?}"),
    }
}

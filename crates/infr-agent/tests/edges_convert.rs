use infr_agent::discovery::HostIdent;
use infr_agent::edges::{Clock, Converter};
use infr_bpf::edges::{EDGE_CLIENT, EDGE_CLOSE, EDGE_FAILED, EDGE_OPEN, EDGE_SERVER, EdgeEvent, parse_event};
use infr_model::*;

fn converter() -> Converter {
    Converter {
        host: HostIdent { machine_id: "m1".into(), boot_id: "b1".into(), scope: "default".into() },
        clock: Clock { offset_ns: 1_700_000_000_000_000_000 },
        salt: 0x5eed,
    }
}

fn v4(bytes: [u8; 4]) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[..4].copy_from_slice(&bytes);
    a
}

fn event(kind: u8, role: u8) -> EdgeEvent {
    let mut comm = [0u8; 16];
    comm[..4].copy_from_slice(b"curl");
    EdgeEvent {
        ts_ns: 5_000_000_000,
        start_ns: 9_182_730_000_000,
        sock: 0xffff_8881_2345_6000,
        bytes_sent: 0,
        bytes_recv: 0,
        pid: 4242,
        netns: 4026531840,
        retransmits: 0,
        srtt_us: 0,
        family: 2,
        lport: 51234,
        rport: 7000,
        req_port: 80,
        kind,
        role,
        has_req: 1,
        req_family: 2,
        pad: [0; 4],
        comm,
        laddr: v4([10, 42, 0, 5]),
        raddr: v4([10, 42, 1, 7]),
        req_addr: v4([10, 43, 0, 10]),
    }
}

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

#[test]
fn layout_matches_the_c_struct() {
    assert_eq!(std::mem::size_of::<EdgeEvent>(), 136);
}

#[test]
fn raw_bytes_round_trip_and_a_short_buffer_is_rejected() {
    let e = event(EDGE_OPEN, EDGE_CLIENT);
    let raw: [u8; 136] = unsafe { std::mem::transmute(e) };
    let back = parse_event(&raw).unwrap();
    assert_eq!((back.pid, back.lport, back.rport, back.kind), (4242, 51234, 7000, EDGE_OPEN));
    assert!(parse_event(&raw[..135]).is_none());
}

#[test]
fn client_open_becomes_a_record_with_the_requested_address() {
    let r = converter().conn_record(&event(EDGE_OPEN, EDGE_CLIENT)).unwrap();
    assert_eq!((r.event, r.role), (ConnEvent::Open, Role::Client));
    assert_eq!((r.local, r.remote, r.requested), (sa("10.42.0.5:51234"), sa("10.42.1.7:7000"), Some(sa("10.43.0.10:80"))));
    assert_eq!((r.pid, r.comm.as_str(), r.netns), (4242, "curl", 4026531840));
    assert_eq!((r.resolved, r.resolved_by), (None, None));
}

#[test]
fn monotonic_time_becomes_wall_clock_time() {
    assert_eq!(converter().conn_record(&event(EDGE_OPEN, EDGE_CLIENT)).unwrap().ts_ns, 1_700_000_005_000_000_000);
}

#[test]
fn start_time_becomes_the_start_ticks_proc_reports_and_names_the_instance() {
    let e = event(EDGE_OPEN, EDGE_CLIENT);
    assert_eq!(Converter::start_ticks(&e), 918273);
    let r = converter().conn_record(&e).unwrap();
    assert_eq!(r.instance, EntityId::from_key(EntityKind::Instance, &instance_key("m1", "b1", 4242, 918273)));
    assert_eq!(r.host, EntityId::from_key(EntityKind::Host, &host_key("m1")));
}

#[test]
fn ipv4_mapped_accept_is_normalised_to_ipv4() {
    let mut e = event(EDGE_OPEN, EDGE_SERVER);
    e.family = 10;
    e.has_req = 0;
    let mapped = |last: u8| {
        let mut a = [0u8; 16];
        a[10] = 0xff;
        a[11] = 0xff;
        a[12..].copy_from_slice(&[10, 77, 0, last]);
        a
    };
    e.laddr = mapped(13);
    e.raddr = mapped(12);
    let r = converter().conn_record(&e).unwrap();
    assert_eq!((r.role, r.local, r.remote, r.requested), (Role::Server, sa("10.77.0.13:51234"), sa("10.77.0.12:7000"), None));
}

#[test]
fn sock_id_is_opaque_and_the_same_for_open_and_close() {
    let c = converter();
    let open = c.conn_record(&event(EDGE_OPEN, EDGE_CLIENT)).unwrap();
    let mut close_event = event(EDGE_CLOSE, EDGE_CLIENT);
    close_event.bytes_sent = 120;
    close_event.bytes_recv = 4096;
    close_event.retransmits = 2;
    close_event.srtt_us = 350;
    let close = c.conn_record(&close_event).unwrap();
    assert_eq!(open.sock_id, close.sock_id);
    assert_ne!(open.sock_id, 0xffff_8881_2345_6000, "a kernel address must not leave the agent");
    assert_ne!(open.sock_id, 0);
    assert_eq!((close.event, close.bytes_sent, close.bytes_recv, close.retransmits, close.srtt_us), (ConnEvent::Close, 120, 4096, 2, 350));
    let other = Converter { salt: 0xbeef, ..converter() };
    assert_ne!(other.conn_record(&event(EDGE_OPEN, EDGE_CLIENT)).unwrap().sock_id, open.sock_id);
}

#[test]
fn failure_is_a_failed_record() {
    let r = converter().conn_record(&event(EDGE_FAILED, EDGE_CLIENT)).unwrap();
    assert_eq!((r.event, r.role, r.remote), (ConnEvent::Failed, Role::Client, sa("10.42.1.7:7000")));
}

#[test]
fn unknown_event_type_or_family_is_rejected_not_guessed() {
    assert!(converter().conn_record(&event(99, EDGE_CLIENT)).is_none());
    let mut e = event(EDGE_OPEN, EDGE_CLIENT);
    e.family = 1;
    assert!(converter().conn_record(&e).is_none());
}

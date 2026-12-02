//! The connection tracker's table, as netlink returns it, on messages built by hand.

use infr_agent::v2::ctnetlink::{Unavailable, dump, parse};
use infr_model::SockAddr;

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn attr(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(((payload.len() + 4) as u16).to_ne_bytes());
    out.extend(kind.to_ne_bytes());
    out.extend(payload);
    out.resize(out.len().div_ceil(4) * 4, 0);
    out
}

fn nested(kind: u16, parts: &[Vec<u8>]) -> Vec<u8> {
    attr(kind | 0x8000, &parts.concat())
}

/// One direction of a flow: addresses, protocol and ports.
fn tuple(kind: u16, src: &str, dst: &str, proto: u8) -> Vec<u8> {
    let (src, dst) = (sa(src), sa(dst));
    let ip = match (src.ip, dst.ip) {
        (std::net::IpAddr::V4(s), std::net::IpAddr::V4(d)) => nested(1, &[attr(1, &s.octets()), attr(2, &d.octets())]),
        (std::net::IpAddr::V6(s), std::net::IpAddr::V6(d)) => nested(1, &[attr(3, &s.octets()), attr(4, &d.octets())]),
        _ => panic!("one family per tuple"),
    };
    nested(kind, &[ip, nested(2, &[attr(1, &[proto]), attr(2, &src.port.to_be_bytes()), attr(3, &dst.port.to_be_bytes())])])
}

fn message(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(((16 + body.len()) as u32).to_ne_bytes());
    out.extend(kind.to_ne_bytes());
    out.extend(2u16.to_ne_bytes());
    out.extend(1u32.to_ne_bytes());
    out.extend(0u32.to_ne_bytes());
    out.extend(body);
    out.resize(out.len().div_ceil(4) * 4, 0);
    out
}

/// A tracked flow: what the client sent, and what came back.
fn flow(orig: (&str, &str), reply: (&str, &str), proto: u8) -> Vec<u8> {
    let family = if orig.0.starts_with('[') { 10u8 } else { 2 };
    let body = [vec![family, 0, 0, 0], tuple(1, orig.0, orig.1, proto), tuple(2, reply.0, reply.1, proto), attr(3, &[0, 0, 0, 0x0e])].concat();
    message(0x0100, &body)
}

const DONE: u16 = 3;

#[test]
fn a_dump_gives_the_tcp_flows_whose_destination_was_rewritten() {
    let bytes = [
        // A pod to a service address, sent on to the pod that serves it.
        flow(("10.74.1.68:47102", "10.75.3.60:7342"), ("10.74.1.18:7342", "10.74.1.68:47102"), 6),
        // Not rewritten: the reply comes from where the request went.
        flow(("10.74.1.68:47103", "10.74.1.19:7340"), ("10.74.1.19:7340", "10.74.1.68:47103"), 6),
        // Rewritten, and not TCP.
        flow(("10.74.1.68:47104", "10.75.1.19:7353"), ("10.74.1.12:7353", "10.74.1.68:47104"), 17),
        flow(("[2001:db8:74::68]:47105", "[2001:db8:75::60]:7342"), ("[2001:db8:74::18]:7342", "[2001:db8:74::68]:47105"), 6),
        message(DONE, &[0, 0, 0, 0]),
    ]
    .concat();
    let (flows, done) = parse(&bytes).unwrap();
    assert!(done);
    assert_eq!(flows, vec![(sa("10.74.1.68:47102"), sa("10.75.3.60:7342"), sa("10.74.1.18:7342")), (sa("[2001:db8:74::68]:47105"), sa("[2001:db8:75::60]:7342"), sa("[2001:db8:74::18]:7342"))]);
    // The table can come in several reads. One without the end marker says so.
    assert!(!parse(&flow(("10.0.0.1:1", "10.0.0.2:2"), ("10.0.0.3:2", "10.0.0.1:1"), 6)).unwrap().1);
}

#[test]
fn a_message_that_is_cut_short_or_says_error_is_refused_whole() {
    let good = flow(("10.74.1.68:47102", "10.75.3.60:7342"), ("10.74.1.18:7342", "10.74.1.68:47102"), 6);
    for cut in [1, 15, 17, good.len() - 3] {
        assert!(parse(&good[..cut]).is_err(), "cut at {cut}");
    }
    // A length that reaches past the end of what was read.
    let mut lying = good.clone();
    lying[0..4].copy_from_slice(&(good.len() as u32 + 64).to_ne_bytes());
    assert!(parse(&lying).is_err());
    // An attribute that claims more than its message holds.
    let mut inner = good.clone();
    inner[20..22].copy_from_slice(&2_000u16.to_ne_bytes());
    assert!(parse(&inner).is_err());
    // The kernel's own error reply.
    assert!(parse(&message(2, &[0xff, 0xff, 0xff, 0xff])).is_err());
}

#[test]
fn nothing_is_asked_of_a_kernel_that_has_not_loaded_the_module() {
    let sys = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(sys.path().join("module/nf_conntrack")).unwrap();
    assert!(matches!(dump(sys.path()), Err(Unavailable::ModuleNotLoaded)), "asking would make the kernel load it");
}

#[test]
fn a_dump_the_kernel_says_was_interrupted_or_failed_is_refused_and_an_acknowledgement_is_not_an_error() {
    let good = flow(("10.74.1.68:47102", "10.75.3.60:7342"), ("10.74.1.18:7342", "10.74.1.68:47102"), 6);
    // The table changed while it was being dumped: the kernel sets a flag on the message.
    let mut interrupted = good.clone();
    interrupted[6..8].copy_from_slice(&(2u16 | 0x10).to_ne_bytes());
    assert!(parse(&interrupted).is_err());
    // The end marker carries a status. Below zero, the dump failed part of the way.
    assert!(parse(&[good.clone(), message(DONE, &(-105i32).to_ne_bytes())].concat()).is_err());
    // An acknowledgement is an error message with code zero.
    let acked = [message(2, &[0, 0, 0, 0]), good.clone(), message(DONE, &[0, 0, 0, 0])].concat();
    assert_eq!(parse(&acked).unwrap().0.len(), 1);
    // A reply whose answer is not TCP does not make a TCP backend.
    assert!(parse(&[flow_mixed(), message(DONE, &[0, 0, 0, 0])].concat()).unwrap().0.is_empty());
}

fn flow_mixed() -> Vec<u8> {
    let body = [vec![2u8, 0, 0, 0], tuple(1, "10.74.1.68:47102", "10.75.3.60:7342", 6), tuple(2, "10.74.1.18:7342", "10.74.1.68:47102", 17)].concat();
    message(0x0100, &body)
}

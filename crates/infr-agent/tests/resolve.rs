use infr_agent::resolve::*;
use infr_model::{ResolvedBy, SockAddr};

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn key(local: &str, remote: &str, requested: Option<&str>) -> ConnKey {
    ConnKey { netns: 4026532001, local: sa(local), remote: sa(remote), requested: requested.map(sa) }
}

struct Never;
impl PeerResolver for Never {
    fn resolve(&self, _: &ConnKey) -> Vec<Resolution> {
        vec![]
    }
}

struct Fixed(&'static str, ResolvedBy);
impl PeerResolver for Fixed {
    fn resolve(&self, _: &ConnKey) -> Vec<Resolution> {
        vec![Resolution { backend: sa(self.0), by: self.1 }]
    }
}

#[test]
fn connect_arg_resolves_when_socket_destination_was_rewritten() {
    // The process asked for the service address and the kernel connected the socket to a backend.
    let k = key("10.42.0.5:40000", "10.42.1.7:7000", Some("10.43.0.10:80"));
    assert_eq!(ConnectArgResolver.resolve(&k), vec![Resolution { backend: sa("10.42.1.7:7000"), by: ResolvedBy::ConnectArg }]);
}

#[test]
fn connect_arg_is_silent_when_nothing_was_rewritten() {
    assert!(ConnectArgResolver.resolve(&key("10.0.0.1:40000", "10.0.0.5:80", Some("10.0.0.5:80"))).is_empty());
    assert!(ConnectArgResolver.resolve(&key("10.0.0.1:40000", "10.0.0.5:80", None)).is_empty());
}

#[test]
fn connect_arg_treats_an_ipv4_mapped_request_as_the_same_address() {
    assert!(ConnectArgResolver.resolve(&key("10.0.0.1:40000", "10.0.0.5:80", Some("[::ffff:10.0.0.5]:80"))).is_empty());
}

#[test]
fn chain_returns_first_hit_and_no_conflict_when_sources_agree() {
    let c = Chain(vec![
        Box::new(Never),
        Box::new(Fixed("10.42.1.7:7000", ResolvedBy::Conntrack)),
        Box::new(Fixed("10.42.1.7:7000", ResolvedBy::ConntrackSeed)),
    ]);
    let (r, conflict) = c.resolve(&key("10.42.0.5:40000", "10.43.0.10:80", None));
    assert_eq!((r.unwrap().by, conflict), (ResolvedBy::Conntrack, false));
}

#[test]
fn chain_flags_a_conflict_when_sources_disagree_and_keeps_the_first() {
    let c = Chain(vec![
        Box::new(Fixed("10.42.1.7:7000", ResolvedBy::Conntrack)),
        Box::new(Fixed("10.42.2.9:7000", ResolvedBy::ConntrackSeed)),
    ]);
    let (r, conflict) = c.resolve(&key("10.42.0.5:40000", "10.43.0.10:80", None));
    assert_eq!((r.unwrap().backend, conflict), (sa("10.42.1.7:7000"), true));
}

#[test]
fn empty_chain_resolves_nothing() {
    assert_eq!(Chain(vec![]).resolve(&key("10.0.0.1:1", "10.0.0.2:2", None)), (None, false));
}

const DNAT: &str = "ipv4     2 tcp      6 86399 ESTABLISHED src=10.42.0.5 dst=10.43.0.10 sport=40000 dport=80 src=10.42.1.7 dst=10.42.0.5 sport=7000 dport=40000 [ASSURED] mark=0 zone=0 use=2";
const PLAIN: &str = "ipv4     2 tcp      6 431999 ESTABLISHED src=10.0.2.2 dst=10.0.2.15 sport=51000 dport=22 src=10.0.2.15 dst=10.0.2.2 sport=22 dport=51000 [ASSURED] mark=0 zone=0 use=2";
const UDP: &str = "ipv4     2 udp      17 20 src=10.42.0.5 dst=10.43.0.10 sport=40000 dport=53 src=10.42.1.9 dst=10.42.0.5 sport=53 dport=40000 mark=0 zone=0 use=2";
const DNAT6: &str = "ipv6     10 tcp      6 86399 ESTABLISHED src=fd00:0000:0000:0000:0000:0000:0000:0005 dst=fd43:0000:0000:0000:0000:0000:0000:0010 sport=40000 dport=80 src=fd00:0000:0000:0000:0000:0000:0000:0107 dst=fd00:0000:0000:0000:0000:0000:0000:0005 sport=7000 dport=40000 [ASSURED] mark=0 zone=0 use=2";

#[test]
fn seed_parses_a_dnat_line() {
    let (local, remote, backend) = parse_conntrack_line(DNAT).unwrap();
    assert_eq!((local, remote, backend), (sa("10.42.0.5:40000"), sa("10.43.0.10:80"), sa("10.42.1.7:7000")));
}

#[test]
fn seed_ignores_untranslated_non_tcp_and_broken_lines() {
    assert!(parse_conntrack_line(PLAIN).is_none());
    assert!(parse_conntrack_line(UDP).is_none());
    assert!(parse_conntrack_line("ipv4 2 tcp 6 src=192.0.2.4").is_none());
    assert!(parse_conntrack_line("").is_none());
}

#[test]
fn seed_parses_ipv6() {
    assert_eq!(parse_conntrack_line(DNAT6).unwrap().2, sa("[fd00::107]:7000"));
}

#[test]
fn seed_resolver_answers_for_the_seeded_connection_only() {
    let seed = SeedResolver::from_text(&format!("{DNAT}\n{PLAIN}\n"));
    assert_eq!(seed.len(), 1);
    assert_eq!(
        seed.resolve(&key("10.42.0.5:40000", "10.43.0.10:80", None)),
        vec![Resolution { backend: sa("10.42.1.7:7000"), by: ResolvedBy::ConntrackSeed }]
    );
    assert!(seed.resolve(&key("10.42.0.5:40001", "10.43.0.10:80", None)).is_empty());
}

#[test]
fn connect_to_the_wildcard_address_is_not_a_translation() {
    // connect() to 0.0.0.0 reaches the local host. The peer differs from the request, and nothing was load-balanced.
    assert!(ConnectArgResolver.resolve(&key("127.0.0.1:35822", "127.0.0.1:10250", Some("0.0.0.0:10250"))).is_empty());
    assert!(ConnectArgResolver.resolve(&key("[::1]:35822", "[::1]:10250", Some("[::]:10250"))).is_empty());
}

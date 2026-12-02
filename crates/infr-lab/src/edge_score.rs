//! Scores the agent's edges against the traffic tool's own truth.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;

use infr_model::{ConnRecord, EntityId, Proto, RequestRecord, Role, ServiceRecord, SockAddr};
use serde::{Deserialize, Serialize};

use crate::join::join_conns;
use crate::traffic::TruthSet;

/// One workload the test started, and where it lives. `port` is `None` for a client-only workload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopeInstance {
    pub service: String,
    pub instance: String,
    pub ip: IpAddr,
    pub port: Option<u16>,
}

/// A virtual address that fronts a service, such as a ClusterIP.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopeServiceAddr {
    pub service: String,
    pub addr: SockAddr,
}

/// Which workloads belong to the test. It comes from what the test launched or
/// from the Kubernetes API, never from the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Scope {
    pub instances: Vec<ScopeInstance>,
    pub service_addrs: Vec<ScopeServiceAddr>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestCount {
    pub service: String,
    pub role: Role,
    pub truth: u64,
    pub agent: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeScore {
    /// Directed service-to-service edges, by name.
    pub service_precision: f64,
    pub service_recall: f64,
    /// Client instance to serving instance.
    pub pair_precision: f64,
    pub pair_recall: f64,
    /// Agent connections that the truth also saw, matched by client address and port. Each truth
    /// connection is matched at most once.
    pub conn_matched: u64,
    /// Agent connections from a lab workload to a lab destination that the truth has no connection
    /// left for: one it never saw, or a second report of one already matched.
    #[serde(default)]
    pub conn_unmatched: u64,
    /// Share of the agent's lab connections that the truth confirms. Only meaningful where the
    /// server sees the client's own address, which source NAT would change.
    #[serde(default)]
    pub conn_precision: Option<f64>,
    /// Of those, the ones the agent attributed to an instance that did not serve them.
    pub conn_wrong_backend: u64,
    pub conn_accuracy: Option<f64>,
    /// Share of the connections the truth recorded that the agent reported at all. Without it,
    /// an agent that lost most connections could still show every edge and score as perfect.
    pub conn_recall: Option<f64>,
    /// Share of in-scope connections with no server entity.
    pub unresolved_server_share: f64,
    /// Share of in-scope connections with no client entity.
    pub unresolved_client_share: f64,
    pub in_scope_conns: u64,
    /// Lab workloads talking to anything else, such as DNS. Counted, not scored.
    pub out_of_scope_conns: u64,
    pub request_count_error_p50: Option<f64>,
    pub request_count_error_max: Option<f64>,
    pub request_counts: Vec<RequestCount>,
    pub extra_service_edges: Vec<String>,
    pub missing_service_edges: Vec<String>,
    pub extra_pairs: Vec<String>,
    pub missing_pairs: Vec<String>,
}

fn precision_recall(agent: &BTreeSet<(String, String)>, truth: &BTreeSet<(String, String)>) -> (f64, f64) {
    let hit = agent.intersection(truth).count() as f64;
    let precision = if agent.is_empty() { 0.0 } else { hit / agent.len() as f64 };
    let recall = if truth.is_empty() { 1.0 } else { hit / truth.len() as f64 };
    (precision, recall)
}

fn arrows(set: &BTreeSet<(String, String)>, other: &BTreeSet<(String, String)>) -> Vec<String> {
    set.difference(other).map(|(a, b)| format!("{a} -> {b}")).collect()
}

/// Scores agent output against truth, over connections whose destination is a lab workload.
pub fn score(
    truth: &TruthSet,
    scope: &Scope,
    services: &[ServiceRecord],
    conns: &[ConnRecord],
    requests: &[RequestRecord],
) -> EdgeScore {
    let server_instance = |addr: &SockAddr| scope.instances.iter().find(|i| i.ip == addr.ip && i.port == Some(addr.port));
    let is_service_addr = |addr: &SockAddr| scope.service_addrs.iter().any(|s| s.addr == *addr);
    let is_lab = |addr: &SockAddr| server_instance(addr).is_some() || is_service_addr(addr);
    let scope_services: BTreeSet<&str> = scope.instances.iter().map(|i| i.service.as_str()).collect();
    // Several workloads can share one IP on a plain host, so the agent's own name breaks the tie.
    let client_instance = |ip: IpAddr, name: Option<&str>| {
        let at_ip: Vec<&ScopeInstance> = scope.instances.iter().filter(|i| i.ip == ip).collect();
        match at_ip.as_slice() {
            [one] => Some(*one),
            many => many.iter().copied().find(|i| Some(i.service.as_str()) == name),
        }
    };

    let mut truth_conns: HashMap<SockAddr, Vec<&str>> = HashMap::new();
    for c in &truth.conns {
        truth_conns.entry(c.client_addr).or_default().push(&c.server_instance);
    }

    let mut agent_edges = BTreeSet::new();
    let mut agent_pairs = BTreeSet::new();
    let (mut in_scope, mut out_of_scope, mut no_server, mut no_client) = (0u64, 0u64, 0u64, 0u64);
    let (mut matched, mut wrong, mut unmatched) = (0u64, 0u64, 0u64);
    let truth_total: usize = truth_conns.values().map(Vec::len).sum();
    // Each agent connection's claim on the truth: its client address, the backend it names, and
    // whether its source is a lab workload by name or by an address only one workload has.
    let mut claims: Vec<(SockAddr, Option<String>, bool)> = Vec::new();

    for j in join_conns(services, conns) {
        let lab_destination = is_lab(&j.server_addr) || is_lab(&j.remote) || j.requested.as_ref().is_some_and(is_lab);
        if !lab_destination {
            if j.client_name.as_deref().is_some_and(|n| scope_services.contains(n)) {
                out_of_scope += 1;
            }
            continue;
        }
        in_scope += 1;
        if j.client_name.is_none() {
            no_client += 1;
        }
        if j.server_name.is_none() {
            no_server += 1;
        }
        if let (Some(c), Some(s)) = (&j.client_name, &j.server_name) {
            agent_edges.insert((c.clone(), s.clone()));
        }
        let served_by = server_instance(&j.server_addr).map(|i| i.instance.as_str());
        if let (Some(c), Some(s)) = (client_instance(j.client_addr.ip, j.client_name.as_deref()), served_by) {
            agent_pairs.insert((c.instance.clone(), s.to_string()));
        }
        let lab_source = j.client_name.as_deref().is_some_and(|n| scope_services.contains(n))
            || scope.instances.iter().filter(|i| i.ip == j.client_addr.ip).count() == 1;
        claims.push((j.client_addr, served_by.map(str::to_string), lab_source));
    }

    // Each truth connection can be claimed once. Claims that name the right backend are settled
    // first, so the result does not depend on the order the records arrive in. What is left then
    // takes any remaining truth connection of its client address and counts as a wrong backend.
    let mut residual = Vec::new();
    for (addr, backend, lab_source) in claims {
        let exact = truth_conns.get_mut(&addr).and_then(|left| {
            let i = left.iter().position(|s| Some(*s) == backend.as_deref())?;
            Some(left.swap_remove(i))
        });
        match exact {
            Some(_) => matched += 1,
            None => residual.push((addr, lab_source)),
        }
    }
    for (addr, lab_source) in residual {
        match truth_conns.get_mut(&addr) {
            Some(left) if !left.is_empty() => {
                left.pop();
                matched += 1;
                wrong += 1;
            }
            Some(_) => unmatched += 1,
            None if lab_source => unmatched += 1,
            None => {}
        }
    }

    let truth_edges: BTreeSet<(String, String)> = truth.edges.iter().map(|e| (e.client.clone(), e.server.clone())).collect();
    let truth_pairs: BTreeSet<(String, String)> =
        truth.pairs.iter().map(|p| (p.client_instance.clone(), p.server_instance.clone())).collect();
    let (service_precision, service_recall) = precision_recall(&agent_edges, &truth_edges);
    let (pair_precision, pair_recall) = precision_recall(&agent_pairs, &truth_pairs);

    // Request counts, per service and role, for the roles the agent reported at all.
    let name_of: HashMap<EntityId, &str> = services.iter().map(|s| (s.instance, s.name.as_str())).collect();
    let mut seen: BTreeMap<(String, Role), u64> = BTreeMap::new();
    // The lab's requests are all HTTP. A record of another protocol is not one of them, whatever its service.
    for r in requests.iter().filter(|r| r.proto == Proto::Http1) {
        if let Some(name) = name_of.get(&r.instance) {
            *seen.entry((name.to_string(), r.role)).or_default() += 1;
        }
    }
    let mut request_counts = Vec::new();
    // Both roles are scored whenever the agent reported any request at all. A role it never
    // reported then shows as every request missing, and not as a role left out of the score.
    for role in [Role::Server, Role::Client] {
        if requests.is_empty() {
            break;
        }
        let mut expected: BTreeMap<&str, u64> = BTreeMap::new();
        for e in &truth.edges {
            let who = if role == Role::Server { e.server.as_str() } else { e.client.as_str() };
            *expected.entry(who).or_default() += e.requests;
        }
        for (service, want) in expected.into_iter().filter(|(_, n)| *n > 0) {
            let agent = seen.get(&(service.to_string(), role)).copied().unwrap_or(0);
            request_counts.push(RequestCount { service: service.to_string(), role, truth: want, agent });
        }
    }
    let mut errors: Vec<f64> =
        request_counts.iter().map(|c| (c.agent as f64 - c.truth as f64).abs() / c.truth as f64).collect();
    errors.sort_by(f64::total_cmp);

    let share = |n: u64| if in_scope == 0 { 0.0 } else { n as f64 / in_scope as f64 };
    EdgeScore {
        service_precision,
        service_recall,
        pair_precision,
        pair_recall,
        conn_matched: matched,
        conn_wrong_backend: wrong,
        conn_accuracy: (matched > 0).then(|| (matched - wrong) as f64 / matched as f64),
        conn_unmatched: unmatched,
        conn_precision: (matched + unmatched > 0).then(|| matched as f64 / (matched + unmatched) as f64),
        conn_recall: (truth_total > 0).then(|| matched as f64 / truth_total as f64),
        unresolved_server_share: share(no_server),
        unresolved_client_share: share(no_client),
        in_scope_conns: in_scope,
        out_of_scope_conns: out_of_scope,
        request_count_error_p50: (!errors.is_empty()).then(|| errors[(errors.len() - 1) / 2]),
        request_count_error_max: errors.last().copied(),
        request_counts,
        extra_service_edges: arrows(&agent_edges, &truth_edges),
        missing_service_edges: arrows(&truth_edges, &agent_edges),
        extra_pairs: arrows(&agent_pairs, &truth_pairs),
        missing_pairs: arrows(&truth_pairs, &agent_pairs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::*;
    use crate::traffic::{TruthConn, TruthEdge, TruthPair, TruthSet};

    // A two-node fleet. Each service has one replica per node, behind a service address.
    //   driver-1 10.42.0.2 | front 10.42.{0,1}.11:7001 | mid 10.42.{0,1}.12:7002 | back 10.42.{0,1}.13:7003
    const VIP_FRONT: &str = "10.43.0.11:80";
    const VIP_MID: &str = "10.43.0.12:80";
    const VIP_BACK: &str = "10.43.0.13:80";

    fn scope() -> Scope {
        let inst = |service: &str, n: u8, ip: &str, port: Option<u16>| ScopeInstance {
            service: service.into(),
            instance: format!("{service}-{n}"),
            ip: ip.parse().unwrap(),
            port,
        };
        Scope {
            instances: vec![
                inst("driver", 1, "10.42.0.2", None),
                inst("front", 1, "10.42.0.11", Some(7001)),
                inst("front", 2, "10.42.1.11", Some(7001)),
                inst("mid", 1, "10.42.0.12", Some(7002)),
                inst("mid", 2, "10.42.1.12", Some(7002)),
                inst("back", 1, "10.42.0.13", Some(7003)),
                inst("back", 2, "10.42.1.13", Some(7003)),
            ],
            service_addrs: vec![
                ScopeServiceAddr { service: "front".into(), addr: sa(VIP_FRONT) },
                ScopeServiceAddr { service: "mid".into(), addr: sa(VIP_MID) },
                ScopeServiceAddr { service: "back".into(), addr: sa(VIP_BACK) },
            ],
        }
    }

    fn svcs() -> Vec<ServiceRecord> {
        vec![
            svc("n1", "driver", 2, &[]),
            svc("n1", "front", 11, &["10.42.0.11:7001"]),
            svc("n2", "front", 11, &["10.42.1.11:7001"]),
            svc("n1", "mid", 12, &["10.42.0.12:7002"]),
            svc("n2", "mid", 12, &["10.42.1.12:7002"]),
            svc("n1", "back", 13, &["10.42.0.13:7003"]),
            svc("n2", "back", 13, &["10.42.1.13:7003"]),
        ]
    }

    /// (client host, client pid, client address, service address, backend address, backend instance, requests)
    type Flow = (&'static str, u32, &'static str, &'static str, &'static str, &'static str, u64);

    fn flows() -> Vec<Flow> {
        vec![
            ("n1", 2, "10.42.0.2:40001", VIP_FRONT, "10.42.0.11:7001", "front-1", 50),
            ("n1", 2, "10.42.0.2:40002", VIP_FRONT, "10.42.1.11:7001", "front-2", 50),
            ("n1", 11, "10.42.0.11:41001", VIP_MID, "10.42.0.12:7002", "mid-1", 50),
            ("n2", 11, "10.42.1.11:41001", VIP_MID, "10.42.1.12:7002", "mid-2", 50),
            ("n1", 12, "10.42.0.12:42001", VIP_BACK, "10.42.0.13:7003", "back-1", 50),
            ("n2", 12, "10.42.1.12:42001", VIP_BACK, "10.42.1.13:7003", "back-2", 50),
        ]
    }

    fn truth() -> TruthSet {
        let edge = |c: &str, s: &str| TruthEdge { client: c.into(), server: s.into(), requests: 100, failed: 0 };
        let pair = |c: &str, s: &str| TruthPair { client_instance: c.into(), server_instance: s.into(), requests: 50 };
        TruthSet {
            edges: vec![edge("driver", "front"), edge("front", "mid"), edge("mid", "back")],
            pairs: vec![
                pair("driver-1", "front-1"),
                pair("driver-1", "front-2"),
                pair("front-1", "mid-1"),
                pair("front-2", "mid-2"),
                pair("mid-1", "back-1"),
                pair("mid-2", "back-2"),
            ],
            conns: flows()
                .iter()
                .map(|f| TruthConn { client_addr: sa(f.2), server_instance: f.5.into(), requests: f.6 })
                .collect(),
        }
    }

    fn conns_exact() -> Vec<ConnRecord> {
        flows().iter().map(|f| client_conn(f.0, f.1, f.2, f.3, Some(f.4))).collect()
    }

    fn requests(counts: &[(&str, &str, u32, Role, u64)]) -> Vec<RequestRecord> {
        let mut out = Vec::new();
        for (host, _service, pid, role, n) in counts {
            for _ in 0..*n {
                out.push(RequestRecord {
                    ts_ns: 20,
                    host: host_id(host),
                    instance: instance_id(host, *pid, 1000),
                    pid: *pid,
                    role: *role,
                    proto: Proto::Http1,
                    local: sa("10.42.0.1:1"),
                    remote: sa("10.42.0.1:2"),
                    method: "GET".into(),
                    target: "/call".into(),
                    status: 200,
                    duration_ns: 1,
                });
            }
        }
        out
    }

    /// What each service's client side made: the driver calls front, front calls mid, mid calls back.
    fn client_requests(driver: u64, front: u64, mid: u64) -> Vec<RequestRecord> {
        requests(&[
            ("n1", "driver", 2, Role::Client, driver),
            ("n1", "front", 11, Role::Client, front / 2),
            ("n2", "front", 11, Role::Client, front - front / 2),
            ("n1", "mid", 12, Role::Client, mid / 2),
            ("n2", "mid", 12, Role::Client, mid - mid / 2),
        ])
    }

    fn both_roles(server: (u64, u64, u64), client: (u64, u64, u64)) -> Vec<RequestRecord> {
        let mut all = server_requests(server.0, server.1, server.2);
        all.extend(client_requests(client.0, client.1, client.2));
        all
    }

    fn server_requests(front: u64, mid: u64, back: u64) -> Vec<RequestRecord> {
        requests(&[
            ("n1", "front", 11, Role::Server, front / 2),
            ("n2", "front", 11, Role::Server, front - front / 2),
            ("n1", "mid", 12, Role::Server, mid / 2),
            ("n2", "mid", 12, Role::Server, mid - mid / 2),
            ("n1", "back", 13, Role::Server, back / 2),
            ("n2", "back", 13, Role::Server, back - back / 2),
        ])
    }

    #[test]
    fn perfect_match_scores_one() {
        let s = score(&truth(), &scope(), &svcs(), &conns_exact(), &both_roles((100, 100, 100), (100, 100, 100)));
        assert_eq!((s.service_precision, s.service_recall, s.pair_precision, s.pair_recall), (1.0, 1.0, 1.0, 1.0));
        assert_eq!(s.conn_recall, Some(1.0));
        assert_eq!((s.unresolved_server_share, s.unresolved_client_share, s.out_of_scope_conns), (0.0, 0.0, 0));
        assert_eq!((s.conn_matched, s.conn_wrong_backend), (6, 0));
        assert_eq!(s.request_count_error_max, Some(0.0));
    }

    #[test]
    fn extra_service_edge_lowers_service_precision() {
        let mut conns = conns_exact();
        conns.push(client_conn("n1", 13, "10.42.0.13:43001", VIP_FRONT, Some("10.42.0.11:7001"))); // back -> front never happened
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert!((s.service_precision - 0.75).abs() < 1e-9);
        assert_eq!(s.service_recall, 1.0);
        assert_eq!(s.extra_service_edges, vec!["back -> front".to_string()]);
    }

    #[test]
    fn wrong_replica_keeps_service_score_and_lowers_pair_scores() {
        // every mid -> back connection is attributed to back-2, although back-1 served mid-1
        let mut conns = conns_exact();
        conns[4] = client_conn("n1", 12, "10.42.0.12:42001", VIP_BACK, Some("10.42.1.13:7003"));
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.service_precision, s.service_recall), (1.0, 1.0));
        assert!(s.pair_precision < 1.0 && s.pair_recall < 1.0);
        assert_eq!(s.conn_wrong_backend, 1);
    }

    #[test]
    fn two_replicas_swapped_keep_pair_sets_equal_and_are_caught_per_connection() {
        // driver-1 really reached front-1 from port 40001 and front-2 from port 40002. The agent has them reversed.
        let mut conns = conns_exact();
        conns[0] = client_conn("n1", 2, "10.42.0.2:40001", VIP_FRONT, Some("10.42.1.11:7001"));
        conns[1] = client_conn("n1", 2, "10.42.0.2:40002", VIP_FRONT, Some("10.42.0.11:7001"));
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.pair_precision, s.pair_recall), (1.0, 1.0));
        assert_eq!((s.conn_matched, s.conn_wrong_backend), (6, 2));
        assert!((s.conn_accuracy.unwrap() - 4.0 / 6.0).abs() < 1e-9);
    }

    #[test]
    fn missing_client_records_lower_recall_and_raise_unresolved_clients() {
        let without_front: Vec<ServiceRecord> = svcs().into_iter().filter(|s| s.name != "front").collect();
        let s = score(&truth(), &scope(), &without_front, &conns_exact(), &[]);
        assert!(s.service_recall < 1.0);
        assert!((s.unresolved_client_share - 2.0 / 6.0).abs() < 1e-9);
    }

    #[test]
    fn unresolved_service_address_counts_as_an_unresolved_server() {
        let mut conns = conns_exact();
        conns[2] = client_conn("n1", 11, "10.42.0.11:41001", VIP_MID, None); // NAT lookup found nothing
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert!((s.unresolved_server_share - 1.0 / 6.0).abs() < 1e-9);
        assert!(s.pair_recall < 1.0);
    }

    #[test]
    fn dns_traffic_is_out_of_scope_not_a_false_edge() {
        let mut conns = conns_exact();
        conns.push(client_conn("n1", 11, "10.42.0.11:45000", "10.43.0.53:53", None));
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.service_precision, s.out_of_scope_conns), (1.0, 1));
    }

    #[test]
    fn request_count_error_is_relative_and_reports_the_worst_service() {
        let s = score(&truth(), &scope(), &svcs(), &conns_exact(), &both_roles((100, 90, 100), (100, 100, 100)));
        assert!((s.request_count_error_max.unwrap() - 0.10).abs() < 1e-9);
        assert_eq!(s.request_count_error_p50, Some(0.0));
    }

    #[test]
    fn a_role_the_agent_never_reported_counts_as_missing_not_as_absent_from_the_score() {
        // Client-side capture is broken: only served requests are reported.
        let s = score(&truth(), &scope(), &svcs(), &conns_exact(), &server_requests(100, 100, 100));
        assert_eq!(s.request_count_error_max, Some(1.0));
        assert!(s.request_counts.iter().any(|c| c.role == Role::Client && c.service == "driver" && c.agent == 0 && c.truth == 100));
    }

    #[test]
    fn connections_the_agent_never_reported_lower_connection_recall_only() {
        // One connection per pair is enough for perfect service and pair scores. The rest were lost.
        let conns: Vec<ConnRecord> = conns_exact().into_iter().take(1).chain(conns_exact().into_iter().skip(2)).collect();
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.service_precision, s.service_recall, s.conn_wrong_backend), (1.0, 1.0, 0));
        assert!((s.conn_recall.unwrap() - 5.0 / 6.0).abs() < 1e-9);
    }

    #[test]
    fn connection_recall_is_unknown_when_the_truth_recorded_no_connection() {
        let mut t = truth();
        t.conns.clear();
        assert_eq!(score(&t, &scope(), &svcs(), &conns_exact(), &[]).conn_recall, None);
    }

    #[test]
    fn no_request_records_means_no_request_score() {
        assert_eq!(score(&truth(), &scope(), &svcs(), &conns_exact(), &[]).request_count_error_max, None);
    }

    #[test]
    fn same_host_services_are_told_apart_by_port_and_name() {
        // plain host: every service shares one IP
        let scope = Scope {
            instances: vec![
                ScopeInstance { service: "driver".into(), instance: "driver".into(), ip: "10.77.0.13".parse().unwrap(), port: None },
                ScopeInstance { service: "front".into(), instance: "front".into(), ip: "10.77.0.13".parse().unwrap(), port: Some(7001) },
                ScopeInstance { service: "mid".into(), instance: "mid".into(), ip: "10.77.0.13".parse().unwrap(), port: Some(7002) },
            ],
            service_addrs: vec![],
        };
        let services = vec![svc("h", "driver", 1, &[]), svc("h", "front", 2, &["10.77.0.13:7001"]), svc("h", "mid", 3, &["10.77.0.13:7002"])];
        let conns = vec![
            client_conn("h", 1, "10.77.0.13:40001", "10.77.0.13:7001", None),
            client_conn("h", 2, "10.77.0.13:40002", "10.77.0.13:7002", None),
        ];
        let edge = |c: &str, s: &str| TruthEdge { client: c.into(), server: s.into(), requests: 10, failed: 0 };
        let pair = |c: &str, s: &str| TruthPair { client_instance: c.into(), server_instance: s.into(), requests: 10 };
        let truth = TruthSet {
            edges: vec![edge("driver", "front"), edge("front", "mid")],
            pairs: vec![pair("driver", "front"), pair("front", "mid")],
            conns: vec![
                TruthConn { client_addr: sa("10.77.0.13:40001"), server_instance: "front".into(), requests: 10 },
                TruthConn { client_addr: sa("10.77.0.13:40002"), server_instance: "mid".into(), requests: 10 },
            ],
        };
        let s = score(&truth, &scope, &services, &conns, &[]);
        assert_eq!((s.service_precision, s.service_recall, s.pair_precision, s.pair_recall), (1.0, 1.0, 1.0, 1.0));
        assert_eq!((s.conn_matched, s.conn_wrong_backend), (2, 0));
    }

    #[test]
    fn a_connection_reported_twice_is_matched_once_and_the_repeat_is_counted() {
        let mut conns = conns_exact();
        conns.push(conns[0].clone());
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.conn_matched, s.conn_unmatched), (6, 1));
        assert!(s.conn_precision.unwrap() < 0.99, "{:?}", s.conn_precision);
        assert_eq!(s.conn_recall, Some(1.0));
    }

    #[test]
    fn connections_the_truth_never_saw_lower_connection_precision() {
        // Invented opens from a lab workload on a service pair that is otherwise right. They add no
        // edge and no pair, so only a per-connection count can show them.
        let mut conns = conns_exact();
        for port in 50001..50004 {
            conns.push(client_conn("n1", 2, &format!("10.42.0.2:{port}"), VIP_FRONT, Some("10.42.0.11:7001")));
        }
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!((s.service_precision, s.pair_precision), (1.0, 1.0));
        assert_eq!((s.conn_matched, s.conn_unmatched), (6, 3));
        assert!((s.conn_precision.unwrap() - 6.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn two_truth_connections_from_one_reused_port_need_two_reports() {
        let mut t = truth();
        t.conns.push(t.conns[0].clone()); // the port was used again for a second connection
        let s = score(&t, &scope(), &svcs(), &conns_exact(), &[]);
        assert!((s.conn_recall.unwrap() - 6.0 / 7.0).abs() < 1e-9, "{:?}", s.conn_recall);
    }

    #[test]
    fn requests_of_another_protocol_do_not_count_as_the_lab_http_requests() {
        // Every HTTP request mislabelled as PostgreSQL: the counts per service still add up, the protocol does not.
        let mut reqs = both_roles((100, 100, 100), (100, 100, 100));
        for r in &mut reqs {
            r.proto = Proto::Postgres;
        }
        let s = score(&truth(), &scope(), &svcs(), &conns_exact(), &reqs);
        assert_eq!(s.request_count_error_max, Some(1.0));
    }

    #[test]
    fn backend_accuracy_does_not_depend_on_the_order_of_the_reports() {
        // One client port reused for two connections, to front-1 and to front-2. The agent reports
        // one of them right and one to a backend that never served it.
        let mut t = truth();
        t.conns = vec![
            TruthConn { client_addr: sa("10.42.0.2:40001"), server_instance: "front-1".into(), requests: 1 },
            TruthConn { client_addr: sa("10.42.0.2:40001"), server_instance: "front-2".into(), requests: 1 },
        ];
        let wrong = client_conn("n1", 2, "10.42.0.2:40001", VIP_FRONT, Some("10.42.0.12:7002"));
        let right = client_conn("n1", 2, "10.42.0.2:40001", VIP_FRONT, Some("10.42.1.11:7001"));
        for conns in [vec![wrong.clone(), right.clone()], vec![right, wrong]] {
            let s = score(&t, &scope(), &svcs(), &conns, &[]);
            assert_eq!((s.conn_matched, s.conn_wrong_backend), (2, 1));
        }
    }

    #[test]
    fn an_invented_connection_counts_even_when_the_agent_could_not_name_its_client() {
        // The source address belongs to exactly one lab workload, so the scope says whose it is.
        let mut conns = conns_exact();
        let mut nameless = client_conn("n1", 2, "10.42.0.2:50009", VIP_FRONT, Some("10.42.0.11:7001"));
        nameless.instance = EntityId(424242); // no service record describes this instance
        conns.push(nameless);
        let s = score(&truth(), &scope(), &svcs(), &conns, &[]);
        assert_eq!(s.conn_unmatched, 1);
    }
}

//! Joins agent records from every host into client-to-server edges.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;

use infr_model::{ConnEvent, ConnRecord, EntityId, ResolvedBy, Role, ServiceRecord, SockAddr};

/// One client connection with both ends looked up.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinedConn {
    pub host: EntityId,
    pub client: Option<EntityId>,
    pub client_name: Option<String>,
    pub client_addr: SockAddr,
    /// The peer address on the client's socket, before any NAT resolution.
    pub remote: SockAddr,
    pub requested: Option<SockAddr>,
    /// `resolved` when the agent found a translation, else `remote`.
    pub server_addr: SockAddr,
    pub server: Option<EntityId>,
    pub server_name: Option<String>,
    pub resolved_by: Option<ResolvedBy>,
    pub existing: bool,
}

/// Client connections grouped by who talked to whom.
#[derive(Clone, Debug, PartialEq)]
pub struct FleetEdge {
    pub client: Option<EntityId>,
    pub client_ip: IpAddr,
    pub server: Option<EntityId>,
    pub server_addr: SockAddr,
    pub requested: Option<SockAddr>,
    pub conns: u64,
}

/// Looks up both ends of every client-role `Open` or `Existing` record.
///
/// The client is the process incarnation that made the connection. The server
/// is the service listening on the destination address. A loopback destination
/// only matches a listener on the same host and in the same network namespace,
/// because every host and every pod has its own loopback.
pub fn join_conns(services: &[ServiceRecord], conns: &[ConnRecord]) -> Vec<JoinedConn> {
    let mut by_instance: HashMap<EntityId, &ServiceRecord> = HashMap::new();
    for s in services {
        let slot = by_instance.entry(s.instance).or_insert(s);
        if s.ts_ns >= slot.ts_ns {
            *slot = s;
        }
    }
    let mut listeners: HashMap<SockAddr, Vec<&ServiceRecord>> = HashMap::new();
    for s in by_instance.values() {
        for addr in &s.listen {
            listeners.entry(*addr).or_default().push(s);
        }
    }

    conns
        .iter()
        .filter(|c| c.role == Role::Client && matches!(c.event, ConnEvent::Open | ConnEvent::Existing))
        .map(|c| {
            let server_addr = c.resolved.unwrap_or(c.remote);
            let server = listeners.get(&server_addr).and_then(|candidates| {
                candidates
                    .iter()
                    .filter(|s| !server_addr.ip.is_loopback() || (s.host == c.host && s.netns == c.netns))
                    .max_by_key(|s| s.ts_ns)
            });
            let client = by_instance.get(&c.instance);
            JoinedConn {
                host: c.host,
                client: client.map(|s| s.service),
                client_name: client.map(|s| s.name.clone()),
                client_addr: c.local,
                remote: c.remote,
                requested: c.requested,
                server_addr,
                server: server.map(|s| s.service),
                server_name: server.map(|s| s.name.clone()),
                resolved_by: c.resolved_by,
                existing: c.event == ConnEvent::Existing,
            }
        })
        .collect()
}

/// Groups joined connections into edges. An edge with no server entity is
/// kept, so an unresolved destination is visible and not silently dropped.
pub fn join_edges(services: &[ServiceRecord], conns: &[ConnRecord]) -> Vec<FleetEdge> {
    let mut edges: BTreeMap<(Option<EntityId>, IpAddr, Option<EntityId>, SockAddr), FleetEdge> = BTreeMap::new();
    for j in join_conns(services, conns) {
        edges
            .entry((j.client, j.client_addr.ip, j.server, j.server_addr))
            .or_insert(FleetEdge {
                client: j.client,
                client_ip: j.client_addr.ip,
                server: j.server,
                server_addr: j.server_addr,
                requested: j.requested,
                conns: 0,
            })
            .conns += 1;
    }
    edges.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::*;

    #[test]
    fn clusterip_edge_joins_through_resolved_address() {
        // client conn: remote is the service IP, resolved is the pod that listens
        let services = vec![svc("n1", "front", 1, &[]), svc("n2", "mid", 2, &["10.42.1.7:7000"])];
        let conns = vec![client_conn("n1", 1, "10.42.0.5:40000", "10.43.0.10:80", Some("10.42.1.7:7000"))];
        let e = join_edges(&services, &conns);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].server, Some(service_id("mid")));
        assert_eq!(e[0].client, Some(service_id("front")));
        assert_eq!(e[0].server_addr, sa("10.42.1.7:7000"));
    }

    #[test]
    fn unmatched_destination_is_unresolved_not_dropped() {
        let services = vec![svc("n1", "front", 1, &[])];
        let e = join_edges(&services, &[client_conn("n1", 1, "10.42.0.5:40000", "203.0.113.9:443", None)]);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].server, None);
    }

    #[test]
    fn client_without_a_service_record_is_kept_with_no_client_entity() {
        let services = vec![svc("n2", "mid", 2, &["10.42.1.7:7000"])];
        let e = join_edges(&services, &[client_conn("n1", 99, "10.42.0.5:40000", "10.42.1.7:7000", None)]);
        assert_eq!((e[0].client, e[0].server), (None, Some(service_id("mid"))));
    }

    #[test]
    fn reused_pid_joins_to_the_incarnation_that_made_the_connection() {
        // same host and pid, two incarnations with different start times and names
        let first = svc_incarnation("n1", "first", 4242, 918273, &[]);
        let second = svc_incarnation("n1", "second", 4242, 918999, &[]);
        let mut c = client_conn("n1", 4242, "10.0.0.1:40000", "10.0.0.9:80", None);
        c.instance = second.instance;
        assert_eq!(join_edges(&[first, second], &[c])[0].client, Some(service_id("second")));
    }

    #[test]
    fn server_role_records_do_not_create_edges() {
        let services = vec![svc("n2", "mid", 2, &["10.42.1.7:7000"])];
        let mut c = client_conn("n2", 2, "10.42.1.7:7000", "10.42.0.5:40000", None);
        c.role = Role::Server;
        assert!(join_edges(&services, &[c]).is_empty());
    }

    #[test]
    fn close_and_failed_events_do_not_count_as_connections() {
        let services = vec![svc("n1", "front", 1, &[]), svc("n2", "mid", 2, &["10.42.1.7:7000"])];
        let open = client_conn("n1", 1, "10.42.0.5:40000", "10.42.1.7:7000", None);
        let mut close = open.clone();
        close.event = ConnEvent::Close;
        let mut failed = client_conn("n1", 1, "10.42.0.5:40001", "10.42.1.7:7000", None);
        failed.event = ConnEvent::Failed;
        let e = join_edges(&services, &[open, close, failed]);
        assert_eq!((e.len(), e[0].conns), (1, 1));
    }

    #[test]
    fn loopback_destination_only_matches_a_listener_on_the_same_host() {
        // both hosts run something on 127.0.0.1:6379
        let services = vec![svc("n1", "app", 1, &[]), svc("n1", "cache-a", 2, &["127.0.0.1:6379"]), svc("n2", "cache-b", 3, &["127.0.0.1:6379"])];
        let e = join_edges(&services, &[client_conn("n1", 1, "127.0.0.1:40000", "127.0.0.1:6379", None)]);
        assert_eq!(e[0].server, Some(service_id("cache-a")));
    }

    #[test]
    fn loopback_destination_only_matches_a_listener_in_the_same_network_namespace() {
        // two pods on one node, each with a sidecar listening on 127.0.0.1:15006
        let mut sidecar_a = svc("n1", "front", 10, &["127.0.0.1:15006"]);
        sidecar_a.netns = 100;
        let mut sidecar_b = svc("n1", "mid", 20, &["127.0.0.1:15006"]);
        sidecar_b.netns = 200;
        let mut app_b = svc("n1", "mid", 21, &[]);
        app_b.netns = 200;
        let mut c = client_conn("n1", 21, "127.0.0.1:40000", "127.0.0.1:15006", None);
        c.netns = 200;
        let e = join_edges(&[sidecar_a, sidecar_b, app_b], &[c]);
        assert_eq!(e[0].server, Some(service_id("mid")));
    }

    #[test]
    fn connections_between_the_same_endpoints_are_counted_together() {
        let services = vec![svc("n1", "front", 1, &[]), svc("n2", "mid", 2, &["10.42.1.7:7000"])];
        let conns = vec![
            client_conn("n1", 1, "10.42.0.5:40000", "10.42.1.7:7000", None),
            client_conn("n1", 1, "10.42.0.5:40001", "10.42.1.7:7000", None),
        ];
        let e = join_edges(&services, &conns);
        assert_eq!((e.len(), e[0].conns), (1, 2));
    }
}

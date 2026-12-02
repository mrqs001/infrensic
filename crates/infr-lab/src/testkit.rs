//! Builders shared by unit tests.
#![cfg(test)]

use infr_model::*;

pub fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

pub fn host_id(host: &str) -> EntityId {
    EntityId::from_key(EntityKind::Host, &host_key(host))
}

pub fn service_id(name: &str) -> EntityId {
    EntityId::from_key(EntityKind::Service, &service_key("default", "-", name))
}

pub fn instance_id(host: &str, pid: u32, start_ticks: u64) -> EntityId {
    EntityId::from_key(EntityKind::Instance, &instance_key(host, "boot", pid, start_ticks))
}

pub fn svc_incarnation(host: &str, name: &str, pid: u32, start_ticks: u64, listen: &[&str]) -> ServiceRecord {
    ServiceRecord {
        ts_ns: 1,
        host: host_id(host),
        service: service_id(name),
        instance: instance_id(host, pid, start_ticks),
        scope: "default".into(),
        namespace: "-".into(),
        name: name.into(),
        name_rule: NameRule::Workload,
        name_source: "systemd:unit".into(),
        pid,
        start_ticks,
        boot_id: "boot".into(),
        netns: 1,
        exe: "/root/infr-lab".into(),
        container_id: None,
        listen: listen.iter().map(|s| sa(s)).collect(),
        exited_ts_ns: None,
    }
}

pub fn svc(host: &str, name: &str, pid: u32, listen: &[&str]) -> ServiceRecord {
    svc_incarnation(host, name, pid, 1000, listen)
}

pub fn client_conn(host: &str, pid: u32, local: &str, remote: &str, resolved: Option<&str>) -> ConnRecord {
    ConnRecord {
        ts_ns: 10,
        host: host_id(host),
        instance: instance_id(host, pid, 1000),
        pid,
        comm: "infr-lab".into(),
        netns: 1,
        sock_id: u64::from(pid) << 32 | u64::from(sa(local).port),
        role: Role::Client,
        event: ConnEvent::Open,
        local: sa(local),
        remote: sa(remote),
        requested: Some(sa(remote)),
        resolved: resolved.map(sa),
        resolved_by: resolved.map(|_| ResolvedBy::Conntrack),
        bytes_sent: 0,
        bytes_recv: 0,
        retransmits: 0,
        srtt_us: 0,
    }
}

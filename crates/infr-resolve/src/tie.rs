//! Which workload sent some telemetry: named rules over what the telemetry says about where it
//! came from, against the map at the time of the data.
//!
//! A source is tied only on evidence that names one incarnation: a container's ID, a pod's UID,
//! a pod's name in its namespace when exactly one pod had it, or an address a listener held. Every
//! identity the source gives must agree, on one pod and not only one workload; one that
//! disagrees, or names nothing the map holds at that time, leaves the source untied, and so does
//! evidence that matches two workloads or two pods. A log's path and its resource are two
//! witnesses of the pod, and must agree too. A
//! service's name alone never ties: the lab's `orchard-api` is the workload `backend`, and
//! only evidence can say so. Only workloads within the sender's scope are candidates.
//!
//! A pod's name, an address or a shortened container ID names one pod only among the hosts that
//! were seen: while a host in the scope was not covered, another pod there may have it too, and
//! such evidence ties nothing. A pod's UID or a full container ID names one pod wherever it is.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use infr_model::v2::Id128;

use crate::{Association, Covered, Graph, Listening, Presence, WorkloadKey};

/// The rules, in the order a tie names the first that applied.
pub const RULES: [&str; 4] = ["container-id", "pod-uid", "pod-name", "scrape-address"];

/// What some telemetry says about where it came from: its resource's attributes and, for a log
/// line, the file it was read from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub attributes: BTreeMap<String, String>,
    pub log_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub enum Tie {
    Tied { workload: WorkloadKey, rule: &'static str },
    Untied { why: String },
}

/// The pod a kubelet log path names: `/var/log/pods/<namespace>_<pod>_<uid>/<container>/<n>.log`.
pub fn pod_of_log_path(path: &str) -> Option<(String, String, String, String)> {
    let rest = path.strip_prefix("/var/log/pods/")?;
    let mut parts = rest.split('/');
    let (dir, container) = (parts.next()?, parts.next()?);
    let mut fields = dir.splitn(3, '_');
    let (namespace, pod, uid) = (fields.next()?, fields.next()?, fields.next()?);
    (!namespace.is_empty() && !pod.is_empty() && !uid.is_empty() && !container.is_empty()).then(|| (namespace.into(), pod.into(), uid.to_ascii_lowercase(), container.into()))
}

/// The address a scrape's `instance` names, when it names one: `ip:port`, or a DNS name whose first
/// label is an IPv4 address written with dashes, as a headless Service's endpoints are named.
pub fn scrape_address(instance: &str) -> Result<(IpAddr, u16), &'static str> {
    let (host, port) = instance.rsplit_once(':').ok_or("the instance has no port")?;
    let port: u16 = port.parse().map_err(|_| "the instance has no port")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok((ip, port));
    }
    let first = host.split('.').next().unwrap_or_default();
    match first.replace('-', ".").parse::<std::net::Ipv4Addr>() {
        Ok(ip) if first.contains('-') => Ok((IpAddr::V4(ip), port)),
        _ => Err("addressed by a Service name"),
    }
}

/// The pods one piece of evidence points to, each with its workload, and the rule it is.
struct Evidence {
    rule: &'static str,
    said: String,
    pods: BTreeSet<(WorkloadKey, Option<String>)>,
    /// One pod only if every host in the scope was seen: another may have the same there.
    needs_every_host: bool,
}

/// The hosts a scope's workloads may be on: a host's own, the producers of the cluster's
/// association when one is given for it, and otherwise every producer in the map.
pub fn hosts_of(scope: &str, graph: &Graph, listening: &Listening, associations: &[Association]) -> Vec<Id128> {
    if let Some(host) = scope.strip_prefix("host:") {
        return u128::from_str_radix(host, 16).map(Id128).into_iter().collect();
    }
    match associations.iter().find(|a| scope.strip_prefix("cluster:") == Some(a.cluster.as_str())) {
        Some(a) => a.producers.clone(),
        None => graph.producers.iter().chain(&listening.producers).map(|p| p.producer).collect::<BTreeSet<_>>().into_iter().collect(),
    }
}

/// Which workloads a scope reaches, and on which hosts. A workload whose authority is the scope
/// is reached wherever it runs. A host's scope also reaches the workloads of each cluster whose
/// roster names the host, but only their members on that host.
struct Reach {
    scope: String,
    host: Option<Id128>,
    clusters: Vec<String>,
}

impl Reach {
    fn of(scope: &str, associations: &[Association]) -> Reach {
        let host = scope.strip_prefix("host:").and_then(|h| u128::from_str_radix(h, 16).ok()).map(Id128);
        let clusters = host.map(|h| associations.iter().filter(|a| a.producers.contains(&h)).map(|a| format!("cluster:{}", a.cluster)).collect()).unwrap_or_default();
        Reach { scope: scope.to_string(), host, clusters }
    }

    /// Whether the scope reaches a workload on some host.
    fn workload(&self, w: &WorkloadKey) -> bool {
        w.authority == self.scope || self.clusters.contains(&w.authority)
    }

    /// Whether the scope reaches a workload's process on this host.
    fn on(&self, w: &WorkloadKey, producer: Id128) -> bool {
        w.authority == self.scope || (self.clusters.contains(&w.authority) && self.host == Some(producer))
    }
}

/// The first of these hosts that was not covered at the time, and why. A host the map has no
/// view of was not seen at all.
fn not_covered(hosts: &[Id128], graph: &Graph, listening: &Listening) -> Option<(Id128, String)> {
    hosts.iter().find_map(|host| {
        let mut views = graph.producers.iter().chain(&listening.producers).filter(|p| p.producer == *host).peekable();
        if views.peek().is_none() {
            return Some((*host, "none of its records reach the time".to_string()));
        }
        views.find_map(|p| match &p.coverage {
            Covered::Yes => None,
            Covered::Uncertain(why) | Covered::No(why) => Some((*host, why.to_string())),
        })
    })
}

impl Evidence {
    fn workloads(&self) -> BTreeSet<&WorkloadKey> {
        self.pods.iter().map(|(w, _)| w).collect()
    }
}

/// The pod a member is in, by its UID, or by its name where its cgroup holds no UID: one
/// incarnation, so that two replicas of one workload are never one pod.
fn pod_of(m: &crate::Member) -> Option<String> {
    infr_model::v2::pod_uid_of(&m.cgroup).map(|u| u.to_ascii_lowercase()).or_else(|| m.pod.as_ref().map(|p| format!("name:{p}")))
}

/// What one witness says of the pod a source came from: its resource, or its log's path.
#[derive(Default)]
struct Claimed {
    namespace: Option<String>,
    pod: Option<String>,
    uid: Option<String>,
    container: Option<String>,
}

/// Ties a source to the workload that sent it, or says why not. The association is the one the
/// map was made with, if any: it says which hosts a cluster's scope is.
pub fn tie(source: &Source, graph: &Graph, listening: &Listening, scope: &str, association: Option<&Association>) -> Tie {
    tie_in(source, graph, listening, scope, association.map(std::slice::from_ref).unwrap_or_default())
}

/// The same, with every association the map was made with: a project's clusters. A host's scope
/// reaches, besides its own workloads, those of each cluster whose roster names the host and
/// that have a member on it.
pub fn tie_in(source: &Source, graph: &Graph, listening: &Listening, scope: &str, associations: &[Association]) -> Tie {
    let a = |k: &str| source.attributes.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let resource = Claimed { namespace: a("k8s.namespace.name").map(str::to_string), pod: a("k8s.pod.name").map(str::to_string), uid: a("k8s.pod.uid").map(str::to_ascii_lowercase), container: a("k8s.container.name").map(str::to_string) };
    let path = source.log_path.as_deref().and_then(pod_of_log_path).map_or_else(Claimed::default, |(namespace, pod, uid, container)| Claimed { namespace: Some(namespace), pod: Some(pod), uid: Some(uid), container: Some(container) });
    // The path and the resource are two witnesses: neither overrides the other. A path naming an
    // old pod beside a resource naming its replacement is a line of neither, said so.
    for (what, r, p) in [("namespace", &resource.namespace, &path.namespace), ("pod", &resource.pod, &path.pod), ("pod UID", &resource.uid, &path.uid), ("container", &resource.container, &path.container)] {
        if let (Some(r), Some(p)) = (r, p)
            && r != p
        {
            return Tie::Untied { why: format!("the log path names {what} {p} and the resource {r}") };
        }
    }
    let either = |r: &Option<String>, p: &Option<String>| r.clone().or_else(|| p.clone());
    let (namespace, pod, uid, container_name) = (either(&resource.namespace, &path.namespace), either(&resource.pod, &path.pod), either(&resource.uid, &path.uid), either(&resource.container, &path.container));
    let reach = &Reach::of(scope, associations);
    let members = || graph.workloads.iter().filter(|w| reach.workload(&w.key)).flat_map(|w| w.members.iter().filter(|m| reach.on(&w.key, m.producer)).map(move |m| (&w.key, m)));
    let mut found: Vec<Evidence> = Vec::new();

    if let Some(id) = a("container.id") {
        let id = id.to_ascii_lowercase();
        let id = id.rsplit("://").next().unwrap_or(&id).to_string();
        let matches = |full: &str| full == id || (id.len() >= 12 && full.starts_with(&id));
        let pods = members().filter(|(_, m)| m.container_id.as_deref().is_some_and(matches)).map(|(k, m)| (k.clone(), pod_of(m))).collect();
        // A full ID is one container's wherever it runs; a prefix is one only among those seen.
        found.push(Evidence { rule: "container-id", said: format!("container {id}"), pods, needs_every_host: id.len() < 64 });
    }
    if let Some(uid) = &uid {
        let pods = members()
            .filter(|(_, m)| infr_model::v2::pod_uid_of(&m.cgroup).is_some_and(|u| u.eq_ignore_ascii_case(uid)))
            .filter(|(_, m)| container_name.as_ref().is_none_or(|c| m.container.as_ref() == Some(c)))
            .map(|(k, m)| (k.clone(), pod_of(m)))
            .collect();
        found.push(Evidence { rule: "pod-uid", said: format!("pod UID {uid}"), pods, needs_every_host: false });
    }
    if let (Some(pod), Some(namespace)) = (&pod, &namespace) {
        let pods = members().filter(|(k, m)| m.pod.as_ref() == Some(pod) && &k.namespace == namespace).map(|(k, m)| (k.clone(), pod_of(m))).collect();
        found.push(Evidence { rule: "pod-name", said: format!("pod {namespace}/{pod}"), pods, needs_every_host: true });
    }
    let instance = a("service.instance.id");
    let mut scrape_refusal = None;
    if let Some(instance) = instance.filter(|i| i.contains(':')) {
        match scrape_address(instance) {
            Ok((ip, _)) if ip.is_loopback() => scrape_refusal = Some(format!("{instance} is a loopback address: any pod's own")),
            Ok((ip, port)) => {
                let holds = |l: &crate::ListenerView| (l.bind.ip == ip && l.bind.port == port) || (l.bind.ip.is_unspecified() && l.bind.port == port && l.addresses.iter().any(|x| x.ip == ip));
                let listeners: Vec<&crate::ListenerView> = listening.listeners.iter().filter(|l| holds(l)).collect();
                let sure = listeners.iter().all(|l| l.presence == Presence::Present && l.holders_complete);
                // Each holder's pod is the pod of the member that is that process.
                let pod_of_process = |l: &crate::ListenerView, h: &crate::Holder| graph.workloads.iter().flat_map(|w| &w.members).find(|m| m.producer == l.producer && m.process == h.process).and_then(pod_of);
                let pods: BTreeSet<(WorkloadKey, Option<String>)> = listeners.iter().flat_map(|l| l.holders.iter().filter_map(move |h| h.workload.clone().filter(|w| reach.on(w, l.producer)).map(|w| (w, pod_of_process(l, h))))).collect();
                if !sure {
                    scrape_refusal = Some(format!("the listener on {instance} was not seen whole at the time"));
                } else {
                    found.push(Evidence { rule: "scrape-address", said: format!("listener {instance}"), pods, needs_every_host: true });
                }
            }
            Err(why) => scrape_refusal = Some(format!("{instance}: {why}")),
        }
    }

    // A host in the scope whose records for the time have not arrived may hold what the source names.
    let unseen = not_covered(&hosts_of(scope, graph, listening, associations), graph, listening);
    // Every identity given must name something, one workload's one pod, and the same pod.
    if let Some(e) = found.iter().find(|e| e.pods.is_empty()) {
        // Silence is evidence only from hosts that were seen.
        if let Some((producer, why)) = &unseen {
            return Tie::Untied { why: format!("host {producer} was not covered at the time ({why}), so {} may be there unseen", e.said) };
        }
        return Tie::Untied { why: format!("{} names no workload in {scope} at the time", e.said) };
    }
    if let Some(e) = found.iter().find(|e| e.workloads().len() > 1) {
        let names: Vec<String> = e.workloads().iter().map(|w| format!("{}/{}", w.namespace, w.name)).collect();
        return Tie::Untied { why: format!("{} matches {}", e.said, names.join(" and ")) };
    }
    if let Some(e) = found.iter().find(|e| e.pods.len() > 1) {
        let w = e.workloads().into_iter().next().expect("one, checked above");
        return Tie::Untied { why: format!("{} matches {} pods of {}/{}", e.said, e.pods.len(), w.namespace, w.name) };
    }
    if let Some(first) = found.first() {
        // Rules agree when they name the same pod: a container of one replica and the UID of another are not one source.
        if let Some(other) = found.iter().find(|e| e.pods != first.pods) {
            return Tie::Untied { why: format!("{} and {} disagree", first.said, other.said) };
        }
        // With a host not covered, only evidence that is one pod's wherever it is ties, and names the tie.
        let tying = match &unseen {
            None => first,
            Some((producer, why)) => match found.iter().find(|e| !e.needs_every_host) {
                Some(e) => e,
                None => return Tie::Untied { why: format!("host {producer} was not covered at the time ({why}), so {} may be another pod's there", first.said) },
            },
        };
        let workload = first.pods.iter().next().map(|(w, _)| w.clone()).expect("one, checked above");
        return Tie::Tied { workload, rule: tying.rule };
    }
    Tie::Untied { why: scrape_refusal.unwrap_or_else(|| "the attributes name no container, pod or address".into()) }
}

/// A source tied at both ends of a window: the same tie, or untied because it changed hands.
pub fn over_window(first: Tie, last: Tie) -> Tie {
    match (&first, &last) {
        (Tie::Tied { workload: a, .. }, Tie::Tied { workload: b, .. }) if a != b => Tie::Untied { why: format!("it was {}/{} and then {}/{} within the window: ask a shorter window", a.namespace, a.name, b.namespace, b.name) },
        (Tie::Tied { .. }, Tie::Untied { why }) | (Tie::Untied { why }, Tie::Tied { .. }) => Tie::Untied { why: format!("tied at one end of the window only: {why}") },
        _ => last,
    }
}

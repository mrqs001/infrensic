//! Grouping processes into workloads. Every rule here can be replaced without touching what is stored.

use infr_model::v2::{ContainerState, Id128, PodState, ProcessState, Runtime};

use crate::{Certainty, WorkloadKey, WorkloadKind};

pub(crate) struct Grouping {
    pub key: WorkloadKey,
    pub certainty: Certainty,
    pub basis: &'static str,
    pub container: Option<String>,
    /// The pod's full name, for a process in one. Two pods whose names lose different
    /// suffixes can come out as one workload, and this is what still tells them apart.
    pub pod: Option<String>,
}

/// The unit a cgroup path is under, and whose service manager runs it: `-` for the system's,
/// `user:<uid>` for a user's.
///
/// It is the outermost unit under its manager. A service may make cgroups of its own below its
/// unit and call them anything, `fake.service` included, and they are still that service.
fn unit_of(cgroup: &str) -> Option<(String, String)> {
    let segments: Vec<&str> = cgroup.split('/').filter(|s| !s.is_empty()).collect();
    let is_unit = |s: &&str| s.ends_with(".service") || s.ends_with(".scope");
    let mut manager = "-".to_string();
    for (i, segment) in segments.iter().enumerate() {
        // A user's service manager is a unit of the system's, and what runs under it is its own.
        if manager == "-"
            && let Some(uid) = segment.strip_prefix("user@").and_then(|rest| rest.strip_suffix(".service"))
            && segments[i + 1..].iter().any(&is_unit)
        {
            manager = format!("user:{uid}");
            continue;
        }
        if is_unit(segment) {
            // A user's service manager keeps itself in `init.scope` under its own unit. It is
            // that unit of the system's manager, which is what systemd itself says of it.
            if *segment == "init.scope" && i > 0 && manager != "-" {
                return Some((segments[i - 1].to_string(), "-".to_string()));
            }
            return Some((segment.to_string(), manager));
        }
    }
    None
}

/// The container a Podman monitor process watches, from the scope it runs in.
pub(crate) fn podman_monitor_of(cgroup: &str) -> Option<&str> {
    let id = cgroup.split('/').find_map(|s| s.strip_prefix("libpod-conmon-")?.strip_suffix(".scope"))?;
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

/// Characters Kubernetes uses for generated name suffixes. It has no vowels, so an ordinary
/// word such as `cache` is not mistaken for a suffix.
const POD_HASH_ALPHABET: &str = "bcdfghjklmnpqrstvwxz2456789";

fn is_pod_hash(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| POD_HASH_ALPHABET.contains(c))
}

/// A pod's name with its generated suffix removed. An inference: the agent does not see who
/// owns a pod, and a bare pod really named `cache-1` comes out as `cache`.
pub(crate) fn strip_pod_suffix(pod: &str) -> &str {
    let mut parts = pod.rsplitn(3, '-');
    if let (Some(last), Some(middle), Some(rest)) = (parts.next(), parts.next(), parts.next())
        && last.len() == 5
        && is_pod_hash(last)
        && (8..=10).contains(&middle.len())
        && is_pod_hash(middle)
    {
        return rest;
    }
    match pod.rsplit_once('-') {
        Some((rest, last)) if last.len() == 5 && is_pod_hash(last) => rest,
        Some((rest, last)) if !last.is_empty() && last.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => pod,
    }
}

/// Which workload a process belongs to. `containers` is every description of the container
/// its cgroup names, one per store that has one, and `cluster` the cluster its producer has
/// been associated with.
pub(crate) fn classify(producer: Id128, p: &ProcessState, containers: &[&ContainerState], cluster: Option<&str>) -> Grouping {
    let Some(id) = &p.container_id else {
        // Podman's monitor runs beside the container it watches. It is grouped with that
        // container when Podman's own store describes it, and is not said to be in it.
        if podman_monitor_of(&p.cgroup).is_some()
            && let [described] = containers
            && described.key.runtime == Runtime::Podman
            && let Some(grouping) = in_container(producer, described, cluster)
        {
            return Grouping { basis: "podman-monitor", container: None, ..grouping };
        }
        return on_host(producer, p);
    };
    // An undescribed container is known by its whole ID. A prefix is for a display to make.
    let unidentified = |basis| Grouping { key: WorkloadKey { authority: format!("host:{producer}"), kind: WorkloadKind::Unidentified, namespace: "-".into(), name: format!("container:{id}") }, certainty: Certainty::Unknown, basis, container: None, pod: None };
    if containers.is_empty() {
        return unidentified("container-not-described");
    }
    // A kubelet's container that Docker also describes is one container. The kubelet's
    // description says which pod it is, and Docker's name for it is the kubelet's own making.
    // That holds for Docker and for nothing else.
    let pods: Vec<&&ContainerState> = containers.iter().filter(|c| c.pod.is_some()).collect();
    let rest_is_docker = containers.iter().filter(|c| c.pod.is_none()).all(|c| c.key.runtime == Runtime::Docker);
    let described: Vec<&&ContainerState> = if !pods.is_empty() && rest_is_docker { pods } else { containers.iter().collect() };
    let groupings: Vec<Option<Grouping>> = described.into_iter().map(|c| in_container(producer, c, cluster)).collect();
    let Some(Some(first)) = groupings.first() else {
        // The first description gives no name. If another does, they disagree.
        return unidentified(if groupings.iter().all(Option::is_none) { "container-has-no-name" } else { "container-described-twice" });
    };
    // Two stores describe a container with this ID, and the process names only the ID. If
    // they agree on the workload, that much is known. Where they differ within it, on which
    // pod or which container, that part is left unsaid. If they disagree on the workload, or
    // one of them has no name for it, nothing says which of them the process is in.
    if !groupings.iter().all(|g| g.as_ref().is_some_and(|g| g.key == first.key)) {
        return unidentified("container-described-twice");
    }
    let same = |field: fn(&Grouping) -> &Option<String>| groupings.iter().flatten().all(|g| field(g) == field(first));
    Grouping { key: first.key.clone(), certainty: first.certainty, basis: first.basis, container: if same(|g| &g.container) { first.container.clone() } else { None }, pod: if same(|g| &g.pod) { first.pod.clone() } else { None } }
}

fn in_container(producer: Id128, c: &ContainerState, cluster: Option<&str>) -> Option<Grouping> {
    let host = format!("host:{producer}");
    let key = |authority: String, kind, namespace: &str, name: &str| WorkloadKey { authority, kind, namespace: namespace.to_string(), name: name.to_string() };
    if let Some(pod) = &c.pod {
        // Kubernetes workloads are named within a cluster. Until the server has been told
        // which producers are one cluster, each kubelet's host stands alone.
        let authority = cluster.map_or(host, |name| format!("cluster:{name}"));
        return Some(Grouping { key: key(authority, WorkloadKind::K8s, &pod.namespace, strip_pod_suffix(&pod.name)), certainty: Certainty::Inferred, basis: "pod-name", container: c.container_name.clone(), pod: Some(pod.name.clone()) });
    }
    if let Some(compose) = &c.compose {
        return Some(Grouping { key: key(host, WorkloadKind::Compose, &compose.project, &compose.service), certainty: Certainty::Exact, basis: "compose-labels", container: c.name.clone(), pod: None });
    }
    let name = c.name.as_ref()?;
    Some(Grouping { key: key(host, WorkloadKind::Container, "-", name), certainty: Certainty::Exact, basis: "container-name", container: Some(name.clone()), pod: None })
}

/// A process known only to be under a pod: which pod, and no container.
pub(crate) fn in_pod(producer: Id128, pod: &PodState, cluster: Option<&str>) -> Grouping {
    let authority = cluster.map_or(format!("host:{producer}"), |name| format!("cluster:{name}"));
    Grouping { key: WorkloadKey { authority, kind: WorkloadKind::K8s, namespace: pod.namespace.clone(), name: strip_pod_suffix(&pod.name).to_string() }, certainty: Certainty::Inferred, basis: "pod-uid", container: None, pod: Some(pod.name.clone()) }
}

fn on_host(producer: Id128, p: &ProcessState) -> Grouping {
    let host = format!("host:{producer}");
    let key = |kind, namespace: &str, name: &str| WorkloadKey { authority: host.clone(), kind, namespace: namespace.to_string(), name: name.to_string() };
    if let Some((unit, manager)) = unit_of(&p.cgroup) {
        return Grouping { key: key(WorkloadKind::Unit, &manager, &unit), certainty: Certainty::Exact, basis: "systemd-unit", container: None, pod: None };
    }
    // An interpreter's script says more about what this is than the interpreter does.
    if let Some(script) = p.published.iter().find(|n| n.source == "argv:script") {
        return Grouping { key: key(WorkloadKind::Process, "-", &script.name), certainty: Certainty::Inferred, basis: "script-name", container: None, pod: None };
    }
    let name = p.exe.rsplit('/').next().filter(|b| !b.is_empty()).unwrap_or(&p.comm);
    Grouping { key: key(WorkloadKind::Process, "-", name), certainty: Certainty::Inferred, basis: "executable-name", container: None, pod: None }
}

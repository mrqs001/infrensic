//! The naming chain: which name a process gets, and why.

use infr_model::NameRule;

use super::ProcInfo;

/// Characters Kubernetes uses for generated name suffixes. It has no vowels,
/// so an ordinary word such as `cache` is not mistaken for a suffix.
const POD_HASH_ALPHABET: &str = "bcdfghjklmnpqrstvwxz2456789";

fn is_pod_hash(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| POD_HASH_ALPHABET.contains(c))
}

/// Derives a workload name from a pod name by stripping a Kubernetes-generated suffix.
pub fn strip_pod_suffix(pod: &str) -> &str {
    let mut parts = pod.rsplitn(3, '-');
    if let (Some(last), Some(middle), Some(rest)) = (parts.next(), parts.next(), parts.next())
        && last.len() == 5
        && is_pod_hash(last)
        && (8..=10).contains(&middle.len())
        && is_pod_hash(middle)
    {
        return rest; // Deployment: <name>-<replicaset hash>-<pod hash>
    }
    match pod.rsplit_once('-') {
        Some((rest, last)) if last.len() == 5 && is_pod_hash(last) => rest, // DaemonSet or ReplicaSet
        Some((rest, last)) if !last.is_empty() && last.chars().all(|c| c.is_ascii_digit()) => rest, // StatefulSet
        _ => pod,
    }
}

fn otel_name(p: &ProcInfo) -> Option<(String, &'static str)> {
    if let Some(name) = p.environ.get("OTEL_SERVICE_NAME").filter(|v| !v.is_empty()) {
        return Some((name.clone(), "env:OTEL_SERVICE_NAME"));
    }
    let attrs = p.environ.get("OTEL_RESOURCE_ATTRIBUTES")?;
    attrs
        .split(',')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, v)| k.trim() == "service.name" && !v.trim().is_empty())
        .map(|(_, v)| (v.trim().to_string(), "env:OTEL_RESOURCE_ATTRIBUTES"))
}

fn systemd_unit(cgroup: &str) -> Option<&str> {
    cgroup.rsplit('/').next()?.strip_suffix(".service").filter(|n| !n.is_empty())
}

/// Returns the name, the namespace, the rule that produced the name and what it was read from.
pub fn name_service(p: &ProcInfo) -> (String, String, NameRule, String) {
    let namespace = p.k8s_namespace.clone().unwrap_or_else(|| "-".to_string());
    if let Some((name, source)) = otel_name(p) {
        return (name, namespace, NameRule::AppPublished, source.to_string());
    }
    if p.cgroup.contains("kubepods")
        && let Some(pod) = p.environ.get("HOSTNAME").filter(|h| !h.is_empty())
    {
        return (strip_pod_suffix(pod).to_string(), namespace, NameRule::Workload, "k8s:hostname".to_string());
    }
    if let Some(unit) = systemd_unit(&p.cgroup) {
        return (unit.to_string(), namespace, NameRule::Workload, "systemd:unit".to_string());
    }
    let base = p.exe.rsplit('/').next().filter(|b| !b.is_empty()).unwrap_or(&p.comm);
    (base.to_string(), namespace, NameRule::Executable, "proc:exe".to_string())
}

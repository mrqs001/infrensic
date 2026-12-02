//! Cgroups: every cgroup a process is in, and each systemd unit or pod cgroup above one. Read
//! from cgroup v2, from v1 where a controller is mounted there, or from both on a hybrid host.
//!
//! A cgroup is named by its path, as a process's `/proc/<pid>/cgroup` gives it, and by its
//! directory's inode. One made again under the same path, which is what a restarted unit or
//! container is, has another directory and so is another subject; one that lives through an
//! agent restart is the same.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use infr_model::v2::{ProcessState, Samples, Subject};

use super::{Roots, Verdict, is_gone, pairs, samples, small};

/// A limit of v1's memory controller at or above this is no limit: the kernel's "unlimited" is
/// the largest page-aligned 64-bit number.
const V1_UNLIMITED: u64 = 1 << 62;

/// Where the hierarchies are mounted, under the host root.
#[derive(Debug, Default)]
struct Layout {
    unified: Option<PathBuf>,
    /// v1 controller to its mount: `cpu`, `cpuacct`, `memory`, `pids`.
    v1: BTreeMap<String, PathBuf>,
    /// A cgroup mount whose root is not the hierarchy's own: the agent is in a cgroup namespace,
    /// and the paths processes give are not the paths under the mounts.
    namespaced: bool,
}

fn layout(roots: &Roots) -> std::io::Result<Layout> {
    let text = small(&roots.proc.join("1/mountinfo"))?;
    let mut out = Layout::default();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let l: Vec<&str> = left.split_whitespace().collect();
        let (root, mount) = (
            l.get(3).copied().unwrap_or("/"),
            l.get(4).copied().unwrap_or(""),
        );
        let r: Vec<&str> = right.split_whitespace().collect();
        if matches!(r.first(), Some(&"cgroup2") | Some(&"cgroup")) && root != "/" {
            out.namespaced = true;
        }
        match r.first() {
            Some(&"cgroup2") => out.unified = Some(roots.under_host(mount)),
            Some(&"cgroup") => {
                for option in r.get(2).unwrap_or(&"").split(',') {
                    if ["cpu", "cpuacct", "memory", "pids"].contains(&option) {
                        out.v1.insert(option.to_string(), roots.under_host(mount));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Whether a cgroup, by the last part of its path, is a systemd unit or a Kubernetes pod.
fn unit_or_pod(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    last.ends_with(".service")
        || last.ends_with(".scope")
        || last.starts_with("pod")
        || (last.contains("-pod") && last.ends_with(".slice"))
}

/// The cgroups to read: each a process is in, and each unit or pod above one. With one process
/// in each, whose v1 controller paths say whether that controller keeps the cgroup apart.
fn wanted(processes: &[ProcessState]) -> BTreeMap<String, &ProcessState> {
    let mut out: BTreeMap<String, &ProcessState> = BTreeMap::new();
    for p in processes {
        if p.cgroup.is_empty() || p.cgroup == "/" {
            continue;
        }
        out.entry(p.cgroup.clone()).or_insert(p);
        let mut path = p.cgroup.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            if parent.is_empty() {
                break;
            }
            if unit_or_pod(parent) {
                out.entry(parent.to_string()).or_insert(p);
            }
            path = parent;
        }
    }
    out
}

pub fn read(roots: &Roots, processes: &[ProcessState]) -> (Vec<Samples>, Verdict) {
    let mut verdict = Verdict::whole();
    let layout = match layout(roots) {
        Ok(l) if l.namespaced => {
            verdict.miss("the agent is in a cgroup namespace of its own, so its cgroup paths are not the host's");
            return (Vec::new(), verdict);
        }
        Ok(l) if l.unified.is_some() || !l.v1.is_empty() => l,
        Ok(_) => {
            verdict.miss("no cgroup filesystem is mounted");
            return (Vec::new(), verdict);
        }
        Err(e) => {
            verdict.miss(format!("/proc/1/mountinfo: {e}"));
            return (Vec::new(), verdict);
        }
    };
    let mut out = Vec::new();
    let wanted = wanted(processes);
    for (path, member) in &wanted {
        // A v1 controller keeps this cgroup apart only where the member's path in it is the
        // member's own cgroup path. Otherwise the controller would answer for something else,
        // the whole host as often as not.
        let v1_paths = if layout.v1.is_empty() {
            BTreeMap::new()
        } else {
            v1_paths(roots, member)
        };
        let v1 = |controller: &str| -> Option<PathBuf> {
            let mount = layout.v1.get(controller)?;
            (v1_paths.get(controller).map(String::as_str) == Some(member.cgroup.as_str()))
                .then(|| mount.join(path.trim_start_matches('/')))
        };
        let v2 = layout
            .unified
            .as_ref()
            .map(|u| u.join(path.trim_start_matches('/')));
        // Its directory, which says whether it is the one first seen under this path.
        let dir = v2
            .clone()
            .filter(|d| d.is_dir())
            .or_else(|| v1("memory"))
            .or_else(|| v1("cpuacct"))
            .or_else(|| v1("cpu"));
        let inode = match dir.as_deref().map(std::fs::metadata) {
            Some(Ok(m)) => m.ino(),
            Some(Err(e)) if is_gone(&e) => {
                verdict.gone += 1;
                continue;
            }
            Some(Err(e)) => {
                verdict.miss(format!("{path}: {e}"));
                continue;
            }
            None => {
                verdict.gone += 1;
                continue;
            }
        };
        let mut values = BTreeMap::new();
        let mut missing: Vec<&str> = Vec::new();
        // CPU
        let cpu_v1 = layout.v1.contains_key("cpuacct") || layout.v1.contains_key("cpu");
        let cpu_ok = if cpu_v1 {
            read_cpu_v1(
                v1("cpuacct").as_deref(),
                v1("cpu").as_deref(),
                roots.ticks_per_second,
                &mut values,
            )
        } else {
            v2.as_deref().is_some_and(|d| read_cpu_v2(d, &mut values))
        };
        if !cpu_ok {
            missing.push("CPU");
        }
        // Memory
        let memory_ok = if layout.v1.contains_key("memory") {
            v1("memory").is_some_and(|d| read_memory_v1(&d, &mut values))
        } else {
            v2.as_deref()
                .is_some_and(|d| read_memory_v2(d, &mut values))
        };
        if !memory_ok {
            missing.push("memory");
        }
        // Tasks
        let pids = if layout.v1.contains_key("pids") {
            v1("pids")
        } else {
            v2.clone()
        };
        match pids.map(|d| small(&d.join("pids.current"))) {
            Some(Ok(t)) => {
                if let Ok(n) = t.trim().parse::<u64>() {
                    values.insert("tasks".to_string(), n as f64);
                }
            }
            _ => missing.push("tasks"),
        }
        if values.is_empty() {
            // Nothing at all: gone while it was read, or nothing keeps it apart.
            if dir.as_deref().is_some_and(|d| !d.exists()) {
                verdict.gone += 1;
            } else {
                verdict.miss(format!("{path}: nothing accounts it"));
            }
            continue;
        }
        if !missing.is_empty() {
            verdict.miss(format!("{path}: no {}", missing.join(", ")));
        }
        // The limit that binds: the lowest of its own and every cgroup's above it.
        let memory_root = if layout.v1.contains_key("memory") {
            v1("memory").map(|_| layout.v1["memory"].clone())
        } else {
            layout.unified.clone()
        };
        if let Some(root) = memory_root {
            let mut lowest: Option<f64> = None;
            let mut at = path.as_str();
            loop {
                let dir = root.join(at.trim_start_matches('/'));
                if let Some(limit) = memory_limit(&dir) {
                    lowest = Some(lowest.map_or(limit, |l: f64| l.min(limit)));
                }
                match at.rsplit_once('/') {
                    Some((parent, _)) if !parent.is_empty() => at = parent,
                    _ => break,
                }
            }
            if let Some(l) = lowest {
                values.insert("memory_effective_limit_bytes".to_string(), l);
            }
        }
        out.push(samples(
            Subject::Cgroup {
                path: path.clone(),
                inode,
            },
            values,
        ));
    }
    (out, verdict)
}

/// A cgroup's own memory limit, from v2's `memory.max` or v1's `memory.limit_in_bytes`. None when
/// there is none or it cannot be read.
fn memory_limit(dir: &Path) -> Option<f64> {
    if let Ok(t) = small(&dir.join("memory.max")) {
        return t.trim().parse::<u64>().ok().map(|x| x as f64);
    }
    let t = small(&dir.join("memory.limit_in_bytes")).ok()?;
    t.trim()
        .parse::<u64>()
        .ok()
        .filter(|x| *x < V1_UNLIMITED)
        .map(|x| x as f64)
}

/// A process's path in each v1 controller.
fn v1_paths(roots: &Roots, member: &ProcessState) -> BTreeMap<String, String> {
    let Ok(text) = small(&roots.proc.join(member.key.pid.to_string()).join("cgroup")) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let mut it = line.splitn(3, ':');
        let (Some(_), Some(controllers), Some(path)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        for c in controllers.split(',') {
            out.insert(c.to_string(), path.to_string());
        }
    }
    out
}

fn put(values: &mut BTreeMap<String, f64>, name: &str, x: f64) {
    values.insert(name.to_string(), x);
}

fn read_cpu_v2(dir: &Path, values: &mut BTreeMap<String, f64>) -> bool {
    let Ok(text) = small(&dir.join("cpu.stat")) else {
        return false;
    };
    let s = pairs(&text);
    let Some(usage) = s.get("usage_usec") else {
        return false;
    };
    put(values, "cpu_seconds", *usage as f64 / 1e6);
    for (field, name, scale) in [
        ("user_usec", "cpu_user_seconds", 1e6),
        ("system_usec", "cpu_system_seconds", 1e6),
        ("nr_periods", "cpu_periods", 1.0),
        ("nr_throttled", "cpu_throttled_periods", 1.0),
        ("throttled_usec", "cpu_throttled_seconds", 1e6),
    ] {
        if let Some(x) = s.get(field) {
            put(values, name, *x as f64 / scale);
        }
    }
    if let Ok(max) = small(&dir.join("cpu.max")) {
        let f: Vec<&str> = max.split_whitespace().collect();
        if let [quota, period] = f[..]
            && let (Ok(q), Ok(p)) = (quota.parse::<f64>(), period.parse::<f64>())
            && p > 0.0
        {
            put(values, "cpu_limit_cores", q / p);
        }
    }
    true
}

fn read_cpu_v1(
    cpuacct: Option<&Path>,
    cpu: Option<&Path>,
    ticks_per_second: u64,
    values: &mut BTreeMap<String, f64>,
) -> bool {
    let mut ok = false;
    if let Some(d) = cpuacct {
        if let Ok(t) = small(&d.join("cpuacct.usage"))
            && let Ok(ns) = t.trim().parse::<u64>()
        {
            put(values, "cpu_seconds", ns as f64 / 1e9);
            ok = true;
        }
        if let Ok(t) = small(&d.join("cpuacct.stat")) {
            let s = pairs(&t);
            let tps = ticks_per_second.max(1) as f64;
            if let Some(u) = s.get("user") {
                put(values, "cpu_user_seconds", *u as f64 / tps);
            }
            if let Some(u) = s.get("system") {
                put(values, "cpu_system_seconds", *u as f64 / tps);
            }
        }
    }
    if let Some(d) = cpu {
        if let Ok(t) = small(&d.join("cpu.stat")) {
            let s = pairs(&t);
            for (field, name, scale) in [
                ("nr_periods", "cpu_periods", 1.0),
                ("nr_throttled", "cpu_throttled_periods", 1.0),
                ("throttled_time", "cpu_throttled_seconds", 1e9),
            ] {
                if let Some(x) = s.get(field) {
                    put(values, name, *x as f64 / scale);
                }
            }
        }
        if let (Ok(q), Ok(p)) = (
            small(&d.join("cpu.cfs_quota_us")),
            small(&d.join("cpu.cfs_period_us")),
        ) && let (Ok(q), Ok(p)) = (q.trim().parse::<i64>(), p.trim().parse::<i64>())
            && q > 0
            && p > 0
        {
            put(values, "cpu_limit_cores", q as f64 / p as f64);
        }
    }
    ok
}

fn read_memory_v2(dir: &Path, values: &mut BTreeMap<String, f64>) -> bool {
    let Ok(current) = small(&dir.join("memory.current")) else {
        return false;
    };
    let Ok(current) = current.trim().parse::<u64>() else {
        return false;
    };
    put(values, "memory_bytes", current as f64);
    if let Ok(max) = small(&dir.join("memory.max"))
        && let Ok(max) = max.trim().parse::<u64>()
    {
        put(values, "memory_limit_bytes", max as f64);
    }
    if let Ok(t) = small(&dir.join("memory.stat")) {
        let s = pairs(&t);
        // As cAdvisor counts it: what is in use less the file pages that could be dropped first.
        if let Some(inactive) = s.get("inactive_file") {
            put(
                values,
                "memory_working_set_bytes",
                current.saturating_sub(*inactive) as f64,
            );
        }
        if let Some(x) = s.get("anon") {
            put(values, "memory_anon_bytes", *x as f64);
        }
        if let Some(x) = s.get("file") {
            put(values, "memory_file_bytes", *x as f64);
        }
    }
    if let Ok(t) = small(&dir.join("memory.events"))
        && let Some(n) = pairs(&t).get("oom_kill")
    {
        put(values, "oom_kills", *n as f64);
    }
    true
}

fn read_memory_v1(dir: &Path, values: &mut BTreeMap<String, f64>) -> bool {
    let Ok(usage) = small(&dir.join("memory.usage_in_bytes")) else {
        return false;
    };
    let Ok(usage) = usage.trim().parse::<u64>() else {
        return false;
    };
    put(values, "memory_bytes", usage as f64);
    if let Ok(limit) = small(&dir.join("memory.limit_in_bytes"))
        && let Ok(limit) = limit.trim().parse::<u64>()
        && limit < V1_UNLIMITED
    {
        put(values, "memory_limit_bytes", limit as f64);
    }
    if let Ok(t) = small(&dir.join("memory.stat")) {
        let s = pairs(&t);
        if let Some(inactive) = s.get("total_inactive_file") {
            put(
                values,
                "memory_working_set_bytes",
                usage.saturating_sub(*inactive) as f64,
            );
        }
        if let Some(x) = s.get("total_rss") {
            put(values, "memory_anon_bytes", *x as f64);
        }
        if let Some(x) = s.get("total_cache") {
            put(values, "memory_file_bytes", *x as f64);
        }
    }
    // Counted here since kernel 4.13.
    if let Ok(t) = small(&dir.join("memory.oom_control"))
        && let Some(n) = pairs(&t).get("oom_kill")
    {
        put(values, "oom_kills", *n as f64);
    }
    true
}

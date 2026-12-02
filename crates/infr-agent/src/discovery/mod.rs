//! Service discovery from `/proc`, with no configuration.

mod naming;
mod procfs;

use std::collections::HashMap;
use std::rc::Rc;

use infr_model::{EntityId, EntityKind, NameRule, ServiceRecord, host_key, instance_key, service_key};

pub use naming::{name_service, strip_pod_suffix};
pub use procfs::{ProcError, ProcInfo, ProcRoot, read_proc};
pub(crate) use procfs::{parse_fib_trie, parse_if_inet6};

/// What identifies this host and the scope its service names live in.
#[derive(Clone, Debug)]
pub struct HostIdent {
    pub machine_id: String,
    pub boot_id: String,
    /// Fleet or cluster name. Two scopes may hold services with the same name.
    pub scope: String,
}

/// The result of one pass over `/proc`.
#[derive(Debug, Default)]
pub struct Scan {
    /// One record per process with at least one listening TCP socket.
    pub services: Vec<ServiceRecord>,
    /// Processes that exist but could not be read.
    pub denied: u32,
}

/// Builds the record for a process that was read from `/proc`.
pub fn service_record(host: &HostIdent, p: &ProcInfo, now_ns: u64) -> ServiceRecord {
    let (name, namespace, name_rule, name_source) = name_service(p);
    ServiceRecord {
        ts_ns: now_ns,
        host: EntityId::from_key(EntityKind::Host, &host_key(&host.machine_id)),
        service: EntityId::from_key(EntityKind::Service, &service_key(&host.scope, &namespace, &name)),
        instance: EntityId::from_key(
            EntityKind::Instance,
            &instance_key(&host.machine_id, &host.boot_id, p.pid, p.start_ticks),
        ),
        scope: host.scope.clone(),
        namespace,
        name,
        name_rule,
        name_source,
        pid: p.pid,
        start_ticks: p.start_ticks,
        boot_id: host.boot_id.clone(),
        netns: p.netns,
        exe: p.exe.clone(),
        container_id: p.container_id.clone(),
        listen: p.listen.clone(),
        exited_ts_ns: None,
    }
}

/// Describes one process, whether or not it listens. The agent calls this for a
/// connection endpoint it has not seen before.
pub fn describe(root: &ProcRoot, host: &HostIdent, pid: u32, now_ns: u64) -> Result<ServiceRecord, ProcError> {
    read_proc(root, pid).map(|p| service_record(host, &p, now_ns))
}

/// Describes a process that has already exited, from what the kernel captured
/// while it was alive. The name is the kernel's `comm`, which is all that is left.
pub fn describe_from_kernel(
    host: &HostIdent,
    pid: u32,
    start_ticks: u64,
    netns: u32,
    comm: &str,
    now_ns: u64,
) -> ServiceRecord {
    let namespace = "-".to_string();
    ServiceRecord {
        ts_ns: now_ns,
        host: EntityId::from_key(EntityKind::Host, &host_key(&host.machine_id)),
        service: EntityId::from_key(EntityKind::Service, &service_key(&host.scope, &namespace, comm)),
        instance: EntityId::from_key(
            EntityKind::Instance,
            &instance_key(&host.machine_id, &host.boot_id, pid, start_ticks),
        ),
        scope: host.scope.clone(),
        namespace,
        name: comm.to_string(),
        name_rule: NameRule::Executable,
        name_source: "kernel:comm".to_string(),
        pid,
        start_ticks,
        boot_id: host.boot_id.clone(),
        netns,
        exe: String::new(),
        container_id: None,
        listen: Vec::new(),
        exited_ts_ns: None,
    }
}

/// Reads every readable process once, and counts the ones that exist and could not be read.
/// Socket tables are parsed once per network namespace, not once per process.
pub fn read_all(root: &ProcRoot) -> (Vec<ProcInfo>, u32) {
    let mut procs = Vec::new();
    let mut denied = 0;
    let mut views: HashMap<u32, Rc<procfs::NetnsView>> = HashMap::new();
    for pid in procfs::pids(root) {
        match procfs::read_proc_cached(root, pid, &mut views) {
            Ok(p) => procs.push(p),
            Err(ProcError::Vanished) => {}
            Err(ProcError::Denied(_)) => denied += 1,
        }
    }
    (procs, denied)
}

/// One pass over `/proc`, keeping the processes that listen on TCP.
pub fn scan(root: &ProcRoot, host: &HostIdent, now_ns: u64) -> Scan {
    let (procs, denied) = read_all(root);
    Scan {
        services: procs.iter().filter(|p| !p.listen.is_empty()).map(|p| service_record(host, p, now_ns)).collect(),
        denied,
    }
}

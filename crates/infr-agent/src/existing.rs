//! Connections that were already open when the agent looked, read from `/proc`.

use infr_model::{ConnEvent, ConnRecord, Role, ServiceRecord};

use crate::discovery::{HostIdent, ProcRoot, read_all, service_record};

/// Returns one `Existing` record per established TCP connection, and a service
/// record for every process that holds one, listener or not.
///
/// The role is `Server` when the connection's local address is one that some process in the same
/// network namespace listens on, else `Client`. The listener need not belong to the process that
/// holds the connection: a server may hand an accepted socket to a child that has closed its copy
/// of the listener. Byte counters are zero: `/proc` does not carry them.
pub fn existing_connections(root: &ProcRoot, host: &HostIdent, now_ns: u64) -> (Vec<ServiceRecord>, Vec<ConnRecord>) {
    let (procs, _denied) = read_all(root);
    let listeners: std::collections::HashSet<(u32, infr_model::SockAddr)> =
        procs.iter().flat_map(|p| p.listen.iter().map(move |addr| (p.netns, *addr))).collect();
    let mut services = Vec::new();
    let mut conns = Vec::new();
    for p in procs.iter().filter(|p| !p.established.is_empty()) {
        let service = service_record(host, p, now_ns);
        for (local, remote) in &p.established {
            conns.push(ConnRecord {
                ts_ns: now_ns,
                host: service.host,
                instance: service.instance,
                pid: p.pid,
                comm: p.comm.clone(),
                netns: p.netns,
                sock_id: 0,
                role: if listeners.contains(&(p.netns, *local)) { Role::Server } else { Role::Client },
                event: ConnEvent::Existing,
                local: *local,
                remote: *remote,
                requested: None,
                resolved: None,
                resolved_by: None,
                bytes_sent: 0,
                bytes_recv: 0,
                retransmits: 0,
                srtt_us: 0,
            });
        }
        services.push(service);
    }
    (services, conns)
}

/// Pre-existing client connections waiting for a NAT resolution.
///
/// A connection found in `/proc` has no connect-time evidence, so its backend can only come
/// from the connection tracker. That lookup is retried a few times before the record is written,
/// so each connection is written once, resolved when possible. The hold is bounded.
pub struct Hold {
    pending: Vec<(ConnRecord, u8)>,
    capacity: usize,
    max_attempts: u8,
}

impl Hold {
    pub fn new(capacity: usize, max_attempts: u8) -> Hold {
        Hold { pending: Vec::new(), capacity, max_attempts }
    }

    /// Takes a record to hold. Gives it straight back when the hold is full.
    pub fn push(&mut self, record: ConnRecord) -> Option<ConnRecord> {
        if self.pending.len() >= self.capacity {
            return Some(record);
        }
        self.pending.push((record, 0));
        None
    }

    /// Tries `resolve` on every held record. Returns the ones that resolved, and the ones
    /// that have now used up their attempts, unresolved.
    pub fn retry(&mut self, mut resolve: impl FnMut(&mut ConnRecord) -> bool) -> Vec<ConnRecord> {
        let mut ready = Vec::new();
        let mut keep = Vec::new();
        for (mut record, attempts) in self.pending.drain(..) {
            if resolve(&mut record) || attempts + 1 >= self.max_attempts {
                ready.push(record);
            } else {
                keep.push((record, attempts + 1));
            }
        }
        self.pending = keep;
        ready
    }

    pub fn drain(&mut self) -> Vec<ConnRecord> {
        self.pending.drain(..).map(|(r, _)| r).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

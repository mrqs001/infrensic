//! Connections as the kernel reports them, on their way into the ledger.
//!
//! The kernel programs name a socket by its address in kernel memory. That address never
//! leaves the agent, and it is used again for another socket once this one is freed. So the
//! ledger gives each connection an identity of its own when it opens, and the address is only
//! how the close finds its open.

use infr_bpf::edges::{EDGE_CLIENT, EDGE_CLOSE, EDGE_FAILED, EDGE_OPEN, EDGE_SERVER, EdgeEvent};
use infr_model::SockAddr;
use infr_model::v2::ProcessKey;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::snapshot::HostFacts;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A process on this host opened it.
    Opened,
    /// A process on this host accepted it.
    Accepted,
    Closed,
    /// The attempt ended without a connection.
    Failed,
}

#[derive(Clone, Debug)]
pub struct KernelConn {
    /// The socket's address in kernel memory. It ties a close to its open and goes no further.
    pub sock: u64,
    pub kind: Kind,
    /// The process as it was at that instant, or none when the kernel could not say when it started.
    pub process: Option<ProcessKey>,
    pub netns: u64,
    pub local: SockAddr,
    pub peer: SockAddr,
    /// The address the program asked for, when that was captured.
    pub requested: Option<SockAddr>,
    /// Where the kernel was seen to send it instead of its peer address, as it was made.
    pub backend: Option<SockAddr>,
}

fn addr(family: u16, bytes: &[u8; 16], port: u16) -> Option<SockAddr> {
    let ip = match family {
        2 => IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])),
        10 => IpAddr::V6(Ipv6Addr::from(*bytes)),
        _ => return None,
    };
    Some(SockAddr::new(ip, port))
}

/// One kernel event as the ledger takes it, and the event's own time on the kernel's
/// monotonic clock. `None` for an event this version does not understand: never guessed at.
pub fn from_edge(e: &EdgeEvent, facts: &HostFacts) -> Option<(KernelConn, u64)> {
    let kind = match (e.kind, e.role) {
        (EDGE_OPEN, EDGE_CLIENT) => Kind::Opened,
        (EDGE_OPEN, EDGE_SERVER) => Kind::Accepted,
        (EDGE_CLOSE, _) => Kind::Closed,
        (EDGE_FAILED, _) => Kind::Failed,
        _ => return None,
    };
    // A process is named by its PID and the tick it started in, the way /proc counts it.
    let process = (e.start_ns != 0 && e.pid != 0).then(|| ProcessKey { boot_id: facts.boot_id.clone(), pid: e.pid, start_ticks: (u128::from(e.start_ns) * u128::from(facts.ticks_per_second) / 1_000_000_000) as u64 });
    let conn = KernelConn {
        sock: e.sock,
        kind,
        process,
        netns: u64::from(e.netns),
        local: addr(e.family, &e.laddr, e.lport)?,
        peer: addr(e.family, &e.raddr, e.rport)?,
        requested: if e.has_req == 1 { addr(u16::from(e.req_family), &e.req_addr, e.req_port) } else { None },
        backend: None,
    };
    Some((conn, e.ts_ns))
}

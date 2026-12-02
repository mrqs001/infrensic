//! Turning kernel edge events into connection records.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use infr_bpf::edges::{EDGE_CLIENT, EDGE_CLOSE, EDGE_FAILED, EDGE_OPEN, EDGE_SERVER, EdgeEvent};
use infr_model::{ConnEvent, ConnRecord, EntityId, EntityKind, Role, SockAddr, host_key, instance_key};

use crate::discovery::HostIdent;

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
/// `/proc/<pid>/stat` reports start time in clock ticks of 10 ms.
const NS_PER_TICK: u64 = 10_000_000;

/// Converts the kernel's monotonic clock to wall-clock time.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Wall-clock nanoseconds since the Unix epoch, minus the monotonic clock.
    pub offset_ns: i128,
}

fn clock_ns(clock: libc::clockid_t) -> i128 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid timespec for the call to fill.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)
}

impl Clock {
    /// Reads both clocks now. Call again from time to time, because the wall clock can be stepped.
    pub fn sample() -> Clock {
        Clock { offset_ns: clock_ns(libc::CLOCK_REALTIME) - clock_ns(libc::CLOCK_MONOTONIC) }
    }

    pub fn to_unix_ns(&self, monotonic_ns: u64) -> u64 {
        (i128::from(monotonic_ns) + self.offset_ns).max(0) as u64
    }

    pub fn now_unix_ns() -> u64 {
        clock_ns(libc::CLOCK_REALTIME).max(0) as u64
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn addr(family: u16, bytes: &[u8; 16], port: u16) -> Option<SockAddr> {
    let ip = match family {
        AF_INET => IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])),
        AF_INET6 => IpAddr::V6(Ipv6Addr::from(*bytes)),
        _ => return None,
    };
    Some(SockAddr::new(ip, port))
}

pub struct Converter {
    pub host: HostIdent,
    pub clock: Clock,
    /// Random per agent run. Keeps kernel addresses out of the output.
    pub salt: u64,
}

impl Converter {
    /// The process start time in the unit `/proc/<pid>/stat` uses.
    pub fn start_ticks(e: &EdgeEvent) -> u64 {
        e.start_ns / NS_PER_TICK
    }

    pub fn comm(e: &EdgeEvent) -> String {
        let end = e.comm.iter().position(|b| *b == 0).unwrap_or(e.comm.len());
        String::from_utf8_lossy(&e.comm[..end]).into_owned()
    }

    /// `None` for an event this version does not understand. It is never guessed at.
    pub fn conn_record(&self, e: &EdgeEvent) -> Option<ConnRecord> {
        let event = match e.kind {
            EDGE_OPEN => ConnEvent::Open,
            EDGE_CLOSE => ConnEvent::Close,
            EDGE_FAILED => ConnEvent::Failed,
            _ => return None,
        };
        let role = match e.role {
            EDGE_CLIENT => Role::Client,
            EDGE_SERVER => Role::Server,
            _ => return None,
        };
        Some(ConnRecord {
            ts_ns: self.clock.to_unix_ns(e.ts_ns),
            host: EntityId::from_key(EntityKind::Host, &host_key(&self.host.machine_id)),
            instance: EntityId::from_key(
                EntityKind::Instance,
                &instance_key(&self.host.machine_id, &self.host.boot_id, e.pid, Self::start_ticks(e)),
            ),
            pid: e.pid,
            comm: Self::comm(e),
            netns: e.netns,
            // The same socket gives the same ID for its open and its close. The kernel address itself stays inside.
            sock_id: if e.sock == 0 { 0 } else { splitmix64(e.sock ^ self.salt).max(1) },
            role,
            event,
            local: addr(e.family, &e.laddr, e.lport)?,
            remote: addr(e.family, &e.raddr, e.rport)?,
            requested: if e.has_req == 1 { addr(u16::from(e.req_family), &e.req_addr, e.req_port) } else { None },
            resolved: None,
            resolved_by: None,
            bytes_sent: e.bytes_sent,
            bytes_recv: e.bytes_recv,
            retransmits: e.retransmits,
            srtt_us: e.srtt_us,
        })
    }
}

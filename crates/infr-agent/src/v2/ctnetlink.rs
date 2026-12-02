//! The connection tracker's table, read once over netlink when the agent starts.
//!
//! It says where connections that were already open were really sent: a pod that reached a
//! service address has, in this table, the pod that answered. `/proc/net/nf_conntrack` holds
//! the same and is absent on current distributions.
//!
//! Asking the kernel for a netlink family whose module is not loaded makes the kernel load
//! it. That would change the host, so the module is looked for first and nothing is sent
//! without it. Only the agent's own network namespace is read: the rewriting that matters,
//! by kube-proxy and by Docker, is done in the host's.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use infr_model::SockAddr;

#[derive(Debug)]
pub enum Unavailable {
    /// `nf_conntrack_netlink` is not loaded, and the agent does not load modules.
    ModuleNotLoaded,
    Socket(std::io::ErrorKind),
    /// The kernel's reply was not what this reads, or was larger than it will read.
    Malformed,
}

/// The client's address, the address it sent to, and the address that answered.
pub type Flow = (SockAddr, SockAddr, SockAddr);

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_NEW: u16 = 0;
const IPCTNL_MSG_CT_GET: u16 = 1;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_DUMP_INTR: u16 = 0x10;
const CTA_TUPLE_ORIG: u16 = 1;
const CTA_TUPLE_REPLY: u16 = 2;
const CTA_TUPLE_IP: u16 = 1;
const CTA_TUPLE_PROTO: u16 = 2;
const CTA_IP_V4_SRC: u16 = 1;
const CTA_IP_V4_DST: u16 = 2;
const CTA_IP_V6_SRC: u16 = 3;
const CTA_IP_V6_DST: u16 = 4;
const CTA_PROTO_NUM: u16 = 1;
const CTA_PROTO_SRC_PORT: u16 = 2;
const CTA_PROTO_DST_PORT: u16 = 3;
/// The two high bits of an attribute's type are flags.
const TYPE_MASK: u16 = 0x3fff;
const TCP: u8 = 6;
const MAX_DUMP_BYTES: usize = 64 << 20;

fn align(n: usize) -> usize {
    n.div_ceil(4) * 4
}

/// The attributes in `bytes`, each as its type and payload. `None` when one does not fit.
fn attributes(mut bytes: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let len = usize::from(u16::from_ne_bytes(bytes.get(0..2)?.try_into().ok()?));
        let kind = u16::from_ne_bytes(bytes.get(2..4)?.try_into().ok()?) & TYPE_MASK;
        if len < 4 {
            return None;
        }
        out.push((kind, bytes.get(4..len)?));
        // The last attribute may end without padding.
        bytes = bytes.get(align(len).min(bytes.len())..)?;
    }
    Some(out)
}

#[derive(Default)]
struct Tuple {
    src: Option<IpAddr>,
    dst: Option<IpAddr>,
    proto: Option<u8>,
    sport: Option<u16>,
    dport: Option<u16>,
}

fn tuple(bytes: &[u8]) -> Option<Tuple> {
    let mut t = Tuple::default();
    for (kind, payload) in attributes(bytes)? {
        match kind {
            CTA_TUPLE_IP => {
                for (kind, ip) in attributes(payload)? {
                    let ip = match (kind, ip.len()) {
                        (CTA_IP_V4_SRC | CTA_IP_V4_DST, 4) => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(ip).ok()?)),
                        (CTA_IP_V6_SRC | CTA_IP_V6_DST, 16) => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(ip).ok()?)),
                        _ => continue,
                    };
                    if matches!(kind, CTA_IP_V4_SRC | CTA_IP_V6_SRC) { t.src = Some(ip) } else { t.dst = Some(ip) }
                }
            }
            CTA_TUPLE_PROTO => {
                for (kind, value) in attributes(payload)? {
                    match (kind, value.len()) {
                        (CTA_PROTO_NUM, 1) => t.proto = Some(value[0]),
                        (CTA_PROTO_SRC_PORT, 2) => t.sport = Some(u16::from_be_bytes([value[0], value[1]])),
                        (CTA_PROTO_DST_PORT, 2) => t.dport = Some(u16::from_be_bytes([value[0], value[1]])),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some(t)
}

/// Reads one buffer of netlink messages. Returns the TCP flows whose destination was
/// rewritten, and whether the kernel said the dump is over. Anything that does not fit is an
/// error for the whole buffer: a table read by half is not evidence.
pub fn parse(mut bytes: &[u8]) -> Result<(Vec<Flow>, bool), Unavailable> {
    let bad = || Unavailable::Malformed;
    let mut flows = Vec::new();
    while !bytes.is_empty() {
        let header = bytes.get(0..16).ok_or_else(bad)?;
        let len = u32::from_ne_bytes(header[0..4].try_into().map_err(|_| bad())?) as usize;
        let kind = u16::from_ne_bytes(header[4..6].try_into().map_err(|_| bad())?);
        let flags = u16::from_ne_bytes(header[6..8].try_into().map_err(|_| bad())?);
        let message = bytes.get(16..len).ok_or_else(bad)?;
        // The kernel says so when the table changed under the dump. Such a dump is not the table.
        if flags & NLM_F_DUMP_INTR != 0 {
            return Err(bad());
        }
        let status = || message.get(0..4).and_then(|b| b.try_into().ok()).map(i32::from_ne_bytes);
        match kind {
            // The end of the dump, with a status of its own: below zero, it failed part of the way.
            NLMSG_DONE if status().is_some_and(|code| code < 0) => return Err(bad()),
            NLMSG_DONE => return Ok((flows, true)),
            // An error, or an acknowledgement, which is an error message with code zero.
            NLMSG_ERROR if status() == Some(0) => {}
            NLMSG_ERROR => return Err(bad()),
            _ if kind == (NFNL_SUBSYS_CTNETLINK << 8 | IPCTNL_MSG_CT_NEW) => {
                // After the four bytes that say the family come the flow's attributes.
                let (mut orig, mut reply) = (None, None);
                for (kind, payload) in attributes(message.get(4..).ok_or_else(bad)?).ok_or_else(bad)? {
                    match kind {
                        CTA_TUPLE_ORIG => orig = Some(tuple(payload).ok_or_else(bad)?),
                        CTA_TUPLE_REPLY => reply = Some(tuple(payload).ok_or_else(bad)?),
                        _ => {}
                    }
                }
                if let (Some(o), Some(r)) = (orig, reply)
                    && o.proto == Some(TCP)
                    && r.proto == Some(TCP)
                    && let (Some(src), Some(dst), Some(sport), Some(dport), Some(answered), Some(answered_port)) = (o.src, o.dst, o.sport, o.dport, r.src, r.sport)
                    && (answered, answered_port) != (dst, dport)
                {
                    flows.push((SockAddr::new(src, sport), SockAddr::new(dst, dport), SockAddr::new(answered, answered_port)));
                }
            }
            _ => {}
        }
        bytes = bytes.get(align(len).min(bytes.len())..).ok_or_else(bad)?;
    }
    Ok((flows, false))
}

/// Asks the kernel for the whole table, if the module that answers is already loaded.
/// `sys` is where `/sys` is.
pub fn dump(sys: &Path) -> Result<Vec<Flow>, Unavailable> {
    if !sys.join("module/nf_conntrack_netlink").exists() {
        return Err(Unavailable::ModuleNotLoaded);
    }
    let last_error = || Unavailable::Socket(std::io::Error::last_os_error().kind());
    // SAFETY: plain system calls on a socket this function owns, with buffers it owns.
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_NETFILTER);
        if fd < 0 {
            return Err(last_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        // A kernel that does not answer does not hold the agent up.
        let wait = libc::timeval { tv_sec: 2, tv_usec: 0 };
        if libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&wait as *const libc::timeval).cast(), size_of::<libc::timeval>() as libc::socklen_t) != 0 {
            return Err(last_error());
        }
        let started = std::time::Instant::now();
        // One request: every flow, of every address family.
        let mut request = Vec::with_capacity(20);
        request.extend(20u32.to_ne_bytes());
        request.extend((NFNL_SUBSYS_CTNETLINK << 8 | IPCTNL_MSG_CT_GET).to_ne_bytes());
        request.extend(((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
        request.extend(1u32.to_ne_bytes());
        request.extend(0u32.to_ne_bytes());
        request.extend([libc::AF_UNSPEC as u8, libc::NFNETLINK_V0 as u8, 0, 0]);
        if libc::send(fd.as_raw_fd(), request.as_ptr().cast(), request.len(), 0) < 0 {
            return Err(last_error());
        }
        let mut flows = Vec::new();
        let mut buffer = vec![0u8; 1 << 16];
        let mut total = 0usize;
        loop {
            // Asked for the datagram's real length, so one that did not fit is seen as that.
            let n = libc::recv(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), libc::MSG_TRUNC);
            if n < 0 {
                return Err(last_error());
            }
            total += n as usize;
            // The whole table, within a bound of bytes and of time, or nothing.
            if n == 0 || n as usize > buffer.len() || total > MAX_DUMP_BYTES || started.elapsed() > std::time::Duration::from_secs(10) {
                return Err(Unavailable::Malformed);
            }
            let (more, done) = parse(&buffer[..n as usize])?;
            flows.extend(more);
            if done {
                return Ok(flows);
            }
        }
    }
}

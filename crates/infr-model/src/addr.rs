//! Socket addresses, normalised so that one peer has one representation.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// An IP address and port. An IPv4-mapped IPv6 address is stored as IPv4, so a
/// dual-stack listener and an IPv4 client agree on what the peer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "RawSockAddr")]
pub struct SockAddr {
    pub ip: IpAddr,
    pub port: u16,
}

#[derive(Deserialize)]
struct RawSockAddr {
    ip: IpAddr,
    port: u16,
}

impl From<RawSockAddr> for SockAddr {
    fn from(raw: RawSockAddr) -> Self {
        SockAddr::new(raw.ip, raw.port)
    }
}

impl SockAddr {
    pub fn new(ip: IpAddr, port: u16) -> SockAddr {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            v4 => v4,
        };
        SockAddr { ip, port }
    }
}

impl fmt::Display for SockAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ip {
            IpAddr::V4(ip) => write!(f, "{ip}:{}", self.port),
            IpAddr::V6(ip) => write!(f, "[{ip}]:{}", self.port),
        }
    }
}

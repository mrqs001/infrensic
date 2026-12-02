//! Turning OBI's raw request events into requests.
//!
//! OBI's kernel programs find where a request starts and ends and capture the first bytes of
//! each side. Reading the method, the path and the SQL verb out of those bytes is user-space
//! work, done here in Rust where OBI does it in Go.

mod http1;
mod postgres;

use std::net::{IpAddr, Ipv6Addr};

use infr_bpf::obi::types::connection_info;
use infr_bpf::obi::{EVENT_K_HTTP_REQUEST, EVENT_TCP_REQUEST};
use infr_model::{Proto, Role, SockAddr};

pub use http1::decode_http1;
pub use postgres::decode_postgres;

#[derive(Clone, Debug, PartialEq)]
pub enum DecodeError {
    /// Fewer bytes than the event's fixed layout.
    TooShort,
    /// The event is of another type than the decoder handles. Carries the type seen.
    UnknownEventType(u8),
    /// The event has the right type and does not hold what this decoder reads.
    Malformed(&'static str),
}

/// One request as seen from one end of the connection.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    pub pid: u32,
    pub role: Role,
    pub local: SockAddr,
    pub remote: SockAddr,
    pub method: String,
    pub target: String,
    pub status: u16,
    /// When the request started, on the monotonic clock.
    pub start_mono_ns: u64,
    pub duration_ns: u64,
}

/// Decodes any event this agent understands. `Ok(None)` for an event that is well formed and
/// not one of ours, such as a protocol with no decoder yet.
pub fn decode(raw: &[u8]) -> Result<Option<(Proto, Decoded)>, DecodeError> {
    match raw.first() {
        None => Err(DecodeError::TooShort),
        Some(&EVENT_K_HTTP_REQUEST) => decode_http1(raw).map(|d| Some((Proto::Http1, d))),
        Some(&EVENT_TCP_REQUEST) => match decode_postgres(raw) {
            Ok(d) => Ok(Some((Proto::Postgres, d))),
            Err(DecodeError::Malformed(_)) => Ok(None),
            Err(e) => Err(e),
        },
        Some(_) => Ok(None),
    }
}

/// Reads a fixed-layout event out of ring buffer bytes.
fn read_event<T: Copy>(raw: &[u8], kind: u8) -> Result<T, DecodeError> {
    match raw.first() {
        None => return Err(DecodeError::TooShort),
        Some(&k) if k != kind => return Err(DecodeError::UnknownEventType(k)),
        Some(_) => {}
    }
    if raw.len() < size_of::<T>() {
        return Err(DecodeError::TooShort);
    }
    // SAFETY: the length was checked, and the event types are plain data for which every bit pattern is valid.
    Ok(unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<T>()) })
}

/// OBI stores every address as 16 bytes, IPv4 in mapped form, with the request's sender as
/// the source and its receiver as the destination whichever end reported the event.
fn endpoints(conn: &connection_info, role: Role) -> (SockAddr, SockAddr) {
    // SAFETY: both members of each union are plain bytes of the same size.
    let (s, d) = unsafe { (conn.__anon_connection_info_1.s_addr, conn.__anon_connection_info_2.d_addr) };
    let client = SockAddr::new(IpAddr::V6(Ipv6Addr::from(s)), conn.s_port);
    let server = SockAddr::new(IpAddr::V6(Ipv6Addr::from(d)), conn.d_port);
    match role {
        Role::Client => (client, server),
        Role::Server => (server, client),
    }
}

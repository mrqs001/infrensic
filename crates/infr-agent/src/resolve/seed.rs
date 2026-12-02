use std::cell::RefCell;
use std::collections::HashMap;
use std::net::IpAddr;

use infr_model::{ResolvedBy, SockAddr};

use super::{ConnKey, PeerResolver, Resolution};

/// Parses one line of `/proc/net/nf_conntrack`. Returns the original source, the original
/// destination and the backend for a translated TCP flow, and `None` for anything else.
pub fn parse_conntrack_line(line: &str) -> Option<(SockAddr, SockAddr, SockAddr)> {
    let mut fields = line.split_whitespace();
    fields.next()?; // ipv4 or ipv6
    fields.next()?;
    if fields.next()? != "tcp" {
        return None;
    }
    // The first src/dst/sport/dport group is the original direction, the second is the reply.
    let (mut ips, mut ports): (Vec<IpAddr>, Vec<u16>) = (Vec::new(), Vec::new());
    for field in fields {
        if let Some((k, v)) = field.split_once('=') {
            match k {
                "src" | "dst" => ips.push(v.parse().ok()?),
                "sport" | "dport" => ports.push(v.parse().ok()?),
                _ => {}
            }
        }
    }
    if ips.len() < 4 || ports.len() < 4 {
        return None;
    }
    let orig_src = SockAddr::new(ips[0], ports[0]);
    let orig_dst = SockAddr::new(ips[1], ports[1]);
    let reply_src = SockAddr::new(ips[2], ports[2]);
    (reply_src != orig_dst).then_some((orig_src, orig_dst, reply_src))
}

/// Translations that existed before the agent started, read from `/proc/net/nf_conntrack`.
/// The file describes the namespace of the reader, so the lookup ignores the socket's namespace.
/// It can be read again in place, while connections found at startup are still unresolved.
pub struct SeedResolver {
    backends: RefCell<HashMap<(SockAddr, SockAddr), SockAddr>>,
}

fn parse_all(text: &str) -> HashMap<(SockAddr, SockAddr), SockAddr> {
    text.lines().filter_map(parse_conntrack_line).map(|(src, dst, backend)| ((src, dst), backend)).collect()
}

impl SeedResolver {
    pub fn from_text(text: &str) -> SeedResolver {
        SeedResolver { backends: RefCell::new(parse_all(text)) }
    }

    /// `None` when the kernel does not offer the file.
    pub fn from_proc() -> Option<SeedResolver> {
        std::fs::read_to_string("/proc/net/nf_conntrack").ok().map(|t| SeedResolver::from_text(&t))
    }

    pub fn replace_from_text(&self, text: &str) {
        *self.backends.borrow_mut() = parse_all(text);
    }

    /// Reads the table again. Keeps what it had when the file cannot be read.
    pub fn refresh(&self) {
        if let Ok(text) = std::fs::read_to_string("/proc/net/nf_conntrack") {
            self.replace_from_text(&text);
        }
    }

    pub fn len(&self) -> usize {
        self.backends.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.backends.borrow().is_empty()
    }
}

impl PeerResolver for SeedResolver {
    fn resolve(&self, c: &ConnKey) -> Vec<Resolution> {
        self.backends
            .borrow()
            .get(&(c.local, c.remote))
            .map(|b| Resolution { backend: *b, by: ResolvedBy::ConntrackSeed })
            .into_iter()
            .collect()
    }
}

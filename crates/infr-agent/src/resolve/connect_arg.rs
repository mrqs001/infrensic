use infr_model::ResolvedBy;

use super::{ConnKey, PeerResolver, Resolution};

/// Catches translation done at `connect()` time, as Cilium's socket load balancer does: the
/// process asks for a service address and the kernel connects the socket straight to a backend.
/// The socket's peer is then already the backend, and it differs from what was asked for.
pub struct ConnectArgResolver;

impl PeerResolver for ConnectArgResolver {
    fn resolve(&self, c: &ConnKey) -> Vec<Resolution> {
        match c.requested {
            // A request for the wildcard address just means "this host". That is not a translation.
            Some(requested) if requested != c.remote && !requested.ip.is_unspecified() => {
                vec![Resolution { backend: c.remote, by: ResolvedBy::ConnectArg }]
            }
            _ => Vec::new(),
        }
    }
}

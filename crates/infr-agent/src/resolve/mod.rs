//! Finding the real backend of a connection that was made to a virtual address.

mod connect_arg;
mod conntrack;
mod seed;

use infr_model::{ResolvedBy, SockAddr};

pub use connect_arg::ConnectArgResolver;
pub use conntrack::ConntrackResolver;
pub use seed::{SeedResolver, parse_conntrack_line};

/// What is known about a client connection when it opens.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnKey {
    pub netns: u32,
    pub local: SockAddr,
    /// The peer address on the socket.
    pub remote: SockAddr,
    /// The address the process passed to `connect()`.
    pub requested: Option<SockAddr>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resolution {
    pub backend: SockAddr,
    pub by: ResolvedBy,
}

/// One source of NAT knowledge. Returns every candidate it has, usually none or one.
pub trait PeerResolver {
    fn resolve(&self, c: &ConnKey) -> Vec<Resolution>;
}

impl<T: PeerResolver> PeerResolver for std::rc::Rc<T> {
    fn resolve(&self, c: &ConnKey) -> Vec<Resolution> {
        (**self).resolve(c)
    }
}

/// Resolvers in order of trust.
pub struct Chain(pub Vec<Box<dyn PeerResolver>>);

impl Chain {
    /// The first candidate in chain order, and whether any two candidates name different backends.
    /// A disagreement is possible when an address is reused, so it is reported and not hidden.
    pub fn resolve(&self, c: &ConnKey) -> (Option<Resolution>, bool) {
        let all: Vec<Resolution> = self.0.iter().flat_map(|r| r.resolve(c)).collect();
        let first = all.first().copied();
        let conflict = first.is_some_and(|f| all.iter().any(|r| r.backend != f.backend));
        (first, conflict)
    }
}

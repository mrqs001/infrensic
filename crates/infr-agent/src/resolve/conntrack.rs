use infr_bpf::conntrack::Conntrack;
use infr_model::{ResolvedBy, SockAddr};

use super::{ConnKey, PeerResolver, Resolution};

/// Looks the connection up in the map our conntrack probe fills.
///
/// It tries the socket's own network namespace first and then the host's, because kube-proxy
/// translates pod traffic in the host namespace. Two different answers are both returned, so
/// the chain can count the conflict.
pub struct ConntrackResolver {
    pub probe: std::rc::Rc<Conntrack>,
    pub host_netns: u32,
}

impl PeerResolver for ConntrackResolver {
    fn resolve(&self, c: &ConnKey) -> Vec<Resolution> {
        let mut out: Vec<Resolution> = Vec::new();
        for netns in [c.netns, self.host_netns] {
            if let Some((ip, port)) = self.probe.lookup(netns, (c.local.ip, c.local.port), (c.remote.ip, c.remote.port)) {
                let backend = SockAddr::new(ip, port);
                if !out.iter().any(|r| r.backend == backend) {
                    out.push(Resolution { backend, by: ResolvedBy::Conntrack });
                }
            }
            if c.netns == self.host_netns {
                break;
            }
        }
        out
    }
}

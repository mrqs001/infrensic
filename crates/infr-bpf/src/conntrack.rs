//! The NAT map filled by our conntrack probe, and lookups into it.

use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use anyhow::{Context, Result};
use libbpf_rs::skel::{OpenSkel, Skel, SkelBuilder};
use libbpf_rs::{Link, MapCore, MapFlags};

#[allow(clippy::all, dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals)]
mod skel {
    include!(concat!(env!("OUT_DIR"), "/conntrack.skel.rs"));
}

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;

fn addr_bytes(ip: IpAddr) -> (u16, [u8; 16]) {
    let mut out = [0u8; 16];
    match ip {
        IpAddr::V4(v4) => {
            out[..4].copy_from_slice(&v4.octets());
            (AF_INET, out)
        }
        IpAddr::V6(v6) => (AF_INET6, v6.octets()),
    }
}

/// The key of the NAT map, laid out exactly as `struct ct_key` in `src/bpf/conntrack.h`.
pub fn key_bytes(netns: u32, src: (IpAddr, u16), dst: (IpAddr, u16)) -> [u8; 48] {
    let (family, saddr) = addr_bytes(src.0);
    let (_, daddr) = addr_bytes(dst.0);
    let mut key = [0u8; 48];
    key[0..4].copy_from_slice(&netns.to_ne_bytes());
    key[4..6].copy_from_slice(&family.to_ne_bytes());
    key[6..8].copy_from_slice(&src.1.to_ne_bytes());
    key[8..10].copy_from_slice(&dst.1.to_ne_bytes());
    key[16..32].copy_from_slice(&saddr);
    key[32..48].copy_from_slice(&daddr);
    key
}

/// Decodes `struct ct_backend`.
pub fn parse_backend(value: &[u8]) -> Option<(IpAddr, u16)> {
    if value.len() < 24 {
        return None;
    }
    let port = u16::from_ne_bytes([value[16], value[17]]);
    let ip = match u16::from_ne_bytes([value[18], value[19]]) {
        AF_INET => IpAddr::V4(Ipv4Addr::new(value[0], value[1], value[2], value[3])),
        AF_INET6 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&value[..16]).ok()?)),
        _ => return None,
    };
    Some((ip, port))
}

/// The loaded conntrack probe. Dropping it detaches the probe.
pub struct Conntrack {
    skel: skel::ConntrackSkel<'static>,
    _link: Link,
}

impl Conntrack {
    /// Fails when the kernel's connection tracker is not loaded, since there is then nothing to probe.
    pub fn load() -> Result<Conntrack> {
        crate::obi::prepare_libbpf()?;
        let storage: &'static mut MaybeUninit<libbpf_rs::OpenObject> = Box::leak(Box::new(MaybeUninit::uninit()));
        let open = skel::ConntrackSkelBuilder::default().open(storage).context("opening the conntrack probe")?;
        let skel = open.load().context("loading the conntrack probe")?;
        let link = crate::attach::kprobe(&skel.progs.infr_ct_confirm, false, "__nf_conntrack_confirm")
            .context("attaching to __nf_conntrack_confirm")?;
        Ok(Conntrack { skel, _link: link })
    }

    /// Runs of the probe that the kernel skipped.
    pub fn missed(&self) -> Vec<(String, u64)> {
        crate::progstats::missed(self.skel.object())
    }

    /// Where the tracker sent the flow from `src` to `dst` in namespace `netns`, if it translated it.
    pub fn lookup(&self, netns: u32, src: (IpAddr, u16), dst: (IpAddr, u16)) -> Option<(IpAddr, u16)> {
        let value = self.skel.maps.ct_nat.lookup(&key_bytes(netns, src, dst), MapFlags::ANY).ok()??;
        parse_backend(&value)
    }
}

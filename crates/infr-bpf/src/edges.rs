//! Our own connection-edge programs: the event they emit and the code that loads them.

use std::mem::MaybeUninit;

use anyhow::{Context, Result};
use libbpf_rs::skel::{OpenSkel, Skel, SkelBuilder};
use libbpf_rs::{Link, MapCore, MapFlags, RingBuffer, RingBufferBuilder};

#[allow(clippy::all, dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals)]
mod skel {
    include!(concat!(env!("OUT_DIR"), "/edges.skel.rs"));
}

pub const EDGE_OPEN: u8 = 1;
pub const EDGE_CLOSE: u8 = 2;
pub const EDGE_FAILED: u8 = 3;
pub const EDGE_CLIENT: u8 = 1;
pub const EDGE_SERVER: u8 = 2;

/// Mirror of `struct edge_event` in `src/bpf/edges.h`. The C side asserts the same size.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EdgeEvent {
    pub ts_ns: u64,
    pub start_ns: u64,
    pub sock: u64,
    pub bytes_sent: u64,
    pub bytes_recv: u64,
    pub pid: u32,
    pub netns: u32,
    pub retransmits: u32,
    pub srtt_us: u32,
    pub family: u16,
    pub lport: u16,
    pub rport: u16,
    pub req_port: u16,
    pub kind: u8,
    pub role: u8,
    pub has_req: u8,
    pub req_family: u8,
    pub pad: [u8; 4],
    pub comm: [u8; 16],
    pub laddr: [u8; 16],
    pub raddr: [u8; 16],
    pub req_addr: [u8; 16],
}

/// Reads one event from ring buffer bytes. `None` when the buffer is too short.
pub fn parse_event(raw: &[u8]) -> Option<EdgeEvent> {
    if raw.len() < size_of::<EdgeEvent>() {
        return None;
    }
    // SAFETY: the length was checked, and every bit pattern is a valid EdgeEvent.
    Some(unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<EdgeEvent>()) })
}

/// The loaded and attached edge programs. Dropping it detaches them.
pub struct Edges {
    skel: skel::EdgesSkel<'static>,
    _links: Vec<Link>,
    /// Section names of the attached programs.
    pub attached: Vec<String>,
}

impl Edges {
    pub fn load() -> Result<Edges> {
        crate::obi::prepare_libbpf()?;
        let storage: &'static mut MaybeUninit<libbpf_rs::OpenObject> = Box::leak(Box::new(MaybeUninit::uninit()));
        let open = skel::EdgesSkelBuilder::default().open(storage).context("opening the edge programs")?;
        let mut skel = open.load().context("loading the edge programs into the kernel")?;
        // Each program is attached by hand. The skeleton's own attach would use libbpf's default
        // mode for the kprobes, which can write to tracefs.
        let mut links = Vec::new();
        let mut attached = Vec::new();
        for prog in skel.object_mut().progs_mut() {
            let section = prog.section().to_string_lossy().into_owned();
            let link = match section.split_once('/') {
                Some(("kprobe", symbol)) => crate::attach::kprobe(&prog, false, symbol),
                Some(("kretprobe", symbol)) => crate::attach::kprobe(&prog, true, symbol),
                _ => prog.attach().map_err(|e| anyhow::anyhow!("{e}")),
            }
            .with_context(|| format!("attaching {section}"))?;
            links.push(link);
            attached.push(section);
        }
        attached.sort();
        Ok(Edges { skel, _links: links, attached })
    }

    /// The ring buffer the programs write to, for a caller that polls several buffers together.
    pub fn events_map(&self) -> &dyn MapCore {
        &self.skel.maps.edge_events
    }

    pub fn ring_buffer<F>(&self, on_event: F) -> Result<RingBuffer<'_>>
    where
        F: FnMut(&[u8]) -> i32 + 'static,
    {
        let mut builder = RingBufferBuilder::new();
        builder.add(&self.skel.maps.edge_events, on_event).context("registering the edge ring buffer")?;
        builder.build().context("building the edge ring buffer reader")
    }

    /// Runs of these programs that the kernel skipped, per program.
    pub fn missed(&self) -> Vec<(String, u64)> {
        crate::progstats::missed(self.skel.object())
    }

    /// Events the kernel could not place in the ring buffer, summed over CPUs.
    pub fn kernel_dropped(&self) -> u64 {
        let per_cpu = self.skel.maps.edge_drops.lookup_percpu(&0u32.to_ne_bytes(), MapFlags::ANY);
        per_cpu
            .ok()
            .flatten()
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_ne_bytes))
            .sum()
    }
}

//! eBPF objects compiled into the agent, and the code that loads them.

use std::mem::MaybeUninit;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use libbpf_rs::skel::{OpenSkel, Skel, SkelBuilder};

mod probe {
    include!(concat!(env!("OUT_DIR"), "/probe.skel.rs"));
}

/// Ring buffer reading, re-exported so callers need no direct dependency on libbpf-rs.
pub use libbpf_rs::{MapCore, RingBuffer, RingBufferBuilder};

pub mod attach;
pub mod conntrack;
pub mod edges;
pub mod obi;
pub mod progstats;

/// Loads the embedded probe object, attaches it, starts one process so there is
/// an exec to see, and returns how many ring buffer events arrived within two
/// seconds. Zero events after a successful attach is an error for the caller to report.
pub fn probe_load() -> Result<u64> {
    obi::prepare_libbpf()?;
    let mut open_object = MaybeUninit::uninit();
    let open = probe::ProbeSkelBuilder::default()
        .open(&mut open_object)
        .context("opening the embedded probe object")?;
    let mut skel = open.load().context("loading the probe object into the kernel")?;
    skel.attach().context("attaching the exec tracepoint")?;

    let seen = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&seen);
    let mut builder = RingBufferBuilder::new();
    builder
        .add(&skel.maps.events, move |_event: &[u8]| {
            counter.fetch_add(1, Ordering::Relaxed);
            0
        })
        .context("registering the ring buffer")?;
    let ring = builder.build().context("building the ring buffer reader")?;

    // An idle host may exec nothing in two seconds, so make one exec happen.
    Command::new("true").status().context("starting a process for the probe to see")?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while seen.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        ring.poll(Duration::from_millis(100)).context("polling the ring buffer")?;
    }
    Ok(seen.load(Ordering::Relaxed))
}

/// Every eBPF object compiled into this crate, by name, as the ELF bytes the loader uses.
pub fn embedded_objects() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("probe", include_bytes!(concat!(env!("OUT_DIR"), "/probe.bpf.o")).as_slice()),
        ("edges", include_bytes!(concat!(env!("OUT_DIR"), "/edges.bpf.o")).as_slice()),
        ("conntrack", include_bytes!(concat!(env!("OUT_DIR"), "/conntrack.bpf.o")).as_slice()),
        ("obi_generic", include_bytes!(concat!(env!("OUT_DIR"), "/obi_generic.bpf.o")).as_slice()),
    ]
}

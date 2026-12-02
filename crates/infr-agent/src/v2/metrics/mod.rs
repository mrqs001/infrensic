//! Resource counters, read every few seconds from `/proc`, `/sys` and the cgroup files: the
//! host, its disks, mounts and interfaces, every cgroup a process is in, and every process.
//! Nothing is installed and nothing is loaded. Counters are written as read; what could not be
//! read is said in a scope of its own and never written as zero.

pub mod cgroup;
pub mod disk;
pub mod host;
pub mod net;
pub mod process;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use infr_model::v2::{ProcessState, Samples, Scope, ScopeResult};

/// Where the host's files are, and the host's units.
#[derive(Clone, Debug)]
pub struct Roots {
    /// Root of procfs (normally `/proc`).
    pub proc: PathBuf,
    /// Root directory containing sysfs and the host mount points (normally `/`).
    pub host: PathBuf,
    /// The kernel's clock ticks per second, which CPU times in `/proc` are counted in.
    pub ticks_per_second: u64,
    pub page_size: u64,
}

impl Roots {
    pub fn under_host(&self, path: &str) -> PathBuf {
        self.host.join(path.trim_start_matches('/'))
    }
}

/// One reading of every subject.
#[derive(Debug, Default)]
pub struct Reading {
    pub samples: Vec<Samples>,
    pub scopes: Vec<ScopeResult>,
}

/// Reads every subject.
#[derive(Debug, Default)]
pub struct Collector;

impl Collector {
    pub fn new() -> Collector {
        Collector
    }

    /// Reads every subject now. `processes` are the last scan's.
    pub fn read(&mut self, roots: &Roots, processes: &[ProcessState]) -> Reading {
        let mut out = Reading::default();
        for (what, (samples, scope)) in [
            ("host", host::read(roots)),
            ("disks", disk::read_disks(roots)),
            ("mounts", disk::read_mounts(roots)),
            ("interfaces", net::read(roots)),
            ("cgroups", cgroup::read(roots, processes)),
            ("processes", process::read(roots, processes)),
        ] {
            out.samples.extend(samples);
            out.scopes.push(ScopeResult {
                scope: Scope::Metrics {
                    what: what.to_string(),
                },
                complete: scope.complete,
                reason: scope.reason(),
            });
        }
        out
    }
}

/// How one kind of reading went.
#[derive(Debug, Default)]
pub struct Verdict {
    pub complete: bool,
    /// What could not be read, which makes it incomplete.
    pub missing: Vec<String>,
    /// What was there when listed and gone when read. That is churn, not a failure.
    pub gone: usize,
}

impl Verdict {
    pub fn whole() -> Verdict {
        Verdict {
            complete: true,
            ..Verdict::default()
        }
    }

    pub fn miss(&mut self, what: impl Into<String>) {
        self.complete = false;
        self.missing.push(what.into());
    }

    pub fn reason(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if !self.missing.is_empty() {
            let shown: Vec<&str> = self.missing.iter().take(5).map(String::as_str).collect();
            let more = self.missing.len().saturating_sub(shown.len());
            parts.push(if more > 0 {
                format!("{}, and {more} more", shown.join("; "))
            } else {
                shown.join("; ")
            });
        }
        if self.gone > 0 {
            parts.push(format!(
                "{} gone between being listed and being read",
                self.gone
            ));
        }
        (!parts.is_empty()).then(|| parts.join(". "))
    }
}

/// A small file whole, or nothing. Counter files are a few kilobytes at most.
pub fn small(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(1 << 20)
        .read_to_string(&mut text)?;
    Ok(text)
}

/// Whether an error means the thing is no longer there.
pub fn is_gone(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
        || e.raw_os_error() == Some(libc::ESRCH)
        || e.raw_os_error() == Some(libc::ENODEV)
}

/// `name value` lines, as in `cpu.stat`, `memory.stat` and `vmstat`.
pub fn pairs(text: &str) -> BTreeMap<&str, u64> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?, it.next()?.parse().ok()?))
        })
        .collect()
}

pub fn samples(subject: infr_model::v2::Subject, values: BTreeMap<String, f64>) -> Samples {
    Samples { subject, values }
}

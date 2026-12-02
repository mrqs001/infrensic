//! Where results go, and the record of how each one was made.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::engine::{Engine, Limits, bench_root, effective_settings};

/// Everything needed to say what produced a result.
#[derive(Clone, Debug, Serialize)]
pub struct Manifest {
    pub run_id: String,
    pub git_revision: String,
    /// Whether the working tree had changes that the revision does not show.
    pub git_dirty: bool,
    pub cargo_lock_sha256: String,
    pub command_line: Vec<String>,
    pub engine_settings: BTreeMap<String, String>,
    pub engine_cpuset: String,
    pub engine_memory: String,
    pub driver_cpus: usize,
    pub started_unix_s: u64,
    pub ended_unix_s: u64,
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn git(args: &[&str]) -> String {
    Command::new("git").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

impl Manifest {
    pub async fn collect(run_id: &str, engine: &Engine, limits: &Limits, started_unix_s: u64) -> Result<Manifest> {
        let lock = bench_root()?.join("../Cargo.lock");
        let lock_hash = std::fs::read(&lock).map(|bytes| Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default();
        Ok(Manifest {
            run_id: run_id.to_string(),
            git_revision: git(&["rev-parse", "HEAD"]),
            git_dirty: !git(&["status", "--porcelain", "--untracked-files=no"]).is_empty(),
            cargo_lock_sha256: lock_hash,
            command_line: std::env::args().collect(),
            engine_settings: effective_settings(engine).await?,
            engine_cpuset: limits.cpuset.clone(),
            engine_memory: limits.memory.clone(),
            driver_cpus: crate::measure::own_cpu_count(),
            started_unix_s,
            ended_unix_s: unix_now(),
        })
    }
}

/// A new directory for one run's results, under `bench/results`.
pub fn run_dir(run_id: &str) -> Result<PathBuf> {
    let dir = bench_root()?.join("results").join(run_id);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(value)?).with_context(|| format!("writing {}", path.display()))
}

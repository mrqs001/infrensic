//! What a run cost: the engine's CPU and memory from its cgroup, and the runner's own CPU.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::process::Command;

/// Total CPU time from a cgroup's `cpu.stat`, in microseconds.
pub fn parse_cpu_usec(cpu_stat: &str) -> Option<u64> {
    cpu_stat.lines().find_map(|l| l.strip_prefix("usage_usec ")).and_then(|v| v.trim().parse().ok())
}

/// Anonymous memory from a cgroup's `memory.stat`: the engine's own memory, without page cache.
pub fn parse_anon_bytes(memory_stat: &str) -> Option<u64> {
    memory_stat.lines().find_map(|l| l.strip_prefix("anon ")).and_then(|v| v.trim().parse().ok())
}

/// The cgroup of a running container.
#[derive(Clone, Debug)]
pub struct ContainerCgroup {
    dir: PathBuf,
}

impl ContainerCgroup {
    pub async fn of(container: &str) -> Result<ContainerCgroup> {
        let out = Command::new("docker").args(["inspect", "--format", "{{.Id}}", container]).output().await.context("running docker")?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || id.is_empty() {
            return Err(anyhow!("container {container} is not running"));
        }
        // Where the cgroup is depends on Docker's cgroup driver.
        let candidates = [format!("/sys/fs/cgroup/system.slice/docker-{id}.scope"), format!("/sys/fs/cgroup/docker/{id}")];
        candidates
            .iter()
            .map(PathBuf::from)
            .find(|dir| dir.join("cpu.stat").is_file())
            .map(|dir| ContainerCgroup { dir })
            .ok_or_else(|| anyhow!("no cgroup found for container {container}, looked in {candidates:?}"))
    }

    fn read(&self, file: &str) -> Result<String> {
        std::fs::read_to_string(self.dir.join(file)).with_context(|| format!("reading {}/{file}", self.dir.display()))
    }

    pub fn cpu_seconds(&self) -> Result<f64> {
        parse_cpu_usec(&self.read("cpu.stat")?).map(|usec| usec as f64 / 1e6).ok_or_else(|| anyhow!("no usage_usec in cpu.stat"))
    }

    /// Everything charged to the container, page cache included.
    pub fn memory_bytes(&self) -> Result<u64> {
        Ok(self.read("memory.current")?.trim().parse()?)
    }

    pub fn anon_bytes(&self) -> Result<u64> {
        parse_anon_bytes(&self.read("memory.stat")?).ok_or_else(|| anyhow!("no anon in memory.stat"))
    }
}

/// Peaks of the two memory figures, sampled once a second until stopped.
pub struct MemorySampler {
    stop: Arc<AtomicBool>,
    cgroup_peak: Arc<AtomicU64>,
    anon_peak: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl MemorySampler {
    pub fn start(cgroup: ContainerCgroup) -> MemorySampler {
        let (stop, cgroup_peak, anon_peak) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (s, c, a) = (Arc::clone(&stop), Arc::clone(&cgroup_peak), Arc::clone(&anon_peak));
        let task = tokio::spawn(async move {
            while !s.load(Ordering::Relaxed) {
                c.fetch_max(cgroup.memory_bytes().unwrap_or(0), Ordering::Relaxed);
                a.fetch_max(cgroup.anon_bytes().unwrap_or(0), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        MemorySampler { stop, cgroup_peak, anon_peak, task }
    }

    /// Stops sampling and returns (cgroup peak, anonymous peak) in bytes.
    pub async fn finish(self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.task.await;
        (self.cgroup_peak.load(Ordering::Relaxed), self.anon_peak.load(Ordering::Relaxed))
    }
}

/// CPU seconds this process has used so far, user and system.
pub fn own_cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after_comm = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let mut fields = after_comm.split_whitespace().skip(11); // utime is field 14, stime 15
    let ticks = |f: Option<&str>| f.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    (ticks(fields.next()) + ticks(fields.next())) as f64 / 100.0
}

/// How many CPUs this process may run on. The runner is started under `taskset`.
pub fn own_cpu_count() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

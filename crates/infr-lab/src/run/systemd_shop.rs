//! The systemd shop: three lab VMs, one service each, observed by the agent, a metrics scraper
//! and a change watcher on every host, and driven from the workstation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::process::Command;
use tokio::task::JoinHandle;

use super::{RunError, TargetOps, Times, symptom_from_outcomes};
use crate::label::Symptom;
use crate::scenario::Target;
use crate::score::Aliases;
use crate::snapshot::GapRow;
use crate::traffic::{DriveConfig, DriveOutcome, drive_until};

/// Each VM, the service it runs, and its address on the lab network.
const HOSTS: [(&str, &str, &str); 3] = [("shop-front", "front", "10.77.0.31:7001"), ("shop-mid", "mid", "10.77.0.32:7002"), ("shop-back", "back", "10.77.0.33:7003")];
const ENTRY: &str = "http://127.0.0.1:17081";
const DRIVER_RATE: f64 = 20.0;

type Driver = (Arc<AtomicBool>, JoinHandle<Vec<DriveOutcome>>);

pub struct SystemdShop {
    /// The repository root.
    root: PathBuf,
    driver: Mutex<Option<Driver>>,
    /// The hosts whose observers are down for the run in progress.
    blind: Mutex<BTreeSet<String>>,
}

fn collect_error(what: &str, e: impl std::fmt::Display) -> RunError {
    RunError::Collect(format!("{what}: {e}"))
}

impl SystemdShop {
    pub fn new(root: &Path) -> SystemdShop {
        SystemdShop { root: root.to_path_buf(), driver: Mutex::new(None), blind: Mutex::new(BTreeSet::new()) }
    }

    /// Runs a shell command as root on one of the shop's VMs.
    async fn ssh(&self, host: &str, command: &str) -> Result<String, RunError> {
        let out = Command::new(self.root.join("lab/vm/ssh.sh")).args([host, command]).output().await.map_err(|e| collect_error("ssh", e))?;
        if !out.status.success() {
            return Err(RunError::Collect(format!("{host}: `{command}` failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The machine IDs `up.sh` recorded, by VM name.
    fn recorded_ids(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.root.join("lab/vm/state/systemd-shop.ids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once(' ').map(|(vm, id)| (vm.to_string(), id.trim().to_string())))
            .collect()
    }

    async fn answers(&self, requests: u32) -> bool {
        let client = reqwest::Client::new();
        for _ in 0..requests {
            let ok = client.get(format!("{ENTRY}/call")).timeout(Duration::from_secs(2)).send().await.is_ok_and(|r| r.status().is_success());
            if !ok {
                return false;
            }
        }
        true
    }

    /// Sizes of the raw inputs on one host right now, as paths under `raw/`.
    async fn sizes(&self, host: &str, service: &str) -> Result<BTreeMap<String, u64>, RunError> {
        let script = "stat -c '%s %n' /var/lib/infr-agent-lab/records.jsonl /var/lib/infr-lab/host-watch.jsonl /var/log/shop/front.access.log /srv/back/access.log 2>/dev/null; ls /var/lib/infr-lab/metrics 2>/dev/null | grep '\\.prom$' | sed 's/^/1 prom:/'; true";
        let mut out = BTreeMap::new();
        for line in self.ssh(host, script).await?.lines() {
            let Some((size, name)) = line.split_once(' ') else { continue };
            let size: u64 = size.parse().unwrap_or(0);
            let path = match name {
                "/var/lib/infr-agent-lab/records.jsonl" => format!("agent/{host}.jsonl"),
                "/var/lib/infr-lab/host-watch.jsonl" => format!("host-watch/{host}.jsonl"),
                "/var/log/shop/front.access.log" | "/srv/back/access.log" => format!("access/{service}.log"),
                other => match other.strip_prefix("prom:") {
                    Some(file) => format!("prom/{host}/{file}"),
                    None => continue,
                },
            };
            out.insert(path, size);
        }
        Ok(out)
    }

    async fn fetch(&self, host: &str, command: &str, to: &Path) -> Result<u64, RunError> {
        let text = self.ssh(host, command).await?;
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(|e| collect_error("creating a directory", e))?;
        }
        std::fs::write(to, &text).map_err(|e| collect_error("writing", e))?;
        Ok(text.len() as u64)
    }
}

impl TargetOps for SystemdShop {
    fn target(&self) -> Target {
        Target::SystemdShop
    }

    /// Beside the guests' own state, so every runner of this shop meets the same lock.
    fn lock_dir(&self) -> Option<PathBuf> {
        Some(self.root.join("lab/vm/state/systemd-shop"))
    }

    /// The three guests are the ones `up.sh` made: each still has the machine ID recorded then.
    async fn owned(&self) -> Result<bool, RunError> {
        let recorded = self.recorded_ids();
        if recorded.len() != HOSTS.len() {
            return Ok(false);
        }
        for (host, _, _) in HOSTS {
            let now = self.ssh(host, "cat /etc/machine-id").await.unwrap_or_default();
            if recorded.get(host).map(String::as_str) != Some(now.trim()) || now.trim().is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn generation(&self) -> Result<String, RunError> {
        Ok(self.recorded_ids().into_values().collect::<Vec<_>>().join("-"))
    }

    /// Every service is active and twenty requests in a row succeed. Observers are not part of
    /// health: a host whose agent is down is a degraded observer, and the run records it as such.
    async fn healthy(&self) -> Result<bool, RunError> {
        for (host, service, _) in HOSTS {
            if self.ssh(host, &format!("systemctl is-active {service}")).await.map_or(true, |state| state.trim() != "active") {
                return Ok(false);
            }
        }
        Ok(self.answers(20).await)
    }

    async fn clock_skew_ms(&self) -> Result<i64, RunError> {
        let now_ms = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let mut worst = 0i64;
        for (host, _, _) in HOSTS {
            let before = now_ms();
            let guest: i64 = self.ssh(host, "date +%s%3N").await?.trim().parse().map_err(|e| collect_error("guest clock", e))?;
            // The guest read its clock somewhere between the two local readings.
            let skew = guest - (before + now_ms()) / 2;
            if skew.abs() > worst.abs() {
                worst = skew;
            }
        }
        Ok(worst)
    }

    async fn entities(&self) -> Result<BTreeSet<String>, RunError> {
        Ok(HOSTS.iter().flat_map(|(host, service, _)| [service.to_string(), format!("node/{host}")]).collect())
    }

    /// Puts every host's observers in the state the run needs, then starts the driver on the
    /// workstation. A host named in `blind`, by its service or as `node/<host>`, gets its agent,
    /// scraper and watcher stopped. Every other host gets all three running. The agent's records,
    /// the watcher's output and the access logs start empty, so each file holds this run only and
    /// its size at the decision time is a clean boundary.
    async fn start_observers(&self, run_dir: &Path, blind: &[String]) -> Result<(), RunError> {
        std::fs::create_dir_all(run_dir.join("raw")).map_err(|e| collect_error("creating raw", e))?;
        // A driver left by a run that ended early would double the load.
        let left = self.driver.lock().expect("the driver lock").take();
        if let Some((stop, task)) = left {
            stop.store(true, Ordering::SeqCst);
            let _ = task.await;
        }
        let mut blind_hosts = BTreeSet::new();
        for (host, service, _) in HOSTS {
            let reset = "systemctl stop infr-agent infr-watch; rm -rf /var/lib/infr-agent-lab /var/lib/infr-lab/host-watch.jsonl; mkdir -p /var/lib/infr-agent-lab; \
                for log in /var/log/shop/front.access.log /srv/back/access.log; do [ -f $log ] && : > $log; done";
            if blind.iter().any(|entity| entity == service || entity == &format!("node/{host}")) {
                // A host that is still reporting would make the run's gaps a lie.
                self.ssh(host, &format!("{reset}; systemctl stop infr-scrape; if systemctl is-active -q infr-agent infr-scrape infr-watch; then exit 1; fi")).await?;
                blind_hosts.insert(host.to_string());
            } else {
                self.ssh(host, &format!("{reset}; systemctl start infr-agent infr-scrape infr-watch")).await?;
            }
        }
        *self.blind.lock().expect("the blind lock") = blind_hosts;
        let stop = Arc::new(AtomicBool::new(false));
        let config = DriveConfig { name: "driver".into(), instance: "driver-1".into(), target: ENTRY.into(), rate: DRIVER_RATE, requests: u64::MAX / 2, timeout: Duration::from_secs(2), conns: 4 };
        let task = tokio::spawn(drive_until(config, Arc::clone(&stop)));
        *self.driver.lock().expect("the driver lock") = Some((stop, task));
        Ok(())
    }

    async fn mark_decision(&self, run_dir: &Path) -> Result<(), RunError> {
        let mut receipts = BTreeMap::new();
        for (host, service, _) in HOSTS {
            receipts.extend(self.sizes(host, service).await?);
        }
        let text = serde_json::to_string_pretty(&receipts).map_err(|e| collect_error("receipts", e))?;
        std::fs::write(run_dir.join("raw/receipts.json"), text).map_err(|e| collect_error("receipts.json", e))
    }

    async fn collect(&self, run_dir: &Path, from_ns: u64, to_ns: u64) -> Result<BTreeMap<String, bool>, RunError> {
        let raw = run_dir.join("raw");
        // The driver first: its outcomes are the symptom, and they go to the key, not the case.
        let driver = self.driver.lock().expect("the driver lock").take();
        if let Some((stop, task)) = driver {
            stop.store(true, Ordering::SeqCst);
            let outcomes = task.await.map_err(|e| collect_error("the driver", e))?;
            let text: String = outcomes.iter().filter_map(|o| serde_json::to_string(o).ok()).map(|l| l + "\n").collect();
            std::fs::create_dir_all(run_dir.join("key")).map_err(|e| collect_error("creating key", e))?;
            std::fs::write(run_dir.join("key/driver.jsonl"), text).map_err(|e| collect_error("driver.jsonl", e))?;
        }

        let mut receipts: BTreeMap<String, u64> = std::fs::read_to_string(raw.join("receipts.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let blind = std::mem::take(&mut *self.blind.lock().expect("the blind lock"));
        let (mut coverage, mut gaps) = (BTreeMap::new(), Vec::new());
        let (from_s, to_s) = (from_ns / 1_000_000_000, to_ns / 1_000_000_000 + 1);
        for (host, service, _) in HOSTS {
            let log = match service {
                "front" => Some("/var/log/shop/front.access.log"),
                "back" => Some("/srv/back/access.log"),
                _ => None,
            };
            let mut covered = |signal: &str, present: bool| {
                coverage.insert(format!("{host}:{signal}"), present);
                if !present {
                    gaps.push(GapRow { from_ns, to_ns, signal: signal.to_string(), entity: Some(format!("node/{host}")), reason: format!("{signal} delivered nothing from {host}"), open: false });
                }
            };
            // Everything a host reports reaches the platform through what runs on it. A host
            // whose observers are down delivers nothing, its own journal included.
            if blind.contains(host) {
                for signal in ["agent_conn", "journald", "host_watch", "node_metrics"] {
                    covered(signal, false);
                }
                if log.is_some() {
                    covered("access_log", false);
                }
                coverage.insert(format!("{host}:agent_l7"), false);
                self.ssh(host, "systemctl start infr-agent infr-scrape infr-watch").await?;
                continue;
            }
            let agent = raw.join(format!("agent/{host}.jsonl"));
            self.fetch(host, "cat /var/lib/infr-agent-lab/records.jsonl 2>/dev/null; true", &agent).await?;
            let agent_text = std::fs::read_to_string(&agent).unwrap_or_default();
            covered("agent_conn", agent_text.contains("\"kind\":\"conn\""));
            let saw_requests = agent_text.contains("\"kind\":\"request\"");

            // The journal is asked for by time, so nothing in it is newer than the run. Its rows
            // are cut at the decision time by their own timestamps.
            let journal = format!("journald/{host}.jsonl");
            let bytes = self.fetch(host, &format!("journalctl -o json --no-pager --since @{from_s} --until @{to_s} 2>/dev/null; true"), &raw.join(&journal)).await?;
            receipts.insert(journal, bytes);
            covered("journald", bytes > 0);

            let watched = self.fetch(host, "cat /var/lib/infr-lab/host-watch.jsonl 2>/dev/null; true", &raw.join(format!("host-watch/{host}.jsonl"))).await?;
            covered("host_watch", watched > 0);

            // Every scrape of the run in one trip: a line naming the file, then its content.
            let metrics = raw.join(format!("prom/{host}"));
            std::fs::create_dir_all(&metrics).map_err(|e| collect_error("creating prom", e))?;
            let all = self.ssh(host, "cd /var/lib/infr-lab/metrics 2>/dev/null && for f in *.prom; do [ -f \"$f\" ] && echo \"#file $f\" && cat \"$f\"; done; true").await?;
            let (mut scrapes, mut name, mut body) = (0, None::<String>, String::new());
            let keep = |name: &Option<String>, body: &str| -> Result<u32, RunError> {
                let Some(name) = name else { return Ok(0) };
                if !name.trim_end_matches(".prom").parse::<u64>().is_ok_and(|ts| from_ns <= ts && ts <= to_ns) {
                    return Ok(0);
                }
                std::fs::write(metrics.join(name), body).map_err(|e| collect_error("writing a scrape", e))?;
                Ok(1)
            };
            for line in all.lines() {
                if let Some(next) = line.strip_prefix("#file ") {
                    scrapes += keep(&name, &body)?;
                    (name, body) = (Some(next.to_string()), String::new());
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
            scrapes += keep(&name, &body)?;
            covered("node_metrics", scrapes > 0);

            if let Some(path) = log {
                let bytes = self.fetch(host, &format!("cat {path} 2>/dev/null; true"), &raw.join(format!("access/{service}.log"))).await?;
                covered("access_log", bytes > 0);
            }
            coverage.insert(format!("{host}:agent_l7"), saw_requests);
        }
        let units: BTreeMap<String, String> = HOSTS.iter().map(|(_, service, _)| (format!("{service}.service"), service.to_string())).collect();
        let write = |name: &str, text: String| std::fs::write(raw.join(name), text).map_err(|e| collect_error(name, e));
        write("units.json", serde_json::to_string(&units).map_err(|e| collect_error("units", e))?)?;
        write("receipts.json", serde_json::to_string_pretty(&receipts).map_err(|e| collect_error("receipts", e))?)?;
        write("gaps.jsonl", gaps.iter().filter_map(|g| serde_json::to_string(g).ok()).map(|l| l + "\n").collect())?;
        Ok(coverage)
    }

    async fn symptom(&self, run_dir: &Path, times: &Times) -> Result<Symptom, RunError> {
        let file = run_dir.join("key/driver.jsonl");
        let text = std::fs::read_to_string(&file).map_err(|e| collect_error("driver.jsonl", e))?;
        let outcomes: Vec<DriveOutcome> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        Ok(symptom_from_outcomes(&outcomes, times))
    }

    async fn aliases(&self, _run_dir: &Path) -> Result<Aliases, RunError> {
        let mut map = BTreeMap::new();
        for (host, service, addr) in HOSTS {
            map.insert(addr.to_string(), service.to_string());
            map.insert(addr.split(':').next().unwrap_or(addr).to_string(), service.to_string());
            map.insert(format!("{service}-1"), service.to_string());
            map.insert(format!("{service}.service"), service.to_string());
            map.insert(host.to_string(), format!("node/{host}"));
        }
        Ok(Aliases(map))
    }
}

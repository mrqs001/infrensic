//! What the host's own files say about containers: the kubelet's log directory, Docker's
//! container directory, and Podman's list.
//!
//! From each file only named fields are parsed. A container's file also holds its environment,
//! which is where credentials live. No value from it other than those fields leaves this
//! module, and a file that does not parse is reported as that and nothing more: the parser's
//! own message can quote what it choked on.

use std::collections::BTreeMap;
use std::path::PathBuf;

use infr_model::v2::{Compose, ContainerKey, ContainerState, PodKey, PodRef, PodState, Runtime, Scope, ScopeResult};
use serde::Deserialize;

use super::safe_dir::{ReadError, SafeDir};

#[derive(Clone, Debug)]
pub struct StoreBudget {
    /// Names listed in one store.
    pub max_entries: usize,
    pub max_file_bytes: u64,
    /// For all the files of one store in one scan.
    pub max_scan_bytes: u64,
}

impl Default for StoreBudget {
    fn default() -> StoreBudget {
        StoreBudget { max_entries: 5_000, max_file_bytes: 1 << 20, max_scan_bytes: 64 << 20 }
    }
}

#[derive(Clone, Debug)]
pub struct Stores {
    pub kubelet_logs: PathBuf,
    /// The kubelet's directory of pods, one entry per pod.
    pub kubelet_pods: PathBuf,
    pub docker: PathBuf,
    pub podman: PathBuf,
}

impl Default for Stores {
    fn default() -> Stores {
        Stores { kubelet_logs: "/var/log/containers".into(), kubelet_pods: "/var/log/pods".into(), docker: "/var/lib/docker/containers".into(), podman: "/var/lib/containers/storage/overlay-containers".into() }
    }
}

#[derive(Debug, Default)]
pub struct StoreScan {
    pub containers: Vec<ContainerState>,
    pub pods: Vec<PodState>,
    /// One verdict per store that is on this host.
    pub scopes: Vec<ScopeResult>,
    /// Stores that are not on this host, by path.
    pub absent: Vec<String>,
}

fn is_container_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct DockerFile {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Config")]
    config: DockerConfig,
    #[serde(rename = "State", default)]
    state: Option<DockerState>,
}

#[derive(Deserialize)]
struct DockerState {
    #[serde(rename = "Running", default)]
    running: Option<bool>,
}

/// Only the two Compose labels are asked for. A label of some other shape is not a reason
/// to refuse the whole file.
#[derive(Deserialize)]
struct DockerConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct PodmanEntry {
    id: String,
    #[serde(default)]
    names: Vec<String>,
}

struct Verdict {
    unreadable: usize,
    cut: Option<String>,
}

impl Verdict {
    fn result(self, store: &str) -> ScopeResult {
        let reason = self.cut.or_else(|| (self.unreadable > 0).then(|| format!("{} container file{} could not be read", self.unreadable, if self.unreadable == 1 { "" } else { "s" })));
        ScopeResult { scope: Scope::Containers { store: store.to_string() }, complete: reason.is_none(), reason }
    }
}

/// `<pod>_<namespace>_<container>-<id>.log`. None of the three names can hold an underscore.
fn from_kubelet_log(name: &str, store: &str) -> Option<ContainerState> {
    let stem = name.strip_suffix(".log")?;
    let (rest, id) = stem.rsplit_once('-')?;
    let mut parts = rest.split('_');
    let (pod, namespace, container) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !is_container_id(id) || pod.is_empty() || namespace.is_empty() || container.is_empty() {
        return None;
    }
    Some(ContainerState {
        key: ContainerKey { runtime: Runtime::Cri, store: store.to_string(), id: id.to_string() },
        name: None,
        pod: Some(PodRef { name: pod.to_string(), namespace: namespace.to_string(), uid: None }),
        container_name: Some(container.to_string()),
        compose: None,
    })
}

/// `<namespace>_<pod>_<uid>`, a directory per pod.
fn from_kubelet_pod(name: &str, store: &str) -> Option<PodState> {
    let mut parts = name.split('_');
    let (namespace, pod, uid) = (parts.next()?, parts.next()?, parts.next()?);
    let plain = parts.next().is_none() && !namespace.is_empty() && !pod.is_empty() && (32..=36).contains(&uid.len()) && uid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    plain.then(|| PodState { key: PodKey { store: store.to_string(), uid: uid.to_string() }, name: pod.to_string(), namespace: namespace.to_string() })
}

impl Stores {
    pub fn scan(&self, budget: &StoreBudget) -> StoreScan {
        let mut out = StoreScan::default();
        self.each(&self.kubelet_pods, &mut out, |dir, store, out| {
            let (names, cut) = dir.list("", budget.max_entries).map_err(|_| ())?;
            out.pods.extend(names.iter().filter_map(|name| from_kubelet_pod(name, store)));
            Ok(Verdict { unreadable: 0, cut: cut.then(|| format!("budget: more than {} entries", budget.max_entries)) })
        });
        self.each(&self.kubelet_logs, &mut out, |dir, store, out| {
            let (names, cut) = dir.list("", budget.max_entries).map_err(|_| ())?;
            out.containers.extend(names.iter().filter_map(|name| from_kubelet_log(name, store)));
            Ok(Verdict { unreadable: 0, cut: cut.then(|| format!("budget: more than {} entries", budget.max_entries)) })
        });
        self.each(&self.docker, &mut out, |dir, store, out| {
            let (names, cut) = dir.list("", budget.max_entries).map_err(|_| ())?;
            let mut unreadable = 0;
            let mut spent = 0u64;
            let mut over = false;
            for id in names.iter().filter(|n| is_container_id(n)) {
                if spent > budget.max_scan_bytes {
                    over = true;
                    break;
                }
                let bytes = dir.read_small(&format!("{id}/config.v2.json"), budget.max_file_bytes).ok();
                spent += bytes.as_ref().map_or(0, |b| b.len() as u64);
                let Some(file) = bytes.and_then(|bytes| serde_json::from_slice::<DockerFile>(&bytes).ok()) else {
                    unreadable += 1;
                    continue;
                };
                // Docker keeps the file of a container that has stopped. That is not a container that runs.
                if file.state.as_ref().and_then(|s| s.running) == Some(false) {
                    continue;
                }
                let label = |key: &str| file.config.labels.as_ref().and_then(|l| l.get(key)).and_then(|v| v.as_str()).map(str::to_string);
                out.containers.push(ContainerState {
                    key: ContainerKey { runtime: Runtime::Docker, store: store.to_string(), id: id.clone() },
                    name: Some(file.name.trim_start_matches('/').to_string()),
                    pod: None,
                    container_name: None,
                    compose: label("com.docker.compose.project").zip(label("com.docker.compose.service")).map(|(project, service)| Compose { project, service }),
                });
            }
            let cut = if over { Some(format!("budget: more than {} bytes of container files", budget.max_scan_bytes)) } else { cut.then(|| format!("budget: more than {} entries", budget.max_entries)) };
            Ok(Verdict { unreadable, cut })
        });
        self.each(&self.podman, &mut out, |dir, store, out| {
            let entries: Vec<PodmanEntry> = match dir.read_small("containers.json", budget.max_file_bytes) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| ())?,
                // Podman is installed and has made no container yet.
                Err(ReadError::NotFound) => Vec::new(),
                Err(_) => return Err(()),
            };
            let cut = entries.len() > budget.max_entries;
            for entry in entries.into_iter().take(budget.max_entries).filter(|e| is_container_id(&e.id)) {
                out.containers.push(ContainerState { key: ContainerKey { runtime: Runtime::Podman, store: store.to_string(), id: entry.id, }, name: entry.names.into_iter().next(), pod: None, container_name: None, compose: None });
            }
            Ok(Verdict { unreadable: 0, cut: cut.then(|| format!("budget: more than {} entries", budget.max_entries)) })
        });
        out.containers.sort_by(|a, b| a.key.cmp(&b.key));
        out.pods.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    /// Runs one store's reader, if the store is on this host, and records its verdict.
    fn each(&self, path: &std::path::Path, out: &mut StoreScan, read: impl FnOnce(&SafeDir, &str, &mut StoreScan) -> Result<Verdict, ()>) {
        let store = path.to_string_lossy().into_owned();
        let dir = match SafeDir::open(path) {
            Ok(dir) => dir,
            // Not there is an answer. Anything else is a store that is there and could not be read.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                out.absent.push(store);
                return;
            }
            Err(_) => {
                out.scopes.push(ScopeResult { scope: Scope::Containers { store }, complete: false, reason: Some("the store could not be opened".to_string()) });
                return;
            }
        };
        let before = (out.containers.len(), out.pods.len());
        let result = match read(&dir, &store, out) {
            Ok(verdict) => verdict.result(&store),
            Err(()) => {
                out.containers.truncate(before.0);
                out.pods.truncate(before.1);
                ScopeResult { scope: Scope::Containers { store }, complete: false, reason: Some("the store could not be read".to_string()) }
            }
        };
        out.scopes.push(result);
    }
}

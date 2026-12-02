//! What an agent stores, version 2. `docs/design/record-contract.md` says what each means.
//!
//! These are evidence: objects the agent can point at, the scans that saw them, and what the
//! kernel reported as it happened. Nothing here is a conclusion. Names, owners and pairings
//! are computed from these by a resolver.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::id::{Id128, IdBuilder};
use crate::SockAddr;

pub const V2: u16 = 2;

/// One line. The envelope says who wrote it, in which run, and when, on two clocks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub v: u16,
    /// The enrolled agent installation. Not the machine ID.
    pub producer: Id128,
    /// One run of the agent.
    pub epoch: Id128,
    /// Counts from zero within the epoch, across every kind of record.
    pub seq: u64,
    pub boot_id: String,
    /// Time since boot, on the clock that keeps counting through suspend.
    pub boot_ns: u64,
    pub wall_ns: u64,
    #[serde(flatten)]
    pub body: Body,
}

impl Record {
    /// Reads one line. A line of another version is refused, and the error says which.
    pub fn parse(line: &str) -> Result<Record, String> {
        #[derive(Deserialize)]
        struct Version {
            v: u16,
        }
        let version: Version = serde_json::from_str(line).map_err(|e| format!("not a record: {e}"))?;
        if version.v != V2 {
            return Err(format!("this reader takes version {V2} records, and this line is version {}", version.v));
        }
        serde_json::from_str(line).map_err(|e| format!("not a version {V2} record: {e}"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// What the producer says about itself, at the start of an epoch.
    Producer(ProducerInfo),
    Scan(Scan),
    Seen(Seen),
    Unseen(Unseen),
    Conn(ConnEvent),
    Coverage(Coverage),
    Heartbeat(Heartbeat),
    Gap(Gap),
    CheckpointBegin(CheckpointBegin),
    CheckpointEnd(CheckpointEnd),
    /// The agent is stopping in good order. Nothing follows in this epoch.
    Stopped,
    /// Resource counters of one subject, read at one moment. Carried in the samples stream,
    /// never among the records a map is made from.
    Samples(Samples),
    /// Follows one tick's samples: what could not be read, and how late the tick was.
    Tick(Tick),
}

/// One reading of every subject. Its outcomes say what is missing from the samples before it,
/// so a missing value is never mistaken for a zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    /// Counted from 1 in each run.
    pub id: u64,
    /// The interval asked for, and how much later than that this tick came.
    pub interval_s: u64,
    pub late_s: f64,
    pub scopes: Vec<ScopeResult>,
}

/// What a set of samples is about, named as the kernel names it. A cgroup by its path and its
/// directory's inode, which on cgroup v2 is the cgroup's ID: one made again under the same path
/// is another subject, and one that lives through an agent restart is the same. An interface by
/// its name and index. A process by its full key. Counters are compared within one boot only.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Host,
    Cgroup { path: String, inode: u64 },
    Process { key: ProcessKey },
    /// A whole block device, by its kernel name.
    Disk { device: String },
    /// A mounted filesystem, by where it is mounted and the device it is.
    Mount { path: String, device: String },
    /// A network interface of the host's own namespace.
    Interface { name: String, index: u64 },
}

/// Counters as read and gauges as they are, by name. Names end in their unit: `_seconds`,
/// `_bytes`, or nothing for a count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Samples {
    pub subject: Subject,
    pub values: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProducerInfo {
    pub machine_id: String,
    pub hostname: String,
    pub kernel: String,
    pub agent_version: String,
}

/// What a scan covers. Each scope has its own verdict and names what it looked at, so an
/// unreadable metadata file does not spoil the fact that a process is gone, and the socket table
/// of one network namespace says nothing about another's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Processes,
    /// The socket table of one network namespace.
    Sockets { netns: u64 },
    /// One place container descriptions are read from.
    Containers { store: String },
    SocketUnits,
    /// The open files of every process. Complete when every process was listed and every one's
    /// files were read. A socket that no process holds is gone, whichever namespace it was in,
    /// and this is the scope that can say so when that namespace itself can no longer be read.
    OpenFiles,
    /// One kind of resource counters: `host`, `disks`, `mounts`, `interfaces`, `cgroups`, `processes`.
    Metrics { what: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopeResult {
    pub scope: Scope,
    pub complete: bool,
    pub reason: Option<String>,
}

/// Written when a scan is over, after everything it found. A reader that has this record and
/// every sequence number from `first_seq` to its own has the whole scan. Until then it has
/// sightings, and cannot conclude anything from what the scan did not report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scan {
    /// Counts within the epoch.
    pub id: u64,
    /// The sequence number of the first record written for this scan. Its own when it found nothing new.
    pub first_seq: u64,
    pub started_boot_ns: u64,
    pub ended_boot_ns: u64,
    pub scopes: Vec<ScopeResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Process,
    Container,
    Pod,
    Listener,
    SocketUnit,
    Conn,
}

/// An object as a scan found it, with its whole state. Written the first time, and again when a
/// fact about it has changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// The scan that found it so. In a checkpoint this is the last scan that actually had the
    /// object, which is the checkpoint's own scan only if that scan could see it.
    pub scan: u64,
    /// True in a checkpoint: the object is repeated, not new and not changed.
    pub restated: bool,
    pub object: Object,
}

/// An object that was there is not in this scan. Written only when the scan was complete for
/// the scope that would have shown it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unseen {
    pub scan: u64,
    /// The kind of object. Not called `kind`, which is the record's own.
    pub object: ObjectKind,
    /// The scope the object was looked for in. The scan has to have been complete for it.
    pub scope: Scope,
    pub id: Id128,
    /// The last scan that had it.
    pub last_seen_scan: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Object {
    Process(ProcessState),
    Container(ContainerState),
    Pod(PodState),
    Listener(ListenerState),
    SocketUnit(SocketUnitState),
    Conn(ScannedConnState),
}

impl Object {
    pub fn kind(&self) -> ObjectKind {
        match self {
            Object::Process(_) => ObjectKind::Process,
            Object::Container(_) => ObjectKind::Container,
            Object::Pod(_) => ObjectKind::Pod,
            Object::Listener(_) => ObjectKind::Listener,
            Object::SocketUnit(_) => ObjectKind::SocketUnit,
            Object::Conn(_) => ObjectKind::Conn,
        }
    }

    /// The scope a scan has to cover completely before it can say this object is not there.
    pub fn scope(&self) -> Scope {
        match self {
            Object::Process(_) => Scope::Processes,
            Object::Container(s) => Scope::Containers { store: s.key.store.clone() },
            Object::Pod(s) => Scope::Containers { store: s.key.store.clone() },
            Object::Listener(s) => Scope::Sockets { netns: s.key.netns },
            Object::SocketUnit(_) => Scope::SocketUnits,
            Object::Conn(s) => Scope::Sockets { netns: s.key.netns },
        }
    }

    pub fn id(&self, producer: Id128, epoch: Id128) -> Id128 {
        match self {
            Object::Process(s) => s.key.id(producer),
            Object::Container(s) => s.key.id(producer),
            Object::Pod(s) => s.key.id(producer),
            Object::Listener(s) => s.key.id(producer, epoch),
            Object::SocketUnit(s) => s.key.id(producer),
            Object::Conn(s) => s.key.id(producer, epoch),
        }
    }
}

/// One run of one program. The key says nothing about which program: a process that replaces
/// its program with another is the same process with a changed fact.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcessKey {
    pub boot_id: String,
    pub pid: u32,
    /// Start time in the kernel's clock ticks since boot.
    pub start_ticks: u64,
}

impl ProcessKey {
    pub fn id(&self, producer: Id128) -> Id128 {
        IdBuilder::new("process").id("producer", producer).text("boot_id", &self.boot_id).num("pid", u64::from(self.pid)).num("start_ticks", self.start_ticks).finish()
    }
}

/// A name a process publishes about itself, and where it was read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Published {
    pub source: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcessState {
    pub key: ProcessKey,
    /// The start time on the boot clock, to the precision of a tick.
    pub start_boot_ns: u64,
    /// Another process may have had this PID within the same tick.
    pub start_uncertain: bool,
    pub exe: String,
    pub comm: String,
    pub uid: u32,
    /// The whole cgroup path. Which unit that means is a rule's business.
    pub cgroup: String,
    pub netns: u64,
    pub host_netns: bool,
    /// The full container ID found in the cgroup path, when there is one.
    pub container_id: Option<String>,
    pub published: Vec<Published>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    /// Whatever runtime a kubelet uses. Its log directory names its containers and not the runtime.
    Cri,
    Containerd,
    Crio,
    Docker,
    Podman,
}

impl Runtime {
    fn as_str(self) -> &'static str {
        match self {
            Runtime::Cri => "cri",
            Runtime::Containerd => "containerd",
            Runtime::Crio => "crio",
            Runtime::Docker => "docker",
            Runtime::Podman => "podman",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContainerKey {
    pub runtime: Runtime,
    /// The directory the description was read from, which tells two daemons on one host apart.
    pub store: String,
    pub id: String,
}

impl ContainerKey {
    pub fn id(&self, producer: Id128) -> Id128 {
        IdBuilder::new("container").id("producer", producer).text("runtime", self.runtime.as_str()).text("store", &self.store).text("id", &self.id).finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PodRef {
    pub name: String,
    pub namespace: String,
    pub uid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compose {
    pub project: String,
    pub service: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContainerState {
    pub key: ContainerKey,
    /// The container's own name, for Docker and Podman. It can change while the container lives.
    pub name: Option<String>,
    /// For a container a kubelet made.
    pub pod: Option<PodRef>,
    /// The container's name within its pod.
    pub container_name: Option<String>,
    pub compose: Option<Compose>,
}

/// A pod as the kubelet's own directory of pods names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PodKey {
    /// The directory it was read from.
    pub store: String,
    pub uid: String,
}

impl PodKey {
    pub fn id(&self, producer: Id128) -> Id128 {
        IdBuilder::new("pod").id("producer", producer).text("store", &self.store).text("uid", &self.uid).finish()
    }
}

/// A pod has processes that are in none of its named containers: its sandbox. Their cgroup
/// names the pod by UID, and this says which pod that is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PodState {
    pub key: PodKey,
    pub name: String,
    pub namespace: String,
}

/// The UID of the pod a cgroup path is under, as the kubelet writes it with either cgroup
/// driver: `.../pod<uid>/...`, or `...-pod<uid with underscores>.slice/...`.
pub fn pod_uid_of(cgroup: &str) -> Option<String> {
    // Only under the kubelet's own hierarchy. A service is free to call a cgroup of its own `pod...`.
    let mut segments = cgroup.split('/').filter(|s| !s.is_empty());
    if !segments.next()?.starts_with("kubepods") {
        return None;
    }
    segments.find_map(|segment| {
        let uid = match segment.strip_suffix(".slice") {
            Some(slice) => slice.rsplit_once("-pod")?.1.replace('_', "-"),
            None => segment.strip_prefix("pod")?.to_string(),
        };
        ((32..=36).contains(&uid.len()) && uid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then_some(uid)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ListenerKey {
    pub boot_id: String,
    pub netns: u64,
    pub inode: u64,
    /// The scan that first saw it. An inode number can be used again within one boot.
    pub first_scan: u64,
}

impl ListenerKey {
    pub fn id(&self, producer: Id128, epoch: Id128) -> Id128 {
        IdBuilder::new("listener").id("producer", producer).id("epoch", epoch).text("boot_id", &self.boot_id).num("netns", self.netns).num("inode", self.inode).num("first_scan", self.first_scan).finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenerState {
    pub key: ListenerKey,
    /// The address and port as bound, such as `0.0.0.0:22`.
    pub bind: SockAddr,
    pub v6only: Option<bool>,
    /// What that reaches in its network namespace, at this scan.
    pub addresses: Vec<SockAddr>,
    /// The processes that hold the socket.
    pub holders: Vec<ProcessKey>,
    /// False when the list was cut or some holder could not be read.
    pub holders_complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SocketUnitKey {
    pub path: String,
}

impl SocketUnitKey {
    pub fn id(&self, producer: Id128) -> Id128 {
        IdBuilder::new("socket_unit").id("producer", producer).text("path", &self.path).finish()
    }
}

/// What a socket unit file says. Not what the service manager is doing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SocketUnitState {
    pub key: SocketUnitKey,
    pub listen: Vec<SockAddr>,
    /// The service the file names, when it names one.
    pub service: Option<String>,
    /// True when systemd accepts each connection itself and starts an instance for it.
    pub accept: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Client,
    Server,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationSource {
    /// Observed as the connection was made.
    Live,
    /// Read from the tracker's table when the agent started. Only for connections already open then.
    StartupDump,
}

/// Evidence that a connection's destination was rewritten. Not a claim about its "real" peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Translation {
    pub backend: SockAddr,
    pub source: TranslationSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScannedConnKey {
    pub first_scan: u64,
    pub netns: u64,
    pub local: SockAddr,
    pub remote: SockAddr,
}

impl ScannedConnKey {
    pub fn id(&self, producer: Id128, epoch: Id128) -> Id128 {
        // Hashed in the one form an address has after a trip through a line of JSON.
        let canonical = |a: &SockAddr| SockAddr::new(a.ip, a.port).to_string();
        IdBuilder::new("conn").id("producer", producer).id("epoch", epoch).num("first_scan", self.first_scan).num("netns", self.netns).text("local", &canonical(&self.local)).text("remote", &canonical(&self.remote)).finish()
    }
}

/// An established connection that a scan found. When it began is not known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScannedConnState {
    pub key: ScannedConnKey,
    /// The kernel's identity for the socket, when the scan could read it. It ties a scan's or a
    /// checkpoint's row to the events of the same connection.
    pub occurrence: Option<u64>,
    pub tcp_state: String,
    /// Which end this is, when that can be told.
    pub end: End,
    pub process: Option<ProcessKey>,
    pub translation: Option<Translation>,
    /// On a checkpoint's row for a connection the agent saw open: when it opened, and where
    /// the connection tracker said it really went then. `process` is then the process that
    /// opened or accepted it, and `end` says which of the two. A reader that no longer has
    /// the event learns from this what the event said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<Opened>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    pub boot_ns: u64,
    pub translation: Option<Translation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnEventKind {
    /// A process on this host opened it.
    Opened,
    /// A process on this host accepted it.
    Accepted,
    Closed,
    /// The attempt ended without a connection.
    Failed,
    /// A scan found it gone. The close itself was not observed.
    Vanished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vanished {
    pub last_seen_scan: u64,
    pub scan: u64,
}

/// What the kernel reported about one connection, as it happened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnEvent {
    /// The kernel's identity for the socket: its cookie. Unique within one boot and network
    /// namespace, and the same after the agent restarts.
    pub occurrence: u64,
    pub event: ConnEventKind,
    /// The process as it was at that instant. `None` when it could not be identified.
    pub process: Option<ProcessKey>,
    /// The network namespace of the socket.
    pub netns: u64,
    pub local: SockAddr,
    /// The peer address as the socket has it.
    pub peer: SockAddr,
    /// The address the program asked for, when that was captured.
    pub requested: Option<SockAddr>,
    pub translation: Option<Translation>,
    /// Set on `Vanished`.
    pub vanished: Option<Vanished>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapState {
    Ok,
    Degraded,
    /// The thing it reads is not on this host.
    Absent,
    /// There is evidence it should be there, and it is not.
    ExpectedMissing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub name: String,
    pub state: CapState,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub capabilities: Vec<Capability>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub last_complete_scan: Option<u64>,
}

/// Records the agent had to throw away, by their sequence numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub from_seq: u64,
    pub to_seq: u64,
    pub kinds: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointBegin {
    pub id: u64,
    /// The scan the checkpoint is cut at.
    pub scan: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointEnd {
    pub id: u64,
    /// How many objects of each kind were restated.
    pub counts: BTreeMap<String, u64>,
    /// True when the checkpoint was cut short, and then it proves nothing about absence.
    pub truncated: bool,
}

//! The reference resolver for version 2 records.
//!
//! `graph(evidence, V, K, rules)` answers: what ran on these hosts at time V and what was
//! connected to what, using only what had been stored by K, as concluded by this rule set.
//! It is a pure function of the stored records. `docs/design/record-contract.md` is its spec.
//!
//! The records and associations given to one call are one tenant's. Whoever stores them keeps
//! tenants apart, and this crate cannot check that: a record does not say whose it is.

mod conns;
mod ingest;
mod objects;
pub mod testkit;
pub mod tie;
pub mod window;
mod workload;

use std::collections::BTreeMap;

use infr_model::SockAddr;
use infr_model::v2::{Body, CapState, Id128, Object, ObjectKind, ProcessKey, Record};
use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// A record as the server stored it. `k` is its position in the server's log, and positions
/// grow in the order records were stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub k: u64,
    pub record: Record,
}

/// Evidence the server holds that no agent sent: "these producers are one Kubernetes cluster".
#[derive(Clone, Debug, PartialEq)]
pub struct Association {
    pub k: u64,
    pub cluster: String,
    pub producers: Vec<Id128>,
}

pub struct Evidence<'a> {
    pub records: &'a [Stored],
    pub associations: &'a [Association],
}

/// The version of the rules in this crate. It changes whenever an answer could.
pub const RESOLVER: u32 = 11;

/// The settings a caller may choose. An answer carries the ones that made it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    /// An edge is drawn for a connection that was open at some moment in this long before V.
    pub lookback_ns: u64,
    /// A producer with no heartbeat and no scan for this long was not watching.
    pub silence_ns: u64,
    /// How far apart the two ends of one connection may be reported, on two hosts' clocks.
    pub pair_skew_ns: u64,
    /// How far from V, beyond the look-back window, evidence may inform the answer at V. See `window`.
    #[serde(default = "default_reach")]
    pub reach_ns: u64,
}

fn default_reach() -> u64 {
    360 * 1_000_000_000
}

impl Default for Rules {
    fn default() -> Rules {
        Rules { lookback_ns: 300 * 1_000_000_000, silence_ns: 75 * 1_000_000_000, pair_skew_ns: 2 * 1_000_000_000, reach_ns: default_reach() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Presence {
    /// Seen before and after, with nothing saying otherwise in between.
    Present,
    /// Inside the bounds of when it began or ended.
    Maybe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Certainty {
    Exact,
    /// Concluded by a named rule that can be wrong.
    Inferred,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WorkloadKind {
    K8s,
    Compose,
    Container,
    Unit,
    Process,
    /// In a container nothing has described yet.
    Unidentified,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorkloadKey {
    /// Who hands out the name: `host:<producer>`, or `cluster:<name>` once producers are associated.
    pub authority: String,
    pub kind: WorkloadKind,
    pub namespace: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub producer: Id128,
    pub process: ProcessKey,
    pub presence: Presence,
    /// The container's name within its pod, or its own name, when the process is in one.
    pub container: Option<String>,
    /// The pod's full name, when the process is in one.
    pub pod: Option<String>,
    /// The process's cgroup path at V, and its container's full ID: where its resource counters are.
    pub cgroup: String,
    pub container_id: Option<String>,
    /// How sure this member's own placement is, and the rule that placed it. A workload's
    /// members can be placed by different rules.
    pub certainty: Certainty,
    pub basis: Cow<'static, str>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workload {
    pub key: WorkloadKey,
    /// The least sure of its members. A member whose placement was not observed at V, only
    /// before or after it, makes this at best inferred.
    pub certainty: Certainty,
    /// The rule that grouped these processes.
    pub basis: Cow<'static, str>,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Party {
    Workload(WorkloadKey),
    /// A socket that only the service manager holds. `unit_hint` is what a unit file says, when
    /// exactly one file that was there at the time claims the socket's address. It is not
    /// called the owner.
    ManagerSocket { authority: String, addr: SockAddr, unit_hint: Option<String> },
    /// The socket's holders are known and are not one workload, or the list was cut.
    Holders(Vec<WorkloadKey>),
    /// More than one socket or accepting process could have served it, and nothing decides.
    Candidates(Vec<WorkloadKey>),
    /// Nothing known but the address. For a client, the port is zero.
    Address(SockAddr),
    /// A process on a watched host that could not be identified.
    UnknownProcess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ServerBasis {
    /// An accept event named the process.
    Accepted,
    /// A scan found the server end of an established connection in this process's hands. Who
    /// accepted it was not observed, and a connected socket can be passed on.
    HeldAtDiscovery,
    /// A listening socket was certainly there when the connection opened, with every socket
    /// that could have been on that address in agreement.
    Listener,
    /// A scan found the connection already open. The listening socket is the one that was
    /// there when it was found, which may not be the one that accepted it.
    ListenerAtDiscovery,
    /// Sockets or accepting processes that could have served it, and nothing decides.
    Candidates,
    Address,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Class {
    Ordinary,
    /// The client is the host's own node agent. Says who, not why.
    NodeAgent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub client: Party,
    /// Where in its workload the client end runs, when it is in a container.
    pub client_container: Option<String>,
    /// The host whose records saw the client end, when the client is a process there that
    /// nobody could identify. Any other party says where it is, or that nobody knows.
    #[serde(default)]
    pub client_producer: Option<Id128>,
    pub server: Party,
    /// Empty when the processes that could have served it are not in one container.
    pub server_container: Option<String>,
    /// The host whose records saw the server end, when the server is a process there that
    /// nobody could identify.
    #[serde(default)]
    pub server_producer: Option<Id128>,
    /// Connections known to have been open at some moment in the window.
    pub connections: u32,
    /// Connections that may have been: last confirmed open before the window, and not known
    /// to have ended until inside or after it.
    pub possible: u32,
    pub class: Class,
    pub basis: ServerBasis,
    /// False when a scan found the connection and could not tell which end it had.
    pub direction_known: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Covered {
    Yes,
    /// Watching, with records missing around this time.
    Uncertain(Cow<'static, str>),
    No(Cow<'static, str>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityView {
    pub name: String,
    pub state: CapState,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProducerView {
    pub producer: Id128,
    /// Whether the agent was running and its records around V have arrived. What it could
    /// see while running is in `capabilities`.
    pub coverage: Covered,
    /// Every capability as the agent last reported it at or before V, `ok` or not. Empty when
    /// it had reported none.
    pub capabilities: Vec<CapabilityView>,
    /// Sequence numbers missing so far and not yet known to be lost.
    pub pending: u64,
    /// Sequence numbers known to be lost: the agent said it discarded them, or it stopped in
    /// good order after them.
    pub lost: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Flag {
    /// One producer, epoch and sequence number with two different contents.
    Conflict { producer: Id128, epoch: Id128, seq: u64 },
    /// Two runs of one producer at the same time: two agents, or a cloned disk.
    OverlappingEpochs { producer: Id128 },
    /// The wall clock moved against the boot clock during a run.
    ClockStep { producer: Id128, epoch: Id128 },
    /// A process was reported with a start time after the scan that saw it.
    ImpossibleStart { producer: Id128, pid: u32 },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Graph {
    /// The version of the rules that made this answer, and the settings they ran with.
    pub resolver: u32,
    pub rules: Rules,
    pub workloads: Vec<Workload>,
    pub edges: Vec<Edge>,
    pub producers: Vec<ProducerView>,
    pub flags: Vec<Flag>,
}

impl Graph {
    /// How sure the answer is that this process was running, for tests and for callers that ask about one.
    pub fn process(&self, producer: Id128, pid: u32) -> Option<Presence> {
        self.workloads.iter().flat_map(|w| &w.members).find(|m| m.producer == producer && m.process.pid == pid).map(|m| m.presence)
    }

    pub fn producer(&self, producer: Id128) -> Option<&ProducerView> {
        self.producers.iter().find(|p| p.producer == producer)
    }

    pub fn workload(&self, name: &str) -> Option<&Workload> {
        self.workloads.iter().find(|w| w.key.name == name)
    }
}

/// The start of the last scan in these records, on the clock the resolver uses: the boot clock, moved
/// to wall time by the first record of the scan's epoch. A wall clock that stepped during the
/// run does not move it. With several hosts, the earliest of their last scans: the latest
/// moment all of them had looked.
pub fn last_scan(stored: &[Stored]) -> Option<u64> {
    latest_scans(stored).into_values().min()
}

/// Each producer's last scan start, as `last_scan` reads them.
pub fn latest_scans(stored: &[Stored]) -> BTreeMap<infr_model::v2::Id128, u64> {
    use std::collections::BTreeMap;
    use infr_model::v2::{Id128, Record};
    // Each epoch's first record, in one pass: it ties the epoch's boot clock to wall time.
    let mut firsts: BTreeMap<(Id128, Id128), &Record> = BTreeMap::new();
    for r in stored.iter().map(|s| &s.record) {
        let slot = firsts.entry((r.producer, r.epoch)).or_insert(r);
        if r.seq < slot.seq {
            *slot = r;
        }
    }
    let mut latest: BTreeMap<Id128, u64> = BTreeMap::new();
    for s in stored {
        let Body::Scan(scan) = &s.record.body else { continue };
        let Some(first) = firsts.get(&(s.record.producer, s.record.epoch)) else { continue };
        let at = (i128::from(scan.started_boot_ns) + i128::from(first.wall_ns) - i128::from(first.boot_ns)).max(0) as u64;
        let slot = latest.entry(s.record.producer).or_default();
        *slot = (*slot).max(at);
    }
    latest
}

/// The map at valid time `v_ns`, from what was stored up to position `k`.
pub fn graph(evidence: &Evidence, v_ns: u64, k: u64, rules: &Rules) -> Graph {
    // Only what is within reach of V informs it, whatever else was given.
    let ranges = window::ranges(&window::Marks::from_records(evidence.records, k), v_ns, rules);
    graph_in(evidence, &ranges, v_ns, k, rules)
}

/// The map at V by K from the records of these ranges: the records a store fetched for them,
/// or more. The ranges are the ones the store placed from the marks, not placed again here.
pub fn graph_in(evidence: &Evidence, ranges: &BTreeMap<(infr_model::v2::Id128, infr_model::v2::Id128), window::Range>, v_ns: u64, k: u64, rules: &Rules) -> Graph {
    let (kept, cuts) = window::within(evidence.records, k, ranges);
    let records = kept.as_deref().unwrap_or(evidence.records);
    graph_cut(&Evidence { records, associations: evidence.associations }, &cuts, v_ns, k, rules)
}

/// The same, from records some of which were left out on purpose. See `window`.
pub(crate) fn graph_cut(evidence: &Evidence, cut: &BTreeMap<(infr_model::v2::Id128, infr_model::v2::Id128), u64>, v_ns: u64, k: u64, rules: &Rules) -> Graph {
    let streams = ingest::Streams::build_cut(evidence.records, k, cut);
    let (timelines, object_flags) = objects::timelines(&streams);
    let world = World::new(&timelines, evidence.associations, k);

    let mut workloads: BTreeMap<WorkloadKey, Workload> = BTreeMap::new();
    for timeline in timelines.values().filter(|t| t.kind == ObjectKind::Process) {
        let Some(objects::At { presence, state: Object::Process(state), state_certain }) = timeline.at(v_ns) else { continue };
        let grouping = world.group(timeline.producer, state, v_ns, state_certain);
        let slot = workloads.entry(grouping.key.clone()).or_insert_with(|| Workload { key: grouping.key.clone(), certainty: grouping.certainty, basis: Cow::Borrowed(grouping.basis), members: Vec::new() });
        slot.certainty = slot.certainty.max(grouping.certainty);
        slot.members.push(Member { producer: timeline.producer, process: state.key.clone(), presence, container: grouping.container, pod: grouping.pod, cgroup: state.cgroup.clone(), container_id: state.container_id.clone(), certainty: grouping.certainty, basis: Cow::Borrowed(grouping.basis) });
    }
    let mut workloads: Vec<Workload> = workloads.into_values().collect();
    for w in &mut workloads {
        w.members.sort_by(|a, b| (a.producer, &a.process).cmp(&(b.producer, &b.process)));
    }

    let edges = conns::edges(&streams, &timelines, &world, v_ns, rules);
    let producers = coverage(&streams, v_ns, rules);
    let mut flags = streams.flags;
    flags.extend(object_flags);
    flags.sort();
    flags.dedup();
    Graph { resolver: RESOLVER, rules: rules.clone(), workloads, edges, producers, flags }
}

/// A listening socket at V: where it listened, in which network namespace, held by which
/// processes, and which workload each of them was in, by the map's own rules.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenerView {
    pub producer: Id128,
    /// With the inode and the scan that first saw it, which socket this is: one made again on
    /// the same port is another.
    pub id: Id128,
    pub netns: u64,
    pub bind: SockAddr,
    /// The addresses a wildcard bind reaches in its namespace.
    pub addresses: Vec<SockAddr>,
    pub presence: Presence,
    pub holders: Vec<Holder>,
    /// Whether every holder is known.
    pub holders_complete: bool,
    /// A systemd socket unit that lists this address: a hint, not a holder.
    pub socket_unit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Holder {
    pub process: ProcessKey,
    pub workload: Option<WorkloadKey>,
}

/// Listening sockets at V by K, and each producer's coverage then.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Listening {
    pub listeners: Vec<ListenerView>,
    pub producers: Vec<ProducerView>,
}

/// The listening sockets at V from the records of these ranges, as `graph_in` makes the map.
pub fn listening_in(evidence: &Evidence, ranges: &BTreeMap<(Id128, Id128), window::Range>, v_ns: u64, k: u64, rules: &Rules) -> Listening {
    let (kept, cuts) = window::within(evidence.records, k, ranges);
    let records = kept.as_deref().unwrap_or(evidence.records);
    let streams = ingest::Streams::build_cut(records, k, &cuts);
    let (timelines, _) = objects::timelines(&streams);
    let world = World::new(&timelines, evidence.associations, k);
    let units: Vec<(Id128, &infr_model::v2::SocketUnitState)> = timelines
        .values()
        .filter(|t| t.kind == ObjectKind::SocketUnit)
        .filter_map(|t| match t.at(v_ns) {
            Some(objects::At { state: Object::SocketUnit(u), .. }) => Some((t.producer, u)),
            _ => None,
        })
        .collect();
    let mut listeners = Vec::new();
    for ((producer, id), timeline) in timelines.iter().filter(|(_, t)| t.kind == ObjectKind::Listener) {
        let Some(objects::At { presence, state: Object::Listener(l), .. }) = timeline.at(v_ns) else { continue };
        let holders = l
            .holders
            .iter()
            .map(|key| {
                let workload = timelines.get(&(*producer, key.id(*producer))).and_then(|t| match t.at(v_ns) {
                    Some(objects::At { state: Object::Process(p), state_certain, .. }) => Some(world.group(*producer, p, v_ns, state_certain).key),
                    _ => None,
                });
                Holder { process: key.clone(), workload }
            })
            .collect();
        let socket_unit = units.iter().find(|(p, u)| p == producer && u.listen.iter().any(|a| a.port == l.bind.port && (a.ip == l.bind.ip || a.ip.is_unspecified() || l.bind.ip.is_unspecified()))).map(|(_, u)| u.service.clone().unwrap_or_else(|| u.key.path.clone()));
        listeners.push(ListenerView { producer: *producer, id: *id, netns: l.key.netns, bind: l.bind, addresses: l.addresses.clone(), presence, holders, holders_complete: l.holders_complete, socket_unit });
    }
    listeners.sort_by(|a, b| (a.producer, a.bind.port, a.netns, a.id).cmp(&(b.producer, b.bind.port, b.netns, b.id)));
    Listening { listeners, producers: coverage(&streams, v_ns, rules) }
}

/// What the rules need to look things up: containers by the ID a process's cgroup names, and
/// which cluster a producer has been associated with.
pub(crate) struct World<'a> {
    /// Every description of a container ID on a producer, one per store that has one.
    containers: BTreeMap<(Id128, &'a str), Vec<&'a objects::Timeline<'a>>>,
    /// Pods by UID.
    pods: BTreeMap<(Id128, &'a str), Vec<&'a objects::Timeline<'a>>>,
    /// Socket units that have systemd accept each connection itself, by the unit's name
    /// without `.socket`. Such a unit starts an instance of its template per connection.
    accepting: BTreeMap<(Id128, String), &'a objects::Timeline<'a>>,
    clusters: BTreeMap<Id128, &'a str>,
}

impl<'a> World<'a> {
    fn new(timelines: &'a objects::Timelines<'a>, associations: &'a [Association], k: u64) -> World<'a> {
        let mut containers: BTreeMap<(Id128, &'a str), Vec<&'a objects::Timeline<'a>>> = BTreeMap::new();
        let mut pods: BTreeMap<(Id128, &'a str), Vec<&'a objects::Timeline<'a>>> = BTreeMap::new();
        let mut accepting = BTreeMap::new();
        for timeline in timelines.values() {
            match timeline.first_state() {
                Some(Object::Container(c)) => containers.entry((timeline.producer, c.key.id.as_str())).or_default().push(timeline),
                Some(Object::Pod(p)) => pods.entry((timeline.producer, p.key.uid.as_str())).or_default().push(timeline),
                Some(Object::SocketUnit(u)) => {
                    let stem = u.key.path.rsplit('/').next().unwrap_or(&u.key.path).trim_end_matches(".socket").to_string();
                    accepting.insert((timeline.producer, stem), timeline);
                }
                _ => {}
            }
        }
        // An association is evidence with its own place in the log. Later ones win.
        let mut clusters = BTreeMap::new();
        let mut known: Vec<&Association> = associations.iter().filter(|a| a.k <= k).collect();
        known.sort_by_key(|a| a.k);
        for a in known {
            for producer in &a.producers {
                clusters.insert(*producer, a.cluster.as_str());
            }
        }
        World { containers, pods, accepting, clusters }
    }

    /// The workload a process belonged to at `t`. `observed` says whether `p` is the process
    /// as it was seen to be at `t`, or only the nearest description of it.
    pub(crate) fn group(&self, producer: Id128, p: &infr_model::v2::ProcessState, t: u64, observed: bool) -> workload::Grouping {
        let mut certain = observed;
        let mut described = Vec::new();
        let container_id = p.container_id.as_deref().or_else(|| workload::podman_monitor_of(&p.cgroup));
        for timeline in container_id.and_then(|id| self.containers.get(&(producer, id))).into_iter().flatten() {
            // The description as it stood then. Failing that, the nearest one: a container
            // that was only described later was still the same container, and what can have
            // changed about it since is its name.
            let (state, held) = match timeline.at(t) {
                Some(at) => (Some(at.state), at.state_certain),
                None => (timeline.nearest(t), false),
            };
            if let Some(Object::Container(c)) = state {
                certain &= held;
                described.push(c);
            }
        }
        let cluster = self.clusters.get(&producer).copied();
        let mut grouping = workload::classify(producer, p, &described, cluster);
        // In a container nothing describes, under a pod the kubelet's directory names: the
        // pod's sandbox, or a container whose log has not been made yet.
        if grouping.key.kind == WorkloadKind::Unidentified
            && described.is_empty()
            && let Some(uid) = infr_model::v2::pod_uid_of(&p.cgroup)
            && let Some([timeline]) = self.pods.get(&(producer, uid.as_str())).map(Vec::as_slice)
            && let Some(Object::Pod(pod)) = timeline.at(t).map(|at| at.state).or_else(|| timeline.nearest(t))
        {
            grouping = workload::in_pod(producer, pod, cluster);
        }
        // An instance of a template whose socket unit accepts connections itself is named
        // after one connection. The service is the template.
        if grouping.key.kind == WorkloadKind::Unit
            && let Some((stem, _)) = grouping.key.name.split_once('@')
            && grouping.key.name.ends_with(".service")
            // A unit of the system's manager, and a socket unit file that was there at the time.
            && grouping.key.namespace == "-"
            && let Some(unit) = self.accepting.get(&(producer, stem.to_string()))
            && matches!(unit.at(t).map(|at| at.state), Some(Object::SocketUnit(u)) if u.accept)
        {
            grouping.key.name = format!("{stem}@.service");
            grouping.basis = "socket-unit-template";
            grouping.certainty = grouping.certainty.max(Certainty::Inferred);
        }
        if !certain {
            grouping.certainty = grouping.certainty.max(Certainty::Inferred);
        }
        grouping
    }
}

/// Whether each producer was watching at `v`, and what it could see.
fn coverage(streams: &ingest::Streams, v: u64, rules: &Rules) -> Vec<ProducerView> {
    let mut by_producer: BTreeMap<Id128, Vec<&ingest::Epoch>> = BTreeMap::new();
    for epoch in &streams.epochs {
        by_producer.entry(epoch.producer).or_default().push(epoch);
    }
    let rank = |c: &Covered| match c {
        Covered::Yes => 0,
        Covered::Uncertain(_) => 1,
        Covered::No(_) => 2,
    };
    by_producer
        .into_iter()
        .map(|(producer, epochs)| {
            let mut best: Option<(Covered, Vec<CapabilityView>)> = None;
            for epoch in epochs.iter().filter(|e| e.t_first <= v && v <= e.t_last) {
                // Only a heartbeat or a scan shows the agent was running its rounds. The run's
                // first record stands for the one before V. Other records, such as a connection
                // the kernel reported, can keep coming from an agent that has stopped scanning.
                let before = epoch.alive.iter().rev().find(|t| **t <= v).copied().unwrap_or(epoch.t_first);
                let verdict = match epoch.alive.iter().find(|t| **t >= v) {
                    None => Covered::No(Cow::Borrowed("no heartbeat or scan after this time")),
                    Some(after) if after - before > rules.silence_ns => Covered::No(Cow::Borrowed("the agent wrote nothing around this time")),
                    Some(_) => match epoch.holes.iter().find(|h| h.since <= v && v < h.until) {
                        Some(hole) if hole.confirmed => Covered::Uncertain(Cow::Borrowed("records were lost around this time")),
                        Some(_) => Covered::Uncertain(Cow::Borrowed("records are missing around this time")),
                        None => Covered::Yes,
                    },
                };
                // With two runs at once, the better view of this moment is the one that counts.
                if best.as_ref().is_none_or(|(b, _)| rank(&verdict) < rank(b)) {
                    let reported = epoch.records.iter().rev().filter(|r| epoch.time_of(r) <= v).find_map(|r| if let Body::Coverage(c) = &r.body { Some(c) } else { None });
                    let capabilities = reported.map(|c| c.capabilities.iter().map(|cap| CapabilityView { name: cap.name.clone(), state: cap.state, reason: cap.reason.clone() }).collect()).unwrap_or_default();
                    best = Some((verdict, capabilities));
                }
            }
            let (mut pending, mut lost) = (0, 0);
            for hole in epochs.iter().flat_map(|e| &e.holes) {
                let n = hole.to_seq - hole.from_seq + 1;
                if hole.confirmed { lost += n } else { pending += n }
            }
            let (coverage, capabilities) = best.unwrap_or((Covered::No(Cow::Borrowed("no agent run covers this time")), Vec::new()));
            ProducerView { producer, coverage, capabilities, pending, lost }
        })
        .collect()
}

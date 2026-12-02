//! Writing a host's records by hand, for replays.
//!
//! A `Host` is one producer with a clock. Each call writes the record an agent would have
//! written at that moment. Nothing here is clever: a replay should read like the story it tells.

use std::collections::BTreeMap;

use infr_model::SockAddr;
use infr_model::v2::*;

use crate::Stored;

pub const S: u64 = 1_000_000_000;
/// Wall-clock time at which every test host booted.
pub const T0: u64 = 1_800_000_000 * S;

pub fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().expect("an address and a port");
    SockAddr::new(a.ip(), a.port())
}

pub struct Host {
    pub producer: Id128,
    pub epoch: Id128,
    pub boot_id: String,
    seq: u64,
    scan: u64,
    checkpoint: u64,
    boot_ns: u64,
    /// Wall time is the boot clock plus this.
    wall_offset: u64,
    out: Vec<Record>,
    /// A scan that has begun and whose record is not written yet: (number, first sequence
    /// number, start, scopes it could not cover).
    open_scan: Option<(u64, u64, u64, Vec<Scope>)>,
    /// Network namespaces something has been seen in, so each scan gives a verdict for them.
    namespaces: std::collections::BTreeSet<u64>,
}

impl Host {
    pub fn new(n: u8) -> Host {
        Host { producer: Id128(u128::from(n)), epoch: Id128(u128::from(n) * 1_000 + 1), boot_id: format!("boot-{n}-1"), seq: 0, scan: 0, checkpoint: 0, boot_ns: 0, wall_offset: T0, out: Vec::new(), open_scan: None, namespaces: [1].into() }
    }

    /// Moves the clock to `secs` after boot.
    pub fn at(&mut self, secs: f64) -> &mut Host {
        self.end_scan();
        self.boot_ns = (secs * S as f64) as u64;
        self
    }

    /// Writes the record of the scan in progress, after everything it found. A scan takes 40 ms.
    fn end_scan(&mut self) {
        let Some((id, first_seq, started, incomplete)) = self.open_scan.take() else { return };
        let mut all = vec![Scope::Processes, Scope::SocketUnits, Scope::Containers { store: "/var/log/containers".into() }, Scope::Containers { store: "/var/log/pods".into() }, Scope::Containers { store: "/var/lib/docker".into() }];
        all.extend(self.namespaces.iter().map(|netns| Scope::Sockets { netns: *netns }));
        let scopes = all.into_iter().map(|scope| ScopeResult { complete: !incomplete.contains(&scope), reason: incomplete.contains(&scope).then(|| "could not be read".to_string()), scope }).collect();
        let now = self.boot_ns;
        self.boot_ns = started + 40_000_000;
        self.emit(Body::Scan(Scan { id, first_seq, started_boot_ns: started, ended_boot_ns: started + 40_000_000, scopes }));
        self.boot_ns = now;
    }

    /// The wall-clock time `secs` after this host booted, as its first record would map it.
    pub fn wall(&self, secs: f64) -> u64 {
        T0 + (secs * S as f64) as u64
    }

    /// The wall clock jumps by `secs`, forwards or backwards. The boot clock does not.
    pub fn step_wall(&mut self, secs: i64) -> &mut Host {
        self.wall_offset = (self.wall_offset as i64 + secs * S as i64) as u64;
        self
    }

    /// The agent starts again: a new epoch, sequence numbers and scan numbers from zero.
    pub fn restart(&mut self) -> &mut Host {
        self.end_scan();
        self.epoch = Id128(self.epoch.0 + 1);
        self.seq = 0;
        self.scan = 0;
        self.checkpoint = 0;
        self
    }

    /// The same enrolment with a different epoch, for two agents running at once.
    pub fn second_agent(&self) -> Host {
        Host { producer: self.producer, epoch: Id128(self.epoch.0 + 500), boot_id: self.boot_id.clone(), seq: 0, scan: 0, checkpoint: 0, boot_ns: self.boot_ns, wall_offset: self.wall_offset, out: Vec::new(), open_scan: None, namespaces: [1].into() }
    }

    pub fn emit(&mut self, body: Body) -> &mut Host {
        self.out.push(Record { v: V2, producer: self.producer, epoch: self.epoch, seq: self.seq, boot_id: self.boot_id.clone(), boot_ns: self.boot_ns, wall_ns: self.boot_ns + self.wall_offset, body });
        self.seq += 1;
        self
    }

    /// Uses up a sequence number without writing a record, as if the record were lost.
    pub fn lose(&mut self) -> &mut Host {
        self.seq += 1;
        self
    }

    /// Begins a scan that will be complete for every scope. Returns its number. What is seen and
    /// unseen until the clock moves belongs to it, and its record is written then.
    pub fn scan(&mut self) -> u64 {
        self.scan_with(&[])
    }

    /// Begins a scan that cannot cover the given scopes.
    pub fn scan_with(&mut self, incomplete: &[Scope]) -> u64 {
        self.end_scan();
        self.scan += 1;
        self.open_scan = Some((self.scan, self.seq, self.boot_ns, incomplete.to_vec()));
        self.scan
    }

    fn note_namespace(&mut self, object: &Object) {
        if let Scope::Sockets { netns } = object.scope() {
            self.namespaces.insert(netns);
        }
    }

    pub fn see(&mut self, object: Object) -> &mut Host {
        self.note_namespace(&object);
        let scan = self.scan;
        self.emit(Body::Seen(Seen { scan, restated: false, object }))
    }

    pub fn restate(&mut self, object: Object) -> &mut Host {
        self.note_namespace(&object);
        let scan = self.scan;
        self.emit(Body::Seen(Seen { scan, restated: true, object }))
    }

    /// The object is not in the current scan. `last_seen` is the scan that last had it.
    pub fn unsee(&mut self, object: &Object, last_seen: u64) -> &mut Host {
        let (scan, kind, id) = (self.scan, object.kind(), object.id(self.producer, self.epoch));
        self.emit(Body::Unseen(Unseen { scan, object: kind, scope: object.scope(), id, last_seen_scan: last_seen }))
    }

    pub fn heartbeat(&mut self) -> &mut Host {
        self.end_scan();
        let last = (self.scan > 0).then_some(self.scan);
        self.emit(Body::Heartbeat(Heartbeat { last_complete_scan: last }))
    }

    pub fn coverage(&mut self, capabilities: &[(&str, CapState)]) -> &mut Host {
        let capabilities = capabilities.iter().map(|(name, state)| Capability { name: name.to_string(), state: *state, reason: (*state != CapState::Ok).then(|| "test".to_string()) }).collect();
        self.emit(Body::Coverage(Coverage { capabilities }))
    }

    /// The agent says it discarded the records with these sequence numbers.
    pub fn gap(&mut self, from_seq: u64, to_seq: u64) -> &mut Host {
        self.emit(Body::Gap(Gap { from_seq, to_seq, kinds: BTreeMap::new() }))
    }

    pub fn checkpoint_begin(&mut self) -> u64 {
        self.checkpoint += 1;
        let (id, scan) = (self.checkpoint, self.scan);
        self.emit(Body::CheckpointBegin(CheckpointBegin { id, scan }));
        id
    }

    pub fn checkpoint_end(&mut self, id: u64, counts: &[(&str, u64)]) -> &mut Host {
        let counts = counts.iter().map(|(k, n)| (k.to_string(), *n)).collect();
        self.emit(Body::CheckpointEnd(CheckpointEnd { id, counts, truncated: false }))
    }

    /// A checkpoint that says it was cut short.
    pub fn checkpoint_cut_short(&mut self, id: u64, counts: &[(&str, u64)]) -> &mut Host {
        let counts = counts.iter().map(|(k, n)| (k.to_string(), *n)).collect();
        self.emit(Body::CheckpointEnd(CheckpointEnd { id, counts, truncated: true }))
    }

    pub fn stopped(&mut self) -> &mut Host {
        self.end_scan();
        self.emit(Body::Stopped)
    }

    pub fn conn(&mut self, event: ConnEvent) -> &mut Host {
        self.emit(Body::Conn(event))
    }

    /// The key of a process on this host, in its current boot.
    pub fn pkey(&self, pid: u32, start_secs: u64) -> ProcessKey {
        ProcessKey { boot_id: self.boot_id.clone(), pid, start_ticks: start_secs * 100 }
    }

    /// A process on the host itself, in the given cgroup.
    pub fn process(&self, pid: u32, start_secs: u64, exe: &str, cgroup: &str) -> Object {
        Object::Process(ProcessState {
            key: self.pkey(pid, start_secs),
            start_boot_ns: start_secs * S,
            start_uncertain: false,
            exe: exe.to_string(),
            comm: exe.rsplit('/').next().unwrap_or(exe).to_string(),
            uid: 0,
            cgroup: cgroup.to_string(),
            netns: 1,
            host_netns: true,
            container_id: None,
            published: Vec::new(),
        })
    }

    /// The host reboots: a new boot ID, the boot clock back to zero, and a new epoch.
    pub fn reboot(&mut self, wall_secs: f64) -> &mut Host {
        let n = self.boot_id.rsplit('-').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(1);
        self.boot_id = format!("{}-{}", self.boot_id.rsplit_once('-').map_or("boot", |(head, _)| head), n + 1);
        self.wall_offset += (wall_secs * S as f64) as u64;
        self.boot_ns = 0;
        self.restart()
    }

    /// A process inside a container, by the container's full ID. `kubelet` picks the cgroup form.
    pub fn contained(&self, pid: u32, start_secs: u64, exe: &str, container_id: &str, kubelet: bool) -> Object {
        let cgroup = if kubelet { format!("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod5abc.slice/cri-containerd-{container_id}.scope") } else { format!("/system.slice/docker-{container_id}.scope") };
        let Object::Process(mut p) = self.process(pid, start_secs, exe, &cgroup) else { unreachable!() };
        p.netns = 4_026_530_000 + u64::from(pid);
        p.host_netns = false;
        p.container_id = Some(container_id.to_string());
        Object::Process(p)
    }

    /// A container a kubelet made, as its log directory names it.
    pub fn pod_container(&self, container_id: &str, pod: &str, namespace: &str, container: &str) -> Object {
        Object::Container(ContainerState {
            key: ContainerKey { runtime: Runtime::Containerd, store: "/var/log/containers".into(), id: container_id.to_string() },
            name: None,
            pod: Some(PodRef { name: pod.to_string(), namespace: namespace.to_string(), uid: None }),
            container_name: Some(container.to_string()),
            compose: None,
        })
    }

    /// A pod, as the kubelet's directory of pods names it.
    pub fn pod(&self, uid: &str, name: &str, namespace: &str) -> Object {
        Object::Pod(PodState { key: PodKey { store: "/var/log/pods".into(), uid: uid.to_string() }, name: name.to_string(), namespace: namespace.to_string() })
    }

    /// A Docker container, with its Compose project and service when it has them.
    pub fn docker_container(&self, container_id: &str, name: &str, compose: Option<(&str, &str)>) -> Object {
        Object::Container(ContainerState {
            key: ContainerKey { runtime: Runtime::Docker, store: "/var/lib/docker".into(), id: container_id.to_string() },
            name: Some(name.to_string()),
            pod: None,
            container_name: None,
            compose: compose.map(|(project, service)| Compose { project: project.to_string(), service: service.to_string() }),
        })
    }

    fn event(&mut self, occurrence: u64, event: ConnEventKind, process: Option<ProcessKey>, netns: u64, local: &str, peer: &str) -> ConnEvent {
        ConnEvent { occurrence, event, process, netns, local: sa(local), peer: sa(peer), requested: None, translation: None, vanished: None }
    }

    /// A process on this host opened a connection, in the host's network namespace.
    pub fn opened(&mut self, occurrence: u64, process: Option<ProcessKey>, local: &str, peer: &str) -> &mut Host {
        let e = self.event(occurrence, ConnEventKind::Opened, process, 1, local, peer);
        self.conn(e)
    }

    /// A process on this host accepted a connection, in the host's network namespace.
    pub fn accepted(&mut self, occurrence: u64, process: Option<ProcessKey>, local: &str, peer: &str) -> &mut Host {
        let e = self.event(occurrence, ConnEventKind::Accepted, process, 1, local, peer);
        self.conn(e)
    }

    pub fn closed(&mut self, occurrence: u64, local: &str, peer: &str) -> &mut Host {
        let e = self.event(occurrence, ConnEventKind::Closed, None, 1, local, peer);
        self.conn(e)
    }

    /// A scan found the connection gone. `last_seen` is the scan that last had it.
    pub fn vanished(&mut self, occurrence: u64, local: &str, peer: &str, last_seen: u64) -> &mut Host {
        let mut e = self.event(occurrence, ConnEventKind::Vanished, None, 1, local, peer);
        e.vanished = Some(Vanished { last_seen_scan: last_seen, scan: self.scan });
        self.conn(e)
    }

    /// A listening socket in the host's network namespace, first seen in the current scan.
    pub fn listener(&self, inode: u64, bind: &str, addresses: &[&str], holders: &[ProcessKey]) -> Object {
        Object::Listener(ListenerState {
            key: ListenerKey { boot_id: self.boot_id.clone(), netns: 1, inode, first_scan: self.scan },
            bind: sa(bind),
            v6only: None,
            addresses: addresses.iter().map(|a| sa(a)).collect(),
            holders: holders.to_vec(),
            holders_complete: true,
        })
    }

    pub fn socket_unit(&self, path: &str, listen: &[&str], service: Option<&str>, accept: bool) -> Object {
        Object::SocketUnit(SocketUnitState { key: SocketUnitKey { path: path.to_string() }, listen: listen.iter().map(|a| sa(a)).collect(), service: service.map(str::to_string), accept })
    }

    /// An established connection a scan found, first seen in the current scan.
    pub fn found(&self, end: End, process: Option<ProcessKey>, local: &str, remote: &str, backend: Option<&str>) -> Object {
        Object::Conn(ScannedConnState {
            key: ScannedConnKey { first_scan: self.scan, netns: 1, local: sa(local), remote: sa(remote) },
            occurrence: None,
            tcp_state: "established".into(),
            end,
            process,
            translation: backend.map(|b| Translation { backend: sa(b), source: TranslationSource::StartupDump }),
            opened: None,
        })
    }

    /// The same, with the kernel's identity for the socket, as a scan that can read it reports.
    pub fn row(&self, occurrence: u64, end: End, process: Option<ProcessKey>, local: &str, remote: &str) -> Object {
        let Object::Conn(mut c) = self.found(end, process, local, remote, None) else { unreachable!() };
        c.occurrence = Some(occurrence);
        Object::Conn(c)
    }

    /// Everything written so far. A scan in progress is ended first.
    pub fn records(&mut self) -> Vec<Record> {
        self.end_scan();
        self.out.clone()
    }
}

/// Stores records in the order given. The position of each is its K, counting from 1.
pub fn deliver(records: Vec<Record>) -> Vec<Stored> {
    records.into_iter().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect()
}

/// A full container ID made from one hex digit, for readability.
pub fn cid(digit: char) -> String {
    std::iter::repeat_n(digit, 64).collect()
}

/// The resolver's answer, asked twice: from every record, and from only the records a store
/// would fetch, having read the marks alone. It fails when the two differ, naming what
/// differs. Tests ask through this, so every question they ask checks the reach's construction.
pub fn graph(evidence: &crate::Evidence, v_ns: u64, k: u64, rules: &crate::Rules) -> crate::Graph {
    let full = crate::graph(evidence, v_ns, k, rules);
    let ranges = crate::window::ranges(&crate::window::Marks::from_records(evidence.records, k), v_ns, rules);
    let fetched: Vec<Stored> = evidence.records.iter().filter(|s| s.k <= k && ranges.get(&(s.record.producer, s.record.epoch)).is_some_and(|r| r.keeps(s.record.seq))).cloned().collect();
    let part = crate::graph_in(&crate::Evidence { records: &fetched, associations: evidence.associations }, &ranges, v_ns, k, rules);
    if part != full {
        let what = |name: &str, a: String, b: String| if a == b { String::new() } else { format!("\n{name}:\n  every record: {a}\n  fetched:      {b}") };
        panic!(
            "the answer at V {v_ns} by K {k} from the {} records a store would fetch, of {}, is not the answer from all of them:{}{}{}{}\nranges: {ranges:?}",
            fetched.len(),
            evidence.records.len(),
            what("workloads", format!("{:?}", full.workloads), format!("{:?}", part.workloads)),
            what("edges", format!("{:?}", full.edges), format!("{:?}", part.edges)),
            what("producers", format!("{:?}", full.producers), format!("{:?}", part.producers)),
            what("flags", format!("{:?}", full.flags), format!("{:?}", part.flags)),
        );
    }
    full
}

impl Host {
    /// A whole checkpoint, as the agent writes one: everything given, restated, each with the
    /// last scan that had it, and the counts.
    pub fn checkpoint(&mut self, objects: Vec<(Object, u64)>) -> &mut Host {
        let id = self.checkpoint_begin();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for (object, last_seen) in objects {
            let kind = match &object {
                Object::Process(_) => "process",
                Object::Container(_) => "container",
                Object::Pod(_) => "pod",
                Object::Listener(_) => "listener",
                Object::SocketUnit(_) => "socket_unit",
                Object::Conn(_) => "conn",
            };
            *counts.entry(kind.to_string()).or_default() += 1;
            self.note_namespace(&object);
            self.emit(Body::Seen(Seen { scan: last_seen, restated: true, object }));
        }
        let counts: Vec<(&str, u64)> = counts.iter().map(|(k, n)| (k.as_str(), *n)).collect();
        self.checkpoint_end(id, &counts)
    }

    /// The row a checkpoint restates a connection with that the agent saw open: its identity,
    /// who opened or accepted it, and when, in the host's network namespace.
    #[allow(clippy::too_many_arguments)]
    pub fn open_row(&self, occurrence: u64, end: End, process: Option<ProcessKey>, local: &str, peer: &str, opened_secs: f64, first_scan: u64, backend: Option<&str>) -> Object {
        Object::Conn(ScannedConnState {
            key: ScannedConnKey { first_scan, netns: 1, local: sa(local), remote: sa(peer) },
            occurrence: Some(occurrence),
            tcp_state: "established".into(),
            end,
            process,
            translation: None,
            opened: Some(Opened { boot_ns: (opened_secs * S as f64) as u64, translation: backend.map(|b| Translation { backend: sa(b), source: TranslationSource::Live }) }),
        })
    }
}

impl Host {
    /// The number of the scan in progress, or the last one.
    pub fn current_scan(&self) -> u64 {
        self.scan
    }
}

impl Host {
    /// The record an agent writes first: who the host is.
    pub fn producer_info(&mut self, hostname: &str, agent_version: &str) -> &mut Host {
        let info = ProducerInfo { machine_id: format!("machine-{}", self.producer), hostname: hostname.into(), kernel: "6.8.0".into(), agent_version: agent_version.into() };
        self.emit(Body::Producer(info))
    }
}

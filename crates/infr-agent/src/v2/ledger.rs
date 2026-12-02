//! From scans to records: what is new, what changed, what is gone, and the scan's own record last.
//!
//! The ledger holds the agent's picture of the host: every object it has stated and not yet
//! reported gone. A scan is compared with that picture and only the differences are written.
//! Nothing is kept across a restart. A new run is a new epoch, whose first scan states everything.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::SockAddr;
use infr_model::v2::*;

use super::conns::{KernelConn, Kind};
use super::snapshot::Snapshot;
use super::stores::StoreScan;

/// The two clocks every record carries, read when the record is written.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub boot_ns: u64,
    pub wall_ns: u64,
}

struct Known {
    object: Object,
    last_seen_scan: u64,
    /// For an object read between two scans and not yet found by one: when it was read. A scan
    /// that listed things before that moment cannot say it is gone.
    between_at: Option<u64>,
}

/// A connection an event opened and nothing has ended yet.
struct OpenConn {
    occurrence: u64,
    netns: u64,
    local: SockAddr,
    peer: SockAddr,
    end: End,
    process: Option<ProcessKey>,
    opened_boot_ns: u64,
    /// Where the connection tracker said it really went when it opened.
    translation: Option<Translation>,
    /// The scan that was current when it opened, and the last scan that found it established.
    first_scan: u64,
    last_seen_scan: u64,
    /// Its socket's inode, once a scan has found it. With that, the agent can tell whether
    /// any process still holds the socket after its namespace can no longer be read.
    inode: Option<u64>,
}

/// A network namespace and the two addresses of a connection in it.
type Addresses = (u64, SockAddr, SockAddr);

pub struct Ledger {
    producer: Id128,
    epoch: Id128,
    boot_id: String,
    seq: u64,
    scan: u64,
    checkpoint: u64,
    last_complete_scan: Option<u64>,
    known: BTreeMap<Id128, Known>,
    /// The scan that first saw each listening socket, by namespace and inode. An inode number
    /// can be used again, so a socket that was reported gone starts over.
    listener_first: BTreeMap<(u64, u64), u64>,
    /// Open connections by the socket's address in kernel memory, which is how a close names
    /// its open, and by their addresses, which is how a scan finds them.
    open: BTreeMap<u64, OpenConn>,
    open_by_addresses: BTreeMap<Addresses, u64>,
    /// And in the order they opened, for pushing the oldest out of a full table.
    open_order: BTreeMap<u64, u64>,
    max_open: usize,
    next_occurrence: u64,
    forgotten: u64,
    /// Connections pushed out of the table and not yet looked for by a scan that read their
    /// namespace. Such a scan finds each again as a row, or finds it gone. Until one has, an
    /// inventory may be missing a live connection and says it was cut short.
    forgotten_pending: BTreeSet<Addresses>,
    /// Connections the last scan reported vanished, with the identity each had. A close that
    /// the kernel had already reported, and that was still waiting to be read, is theirs.
    recent_vanished: BTreeMap<Addresses, u64>,
    /// More closes arrived between two scans than are remembered.
    closes_overflowed: bool,
    /// The scan that first found each connection no event opened, and its socket's inode as
    /// last seen, which is how to tell whether any process still holds it.
    row_first: BTreeMap<Addresses, u64>,
    row_inode: BTreeMap<Addresses, u64>,
    /// What the connection tracker said at start: local and peer address to backend.
    startup: BTreeMap<(SockAddr, SockAddr), SockAddr>,
    /// Closes the kernel reported since the last scan, with their times. A scan reads the
    /// socket table and only later makes its records. A connection that closed in between
    /// was in the table, and is not open.
    recent_closes: Vec<(Addresses, u64)>,
}

const MAX_RECENT_CLOSES: usize = 100_000;

const DEFAULT_MAX_OPEN: usize = 65_536;

fn kind_name(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Process => "process",
        ObjectKind::Container => "container",
        ObjectKind::Pod => "pod",
        ObjectKind::Listener => "listener",
        ObjectKind::SocketUnit => "socket_unit",
        ObjectKind::Conn => "conn",
    }
}

impl Ledger {
    pub fn new(producer: Id128, epoch: Id128, boot_id: &str) -> Ledger {
        Ledger::with_capacity(producer, epoch, boot_id, DEFAULT_MAX_OPEN)
    }

    /// `max_open` is how many open connections the agent keeps track of at once.
    pub fn with_capacity(producer: Id128, epoch: Id128, boot_id: &str, max_open: usize) -> Ledger {
        Ledger {
            producer,
            epoch,
            boot_id: boot_id.to_string(),
            seq: 0,
            scan: 0,
            checkpoint: 0,
            last_complete_scan: None,
            known: BTreeMap::new(),
            listener_first: BTreeMap::new(),
            open: BTreeMap::new(),
            open_by_addresses: BTreeMap::new(),
            open_order: BTreeMap::new(),
            max_open: max_open.max(1),
            // A counter. An occurrence is unique within the epoch, and the epoch is on every record.
            next_occurrence: 0,
            forgotten: 0,
            forgotten_pending: BTreeSet::new(),
            recent_vanished: BTreeMap::new(),
            closes_overflowed: false,
            row_first: BTreeMap::new(),
            row_inode: BTreeMap::new(),
            startup: BTreeMap::new(),
            recent_closes: Vec::new(),
        }
    }

    /// What the connection tracker's table held when the agent started. It is evidence about
    /// connections that were open then, so it is put on rows of the first scan and nowhere else.
    pub fn startup_translations(&mut self, flows: Vec<(SockAddr, SockAddr, SockAddr)>) {
        // Two flows with one pair of addresses and two backends are in different zones of the
        // tracker, and nothing here says which zone a socket is in. Neither is used.
        let mut ambiguous = BTreeSet::new();
        self.startup.clear();
        for (local, peer, backend) in flows {
            if self.startup.insert((local, peer), backend).is_some_and(|other| other != backend) {
                ambiguous.insert((local, peer));
            }
        }
        self.startup.retain(|key, _| !ambiguous.contains(key));
    }

    pub fn open_connections(&self) -> usize {
        self.open.len()
    }

    /// Open connections pushed out of the table because it was full.
    pub fn forgotten_connections(&self) -> u64 {
        self.forgotten
    }

    fn forget(&mut self, sock: u64) -> Option<OpenConn> {
        let conn = self.open.remove(&sock)?;
        self.open_order.remove(&conn.occurrence);
        if self.open_by_addresses.get(&(conn.netns, conn.local, conn.peer)) == Some(&sock) {
            self.open_by_addresses.remove(&(conn.netns, conn.local, conn.peer));
        }
        Some(conn)
    }

    pub fn knows_process(&self, key: &ProcessKey) -> bool {
        self.known.contains_key(&key.id(self.producer))
    }

    /// A process read between two scans, because an event named it and no scan had it yet.
    /// Many programs start, connect and exit inside one scan interval, and this is the only
    /// look at them there is. The sighting carries no scan's number, and its time is its own.
    pub fn see_process(&mut self, state: ProcessState, at: Clock) -> Option<Record> {
        let id = state.key.id(self.producer);
        if self.known.contains_key(&id) {
            return None;
        }
        let object = Object::Process(state);
        // No scan has had it. Until one does, it is known from this reading and no scan's number.
        self.known.insert(id, Known { object: object.clone(), last_seen_scan: 0, between_at: Some(at.boot_ns) });
        Some(self.record(at, Body::Seen(Seen { scan: 0, restated: false, object })))
    }

    /// One kernel event. `at` is the event's own time, not the time it was read.
    pub fn conn(&mut self, event: KernelConn, at: Clock) -> Vec<Record> {
        let body = |occurrence, kind, process: Option<ProcessKey>, e: &KernelConn| {
            Body::Conn(ConnEvent { occurrence, event: kind, process, netns: e.netns, local: e.local, peer: e.peer, requested: e.requested, translation: e.backend.map(|backend| Translation { backend, source: TranslationSource::Live }), vanished: None })
        };
        let fresh = |ledger: &mut Ledger| {
            ledger.next_occurrence += 1;
            ledger.next_occurrence
        };
        match event.kind {
            Kind::Opened | Kind::Accepted => {
                // The kernel uses a socket's address again once the socket is freed. An open on
                // a known address means the close of the last one there was missed. The same goes
                // for the addresses of the connection: they cannot be two live connections.
                self.forget(event.sock);
                if let Some(stale) = self.open_by_addresses.get(&(event.netns, event.local, event.peer)).copied() {
                    self.forget(stale);
                }
                if self.open.len() >= self.max_open
                    && let Some(oldest) = self.open_order.values().next().copied()
                    && let Some(conn) = self.forget(oldest)
                {
                    self.forgotten += 1;
                    self.forgotten_pending.insert((conn.netns, conn.local, conn.peer));
                }
                let occurrence = fresh(self);
                let (kind, end) = if event.kind == Kind::Opened { (ConnEventKind::Opened, End::Client) } else { (ConnEventKind::Accepted, End::Server) };
                self.open_by_addresses.insert((event.netns, event.local, event.peer), event.sock);
                self.open_order.insert(occurrence, event.sock);
                self.open.insert(event.sock, OpenConn { occurrence, netns: event.netns, local: event.local, peer: event.peer, end, process: event.process.clone(), opened_boot_ns: at.boot_ns, translation: event.backend.map(|backend| Translation { backend, source: TranslationSource::Live }), first_scan: self.scan, last_seen_scan: self.scan, inode: None });
                vec![self.record(at, body(occurrence, kind, event.process.clone(), &event))]
            }
            Kind::Closed => {
                // A close of a socket the agent never saw open still names a connection, by
                // its addresses. The reader ties it to the row a scan found, if one did.
                let addresses = (event.netns, event.local, event.peer);
                let occurrence = match self.forget(event.sock) {
                    // The open the agent has for this socket address is of other addresses: the
                    // kernel gave the address to a new socket whose open was missed. This close
                    // is the new socket's. The old connection ended some time before, unseen.
                    Some(conn) if (conn.netns, conn.local, conn.peer) != addresses => fresh(self),
                    Some(conn) => conn.occurrence,
                    // A close that was waiting to be read while a scan found the connection gone.
                    None => match self.recent_vanished.remove(&addresses) {
                        Some(occurrence) => occurrence,
                        None => fresh(self),
                    },
                };
                if self.recent_closes.len() < MAX_RECENT_CLOSES {
                    self.recent_closes.push((addresses, at.boot_ns));
                } else {
                    self.closes_overflowed = true;
                }
                vec![self.record(at, body(occurrence, ConnEventKind::Closed, None, &event))]
            }
            Kind::Failed => {
                self.forget(event.sock);
                let occurrence = fresh(self);
                vec![self.record(at, body(occurrence, ConnEventKind::Failed, event.process.clone(), &event))]
            }
        }
    }

    fn record(&mut self, at: Clock, body: Body) -> Record {
        let record = Record { v: V2, producer: self.producer, epoch: self.epoch, seq: self.seq, boot_id: self.boot_id.clone(), boot_ns: at.boot_ns, wall_ns: at.wall_ns, body };
        self.seq += 1;
        record
    }

    /// What the agent says about itself, first in an epoch.
    pub fn producer(&mut self, at: Clock, info: ProducerInfo) -> Record {
        self.record(at, Body::Producer(info))
    }

    /// The records of one scan: what differs from the scan before, then the scan's own record.
    pub fn scan(&mut self, snapshot: &Snapshot, stores: &StoreScan, units: &(Vec<SocketUnitState>, ScopeResult), at: Clock) -> Vec<Record> {
        self.scan += 1;
        let (scan, first_seq) = (self.scan, self.seq);
        let mut scopes: Vec<ScopeResult> = snapshot.scopes.iter().chain(&stores.scopes).chain(std::iter::once(&units.1)).cloned().collect();

        let mut found: Vec<Object> = snapshot.processes.iter().cloned().map(Object::Process).collect();
        found.extend(stores.containers.iter().cloned().map(Object::Container));
        found.extend(stores.pods.iter().cloned().map(Object::Pod));
        // An inode number can be used again between two scans. A socket bound to another
        // address under a known number is another socket, and the known one is gone.
        let mut replaced: Vec<Id128> = Vec::new();
        for l in &snapshot.listeners {
            let first_scan = match self.listener_first.get(&(l.netns, l.inode)).copied() {
                Some(first) => {
                    let id = ListenerKey { boot_id: self.boot_id.clone(), netns: l.netns, inode: l.inode, first_scan: first }.id(self.producer, self.epoch);
                    match self.known.get(&id).map(|k| &k.object) {
                        Some(Object::Listener(was)) if was.bind != l.bind => {
                            replaced.push(id);
                            scan
                        }
                        _ => first,
                    }
                }
                None => scan,
            };
            self.listener_first.insert((l.netns, l.inode), first_scan);
            found.push(Object::Listener(ListenerState {
                key: ListenerKey { boot_id: self.boot_id.clone(), netns: l.netns, inode: l.inode, first_scan },
                bind: l.bind,
                v6only: l.v6only,
                addresses: l.addresses.clone(),
                holders: l.holders.clone(),
                holders_complete: l.holders_complete,
            }));
        }
        found.extend(units.0.iter().cloned().map(Object::SocketUnit));

        // Connected sockets. One the agent saw open is known already, and this scan is only
        // one more sighting of it. One it did not is a row: open since some time before.
        // A listening socket that could have accepted on this local address: bound to it, or to
        // every address of its family. One bound to every IPv6 address takes IPv4 too unless
        // it is known not to.
        let listens = |netns: u64, local: &SockAddr| {
            snapshot.listeners.iter().any(|l| {
                let covers = match (l.bind.ip, local.ip) {
                    (bind, ip) if bind == ip => true,
                    (std::net::IpAddr::V4(bind), std::net::IpAddr::V4(_)) => bind.is_unspecified(),
                    (std::net::IpAddr::V6(bind), std::net::IpAddr::V6(_)) => bind.is_unspecified(),
                    (std::net::IpAddr::V6(bind), std::net::IpAddr::V4(_)) => bind.is_unspecified() && l.v6only != Some(true),
                    _ => false,
                };
                l.netns == netns && l.bind.port == local.port && covers
            })
        };
        let mut connected: BTreeSet<Addresses> = BTreeSet::new();
        // Closes reported after a namespace's table was read are of sockets the table still had.
        let read_at = |netns: u64| snapshot.table_read_at.get(&netns).copied().unwrap_or(snapshot.started_boot_ns);
        let closed_since_read: BTreeSet<Addresses> = self.recent_closes.iter().filter(|(addresses, at)| *at >= read_at(addresses.0)).map(|(addresses, _)| *addresses).collect();
        self.recent_closes.clear();
        // With more closes than were remembered, which of the table's sockets have closed
        // since is not known. No new row is made from this scan, and the next one sees clearly.
        let no_new_rows = std::mem::take(&mut self.closes_overflowed);
        self.recent_vanished.clear();
        for e in &snapshot.established {
            let addresses = (e.netns, e.local, e.peer);
            connected.insert(addresses);
            // In the table when it was read, and reported closed since.
            if closed_since_read.contains(&addresses) && !self.open_by_addresses.contains_key(&addresses) {
                continue;
            }
            if let Some(conn) = self.open_by_addresses.get(&addresses).and_then(|sock| self.open.get_mut(sock)) {
                conn.last_seen_scan = scan;
                conn.inode = Some(e.inode);
                continue;
            }
            // The same addresses under another socket: the one that was found before has been
            // replaced, and this is a new row.
            if self.row_inode.get(&addresses).is_some_and(|old| *old != 0 && e.inode != 0 && *old != e.inode) {
                self.row_first.remove(&addresses);
            }
            if no_new_rows && !self.row_first.contains_key(&addresses) {
                continue;
            }
            let first_scan = *self.row_first.entry(addresses).or_insert(scan);
            self.row_inode.insert(addresses, e.inode);
            found.push(Object::Conn(ScannedConnState {
                key: ScannedConnKey { first_scan, netns: e.netns, local: e.local, remote: e.peer },
                occurrence: None,
                tcp_state: e.state.to_string(),
                // The end whose port this host listens on is the server's. Of the other,
                // nothing here says which way it went.
                end: if listens(e.netns, &e.local) { End::Server } else { End::Unknown },
                process: e.holders.first().cloned(),
                translation: self.startup.get(&(e.local, e.peer)).filter(|_| first_scan == 1).map(|backend| Translation { backend: *backend, source: TranslationSource::StartupDump }),
                opened: None,
            }));
        }

        let mut out = Vec::new();
        let mut present: BTreeSet<Id128> = BTreeSet::new();
        for object in found {
            let id = object.id(self.producer, self.epoch);
            present.insert(id);
            match self.known.get_mut(&id) {
                Some(known) if known.object == object => (known.last_seen_scan, known.between_at) = (scan, None),
                _ => {
                    self.known.insert(id, Known { object: object.clone(), last_seen_scan: scan, between_at: None });
                    out.push(self.record(at, Body::Seen(Seen { scan, restated: false, object })));
                }
            }
        }

        // A store that is no longer on the host has no descriptions. That is a complete look at nothing.
        let missing: BTreeSet<Scope> = self.known.iter().filter(|(id, _)| !present.contains(id)).map(|(_, k)| k.object.scope()).filter(|scope| !scopes.iter().any(|s| &s.scope == scope)).collect();
        for scope in missing {
            if matches!(&scope, Scope::Containers { store } if stores.absent.contains(store)) {
                scopes.push(ScopeResult { scope, complete: true, reason: None });
            }
        }

        // What is gone, and the scope that says so. For most things that is the scope they are
        // found in. A socket whose namespace can no longer be read, because no process is left
        // in it, is gone when no process anywhere holds it: a process in another namespace can.
        let complete = |scope: &Scope| scopes.iter().any(|s| &s.scope == scope && s.complete);
        let files_read = complete(&Scope::OpenFiles);
        let mut gone: Vec<(Id128, Scope)> = Vec::new();
        for (id, known) in self.known.iter().filter(|(id, _)| !present.contains(id) || replaced.contains(id)) {
            // Read between scans, after this scan had begun listing: the scan may have listed
            // before the thing was there.
            if known.between_at.is_some_and(|at| at >= snapshot.started_boot_ns) {
                continue;
            }
            let own = known.object.scope();
            let unreadable_namespace = matches!(own, Scope::Sockets { .. }) && !scopes.iter().any(|s| s.scope == own);
            match &known.object {
                _ if complete(&own) => gone.push((*id, own)),
                Object::Listener(l) if unreadable_namespace && files_read && !snapshot.held_sockets.contains(&l.key.inode) => gone.push((*id, Scope::OpenFiles)),
                // The same for a connection that was found open: a pod that is replaced takes
                // its namespace with it, and no close was ever seen for what it had open.
                Object::Conn(c) if unreadable_namespace && files_read && self.row_inode.get(&(c.key.netns, c.key.local, c.key.remote)).is_none_or(|inode| !snapshot.held_sockets.contains(inode)) => gone.push((*id, Scope::OpenFiles)),
                _ => {}
            }
        }
        for (id, scope) in gone {
            let Some(known) = self.known.remove(&id) else { continue };
            if let Object::Listener(l) = &known.object
                && !replaced.contains(&id)
            {
                self.listener_first.remove(&(l.key.netns, l.key.inode));
            }
            if let Object::Conn(c) = &known.object {
                self.row_first.remove(&(c.key.netns, c.key.local, c.key.remote));
                self.row_inode.remove(&(c.key.netns, c.key.local, c.key.remote));
            }
            out.push(self.record(at, Body::Unseen(Unseen { scan, object: known.object.kind(), scope, id, last_seen_scan: known.last_seen_scan })));
        }

        // An open connection this scan does not have, in a namespace it read whole, ended
        // without a close being seen. Not one that opened after the scan began: the scan
        // may have read the table before it was there.
        // And one in a namespace that can no longer be read, once every process's open files
        // were read and none holds its socket.
        let files_read = scopes.iter().any(|s| s.scope == Scope::OpenFiles && s.complete);
        let vanished: Vec<u64> = self
            .open
            .iter()
            .filter(|(_, c)| c.opened_boot_ns < snapshot.started_boot_ns && !connected.contains(&(c.netns, c.local, c.peer)))
            .filter(|(_, c)| match scopes.iter().find(|s| s.scope == Scope::Sockets { netns: c.netns }) {
                Some(verdict) => verdict.complete,
                None => files_read && c.inode.is_some_and(|inode| !snapshot.held_sockets.contains(&inode)),
            })
            .map(|(sock, _)| *sock)
            .collect();
        // A connection the table forgot has been looked for once a scan read its namespace:
        // it is a row now, or it is gone.
        self.forgotten_pending.retain(|(netns, _, _)| !scopes.iter().any(|s| s.scope == Scope::Sockets { netns: *netns } && s.complete));
        for sock in vanished {
            let Some(c) = self.forget(sock) else { continue };
            self.recent_vanished.insert((c.netns, c.local, c.peer), c.occurrence);
            out.push(self.record(at, Body::Conn(ConnEvent { occurrence: c.occurrence, event: ConnEventKind::Vanished, process: None, netns: c.netns, local: c.local, peer: c.peer, requested: None, translation: None, vanished: Some(Vanished { last_seen_scan: c.last_seen_scan, scan }) })));
        }

        if scopes.iter().all(|s| s.complete) {
            self.last_complete_scan = Some(scan);
        }
        out.push(self.record(at, Body::Scan(Scan { id: scan, first_seq, started_boot_ns: snapshot.started_boot_ns, ended_boot_ns: snapshot.ended_boot_ns, scopes })));
        out
    }

    /// Everything in the agent's picture, restated, cut at the last scan. Each row names the
    /// last scan that actually had the object: for one whose scope the last scan could not
    /// read, that is an earlier scan, and the row does not claim the object was seen since.
    /// Above `max_objects` it stops and says it was cut short, and then it proves nothing
    /// about what it left out.
    pub fn checkpoint(&mut self, at: Clock, max_objects: usize) -> Vec<Record> {
        self.checkpoint += 1;
        let (id, scan) = (self.checkpoint, self.scan);
        let mut out = vec![self.record(at, Body::CheckpointBegin(CheckpointBegin { id, scan }))];
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        // A connection pushed out of a full table is one the agent no longer knows about. The
        // next scan finds it again as a row. Until one has, this inventory may lack it.
        let truncated = self.known.len() + self.open.len() > max_objects || !self.forgotten_pending.is_empty();
        let mut objects: Vec<(u64, Object)> = self.known.values().map(|k| (k.last_seen_scan, k.object.clone())).collect();
        // Open connections, each with the identity its events carry.
        let mut open: Vec<&OpenConn> = self.open.values().collect();
        open.sort_by_key(|c| c.occurrence);
        objects.extend(open.into_iter().map(|c| {
            let row = ScannedConnState { key: ScannedConnKey { first_scan: c.first_scan, netns: c.netns, local: c.local, remote: c.peer }, occurrence: Some(c.occurrence), tcp_state: "established".to_string(), end: c.end, process: c.process.clone(), translation: None, opened: Some(Opened { boot_ns: c.opened_boot_ns, translation: c.translation }) };
            (c.last_seen_scan, Object::Conn(row))
        }));
        objects.truncate(max_objects);
        for (last_seen_scan, object) in objects {
            *counts.entry(kind_name(object.kind()).to_string()).or_default() += 1;
            out.push(self.record(at, Body::Seen(Seen { scan: last_seen_scan, restated: true, object })));
        }
        out.push(self.record(at, Body::CheckpointEnd(CheckpointEnd { id, counts, truncated })));
        out
    }

    pub fn heartbeat(&mut self, at: Clock) -> Record {
        let last_complete_scan = self.last_complete_scan;
        self.record(at, Body::Heartbeat(Heartbeat { last_complete_scan }))
    }

    pub fn coverage(&mut self, at: Clock, capabilities: Vec<Capability>) -> Record {
        self.record(at, Body::Coverage(Coverage { capabilities }))
    }

    /// Records the agent could not write, by their sequence numbers.
    pub fn gap(&mut self, at: Clock, from_seq: u64, to_seq: u64) -> Record {
        self.record(at, Body::Gap(Gap { from_seq, to_seq, kinds: BTreeMap::new() }))
    }

    /// The agent is stopping in good order. Nothing follows in this epoch.
    pub fn stopped(&mut self, at: Clock) -> Record {
        self.record(at, Body::Stopped)
    }

    /// The sequence number the next record will have.
    pub fn next_seq(&self) -> u64 {
        self.seq
    }

    /// How many objects the agent's picture holds.
    pub fn known(&self) -> usize {
        self.known.len()
    }
}

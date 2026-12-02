//! Connections: which were there, who served each, and which two records are one connection.
//!
//! A connection is known by its ends. An end is one socket on a watched host, however many
//! records speak of it: the event that opened it, the scans and checkpoints that found it
//! open, the event or the scan that found it gone. The kernel's identity for the socket ties
//! those together. Who served a connection is decided in this order: the process an accept
//! event named, then a listening socket that was certainly there with nothing else that could
//! have been, and otherwise nothing decides and the candidates are given.
//!
//! All of that is settled from everything known at K. Only then is the window before V
//! applied, so the width of the window cannot change which two ends are one connection.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::SockAddr;
use infr_model::v2::{Body, ConnEventKind, End, Id128, ListenerState, Object, ObjectKind, ProcessKey, Scope, Translation, TranslationSource};

use crate::ingest::{Checkpoint, Epoch, Streams};
use crate::objects::{Timeline, Timelines};
use crate::{Class, Edge, Party, Presence, Rules, ServerBasis, WorkloadKey, WorkloadKind, World};

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Client,
    Server,
    Unknown,
}

struct ConnEnd<'a> {
    producer: Id128,
    /// The kernel's numbers for a socket and for a namespace mean something within one boot.
    boot_id: &'a str,
    netns: u64,
    local: SockAddr,
    peer: SockAddr,
    occurrence: Option<u64>,
    role: Role,
    /// The process an event named as opening or accepting it, or, for an end only a scan
    /// found, the first process a scan found holding it.
    process: Option<&'a ProcessKey>,
    /// For an end an event reported: the first process a scan found holding it. That is not
    /// who opened or accepted it, since a socket can be handed on.
    found_holder: Option<&'a ProcessKey>,
    translation: Option<Translation>,
    /// When it opened, if an event said so. Otherwise when a scan first found it.
    start: u64,
    start_exact: bool,
    /// The last moment it is known to have been open.
    certain_until: u64,
    /// The last moment it may have been open.
    end: u64,
    /// Something reported its ending. Otherwise `end` is only as far as the evidence goes.
    ended: bool,
    /// The run whose evidence set `end`.
    epoch: usize,
    /// The attempt failed. It was never a connection.
    failed: bool,
}

/// One connection as its agent run named it: producer, epoch, and the run's own number for it.
type Occurrence = (Id128, Id128, u64);
/// One pair of addresses in one namespace of one boot.
type Addresses<'a> = (Id128, &'a str, u64, SockAddr, SockAddr);

impl<'a> ConnEnd<'a> {
    fn addresses(&self) -> Addresses<'a> {
        (self.producer, self.boot_id, self.netns, self.local, self.peer)
    }

    /// Where the client end was really going: the backend, when the kernel was seen to rewrite
    /// the destination.
    fn dest(&self) -> SockAddr {
        self.translation.map_or(self.peer, |t| t.backend)
    }
}

/// An ending reported for a socket no event had opened in sight.
struct Ending<'a> {
    key: Occurrence,
    boot_id: &'a str,
    netns: u64,
    local: SockAddr,
    peer: SockAddr,
    certain_until: u64,
    end: u64,
    /// A close the kernel reported, which proves there was a connection. A scan that no longer
    /// finds something proves less.
    closed: bool,
    epoch: usize,
}

fn ends<'a>(streams: &Streams<'a>, timelines: &'a Timelines<'a>) -> Vec<ConnEnd<'a>> {
    let mut out: Vec<ConnEnd<'a>> = Vec::new();
    let mut by_occurrence: BTreeMap<Occurrence, usize> = BTreeMap::new();
    let mut unmatched: Vec<Ending<'a>> = Vec::new();

    for (index, epoch) in streams.epochs.iter().enumerate() {
        // Opened by an event in this run and not ended yet, with the sequence number of the open.
        let mut open: BTreeMap<usize, u64> = BTreeMap::new();
        // The last end an event opened on each pair of addresses, open or not.
        let mut open_on: BTreeMap<(u64, SockAddr, SockAddr), usize> = BTreeMap::new();
        let mut checkpoints = epoch.checkpoints.iter().filter(|c| c.whole).peekable();
        for record in &epoch.records {
            while let Some(c) = checkpoints.peek()
                && c.end_seq < record.seq
            {
                end_unrestated(epoch, c, &mut open, &mut out);
                checkpoints.next();
            }
            let Body::Conn(event) = &record.body else { continue };
            let t = epoch.time_of(record);
            let key = (epoch.producer, epoch.id, event.occurrence);
            match event.event {
                ConnEventKind::Opened | ConnEventKind::Accepted => {
                    if by_occurrence.contains_key(&key) {
                        continue;
                    }
                    let role = if event.event == ConnEventKind::Opened { Role::Client } else { Role::Server };
                    // What the dump taken at start says belongs to connections that were
                    // already open then, and this one opened in sight.
                    let translation = event.translation.filter(|t| t.source == TranslationSource::Live);
                    // The same addresses in one namespace cannot be two live connections. One
                    // still thought open on them had ended, whether or not its close was
                    // reported, and no scan from here on speaks for it.
                    let reused = open_on.insert((event.netns, event.local, event.peer), out.len());
                    if let Some(i) = reused
                        && let Some(seq) = open.remove(&i)
                    {
                        let e = &mut out[i];
                        if let Some(confirmed) = epoch.confirmed_open(&Scope::Sockets { netns: e.netns }, e.start, seq, record.seq) {
                            e.certain_until = e.certain_until.max(confirmed);
                        }
                        (e.end, e.ended) = (t, true);
                    }
                    by_occurrence.insert(key, out.len());
                    open.insert(out.len(), record.seq);
                    out.push(ConnEnd { producer: epoch.producer, boot_id: epoch.boot_id, netns: event.netns, local: event.local, peer: event.peer, occurrence: Some(event.occurrence), role, process: event.process.as_ref(), found_holder: None, translation, start: t, start_exact: true, certain_until: t, end: epoch.t_last, ended: false, epoch: index, failed: false });
                }
                ConnEventKind::Closed | ConnEventKind::Vanished => {
                    // A close is the moment. A scan that no longer finds the connection bounds
                    // it: open when the last scan that had it looked, gone by the end of this one.
                    let (certain_until, end) = match (event.event, event.vanished) {
                        (ConnEventKind::Vanished, Some(v)) => {
                            // Believed only once the record of the scan that missed it has
                            // arrived and says it covered the namespace.
                            let Some(missed) = epoch.scans.get(&v.scan).filter(|s| s.complete_for(&Scope::Sockets { netns: event.netns }) || s.complete_for(&Scope::OpenFiles)) else { continue };
                            (epoch.scans.get(&v.last_seen_scan).map_or(0, |s| s.start), missed.end)
                        }
                        (ConnEventKind::Vanished, None) => continue,
                        _ => (t, t),
                    };
                    match by_occurrence.get(&key) {
                        Some(&i) => {
                            open.remove(&i);
                            let e = &mut out[i];
                            e.end = end.max(e.start);
                            e.certain_until = e.certain_until.max(certain_until).min(e.end);
                            (e.ended, e.epoch) = (true, index);
                        }
                        None => unmatched.push(Ending { key, boot_id: epoch.boot_id, netns: event.netns, local: event.local, peer: event.peer, certain_until, end, closed: event.event == ConnEventKind::Closed, epoch: index }),
                    }
                }
                ConnEventKind::Failed => {
                    if let Some(&i) = by_occurrence.get(&key) {
                        open.remove(&i);
                        out[i].failed = true;
                    }
                }
            }
        }
        for c in checkpoints {
            end_unrestated(epoch, c, &mut open, &mut out);
        }
        // Still open when the run's records end. Each scan that covered its namespace after it
        // opened, and did not report it gone, found it open.
        for (i, seq) in open {
            let e = &mut out[i];
            if let Some(t) = epoch.confirmed_open(&Scope::Sockets { netns: e.netns }, e.start, seq, u64::MAX) {
                e.certain_until = e.certain_until.max(t);
            }
        }
    }

    let mut by_addresses: BTreeMap<Addresses<'a>, Vec<usize>> = BTreeMap::new();
    for (i, e) in out.iter().enumerate() {
        by_addresses.entry(e.addresses()).or_default().push(i);
    }

    // What scans and checkpoints found open, in the order it was found: by run, then by time,
    // then by addresses. Never by identifier: a row is matched against the connections the rows
    // before it made, and an identifier is a hash of names, not a time.
    let mut found: Vec<(&Timeline<'a>, &crate::objects::Segment<'a>)> = timelines.values().filter(|t| t.kind == ObjectKind::Conn).flat_map(|t| t.segments.iter().map(move |s| (t, s))).collect();
    found.sort_by_cached_key(|(t, s)| {
        let key = match s.latest() {
            Some(Object::Conn(c)) => Some((c.key.netns, c.key.local, c.key.remote, c.key.first_scan, c.occurrence)),
            _ => None,
        };
        (s.epoch, s.first_seen(), t.producer, key)
    });
    for (timeline, segment) in found {
        {
            // Which end it is and where it was going are facts about the socket, true whenever
            // they were learned. Who holds it is not: the first holder a scan found is kept.
            let Some(Object::Conn(state)) = segment.latest() else { continue };
            let holder = segment.in_order().find_map(|o| if let Object::Conn(c) = o { c.process.as_ref() } else { None });
            // What the dump taken at start says belongs to what the first scan found.
            let translation = state.translation.filter(|t| t.source == TranslationSource::Live || state.key.first_scan == 1);
            let epoch = &streams.epochs[segment.epoch];
            let (first_seen, certain_until, end) = (segment.first_seen(), segment.certain_until(), segment.maybe_until() - 1);
            let addresses = (timeline.producer, epoch.boot_id, state.key.netns, state.key.local, state.key.remote);
            let key = state.occurrence.map(|o| (timeline.producer, epoch.id, o));
            // The run of this producer that came before the one this row is from.
            let previous_run = streams.epochs[..segment.epoch].iter().rposition(|e| e.producer == timeline.producer);
            // The socket an event reported: by the kernel's identity for it. Where the scan
            // could not read one: found on the same addresses while that connection was open,
            // and the same addresses in one namespace cannot be two live connections.
            // The connection an event reported, by the identity its run gave it. Failing that,
            // by its addresses, which in one namespace cannot be two live connections:
            //  - found while that connection was open
            //  - found established before the accept that names it: a connection waits in the
            //    listening socket's queue, fully made, until the program takes it
            //  - found by the first scan of the next run, still open when the last run's
            //    records stopped. Whether it is the same socket nobody saw. It is taken to be.
            let by_identity = key.and_then(|key| by_occurrence.get(&key).copied());
            let same = by_identity.or_else(|| {
                by_addresses.get(&addresses).into_iter().flatten().copied().find(|i| {
                    let e = &out[*i];
                    // Two identities of one run are two connections, whatever their addresses.
                    if state.occurrence.is_some() && e.occurrence.is_some() && e.occurrence != state.occurrence && e.epoch == segment.epoch {
                        return false;
                    }
                    let while_open = e.start_exact && e.start <= first_seen && first_seen <= e.end;
                    let before_its_accept = e.start_exact && e.role == Role::Server && first_seen <= e.start && e.start <= end;
                    let across_restart = !e.ended && previous_run == Some(e.epoch) && state.key.first_scan == 1;
                    while_open || before_its_accept || across_restart
                })
            });
            match same {
                Some(i) => {
                    let e = &mut out[i];
                    if first_seen < e.start && e.start_exact {
                        // Found before its accept: it was a connection from when it was found.
                        e.certain_until = e.certain_until.max(e.start);
                    }
                    if !e.ended && segment.epoch >= e.epoch {
                        e.end = match (e.start_exact, segment.epoch == e.epoch) {
                            // The scans of the run that saw it open bound it tighter than the run's last record.
                            (true, true) => e.end.min(end),
                            // A later run found it still open.
                            (true, false) => end,
                            (false, _) => e.end.max(end),
                        };
                        e.epoch = segment.epoch;
                    }
                    e.certain_until = e.certain_until.max(certain_until).min(e.end);
                    if e.start_exact {
                        e.found_holder = e.found_holder.or(holder);
                        if e.translation.is_none() {
                            e.translation = translation.filter(|t| t.source == TranslationSource::Live);
                        }
                    } else {
                        // The same socket found by two runs: one end, from its first finding.
                        if first_seen < e.start {
                            e.start = first_seen;
                            e.process = holder.or(e.process);
                        }
                        e.process = e.process.or(holder);
                        e.translation = e.translation.or(translation);
                        if e.role == Role::Unknown {
                            e.role = match state.end {
                                End::Client => Role::Client,
                                End::Server => Role::Server,
                                End::Unknown => Role::Unknown,
                            };
                        }
                    }
                }
                None => {
                    let role = match state.end {
                        End::Client => Role::Client,
                        End::Server => Role::Server,
                        End::Unknown => Role::Unknown,
                    };
                    if let Some(key) = key {
                        by_occurrence.insert(key, out.len());
                    }
                    by_addresses.entry(addresses).or_default().push(out.len());
                    // A checkpoint's row for a connection its agent saw open says what the event
                    // said: when, who opened or accepted it, and where it really went. Without
                    // the event in reach, the row stands for it.
                    let opened = segment.in_order().find_map(|o| if let Object::Conn(c) = o { c.opened.clone() } else { None });
                    match opened {
                        Some(opened) => {
                            let start = epoch.t(opened.boot_ns);
                            let translation = opened.translation.filter(|t| t.source == TranslationSource::Live);
                            // As for a connection its event opened: the first whole checkpoint after it
                            // that does not restate it is the agent saying it had ended.
                            let (netns, occurrence) = (state.key.netns, state.occurrence);
                            let restates = |c: &&crate::ingest::Checkpoint| occurrence.is_some_and(|o| c.occurrences.contains(&(netns, o))) || c.conn_addresses.contains(&(netns, state.key.local, state.key.remote));
                            let whole: Vec<&crate::ingest::Checkpoint> = epoch.checkpoints.iter().filter(|c| c.whole).collect();
                            let omitted = whole.iter().rposition(restates).and_then(|last| whole.get(last + 1)).and_then(|c| epoch.scans.get(&c.scan).map(|cut| (c, cut)));
                            let (end, ended) = match omitted {
                                Some((_, cut)) => (end.min(cut.end), true),
                                None => (end, false),
                            };
                            out.push(ConnEnd { producer: timeline.producer, boot_id: epoch.boot_id, netns, local: state.key.local, peer: state.key.remote, occurrence, role, process: holder, found_holder: holder, translation, start, start_exact: true, certain_until: certain_until.max(start).min(end), end, ended, epoch: segment.epoch, failed: false });
                        }
                        None => out.push(ConnEnd { producer: timeline.producer, boot_id: epoch.boot_id, netns: state.key.netns, local: state.key.local, peer: state.key.remote, occurrence: state.occurrence, role, process: holder, found_holder: None, translation, start: first_seen, start_exact: false, certain_until, end, ended: false, epoch: segment.epoch, failed: false }),
                    }
                }
            }
        }
    }

    // Endings of sockets no event had opened in sight: a scan found them, or nothing did.
    for ending in unmatched {
        let (producer, boot_id, netns) = (ending.key.0, ending.boot_id, ending.netns);
        // An ending under an identity nothing opened: the agent had forgotten the connection,
        // or never saw it open, or a later run is reporting it. Its addresses say which it was:
        // the connection on them that had begun and was not known to have ended.
        let found = by_occurrence.get(&ending.key).copied().or_else(|| {
            let same_addresses = by_addresses.get(&(producer, boot_id, netns, ending.local, ending.peer));
            same_addresses.into_iter().flatten().copied().filter(|i| !out[*i].ended && out[*i].start <= ending.end).max_by_key(|i| out[*i].start)
        });
        match found {
            Some(i) => {
                let e = &mut out[i];
                // Until now its end was only as far as some run's records reached. An ending
                // that was reported is the real one, and a close also proves it was open until then.
                e.end = if e.ended { e.end.min(ending.end) } else { ending.end }.max(e.start);
                e.certain_until = e.certain_until.max(ending.certain_until).min(e.end);
                e.ended = true;
            }
            // A close proves there was a connection, though not whose it was or which way it went.
            None if ending.closed => {
                by_addresses.entry((producer, boot_id, netns, ending.local, ending.peer)).or_default().push(out.len());
                out.push(ConnEnd { producer, boot_id, netns, local: ending.local, peer: ending.peer, occurrence: Some(ending.key.2), role: Role::Unknown, process: None, found_holder: None, translation: None, start: ending.end, start_exact: false, certain_until: ending.end, end: ending.end, ended: true, epoch: ending.epoch, failed: false });
            }
            None => {}
        }
    }

    // The same four addresses in one namespace cannot be two live connections. When they are
    // used again, the earlier connection had ended, whether or not its close was reported.
    for indexes in by_addresses.values_mut() {
        indexes.retain(|i| !out[*i].failed);
        indexes.sort_by_key(|i| (out[*i].start, !out[*i].start_exact, *i));
        for pair in indexes.windows(2) {
            let next = out[pair[1]].start;
            let e = &mut out[pair[0]];
            if e.end >= next {
                e.end = next;
                e.certain_until = e.certain_until.min(next);
            }
        }
    }
    out.retain(|e| !e.failed);
    out
}

/// A whole checkpoint restates every open connection the agent knows, by the kernel's identity
/// for its socket or, where that could not be read, by its addresses. One that opened before
/// the checkpoint's scan and is not restated either way had ended by then: the agent drops a
/// connection from its picture only when it saw it close or a scan found it gone.
fn end_unrestated(epoch: &Epoch, checkpoint: &Checkpoint, open: &mut BTreeMap<usize, u64>, out: &mut [ConnEnd]) {
    let Some(cut) = epoch.scans.get(&checkpoint.scan) else { return };
    let gone: Vec<usize> = open
        .iter()
        .filter(|(i, seq)| {
            let e = &out[**i];
            let restated = e.occurrence.is_some_and(|o| checkpoint.occurrences.contains(&(e.netns, o))) || checkpoint.conn_addresses.contains(&(e.netns, e.local, e.peer));
            **seq < checkpoint.begin_seq && e.start < cut.start && !restated
        })
        .map(|(i, _)| *i)
        .collect();
    for i in gone {
        let Some(seq) = open.remove(&i) else { continue };
        let e = &mut out[i];
        // Scans before the checkpoint's own speak for it. That one is the scan that did not have it.
        if let Some(t) = epoch.confirmed_open(&Scope::Sockets { netns: e.netns }, e.start, seq, checkpoint.begin_seq.min(cut.seq)) {
            e.certain_until = e.certain_until.max(t);
        }
        e.end = cut.end.max(e.certain_until);
        e.ended = true;
    }
}

fn is_loopback(addr: &SockAddr) -> bool {
    addr.ip.is_loopback()
}

/// An address that means something on one link only. Which link is not in an address as
/// stored, so it is believed no further than the host that used it.
fn is_link_local(addr: &SockAddr) -> bool {
    match addr.ip {
        std::net::IpAddr::V4(ip) => ip.is_link_local(),
        std::net::IpAddr::V6(ip) => ip.is_unicast_link_local(),
    }
}

/// How far apart two events on one host can be stamped in the wrong order.
const SAME_CLOCK_JITTER_NS: u64 = 10_000_000;

/// Which client end is the other end of which server end.
#[derive(Default)]
struct Pairs {
    /// Client to server, where each is the other's only possible partner.
    partner: BTreeMap<usize, usize>,
    paired_servers: BTreeSet<usize>,
    /// For a client with a possible partner that is not its alone: every server end that fits.
    rivals: BTreeMap<usize, Vec<usize>>,
}

fn pair(ends: &[ConnEnd], skew: u64) -> Pairs {
    let fits = |c: &ConnEnd, s: &ConnEnd| {
        let dest = c.dest();
        let same_host = c.producer == s.producer && c.boot_id == s.boot_id;
        if s.local != dest || s.peer != c.local {
            return false;
        }
        // A loopback address means something only inside its own network namespace.
        if is_loopback(&dest) && !(same_host && s.netns == c.netns) {
            return false;
        }
        if is_link_local(&dest) && !same_host {
            return false;
        }
        // Two clocks may disagree by the allowance. One clock does not disagree with itself.
        let slack = if same_host { 0 } else { skew };
        // They have to have been open at the same time.
        if c.start > s.end.saturating_add(slack) || s.start > c.end.saturating_add(slack) {
            return false;
        }
        match (c.start_exact, s.start_exact) {
            // On one host there is one clock, and a connection is established at its client
            // before its server can accept it. The two events are stamped a moment apart at
            // most the other way round. Between two hosts only the allowance is known.
            // How long after is the program's business: a connection can wait in the queue.
            (true, true) if same_host => s.start.saturating_add(SAME_CLOCK_JITTER_NS) >= c.start,
            (true, true) => c.start.abs_diff(s.start) <= skew,
            // An end a scan found was already open when it was found. Found before the other
            // end opened, it belongs to another connection.
            (true, false) => s.start.saturating_add(slack) >= c.start,
            (false, true) => c.start.saturating_add(slack) >= s.start,
            (false, false) => true,
        }
    };
    let mut servers: BTreeMap<(SockAddr, SockAddr), Vec<usize>> = BTreeMap::new();
    let mut clients: BTreeMap<(SockAddr, SockAddr), Vec<usize>> = BTreeMap::new();
    for (i, e) in ends.iter().enumerate() {
        match e.role {
            Role::Server => servers.entry((e.local, e.peer)).or_default().push(i),
            // An end whose direction nothing showed is the client of a server end that mirrors it.
            Role::Client | Role::Unknown => clients.entry((e.dest(), e.local)).or_default().push(i),
        }
    }
    let mut pairs = Pairs::default();
    for (addresses, indexes) in &clients {
        let Some(on_those) = servers.get(addresses) else { continue };
        for &c in indexes {
            let candidates: Vec<usize> = on_those.iter().copied().filter(|s| fits(&ends[c], &ends[*s])).collect();
            match candidates[..] {
                [] => {}
                [s] if indexes.iter().filter(|other| fits(&ends[**other], &ends[s])).count() == 1 => {
                    pairs.partner.insert(c, s);
                    pairs.paired_servers.insert(s);
                }
                _ => {
                    pairs.rivals.insert(c, candidates);
                }
            }
        }
    }
    pairs
}

/// The programs that are a host's own node agent.
fn is_node_agent(exe: &str) -> bool {
    matches!(exe.rsplit('/').next().unwrap_or(exe), "k3s" | "k3s-server" | "k3s-agent" | "kubelet" | "rke2" | "k0s")
}

/// The units a node agent runs as.
fn is_node_agent_unit(unit: &str) -> bool {
    matches!(unit, "k3s.service" | "k3s-agent.service" | "kubelet.service" | "rke2-server.service" | "rke2-agent.service" | "k0scontroller.service" | "k0sworker.service")
}

/// How far a listening socket is looked for.
#[derive(Clone, Copy)]
enum Reach<'a> {
    Anywhere,
    /// One producer in one boot. Two machines can share an enrolment, and not a boot.
    Host(Id128, &'a str),
    Namespace(Id128, &'a str, u64),
}

type Served = (Party, Option<String>, ServerBasis);

struct Lookup<'a> {
    timelines: &'a Timelines<'a>,
    world: &'a World<'a>,
    /// Listening sockets by each address any of them was ever seen to reach.
    listeners: BTreeMap<SockAddr, Vec<&'a Timeline<'a>>>,
    socket_units: BTreeMap<Id128, Vec<&'a Timeline<'a>>>,
    /// PID 1 of each producer in each boot.
    managers: BTreeMap<(Id128, &'a str), &'a ProcessKey>,
}

impl<'a> Lookup<'a> {
    fn new(timelines: &'a Timelines<'a>, world: &'a World<'a>) -> Lookup<'a> {
        let mut listeners: BTreeMap<SockAddr, Vec<&'a Timeline<'a>>> = BTreeMap::new();
        let mut socket_units: BTreeMap<Id128, Vec<&'a Timeline<'a>>> = BTreeMap::new();
        let mut managers = BTreeMap::new();
        for timeline in timelines.values() {
            match timeline.kind {
                ObjectKind::Listener => {
                    let reached: BTreeSet<SockAddr> = timeline.states().filter_map(|o| if let Object::Listener(l) = o { Some(&l.addresses) } else { None }).flatten().copied().collect();
                    for address in reached {
                        listeners.entry(address).or_default().push(timeline);
                    }
                }
                ObjectKind::SocketUnit => socket_units.entry(timeline.producer).or_default().push(timeline),
                ObjectKind::Process => {
                    if let Some(Object::Process(p)) = timeline.first_state()
                        && p.key.pid == 1
                    {
                        managers.insert((timeline.producer, p.key.boot_id.as_str()), &p.key);
                    }
                }
                _ => {}
            }
        }
        Lookup { timelines, world, listeners, socket_units, managers }
    }

    /// The workload of a process at `t`, with its container and whether it is the node agent.
    /// Where the process was seen in two places on either side of `t`, this is the earlier.
    fn party(&self, producer: Id128, process: Option<&ProcessKey>, t: u64) -> (Party, Option<String>, bool) {
        let (mut places, node_agent) = self.places(producer, process, t);
        if places.is_empty() {
            return (Party::UnknownProcess, None, false);
        }
        let (key, container) = places.remove(0);
        (Party::Workload(key), container, node_agent)
    }

    /// Every workload a process could have been in at `t`: one when a scan saw it there with
    /// nothing different on either side, and otherwise what was seen before and what was seen
    /// after. And whether it was the host's node agent in every one of them.
    fn places(&self, producer: Id128, process: Option<&ProcessKey>, t: u64) -> (Vec<(WorkloadKey, Option<String>)>, bool) {
        let Some(timeline) = process.and_then(|key| self.timelines.get(&(producer, key.id(producer)))) else { return (Vec::new(), false) };
        let (states, observed) = match timeline.at(t) {
            Some(at) if at.state_certain => (vec![at.state], true),
            _ => (timeline.feasible(t), false),
        };
        let states = if states.is_empty() { timeline.nearest(t).into_iter().collect() } else { states };
        let mut places = Vec::new();
        let mut node_agent = !states.is_empty();
        for state in states {
            let Object::Process(state) = state else { continue };
            let grouping = self.world.group(producer, state, t, observed);
            // The host's own agent runs as its own service. The same program inside a container
            // is somebody's program, and run from a shell it is somebody's command: `k3s kubectl`
            // is the node agent's binary.
            node_agent &= state.host_netns && state.container_id.is_none() && is_node_agent(&state.exe) && grouping.key.kind == WorkloadKind::Unit && grouping.key.namespace == "-" && is_node_agent_unit(&grouping.key.name);
            if !places.iter().any(|(key, _)| key == &grouping.key) {
                places.push((grouping.key, grouping.container));
            }
        }
        (places, node_agent)
    }

    /// What a unit file says about a socket the service manager holds: the one file that was
    /// certainly there at `t` and names the address the socket is bound to.
    fn unit_hint(&self, producer: Id128, bind: &SockAddr, t: u64) -> Option<String> {
        let mut hints = Vec::new();
        for timeline in self.socket_units.get(&producer).into_iter().flatten() {
            let Some(crate::objects::At { presence: Presence::Present, state: Object::SocketUnit(unit), state_certain: true }) = timeline.at(t) else { continue };
            if unit.listen.iter().any(|a| a.port == bind.port && a.ip == bind.ip) {
                let stem = unit.key.path.rsplit('/').next().unwrap_or(&unit.key.path).trim_end_matches(".socket");
                hints.push(match (&unit.service, unit.accept) {
                    (Some(service), _) => service.trim_end_matches(".service").to_string(),
                    (None, true) => format!("{stem}@"),
                    (None, false) => stem.to_string(),
                });
            }
        }
        (hints.len() == 1).then(|| hints.remove(0))
    }

    /// Who was listening on `dest` at `t`. `opened_then` says whether `t` is when the
    /// connection opened, or only when a scan found it.
    fn listener_party(&self, dest: &SockAddr, reach: Reach, t: u64, opened_then: bool) -> Served {
        let basis = if opened_then { ServerBasis::Listener } else { ServerBasis::ListenerAtDiscovery };
        // Every socket that could have been on that address, in every state it could have been in.
        let mut sockets: Vec<(Id128, &ListenerState)> = Vec::new();
        let (mut any_certain, mut any_doubt) = (false, false);
        for timeline in self.listeners.get(dest).into_iter().flatten() {
            let Some(at) = timeline.at(t) else { continue };
            let settled = at.presence == Presence::Present && at.state_certain;
            let states = if settled { vec![at.state] } else { timeline.feasible(t) };
            for state in states {
                let Object::Listener(l) = state else { continue };
                let in_reach = match reach {
                    Reach::Anywhere => true,
                    Reach::Host(producer, boot) => timeline.producer == producer && l.key.boot_id == boot,
                    Reach::Namespace(producer, boot, netns) => timeline.producer == producer && l.key.boot_id == boot && l.key.netns == netns,
                };
                if !in_reach || !l.addresses.contains(dest) {
                    continue;
                }
                any_certain |= settled;
                any_doubt |= !settled;
                sockets.push((timeline.producer, l));
            }
        }
        if sockets.is_empty() {
            return (Party::Address(*dest), None, ServerBasis::Address);
        }

        let mut keys: BTreeSet<WorkloadKey> = BTreeSet::new();
        let mut containers: BTreeSet<Option<String>> = BTreeSet::new();
        // Whether every socket's holders are all known and placed.
        let mut complete = true;
        // Sockets that only the service manager holds, which says nothing about who they are for.
        let mut manager: BTreeSet<(Id128, SockAddr)> = BTreeSet::new();
        let (mut others, mut moved) = (false, false);
        for (producer, l) in &sockets {
            complete &= l.holders_complete && !l.holders.is_empty();
            // Only a list known to be whole can say that the service manager alone holds it.
            if l.holders_complete && !l.holders.is_empty() && l.holders.iter().all(|h| h.pid == 1) {
                manager.insert((*producer, l.bind));
                continue;
            }
            others = true;
            for holder in l.holders.iter().filter(|h| h.pid != 1) {
                let (places, _) = self.places(*producer, Some(holder), t);
                // A holder that was somewhere else on either side of this moment could have
                // been in either place.
                moved |= places.len() > 1;
                complete &= !places.is_empty();
                for (key, container) in places {
                    keys.insert(key);
                    containers.insert(container);
                }
            }
        }
        let keys: Vec<WorkloadKey> = keys.into_iter().collect();
        if !any_certain {
            return (Party::Candidates(keys), None, ServerBasis::Candidates);
        }
        if !others {
            // Bound to the very address wins over bound to every address, as it does in the kernel.
            let exact: Vec<&(Id128, SockAddr)> = manager.iter().filter(|(_, bind)| bind.ip == dest.ip).collect();
            let one = match (manager.len(), &exact[..]) {
                (1, _) => manager.first(),
                (_, [one]) => Some(*one),
                _ => None,
            };
            return match one {
                Some((producer, bind)) => (Party::ManagerSocket { authority: format!("host:{producer}"), addr: *bind, unit_hint: self.unit_hint(*producer, bind, t) }, None, basis),
                None => (Party::Address(*dest), None, ServerBasis::Candidates),
            };
        }
        if complete && manager.is_empty() && keys.len() == 1 && !moved {
            // One workload whichever socket it was. Its container only if that is one too.
            let container = if containers.len() == 1 { containers.pop_first().flatten() } else { None };
            return (Party::Workload(keys[0].clone()), container, basis);
        }
        if any_doubt || moved {
            return (Party::Candidates(keys), None, ServerBasis::Candidates);
        }
        (Party::Holders(keys), None, basis)
    }

    /// Whether a process is the service manager, or a child of it that still runs the
    /// manager's own program: what accepts for a socket unit, and is gone a moment later.
    fn is_manager(&self, producer: Id128, process: &ProcessKey, t: u64) -> bool {
        if process.pid == 1 {
            return true;
        }
        // A path means the same file only on the host itself. A container has its own files,
        // and many of them call their first program `/bin/busybox` too.
        let exe = |key: &ProcessKey| match self.timelines.get(&(producer, key.id(producer))).and_then(|timeline| timeline.nearest(t)) {
            Some(Object::Process(p)) if p.container_id.is_none() && p.host_netns => Some(p.exe.as_str()),
            _ => None,
        };
        let manager = self.managers.get(&(producer, process.boot_id.as_str())).and_then(|key| exe(key));
        manager.is_some() && exe(process) == manager
    }

    /// An accept by a process nothing describes: it ran for less time than it takes to read it,
    /// or the event could not name it. Only a holder of the listening socket can accept on it.
    /// So when that socket was certainly there and every holder it could have had agrees, the
    /// acceptor was one of them or a child of one, and the socket's answer stands.
    fn unnamed_acceptor(&self, s: &ConnEnd) -> Served {
        match self.listener_party(&s.local, Reach::Namespace(s.producer, s.boot_id, s.netns), s.start, true) {
            served @ (Party::Workload(_) | Party::ManagerSocket { .. }, _, ServerBasis::Listener) => served,
            _ => (Party::UnknownProcess, None, ServerBasis::Accepted),
        }
    }

    /// Who the server end `s` says served its connection.
    fn served_by(&self, s: &ConnEnd) -> Served {
        match (s.start_exact, s.process, s.found_holder) {
            // The service manager accepting, or holding, is not the service manager serving.
            (_, Some(p), _) if self.is_manager(s.producer, p, s.start) => self.listener_party(&s.local, Reach::Namespace(s.producer, s.boot_id, s.netns), s.start, s.start_exact),
            (true, Some(_), _) => {
                let (mut places, _) = self.places(s.producer, s.process, s.start);
                match places.len() {
                    0 => self.unnamed_acceptor(s),
                    1 => {
                        let (key, container) = places.remove(0);
                        (Party::Workload(key), container, ServerBasis::Accepted)
                    }
                    // The process is known exactly. It was seen in two workloads on either
                    // side of the accept, and which it was in then is not.
                    _ => (Party::Candidates(places.into_iter().map(|(key, _)| key).collect()), None, ServerBasis::Accepted),
                }
            }
            // Accepted by a process the event could not name. A scan later found it in this
            // one's hands, which is all that is known of who has it.
            (true, None, Some(_)) => {
                let (party, container, _) = self.party(s.producer, s.found_holder, s.start);
                (party, container, ServerBasis::HeldAtDiscovery)
            }
            (true, None, None) => self.unnamed_acceptor(s),
            (false, process, _) => {
                let (party, container, _) = self.party(s.producer, process, s.start);
                (party, container, ServerBasis::HeldAtDiscovery)
            }
        }
    }
}

/// What makes two connections the same edge: both parties with where each runs, the class, how
/// the server was decided, and whether the direction is known. A process nobody could identify
/// is told apart by the host that saw it, so two such on two hosts are two edges.
type EdgeKey = (Party, Option<String>, Option<Id128>, Party, Option<String>, Option<Id128>, Class, ServerBasis, bool);

/// The host that saw an end, kept when its party is a process nobody could identify: nothing
/// else in the edge says where that process ran.
fn seen_on(party: &Party, producer: Option<Id128>) -> Option<Id128> {
    if matches!(party, Party::UnknownProcess) { producer } else { None }
}

pub(crate) fn edges<'a>(streams: &Streams<'a>, timelines: &'a Timelines<'a>, world: &'a World<'a>, v: u64, rules: &Rules) -> Vec<Edge> {
    let lookup = Lookup::new(timelines, world);
    let all = ends(streams, timelines);
    let pairs = pair(&all, rules.pair_skew_ns);
    let from = v.saturating_sub(rules.lookback_ns);

    // (known to have been open in the window, may have been)
    let mut counted: BTreeMap<EdgeKey, (u32, u32)> = BTreeMap::new();
    for (i, end) in all.iter().enumerate() {
        if pairs.paired_servers.contains(&i) {
            continue;
        }
        // Two ends of one connection bound it together. An ending that one of them reported
        // is the connection's. An end whose records merely stop says nothing about the other,
        // and the connection existed from whichever end was known first.
        let partner = pairs.partner.get(&i).map(|s| &all[*s]);
        let (first, last) = match partner {
            None => (end.start, end.end),
            Some(s) => {
                let last = match (end.ended, s.ended) {
                    (true, true) => end.end.min(s.end),
                    (true, false) => end.end,
                    (false, true) => s.end,
                    (false, false) => end.end.max(s.end),
                };
                (end.start.min(s.start), last)
            }
        };
        let certain_until = partner.map_or(end.certain_until, |s| s.certain_until.max(end.certain_until)).min(last);
        if first > v || last < from {
            continue;
        }
        let key: EdgeKey = match end.role {
            Role::Client | Role::Unknown => {
                let (client, client_container, node_agent) = lookup.party(end.producer, end.process, end.start);
                let class = if node_agent { Class::NodeAgent } else { Class::Ordinary };
                let dest = end.dest();
                let (server, server_container, basis) = match (partner, pairs.rivals.get(&i)) {
                    (Some(s), _) => lookup.served_by(s),
                    // More than one accept could be this connection's. It was one of them, or
                    // none: a listening socket's name would only hide that.
                    (None, Some(rivals)) => {
                        let keys: BTreeSet<WorkloadKey> = rivals.iter().filter_map(|s| if let (Party::Workload(key), _, _) = lookup.served_by(&all[*s]) { Some(key) } else { None }).collect();
                        (Party::Candidates(keys.into_iter().collect()), None, ServerBasis::Candidates)
                    }
                    (None, None) => {
                        let reach = if is_loopback(&dest) {
                            Reach::Namespace(end.producer, end.boot_id, end.netns)
                        } else if is_link_local(&dest) {
                            Reach::Host(end.producer, end.boot_id)
                        } else {
                            Reach::Anywhere
                        };
                        lookup.listener_party(&dest, reach, end.start, end.start_exact)
                    }
                };
                // Only the partner's end names a server as a process: the other answers are sockets'.
                let (client_producer, server_producer) = (seen_on(&client, Some(end.producer)), seen_on(&server, partner.map(|s| s.producer)));
                (client, client_container, client_producer, server, server_container, server_producer, class, basis, end.role == Role::Client || partner.is_some())
            }
            // The client was not observed, or could not be told from another. Drawn from its address.
            Role::Server => {
                let (server, server_container, basis) = lookup.served_by(end);
                let server_producer = seen_on(&server, Some(end.producer));
                (Party::Address(SockAddr { ip: end.peer.ip, port: 0 }), None, None, server, server_container, server_producer, Class::Ordinary, basis, true)
            }
        };
        let slot = counted.entry(key).or_default();
        if certain_until >= from { slot.0 += 1 } else { slot.1 += 1 }
    }
    counted
        .into_iter()
        .map(|((client, client_container, client_producer, server, server_container, server_producer, class, basis, direction_known), (connections, possible))| Edge { client, client_container, client_producer, server, server_container, server_producer, connections, possible, class, basis, direction_known })
        .collect()
}

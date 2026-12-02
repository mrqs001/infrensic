//! Streams: producers, epochs, sequence numbers, holes.
//!
//! Records are taken in the order they were stored, up to K. Within an epoch they are put back
//! in the order they were written. Time inside an epoch is the boot clock, moved onto the wall
//! clock by the epoch's first record, so a wall clock that steps cannot reorder anything.
//!
//! The records given to one call are one tenant's. Whoever stores them keeps tenants apart.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use infr_model::v2::{Body, Id128, Record, Scope};

use crate::{Flag, Stored};

pub(crate) struct ScanInfo {
    pub start: u64,
    pub end: u64,
    complete: BTreeSet<Scope>,
    pub seq: u64,
    /// Every record from the scan's first to its own has arrived. Only then does what the scan
    /// did not report mean anything. What it did report, and its verdicts, stand either way.
    pub whole: bool,
}

impl ScanInfo {
    pub fn complete_for(&self, scope: &Scope) -> bool {
        self.complete.contains(scope)
    }
}

/// Sequence numbers that have not arrived.
pub(crate) struct Hole {
    pub from_seq: u64,
    pub to_seq: u64,
    /// The agent said it discarded them, or stopped in good order after them. Otherwise they may still arrive.
    pub confirmed: bool,
    /// When the record before the hole was written. From here on something may have been missed.
    pub since: u64,
    /// When that doubt ends: the scan of the first whole checkpoint after the hole.
    pub until: u64,
    /// The sequence number that checkpoint ends at. Records after it are not in doubt.
    pub healed_seq: u64,
}

pub(crate) struct Checkpoint {
    pub scan: u64,
    pub begin_seq: u64,
    pub end_seq: u64,
    pub whole: bool,
    /// The IDs of the objects it restated.
    pub restated: BTreeSet<Id128>,
    /// The open connections it restated, each by network namespace and the kernel's identity for the socket.
    pub occurrences: BTreeSet<(u64, u64)>,
    /// The same connections by namespace and addresses, for rows whose identity could not be read.
    pub conn_addresses: BTreeSet<(u64, infr_model::SockAddr, infr_model::SockAddr)>,
}

pub(crate) struct Epoch<'a> {
    pub producer: Id128,
    pub id: Id128,
    /// An epoch does not outlive a boot.
    pub boot_id: &'a str,
    /// In sequence order, each sequence number once.
    pub records: Vec<&'a Record>,
    offset: i128,
    pub t_first: u64,
    pub t_last: u64,
    /// Every scan whose record has arrived.
    pub scans: BTreeMap<u64, ScanInfo>,
    /// The whole scans by the sequence number of their record.
    scan_by_seq: BTreeMap<u64, u64>,
    pub holes: Vec<Hole>,
    pub checkpoints: Vec<Checkpoint>,
    /// When the agent was known to be running: its heartbeats and the ends of its scans.
    pub alive: Vec<u64>,
    /// Where reading began, when not at the run's start: the time of the first record read.
    /// A restatement naming a scan before it was not seen by anything that was read.
    pub read_from: Option<u64>,
}

impl Epoch<'_> {
    /// A boot-clock reading as wall time, by the mapping the epoch began with.
    pub fn t(&self, boot_ns: u64) -> u64 {
        (i128::from(boot_ns) + self.offset).max(0) as u64
    }

    pub fn time_of(&self, record: &Record) -> u64 {
        self.t(record.boot_ns)
    }

    /// The first hole after sequence number `seq`.
    pub fn hole_after(&self, seq: u64) -> Option<&Hole> {
        self.holes.iter().find(|h| h.from_seq > seq)
    }

    /// For an object first stated as record `seq`, in scan `scan`: the start of the latest
    /// whole scan before that one which was complete for `scope`, and so did not have it.
    ///
    /// A record missing before the statement could have been an earlier sighting of the same
    /// object. Until a whole checkpoint has restated everything, only scans from before that
    /// hole can be relied on not to have had it.
    pub fn absent_before(&self, scan: u64, seq: u64, scope: &Scope) -> Option<u64> {
        let doubt = self.holes.iter().find(|h| h.from_seq < seq && seq < h.healed_seq).map(|h| h.from_seq);
        self.scans.range(..scan).rev().map(|(_, s)| s).find(|s| s.whole && doubt.is_none_or(|d| s.seq < d) && s.complete_for(scope)).map(|s| s.start)
    }

    /// The latest whole scan whose record comes before the first hole after `seq`. A scan
    /// after a hole proves nothing by its silence: the missing record could have been an ending.
    fn last_scan_before_hole(&self, seq: u64) -> Option<u64> {
        let limit = self.hole_after(seq).map_or(u64::MAX, |h| h.from_seq);
        self.scan_by_seq.range(..limit).next_back().map(|(_, id)| *id)
    }

    /// The latest moment an object last stated at `stated_seq`, in scan `after`, is confirmed
    /// to have been there by a later whole scan that was complete for its scope and reported
    /// nothing about it. Scans numbered `before` and above do not count.
    pub fn silent_confirmation(&self, scope: &Scope, after: u64, before: u64, stated_seq: u64) -> Option<u64> {
        let top = self.last_scan_before_hole(stated_seq)?.min(before.checked_sub(1)?);
        if top <= after {
            return None;
        }
        self.scans.range(after + 1..=top).rev().map(|(_, s)| s).find(|s| s.whole && s.complete_for(scope)).map(|s| s.start)
    }

    /// The same for a connection an event opened at `opened_at`, written as record
    /// `opened_seq`: the start of the latest whole scan that began after it opened, covered its
    /// namespace, and has its record before `until_seq`. The agent compares its open
    /// connections with every such scan and reports the ones it does not find.
    pub fn confirmed_open(&self, scope: &Scope, opened_at: u64, opened_seq: u64, until_seq: u64) -> Option<u64> {
        let top = self.last_scan_before_hole(opened_seq)?;
        self.scans.range(..=top).rev().map(|(_, s)| s).take_while(|s| s.seq > opened_seq && s.start >= opened_at).find(|s| s.whole && s.seq < until_seq && s.complete_for(scope)).map(|s| s.start)
    }
}

pub(crate) struct Streams<'a> {
    /// In the order they began.
    pub epochs: Vec<Epoch<'a>>,
    pub flags: Vec<Flag>,
}

const CLOCK_STEP_NS: i128 = 1_000_000_000;

impl<'a> Streams<'a> {
    /// The same, from records of which some were left out on purpose: in each epoch named in
    /// `cut`, the sequence numbers below the one given are not missing, only not read.
    pub fn build_cut(stored: &'a [Stored], k: u64, cut: &BTreeMap<(Id128, Id128), u64>) -> Streams<'a> {
        let mut flags = BTreeSet::new();
        let mut by_epoch: BTreeMap<(Id128, Id128), BTreeMap<u64, &'a Record>> = BTreeMap::new();
        for s in stored.iter().filter(|s| s.k <= k) {
            let r = &s.record;
            let slot = by_epoch.entry((r.producer, r.epoch)).or_default();
            match slot.get(&r.seq) {
                // The same content again is a retry.
                Some(first) if *first == r => {}
                Some(_) => {
                    flags.insert(Flag::Conflict { producer: r.producer, epoch: r.epoch, seq: r.seq });
                }
                None => {
                    slot.insert(r.seq, r);
                }
            }
        }

        let mut epochs = Vec::new();
        for ((producer, id), by_seq) in by_epoch {
            let records: Vec<&Record> = by_seq.values().copied().collect();
            let Some(&first) = records.first() else { continue };
            let offset = i128::from(first.wall_ns) - i128::from(first.boot_ns);
            let mut epoch = Epoch { producer, id, boot_id: first.boot_id.as_str(), records, offset, t_first: 0, t_last: 0, scans: BTreeMap::new(), scan_by_seq: BTreeMap::new(), holes: Vec::new(), checkpoints: Vec::new(), alive: Vec::new(), read_from: None };
            epoch.t_first = epoch.records.iter().map(|r| epoch.time_of(r)).min().unwrap_or(0);
            epoch.t_last = epoch.records.iter().map(|r| epoch.time_of(r)).max().unwrap_or(0);
            if epoch.records.iter().any(|r| (i128::from(r.wall_ns) - i128::from(r.boot_ns) - offset).abs() > CLOCK_STEP_NS) {
                flags.insert(Flag::ClockStep { producer, epoch: id });
            }
            let cut_at = cut.get(&(producer, id)).copied().unwrap_or(0);
            if cut_at > 0 {
                epoch.read_from = epoch.records.iter().find(|r| r.seq >= cut_at).map(|r| epoch.time_of(r));
            }
            let missing = missing_ranges(&epoch, cut_at);
            for r in &epoch.records {
                match &r.body {
                    Body::Scan(scan) => {
                        // Its record shows the agent was running, whatever else arrived.
                        epoch.alive.push(epoch.t(scan.ended_boot_ns));
                        // The scan is whole when nothing between its first record and its own is missing.
                        let whole = !missing.iter().any(|(from, to, _)| *from <= r.seq && scan.first_seq <= *to);
                        // A scope named twice with different verdicts was not complete.
                        let complete = scan.scopes.iter().filter(|s| s.complete && !scan.scopes.iter().any(|o| o.scope == s.scope && !o.complete)).map(|s| s.scope.clone()).collect();
                        epoch.scans.insert(scan.id, ScanInfo { start: epoch.t(scan.started_boot_ns), end: epoch.t(scan.ended_boot_ns), complete, seq: r.seq, whole });
                        if whole {
                            epoch.scan_by_seq.insert(r.seq, scan.id);
                        }
                    }
                    Body::Heartbeat(_) => epoch.alive.push(epoch.time_of(r)),
                    _ => {}
                }
            }
            epoch.alive.sort_unstable();
            epoch.checkpoints = checkpoints(&epoch, &missing);
            epoch.holes = holes(&epoch, missing);
            epochs.push(epoch);
        }
        epochs.sort_by_key(|e| (e.t_first, e.producer, e.id));

        // Two runs of one producer that overlap in time: two agents, or a cloned disk.
        let mut by_producer: HashMap<Id128, Vec<(u64, u64)>> = HashMap::new();
        for e in &epochs {
            let spans = by_producer.entry(e.producer).or_default();
            if spans.iter().any(|(first, last)| e.t_first < *last && *first < e.t_last) {
                flags.insert(Flag::OverlappingEpochs { producer: e.producer });
            }
            spans.push((e.t_first, e.t_last));
        }
        Streams { epochs, flags: flags.into_iter().collect() }
    }
}

/// A record is written a little after what it reports: a kernel event waits to be read, at
/// most for the length of one scan. A missing record may be about any moment this far before
/// the record written ahead of it.
const WRITE_LAG_NS: u64 = 5_000_000_000;

/// (first missing, last missing, the earliest moment the missing records may be about)
fn missing_ranges(epoch: &Epoch, cut: u64) -> Vec<(u64, u64, u64)> {
    let mut out = Vec::new();
    let mut expected = 0u64;
    let mut before = epoch.t_first;
    for r in &epoch.records {
        // Below the cut, records were not read, not lost: nothing there is missing.
        if r.seq >= cut && r.seq > expected.max(cut) {
            out.push((expected.max(cut), r.seq - 1, before.saturating_sub(WRITE_LAG_NS).max(epoch.t_first)));
        }
        expected = r.seq + 1;
        before = epoch.time_of(r);
    }
    out
}

fn checkpoints(epoch: &Epoch, missing: &[(u64, u64, u64)]) -> Vec<Checkpoint> {
    let mut out = Vec::new();
    // (id, scan, begin seq, counts by kind, ids, occurrences, whether every row was for the cut's scan and new)
    let mut open: Option<(u64, u64, u64)> = None;
    let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut restated: BTreeSet<Id128> = BTreeSet::new();
    let mut occurrences: BTreeSet<(u64, u64)> = BTreeSet::new();
    let mut conn_addresses = BTreeSet::new();
    let mut sound = true;
    for r in &epoch.records {
        match &r.body {
            Body::CheckpointBegin(b) => {
                open = Some((b.id, b.scan, r.seq));
                counts.clear();
                restated.clear();
                occurrences.clear();
                conn_addresses.clear();
                sound = true;
            }
            Body::Seen(seen) if seen.restated => {
                let Some((_, scan, _)) = open else { continue };
                let kind = match &seen.object {
                    infr_model::v2::Object::Process(_) => "process",
                    infr_model::v2::Object::Container(_) => "container",
                    infr_model::v2::Object::Pod(_) => "pod",
                    infr_model::v2::Object::Listener(_) => "listener",
                    infr_model::v2::Object::SocketUnit(_) => "socket_unit",
                    infr_model::v2::Object::Conn(c) => {
                        occurrences.extend(c.occurrence.map(|o| (c.key.netns, o)));
                        conn_addresses.insert((c.key.netns, c.key.local, c.key.remote));
                        "conn"
                    }
                };
                *counts.entry(kind).or_default() += 1;
                // An inventory names each object once, with the last scan that had it, which is
                // the cut's scan or an earlier one.
                sound &= seen.scan <= scan && restated.insert(seen.object.id(epoch.producer, epoch.id));
            }
            Body::CheckpointEnd(end) => {
                if let Some((id, scan, begin_seq)) = open.take()
                    && id == end.id
                {
                    let no_hole = !missing.iter().any(|(from, to, _)| *from <= r.seq && begin_seq <= *to);
                    let claimed: BTreeMap<&str, u64> = end.counts.iter().filter(|(_, n)| **n > 0).map(|(k, n)| (k.as_str(), *n)).collect();
                    let counts_match = claimed == counts.iter().map(|(k, n)| (*k, *n)).collect();
                    let whole = no_hole && counts_match && sound && !end.truncated && epoch.scans.contains_key(&scan);
                    out.push(Checkpoint { scan, begin_seq, end_seq: r.seq, whole, restated: std::mem::take(&mut restated), occurrences: std::mem::take(&mut occurrences), conn_addresses: std::mem::take(&mut conn_addresses) });
                }
            }
            _ => {}
        }
    }
    out
}

fn holes(epoch: &Epoch, missing: Vec<(u64, u64, u64)>) -> Vec<Hole> {
    let gaps: Vec<(u64, u64)> = epoch.records.iter().filter_map(|r| if let Body::Gap(g) = &r.body { Some((g.from_seq, g.to_seq)) } else { None }).collect();
    // After an orderly stop the agent writes nothing more, so what is missing before it is lost.
    let stopped = epoch.records.iter().filter(|r| matches!(r.body, Body::Stopped)).map(|r| r.seq).max();
    let mut out = Vec::new();
    for (from, to, since) in missing {
        // A whole checkpoint restates everything, so what the hole may have hidden is known again.
        let healing = epoch.checkpoints.iter().find(|c| c.whole && c.begin_seq > to);
        let until = healing.and_then(|c| epoch.scans.get(&c.scan)).map_or(u64::MAX, |s| s.start);
        let healed_seq = healing.map_or(u64::MAX, |c| c.end_seq);
        // One missing range can be part lost and part still expected. It is cut where that
        // changes, which is only at the ends of the ranges that declare a loss.
        let mut lost: Vec<(u64, u64)> = gaps.iter().map(|(a, b)| ((*a).max(from), (*b).min(to))).filter(|(a, b)| a <= b).collect();
        if let Some(stop) = stopped.filter(|s| *s > from) {
            lost.push((from, to.min(stop - 1)));
        }
        lost.sort_unstable();
        let mut at = from;
        for (a, b) in lost {
            if b < at {
                continue;
            }
            let a = a.max(at);
            if a > at {
                out.push(Hole { from_seq: at, to_seq: a - 1, confirmed: false, since, until, healed_seq });
            }
            out.push(Hole { from_seq: a, to_seq: b, confirmed: true, since, until, healed_seq });
            at = b + 1;
            if at > to {
                break;
            }
        }
        if at <= to {
            out.push(Hole { from_seq: at, to_seq: to, confirmed: false, since, until, healed_seq });
        }
    }
    out
}

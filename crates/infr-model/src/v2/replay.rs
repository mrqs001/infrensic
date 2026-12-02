//! One host's records, played again: as the same run going on, as runs of their own, or as
//! another host. Used by `infr-replay`, which sends them through the agent's sender, and by
//! `infr-server load`, which stores them directly.

use std::collections::HashMap;

use super::{Body, Heartbeat, Id128, Object, Record};

/// How far one playing of the file moves each kind of number, so that the next carries on.
pub struct Span {
    pub boot_ns: u64,
    pub seq: u64,
    pub scan: u64,
    pub checkpoint: u64,
    pub occurrence: u64,
}

pub fn span(records: &[Record]) -> Span {
    let mut s = Span { boot_ns: 0, seq: 0, scan: 0, checkpoint: 0, occurrence: 0 };
    let (lo, hi) = (records.iter().map(|r| r.boot_ns).min().unwrap_or(0), records.iter().map(|r| r.boot_ns).max().unwrap_or(0));
    // A second between one playing's end and the next one's start, as between two scans.
    s.boot_ns = hi - lo + 1_000_000_000;
    for r in records {
        s.seq = s.seq.max(r.seq + 1);
        match &r.body {
            Body::Scan(scan) => s.scan = s.scan.max(scan.id),
            Body::CheckpointBegin(c) => s.checkpoint = s.checkpoint.max(c.id),
            Body::Conn(e) => s.occurrence = s.occurrence.max(e.occurrence + 1),
            Body::Seen(seen) => {
                if let Object::Conn(c) = &seen.object {
                    s.occurrence = s.occurrence.max(c.occurrence.map_or(0, |o| o + 1));
                }
            }
            _ => {}
        }
    }
    s
}

/// The record as it is in playing `n` (from 0) of `of`.
pub fn carried_on(r: &Record, n: u64, of: u64, s: &Span, restart: bool) -> Record {
    if restart {
        // A run of its own: only its clock carries on.
        let mut r = r.clone();
        (r.boot_ns, r.wall_ns) = (r.boot_ns + n * s.boot_ns, r.wall_ns + n * s.boot_ns);
        match &mut r.body {
            Body::Scan(scan) => (scan.started_boot_ns, scan.ended_boot_ns) = (scan.started_boot_ns + n * s.boot_ns, scan.ended_boot_ns + n * s.boot_ns),
            Body::Seen(seen) => {
                if let Object::Conn(c) = &mut seen.object
                    && let Some(opened) = &mut c.opened
                {
                    opened.boot_ns += n * s.boot_ns;
                }
            }
            _ => {}
        }
        return r;
    }
    let mut r = r.clone();
    let (dt, ds, dscan, dck, docc) = (n * s.boot_ns, n * s.seq, n * s.scan, n * s.checkpoint, n * s.occurrence);
    let later = |scan: u64| if scan > 0 { scan + dscan } else { 0 };
    // One run says once who it is, and stops once.
    if (n > 0 && matches!(r.body, Body::Producer(_))) || (n + 1 < of && matches!(r.body, Body::Stopped)) {
        r.body = Body::Heartbeat(Heartbeat { last_complete_scan: None });
    }
    (r.boot_ns, r.wall_ns, r.seq) = (r.boot_ns + dt, r.wall_ns + dt, r.seq + ds);
    match &mut r.body {
        Body::Scan(scan) => {
            (scan.id, scan.first_seq) = (scan.id + dscan, scan.first_seq + ds);
            (scan.started_boot_ns, scan.ended_boot_ns) = (scan.started_boot_ns + dt, scan.ended_boot_ns + dt);
        }
        Body::Seen(seen) => {
            seen.scan = later(seen.scan);
            if let Object::Conn(c) = &mut seen.object {
                c.occurrence = c.occurrence.map(|o| o + docc);
                if let Some(opened) = &mut c.opened {
                    opened.boot_ns += dt;
                }
            }
        }
        Body::Unseen(u) => (u.scan, u.last_seen_scan) = (later(u.scan), later(u.last_seen_scan)),
        Body::Conn(e) => {
            e.occurrence += docc;
            if let Some(v) = &mut e.vanished {
                (v.scan, v.last_seen_scan) = (later(v.scan), later(v.last_seen_scan));
            }
        }
        Body::Heartbeat(h) => h.last_complete_scan = h.last_complete_scan.map(later),
        Body::Gap(g) => (g.from_seq, g.to_seq) = (g.from_seq + ds, g.to_seq + ds),
        Body::CheckpointBegin(c) => (c.id, c.scan) = (c.id + dck, later(c.scan)),
        Body::CheckpointEnd(c) => c.id += dck,
        _ => {}
    }
    r
}

/// For each identity an `Unseen` names, the object it is the identity of, so it can be named again under another producer.
pub fn named_objects(records: &[Record]) -> HashMap<Id128, Object> {
    let Some(first) = records.first() else { return HashMap::new() };
    records.iter().filter_map(|r| if let Body::Seen(seen) = &r.body { Some((seen.object.id(first.producer, first.epoch), seen.object.clone())) } else { None }).collect()
}

/// How a file is played: how many times, whether each time is a run of its own, and whether its
/// checkpoints are all marked cut short.
#[derive(Clone, Copy, Debug, Default)]
pub struct Playing {
    pub plays: u64,
    pub restart: bool,
    pub truncated: bool,
}

/// Every record of every playing, in order, with the playing it belongs to.
pub fn played(records: &[Record], how: Playing) -> Vec<(u64, Record)> {
    let s = span(records);
    let plays = how.plays.max(1);
    (0..plays)
        .flat_map(|n| records.iter().map(move |r| (n, r)))
        .map(|(n, r)| (n, carried_on(r, n, plays, &s, how.restart)))
        .map(|(n, mut r)| {
            if how.truncated
                && let Body::CheckpointEnd(c) = &mut r.body
            {
                c.truncated = true;
            }
            (n, r)
        })
        .collect()
}

/// The record as another host's: its producer and epoch, and an object that is gone named by its identity there.
pub fn as_host(record: &Record, producer: Id128, epoch: Id128, named: &HashMap<Id128, Object>) -> Record {
    let mut mine = Record { producer, epoch, ..record.clone() };
    if let Body::Unseen(u) = &mut mine.body
        && let Some(object) = named.get(&u.id)
    {
        u.id = object.id(producer, epoch);
    }
    mine
}

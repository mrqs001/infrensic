//! The samples stream: resource counters, one line per subject per tick and a line for the tick,
//! with sequence numbers of their own under the run's epoch. It has a spool of its own, which
//! gives up its oldest segments before the records spool gives up any record.

use std::collections::BTreeMap;

use infr_model::v2::{Body, Gap, Id128, Record, ScopeResult, Tick, V2};

use super::ledger::Clock;
use super::metrics::Reading;
use super::observe::Sink;
use super::spool::Spool;

/// The directory, inside the state directory, where samples wait to be sent.
pub const SAMPLES_SPOOL: &str = "spool-samples";

pub struct SampleStream {
    pub spool: Spool,
    producer: Id128,
    epoch: Id128,
    boot_id: String,
    seq: u64,
    ticks: u64,
    /// Sequence numbers spent and not written, first and last: said in a gap line next.
    lost: Option<(u64, u64)>,
    pub written: u64,
}

impl SampleStream {
    pub fn new(spool: Spool, producer: Id128, epoch: Id128, boot_id: &str) -> SampleStream {
        SampleStream { spool, producer, epoch, boot_id: boot_id.to_string(), seq: 0, ticks: 0, lost: None, written: 0 }
    }

    fn line(&mut self, at: Clock, body: Body) -> Record {
        let record = Record { v: V2, producer: self.producer, epoch: self.epoch, seq: self.seq, boot_id: self.boot_id.clone(), boot_ns: at.boot_ns, wall_ns: at.wall_ns, body };
        self.seq += 1;
        record
    }

    fn lose(&mut self, from: u64, to: u64) {
        self.lost = Some(self.lost.map_or((from, to), |(a, b)| (a.min(from), b.max(to))));
    }

    /// Writes one tick: first a gap line for what was lost before it, then a line per subject,
    /// then the tick's own line with what could not be read. Once a line cannot be written, the
    /// rest of the tick is lost with it, and the next tick's gap line says so.
    pub fn tick(&mut self, at: Clock, reading: Reading, interval_s: u64, late_s: f64) {
        if let Some((from, to)) = self.spool.take_dropped() {
            self.lose(from, to);
        }
        if let Some((from, to)) = self.lost {
            let gap = self.line(at, Body::Gap(Gap { from_seq: from, to_seq: to, kinds: BTreeMap::new() }));
            if self.spool.write(&gap) && self.spool.flush() {
                self.lost = None;
                self.written += 1;
            } else {
                self.lose(from, gap.seq);
            }
        }
        self.ticks += 1;
        let mut lines: Vec<Record> = reading.samples.into_iter().map(|s| self.line(at, Body::Samples(s))).collect();
        let scopes: Vec<ScopeResult> = reading.scopes;
        lines.push(self.line(at, Body::Tick(Tick { id: self.ticks, interval_s, late_s, scopes })));
        let (first, last) = (lines[0].seq, lines[lines.len() - 1].seq);
        if self.lost.is_some() {
            self.lose(first, last);
            return;
        }
        for (n, line) in lines.iter().enumerate() {
            if !self.spool.write(line) {
                self.lose(line.seq, last);
                self.written += n as u64;
                return;
            }
        }
        if self.spool.flush() {
            self.written += lines.len() as u64;
        } else {
            self.lose(first, last);
        }
    }

    pub fn ticks(&self) -> u64 {
        self.ticks
    }
}

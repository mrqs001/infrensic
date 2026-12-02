//! The reach: which of a run's records an answer at V may use.
//!
//! An answer at V uses, from each run of each agent, the records from the first record of the
//! latest scan that began at or before `V − lookback − pair_skew − reach`, to the record of
//! the first scan that began at or after `V + reach`. A run with no such scan before is read
//! from its beginning, sequence number 0. A run with none after is read to its end. Besides those, it always
//! uses the run's first record, which ties the run's clocks, and the run's latest coverage
//! record before the range, which says what the agent could see. A run that began after the
//! range, or whose last record is before it, contributes only its first record. Inside the range a missing sequence number is a
//! hole. Outside it a sequence number is not read, and that is not a hole.
//!
//! This is a rule of the resolver. Its ends are found from marks: each run's first record, its
//! scan records and where its coverage records are. `graph` reads the marks from every record
//! it is given. A store reads them itself, works out the ranges, fetches those records and no
//! others, and asks `graph_in` with the same ranges, so the answer is the answer from every
//! record. The ranges are never worked out again from what was fetched: a record written out
//! of time order could place them differently.
//!
//! A run's first record, when it is outside its range, ties the run's clocks and puts it on
//! the roster, and is evidence of nothing else.

use std::collections::BTreeMap;

use infr_model::v2::{Body, Id128, Record};
use serde::{Deserialize, Serialize};

use crate::{Rules, Stored};

/// A scan record, as far as placing a range needs it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScanMark {
    pub first_seq: u64,
    pub seq: u64,
    pub started_boot_ns: u64,
}

/// What places a run's range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunMarks {
    pub producer: Id128,
    pub epoch: Id128,
    /// The run's first record visible at K: its lowest sequence number.
    pub first: Record,
    /// Its scan records, in the order of their sequence numbers.
    pub scans: Vec<ScanMark>,
    /// The sequence numbers of its coverage records, in order.
    pub coverage: Vec<u64>,
    /// The boot-clock time of its record with the highest sequence number.
    pub last_boot_ns: u64,
}

impl RunMarks {
    /// A boot-clock reading as wall time, by the run's first record, as `ingest` maps it.
    fn t(&self, boot_ns: u64) -> u64 {
        (i128::from(boot_ns) + i128::from(self.first.wall_ns) - i128::from(self.first.boot_ns)).max(0) as u64
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Marks {
    pub runs: Vec<RunMarks>,
}

impl Marks {
    /// The marks of the records stored up to K. Each sequence number once, as stored first.
    pub fn from_records(stored: &[Stored], k: u64) -> Marks {
        let mut by_run: BTreeMap<(Id128, Id128), BTreeMap<u64, &Record>> = BTreeMap::new();
        for s in stored.iter().filter(|s| s.k <= k) {
            by_run.entry((s.record.producer, s.record.epoch)).or_default().entry(s.record.seq).or_insert(&s.record);
        }
        let runs = by_run
            .into_iter()
            .filter_map(|((producer, epoch), records)| {
                let first = (*records.values().next()?).clone();
                let scans = records.values().filter_map(|r| if let Body::Scan(scan) = &r.body { Some(ScanMark { first_seq: scan.first_seq, seq: r.seq, started_boot_ns: scan.started_boot_ns }) } else { None }).collect();
                let coverage = records.values().filter(|r| matches!(r.body, Body::Coverage(_))).map(|r| r.seq).collect();
                let last_boot_ns = records.values().next_back()?.boot_ns;
                Some(RunMarks { producer, epoch, first, scans, coverage, last_boot_ns })
            })
            .collect();
        Marks { runs }
    }
}

/// What of one run an answer at V uses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub first_seq: u64,
    /// Every record from this sequence number, to this one if there is an end.
    pub from_seq: u64,
    pub to_seq: Option<u64>,
    /// The latest coverage record before `from_seq`.
    pub coverage_seq: Option<u64>,
    /// The run began after the range, or its last record is before it: only its first record is used.
    pub only_first: bool,
}

impl Range {
    pub fn keeps(&self, seq: u64) -> bool {
        seq == self.first_seq || (!self.only_first && ((seq >= self.from_seq && self.to_seq.is_none_or(|to| seq <= to)) || Some(seq) == self.coverage_seq))
    }
}

/// The range of one run for a question at V.
pub fn range(run: &RunMarks, v: u64, rules: &Rules) -> Range {
    let start = v.saturating_sub(rules.lookback_ns).saturating_sub(rules.pair_skew_ns).saturating_sub(rules.reach_ns);
    let end = v.saturating_add(rules.reach_ns);
    let first_seq = run.first.seq;
    // A run that ended before the range, or began after it, is on the roster and covers nothing at V.
    if run.t(run.first.boot_ns) > end || run.t(run.last_boot_ns) < start {
        return Range { first_seq, from_seq: first_seq, to_seq: Some(first_seq), coverage_seq: None, only_first: true };
    }
    // With no scan before the range, from the run's beginning: a record before its first one
    // visible at K is missing, not out of reach.
    let from_seq = run.scans.iter().rev().find(|s| run.t(s.started_boot_ns) <= start).map_or(0, |s| s.first_seq);
    let to_seq = run.scans.iter().find(|s| run.t(s.started_boot_ns) >= end).map(|s| s.seq);
    let coverage_seq = run.coverage.iter().rev().find(|seq| **seq < from_seq).copied();
    Range { first_seq, from_seq, to_seq, coverage_seq, only_first: false }
}

/// Every run's range for a question at V.
pub fn ranges(marks: &Marks, v: u64, rules: &Rules) -> BTreeMap<(Id128, Id128), Range> {
    marks.runs.iter().map(|run| ((run.producer, run.epoch), range(run, v, rules))).collect()
}

/// For each run, by producer and epoch, the sequence number below which nothing is read.
pub(crate) type Cuts = BTreeMap<(Id128, Id128), u64>;

/// The records the ranges keep, if not all of them, and the cuts. A run's first record kept
/// only to tie its clocks says nothing else.
pub(crate) fn within(stored: &[Stored], k: u64, ranges: &BTreeMap<(Id128, Id128), Range>) -> (Option<Vec<Stored>>, Cuts) {
    let cuts = ranges.iter().map(|(run, r)| (*run, if r.only_first { u64::MAX } else { r.from_seq })).collect();
    let range = |s: &Stored| ranges.get(&(s.record.producer, s.record.epoch));
    let keeps = |s: &Stored| range(s).is_some_and(|r| r.keeps(s.record.seq));
    let only_anchor = |s: &Stored| range(s).is_some_and(|r| s.record.seq == r.first_seq && (r.only_first || s.record.seq < r.from_seq || r.to_seq.is_some_and(|to| s.record.seq > to)));
    // Most questions about now keep everything they were given, as it was: then nothing is copied.
    if stored.iter().filter(|s| s.k <= k).all(|s| keeps(s) && !only_anchor(s)) {
        return (None, cuts);
    }
    let kept = stored
        .iter()
        .filter(|s| s.k <= k && keeps(s))
        .map(|s| {
            let mut s = s.clone();
            if only_anchor(&s) {
                s.record.body = Body::Producer(infr_model::v2::ProducerInfo { machine_id: String::new(), hostname: String::new(), kernel: String::new(), agent_version: String::new() });
            }
            s
        })
        .collect();
    (Some(kept), cuts)
}

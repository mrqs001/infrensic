//! Objects over time: when each was certainly there, when only maybe, and what was known of it.
//!
//! The agent says "seen in scan N" and "not in scan N". The times follow from the scans. An
//! object was certainly there between two confirmations. A confirmation is a sighting, or a
//! whole scan that covered its scope and reported nothing about it. On either side it may have
//! been there: back to the last whole scan that could have seen it and did not, and forward to
//! the first.
//!
//! What is known *about* an object has its own dates. A process's key proves it has been alive
//! since it started. It does not prove which unit or container it was in before it was first
//! looked at, nor between two looks that found it in different places.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::v2::{Body, Id128, Object, ObjectKind, Scope};

use crate::{Flag, Presence};
use crate::ingest::{Checkpoint, Epoch, Streams};

struct State<'a> {
    /// When this state was first observed.
    observed: u64,
    /// The last moment it is confirmed to have still been so.
    certain_until: u64,
    object: &'a Object,
}

pub(crate) struct Segment<'a> {
    pub epoch: usize,
    /// Inclusive.
    maybe_from: u64,
    certain_from: u64,
    /// Inclusive.
    certain_until: u64,
    /// Exclusive.
    maybe_until: u64,
    /// For a process whose start time can be relied on: that time.
    born: Option<u64>,
    states: Vec<State<'a>>,
}

impl<'a> Segment<'a> {
    pub fn first_seen(&self) -> u64 {
        self.states.first().map_or(self.certain_from, |s| s.observed)
    }

    pub fn latest(&self) -> Option<&'a Object> {
        self.states.last().map(|s| s.object)
    }

    /// Every description in the order it was observed.
    pub fn in_order(&self) -> impl Iterator<Item = &'a Object> + '_ {
        self.states.iter().map(|s| s.object)
    }

    pub fn certain_until(&self) -> u64 {
        self.certain_until
    }

    pub fn maybe_until(&self) -> u64 {
        self.maybe_until
    }
}

pub(crate) struct Timeline<'a> {
    pub producer: Id128,
    pub kind: ObjectKind,
    pub segments: Vec<Segment<'a>>,
}

pub(crate) struct At<'a> {
    pub presence: Presence,
    pub state: &'a Object,
    /// False when the state is the nearest one known and nothing proves it held at that moment.
    pub state_certain: bool,
}

impl<'a> Timeline<'a> {
    /// Whether the object was there at `t`, and what was known of it then.
    pub fn at(&self, t: u64) -> Option<At<'a>> {
        let covering: Vec<&Segment<'a>> = self.segments.iter().filter(|s| s.maybe_from <= t && t < s.maybe_until).collect();
        let presence = if covering.iter().any(|s| s.certain_from <= t && t <= s.certain_until) {
            Presence::Present
        } else if covering.is_empty() {
            return None;
        } else {
            Presence::Maybe
        };
        // The latest description at or before `t`, whichever run made it: a later run does not
        // know better than an earlier one what the earlier one saw.
        let states = || self.segments.iter().flat_map(|s| &s.states);
        match states().filter(|s| s.observed <= t).max_by_key(|s| s.observed) {
            Some(state) => Some(At { presence, state: state.object, state_certain: t <= state.certain_until }),
            // Alive before anyone looked. The first look is the nearest thing known.
            None => states().min_by_key(|s| s.observed).map(|state| At { presence, state: state.object, state_certain: false }),
        }
    }

    /// What was known of the object nearest to `t`, whether or not it was there then: the last
    /// description at or before `t`, or failing that the first one.
    pub fn nearest(&self, t: u64) -> Option<&'a Object> {
        let states = || self.segments.iter().flat_map(|s| &s.states);
        states().filter(|s| s.observed <= t).max_by_key(|s| s.observed).or_else(|| states().min_by_key(|s| s.observed)).map(|s| s.object)
    }

    /// Every description that could have held at `t`: the one observed last before it, and,
    /// when nothing confirms that one as far as `t`, the one observed next.
    pub fn feasible(&self, t: u64) -> Vec<&'a Object> {
        let states = || self.segments.iter().flat_map(|s| &s.states);
        let before = states().filter(|s| s.observed <= t).max_by_key(|s| s.observed);
        let mut out: Vec<&'a Object> = before.iter().map(|s| s.object).collect();
        if before.is_none_or(|s| s.certain_until < t)
            && let Some(after) = states().filter(|s| s.observed > t).min_by_key(|s| s.observed)
            && !out.contains(&after.object)
        {
            out.push(after.object);
        }
        out
    }

    /// Every description of the object, in no particular order.
    pub fn states(&self) -> impl Iterator<Item = &'a Object> + '_ {
        self.segments.iter().flat_map(|s| &s.states).map(|s| s.object)
    }

    pub fn first_state(&self) -> Option<&'a Object> {
        self.segments.iter().flat_map(|s| &s.states).min_by_key(|s| s.observed).map(|s| s.object)
    }
}

pub(crate) type Timelines<'a> = BTreeMap<(Id128, Id128), Timeline<'a>>;

pub(crate) fn timelines<'a>(streams: &Streams<'a>) -> (Timelines<'a>, Vec<Flag>) {
    let mut out: Timelines<'a> = BTreeMap::new();
    let mut flags = BTreeSet::new();
    for (index, epoch) in streams.epochs.iter().enumerate() {
        epoch_segments(index, epoch, &mut out, &mut flags);
    }
    clip_reused_pids(&mut out);
    (out, flags.into_iter().collect())
}

struct Open<'a> {
    kind: ObjectKind,
    scope: Scope,
    maybe_from: u64,
    certain_from: u64,
    /// The scan and sequence number of the last record that stated the object.
    last_scan: u64,
    last_seq: u64,
    born: Option<u64>,
    states: Vec<State<'a>>,
}

impl<'a> Open<'a> {
    /// Extends the current state by the whole scans, up to but not including `before`, that
    /// covered the object's scope and reported nothing about it.
    fn confirm_silently(&mut self, epoch: &Epoch, before: u64) {
        if let (Some(confirmed), Some(state)) = (epoch.silent_confirmation(&self.scope, self.last_scan, before, self.last_seq), self.states.last_mut()) {
            state.certain_until = state.certain_until.max(confirmed);
        }
    }

    fn close(self, epoch: usize, maybe_until: u64) -> Segment<'a> {
        let certain_until = self.states.last().map_or(self.certain_from, |s| s.certain_until).max(self.certain_from);
        Segment { epoch, maybe_from: self.maybe_from, certain_from: self.certain_from, certain_until, maybe_until: maybe_until.max(certain_until + 1), born: self.born, states: self.states }
    }
}

fn epoch_segments<'a>(index: usize, epoch: &Epoch<'a>, out: &mut Timelines<'a>, flags: &mut BTreeSet<Flag>) {
    let mut open: BTreeMap<Id128, Open<'a>> = BTreeMap::new();
    let mut done: Vec<(Id128, ObjectKind, Segment<'a>)> = Vec::new();
    let mut checkpoints = epoch.checkpoints.iter().filter(|c| c.whole).peekable();

    for record in &epoch.records {
        while let Some(c) = checkpoints.peek()
            && c.end_seq < record.seq
        {
            close_unrestated(index, epoch, c, &mut open, &mut done);
            checkpoints.next();
        }
        match &record.body {
            Body::Seen(seen) => {
                let id = seen.object.id(epoch.producer, epoch.id);
                let scan = epoch.scans.get(&seen.scan);
                // A restatement naming a scan from before reading began: the object was there at
                // that scan, which nothing read can date. It is known as of where reading began,
                // and certain only from what the scans after that confirm.
                let unread = seen.restated && seen.scan > 0 && scan.is_none() && epoch.read_from.is_some();
                // A sighting counts from the end of its scan. When the scan's record has not
                // arrived, from when the sighting itself was written.
                let observed = if unread { epoch.read_from.unwrap_or_default() } else { scan.map_or(epoch.time_of(record), |s| s.end) };
                // A missing record between two statements could have been anything about the object.
                let hole_between = |o: &Open| epoch.hole_after(o.last_seq).is_some_and(|h| h.from_seq < record.seq);
                // A file can be deleted and written again under its name. Across a hole, the
                // file seen afterwards is not known to be the one seen before.
                if seen.object.kind() == ObjectKind::SocketUnit
                    && open.get(&id).is_some_and(hole_between)
                    && let Some(o) = open.remove(&id)
                {
                    done.push((id, o.kind, o.close(index, observed)));
                }
                match open.get_mut(&id) {
                    Some(o) => {
                        let hole = hole_between(o);
                        o.confirm_silently(epoch, seen.scan);
                        match o.states.last_mut() {
                            // Seen again, unchanged, with every scan in between accounted for:
                            // the state held at least until this scan began.
                            Some(state) if unread && state.object == &seen.object => {}
                            Some(state) if state.object == &seen.object && !hole => state.certain_until = state.certain_until.max(scan.map_or(observed, |s| s.start)),
                            _ => o.states.push(State { observed, certain_until: observed, object: &seen.object }),
                        }
                        (o.last_scan, o.last_seq) = (seen.scan, record.seq);
                    }
                    None => {
                        let scope = seen.object.scope();
                        let since_last_look = epoch.absent_before(seen.scan, record.seq, &scope).unwrap_or(epoch.t_first);
                        let (certain_from, maybe_from, born) = match &seen.object {
                            // A process's key holds its start time, unless the tick could not
                            // tell two processes apart.
                            Object::Process(p) if !p.start_uncertain && epoch.t(p.start_boot_ns) <= observed => (epoch.t(p.start_boot_ns), epoch.t(p.start_boot_ns), Some(epoch.t(p.start_boot_ns))),
                            Object::Process(p) => {
                                if !p.start_uncertain {
                                    // It says it started after it was seen. Believe the sighting.
                                    flags.insert(Flag::ImpossibleStart { producer: epoch.producer, pid: p.key.pid });
                                }
                                (observed, since_last_look, None)
                            }
                            _ => (observed, since_last_look, None),
                        };
                        // Not dated by anything read: certain only as far as its birth, if that is known, until a scan confirms it.
                        let certain_until = if unread { certain_from.min(observed) } else { observed };
                        open.insert(id, Open { kind: seen.object.kind(), scope, maybe_from: maybe_from.min(certain_from), certain_from, last_scan: seen.scan, last_seq: record.seq, born, states: vec![State { observed, certain_until, object: &seen.object }] });
                    }
                }
            }
            Body::Unseen(unseen) => {
                // Absence is only what a scan says whose record has arrived and whose verdict
                // covers it: the object's own scope, or, for a socket, every process's open files.
                let Some(scan) = epoch.scans.get(&unseen.scan).filter(|s| s.complete_for(&unseen.scope)) else { continue };
                let fits = |o: &Open| o.kind == unseen.object && (o.scope == unseen.scope || (unseen.scope == Scope::OpenFiles && matches!(o.kind, ObjectKind::Listener | ObjectKind::Conn)));
                if !open.get(&unseen.id).is_some_and(fits) {
                    continue;
                }
                if let Some(mut o) = open.remove(&unseen.id) {
                    o.confirm_silently(epoch, unseen.scan);
                    // The agent names the last scan that had the object. With no record missing
                    // since its last statement, it was there and unchanged when that scan began,
                    // whatever else that scan could not list.
                    let nothing_missing = epoch.hole_after(o.last_seq).is_none_or(|h| h.from_seq > record.seq);
                    if nothing_missing
                        && unseen.last_seen_scan < unseen.scan
                        && let Some(last) = epoch.scans.get(&unseen.last_seen_scan)
                        && let Some(state) = o.states.last_mut()
                    {
                        state.certain_until = state.certain_until.max(last.start);
                    }
                    done.push((unseen.id, o.kind, o.close(index, scan.end)));
                }
            }
            _ => {}
        }
    }
    for c in checkpoints {
        close_unrestated(index, epoch, c, &mut open, &mut done);
    }
    // Still open at the end of the run: confirmed as far as the scans go, possible until the last record.
    for (id, mut o) in open {
        o.confirm_silently(epoch, u64::MAX);
        done.push((id, o.kind, o.close(index, epoch.t_last + 1)));
    }
    for (id, kind, segment) in done {
        out.entry((epoch.producer, id)).or_insert_with(|| Timeline { producer: epoch.producer, kind, segments: Vec::new() }).segments.push(segment);
    }
}

/// A whole checkpoint after a hole settles what the hole may have hidden: an object stated
/// before the hole and not restated ended somewhere between its last confirmation and the cut.
fn close_unrestated<'a>(index: usize, epoch: &Epoch<'a>, checkpoint: &Checkpoint, open: &mut BTreeMap<Id128, Open<'a>>, done: &mut Vec<(Id128, ObjectKind, Segment<'a>)>) {
    let Some(cut) = epoch.scans.get(&checkpoint.scan) else { return };
    let gone: Vec<Id128> = open
        .iter()
        .filter(|(id, o)| o.last_seq < checkpoint.begin_seq && !checkpoint.restated.contains(id))
        // With no hole in between, the agent has already reported every ending itself. With
        // one, the ending is what went missing: the agent drops an object from its picture
        // only when a scan that covered its scope did not have it, and a whole checkpoint is
        // that picture. Whether the checkpoint's own scan covered the scope does not matter.
        .filter(|(_, o)| epoch.hole_after(o.last_seq).is_some_and(|h| h.from_seq < checkpoint.begin_seq))
        .map(|(id, _)| *id)
        .collect();
    for id in gone {
        if let Some(mut o) = open.remove(&id) {
            o.confirm_silently(epoch, checkpoint.scan);
            done.push((id, o.kind, o.close(index, cut.end)));
        }
    }
}

/// Two processes with one PID in one boot cannot overlap. When the later one's start time can
/// be relied on, it is the latest the earlier one can have ended.
fn clip_reused_pids(timelines: &mut Timelines) {
    // By producer, boot and PID: each process that had the PID, with its start tick, its
    // start time when that can be relied on, and its place in `timelines`.
    type Incarnation = (u64, Option<u64>, (Id128, Id128));
    let mut by_pid: BTreeMap<(Id128, String, u32), Vec<Incarnation>> = BTreeMap::new();
    for (key, timeline) in timelines.iter() {
        if let Some(Object::Process(p)) = timeline.first_state() {
            // A start that cannot be relied on still leaves the first sighting: by then the
            // earlier holder of the PID had gone.
            let born = timeline.segments.iter().filter_map(|s| s.born).min().or_else(|| timeline.segments.iter().map(|s| s.certain_from).min());
            by_pid.entry((timeline.producer, p.key.boot_id.clone(), p.key.pid)).or_default().push((p.key.start_ticks, born, *key));
        }
    }
    for incarnations in by_pid.values_mut() {
        incarnations.sort();
        for pair in incarnations.windows(2) {
            let Some(next_born) = pair[1].1 else { continue };
            if let Some(timeline) = timelines.get_mut(&pair[0].2) {
                for s in &mut timeline.segments {
                    s.maybe_until = s.maybe_until.min(next_born);
                    s.certain_until = s.certain_until.min(next_born.saturating_sub(1));
                    for state in &mut s.states {
                        state.certain_until = state.certain_until.min(next_born.saturating_sub(1));
                    }
                }
                timeline.segments.retain(|s| s.maybe_from < s.maybe_until);
            }
        }
    }
}

//! One timed level: every burst on the timetable, what came of them, and whether the level counts.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;

use crate::burst::{BurstPlan, BurstResult, QueryRunner, run_burst};
use crate::query::{QueryClass, Truth};

/// A class needs this many answered queries before its percentiles mean anything.
pub const MIN_SAMPLES: usize = 50;
/// Frozen before any timed run: the share of planned rows that has to be acknowledged, the
/// longest a row may take to become visible at p99, and the most the driver may use of its CPUs.
pub const MIN_INGEST_SHARE: f64 = 0.99;
pub const MAX_FRESHNESS_P99_MS: f64 = 60_000.0;
pub const MAX_DRIVER_CPU_PCT: f64 = 80.0;
/// Live data may lag the clock by this much before the level stops counting: with less data
/// arriving than planned, queries would look faster than they are.
pub const MAX_INGEST_BEHIND_S: f64 = 5.0;

/// One burst of one investigation, with the time it started since the level began.
#[derive(Clone, Debug, PartialEq)]
pub struct BurstRecord {
    pub investigation: u32,
    pub start: Duration,
    pub result: BurstResult,
}

/// Rows of one signal over the level: what the timetable called for, what the loader sent, what
/// the engine acknowledged, and what a query could see afterwards.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct IngestStats {
    pub planned_rows: u64,
    pub sent_rows: u64,
    pub acked_rows: u64,
    pub visible_rows: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub enum CacheState {
    Cold,
    Warm,
    #[default]
    NotControlled,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LevelResult {
    pub concurrency: u32,
    /// Whether investigations started together or spread over the period.
    pub cohort: bool,
    pub bursts_attempted: u32,
    /// The most bursts that were under way at one moment.
    pub max_overlap: u32,
    pub queries_attempted: BTreeMap<QueryClass, u32>,
    pub queries_completed: BTreeMap<QueryClass, u32>,
    /// Latency from the scheduled time, per class. A class with too few answers has no entry.
    pub p50_ms: BTreeMap<QueryClass, f64>,
    pub p95_ms: BTreeMap<QueryClass, f64>,
    pub p99_ms: BTreeMap<QueryClass, f64>,
    /// How long queries waited for one of their investigation's slots, over all classes.
    pub queue_wait_p95_ms: Option<f64>,
    pub makespan_p50_s: Option<f64>,
    pub makespan_p95_s: Option<f64>,
    pub incorrect: u32,
    pub errors: u32,
    /// Up to five distinct error texts, so a limit of the engine can be told from a broken query.
    pub error_samples: Vec<String>,
    pub past_deadline: u32,
    pub ingest: BTreeMap<String, IngestStats>,
    pub freshness_p50_ms: f64,
    pub freshness_p99_ms: f64,
    /// The furthest live ingest fell behind the clock.
    pub ingest_behind_s: f64,
    /// Freshness markers that no query ever saw.
    pub markers_unseen: u64,
    /// Why live ingest stopped early, if it did.
    pub ingest_error: Option<String>,
    /// The runner's CPU as a share of the CPUs it is allowed.
    pub driver_cpu_pct: f64,
    pub engine_cpu_s: f64,
    /// Peak of the engine's anonymous memory, and of everything charged to its cgroup, which
    /// includes page cache.
    pub engine_anon_peak_bytes: u64,
    pub engine_cgroup_peak_bytes: u64,
    pub cache: CacheState,
    pub invalid_reasons: Vec<String>,
}

/// Runs every burst of a timetable at its time, whatever the earlier ones are doing, and waits
/// for all of them to end. Each query ends at its answer or its deadline, so this always returns.
pub async fn run_bursts<R: QueryRunner>(plan: &BurstPlan, runner: &R, truth: &Truth, timetable: &[(u32, Duration)], seed: u64) -> Vec<BurstRecord> {
    let began = Instant::now();
    let bursts = timetable.iter().enumerate().map(|(n, (investigation, start))| async move {
        tokio::time::sleep_until(began + *start).await;
        // Every burst has its own seed, fixed by its place in the timetable.
        let result = run_burst(plan, runner, truth, infr_sim::rng::mix(seed, 71, u64::from(*investigation), n as u64)).await;
        BurstRecord { investigation: *investigation, start: *start, result }
    });
    futures_util::future::join_all(bursts).await
}

/// Runs `rounds` rounds of `concurrency` bursts. The bursts of a round start together, and the
/// next round starts when all of them have ended. The engine is never asked for more than
/// `concurrency` investigations at once, so a slow engine shows as long bursts and not as a queue
/// that grows without end. This is the quick way to measure one engine. It does not offer two
/// engines the same work, which is what the timetable form is for.
pub async fn run_rounds<R: QueryRunner>(plan: &BurstPlan, runner: &R, truth: &Truth, concurrency: u32, rounds: u32, seed: u64) -> Vec<BurstRecord> {
    let began = Instant::now();
    let mut records = Vec::new();
    for round in 0..rounds {
        let start = began.elapsed();
        let bursts = (0..concurrency).map(|investigation| async move {
            let result = run_burst(plan, runner, truth, infr_sim::rng::mix(seed, 72, u64::from(investigation), u64::from(round))).await;
            BurstRecord { investigation, start, result }
        });
        records.extend(futures_util::future::join_all(bursts).await);
    }
    records
}

/// Nearest-rank percentile of sorted values.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((p / 100.0 * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1]
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

/// The query side of a level's result. Ingest, freshness and resource figures are filled in by
/// whoever measured them.
pub fn level_from(concurrency: u32, cohort: bool, plan: &BurstPlan, records: &[BurstRecord]) -> LevelResult {
    let mut r = LevelResult { concurrency, cohort, bursts_attempted: records.len() as u32, ..LevelResult::default() };
    let mut latencies: BTreeMap<QueryClass, Vec<f64>> = BTreeMap::new();
    let mut waits = Vec::new();
    for timing in records.iter().flat_map(|b| &b.result.timings) {
        *r.queries_attempted.entry(timing.class).or_default() += 1;
        r.past_deadline += u32::from(timing.past_deadline);
        r.errors += u32::from(timing.error.is_some());
        if let Some(error) = &timing.error
            && r.error_samples.len() < 5
            && !r.error_samples.contains(error)
        {
            r.error_samples.push(error.clone());
        }
        r.incorrect += u32::from(timing.done.is_some() && timing.error.is_none() && !timing.correct);
        if let Some(latency) = timing.latency() {
            *r.queries_completed.entry(timing.class).or_default() += 1;
            latencies.entry(timing.class).or_default().push(millis(latency));
        }
        if let Some(sent) = timing.sent {
            waits.push(millis(sent - timing.scheduled));
        }
    }
    for (class, mut values) in latencies {
        if values.len() < MIN_SAMPLES {
            continue;
        }
        values.sort_by(f64::total_cmp);
        r.p50_ms.insert(class, percentile(&values, 50.0));
        r.p95_ms.insert(class, percentile(&values, 95.0));
        r.p99_ms.insert(class, percentile(&values, 99.0));
    }
    waits.sort_by(f64::total_cmp);
    r.queue_wait_p95_ms = (!waits.is_empty()).then(|| percentile(&waits, 95.0));
    let mut makespans: Vec<f64> = records.iter().filter_map(|b| b.result.makespan).map(|d| d.as_secs_f64()).collect();
    makespans.sort_by(f64::total_cmp);
    if !makespans.is_empty() {
        r.makespan_p50_s = Some(percentile(&makespans, 50.0));
        r.makespan_p95_s = Some(percentile(&makespans, 95.0));
    }
    // A burst is under way from its start to its last answer, or for as long as its last query
    // could have stayed alive when one was abandoned.
    let longest = plan.window + plan.deadline;
    let mut edges: Vec<(Duration, i32)> = records.iter().flat_map(|b| [(b.start, 1), (b.start + b.result.makespan.unwrap_or(longest), -1)]).collect();
    edges.sort();
    let (mut now, mut most) = (0i32, 0i32);
    for (_, change) in edges {
        now += change;
        most = most.max(now);
    }
    r.max_overlap = most as u32;
    r.invalid_reasons = level_invalid_reasons(&r);
    r
}

/// Why a level does not count, one line per broken condition. Empty when it counts.
pub fn level_invalid_reasons(r: &LevelResult) -> Vec<String> {
    let mut reasons = Vec::new();
    if r.errors > 0 {
        reasons.push(format!("{} queries ended in an error", r.errors));
    }
    if r.incorrect > 0 {
        reasons.push(format!("{} queries returned an incorrect result", r.incorrect));
    }
    if r.past_deadline > 0 {
        reasons.push(format!("{} queries were not answered by their deadline", r.past_deadline));
    }
    if r.bursts_attempted == 0 {
        reasons.push("no investigation ran".to_string());
    }
    for (signal, ingest) in &r.ingest {
        let floor = |of: u64| (of as f64 * MIN_INGEST_SHARE).ceil() as u64;
        if ingest.planned_rows == 0 {
            reasons.push(format!("{signal}: no live rows were due while the level ran, so it says nothing about queries under ingest"));
        }
        if ingest.acked_rows < floor(ingest.planned_rows) {
            reasons.push(format!("{signal}: {} of {} planned rows were acknowledged, under 99 percent", ingest.acked_rows, ingest.planned_rows));
        }
        // The engine said it has these rows. Every one has to be there.
        if ingest.visible_rows < ingest.acked_rows {
            reasons.push(format!("{signal}: {} rows are visible to a query of {} acknowledged", ingest.visible_rows, ingest.acked_rows));
        }
        if ingest.visible_rows > ingest.acked_rows {
            reasons.push(format!("{signal}: {} rows are visible, more than the {} acknowledged, so something is stored twice", ingest.visible_rows, ingest.acked_rows));
        }
    }
    if r.ingest_behind_s > MAX_INGEST_BEHIND_S {
        reasons.push(format!("live ingest fell {:.1} s behind the clock", r.ingest_behind_s));
    }
    if r.markers_unseen > 0 {
        reasons.push(format!("{} freshness markers never became visible", r.markers_unseen));
    }
    if let Some(why) = &r.ingest_error {
        reasons.push(format!("live ingest stopped: {why}"));
    }
    if r.freshness_p99_ms > MAX_FRESHNESS_P99_MS {
        reasons.push(format!("ingest freshness p99 is {:.0} ms, over 60 seconds", r.freshness_p99_ms));
    }
    if r.driver_cpu_pct >= MAX_DRIVER_CPU_PCT {
        reasons.push(format!("the driver used {:.0} percent of its CPUs, so it may have held the engine back", r.driver_cpu_pct));
    }
    reasons
}

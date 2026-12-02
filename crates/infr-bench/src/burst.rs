//! One investigation's burst of queries, and the timetable that says when bursts start.
//!
//! The load is open: a burst starts when the timetable says, whether or not the engine has
//! finished the one before. A slow engine is therefore offered exactly the work a fast one is,
//! and falls behind where that can be seen.

use std::cell::Cell;
use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use infr_sim::rng::Rng;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::check::check;
use crate::query::{QueryCall, QueryClass, QueryOutcome, Truth, build};

/// Something that can answer a query: an engine, or a stand-in for one in tests.
pub trait QueryRunner {
    fn run(&self, call: &QueryCall) -> impl Future<Output = Result<QueryOutcome>>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct BurstPlan {
    /// How many queries of each class one burst holds.
    pub mix: Vec<(QueryClass, u32)>,
    /// Queries one investigation runs at a time.
    pub in_flight: usize,
    /// The queries of a burst are scheduled evenly across this much time.
    pub window: Duration,
    /// Time from one burst of an investigation to its next.
    pub period: Duration,
    /// A query not answered this long after its scheduled time is abandoned.
    pub deadline: Duration,
}

impl BurstPlan {
    /// 60 queries in 5 seconds, 8 at a time, every 20 seconds, with 30 seconds to answer.
    pub fn standard() -> BurstPlan {
        use QueryClass::*;
        BurstPlan {
            mix: vec![(Q1Changes, 4), (Q2PatternDiff, 8), (Q3AttrLift, 8), (Q4aTrace, 2), (Q4bRequestId, 2), (Q4cToken, 2), (Q5Neighbours, 10), (Q6Correlated, 8), (Q8mHistogram, 5), (Q8sSpans, 5), (Q9TopK, 6)],
            in_flight: 8,
            window: Duration::from_secs(5),
            period: Duration::from_secs(20),
            deadline: Duration::from_secs(30),
        }
    }

    pub fn queries(&self) -> u32 {
        self.mix.iter().map(|(_, n)| n).sum()
    }
}

/// When each investigation starts each of its bursts, as (investigation, time since the level
/// began), in time order. Investigations are spread evenly over one period, so with bursts of
/// a quarter of the period about a quarter of them overlap at any moment.
pub fn timetable(plan: &BurstPlan, concurrency: u32, level: Duration) -> Vec<(u32, Duration)> {
    let mut out = Vec::new();
    for investigation in 0..concurrency {
        let mut start = plan.period * investigation / concurrency.max(1);
        while start < level {
            out.push((investigation, start));
            start += plan.period;
        }
    }
    out.sort_by_key(|(investigation, start)| (*start, *investigation));
    out
}

/// The same amount of work with every investigation starting at the same moment, each period.
/// This is the case of `concurrency` investigations truly running together.
pub fn cohort_timetable(plan: &BurstPlan, concurrency: u32, level: Duration) -> Vec<(u32, Duration)> {
    let mut out = Vec::new();
    let mut start = Duration::ZERO;
    while start < level {
        out.extend((0..concurrency).map(|investigation| (investigation, start)));
        start += plan.period;
    }
    out
}

/// What happened to one query. Times are measured from the start of its burst.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryTiming {
    pub class: QueryClass,
    pub scheduled: Duration,
    /// When it got a slot and was sent. `None` if it never got one.
    pub sent: Option<Duration>,
    /// When its answer arrived. `None` if it was abandoned.
    pub done: Option<Duration>,
    pub correct: bool,
    pub error: Option<String>,
    pub past_deadline: bool,
    /// Rows the engine says it read, and the memory it says it used, when it answered.
    pub read_rows: u64,
    pub memory_bytes: u64,
}

impl QueryTiming {
    /// Latency as the investigator feels it: from the moment the query was due, so time spent
    /// waiting for a slot counts.
    pub fn latency(&self) -> Option<Duration> {
        self.done.map(|done| done - self.scheduled)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BurstResult {
    /// From the burst's start to its last answer. `None` when a query was abandoned.
    pub makespan: Option<Duration>,
    /// One entry per query, in scheduled order.
    pub timings: Vec<QueryTiming>,
}

/// Runs one burst. The classes come from the plan's mix in an order fixed by `seed`, and each
/// query's case is drawn with the same seed, so two engines given one seed get the same queries.
pub async fn run_burst<R: QueryRunner>(plan: &BurstPlan, runner: &R, truth: &Truth, seed: u64) -> BurstResult {
    let mut rng = Rng::new(seed);
    let mut classes: Vec<QueryClass> = plan.mix.iter().flat_map(|(class, n)| std::iter::repeat_n(*class, *n as usize)).collect();
    for i in (1..classes.len()).rev() {
        classes.swap(i, rng.below(i as u64 + 1) as usize);
    }
    let calls: Vec<QueryCall> = classes.iter().map(|class| build(*class, truth, &mut rng)).collect();

    let start = Instant::now();
    let slots = Semaphore::new(plan.in_flight.max(1));
    let n = calls.len().max(1) as u32;
    let queries = calls.iter().enumerate().map(|(k, call)| {
        let scheduled = plan.window * k as u32 / n;
        let slots = &slots;
        async move {
            tokio::time::sleep_until(start + scheduled).await;
            let sent = Cell::new(None);
            let answer = tokio::time::timeout_at(start + scheduled + plan.deadline, async {
                let _slot = slots.acquire().await;
                sent.set(Some(start.elapsed()));
                let outcome = runner.run(call).await;
                (outcome, start.elapsed())
            })
            .await;
            let mut timing = QueryTiming { class: call.class, scheduled, sent: sent.get(), done: None, correct: false, error: None, past_deadline: false, read_rows: 0, memory_bytes: 0 };
            match answer {
                Err(_) => timing.past_deadline = true,
                Ok((Err(e), done)) => {
                    timing.done = Some(done);
                    timing.error = Some(format!("{e:#}"));
                }
                Ok((Ok(outcome), done)) => {
                    timing.done = Some(done);
                    timing.correct = check(call, &outcome).is_ok();
                    timing.read_rows = outcome.read_rows;
                    timing.memory_bytes = outcome.memory_bytes;
                }
            }
            timing
        }
    });
    let timings = futures_util::future::join_all(queries).await;
    let makespan = timings.iter().map(|t| t.done).collect::<Option<Vec<_>>>().and_then(|done| done.into_iter().max());
    BurstResult { makespan, timings }
}

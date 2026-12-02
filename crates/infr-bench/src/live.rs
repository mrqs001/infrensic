//! Live ingest while a timed level runs.
//!
//! Data arrives at the pace of the clock: each second of wall time, one more second of the
//! profile's data is generated and sent. A marker sample goes in every five seconds, and a query
//! is repeated until it sees the marker, which measures how long a row takes to become visible.
//! If the engine is slower than the data, generation falls behind the clock, and the report says by how much.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use infr_sim::{Batch, Generator, SampleRow};
use tokio::time::Instant;

use crate::sink::{Backend, BatchingSink, batch_len, table_of};

const S: i64 = 1_000_000_000;
/// The series the markers are written to. No generated series has this number.
pub const MARKER_SERIES: u64 = u64::MAX - 7;
const MARKER_EVERY: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(250);
/// After the level ends, markers still unseen are waited for this long and no longer.
const LAST_MARKERS_WAIT: Duration = Duration::from_secs(10);

/// Asks the engine for the newest marker it can see, as milliseconds since the epoch. Zero when none.
pub trait MarkerProbe {
    fn latest_marker_ms(&self) -> impl Future<Output = Result<i64>>;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveReport {
    /// The data generated covers `[from_ns, to_ns)`.
    pub from_ns: i64,
    pub to_ns: i64,
    /// Rows generated and rows acknowledged, per table, markers included.
    pub generated: BTreeMap<String, u64>,
    pub acked: BTreeMap<String, u64>,
    pub markers: u64,
    /// For each marker a query saw: milliseconds from making it to seeing it.
    pub freshness_ms: Vec<f64>,
    /// Markers no query had seen when waiting stopped.
    pub markers_unseen: u64,
    /// The furthest generation fell behind the clock, in seconds.
    pub behind_s: f64,
    /// Why ingest ended early, if it did.
    pub error: Option<String>,
}

/// Generates and sends live data from `from_ns` until `stop` is set, then flushes.
pub async fn live_ingest<B: Backend, P: MarkerProbe>(generator: &mut Generator, from_ns: i64, sink: &mut BatchingSink<B>, probe: &P, stop: &Cell<bool>) -> LiveReport {
    let began = Instant::now();
    let acks_before = sink.ledger().acks().len();
    let mut report = LiveReport { from_ns, to_ns: from_ns, ..LiveReport::default() };
    let mut pending: VecDeque<(i64, Instant)> = VecDeque::new();
    let mut next_marker = Duration::ZERO;

    let outcome: Result<()> = async {
        loop {
            let stopping = stop.get();
            let elapsed = began.elapsed();
            // Every whole second that the clock has passed is generated, however late.
            let due = from_ns + elapsed.as_secs() as i64 * S;
            while report.to_ns < due {
                for batch in generator.tick(report.to_ns, report.to_ns + S) {
                    *report.generated.entry(table_of(&batch).to_string()).or_default() += batch_len(&batch);
                    sink.write(batch).await?;
                }
                report.to_ns += S;
                let behind = began.elapsed().as_secs_f64() - ((report.to_ns - from_ns) / S) as f64;
                report.behind_s = report.behind_s.max(behind);
            }
            if !stopping && elapsed >= next_marker {
                let ts_ms = (from_ns + elapsed.as_nanos() as i64) / 1_000_000;
                *report.generated.entry("metrics_samples".to_string()).or_default() += 1;
                sink.write(Batch::Samples(vec![SampleRow { series_id: MARKER_SERIES, ts_ms, value: 1.0 }])).await?;
                pending.push_back((ts_ms, Instant::now()));
                report.markers += 1;
                next_marker += MARKER_EVERY;
            }
            sink.flush_due().await?;
            see_markers(probe, &mut pending, &mut report.freshness_ms).await;
            if stopping {
                break;
            }
            tokio::time::sleep(STEP).await;
        }
        sink.flush().await
    }
    .await;
    report.error = outcome.err().map(|e| format!("{e:#}"));

    let give_up = Instant::now() + LAST_MARKERS_WAIT;
    while report.error.is_none() && !pending.is_empty() && Instant::now() < give_up {
        tokio::time::sleep(STEP).await;
        see_markers(probe, &mut pending, &mut report.freshness_ms).await;
    }
    report.markers_unseen = pending.len() as u64;
    for ack in &sink.ledger().acks()[acks_before..] {
        *report.acked.entry(ack.table.clone()).or_default() += ack.rows;
    }
    report
}

/// Asks once, and records every waiting marker that the answer covers.
async fn see_markers<P: MarkerProbe>(probe: &P, pending: &mut VecDeque<(i64, Instant)>, freshness_ms: &mut Vec<f64>) {
    let Ok(latest) = probe.latest_marker_ms().await else { return };
    while let Some((ts_ms, made)) = pending.front().copied() {
        if ts_ms > latest {
            break;
        }
        freshness_ms.push(made.elapsed().as_secs_f64() * 1_000.0);
        pending.pop_front();
    }
}

/// Where a run's live data starts: the first whole second after the load and after every row
/// already stored, markers included. A run counts the rows from this point on as its own, so a
/// row an earlier run stored at or after it would be counted twice.
pub fn resume_after(loaded_until_ns: i64, latest_row_ns: &[i64]) -> i64 {
    latest_row_ns.iter().fold(loaded_until_ns, |at, latest| at.max((latest / S + 1) * S))
}

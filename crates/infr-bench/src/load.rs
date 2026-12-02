//! Loading generated history into an engine.

use std::time::{Duration, Instant};

use anyhow::Result;
use infr_sim::Generator;

use crate::accumulate::Accumulator;
use crate::preflight::{Host, MIN_FREE_DISK};
use crate::sink::{Backend, BatchingSink};

const S: i64 = 1_000_000_000;
/// History is generated and sent this much at a time. It bounds how many rows are in memory.
const TICK_NS: i64 = 60 * S;

#[derive(Clone, Debug, PartialEq)]
pub struct BackfillOutcome {
    /// Everything before this moment was generated and acknowledged.
    pub loaded_until_ns: i64,
    /// Why the load stopped early, if it did. A result with this set is never used.
    pub aborted: Option<String>,
}

/// Generates `[from_ns, to_ns)`, a minute at a time, and sends it through the sink. Every batch
/// also goes past the accumulator, which works out the expected answers. Free disk space is
/// checked every `check_every`. Below the floor the generator stops, what was generated is
/// flushed, and the outcome says why.
pub async fn backfill<B: Backend>(
    generator: &mut Generator,
    from_ns: i64,
    to_ns: i64,
    sink: &mut BatchingSink<B>,
    accumulator: &mut Accumulator,
    host: &dyn Host,
    check_every: Duration,
) -> Result<BackfillOutcome> {
    for batch in generator.catalogue() {
        accumulator.push(&batch);
        sink.write(batch).await?;
    }
    let mut last_check = Instant::now();
    let mut at = from_ns;
    let mut aborted = None;
    while at < to_ns {
        if last_check.elapsed() >= check_every {
            last_check = Instant::now();
            let free = host.free_bytes();
            if free < MIN_FREE_DISK {
                aborted = Some(format!("free space fell to {} GiB, under the 50 that have to stay free", free >> 30));
                break;
            }
        }
        let next = (at + TICK_NS).min(to_ns);
        for batch in generator.tick(at, next) {
            accumulator.push(&batch);
            sink.write(batch).await?;
        }
        sink.flush_due().await?;
        at = next;
    }
    sink.flush().await?;
    Ok(BackfillOutcome { loaded_until_ns: at, aborted })
}

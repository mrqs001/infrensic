//! Batching, retries and acknowledgement bookkeeping, the same for every engine.

pub mod clickhouse;
mod ledger;

use std::time::Duration;

use anyhow::{Result, bail};
use infr_sim::{Batch, SampleRow};
use tokio::time::Instant;

pub use ledger::{Ack, Ledger};

/// Why an insert did not go through.
#[derive(Clone, Debug, PartialEq)]
pub enum InsertError {
    /// The engine refused the batch and stored nothing, for example with too many parts.
    Rejected(String),
    /// No answer arrived. The engine may or may not have stored the batch.
    Timeout,
    /// Retrying cannot help.
    Fatal(String),
}

/// One engine's way of storing a batch. `token` identifies the batch, so an engine that
/// supports it can drop a batch it has already stored.
pub trait Backend {
    fn insert(&self, token: &str, batch: &Batch) -> impl Future<Output = Result<(), InsertError>>;
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct SinkStats {
    pub rows: u64,
    pub inserts: u64,
    pub rejected: u64,
    pub retries: u64,
    /// Inserts that were sent again when the engine's deduplication had not been shown to work.
    /// A load with any of these may hold duplicates and is not valid.
    pub ambiguous: u64,
}

#[derive(Clone, Debug)]
pub struct SinkConfig {
    /// A signal is sent once this many of its rows are waiting.
    pub max_rows: u64,
    /// A signal with fewer rows is sent once its oldest row has waited this long.
    pub max_period: Duration,
    /// Whether the engine has been shown to drop a batch sent twice with one token.
    pub dedup_verified: bool,
}

const MAX_RETRIES: u32 = 5;
const FIRST_BACKOFF: Duration = Duration::from_millis(500);

pub fn batch_len(batch: &Batch) -> u64 {
    (match batch {
        Batch::Series(r) => r.len(),
        Batch::Samples(r) => r.len(),
        Batch::Templates(r) => r.len(),
        Batch::Logs(r) => r.len(),
        Batch::PatternCounts(r) => r.len(),
        Batch::Spans(r) => r.len(),
        Batch::Flows(r) => r.len(),
        Batch::Changes(r) => r.len(),
        Batch::EdgeEvents(r) => r.len(),
        Batch::EntityEvents(r) => r.len(),
    }) as u64
}

/// The table a batch goes to. Also the name used in the ledger and in results.
pub fn table_of(batch: &Batch) -> &'static str {
    match batch {
        Batch::Series(_) => "metrics_series",
        Batch::Samples(_) => "metrics_samples",
        Batch::Templates(_) => "templates",
        Batch::Logs(_) => "logs",
        Batch::PatternCounts(_) => "pattern_counts_1m",
        Batch::Spans(_) => "spans",
        Batch::Flows(_) => "flows_1m",
        Batch::Changes(_) => "changes",
        Batch::EdgeEvents(_) => "edge_events",
        Batch::EntityEvents(_) => "entity_events",
    }
}

fn slot(batch: &Batch) -> usize {
    match batch {
        Batch::Series(_) => 0,
        Batch::Samples(_) => 1,
        Batch::Templates(_) => 2,
        Batch::Logs(_) => 3,
        Batch::PatternCounts(_) => 4,
        Batch::Spans(_) => 5,
        Batch::Flows(_) => 6,
        Batch::Changes(_) => 7,
        Batch::EdgeEvents(_) => 8,
        Batch::EntityEvents(_) => 9,
    }
}
const SLOTS: usize = 10;
/// Table names by slot.
const TABLES: [&str; SLOTS] =
    ["metrics_series", "metrics_samples", "templates", "logs", "pattern_counts_1m", "spans", "flows_1m", "changes", "edge_events", "entity_events"];

/// Earliest and latest row time in nanoseconds. Zero for rows that carry no time.
pub fn time_range(batch: &Batch) -> (i64, i64) {
    fn range(times: impl Iterator<Item = i64>) -> (i64, i64) {
        times.fold(None, |acc: Option<(i64, i64)>, t| Some(acc.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))))).unwrap_or((0, 0))
    }
    const S: i64 = 1_000_000_000;
    match batch {
        Batch::Samples(r) => range(r.iter().map(|x| x.ts_ms * 1_000_000)),
        Batch::Logs(r) => range(r.iter().map(|x| x.ts_ns)),
        Batch::PatternCounts(r) => range(r.iter().map(|x| x.minute_s * S)),
        Batch::Spans(r) => range(r.iter().map(|x| x.ts_ns)),
        Batch::Flows(r) => range(r.iter().map(|x| x.minute_s * S)),
        Batch::Changes(r) => range(r.iter().map(|x| x.ts_ns)),
        Batch::EdgeEvents(r) => range(r.iter().map(|x| x.recorded_ns)),
        Batch::EntityEvents(r) => range(r.iter().map(|x| x.recorded_ns)),
        Batch::Series(_) | Batch::Templates(_) => (0, 0),
    }
}

/// A fingerprint of a batch's content: its table, its size and a hash over every field of
/// every row. It depends on the rows alone and not on when they are sent.
pub fn batch_token(batch: &Batch) -> String {
    struct Fnv(u64);
    impl Fnv {
        fn bytes(&mut self, b: &[u8]) {
            for x in b {
                self.0 = (self.0 ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3);
            }
            self.0 = (self.0 ^ 0xff).wrapping_mul(0x0100_0000_01b3); // field separator
        }
        fn u(&mut self, v: u64) {
            self.bytes(&v.to_le_bytes());
        }
        /// Every field of a row, through its debug form. A field added to a row type later is
        /// covered without anyone having to remember this function.
        fn rows<T: std::fmt::Debug>(&mut self, rows: &[T]) {
            use std::fmt::Write;
            let mut text = String::new();
            for row in rows {
                text.clear();
                let _ = write!(text, "{row:?}");
                self.bytes(text.as_bytes());
            }
        }
    }
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    match batch {
        // Samples are most of the rows, and have three fields, so they are hashed directly.
        Batch::Samples(r) => r.iter().for_each(|x| {
            let SampleRow { series_id, ts_ms, value } = x;
            h.u(*series_id);
            h.u(*ts_ms as u64);
            h.u(value.to_bits());
        }),
        Batch::Series(r) => h.rows(r),
        Batch::Templates(r) => h.rows(r),
        Batch::Logs(r) => h.rows(r),
        Batch::PatternCounts(r) => h.rows(r),
        Batch::Spans(r) => h.rows(r),
        Batch::Flows(r) => h.rows(r),
        Batch::Changes(r) => h.rows(r),
        Batch::EdgeEvents(r) => h.rows(r),
        Batch::EntityEvents(r) => h.rows(r),
    }
    format!("{}-{}-{:016x}", table_of(batch), batch_len(batch), h.0)
}

/// Moves the rows of `more` onto the end of `into`. Both must be the same signal.
fn append(into: &mut Batch, more: Batch) {
    match (into, more) {
        (Batch::Series(a), Batch::Series(b)) => a.extend(b),
        (Batch::Samples(a), Batch::Samples(b)) => a.extend(b),
        (Batch::Templates(a), Batch::Templates(b)) => a.extend(b),
        (Batch::Logs(a), Batch::Logs(b)) => a.extend(b),
        (Batch::PatternCounts(a), Batch::PatternCounts(b)) => a.extend(b),
        (Batch::Spans(a), Batch::Spans(b)) => a.extend(b),
        (Batch::Flows(a), Batch::Flows(b)) => a.extend(b),
        (Batch::Changes(a), Batch::Changes(b)) => a.extend(b),
        (Batch::EdgeEvents(a), Batch::EdgeEvents(b)) => a.extend(b),
        (Batch::EntityEvents(a), Batch::EntityEvents(b)) => a.extend(b),
        _ => unreachable!("rows of two different signals share a slot"),
    }
}

/// Cuts a batch into pieces of `n` rows, in order. The last piece may be shorter. Every row is
/// moved once.
fn pieces(batch: Batch, n: usize) -> Vec<Batch> {
    fn cut<T>(rows: Vec<T>, n: usize) -> Vec<Vec<T>> {
        let mut rows = rows.into_iter();
        let mut out = Vec::new();
        loop {
            let piece: Vec<T> = rows.by_ref().take(n).collect();
            if piece.is_empty() {
                return out;
            }
            out.push(piece);
        }
    }
    match batch {
        Batch::Series(r) => cut(r, n).into_iter().map(Batch::Series).collect(),
        Batch::Samples(r) => cut(r, n).into_iter().map(Batch::Samples).collect(),
        Batch::Templates(r) => cut(r, n).into_iter().map(Batch::Templates).collect(),
        Batch::Logs(r) => cut(r, n).into_iter().map(Batch::Logs).collect(),
        Batch::PatternCounts(r) => cut(r, n).into_iter().map(Batch::PatternCounts).collect(),
        Batch::Spans(r) => cut(r, n).into_iter().map(Batch::Spans).collect(),
        Batch::Flows(r) => cut(r, n).into_iter().map(Batch::Flows).collect(),
        Batch::Changes(r) => cut(r, n).into_iter().map(Batch::Changes).collect(),
        Batch::EdgeEvents(r) => cut(r, n).into_iter().map(Batch::EdgeEvents).collect(),
        Batch::EntityEvents(r) => cut(r, n).into_iter().map(Batch::EntityEvents).collect(),
    }
}

/// Collects rows per signal and sends them in large inserts. Nothing is inserted row by row.
pub struct BatchingSink<B: Backend> {
    backend: B,
    ledger: Ledger,
    config: SinkConfig,
    stats: SinkStats,
    /// Rows waiting per signal, and when the oldest of them arrived.
    waiting: [Option<(Batch, Instant)>; SLOTS],
    /// How many batches of each signal have been sent or are being sent. Part of the token, so
    /// two batches with the same rows are still two batches.
    sequence: [u64; SLOTS],
    /// Set once a batch could not be stored. Its rows are gone, so the load is no longer complete.
    lost: Option<String>,
    /// Names the load in every token, so two loads into one engine never share a token.
    run: String,
}

impl<B: Backend> BatchingSink<B> {
    pub fn new(backend: B, ledger: Ledger, config: SinkConfig) -> Result<Self> {
        if config.max_rows == 0 {
            bail!("a batch needs room for at least one row");
        }
        Ok(BatchingSink { backend, ledger, config, stats: SinkStats::default(), waiting: Default::default(), sequence: [0; SLOTS], lost: None, run: String::new() })
    }

    /// Names this load. An engine deduplicates by token across everything written to a table,
    /// so two loads that send the same rows, for two tenants or on two days, need tokens that
    /// differ. A load that resumes after a crash uses the name it had.
    pub fn for_run(mut self, run: &str) -> Self {
        self.run = run.to_string();
        self
    }

    /// Continues a load that stopped. `acked` is what the earlier run's ledger holds. Each signal's
    /// next batch gets the number after its last acknowledged one, so a batch that was sent and
    /// never acknowledged is sent again under the token it had, and the engine can recognise it.
    /// That only holds when the rows are cut into batches the same way as before.
    pub fn resume_after(&mut self, acked: &[Ack]) {
        for ack in acked {
            if let Some(i) = TABLES.iter().position(|t| *t == ack.table) {
                self.sequence[i] += 1;
            }
        }
    }

    fn check_not_lost(&self) -> Result<()> {
        match &self.lost {
            Some(why) => bail!("the sink lost a batch earlier and cannot continue: {why}"),
            None => Ok(()),
        }
    }

    pub fn stats(&self) -> SinkStats {
        self.stats.clone()
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub async fn write(&mut self, batch: Batch) -> Result<()> {
        self.check_not_lost()?;
        if batch_len(&batch) == 0 {
            return Ok(());
        }
        let i = slot(&batch);
        match &mut self.waiting[i] {
            Some((held, _)) => append(held, batch),
            empty => *empty = Some((batch, Instant::now())),
        }
        // Send every full batch, then whatever has waited long enough. The waiting rows are cut
        // into batches in one pass, so a very large write costs time in proportion to its size.
        if self.waiting[i].as_ref().is_some_and(|(b, _)| batch_len(b) >= self.config.max_rows) {
            let (held, _) = self.waiting[i].take().expect("checked above");
            for piece in pieces(held, self.config.max_rows as usize) {
                if batch_len(&piece) < self.config.max_rows {
                    self.waiting[i] = Some((piece, Instant::now()));
                } else {
                    self.send(piece).await?;
                }
            }
        }
        self.flush_due().await
    }

    /// Sends every signal whose oldest waiting row has waited the full period. `write` does this
    /// too. A loader calls it on a timer, so a signal that has gone quiet is not left waiting.
    pub async fn flush_due(&mut self) -> Result<()> {
        self.check_not_lost()?;
        for j in 0..SLOTS {
            if self.waiting[j].as_ref().is_some_and(|(_, since)| since.elapsed() >= self.config.max_period)
                && let Some((held, _)) = self.waiting[j].take()
            {
                self.send(held).await?;
            }
        }
        Ok(())
    }

    /// Sends everything that is waiting.
    pub async fn flush(&mut self) -> Result<()> {
        self.check_not_lost()?;
        for j in 0..SLOTS {
            if let Some((held, _)) = self.waiting[j].take() {
                self.send(held).await?;
            }
        }
        Ok(())
    }

    async fn send(&mut self, batch: Batch) -> Result<()> {
        // The rows have left the queue. Until the engine has them, the sink counts them as lost,
        // so a caller that drops this future half way cannot carry on as if they were stored.
        self.lost = Some("a send was interrupted before the engine acknowledged it".to_string());
        let result = self.send_with_retries(batch).await;
        self.lost = result.as_ref().err().map(|e| format!("{e:#}"));
        result
    }

    async fn send_with_retries(&mut self, batch: Batch) -> Result<()> {
        let i = slot(&batch);
        let token = match self.run.as_str() {
            "" => format!("{:08}-{}", self.sequence[i], batch_token(&batch)),
            run => format!("{run}-{:08}-{}", self.sequence[i], batch_token(&batch)),
        };
        self.sequence[i] += 1;
        let mut backoff = FIRST_BACKOFF;
        let mut attempt = 0;
        loop {
            match self.backend.insert(&token, &batch).await {
                Ok(()) => break,
                Err(InsertError::Fatal(e)) => bail!("insert into {} failed: {e}", table_of(&batch)),
                Err(error) => {
                    if matches!(error, InsertError::Rejected(_)) {
                        self.stats.rejected += 1;
                    }
                    // The engine may have stored the batch, or part of it: even a refusal can come
                    // from a rollup after the table itself took the rows. Sending again is only
                    // safe if the engine is known to drop a repeat of the same token.
                    if !self.config.dedup_verified {
                        self.stats.ambiguous += 1;
                    }
                    if attempt == MAX_RETRIES {
                        bail!("insert into {} failed after {MAX_RETRIES} retries: {error:?}", table_of(&batch));
                    }
                    attempt += 1;
                    self.stats.retries += 1;
                    tokio::time::sleep(backoff).await;
                    backoff *= 2;
                }
            }
        }
        let (min_ts_ns, max_ts_ns) = time_range(&batch);
        self.stats.rows += batch_len(&batch);
        self.stats.inserts += 1;
        self.ledger.append(&Ack { table: table_of(&batch).to_string(), token, rows: batch_len(&batch), min_ts_ns, max_ts_ns })?;
        Ok(())
    }
}

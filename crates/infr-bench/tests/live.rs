//! Live ingest during a timed level, with the clock under the test's control.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use infr_bench::live::{MARKER_SERIES, MarkerProbe, live_ingest};
use infr_bench::sink::{Backend, BatchingSink, InsertError, Ledger, SinkConfig, batch_len};
use infr_sim::{Batch, Fleet, Generator, Profile};

const T0: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;

/// Stores after a fixed delay, and remembers the latest marker it stored and every sample time.
struct Store {
    delay: Duration,
    rows: AtomicU64,
    marker_ms: AtomicI64,
    sample_times_ms: Mutex<Vec<i64>>,
}

impl Store {
    fn taking(delay: Duration) -> Store {
        Store { delay, rows: AtomicU64::new(0), marker_ms: AtomicI64::new(0), sample_times_ms: Mutex::default() }
    }
}

impl Backend for &Store {
    async fn insert(&self, _: &str, batch: &Batch) -> Result<(), InsertError> {
        tokio::time::sleep(self.delay).await;
        self.rows.fetch_add(batch_len(batch), Ordering::SeqCst);
        if let Batch::Samples(rows) = batch {
            for row in rows {
                if row.series_id == MARKER_SERIES {
                    self.marker_ms.fetch_max(row.ts_ms, Ordering::SeqCst);
                } else {
                    self.sample_times_ms.lock().unwrap().push(row.ts_ms);
                }
            }
        }
        Ok(())
    }
}

impl MarkerProbe for &Store {
    async fn latest_marker_ms(&self) -> Result<i64> {
        Ok(self.marker_ms.load(Ordering::SeqCst))
    }
}

fn generator() -> Generator {
    let profile = Profile::tiny();
    Generator::new(Fleet::generate(&profile, 42, T0), profile, 42, T0)
}

async fn ingest_for(store: &Store, seconds: u64) -> infr_bench::live::LiveReport {
    let mut generator = generator();
    let config = SinkConfig { max_rows: 50_000, max_period: Duration::from_secs(1), dedup_verified: true };
    let mut sink = BatchingSink::new(store, Ledger::in_memory(), config).unwrap();
    let from = T0 + 3_600 * S;
    let stop = Cell::new(false);
    let (report, ()) = tokio::join!(live_ingest(&mut generator, from, &mut sink, &store, &stop), async {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        stop.set(true);
    });
    report
}

#[tokio::test(start_paused = true)]
async fn rows_are_generated_at_the_pace_of_the_clock_and_all_of_them_are_acknowledged() {
    let store = Store::taking(Duration::from_millis(20));
    let report = ingest_for(&store, 30).await;
    assert_eq!(report.from_ns, T0 + 3_600 * S);
    // Thirty seconds of wall time is thirty seconds of data, to the second.
    assert_eq!((report.to_ns - report.from_ns) / S, 30);
    let times = store.sample_times_ms.lock().unwrap();
    let (first, last) = (*times.iter().min().unwrap(), *times.iter().max().unwrap());
    assert!(first >= report.from_ns / 1_000_000 && last < report.to_ns / 1_000_000, "{first} {last}");
    // tiny has 2,000 series scraped every 15 s: two scrapes of each in 30 s.
    assert_eq!(report.generated["metrics_samples"], 4_000 + report.markers);
    assert_eq!(report.acked, report.generated);
    assert_eq!(store.rows.load(Ordering::SeqCst), report.generated.values().sum::<u64>());
    assert!(report.behind_s < 1.5, "{} s behind", report.behind_s);
    assert_eq!(report.error, None);
}

#[tokio::test(start_paused = true)]
async fn freshness_is_the_time_from_a_marker_being_made_to_a_query_seeing_it() {
    // Every insert takes 2 seconds, and a batch waits up to 1 second before it is sent.
    let store = Store::taking(Duration::from_secs(2));
    let report = ingest_for(&store, 60).await;
    // The sink sends one signal after another, so a marker can wait behind several slow inserts.
    assert!(report.markers >= 4, "{} markers in a minute", report.markers);
    assert!(report.freshness_ms.len() >= 3, "{:?}", report.freshness_ms);
    assert!(report.freshness_ms.iter().all(|ms| (2_000.0..=20_000.0).contains(ms)), "{:?}", report.freshness_ms);
    assert_eq!(report.markers, report.freshness_ms.len() as u64 + report.markers_unseen);
}

#[tokio::test(start_paused = true)]
async fn a_store_slower_than_the_data_shows_as_ingest_falling_behind() {
    let store = Store::taking(Duration::from_secs(8));
    let report = ingest_for(&store, 60).await;
    assert!(report.behind_s > 10.0, "{} s behind", report.behind_s);
    // What was generated is still all acknowledged in the end: slow, not lossy.
    assert_eq!(report.acked, report.generated);
}

#[tokio::test(start_paused = true)]
async fn a_failing_store_ends_ingest_with_the_reason_and_not_with_a_panic() {
    struct Refusing;
    impl Backend for &Refusing {
        async fn insert(&self, _: &str, _: &Batch) -> Result<(), InsertError> {
            Err(InsertError::Fatal("table is gone".into()))
        }
    }
    impl MarkerProbe for &Refusing {
        async fn latest_marker_ms(&self) -> Result<i64> {
            Ok(0)
        }
    }
    let mut generator = generator();
    let config = SinkConfig { max_rows: 50_000, max_period: Duration::from_secs(1), dedup_verified: true };
    let backend = Refusing;
    let mut sink = BatchingSink::new(&backend, Ledger::in_memory(), config).unwrap();
    let stop = Cell::new(false);
    let probe = &backend;
    let (report, ()) = tokio::join!(live_ingest(&mut generator, T0 + 3_600 * S, &mut sink, &probe, &stop), async {
        tokio::time::sleep(Duration::from_secs(20)).await;
        stop.set(true);
    });
    assert!(report.error.as_deref().unwrap().contains("table is gone"), "{:?}", report.error);
}

#[tokio::test]
async fn the_next_run_resumes_after_the_newest_stored_row_and_a_marker_is_one() {
    // Stopped inside its first second, a run has generated nothing and stored one marker,
    // which is newer than everything the run generated.
    let store = Store::taking(Duration::ZERO);
    let first = ingest_for(&store, 0).await;
    let marker_ns = store.marker_ms.load(Ordering::SeqCst) * 1_000_000;
    assert!(first.markers == 1 && marker_ns >= first.to_ns, "marker at {marker_ns}, generated until {}", first.to_ns);

    let next = infr_bench::live::resume_after(first.to_ns, &[marker_ns]);
    assert!(next > marker_ns, "the next run would count the marker at {marker_ns} as its own from {next}");
    assert_eq!(next % S, 0, "live data is generated in whole seconds");
    // With nothing newer than the load, live data starts where the load ended.
    assert_eq!(infr_bench::live::resume_after(first.to_ns, &[first.to_ns - 1, 0]), first.to_ns);
}

use std::sync::Mutex;
use std::time::Duration;

use infr_bench::sink::*;
use infr_sim::{Batch, FlowRow, SampleRow};

fn samples(n: u64) -> Batch {
    Batch::Samples((0..n).map(|i| SampleRow { series_id: i, ts_ms: 1_000 + i as i64, value: i as f64 }).collect())
}

/// A backend that fails a set number of times before accepting, and remembers every token it saw.
struct Flaky {
    failures: Mutex<Vec<InsertError>>,
    tokens: Mutex<Vec<String>>,
    accepted_rows: Mutex<u64>,
}

impl Flaky {
    fn failing(n: usize, error: InsertError) -> Flaky {
        Flaky { failures: Mutex::new(vec![error; n]), tokens: Mutex::default(), accepted_rows: Mutex::default() }
    }
}

impl Backend for &Flaky {
    async fn insert(&self, token: &str, batch: &Batch) -> Result<(), InsertError> {
        self.tokens.lock().unwrap().push(token.to_string());
        if let Some(e) = self.failures.lock().unwrap().pop() {
            return Err(e);
        }
        *self.accepted_rows.lock().unwrap() += batch_len(batch);
        Ok(())
    }
}

fn rejected() -> InsertError {
    InsertError::Rejected("Code: 252. DB::Exception: Too many parts".into())
}

fn sink(backend: &Flaky, dedup_verified: bool) -> BatchingSink<&Flaky> {
    BatchingSink::new(backend, Ledger::in_memory(), SinkConfig { max_rows: 50_000, max_period: Duration::from_secs(1), dedup_verified }).unwrap()
}

#[tokio::test(start_paused = true)]
async fn rejected_insert_is_retried_and_counted() {
    let backend = Flaky::failing(2, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    s.flush().await.unwrap();
    assert_eq!((s.stats().rejected, s.stats().retries, s.stats().rows, s.stats().inserts), (2, 2, 10, 1));
}

#[tokio::test(start_paused = true)]
async fn sixth_failure_is_an_error_not_a_silent_drop() {
    let backend = Flaky::failing(6, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    assert!(s.flush().await.is_err());
    assert_eq!((s.stats().rows, *backend.accepted_rows.lock().unwrap()), (0, 0));
    assert!(s.ledger().acks().is_empty(), "a batch that was never acknowledged is not in the ledger");
}

#[tokio::test(start_paused = true)]
async fn retry_after_a_timeout_reuses_the_same_token() {
    let backend = Flaky::failing(1, InsertError::Timeout);
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    s.flush().await.unwrap();
    let tokens = backend.tokens.lock().unwrap().clone();
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], tokens[1]);
    assert_eq!(s.stats().ambiguous, 0, "with verified deduplication a repeated batch is safe");
}

#[tokio::test(start_paused = true)]
async fn timeout_without_verified_deduplication_is_counted_as_ambiguous() {
    let backend = Flaky::failing(1, InsertError::Timeout);
    let mut s = sink(&backend, false);
    s.write(samples(10)).await.unwrap();
    s.flush().await.unwrap();
    assert_eq!(s.stats().ambiguous, 1);
}

#[tokio::test(start_paused = true)]
async fn acknowledged_batch_is_in_the_ledger_with_its_time_range() {
    let backend = Flaky::failing(0, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    s.flush().await.unwrap();
    let acks = s.ledger().acks();
    assert_eq!(acks.len(), 1);
    assert_eq!((acks[0].table.as_str(), acks[0].rows), ("metrics_samples", 10));
    assert_eq!((acks[0].min_ts_ns, acks[0].max_ts_ns), (1_000_000_000, 1_009_000_000));
}

#[tokio::test(start_paused = true)]
async fn rows_are_batched_up_to_the_row_limit() {
    let backend = Flaky::failing(0, rejected());
    let mut s = BatchingSink::new(&backend, Ledger::in_memory(), SinkConfig { max_rows: 100, max_period: Duration::from_secs(3600), dedup_verified: true }).unwrap();
    for _ in 0..25 {
        s.write(samples(10)).await.unwrap(); // 250 rows in small pieces
    }
    assert_eq!(s.stats().inserts, 2, "two full batches of 100 are sent, 50 rows wait");
    s.flush().await.unwrap();
    assert_eq!((s.stats().inserts, s.stats().rows), (3, 250));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_signal_is_flushed_when_its_period_is_up() {
    let backend = Flaky::failing(0, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    assert_eq!(s.stats().inserts, 0);
    tokio::time::advance(Duration::from_millis(1_100)).await;
    s.write(samples(1)).await.unwrap();
    assert_eq!((s.stats().inserts, s.stats().rows), (1, 11));
}

#[test]
fn token_depends_on_the_rows_and_not_on_when_they_are_sent() {
    assert_eq!(batch_token(&samples(10)), batch_token(&samples(10)));
    assert_ne!(batch_token(&samples(10)), batch_token(&samples(11)));
    let mut changed = samples(10);
    if let Batch::Samples(rows) = &mut changed {
        rows[3].value = 99.0;
    }
    assert_ne!(batch_token(&samples(10)), batch_token(&changed));
}

#[test]
fn ledger_survives_a_reopen() {
    let dir = std::env::temp_dir().join(format!("infr-ledger-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("acks.jsonl");
    let _ = std::fs::remove_file(&path);
    let mut ledger = Ledger::create(&path).unwrap();
    ledger.append(&Ack { table: "logs".into(), token: "t1".into(), rows: 5, min_ts_ns: 1, max_ts_ns: 2 }).unwrap();
    drop(ledger);
    assert_eq!(Ledger::read(&path).unwrap(), vec![Ack { table: "logs".into(), token: "t1".into(), rows: 5, min_ts_ns: 1, max_ts_ns: 2 }]);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn flow(port: u16, errors: u64) -> Batch {
    Batch::Flows(vec![FlowRow { minute_s: 60, src_entity: 1, dst_entity: 2, port, bytes: 1_000, conns: 3, errors }])
}

#[test]
fn token_changes_with_any_field_of_any_row() {
    // Two flows that differ only in the port, or only in the error count, are different rows.
    assert_ne!(batch_token(&flow(80, 0)), batch_token(&flow(443, 0)));
    assert_ne!(batch_token(&flow(80, 0)), batch_token(&flow(80, 1)));
    assert_eq!(batch_token(&flow(80, 0)), batch_token(&flow(80, 0)));
}

#[tokio::test(start_paused = true)]
async fn two_batches_with_the_same_rows_are_two_inserts_with_two_tokens() {
    // The same rows can legitimately be sent twice. An engine that deduplicates by token must not drop the second.
    let backend = Flaky::failing(0, rejected());
    let mut s = sink(&backend, true);
    for _ in 0..2 {
        s.write(samples(10)).await.unwrap();
        s.flush().await.unwrap();
    }
    let tokens = backend.tokens.lock().unwrap().clone();
    assert_eq!(tokens.len(), 2);
    assert_ne!(tokens[0], tokens[1]);
    assert_eq!(s.ledger().acks().iter().map(|a| a.token.clone()).collect::<Vec<_>>(), tokens);
}

#[tokio::test(start_paused = true)]
async fn a_sink_that_resumes_gives_the_next_batch_the_token_it_would_have_had() {
    // After a crash the load starts again from the ledger. The batch that was sent and never
    // acknowledged must carry its old token, so the engine can recognise it.
    let backend = Flaky::failing(0, rejected());
    let mut first = sink(&backend, true);
    first.write(samples(10)).await.unwrap();
    first.flush().await.unwrap();
    first.write(samples(20)).await.unwrap();
    first.flush().await.unwrap();
    let tokens = backend.tokens.lock().unwrap().clone();

    let again = Flaky::failing(0, rejected());
    let mut resumed = sink(&again, true);
    resumed.resume_after(&first.ledger().acks()[..1]);
    resumed.write(samples(20)).await.unwrap();
    resumed.flush().await.unwrap();
    assert_eq!(again.tokens.lock().unwrap()[0], tokens[1]);
}

#[tokio::test(start_paused = true)]
async fn after_a_batch_is_lost_the_sink_refuses_to_go_on_as_if_nothing_happened() {
    let backend = Flaky::failing(6, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    assert!(s.flush().await.is_err());
    // The backend would accept now, but ten rows are gone. Every later call says so.
    assert!(s.flush().await.is_err(), "a later flush must not report success");
    assert!(s.write(samples(5)).await.is_err());
    assert_eq!(*backend.accepted_rows.lock().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_lone_partial_batch_is_sent_once_its_period_is_up_without_another_write() {
    let backend = Flaky::failing(0, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    s.flush_due().await.unwrap();
    assert_eq!(s.stats().inserts, 0, "not due yet");
    tokio::time::advance(Duration::from_millis(1_100)).await;
    s.flush_due().await.unwrap();
    assert_eq!((s.stats().inserts, s.stats().rows), (1, 10));
}

#[test]
fn a_row_limit_of_zero_is_refused() {
    let backend = Flaky::failing(0, rejected());
    let config = SinkConfig { max_rows: 0, max_period: Duration::from_secs(1), dedup_verified: true };
    assert!(BatchingSink::new(&backend, Ledger::in_memory(), config).is_err());
}

#[test]
fn ledger_cut_off_in_its_last_line_keeps_everything_before_it_and_can_be_appended_to() {
    let dir = std::env::temp_dir().join(format!("infr-ledger-torn-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("acks.jsonl");
    let ack = |token: &str| Ack { table: "logs".into(), token: token.into(), rows: 5, min_ts_ns: 1, max_ts_ns: 2 };
    let mut ledger = Ledger::create(&path).unwrap();
    ledger.append(&ack("t1")).unwrap();
    ledger.append(&ack("t2")).unwrap();
    drop(ledger);
    // A crash in the middle of writing the third acknowledgement.
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("{\"table\":\"logs\",\"tok");
    std::fs::write(&path, text).unwrap();

    assert_eq!(Ledger::read(&path).unwrap(), vec![ack("t1"), ack("t2")]);
    let mut reopened = Ledger::create(&path).unwrap();
    reopened.append(&ack("t3")).unwrap();
    drop(reopened);
    assert_eq!(Ledger::read(&path).unwrap(), vec![ack("t1"), ack("t2"), ack("t3")]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn tokens_of_two_runs_never_collide_even_for_the_same_rows() {
    // Two loads into one engine, for two tenants or two runs, each sending the same first batch.
    let backend = Flaky::failing(0, rejected());
    for run in ["run-a", "run-b"] {
        let config = SinkConfig { max_rows: 50_000, max_period: Duration::from_secs(1), dedup_verified: true };
        let mut s = BatchingSink::new(&backend, Ledger::in_memory(), config).unwrap().for_run(run);
        s.write(samples(10)).await.unwrap();
        s.flush().await.unwrap();
    }
    let tokens = backend.tokens.lock().unwrap().clone();
    assert_ne!(tokens[0], tokens[1]);
    assert!(tokens[0].starts_with("run-a-") && tokens[1].starts_with("run-b-"));
}

#[tokio::test(start_paused = true)]
async fn a_send_that_is_cancelled_part_way_leaves_the_sink_refusing_to_go_on() {
    let backend = Flaky::failing(3, rejected());
    let mut s = sink(&backend, true);
    s.write(samples(10)).await.unwrap();
    // The caller gives up while the sink is waiting to retry. The ten rows were already taken out of the queue.
    assert!(tokio::time::timeout(Duration::from_millis(600), s.flush()).await.is_err());
    assert!(s.flush().await.is_err(), "the rows of the cancelled send are gone, so the sink must say so");
}

#[tokio::test(start_paused = true)]
async fn a_retry_without_verified_deduplication_is_ambiguous_whatever_the_error_was() {
    // A refusal can come from a rollup after the table itself stored the rows.
    let backend = Flaky::failing(1, rejected());
    let mut s = sink(&backend, false);
    s.write(samples(10)).await.unwrap();
    s.flush().await.unwrap();
    assert_eq!((s.stats().rejected, s.stats().ambiguous), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn one_large_write_is_cut_into_full_batches_in_order() {
    let backend = Flaky::failing(0, rejected());
    let config = SinkConfig { max_rows: 1_000, max_period: Duration::from_secs(3600), dedup_verified: true };
    let mut s = BatchingSink::new(&backend, Ledger::in_memory(), config).unwrap();
    let started = std::time::Instant::now();
    s.write(samples(2_000_500)).await.unwrap();
    assert_eq!((s.stats().inserts, s.stats().rows), (2_000, 2_000_000), "500 rows wait");
    s.flush().await.unwrap();
    assert_eq!(s.stats().rows, 2_000_500);
    // Each acknowledged batch starts where the one before it ended.
    let acks = s.ledger().acks();
    assert!(acks.windows(2).all(|w| w[0].max_ts_ns < w[1].min_ts_ns));
    // Cutting must not copy the rest of the input for every batch. Doing so here moves two billion rows.
    assert!(started.elapsed() < Duration::from_secs(20), "took {:?}", started.elapsed());
}

#[test]
fn ledger_with_a_tail_that_is_not_text_still_gives_up_its_complete_lines() {
    let dir = std::env::temp_dir().join(format!("infr-ledger-bytes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("acks.jsonl");
    let mut ledger = Ledger::create(&path).unwrap();
    let ack = Ack { table: "logs".into(), token: "t1".into(), rows: 5, min_ts_ns: 1, max_ts_ns: 2 };
    ledger.append(&ack).unwrap();
    drop(ledger);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"table\":\"l\xc3"); // cut off inside a two-byte character
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(Ledger::read(&path).unwrap(), vec![ack]);
    std::fs::remove_dir_all(&dir).unwrap();
}

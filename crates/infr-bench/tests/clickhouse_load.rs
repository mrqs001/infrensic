//! ClickHouse end to end. These tests start the real engine in Docker, so they are ignored by
//! default. Run them on the host, one at a time:
//!
//!   INFR_BENCH_DOCKER=1 cargo test -p infr-bench --test clickhouse_load -- --ignored --test-threads=1

use std::path::PathBuf;
use std::time::Duration;

use infr_bench::engine::{Engine, EngineKind, Limits, bench_root, down, effective_settings, up};
use infr_bench::sink::clickhouse::ClickHouseBackend;
use infr_bench::sink::{Backend, BatchingSink, Ledger, SinkConfig};
use infr_sim::{Batch, Fleet, Generator, Profile, RowStore, SampleRow};

const T0: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;

fn data_dir() -> PathBuf {
    bench_root().unwrap().join("data/test-clickhouse")
}

/// An empty engine. The container and its data from an earlier test are removed first.
async fn fresh(text_index: bool) -> Engine {
    assert_eq!(std::env::var("INFR_BENCH_DOCKER").as_deref(), Ok("1"), "set INFR_BENCH_DOCKER=1 to run the Docker tests");
    down(EngineKind::ClickHouse, Some(&data_dir())).await.unwrap();
    up(EngineKind::ClickHouse, &data_dir(), &Limits::standard(), text_index).await.unwrap()
}

/// The whole backfill of the tiny profile, loaded through the sink and also kept in memory.
async fn loaded_tiny(seed: u64, text_index: bool) -> (Engine, RowStore, Generator) {
    let engine = fresh(text_index).await;
    let profile = Profile::tiny();
    let mut generator = Generator::new(Fleet::generate(&profile, seed, T0), profile.clone(), seed, T0);
    let config = SinkConfig { max_rows: 200_000, max_period: Duration::from_secs(1), dedup_verified: true };
    let mut sink = BatchingSink::new(ClickHouseBackend::new(engine.client(), "bench"), Ledger::in_memory(), config).unwrap();
    let mut store = RowStore::default();
    let mut batches = generator.catalogue();
    let end = T0 + profile.backfill_s as i64 * S;
    let mut at = T0;
    while at < end {
        let next = (at + 300 * S).min(end);
        batches.extend(generator.tick(at, next));
        at = next;
    }
    for batch in batches {
        store.push(&batch);
        sink.write(batch).await.unwrap();
    }
    sink.flush().await.unwrap();
    let stats = sink.stats();
    assert_eq!((stats.rejected, stats.ambiguous), (0, 0));
    assert_eq!(stats.rows, store.counts().values().sum::<u64>());
    (engine, store, generator)
}

async fn number(engine: &Engine, sql: &str) -> u64 {
    engine.client().query(sql).fetch_one::<u64>().await.unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn samples(n: u64) -> Batch {
    Batch::Samples((0..n).map(|i| SampleRow { series_id: i % 100, ts_ms: 1_800_000_000_000 + i as i64, value: i as f64 }).collect())
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn readiness_requires_the_generated_password() {
    let engine = fresh(false).await;
    let with = |password: &str| clickhouse::Client::default().with_url(&engine.url).with_user("default").with_password(password);
    assert!(with("wrong").query("SELECT 1").fetch_one::<u8>().await.is_err());
    assert!(with("").query("SELECT 1").fetch_one::<u8>().await.is_err());
    assert_eq!(with(&engine.password).query("SELECT 1").fetch_one::<u8>().await.unwrap(), 1);
    // Every setting the benchmark names exists on this build, and deduplication is switched on for our tables.
    let settings = effective_settings(&engine).await.unwrap();
    assert!(settings.values().all(|v| v != "UNKNOWN TO THIS BUILD"), "{settings:?}");
    assert_eq!(number(&engine, "SELECT toUInt64(count()) FROM system.tables WHERE database = 'infr' AND engine LIKE '%MergeTree' AND create_table_query NOT LIKE '%non_replicated_deduplication_window = 10000%'").await, 0);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn tiny_backfill_row_counts_and_rollups_match_the_generator() {
    let (engine, store, _) = loaded_tiny(42, false).await;
    let counts = store.counts();
    // Tables that keep every row.
    for table in ["metrics_samples", "logs", "spans", "changes", "edge_events", "entity_events"] {
        assert_eq!(number(&engine, &format!("SELECT count() FROM {table}")).await, counts[table], "{table}");
    }
    // Tables that keep one row per key.
    assert_eq!(number(&engine, "SELECT count() FROM metrics_series FINAL").await, store.series.iter().map(|s| s.id).collect::<std::collections::BTreeSet<_>>().len() as u64);
    assert_eq!(number(&engine, "SELECT count() FROM templates FINAL").await, store.templates.iter().map(|t| t.id).collect::<std::collections::BTreeSet<_>>().len() as u64);
    // Tables that add rows of one key together: the sums are what has to survive.
    assert_eq!(number(&engine, "SELECT sum(count) FROM pattern_counts_1m").await, store.pattern_counts.iter().map(|r| r.count).sum::<u64>());
    assert_eq!(number(&engine, "SELECT sum(bytes) FROM flows_1m").await, store.flows.iter().map(|r| r.bytes).sum::<u64>());
    assert_eq!(number(&engine, "SELECT sum(conns) FROM flows_1m").await, store.flows.iter().map(|r| r.conns).sum::<u64>());
    // The rollup saw every sample exactly once.
    assert_eq!(number(&engine, "SELECT sum(count) FROM metrics_1m").await, counts["metrics_samples"]);

    // Types and precision survive the trip: a sample to the bit, a log line to the nanosecond.
    let sample = &store.samples[store.samples.len() / 2];
    let (ts_ms, bits) = engine
        .client()
        .query("SELECT toUnixTimestamp64Milli(ts), reinterpretAsUInt64(value) FROM metrics_samples WHERE series_id = ? AND ts = fromUnixTimestamp64Milli(?)")
        .bind(sample.series_id)
        .bind(sample.ts_ms)
        .fetch_one::<(i64, u64)>()
        .await
        .unwrap();
    assert_eq!((ts_ms, bits), (sample.ts_ms, sample.value.to_bits()));
    let log = store.logs.iter().find(|l| !l.attrs.is_empty()).unwrap();
    let (body, request_id) = engine
        .client()
        .query("SELECT body, attrs['request_id'] FROM logs WHERE toUnixTimestamp64Nano(ts) = ? AND entity_id = ? AND template_id = ? LIMIT 1")
        .bind(log.ts_ns)
        .bind(log.entity_id)
        .bind(log.template_id)
        .fetch_one::<(String, String)>()
        .await
        .unwrap();
    assert_eq!(body, log.body);
    assert_eq!(Some(&request_id), log.attrs.iter().find(|(k, _)| k == "request_id").map(|(_, v)| v));
    // The hot span attributes landed in their own columns and left the map.
    assert_eq!(number(&engine, "SELECT count() FROM spans WHERE mapContains(attrs, 'region') OR mapContains(attrs, 'version') OR mapContains(attrs, 'tier')").await, 0);
    let with_region = store.spans.iter().filter(|s| s.attrs.iter().any(|(k, _)| k == "region")).count() as u64;
    assert!(with_region > 0);
    assert_eq!(number(&engine, "SELECT count() FROM spans WHERE region != ''").await, with_region);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn same_batch_sent_twice_is_stored_once_in_table_and_rollup() {
    let engine = fresh(false).await;
    let backend = ClickHouseBackend::new(engine.client(), "bench");
    assert!(backend.deduplication_works().await.unwrap(), "the writer's own probe has to agree");
    let batch = samples(50_000);
    backend.insert("t1", &batch).await.unwrap();
    backend.insert("t1", &batch).await.unwrap();
    assert_eq!(number(&engine, "SELECT count() FROM metrics_samples").await, 50_000);
    assert_eq!(number(&engine, "SELECT sum(count) FROM metrics_1m").await, 50_000);
    // The same rows under another token are a new batch, so it is the token that decides.
    backend.insert("t2", &batch).await.unwrap();
    assert_eq!(number(&engine, "SELECT count() FROM metrics_samples").await, 100_000);
    assert_eq!(number(&engine, "SELECT sum(count) FROM metrics_1m").await, 100_000);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn text_index_ddl_compiles_and_finds_whole_tokens() {
    let (engine, _store, generator) = loaded_tiny(42, true).await;
    let plan = generator.plan();
    // The needle token is "needle-<hex>". The body index splits it at the hyphen into two tokens.
    let (word, hex) = plan.needle_token.split_once('-').unwrap();
    let by_token = format!("SELECT count() FROM logs WHERE hasAllTokens(body, ['{word}', '{hex}'])");
    assert_eq!(number(&engine, &by_token).await, 1);
    let explain = engine.client().query(&format!("EXPLAIN indexes = 1 {by_token}")).fetch_all::<String>().await.unwrap().join("\n");
    assert!(explain.contains("body_text"), "the body index is not used:\n{explain}");
    // An attribute value is indexed whole.
    let by_value = format!("SELECT count() FROM logs WHERE has(mapValues(attrs), '{}')", plan.needle_request_id);
    assert_eq!(number(&engine, &by_value).await, 1);
    let explain = engine.client().query(&format!("EXPLAIN indexes = 1 {by_value}")).fetch_all::<String>().await.unwrap().join("\n");
    assert!(explain.contains("attrs_text"), "the attribute index is not used:\n{explain}");
    // A prefix of the hex token is not a token.
    assert_eq!(number(&engine, &format!("SELECT count() FROM logs WHERE hasAllTokens(body, ['{}'])", &hex[..8])).await, 0);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn data_loaded_with_the_text_index_cannot_be_reopened_as_if_it_had_none() {
    let _ = fresh(true).await;
    let again = up(EngineKind::ClickHouse, &data_dir(), &Limits::standard(), false).await;
    assert!(again.is_err(), "the indexes are still on disk, so a run without them would be mislabelled");
    // The same setting as before is accepted, and the data is kept.
    up(EngineKind::ClickHouse, &data_dir(), &Limits::standard(), true).await.unwrap();
}

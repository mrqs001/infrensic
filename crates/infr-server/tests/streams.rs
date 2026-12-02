//! The agent's two streams through the gateway, on the store in memory: records and samples,
//! each with its own sequence numbers under one run, sharing the log's positions.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use infr_model::v2::{Body as RecordBody, Id128, Record, Samples, Subject, Tick, V2};
use infr_resolve::testkit::Host;
use infr_server::gateway::{Identity, router};
use infr_server::store::{Intent, SampleQuery, Store, Stream, query_id, row};
use infr_server::store_memory::{Fault, MemoryStore};
use tower::ServiceExt;

const TENANT: &str = "default";

fn records(n: usize) -> Vec<Record> {
    let mut h = Host::new(1);
    for i in 0..n {
        h.at(i as f64).heartbeat();
    }
    h.records()
}

/// Sample lines of the same run as `records`: one for the host per tick, then the tick's line.
fn samples(run: &Record, ticks: u64) -> Vec<Record> {
    let mut out = Vec::new();
    let mut seq = 0;
    for t in 0..ticks {
        let at = (t + 1) * 15_000_000_000;
        let mut line = |body: RecordBody| {
            out.push(Record { v: V2, producer: run.producer, epoch: run.epoch, seq, boot_id: run.boot_id.clone(), boot_ns: at, wall_ns: run.wall_ns + at, body });
            seq += 1;
        };
        line(RecordBody::Samples(Samples { subject: Subject::Host, values: BTreeMap::from([("load1".to_string(), t as f64), ("cpu_user_seconds".to_string(), 10.0 * t as f64)]) }));
        line(RecordBody::Tick(Tick { id: t + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
    }
    out
}

fn batch(stream: Option<&str>, lines: &[Record]) -> Request<Body> {
    let text: String = lines.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    let (first, last) = (lines.first().unwrap(), lines.last().unwrap());
    let mut request = Request::post("/v1/batches")
        .header("x-infr-producer", first.producer.to_string())
        .header("x-infr-epoch", first.epoch.to_string())
        .header("x-infr-first-seq", first.seq)
        .header("x-infr-last-seq", last.seq)
        .header("x-infr-count", lines.len());
    if let Some(stream) = stream {
        request = request.header("x-infr-stream", stream);
    }
    let mut request = request.body(Body::from(zstd::encode_all(text.as_bytes(), 3).unwrap())).unwrap();
    request.extensions_mut().insert(Identity { tenant: TENANT.into(), producer: first.producer });
    request
}

async fn send(store: &Arc<MemoryStore>, stream: Option<&str>, lines: &[Record]) -> StatusCode {
    router(Arc::clone(store)).oneshot(batch(stream, lines)).await.unwrap().status()
}

fn everything(k: u64) -> SampleQuery {
    SampleQuery { producer: None, subjects: None, subject_prefixes: None, limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k }
}

#[tokio::test]
async fn record_zero_and_sample_zero_of_one_run_are_both_stored() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(3);
    let samp = samples(&recs[0], 2);
    assert_eq!(send(&store, None, &recs).await, StatusCode::OK, "a batch that names no stream is records");
    assert_eq!(send(&store, Some("samples"), &samp).await, StatusCode::OK);
    let k = store.published(TENANT).await.unwrap();
    assert_eq!(k, 3 + 4, "both streams take positions in one log");
    assert_eq!(store.read(TENANT, None).await.unwrap().len(), 3, "the records, and nothing of the samples");
    let rows = store.read_samples(TENANT, &everything(k)).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.metric == "load1").count(), 2);
    assert_eq!(rows.iter().filter(|r| r.metric == "tick").count(), 2);
    assert_eq!(store.stored_runs(TENANT, Stream::Records, recs[0].producer, recs[0].epoch, 0, 100).await.unwrap(), vec![(0, 2)]);
    assert_eq!(store.stored_runs(TENANT, Stream::Samples, recs[0].producer, recs[0].epoch, 0, 100).await.unwrap(), vec![(0, 3)]);
}

#[tokio::test]
async fn a_line_of_one_stream_is_refused_in_a_batch_of_the_other() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(2);
    let samp = samples(&recs[0], 1);
    assert_eq!(send(&store, None, &samp).await, StatusCode::BAD_REQUEST, "samples in a records batch");
    assert_eq!(send(&store, Some("samples"), &recs).await, StatusCode::BAD_REQUEST, "records in a samples batch");
    assert_eq!(send(&store, Some("metrics"), &samp).await, StatusCode::BAD_REQUEST, "a stream there is not");
    assert_eq!(store.published(TENANT).await.unwrap(), 0);
}

#[tokio::test]
async fn a_samples_batch_is_stored_once_through_a_lost_acknowledgement_and_a_resend() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(1);
    let samp = samples(&recs[0], 3);
    // Stored, and the acknowledgement fails: the agent hears nothing and sends it again.
    store.fail_next(Fault::Acknowledge);
    assert_eq!(send(&store, Some("samples"), &samp).await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(send(&store, Some("samples"), &samp).await, StatusCode::OK);
    assert_eq!(send(&store, Some("samples"), &samp).await, StatusCode::OK);
    let k = store.published(TENANT).await.unwrap();
    let rows = store.read_samples(TENANT, &everything(k)).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.metric == "load1").map(|r| r.value).collect::<Vec<_>>(), vec![0.0, 1.0, 2.0], "each line once");
    assert_eq!(k, 6, "and its positions given once: the resend stored nothing");
}

#[tokio::test]
async fn publication_stops_below_an_insert_still_in_the_journal() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(4);
    // An insert reserved and sent, whose outcome nobody knows yet.
    let open = Intent { query_id: query_id(), stream: Stream::Samples, producer: recs[0].producer, epoch: recs[0].epoch, first_seq: 0, last_seq: 1, rows: 0 };
    let k = store.reserve(TENANT, 2, &open).await.unwrap();
    // Another insert of the other stream is stored and acknowledged after it, without the gateway's settling.
    let after = Intent { query_id: query_id(), stream: Stream::Records, producer: recs[0].producer, epoch: recs[0].epoch, first_seq: 0, last_seq: 3, rows: 0 };
    let k2 = store.reserve(TENANT, 4, &after).await.unwrap();
    let rows: Vec<_> = recs.iter().cloned().enumerate().map(|(i, r)| row(k2 + i as u64, r)).collect();
    store.insert(TENANT, &after.query_id, &rows).await.unwrap();
    store.acknowledge(TENANT, Stream::Records, recs[0].producer, recs[0].epoch, &[(0, 3)], k2 + 3, Some(&after.query_id)).await.unwrap();
    assert_eq!(store.published(TENANT).await.unwrap(), k - 1, "not past the open insert");
    // Settled, as the next batch or the next gateway does first: it stored nothing, and publication goes on.
    store.settle(TENANT).await.unwrap();
    assert_eq!(store.published(TENANT).await.unwrap(), k2 + 3);
}

#[tokio::test]
async fn a_late_samples_batch_is_absent_by_the_earlier_k_and_present_by_the_later() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(2);
    let samp = samples(&recs[0], 4);
    assert_eq!(send(&store, None, &recs).await, StatusCode::OK);
    assert_eq!(send(&store, Some("samples"), &samp[..4]).await, StatusCode::OK);
    let before = store.published(TENANT).await.unwrap();
    let early = store.read_samples(TENANT, &everything(before)).await.unwrap();
    // The rest of the ticks arrive late, after a cut.
    assert_eq!(send(&store, Some("samples"), &samp[4..]).await, StatusCode::OK);
    let after = store.published(TENANT).await.unwrap();
    assert_eq!(store.read_samples(TENANT, &everything(before)).await.unwrap(), early, "asked by the earlier K, the same");
    assert_eq!(store.read_samples(TENANT, &everything(after)).await.unwrap().iter().filter(|r| r.metric == "load1").count(), 4);
}

#[tokio::test]
async fn samples_change_nothing_a_map_is_made_from() {
    let store = Arc::new(MemoryStore::default());
    let recs = records(5);
    assert_eq!(send(&store, None, &recs).await, StatusCode::OK);
    let k = store.published(TENANT).await.unwrap();
    let before = store.read(TENANT, Some(k)).await.unwrap();
    assert_eq!(send(&store, Some("samples"), &samples(&recs[0], 5)).await, StatusCode::OK);
    assert_eq!(store.read(TENANT, Some(k)).await.unwrap(), before);
    assert_eq!(store.read(TENANT, None).await.unwrap(), before, "no sample is a record");
    let rules = infr_resolve::Rules::default();
    let v = recs.last().unwrap().wall_ns;
    assert_eq!(store.marks(TENANT, u64::MAX, v, &rules).await.unwrap(), store.marks(TENANT, k, v, &rules).await.unwrap(), "no run of samples is on the roster");
    let _ = Id128(0);
}

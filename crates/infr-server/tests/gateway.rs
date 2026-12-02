//! The gateway: a batch is acknowledged only once it is stored, and stored once however often it is sent.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::{Id128, Record};
use infr_resolve::testkit::Host;
use infr_server::gateway::{Identity, router};
use infr_server::store::Store;
use infr_server::store_memory::{Fault, MemoryStore};
use tower::ServiceExt;

const TENANT: &str = "t1";

/// A host that has written `n` heartbeats, one a second.
fn host(producer: u8, n: usize) -> Vec<Record> {
    let mut h = Host::new(producer);
    for i in 0..n {
        h.at(i as f64).heartbeat();
    }
    h.records()
}

fn batch(records: &[Record]) -> Request<Body> {
    let lines: String = records.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    request(records, zstd::encode_all(lines.as_bytes(), 3).unwrap(), records.len())
}

fn request(records: &[Record], body: Vec<u8>, count: usize) -> Request<Body> {
    let (first, last) = (records.first().unwrap(), records.last().unwrap());
    let mut request = Request::post("/v1/batches")
        .header("x-infr-producer", first.producer.to_string())
        .header("x-infr-epoch", first.epoch.to_string())
        .header("x-infr-first-seq", first.seq)
        .header("x-infr-last-seq", last.seq)
        .header("x-infr-count", count)
        .body(Body::from(body))
        .unwrap();
    // What the TLS layer will supply: who the connection was authenticated as.
    request.extensions_mut().insert(Identity { tenant: TENANT.into(), producer: first.producer });
    request
}

async fn send(store: &Arc<MemoryStore>, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router(Arc::clone(store)).oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

async fn read(store: &MemoryStore) -> Vec<(u64, Id128, u64)> {
    store.read(TENANT, None).await.unwrap().iter().map(|s| (s.k, s.record.producer, s.record.seq)).collect()
}

#[tokio::test]
async fn a_batch_is_acknowledged_once_stored_and_each_record_has_its_place_in_the_log() {
    let store = Arc::new(MemoryStore::default());
    let records = host(1, 5);
    let (status, body) = send(&store, batch(&records[..3])).await;
    assert_eq!((status, body["acked_through"].as_u64()), (StatusCode::OK, Some(2)));
    let (status, body) = send(&store, batch(&records[3..])).await;
    assert_eq!((status, body["acked_through"].as_u64()), (StatusCode::OK, Some(4)));
    assert_eq!(read(&store).await, (0..5).map(|seq| (seq + 1, Id128(1), seq)).collect::<Vec<_>>(), "positions count from one, in the order of arrival");
    let stored = store.read(TENANT, None).await.unwrap();
    assert_eq!(stored.iter().map(|s| s.record.clone()).collect::<Vec<_>>(), records, "stored unchanged");
    assert_eq!(store.read(TENANT, Some(3)).await.unwrap().len(), 3, "what was known at position 3");
}

#[tokio::test]
async fn the_same_batch_again_is_acknowledged_and_adds_nothing() {
    let store = Arc::new(MemoryStore::default());
    let records = host(1, 4);
    send(&store, batch(&records)).await;
    let before = read(&store).await;
    let (status, body) = send(&store, batch(&records)).await;
    assert_eq!((status, body["acked_through"].as_u64()), (StatusCode::OK, Some(3)));
    assert_eq!(read(&store).await, before);
    // A batch that overlaps what is stored adds only what is new.
    let more = host(1, 6);
    let (_, body) = send(&store, batch(&more[2..])).await;
    assert_eq!(body["acked_through"].as_u64(), Some(5));
    assert_eq!(read(&store).await.iter().map(|(_, _, seq)| *seq).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn a_store_that_fails_gives_no_acknowledgement_and_the_batch_sent_again_is_stored_once() {
    // The insert fails: nothing is stored and nothing is acknowledged.
    let store = Arc::new(MemoryStore::default());
    let records = host(1, 4);
    store.fail_next(Fault::Insert);
    let (status, body) = send(&store, batch(&records)).await;
    assert_eq!((status, body.get("acked_through")), (StatusCode::SERVICE_UNAVAILABLE, None));
    assert_eq!(body["error"], "not stored now, send it again");
    assert_eq!(read(&store).await, vec![]);
    assert_eq!(send(&store, batch(&records)).await.0, StatusCode::OK);
    assert_eq!(read(&store).await.len(), 4);

    // The insert succeeds and the acknowledgement is not recorded: the server stopped in between.
    let store = Arc::new(MemoryStore::default());
    store.fail_next(Fault::Acknowledge);
    assert_eq!(send(&store, batch(&records)).await.0, StatusCode::SERVICE_UNAVAILABLE);
    let first = read(&store).await;
    assert_eq!(first.len(), 4, "the records are there, and the agent has not been told so");
    let (status, body) = send(&store, batch(&records)).await;
    assert_eq!((status, body["acked_through"].as_u64()), (StatusCode::OK, Some(3)));
    assert_eq!(read(&store).await, first, "each record is read once, at the position it was first given");
    assert_eq!(store.rows().await, 4, "and stored once: what was stored and not noted is found, not stored again");
}

#[tokio::test]
async fn a_batch_that_does_not_say_what_it_holds_or_is_not_from_who_sent_it_is_refused_whole() {
    let store = Arc::new(MemoryStore::default());
    let records = host(1, 4);
    let lines = |rs: &[Record]| zstd::encode_all(rs.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect::<String>().as_bytes(), 3).unwrap();

    // The header counts four and the body holds three.
    assert_eq!(send(&store, request(&records, lines(&records[..3]), 4)).await.0, StatusCode::BAD_REQUEST);
    // A line that is not a record.
    let mut broken = records.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect::<String>();
    broken.push_str("{\"v\":2}\n");
    assert_eq!(send(&store, request(&records, zstd::encode_all(broken.as_bytes(), 3).unwrap(), 5)).await.0, StatusCode::BAD_REQUEST);
    // Not compressed data at all.
    assert_eq!(send(&store, request(&records, b"hello".to_vec(), 4)).await.0, StatusCode::BAD_REQUEST);
    // Records out of order.
    let mut shuffled = records.clone();
    shuffled.swap(1, 2);
    assert_eq!(send(&store, request(&records, lines(&shuffled), 4)).await.0, StatusCode::BAD_REQUEST);
    // Another producer's records, under this connection's identity.
    let mut theirs = batch(&host(2, 3));
    theirs.extensions_mut().insert(Identity { tenant: TENANT.into(), producer: Id128(1) });
    assert_eq!(send(&store, theirs).await.0, StatusCode::FORBIDDEN);
    // One record of another producer among this one's.
    let mut mixed = records.clone();
    mixed[2].producer = Id128(9);
    assert_eq!(send(&store, request(&records, lines(&mixed), 4)).await.0, StatusCode::FORBIDDEN);
    // No identity at all: the connection was not authenticated.
    let mut anonymous = batch(&records);
    anonymous.extensions_mut().remove::<Identity>();
    assert_eq!(send(&store, anonymous).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(read(&store).await, vec![], "none of it was stored");
}

#[tokio::test]
async fn two_hosts_share_one_log_and_another_tenant_has_its_own() {
    let store = Arc::new(MemoryStore::default());
    let (a, b) = (host(1, 4), host(2, 4));
    send(&store, batch(&a[..2])).await;
    send(&store, batch(&b[..2])).await;
    send(&store, batch(&a[2..])).await;
    send(&store, batch(&b[2..])).await;
    let log = read(&store).await;
    assert_eq!(log.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(), (1..=8).collect::<Vec<_>>());
    assert_eq!(log.iter().map(|(_, p, _)| p.0).collect::<Vec<_>>(), vec![1, 1, 2, 2, 1, 1, 2, 2], "in the order the batches arrived");
    // The tenant is the connection's, never the record's.
    let mut other = batch(&host(3, 2));
    other.extensions_mut().insert(Identity { tenant: "t2".into(), producer: Id128(3) });
    assert_eq!(send(&store, other).await.0, StatusCode::OK);
    assert_eq!(read(&store).await.len(), 8);
    assert_eq!(store.read("t2", None).await.unwrap().iter().map(|s| s.k).collect::<Vec<_>>(), vec![1, 2]);
}

#[tokio::test]
async fn a_record_not_in_an_acknowledged_batch_is_taken_whenever_it_comes() {
    // Receiving sequences 0 and 2 leaves sequence 1 missing until the next batch supplies it.
    let store = Arc::new(MemoryStore::default());
    let r = host(1, 4);
    assert_eq!(send(&store, batch(&[r[0].clone(), r[2].clone()])).await.0, StatusCode::OK);
    assert_eq!(send(&store, batch(&r[1..4])).await.0, StatusCode::OK);
    let seqs: Vec<u64> = read(&store).await.iter().map(|(_, _, seq)| *seq).collect();
    assert_eq!(seqs.iter().copied().collect::<std::collections::BTreeSet<_>>(), (0..4).collect(), "{seqs:?}");
    assert_eq!(seqs.len(), 4, "and each once");
}

#[tokio::test]
async fn a_later_segment_sent_first_does_not_hide_an_earlier_one() {
    // The agent's clock stepped back between two segments, so the later one goes first.
    let store = Arc::new(MemoryStore::default());
    let r = host(1, 6);
    assert_eq!(send(&store, batch(&r[3..6])).await.0, StatusCode::OK);
    assert_eq!(send(&store, batch(&r[0..3])).await.0, StatusCode::OK);
    assert_eq!(read(&store).await.len(), 6);
    assert_eq!(store.rows().await, 6, "nothing stored twice");
    // And the first again, as after a lost answer: nothing more.
    assert_eq!(send(&store, batch(&r[0..3])).await.0, StatusCode::OK);
    assert_eq!(store.rows().await, 6);
}

#[tokio::test]
async fn a_record_is_stored_as_the_line_it_arrived_as() {
    // Fields unknown to the gateway survive storage.
    let store = Arc::new(MemoryStore::default());
    let r = host(1, 1);
    let line = serde_json::to_string(&r[0]).unwrap().replacen('{', "{\"later_field\":1,", 1);
    assert!(infr_model::v2::Record::parse(&line).is_ok(), "the model takes a record with a field it does not know");
    let body = zstd::encode_all(format!("{line}\n").as_bytes(), 3).unwrap();
    assert_eq!(send(&store, request(&r, body, 1)).await.0, StatusCode::OK);
    let lines = store.read_lines(TENANT, None).await.unwrap();
    assert_eq!(lines.iter().map(|row| row.line.as_str()).collect::<Vec<_>>(), vec![line.as_str()]);
}

//! The real store, against ClickHouse and PostgreSQL. These tests need both running:
//! `lab/server/up.sh`, then `source lab/runs/server/env`. Without that they say so and pass,
//! unless INFR_REQUIRE_SQL=1, under which they fail.

mod common;
mod pair;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use infr_model::v2::{Id128, Record};
use infr_resolve::testkit::{Host, S};
use infr_resolve::window::{Marks, ranges};
use infr_resolve::{Evidence, Rules, graph};
use infr_server::gateway::{Identity, router};
use infr_server::store::Stream;
use infr_server::store::{Bound, Registry, Row, Store, row};
use infr_server::store_sql::SqlStore;
use tower::ServiceExt;

async fn store() -> Option<SqlStore> {
    common::sql_store().await
}

/// A reservation's journal entry, for tests that take the gateway's steps one at a time.
fn intent() -> infr_server::store::Intent {
    infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: Id128(1), epoch: Id128(1), first_seq: 0, last_seq: 0, rows: 0 }
}

/// The journal entry the gateway writes for a batch of these records.
fn intent_for(records: &[Record]) -> infr_server::store::Intent {
    infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: records[0].producer, epoch: records[0].epoch, first_seq: records[0].seq, last_seq: records[records.len() - 1].seq, rows: 0 }
}

/// A tenant nobody has used, so that tests do not see each other's rows.
fn tenant(name: &str) -> String {
    format!("test-{name}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

fn host(producer: u8, n: usize) -> Vec<Record> {
    let mut h = Host::new(producer);
    for i in 0..n {
        h.at(i as f64).heartbeat();
    }
    h.records()
}

fn batch(tenant: &str, records: &[Record]) -> Request<Body> {
    let lines: String = records.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    let (first, last) = (records.first().unwrap(), records.last().unwrap());
    let mut request = Request::post("/v1/batches")
        .header("x-infr-producer", first.producer.to_string())
        .header("x-infr-epoch", first.epoch.to_string())
        .header("x-infr-first-seq", first.seq)
        .header("x-infr-last-seq", last.seq)
        .header("x-infr-count", records.len())
        .body(Body::from(zstd::encode_all(lines.as_bytes(), 3).unwrap()))
        .unwrap();
    request.extensions_mut().insert(Identity { tenant: tenant.into(), producer: first.producer });
    request
}

#[tokio::test]
async fn positions_are_given_once_and_records_come_back_as_they_went_in() {
    let Some(store) = store().await else { return };
    let t = tenant("positions");
    assert_eq!(store.reserve(&t, 3, &intent()).await.unwrap(), 1);
    assert_eq!(store.reserve(&t, 2, &intent()).await.unwrap(), 4);
    assert_eq!(store.reserve(&tenant("other"), 5, &intent()).await.unwrap(), 1, "each tenant has its own log");

    let records = host(1, 5);
    let rows: Vec<Row> = records.iter().cloned().enumerate().map(|(i, record)| row(1 + i as u64, record)).collect();
    store.insert(&t, &infr_server::store::query_id(), &rows).await.unwrap();
    assert_eq!(store.read_lines(&t, None).await.unwrap(), rows, "unchanged, large numbers and all");
    assert_eq!(store.read(&t, Some(2)).await.unwrap().len(), 2);
    assert_eq!(store.read(&format!("{t}' OR '1'='1"), None).await.unwrap(), vec![], "a tenant is a value, never a part of the statement");

    let epoch = records[0].epoch;
    assert_eq!(store.stored_runs(&t, Stream::Records, Id128(1), epoch, 0, 100).await.unwrap(), vec![]);
    store.acknowledge(&t, Stream::Records, Id128(1), epoch, &[(0, 0), (2, 4)], 0, None).await.unwrap();
    store.acknowledge(&t, Stream::Records, Id128(1), epoch, &[(2, 4)], 0, None).await.unwrap();
    assert_eq!(store.stored_runs(&t, Stream::Records, Id128(1), epoch, 0, 100).await.unwrap(), vec![(0, 0), (2, 4)], "1 did not arrive, and a run noted twice is one run");
    assert_eq!(store.stored_runs(&t, Stream::Records, Id128(1), epoch, 1, 1).await.unwrap(), vec![]);
    assert_eq!(store.stored_runs(&t, Stream::Records, Id128(1), epoch, 3, 9).await.unwrap(), vec![(2, 4)]);
    store.acknowledge(&t, Stream::Records, Id128(1), epoch, &[(1, 2), (8, 9)], 0, None).await.unwrap();
    assert_eq!(store.stored_runs(&t, Stream::Records, Id128(1), epoch, 0, 10).await.unwrap(), [(0, 4), (8, 9)]);
}

#[tokio::test]
async fn through_the_gateway_a_batch_sent_twice_or_stored_and_not_acknowledged_is_read_once() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("gateway");
    let records = host(1, 6);
    let send = |request: Request<Body>| {
        let store = Arc::clone(&store);
        async move { router(store).oneshot(request).await.unwrap().status() }
    };
    assert_eq!(send(batch(&t, &records[..3])).await, StatusCode::OK);
    assert_eq!(send(batch(&t, &records[..3])).await, StatusCode::OK);
    assert_eq!(store.read(&t, None).await.unwrap().len(), 3);

    // The server stops after storing the next batch and before acknowledging it: the same
    // steps the gateway takes, without the last.
    // Reserved and written in the journal for this batch, as the gateway does, then stored.
    let entry = intent_for(&records[3..]);
    let k = store.reserve(&t, 3, &entry).await.unwrap();
    let rows: Vec<Row> = records[3..].iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert(&t, &entry.query_id, &rows).await.unwrap();
    // The agent heard nothing and sends it again.
    assert_eq!(send(batch(&t, &records[3..])).await, StatusCode::OK);
    let read = store.read(&t, None).await.unwrap();
    assert_eq!(read.iter().map(|s| s.record.seq).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
    assert_eq!(read[3..].iter().map(|s| s.k).collect::<Vec<_>>(), vec![k, k + 1, k + 2], "each at the position it was first given");
}

#[tokio::test]
async fn with_a_database_down_the_gateway_says_not_now_and_keeps_its_place() {
    let Some(good) = store().await else { return };
    let Some(common::SqlEnv { password, postgres, .. }) = common::sql_env() else { return };
    let t = tenant("down");
    let records = host(1, 4);
    // Tables exist already. This store's ClickHouse address answers nobody.
    let broken = SqlStore::connect("http://127.0.0.1:19124", &password, &postgres).await.unwrap().with_clickhouse("http://127.0.0.1:1");
    let answer = router(Arc::new(broken)).oneshot(batch(&t, &records)).await.unwrap();
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = axum::body::to_bytes(answer.into_body(), 4096).await.unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["error"], "not stored now, send it again");
    assert_eq!(good.stored_runs(&t, Stream::Records, Id128(1), records[0].epoch, 0, 100).await.unwrap(), vec![], "nothing was acknowledged");
    assert_eq!(router(Arc::new(good)).oneshot(batch(&t, &records)).await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn a_token_is_spent_once_and_a_producer_keeps_the_key_it_enrolled_with() {
    let Some(store) = store().await else { return };
    let t = tenant("registry");
    let hash = format!("hash-{t}");
    store.token_add(&t, &hash, 2_000).await.unwrap();
    assert_eq!(store.token_take(&hash, 2_000).await.unwrap(), None, "past its time");
    assert_eq!(store.token_take(&hash, 1_000).await.unwrap(), Some(t.clone()));
    assert_eq!(store.token_take(&hash, 1_000).await.unwrap(), None, "spent");
    assert_eq!(store.token_take("never issued", 1_000).await.unwrap(), None);

    assert_eq!(store.producer_key(&t, Id128(7)).await.unwrap(), None);
    assert_eq!(store.producer_bind(&t, Id128(7), "key-a", 100).await.unwrap(), Bound::Enrolled);
    assert_eq!(store.producer_bind(&t, Id128(7), "key-a", 200).await.unwrap(), Bound::Enrolled);
    assert_eq!(store.producer_bind(&t, Id128(7), "key-b", 300).await.unwrap(), Bound::OtherKey);
    assert_eq!(store.producer_key(&t, Id128(7)).await.unwrap(), Some("key-a".to_string()), "the other key changed nothing");
}

/// A ClickHouse that says yes to everything and keeps nothing.
fn yes_to_everything() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            use std::io::{Read, Write};
            let mut stream = stream;
            let mut buf = [0u8; 65536];
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            while stream.read(&mut buf).is_ok_and(|n| n > 0) {}
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n0\n");
        }
    });
    url
}

#[tokio::test]
async fn an_insert_is_believed_only_when_its_rows_are_there() {
    // An acknowledgment counts only after the rows are present.
    let Some(store) = store().await else { return };
    let t = tenant("believed");
    let store = store.with_clickhouse(&yes_to_everything());
    let rows: Vec<Row> = host(1, 3).into_iter().enumerate().map(|(i, record)| row(1 + i as u64, record)).collect();
    assert!(store.insert(&t, &infr_server::store::query_id(), &rows).await.is_err(), "ClickHouse said yes and holds nothing");
}

#[tokio::test]
async fn the_records_table_writes_each_insert_to_disk_before_it_answers() {
    let Some(_store) = store().await else { return };
    let (url, password) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap());
    let table: String = reqwest::Client::new().post(url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", password).body("SELECT create_table_query FROM system.tables WHERE name = 'infrensic_records'").send().await.unwrap().text().await.unwrap();
    assert!(table.contains("fsync_after_insert = 1") && table.contains("fsync_part_directory = 1"), "{table}");
}

#[tokio::test]
async fn one_gateway_at_a_time_on_one_database() {
    // Only one gateway may publish log positions at a time.
    let (Some(first), Some(second)) = (store().await, store().await) else { return };
    if let Err(e) = first.claim_gateway().await {
        let held = format!("a server is running on this database and holds its claim ({e:?}). Stop it with lab/server/serve.sh stop");
        assert!(!common::sql_required(), "INFR_REQUIRE_SQL=1: this test needs the database to itself: {held}");
        eprintln!("SKIPPED: {held}");
        return;
    }
    assert!(second.claim_gateway().await.is_err(), "a second server on the same database is refused");
    drop(first);
    // The first server is gone: the claim is free again once its connection closes.
    let mut free = false;
    for _ in 0..50 {
        if second.claim_gateway().await.is_ok() {
            free = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(free);
}

/// A host for twenty minutes: a scan every ten seconds, a heartbeat between, a checkpoint every
/// five minutes, and its coverage stated at the start and changed once.
fn long_host(producer: u8) -> (Host, Vec<Record>) {
    let mut h = Host::new(producer);
    h.at(0.0).coverage(&[("containers:docker", infr_model::v2::CapState::Ok)]);
    let web = h.process(100, 1, "/usr/bin/web", "/system.slice/web.service");
    for i in 0..120 {
        let t = i as f64 * 10.0;
        h.at(t).scan();
        if i == 0 {
            h.see(web.clone());
        }
        if i == 60 {
            h.coverage(&[("containers:docker", infr_model::v2::CapState::Degraded)]);
        }
        if i % 30 == 29 {
            let scan = h.current_scan();
            h.checkpoint(vec![(web.clone(), scan)]);
        }
        h.at(t + 5.0).heartbeat();
    }
    h.at(1_200.0).scan();
    let records = h.records();
    (h, records)
}

/// Sends records through the gateway in batches of `size`, in order.
async fn send_all(store: &Arc<SqlStore>, t: &str, records: &[Record], size: usize) {
    for chunk in records.chunks(size) {
        let answer = router(Arc::clone(store)).oneshot(batch(t, chunk)).await.unwrap();
        let status = answer.status();
        let body = String::from_utf8_lossy(&http_body_util::BodyExt::collect(answer.into_body()).await.unwrap().to_bytes()).into_owned();
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

/// The store's marks place the same ranges as every record does, and the records it then
/// fetches give the same answer as every record.
async fn same_answer(store: &SqlStore, t: &str, v: u64, k: u64) {
    let rules = Rules::default();
    let all = store.read(t, Some(k)).await.unwrap();
    let want = ranges(&Marks::from_records(&all, k), v, &rules);
    let got = ranges(&store.marks(t, k, v, &rules).await.unwrap(), v, &rules);
    assert_eq!(got, want, "ranges at V {v} by K {k}");
    let fetched = store.read_ranges(t, &got, k).await.unwrap();
    assert!(fetched.len() <= all.len());
    let full = graph(&Evidence { records: &all, associations: &[] }, v, k, &rules);
    assert_eq!(graph(&Evidence { records: &fetched, associations: &[] }, v, k, &rules), full, "answer at V {v} by K {k}");
}

#[tokio::test]
async fn the_store_fetches_the_records_within_reach_and_the_answer_is_the_same() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("reach");
    let (h, records) = long_host(1);
    send_all(&store, &t, &records, 17).await;
    let end = store.published(&t).await.unwrap();
    assert_eq!(end, records.len() as u64, "every record published");
    for v in [30.0, 400.0, 700.0, 1_000.0, 1_190.0] {
        same_answer(&store, &t, h.wall(v), end).await;
    }
    // A K just before and just after the record of the scan that ends a range.
    let rules = Rules::default();
    let all = store.read(&t, None).await.unwrap();
    let v = h.wall(400.0);
    let to = ranges(&Marks::from_records(&all, end), v, &rules)[&(h.producer, h.epoch)].to_seq.unwrap();
    let k_of = all.iter().find(|s| s.record.seq == to).unwrap().k;
    same_answer(&store, &t, v, k_of - 1).await;
    same_answer(&store, &t, v, k_of).await;
    // It read less than all of it.
    let got = ranges(&store.marks(&t, end, h.wall(1_190.0), &rules).await.unwrap(), h.wall(1_190.0), &rules);
    assert!(store.read_ranges(&t, &got, end).await.unwrap().len() < all.len() * 3 / 4);
}

#[tokio::test]
async fn a_run_whose_first_record_arrives_last_is_placed_by_what_was_there_at_k() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("late-first");
    let (h, mut records) = long_host(1);
    let first = records.remove(0);
    send_all(&store, &t, &records, 23).await;
    let before = store.published(&t).await.unwrap();
    send_all(&store, &t, &[first], 1).await;
    let after = store.published(&t).await.unwrap();
    for (v, k) in [(h.wall(60.0), before), (h.wall(60.0), after), (h.wall(900.0), before)] {
        same_answer(&store, &t, v, k).await;
    }
}

#[tokio::test]
async fn a_batch_stored_and_not_recorded_keeps_its_first_k_when_sent_again() {
    // Recovery detects a batch stored before its acknowledgment.
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("orphan");
    let records = host(1, 6);
    send_all(&store, &t, &records[..3], 3).await;
    let published = store.published(&t).await.unwrap();
    // Reserved and written in the journal for this batch, as the gateway does, then stored.
    let entry = intent_for(&records[3..]);
    let k = store.reserve(&t, 3, &entry).await.unwrap();
    let rows: Vec<Row> = records[3..].iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert(&t, &entry.query_id, &rows).await.unwrap();
    assert_eq!(store.published(&t).await.unwrap(), published, "not published: nothing noted it");
    // The agent heard nothing and sends it again.
    send_all(&store, &t, &records[3..], 3).await;
    let read = store.read_lines(&t, None).await.unwrap();
    assert_eq!(read.iter().map(|r| r.stored.record.seq).collect::<Vec<_>>(), (0..6).collect::<Vec<_>>());
    assert_eq!(read[3..].iter().map(|r| r.stored.k).collect::<Vec<_>>(), vec![k, k + 1, k + 2], "at the positions it was first given");
    assert_eq!(store.stored_rows(&t).await.unwrap(), 6, "and stored once");
    assert!(store.published(&t).await.unwrap() >= k + 2);
}

#[tokio::test]
async fn a_gateway_starting_again_publishes_what_the_last_one_stored_and_never_noted() {
    let Some(store) = store().await else { return };
    let t = tenant("recover");
    let records = host(1, 4);
    // Reserved and written in the journal for this batch, as the gateway does, then stored.
    let entry = intent_for(&records);
    let k = store.reserve(&t, 4, &entry).await.unwrap();
    let rows: Vec<Row> = records.iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert(&t, &entry.query_id, &rows).await.unwrap();
    assert_eq!(store.published(&t).await.unwrap(), 0);
    store.recover(&t).await.unwrap();
    assert_eq!(store.published(&t).await.unwrap(), k + 3);
    let marks = store.marks(&t, k + 3, records[0].wall_ns, &Rules::default()).await.unwrap();
    assert_eq!(marks.runs.len(), 1, "the run is on the roster");
}

#[tokio::test]
async fn one_tenants_marks_hold_no_other_tenants_runs() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let (a, b) = (tenant("tenant-a"), tenant("tenant-b"));
    send_all(&store, &a, &host(1, 3), 3).await;
    send_all(&store, &b, &host(2, 3), 3).await;
    let marks = store.marks(&a, u64::MAX, infr_resolve::testkit::T0 + S, &Rules::default()).await.unwrap();
    assert_eq!(marks.runs.iter().map(|r| r.producer).collect::<Vec<_>>(), vec![Id128(1)]);
}

#[tokio::test]
async fn the_records_table_is_ordered_by_run_and_sequence_number() {
    let Some(_store) = store().await else { return };
    let (url, password) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap());
    let key: String = reqwest::Client::new().post(url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", password).body("SELECT sorting_key FROM system.tables WHERE database = currentDatabase() AND name = 'infrensic_records'").send().await.unwrap().text().await.unwrap();
    assert_eq!(key.trim(), "tenant, producer, epoch, seq, k");
}

#[tokio::test]
async fn a_question_with_no_time_is_asked_when_the_host_that_lags_last_looked() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("lagging");
    let (mut ahead, mut behind) = (Host::new(1), Host::new(2));
    for i in 0..30 {
        ahead.at(i as f64 * 10.0).scan();
    }
    for i in 0..10 {
        behind.at(i as f64 * 10.0).scan();
    }
    let (a, b) = (ahead.records(), behind.records());
    send_all(&store, &t, &a, 7).await;
    send_all(&store, &t, &b, 7).await;
    let end = store.published(&t).await.unwrap();
    let all = store.read(&t, Some(end)).await.unwrap();
    assert_eq!(store.latest_scans(&t, end).await.unwrap(), infr_resolve::latest_scans(&all));
    assert_eq!(store.latest_scans(&t, end).await.unwrap().into_values().min(), Some(behind.wall(90.0)), "the latest moment both had looked");
    // By a K before the host behind had sent anything, only the one ahead counts.
    let before = a.len() as u64;
    assert_eq!(store.latest_scans(&t, before).await.unwrap().into_values().collect::<Vec<_>>(), vec![ahead.wall(290.0)]);
}

/// A ClickHouse in front of the real one. It passes every request on; an insert it passes on
/// too, then answers as a failure, or, when `drop_all` is set, it answers every request as a failure.
async fn faulty_clickhouse(real: String, drop_all: Arc<std::sync::atomic::AtomicBool>) -> String {
    use axum::extract::{Request, State};
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = (real, drop_all, reqwest::Client::new());
    let app = axum::Router::new().fallback(|State((real, drop_all, http)): State<(String, Arc<std::sync::atomic::AtomicBool>, reqwest::Client)>, request: Request| async move {
        if drop_all.load(std::sync::atomic::Ordering::SeqCst) {
            return (StatusCode::BAD_GATEWAY, "down").into_response();
        }
        let query = request.uri().query().unwrap_or("").to_string();
        let headers = request.headers().clone();
        let body = http_body_util::BodyExt::collect(request.into_body()).await.unwrap().to_bytes();
        let mut forwarded = http.post(format!("{real}/?{query}")).body(body.clone());
        for name in ["x-clickhouse-user", "x-clickhouse-key"] {
            if let Some(v) = headers.get(name) {
                forwarded = forwarded.header(name, v.to_str().unwrap());
            }
        }
        let answer = forwarded.send().await.unwrap();
        let (status, text) = (answer.status().as_u16(), answer.text().await.unwrap());
        if query.contains("INSERT") || String::from_utf8_lossy(&body).starts_with("INSERT") {
            // Stored, and the answer lost.
            return (StatusCode::BAD_GATEWAY, "lost on the way back").into_response();
        }
        (StatusCode::from_u16(status).unwrap(), text).into_response()
    });
    tokio::spawn(async move { axum::serve(listener, app.with_state(state)).await.unwrap() });
    url
}

#[tokio::test]
async fn an_insert_whose_answer_was_lost_is_found_stored_once_and_not_stored_again() {
    // The gateway settles an uncertain insert before it accepts more work.
    let Some(good) = store().await else { return };
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let proxied = SqlStore::connect(&url, &password, &postgres).await.unwrap().with_clickhouse(&faulty_clickhouse(url.clone(), Arc::clone(&down)).await);
    let t = tenant("lost-answer");
    let records = host(1, 4);
    let rows: Vec<Row> = records.iter().cloned().enumerate().map(|(i, record)| row(100 + i as u64, record)).collect();
    let done = proxied.insert(&t, &infr_server::store::query_id(), &rows).await;
    assert!(done.is_ok(), "the rows are there, so the insert counts as done: {done:?}");
    assert_eq!(good.stored_rows(&t).await.unwrap(), 4, "and they are there once");
}

#[tokio::test]
async fn an_insert_nobody_can_settle_holds_back_publication_until_it_is_settled() {
    let Some(good) = store().await else { return };
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let proxied = SqlStore::connect(&url, &password, &postgres).await.unwrap().with_clickhouse(&faulty_clickhouse(url.clone(), Arc::clone(&down)).await);
    let t = tenant("unsettled");
    let records = host(1, 6);
    // Reserved and written in the journal, as the gateway does, then sent while ClickHouse cannot be reached.
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: records[0].producer, epoch: records[0].epoch, first_seq: 0, last_seq: 2, rows: 0 };
    let k = proxied.reserve(&t, 3, &intent).await.unwrap();
    let rows: Vec<Row> = records[..3].iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    assert!(proxied.insert(&t, &intent.query_id, &rows).await.is_err());
    // A batch cannot be stored past it while it cannot be settled.
    assert!(proxied.settle(&t).await.is_err(), "ClickHouse is still unreachable, so it is still unknown");
    // With ClickHouse back, the next batch settles it first, and is stored.
    let good = Arc::new(good);
    send_all(&good, &t, &records, 6).await;
    good.settle(&t).await.unwrap();
    assert_eq!(good.read(&t, None).await.unwrap().iter().map(|s| s.record.seq).collect::<Vec<_>>(), (0..6).collect::<Vec<_>>());
}

#[tokio::test]
async fn the_records_table_has_its_mark_indexes() {
    let Some(_store) = store().await else { return };
    let (url, password) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap());
    let indexes: String = reqwest::Client::new().post(url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", password).body("SELECT arraySort(groupArray(name)) FROM system.data_skipping_indices WHERE database = currentDatabase() AND table = 'infrensic_records'").send().await.unwrap().text().await.unwrap();
    assert_eq!(indexes.trim(), "['kinds','scan_starts']");
}

/// Sample lines of a run: the host's load at each tick, then the tick's line.
fn sample_lines(run: &Record, ticks: u64) -> Vec<Record> {
    use infr_model::v2::{Body as RecordBody, Samples, Subject, Tick, V2};
    let mut out = Vec::new();
    for t in 0..ticks {
        let at = (t + 1) * 15_000_000_000;
        for body in [
            RecordBody::Samples(Samples { subject: Subject::Host, values: std::collections::BTreeMap::from([("load1".to_string(), t as f64)]) }),
            RecordBody::Tick(Tick { id: t + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }),
        ] {
            out.push(Record { v: V2, producer: run.producer, epoch: run.epoch, seq: out.len() as u64, boot_id: run.boot_id.clone(), boot_ns: at, wall_ns: run.wall_ns + at, body });
        }
    }
    out
}

fn samples_batch(tenant: &str, lines: &[Record]) -> Request<Body> {
    let mut request = batch(tenant, lines);
    request.headers_mut().insert("x-infr-stream", "samples".parse().unwrap());
    request
}

async fn sequence_limit<S: Store>(store: Arc<S>, t: &str) {
    let mut samples = sample_lines(&host(1, 1)[0], 1);
    let last = i64::MAX as u64;
    samples[0].seq = last;
    samples[1].seq = last + 1;
    let send = async |rows: &[Record]| router(store.clone()).oneshot(samples_batch(t, rows)).await.unwrap();
    assert_eq!(send(&samples).await.status(), StatusCode::BAD_REQUEST, "a batch crossing the journal limit is refused whole");
    samples[1].seq = u64::MAX;
    assert_eq!(send(&samples[1..]).await.status(), StatusCode::BAD_REQUEST);
    for _ in 0..2 {
        assert_eq!(send(&samples[..1]).await.status(), StatusCode::OK);
        assert_eq!(store.published(t).await.unwrap(), 1, "the refusals took no K and the resend took no second K");
        assert_eq!(store.stored_runs(t, Stream::Samples, samples[0].producer, samples[0].epoch, last, last).await.unwrap(), [(last, last)]);
    }
}

#[tokio::test]
async fn sample_sequence_limit_in_memory() {
    sequence_limit(Arc::new(infr_server::store_memory::MemoryStore::default()), "seq-limit").await;
}

#[tokio::test]
async fn sql_sample_sequence_limit() {
    let Some(s) = store().await else { return };
    sequence_limit(Arc::new(s), &tenant("seq-limit")).await;
}

fn loads(rows: &[infr_server::store::SampleRow]) -> Vec<f64> {
    rows.iter().filter(|r| r.metric == "load1").map(|r| r.value).collect()
}

#[tokio::test]
async fn an_insert_that_reaches_clickhouse_after_it_was_settled_is_never_read() {
    // Recovery settles requests still in flight at shutdown.
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("late-insert");
    let records = host(1, 6);
    send_all(&store, &t, &records[..2], 2).await;
    // A gateway reserves the next batch and dies before ClickHouse has seen the insert.
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: records[0].producer, epoch: records[0].epoch, first_seq: 2, last_seq: 3, rows: 0 };
    let k = store.reserve(&t, 2, &intent).await.unwrap();
    // The next gateway starts, settles it as nothing stored, and a batch of the other stream is published past it.
    store.recover(&t).await.unwrap();
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &sample_lines(&records[0], 2))).await.unwrap().status(), StatusCode::OK);
    let asked = store.published(&t).await.unwrap();
    assert!(asked > k + 1, "published past the settled insert");
    let before = store.read(&t, Some(asked)).await.unwrap();
    // Now the lost request reaches ClickHouse and stores its rows under the positions it was given.
    let late: Vec<Row> = records[2..4].iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert(&t, &intent.query_id, &late).await.unwrap();
    assert_eq!(store.read(&t, Some(asked)).await.unwrap(), before, "asked again by the same K, the same answer");
    // The agent sends the batch again, and it is stored once, at new positions.
    send_all(&store, &t, &records[2..], 4).await;
    let all = store.read(&t, None).await.unwrap();
    assert_eq!(all.iter().map(|s| s.record.seq).collect::<Vec<_>>(), (0..6).collect::<Vec<_>>());
    assert!(all.iter().filter(|s| s.record.seq >= 2).all(|s| s.k > asked), "not under the void positions");
}

#[tokio::test]
async fn an_insert_that_stored_part_of_its_lines_is_void_and_they_are_stored_again() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("partial");
    let records = host(1, 4);
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: records[0].producer, epoch: records[0].epoch, first_seq: 0, last_seq: 3, rows: 0 };
    let k = store.reserve(&t, 4, &intent).await.unwrap();
    // Two of its four lines got in.
    let part: Vec<Row> = records[..2].iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert(&t, &intent.query_id, &part).await.unwrap();
    store.settle(&t).await.unwrap();
    assert_eq!(store.read(&t, None).await.unwrap(), vec![], "a part is not a batch: nothing of it is read");
    send_all(&store, &t, &records, 4).await;
    assert_eq!(store.read(&t, None).await.unwrap().iter().map(|s| s.record.seq).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
}

#[tokio::test]
async fn samples_whose_answer_was_lost_are_found_stored_once() {
    let Some(good) = store().await else { return };
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let proxied = Arc::new(SqlStore::connect(&url, &password, &postgres).await.unwrap().with_clickhouse(&faulty_clickhouse(url.clone(), Arc::clone(&down)).await));
    let t = tenant("lost-samples");
    let records = host(1, 1);
    let lines = sample_lines(&records[0], 3);
    // Every insert's answer is lost on the way back: the gateway finds out what was stored.
    assert_eq!(router(Arc::clone(&proxied)).oneshot(samples_batch(&t, &lines)).await.unwrap().status(), StatusCode::OK);
    assert_eq!(router(Arc::new(good)).oneshot(samples_batch(&t, &lines)).await.unwrap().status(), StatusCode::OK);
    let k = proxied.published(&t).await.unwrap();
    assert_eq!(k, 6);
    let rows = proxied.read_samples(&t, &infr_server::store::SampleQuery { producer: None, subjects: None, subject_prefixes: None, limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k }).await.unwrap();
    assert_eq!(loads(&rows), vec![0.0, 1.0, 2.0], "each line once");
}

#[tokio::test]
async fn samples_are_read_by_k_and_by_subject_and_a_run_of_samples_alone_is_not_on_the_roster() {
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("samples-read");
    let records = host(2, 1);
    let lines = sample_lines(&records[0], 4);
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &lines[..4])).await.unwrap().status(), StatusCode::OK);
    let early = store.published(&t).await.unwrap();
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &lines[4..])).await.unwrap().status(), StatusCode::OK);
    let late = store.published(&t).await.unwrap();
    let ask = |k: u64, subjects: Option<Vec<String>>| infr_server::store::SampleQuery { producer: Some(records[0].producer), subjects, subject_prefixes: None, limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k };
    assert_eq!(loads(&store.read_samples(&t, &ask(early, None)).await.unwrap()), vec![0.0, 1.0]);
    assert_eq!(loads(&store.read_samples(&t, &ask(late, None)).await.unwrap()), vec![0.0, 1.0, 2.0, 3.0]);
    let host_subject = serde_json::to_string(&infr_model::v2::Subject::Host).unwrap();
    assert_eq!(loads(&store.read_samples(&t, &ask(late, Some(vec![host_subject]))).await.unwrap()).len(), 4);
    assert_eq!(store.read_samples(&t, &ask(late, Some(vec!["{\"cgroup\":{\"path\":\"/x'y\",\"inode\":1}}".into()]))).await.unwrap(), vec![], "a subject is a value, quotes and all");
    let rules = Rules::default();
    assert!(store.marks(&t, late, u64::MAX / 2, &rules).await.unwrap().runs.is_empty(), "no run of samples on the roster");
    assert_eq!(store.read(&t, None).await.unwrap(), vec![]);
}

/// Each producer's newest host sample by K: the host's own, not a cgroup's sampled later.
#[tokio::test]
async fn the_latest_host_samples_are_each_producers_newest_by_k() {
    let Some(store) = store().await else { return };
    latest_host_samples(Arc::new(store), &tenant("samples-latest")).await;
}

#[tokio::test]
async fn the_latest_host_samples_are_each_producers_newest_by_k_in_memory() {
    latest_host_samples(Arc::new(infr_server::store_memory::MemoryStore::default()), &tenant("samples-latest")).await;
}

/// The same, and of the samples since a time alone: older ones are not read, however many.
async fn latest_host_samples<S: Store>(store: Arc<S>, t: &str) {
    use infr_model::v2::{Body as RecordBody, Samples, Subject};
    let t = t.to_string();
    let (one, two) = (&host(4, 1)[0], &host(5, 1)[0]);
    let lines = sample_lines(one, 4);
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &lines[..4])).await.unwrap().status(), StatusCode::OK);
    let early = store.published(&t).await.unwrap();
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &lines[4..])).await.unwrap().status(), StatusCode::OK);
    // The other host's last line is a cgroup's, a minute after its host sample.
    let mut other = sample_lines(two, 1);
    let mut cgroup = other[0].clone();
    (cgroup.seq, cgroup.wall_ns) = (2, cgroup.wall_ns + 60 * S);
    cgroup.body = RecordBody::Samples(Samples { subject: Subject::Cgroup { path: "/system.slice/x.service".into(), inode: 1 }, values: std::collections::BTreeMap::from([("tasks".to_string(), 1.0)]) });
    other.push(cgroup);
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &other)).await.unwrap().status(), StatusCode::OK);
    let late = store.published(&t).await.unwrap();
    let at = |ticks: u64, run: &Record| run.wall_ns + ticks * 15 * S;
    assert_eq!(store.latest_host_samples(&t, early, 0).await.unwrap(), std::collections::BTreeMap::from([(one.producer, at(2, one))]));
    assert_eq!(store.latest_host_samples(&t, late, 0).await.unwrap(), std::collections::BTreeMap::from([(one.producer, at(4, one)), (two.producer, at(1, two))]));
    // Since the first host's third tick: the other's host sample is older, and only its cgroup's is not.
    assert_eq!(store.latest_host_samples(&t, late, at(3, one)).await.unwrap(), std::collections::BTreeMap::from([(one.producer, at(4, one))]));
    assert_eq!(store.latest_host_samples(&t, late, at(4, one) + 1).await.unwrap(), std::collections::BTreeMap::new());
}

#[tokio::test]
async fn samples_are_read_by_cgroup_path_whatever_the_inode_and_up_to_a_limit() {
    use infr_model::v2::{Body as RecordBody, Samples, Subject, V2};
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let t = tenant("samples-prefix");
    let run = &host(3, 1)[0];
    let escaped = "/system.slice/a\\b'\t\n%_";
    let subjects = [
        Subject::Cgroup { path: "/system.slice/web.service".into(), inode: 11 },
        Subject::Cgroup { path: "/system.slice/web.service".into(), inode: 12 },
        Subject::Cgroup { path: "/system.slice/web.service/worker".into(), inode: 13 },
        Subject::Cgroup { path: "/system.slice/it's.service".into(), inode: 14 },
        Subject::Host,
        Subject::Cgroup { path: escaped.into(), inode: 15 },
    ];
    let lines: Vec<Record> = subjects.iter().enumerate().map(|(i, subject)| Record { v: V2, producer: run.producer, epoch: run.epoch, seq: i as u64, boot_id: run.boot_id.clone(), boot_ns: S, wall_ns: run.wall_ns + S, body: RecordBody::Samples(Samples { subject: subject.clone(), values: std::collections::BTreeMap::from([("tasks".to_string(), i as f64)]) }) }).collect();
    assert_eq!(router(Arc::clone(&store)).oneshot(samples_batch(&t, &lines)).await.unwrap().status(), StatusCode::OK);
    let k = store.published(&t).await.unwrap();
    let prefix = |path: &str| {
        let full = serde_json::to_string(&Subject::Cgroup { path: path.into(), inode: 0 }).unwrap();
        full[..full.find("\"inode\"").unwrap()].to_string()
    };
    let ask = |prefixes: Vec<String>, exact: Option<Vec<String>>, limit: Option<usize>| infr_server::store::SampleQuery { producer: Some(run.producer), subjects: exact, subject_prefixes: Some(prefixes), limit, from_wall_ns: 0, to_wall_ns: u64::MAX, k };
    // In order of value: the store orders rows by subject, not by when they were written.
    let tasks = |rows: Vec<infr_server::store::SampleRow>| {
        let mut v: Vec<f64> = rows.iter().map(|r| r.value).collect();
        v.sort_by(f64::total_cmp);
        v
    };
    assert_eq!(tasks(store.read_samples(&t, &ask(vec![prefix("/system.slice/web.service")], None, None)).await.unwrap()), vec![0.0, 1.0], "both incarnations, and not the cgroup below");
    assert_eq!(tasks(store.read_samples(&t, &ask(vec![prefix("/system.slice/it's.service")], None, None)).await.unwrap()), vec![3.0], "a quote in a path is a value");
    assert_eq!(tasks(store.read_samples(&t, &ask(vec![prefix(escaped)], None, None)).await.unwrap()), vec![5.0]);
    let exact = subjects.iter().filter(|s| matches!(s, Subject::Host | Subject::Cgroup { inode: 15, .. })).map(|s| serde_json::to_string(s).unwrap()).collect();
    assert_eq!(tasks(store.read_samples(&t, &ask(vec![], Some(exact), None)).await.unwrap()), vec![4.0, 5.0]);
    assert_eq!(tasks(store.read_samples(&t, &ask(vec![prefix("/system.slice/web.service/worker")], Some(vec!["\"host\"".into()]), None)).await.unwrap()), vec![2.0, 4.0], "a prefix or an exact subject");
    assert_eq!(store.read_samples(&t, &ask(vec![], None, Some(2))).await.unwrap().len(), 0, "an empty list of prefixes names nothing");
    assert_eq!(store.read_samples(&t, &ask(vec!["{".into()], None, Some(2))).await.unwrap().len(), 2, "a limit");
}

/// One host's lines as the overview reads them: at every tick, a cgroup for each pod, the
/// process in it, and the tick's own line. With the subjects and the prefixes that name them.
fn pods_lines(run: &Record, pods: usize, ticks: u64) -> (Vec<Record>, Vec<String>, Vec<String>) {
    use infr_model::v2::{Body as RecordBody, ProcessKey, Samples, Subject, Tick, V2};
    let cgroup = |i: usize| Subject::Cgroup { path: format!("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{:08x}_{:04x}_4b0c_9d14_{:012x}.slice", i * 7919, i, i * 104_729), inode: 1_000 + i as u64 };
    let process = |i: usize| Subject::Process { key: ProcessKey { boot_id: run.boot_id.clone(), pid: 50_000 + i as u32, start_ticks: 3_232_000 + i as u64 } };
    let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<std::collections::BTreeMap<_, _>>();
    let mut lines = Vec::new();
    for t in 0..ticks {
        let at = (t + 1) * 15 * S;
        let mut line = |body: RecordBody| lines.push(Record { v: V2, producer: run.producer, epoch: run.epoch, seq: lines.len() as u64, boot_id: run.boot_id.clone(), boot_ns: at, wall_ns: run.wall_ns + at, body });
        for i in 0..pods {
            // In quarters: every value is read back as it was written.
            let cpu = (t * (i as u64 + 1)) as f64 / 4.0;
            line(RecordBody::Samples(Samples { subject: cgroup(i), values: values(&[("cpu_seconds", cpu), ("cpu_limit_cores", 2.0), ("memory_working_set_bytes", (100 + i) as f64 * 1e6)]) }));
            line(RecordBody::Samples(Samples { subject: process(i), values: values(&[("cpu_seconds", cpu / 2.0),("memory_rss_bytes", (90 + i) as f64 * 1e6)]) }));
        }
        line(RecordBody::Tick(Tick { id: t + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
    }
    let prefix = |i: usize| {
        let full = serde_json::to_string(&cgroup(i)).unwrap();
        full[..full.find("\"inode\"").unwrap()].to_string()
    };
    let exact = std::iter::once(String::new()).chain((0..pods).map(|i| serde_json::to_string(&process(i)).unwrap())).collect();
    (lines, exact, (0..pods).map(prefix).collect())
}

/// Stores sample lines at the next positions and notes them, as the gateway does.
async fn put_samples<S: Store>(store: &S, t: &str, lines: &[Record]) {
    let (first, last) = (&lines[0], &lines[lines.len() - 1]);
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Samples, producer: first.producer, epoch: first.epoch, first_seq: first.seq, last_seq: last.seq, rows: 0 };
    let k = store.reserve(t, lines.len() as u64, &intent).await.unwrap();
    let rows: Vec<Row> = lines.iter().cloned().enumerate().map(|(i, record)| row(k + i as u64, record)).collect();
    store.insert_samples(t, &intent.query_id, &rows).await.unwrap();
    let seqs = infr_server::store::runs(lines.iter().map(|r| r.seq));
    store.acknowledge(t, Stream::Samples, first.producer, first.epoch, &seqs, k + lines.len() as u64 - 1, Some(&intent.query_id)).await.unwrap();
}

/// The most memory a read of this tenant's samples took, by ClickHouse's own log of its queries.
async fn samples_read_memory(t: &str) -> u64 {
    let (url, password) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap());
    let http = reqwest::Client::new();
    let ask = |sql: String| http.post(&url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &password).body(sql).send();
    ask("SYSTEM FLUSH LOGS query_log".into()).await.unwrap();
    let text = ask(format!("SELECT max(memory_usage) FROM system.query_log WHERE event_date >= yesterday() AND type = 'QueryFinish' AND query LIKE 'SELECT %FROM metric_samples WHERE %' AND query LIKE '%{t}%' AND query LIKE '%ORDER BY subject%'")).await.unwrap().text().await.unwrap();
    text.trim().parse().unwrap()
}

/// What the overview reads of a host of many pods, over a long window, with lines stored twice:
/// each line once, at its first position, as the store in memory reads them. Read in the
/// table's order, nothing is held whole: the read holds a few blocks of each part it reads,
/// however many rows it answers.
#[tokio::test]
async fn many_samples_are_read_in_little_memory_and_each_line_once() {
    let Some(sql) = store().await else { return };
    let memory = infr_server::store_memory::MemoryStore::default();
    let t = tenant("samples-many");
    let run = &host(6, 1)[0];
    let (lines, exact, prefixes) = pods_lines(run, 30, 600);
    for chunk in lines.chunks(61 * 60) {
        put_samples(&sql, &t, chunk).await;
        put_samples(&memory, &t, chunk).await;
    }
    // A stretch stored twice, at later positions: the reads keep its first.
    let again = &lines[61 * 300..61 * 330];
    put_samples(&sql, &t, again).await;
    put_samples(&memory, &t, again).await;
    let k = sql.published(&t).await.unwrap();
    assert_eq!(k, memory.published(&t).await.unwrap());
    let ask = |limit: Option<usize>| infr_server::store::SampleQuery { producer: Some(run.producer), subjects: Some(exact.clone()), subject_prefixes: Some(prefixes.clone()), limit, from_wall_ns: run.wall_ns, to_wall_ns: run.wall_ns + 601 * 15 * S, k };
    let read = sql.read_samples(&t, &ask(None)).await.unwrap();
    assert_eq!(read.len(), 600 * (30 * 5 + 1), "each line's values once");
    assert!(read == memory.read_samples(&t, &ask(None)).await.unwrap(), "the same rows, in the same order, as the store in memory reads");
    // Cut within the stretch stored twice: the rows up to the limit, each once.
    let half = read.len() / 2;
    assert!(sql.read_samples(&t, &ask(Some(half))).await.unwrap() == read[..half], "a limit is of the rows each once");
    let used = samples_read_memory(&t).await;
    assert!(used < 48 << 20, "a read of {} rows took {} MiB of the database's memory", read.len(), used >> 20);
}

/// A proxy to ClickHouse that answers each question of one of these tables as ClickHouse answers
/// a question it refuses, with this text, and passes on the rest.
async fn refusing_clickhouse(real: String, tables: &'static [&'static str], refusal: &'static str) -> String {
    use axum::extract::{Request, State};
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = (real, reqwest::Client::new());
    let app = axum::Router::new().fallback(move |State((real, http)): State<(String, reqwest::Client)>, request: Request| async move {
        let query = request.uri().query().unwrap_or("").to_string();
        let headers = request.headers().clone();
        let body = http_body_util::BodyExt::collect(request.into_body()).await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&body);
        if text.starts_with("SELECT") && tables.iter().any(|t| text.contains(&format!("FROM {t} "))) {
            return (StatusCode::INTERNAL_SERVER_ERROR, refusal).into_response();
        }
        let mut forwarded = http.post(format!("{real}/?{query}")).body(body.clone());
        for name in ["x-clickhouse-user", "x-clickhouse-key"] {
            if let Some(v) = headers.get(name) {
                forwarded = forwarded.header(name, v.to_str().unwrap());
            }
        }
        let answer = forwarded.send().await.unwrap();
        let (status, text) = (answer.status().as_u16(), answer.text().await.unwrap());
        (StatusCode::from_u16(status).unwrap(), text).into_response()
    });
    tokio::spawn(async move { axum::serve(listener, app.with_state(state)).await.unwrap() });
    url
}

/// A read of a project's sources spends its rows by what ClickHouse says it read: without that
/// count, through a proxy that passes no headers, it is not answered, rather than answered as a
/// read of no rows that leaves the next read the whole allowance.
#[tokio::test]
async fn a_sources_read_whose_rows_are_not_counted_is_not_answered() {
    let Some(good) = store().await else { return };
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let t = tenant("uncounted");
    let sender = infr_server::store::Sender { tenant: t.clone(), name: "s".into(), id: Id128(0x77), scope: "cluster:lab".into(), project: None };
    let body = common::log_request("web", 3);
    infr_server::otlp_http::ingest(&good, &sender, infr_server::otlp::Signal::Logs, &body, infr_server::otlp::decode(infr_server::otlp::Signal::Logs, &body).unwrap(), infr_server::otlp_http::now_ns()).await.unwrap();
    let now = infr_server::otlp_http::now_ns();
    let read = infr_server::store::SourcesRead { from_ns: now - 600 * S, to_ns: now + 60 * S, k: u64::MAX, senders: vec![sender.id], resources: vec![std::collections::BTreeMap::from([("service.name".to_string(), "web".to_string())])], max_sources: 10_000, max_rows: 5_000_000 };
    let counted = good.app_sources_for(&t, &read).await.unwrap().unwrap();
    assert!(counted.examined_rows > 0 && counted.sources.len() == 1, "{} rows, {} sources", counted.examined_rows, counted.sources.len());
    let proxy = refusing_clickhouse(url.clone(), &[], "").await;
    let uncounted = SqlStore::connect(&url, &password, &postgres).await.unwrap().with_clickhouse(&proxy);
    match uncounted.app_sources_for(&t, &read).await {
        Err(infr_server::store::StoreError::Unavailable(why)) => assert!(why.contains("rows it read"), "{why}"),
        other => panic!("answered with no count of the rows read: {other:?}"),
    }
}

/// What ClickHouse said when the whole server's memory was taken, and when one question passed its own part.
const ALL_TAKEN: &str = "Code: 241. DB::Exception: (total) memory limit exceeded: would use 430.36 MiB (attempt to allocate chunk of 48.09 MiB), current RSS: 1.22 GiB, maximum: 1.25 GiB. OvercommitTracker decision: Query was selected to stop by OvercommitTracker: While executing MergeTreeSelect(pool: ReadPoolInOrder, algorithm: InOrder). (MEMORY_LIMIT_EXCEEDED) (version 26.8.44.3 (official build))";
const PART_PASSED: &str = "Code: 241. DB::Exception: Query memory limit exceeded: would use 130.02 MiB (attempt to allocate chunk of 4.28 MiB), maximum: 128.00 MiB: While executing MergeTreeSelect(pool: ReadPoolInOrder, algorithm: InOrder). (MEMORY_LIMIT_EXCEEDED) (version 26.8.44.3 (official build))";

/// A question ClickHouse refuses is answered in plain words, never in ClickHouse's: when the
/// database could not answer then, that it is asked again at the next refresh; when the question
/// passed its own part of the database, how to make it smaller.
#[tokio::test]
async fn a_question_clickhouse_refuses_is_answered_in_plain_words() {
    let Some(_good) = store().await else { return };
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let cases = [
        (ALL_TAKEN, "/v1/metrics/host?producers=00000000000000000000000000000009&from=1&to=2", StatusCode::SERVICE_UNAVAILABLE, "asked again at the next refresh"),
        (ALL_TAKEN, "/v1/app/logs?from=1&to=2", StatusCode::SERVICE_UNAVAILABLE, "asked again at the next refresh"),
        (PART_PASSED, "/v1/metrics/host?producers=00000000000000000000000000000009&from=1&to=2", StatusCode::BAD_REQUEST, "ask a shorter window"),
        (PART_PASSED, "/v1/app/logs?from=1&to=2", StatusCode::BAD_REQUEST, "ask a shorter window"),
    ];
    for (refusal, uri, want, says) in cases {
        let proxy = refusing_clickhouse(url.clone(), &["metric_samples", "app_logs"], refusal).await;
        let store = Arc::new(SqlStore::connect(&url, &password, &postgres).await.unwrap().with_clickhouse(&proxy));
        let request = Request::get(uri).header("authorization", "Bearer token").body(Body::empty()).unwrap();
        let answer = infr_server::api::router(store, tenant("refused"), "token".into()).oneshot(request).await.unwrap();
        let status = answer.status();
        let body: serde_json::Value = serde_json::from_slice(&http_body_util::BodyExt::collect(answer.into_body()).await.unwrap().to_bytes()).unwrap();
        let error = body["error"].as_str().unwrap_or_default();
        assert_eq!(status, want, "{uri}: {body}");
        assert!(error.contains(says), "{uri}: {error}");
        for theirs in ["ClickHouse", "Code: 241", "DB::Exception", "MEMORY_LIMIT_EXCEEDED", "OvercommitTracker", "MiB"] {
            assert!(!error.contains(theirs), "{uri}: ClickHouse's own words reach the page: {error}");
        }
    }
}

/// The settings ClickHouse ran each of this tenant's questions of a table with.
async fn settings_of(t: &str, table: &str) -> Vec<serde_json::Map<String, serde_json::Value>> {
    let (url, password) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap());
    let http = reqwest::Client::new();
    let ask = |sql: String| http.post(&url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &password).body(sql).send();
    ask("SYSTEM FLUSH LOGS query_log".into()).await.unwrap();
    let text = ask(format!("SELECT Settings FROM system.query_log WHERE event_date >= yesterday() AND type = 'QueryFinish' AND query LIKE 'SELECT %FROM {table} %' AND query LIKE '%{t}%' FORMAT JSONEachRow")).await.unwrap().text().await.unwrap();
    text.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["Settings"].as_object().unwrap().clone()).collect()
}

/// Each question of samples, and each app question, may take only its own part of the
/// database's memory, whatever else runs: past a part of that, it sorts and groups on disk, by
/// a threshold of its own and not by how much memory the database has free.
#[tokio::test]
async fn each_samples_and_app_question_has_a_part_of_the_memory_and_spills_past_it() {
    use infr_server::app_logs::{Filter, LogsRead, Order};
    let Some(store) = store().await else { return };
    let t = tenant("capped");
    let run = &host(7, 1)[0];
    let (lines, exact, prefixes) = pods_lines(run, 2, 4);
    put_samples(&store, &t, &lines).await;
    let k = store.published(&t).await.unwrap();
    // One producer's, read in the table's order, and every producer's, sorted whole.
    for producer in [Some(run.producer), None] {
        let read = store.read_samples(&t, &infr_server::store::SampleQuery { producer, subjects: Some(exact.clone()), subject_prefixes: Some(prefixes.clone()), limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k }).await.unwrap();
        assert_eq!(read.len(), 4 * (2 * 5 + 1));
    }
    assert_eq!(store.latest_host_samples(&t, k, 0).await.unwrap().len(), 0, "no host sample");
    let logs = LogsRead { filter: Filter { from_ns: 0, to_ns: u64::MAX, k, ..Default::default() }, order: Order::parse("newest").unwrap(), limit: 10, after: None };
    assert_eq!(store.read_logs(&t, &logs).await.unwrap().unwrap().len(), 0);
    let number = |s: &serde_json::Map<String, serde_json::Value>, name: &str| s.get(name).and_then(|v| v.as_str()).and_then(|v| v.parse::<f64>().ok());
    let questions = [("metric_samples", 3, vec!["sort"]), ("app_logs", 2, vec!["sort", "group_by"])];
    for (table, asked, spills) in questions {
        let all = settings_of(&t, table).await;
        assert_eq!(all.len(), asked, "{table}: {all:?}");
        for s in &all {
            let cap = number(s, "max_memory_usage").unwrap_or(0.0);
            assert!(cap > 0.0 && cap <= (256 << 20) as f64, "{table}: a question may take {cap} bytes: {s:?}");
            for what in &spills {
                let past = number(s, &format!("max_bytes_before_external_{what}")).unwrap_or(0.0);
                assert!(past > 0.0 && past <= cap / 2.0, "{table}: a {what} spills past {past} bytes, of {cap}: {s:?}");
                assert_eq!(number(s, &format!("max_bytes_ratio_before_external_{what}")), Some(0.0), "{table}: by its own threshold: {s:?}");
            }
        }
    }
}

/// A proxy to ClickHouse that passes everything on and keeps the text of each statement.
async fn recording_clickhouse(real: String, database: Option<String>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    recording_clickhouse_with_refusal(real, database, None).await
}

async fn recording_clickhouse_with_refusal(real: String, database: Option<String>, refuse: Option<&'static str>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::extract::{Request, State};
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let state = (real, reqwest::Client::new(), database, Arc::clone(&asked));
    let app = axum::Router::new().fallback(move |State((real, http, database, asked)): State<(String, reqwest::Client, Option<String>, Arc<std::sync::Mutex<Vec<String>>>)>, request: Request| async move {
        let query = request.uri().query().unwrap_or("").to_string();
        let headers = request.headers().clone();
        let body = http_body_util::BodyExt::collect(request.into_body()).await.unwrap().to_bytes();
        asked.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
        if refuse.is_some_and(|sql| body.starts_with(sql.as_bytes())) {
            return (StatusCode::SERVICE_UNAVAILABLE, "backfill was not submitted".to_string()).into_response();
        }
        let mut forwarded = http.post(format!("{real}/?{query}")).body(body.clone());
        // A backfill on the old installation can take longer than a dashboard query.
        if database.is_some() && String::from_utf8_lossy(&body).contains("MATERIALIZE INDEX") {
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(31)).await;
            tokio::time::resume();
        }
        if let Some(db) = database { forwarded = forwarded.header("X-ClickHouse-Database", db); }
        for name in ["x-clickhouse-user", "x-clickhouse-key"] {
            if let Some(v) = headers.get(name) {
                forwarded = forwarded.header(name, v.to_str().unwrap());
            }
        }
        let answer = forwarded.send().await.unwrap();
        let status = answer.status().as_u16();
        let mut headers = axum::http::HeaderMap::new();
        if let Some(summary) = answer.headers().get("x-clickhouse-summary") {
            headers.insert("x-clickhouse-summary", summary.clone());
        }
        (StatusCode::from_u16(status).unwrap(), headers, answer.bytes().await.unwrap()).into_response()
    });
    tokio::spawn(async move { axum::serve(listener, app.with_state(state)).await.unwrap() });
    (url, asked)
}

/// A store checks the catalogs at startup. Reads on that store do not check them again.
#[tokio::test]
async fn a_store_opening_prepared_databases_checks_each_schema_once() {
    let Some(prepared) = store().await else { return };
    prepared.stored_rows("test").await.unwrap();
    let (url, password, postgres) = (std::env::var("INFR_CLICKHOUSE_URL").unwrap(), std::env::var("INFR_CLICKHOUSE_PASSWORD").unwrap(), std::env::var("INFR_POSTGRES_URL").unwrap());
    let (proxy, asked) = recording_clickhouse(url, None).await;
    let reopened = SqlStore::connect(&proxy, &password, &postgres).await.unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1, "connect checks the ClickHouse catalog once");
    let t = tenant("schema-once");
    reopened.stored_rows(&t).await.unwrap();
    reopened.stored_rows(&t).await.unwrap();
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3, "two reads should check the ClickHouse schema once: {asked:?}");
    assert!(asked.iter().all(|q| q.starts_with("SELECT")));
}

/// Damage only this test's pair. Inspect the catalog again after every refused start.
#[tokio::test]
async fn a_marked_store_refuses_missing_objects_before_any_preparation() {
    let Some(env) = common::sql_env() else { return };
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let (pg, connection) = tokio_postgres::connect(pair.url.as_str(), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let http = reqwest::Client::new();
    let sql = async |query: String| http.post(&env.clickhouse).header("X-ClickHouse-Key", &env.password).body(query).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    sql(format!("CREATE DATABASE {db}")).await;
    let (proxy, asked) = recording_clickhouse(env.clickhouse.clone(), Some(db.clone())).await;
    let open = |gateway| SqlStore::open(&proxy, &env.password, pair.url.as_str(), gateway);
    let mut failures = Vec::new();
    let refused = |result: Result<SqlStore, _>, name: &str| match result {
        Err(infr_server::store::StoreError::Unavailable(why)) if why.contains(name) && why.contains("restore") => None,
        Err(e) => Some(format!("{name}: {e:?}")),
        Ok(_) => Some(format!("start accepted missing {name}")),
    };
    drop(open(true).await.unwrap());
    // The journal has given out a position: PostgreSQL may hold acknowledgements of what is lost.
    pg.batch_execute("INSERT INTO log_position (tenant, next_k, published_k, acked_k) VALUES ('test', 2, 1, 1)").await.unwrap();
    for table in ["infrensic_records", "metric_samples", "app_points", "app_logs", "app_spans"] {
        let ddl = sql(format!("SELECT create_table_query FROM system.tables WHERE database='{db}' AND name='{table}' FORMAT TSVRaw")).await;
        sql(format!("DROP TABLE {db}.{table} SYNC")).await;
        asked.lock().unwrap().clear();
        for gateway in [true, false] {
            failures.extend(refused(open(gateway).await, table));
        }
        let count = sql(format!("EXISTS TABLE {db}.{table}")).await;
        if count.trim() != "0" || asked.lock().unwrap().iter().any(|q| !q.starts_with("SELECT")) {
            failures.push(format!("preparation changed ClickHouse with {table} missing"));
        }
        sql(ddl).await;
    }
    for (table, change, name) in [("app_logs", "DROP COLUMN", "read_route"), ("app_points", "DROP PROJECTION", "stream_match"),
                                  ("metric_samples", "DROP COLUMN", "note"), ("app_logs", "DROP INDEX", "receipt_clock_time")] {
        sql(format!("ALTER TABLE {db}.{table} {change} {name}")).await;
        failures.extend(refused(open(true).await, name));
        // A genuine older marker still takes the upgrade path.
        if table == "metric_samples" {
            sql(format!("ALTER TABLE {db}.{table} ADD COLUMN note String CODEC(ZSTD(3))")).await;
        }
        sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 5'")).await;
        if open(false).await.is_ok() {
            failures.push(format!("a helper opened schema 5 after {change} {name}"));
        }
        let repaired = open(true).await.unwrap();
        repaired.stored_rows("test").await.unwrap();
    }
    // A damaged data store must stop a pending journal upgrade before it changes the marker.
    pg.batch_execute("DROP FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint,bigint)").await.unwrap();
    pg.batch_execute(include_str!("fixtures/journal-receipt.sql")).await.unwrap();
    let claim = "infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint)";
    sql(format!("ALTER TABLE {db}.app_logs DROP COLUMN read_route")).await;
    failures.extend(refused(open(true).await, "read_route"));
    let marker: String = pg.query_one(&format!("SELECT obj_description('{claim}'::regprocedure,'pg_proc')"), &[]).await.unwrap().get(0);
    assert_eq!(marker, "infrensic receipt layout 3", "startup changed PostgreSQL before checking ClickHouse");
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 5'")).await;
    drop(open(true).await.unwrap());
    pg.batch_execute("DROP FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint,bigint); ALTER TABLE log_position RENAME TO held_positions").await.unwrap();
    pg.batch_execute(include_str!("fixtures/journal-receipt.sql")).await.unwrap();
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT ''")).await;
    sql(format!("DROP TABLE {db}.app_spans SYNC")).await;
    failures.extend(refused(open(true).await, "log_position"));
    assert!(pg.query_one("SELECT to_regclass('log_position') IS NULL", &[]).await.unwrap().get::<_, bool>(0), "the absent journal was recreated");
    pg.batch_execute("ALTER TABLE held_positions RENAME TO log_position").await.unwrap();
    pg.batch_execute("DELETE FROM log_position").await.unwrap();
    drop(open(true).await.unwrap());
    pg.batch_execute("ALTER TABLE app_receipt DROP COLUMN why").await.unwrap();
    failures.extend(refused(open(true).await, "why"));
    pg.batch_execute("ALTER TABLE app_receipt ADD COLUMN why text; DROP INDEX ingest_token_live_name").await.unwrap();
    failures.extend(refused(open(true).await, "ingest_token_live_name"));
    pg.batch_execute("CREATE UNIQUE INDEX ingest_token_live_name ON ingest_token (tenant, name) WHERE NOT revoked; DROP TABLE kept_version").await.unwrap();
    failures.extend(refused(open(true).await, "kept_version"));
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 5'")).await;
    failures.extend(refused(open(true).await, "kept_version"));
    let marker = sql(format!("SELECT comment FROM system.tables WHERE database='{db}' AND name='infrensic_records'")).await;
    assert_eq!(marker.trim(), "infrensic store schema 5", "startup changed ClickHouse before checking PostgreSQL");
    sql(format!("DROP DATABASE {db} SYNC")).await;
    drop(pg);
    pair.remove().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A first start that stopped part way through ClickHouse's tables is finished by the next, as
/// long as the journal has given out no position. Once it has, the same tables are a loss.
#[tokio::test]
async fn an_interrupted_first_start_is_finished_only_while_the_journal_is_unused() {
    let Some(env) = common::sql_env() else { return };
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let (pg, connection) = tokio_postgres::connect(pair.url.as_str(), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let http = reqwest::Client::new();
    let sql = async |query: String| http.post(&env.clickhouse).header("X-ClickHouse-Key", &env.password).body(query).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    sql(format!("CREATE DATABASE {db}")).await;
    let (proxy, _) = recording_clickhouse(env.clickhouse.clone(), Some(db.clone())).await;
    let open = |gateway| SqlStore::open(&proxy, &env.password, pair.url.as_str(), gateway);
    let mut failures = Vec::new();
    let unfinished = async || {
        sql(format!("DROP TABLE {db}.app_spans SYNC")).await;
        sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT ''")).await;
    };
    drop(open(true).await.unwrap());
    // PostgreSQL prepared, and ClickHouse stopped after its first tables, or before any.
    unfinished().await;
    if open(false).await.is_ok() {
        failures.push("a helper finished the first start".to_string());
    }
    drop(open(true).await.unwrap());
    for table in ["infrensic_records", "metric_samples", "app_points", "app_logs", "app_spans"] {
        sql(format!("DROP TABLE {db}.{table} SYNC")).await;
    }
    drop(open(true).await.unwrap());
    let marker = sql(format!("SELECT comment FROM system.tables WHERE database='{db}' AND name='infrensic_records'")).await;
    assert_eq!(marker.trim(), "infrensic store schema 6");
    pg.batch_execute("INSERT INTO log_position (tenant, next_k, published_k, acked_k) VALUES ('test', 2, 1, 1)").await.unwrap();
    unfinished().await;
    match open(true).await {
        Err(infr_server::store::StoreError::Unavailable(why)) if why.contains("app_spans") && why.contains("restore") => {}
        other => failures.push(format!("an older marker without app_spans after a position was given: {:?}", other.err())),
    }
    for table in ["infrensic_records", "metric_samples", "app_points", "app_logs"] {
        sql(format!("DROP TABLE {db}.{table} SYNC")).await;
    }
    match open(true).await {
        Err(infr_server::store::StoreError::Unavailable(why)) if why.contains("infrensic_records") && why.contains("restore") => {}
        other => failures.push(format!("an empty ClickHouse after a position was given: {:?}", other.err())),
    }
    let left = sql(format!("SELECT count() FROM system.tables WHERE database='{db}'")).await;
    sql(format!("DROP DATABASE {db} SYNC")).await;
    drop(pg);
    pair.remove().await;
    assert_eq!(left.trim(), "0", "a refused start made tables");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The bulk load is a writer: it prepares an empty pair under its claim, as the server does.
#[tokio::test]
async fn the_bulk_load_prepares_an_empty_pair_under_its_claim() {
    let Some(env) = common::sql_env() else { return };
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let http = reqwest::Client::new();
    let sql = async |query: String| http.post(&env.clickhouse).header("X-ClickHouse-Key", &env.password).body(query).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    sql(format!("CREATE DATABASE {db}")).await;
    let mut clickhouse = reqwest::Url::parse(&env.clickhouse).unwrap();
    clickhouse.query_pairs_mut().append_pair("database", db);
    let empty = tempfile::NamedTempFile::new().unwrap();
    let run = |command: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_infr-server")).args(command)
        .env("INFR_CLICKHOUSE_URL", clickhouse.as_str()).env("INFR_CLICKHOUSE_PASSWORD", &env.password).env("INFR_POSTGRES_URL", pair.url.as_str())
        .env_remove("INFR_POSTGRES_PASSWORD_FILE").env_remove("INFR_CLICKHOUSE_PASSWORD_FILE").output().unwrap();
    let helper = run(&["ingest-token", "--revoke", "--name", "nobody"]);
    let loaded = run(&["load", "--records", empty.path().to_str().unwrap(), "--as-recorded"]);
    let marker = sql(format!("SELECT comment FROM system.tables WHERE database='{db}' AND name='infrensic_records'")).await;
    sql(format!("DROP DATABASE {db} SYNC")).await;
    pair.remove().await;
    assert!(String::from_utf8_lossy(&helper.stderr).contains("start infr-server serve"), "a helper refuses an empty pair: {}", String::from_utf8_lossy(&helper.stderr));
    assert!(loaded.status.success(), "the load prepares an empty pair: {}", String::from_utf8_lossy(&loaded.stderr));
    assert_eq!(marker.trim(), "infrensic store schema 6");
}

/// The previous marker must upgrade rows that already hold attributes, including an absent one.
#[tokio::test]
async fn previous_clickhouse_marker_installs_log_fields_on_existing_rows() {
    let Some(env) = common::sql_env() else { return };
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let http = reqwest::Client::new();
    let sql = async |query: String| http.post(&env.clickhouse).header("X-ClickHouse-Key", &env.password).body(query).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    sql(format!("CREATE DATABASE {db}")).await;
    let (proxy, asked) = recording_clickhouse(env.clickhouse.clone(), Some(db.clone())).await;
    let open = async || SqlStore::open(&proxy, &env.password, pair.url.as_str(), true).await.unwrap().stored_rows("test").await.unwrap();
    open().await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT ''")).await;
    open().await;
    // Recreate the old shape and marker in this database alone.
    sql(format!("ALTER TABLE {db}.app_logs DROP COLUMN IF EXISTS read_client_ip")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 2'")).await;
    sql(format!("INSERT INTO {db}.app_logs (tenant,attrs) VALUES ('test',{{'client_ip':'a'}}),('test',{{}})")).await;
    open().await;
    let n = sql(format!("SELECT count() FROM system.columns WHERE database='{db}' AND table='app_logs' AND name='read_client_ip'")).await;
    let values = if n.trim() == "1" { sql(format!("SELECT groupArray(v) FROM (SELECT read_client_ip AS v FROM {db}.app_logs ORDER BY v)")).await } else { n };
    sql(format!("ALTER TABLE {db}.app_points DROP PROJECTION IF EXISTS stream_match")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 3'")).await;
    asked.lock().unwrap().clear();
    open().await;
    let projection = sql(format!("SELECT count() FROM system.projections WHERE database='{db}' AND table='app_points' AND name='stream_match'")).await;
    for table in ["app_points", "app_logs", "app_spans"] {
        sql(format!("ALTER TABLE {db}.{table} DROP INDEX IF EXISTS source_tenants")).await;
    }
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 4'")).await;
    open().await;
    let marked = sql(format!("SELECT count() FROM system.data_skipping_indices WHERE database='{db}' AND name='source_tenants'")).await;
    sql(format!("ALTER TABLE {db}.app_logs DROP INDEX IF EXISTS receipt_clock_time")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 4 tenant marks'")).await;
    open().await;
    let clock = sql(format!("SELECT count() FROM system.data_skipping_indices WHERE database='{db}' AND table='app_logs' AND name='receipt_clock_time'")).await;
    // The journal branch verified projections but had neither of the new skip indexes.
    for table in ["app_points", "app_logs", "app_spans"] {
        sql(format!("ALTER TABLE {db}.{table} DROP INDEX source_tenants")).await;
    }
    sql(format!("ALTER TABLE {db}.app_logs DROP INDEX receipt_clock_time")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 5'")).await;
    open().await;
    let indexes = sql(format!("SELECT count() FROM system.data_skipping_indices WHERE database='{db}' AND name IN ('source_tenants','receipt_clock_time')")).await;
    assert_eq!(indexes.trim(), "4");
    let store = SqlStore::connect(&proxy, &env.password, pair.url.as_str()).await.unwrap();
    store.read_app("test", Stream::AppLogs, 10, 0, u64::MAX).await.unwrap();
    let proof = asked.lock().unwrap().iter().find(|q| q.contains("min(k) OVER")).unwrap().clone();
    let proof = proof.replace("FROM app_logs", &format!("FROM {db}.app_logs")).replace("{tenant:String}", "'test'");
    let plan = sql(format!("EXPLAIN indexes=1 {}", proof.trim_end_matches(" FORMAT TSV"))).await;
    sql(format!("DROP DATABASE {db} SYNC")).await;
    pair.remove().await;
    assert!(plan.contains("Name: receipt_clock_time"), "the clockless-copy check must use its index");
    assert!(!asked.lock().unwrap().iter().any(|q| q.contains("MATERIALIZE COLUMN")), "an upgrade to the points table does not rewrite existing log columns");
    assert_eq!(marked.trim(), "3", "every app signal can skip granules belonging to other tenants");
    assert_eq!(clock.trim(), "1", "the previous schema gains the receipt-time index");
    assert_eq!(projection.trim(), "1", "opening the previous schema installs the stream selector");
    assert_eq!(values.trim(), "['','a']", "opening the previous schema installs the materialized lookup for old rows");
}

/// With one copy per request, a day's stats read the selected lines once.
#[tokio::test]
async fn day_stats_read_one_copy_once() {
    use infr_server::app_logs::{Agg, Filter, StatsRead};
    let Some(env) = common::sql_env() else { return };
    let (proxy, asked) = recording_clickhouse(env.clickhouse, None).await;
    let store = SqlStore::connect(&proxy, &env.password, &env.postgres).await.unwrap();
    let to = infr_server::otlp_http::now_ns();
    let filter = Filter { from_ns: to - 86_400_000_000_000, to_ns: to, k: 1, sources: Some(vec![infr_server::store::SourceKey { sender_id: Id128(7), source_id: 1 }]), ..Default::default() };
    store.log_stats(&tenant("one-copy"), &StatsRead { filter, by: vec![], aggs: vec![Agg::parse("count").unwrap()], sort: None, limit: 1, step_ns: None }).await.unwrap().unwrap();
    let asked = asked.lock().unwrap();
    assert!(asked.iter().any(|q| q.contains("FROM app_logs") && q.contains("groupBitmap(seq)")), "first prove that the hours have one copy per request");
    assert!(!asked.iter().any(|q| q.contains("groupUniqArray(k)")), "the unique window does not read the lines again to find later copies");
    let stats = asked.iter().find(|q| q.starts_with("SELECT ") && q.contains(" AS a0")).expect("the stats query");
    assert!(!stats.contains("producer IN"), "once every visible source is selected the lines do not read the sender column");
}

/// Two quantiles share the same samples, but a new filter or a moving retention edge needs a read.
#[tokio::test]
async fn quantiles_of_the_same_visible_samples_read_them_once() {
    let Some(env) = common::sql_env() else { return };
    let (proxy, asked) = recording_clickhouse(env.clickhouse, None).await;
    let store = Arc::new(SqlStore::connect(&proxy, &env.password, &env.postgres).await.unwrap());
    let app = infr_server::api::router(store, tenant("shared-points"), "t".into());
    let count = || asked.lock().unwrap().iter().filter(|q| q.contains("FORMAT RowBinary")).count();
    let ask = async |from, to, options: &str| {
        let path = format!("/v1/app/series?name=x&from={from}&to={to}&step_s=600&fn=quantile&{options}");
        let r = app.clone().oneshot(Request::get(path).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    };
    let to = infr_server::otlp_http::now_ns();
    let from = to - 3_600_000_000_000;
    tokio::join!(ask(from, to, "q=0.5"), ask(from, to, "q=0.95"));
    assert_eq!(count(), 1, "one point read serves both questions");
    ask(from, to, "q=0.5&where=label.route%3Da").await;
    assert_eq!(count(), 2, "different filters pick different streams");
    let old = to - 31 * 86_400_000_000_000;
    ask(old, old, "q=0.5").await;
    ask(old, old, "q=0.5").await;
    assert_eq!(count(), 4, "a window touching expired rows is read each time");
}

async fn replay_window_and_ranges(s: &impl Store, t: &str) {
    let day = infr_server::store::RECEIPT_NS;
    let sender = Id128(37);
    let digest = "ab".repeat(32);
    let receipt = async |key: &str, now| s.app_receipt(t, sender, Stream::AppLogs, key, 2, "two rows refused", now, 0, None).await.unwrap();
    let start = infr_server::otlp_http::now_ns();
    let first = receipt(&digest, start).await;
    let played = receipt(&format!("{digest}:1"), start).await;
    assert_ne!(first.seq, played.seq);
    assert!(s.app_receipt(t, Id128(38), Stream::AppLogs, &digest, 0, "", start, 1, None).await.unwrap().new);
    let retry = s.app_receipt(t, sender, Stream::AppLogs, &digest, 0, "", start + day - 1, 1, None).await.unwrap();
    assert!(!retry.new);
    assert_eq!((retry.seq, retry.rejected, retry.why), (first.seq, 2, "two rows refused".into()));
    assert!(receipt(&digest, start + day).await.new);
    for (count, words) in [(0, "sender warning"), (1, "")] {
        let key = format!("partial-{count}");
        let sent = s.app_receipt(t, sender, Stream::AppSpans, &key, count, words, start + day, 0, None).await.unwrap();
        let retry = s.app_receipt(t, sender, Stream::AppSpans, &key, 0, "", start + day, 1, None).await.unwrap();
        assert_eq!((retry.new, retry.seq, retry.rejected, retry.why.as_str()), (false, sent.seq, count, words));
    }

    for runs in [&[(1, 2), (6, 7)][..], &[(4, 6)], &[(2, 4)], &[(1, 2)]] {
        s.acknowledge(t, Stream::Records, sender, sender, runs, 0, None).await.unwrap();
    }
    assert_eq!(s.stored_runs(t, Stream::Records, sender, sender, 3, 5).await.unwrap(), [(1, 7)]);
    assert!(s.stored_runs(t, Stream::Samples, sender, sender, 1, 7).await.unwrap().is_empty());
}

#[tokio::test]
async fn receipt_window_and_merged_ranges_in_memory() {
    replay_window_and_ranges(&infr_server::store_memory::MemoryStore::default(), "receipt-window").await;
}

#[tokio::test]
async fn upgrading_receipts_preserves_old_responses_and_range_holes() {
    let Some(env) = common::sql_env() else { return };
    let (admin, connection) = tokio_postgres::connect(&env.postgres, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    // Gateway ownership covers a database. Upgrading a deliberately old layout must be
    // independent of the neighbouring test that takes the shared database's gateway claim.
    let db = format!("receipts_{}", infr_server::store::query_id().trim_start_matches("infr-insert-"));
    admin.batch_execute(&format!("CREATE DATABASE {db}")).await.unwrap();
    let mut url = reqwest::Url::parse(&env.postgres).unwrap();
    url.set_path(&db);
    let (pg, connection) = tokio_postgres::connect(url.as_str(), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let sender = Id128(37);
    let key = "ab".repeat(32);
    // Seed receipt and range rows in the original journal layout.
    pg.batch_execute("CREATE SCHEMA legacy; SET search_path TO legacy").await.unwrap();
    pg.batch_execute(include_str!("fixtures/original-journal.sql")).await.unwrap();
    pg.batch_execute(&format!("
        INSERT INTO app_receipt VALUES ('t','{sender}','app_logs','{key}',17,3,'three refused',100),
            ('t','{sender}','app_logs','{key}:1',18,0,'',100);
        INSERT INTO stored_range VALUES ('t','{sender}','{sender}','records',0,5),('t','{sender}','{sender}','records',2,3),
            ('t','{sender}','{sender}','app_logs',17,18),('t','{sender}','{sender}','records',6,6),('t','{sender}','{sender}','records',8,8)")).await.unwrap();
    url.query_pairs_mut().append_pair("options", "-csearch_path=legacy");
    let open = || SqlStore::open(&env.clickhouse, &env.password, url.as_str(), true);
    // A command opening the new store cannot replace the receipt table underneath an old gateway.
    pg.batch_execute("SELECT pg_advisory_lock(4703102)").await.unwrap();
    let opened = open().await;
    assert!(matches!(opened, Err(infr_server::store::StoreError::Unavailable(ref why)) if why.contains("another infr-server is the gateway")), "the old gateway still owns this database");
    pg.batch_execute("SELECT tenant,digest FROM app_receipt LIMIT 0; SELECT pg_advisory_unlock(4703102)").await.unwrap();
    let mut failures = Vec::new();
    for prior in ["original", "unmarked", "layout-2", "reads", "journal"] {
        if prior != "original" {
            pg.batch_execute("DROP FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint,bigint)").await.unwrap();
            if prior == "journal" {
                pg.batch_execute("ALTER TABLE app_receipt DROP COLUMN first_received_ns").await.unwrap();
                pg.batch_execute(include_str!("fixtures/journal-receipt.sql")).await.unwrap();
                pg.query_one("SELECT * FROM infr_claim_receipt('old',$1,'app_logs','empty',2,'two refused',100,0,0)", &[&Id128(0).to_string()]).await.unwrap();
            } else {
                pg.batch_execute("ALTER TABLE app_receipt DROP COLUMN empty_reply").await.unwrap();
                pg.batch_execute(include_str!("fixtures/layout-2-receipt.sql")).await.unwrap();
                if prior == "unmarked" {
                    pg.batch_execute("COMMENT ON FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint) IS NULL").await.unwrap();
                }
                if prior == "reads" {
                    pg.batch_execute("COMMENT ON FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint) IS 'infrensic receipt layout 2 with log time'").await.unwrap();
                    pg.execute("UPDATE app_receipt SET first_received_ns=77 WHERE digest=infr_receipt_key($1)", &[&key]).await.unwrap();
                } else {
                    pg.batch_execute("ALTER TABLE app_receipt DROP COLUMN first_received_ns").await.unwrap();
                }
                pg.query_one("SELECT * FROM infr_claim_receipt('old',$1,'app_logs','empty',2,'two refused',100,0)", &[&Id128(0).to_string()]).await.unwrap();
            }
            pg.batch_execute("SELECT pg_advisory_lock(4703102)").await.unwrap();
            assert!(matches!(open().await, Err(infr_server::store::StoreError::Unavailable(why)) if why.contains("another infr-server is the gateway")));
            pg.batch_execute("SELECT pg_advisory_unlock(4703102)").await.unwrap();
        }
        let mut objects = vec![("TABLE", "log_position"), ("TABLE", "kept_version"), ("INDEX", "ingest_token_sender")];
        if prior == "reads" {
            objects.push(("COLUMN", "first_received_ns"));
        } else if prior == "journal" {
            objects.push(("COLUMN", "empty_reply"));
        }
        for (kind, name) in objects {
            let alter = if kind == "COLUMN" { "ALTER TABLE app_receipt RENAME COLUMN".to_string() } else { format!("ALTER {kind}") };
            let rename = |from: &str, to: &str| if kind == "COLUMN" { format!("{alter} {from} TO {to}") } else { format!("{alter} {from} RENAME TO {to}") };
            pg.batch_execute(&rename(name, "held_object")).await.unwrap();
            let result = SqlStore::connect(&env.clickhouse, &env.password, url.as_str()).await;
            if !matches!(result, Err(infr_server::store::StoreError::Unavailable(ref why)) if why.contains(name) && why.contains("restore")) {
                failures.push(format!("{prior} with missing {name} did not require a restore"));
            }
            pg.batch_execute(&rename("held_object", name)).await.unwrap();
        }
        let store = open().await.unwrap();
        assert!(pg.query_one("SELECT first_received_ns FROM app_receipt LIMIT 1", &[]).await.is_ok());
        if prior != "original" {
            let empty = store.app_receipt("old", Id128(0), Stream::AppLogs, "empty", 0, "", 101, 2, None).await.unwrap();
            assert!(empty.terminal);
            assert_eq!((empty.rejected, empty.why.as_str()), (2, "two refused"));
        }
        let got = store.app_receipt("t", sender, Stream::AppLogs, &key, 0, "", 101, 1, Some(99)).await.unwrap();
        assert_eq!(got.first_received_ns, Some(if prior == "reads" { 77 } else { 100 }), "{prior} first clock");
        assert!(got.terminal);
        assert_eq!((got.new, got.seq, got.rejected, got.why), (false, 17, 3, "three refused".into()));
        let success = store.app_receipt("t", sender, Stream::AppLogs, &format!("{key}:1"), 9, "a different answer", 101, 1, None).await.unwrap();
        assert_eq!((success.new, success.seq, success.rejected, success.why), (false, 18, 0, String::new()));
        assert_eq!(store.stored_runs("t", Stream::Records, sender, sender, 0, 10).await.unwrap(), [(0, 6), (8, 8)]);
    }
    let store = open().await.unwrap();
    let other = SqlStore::connect(&env.clickhouse, &env.password, url.as_str()).await.unwrap();
    let claim = async |s: &SqlStore| s.app_receipt("race", sender, Stream::AppLogs, &key, 0, "", 102, 1, None).await.unwrap();
    let (one, two) = tokio::join!(claim(&store), claim(&other));
    assert_eq!(one.seq, two.seq);
    assert_ne!(one.new, two.new);
    let compact: i64 = pg.query_one("SELECT count(*) FROM app_receipt WHERE rejected IS NULL AND why IS NULL", &[]).await.unwrap().get(0);
    assert_eq!(compact, 2, "migrated and newly accepted full requests store only their identity, time and sequence");
    store.expire_receipts(100 + infr_server::store::RECEIPT_NS).await.unwrap();
    let live: i64 = pg.query_one("SELECT count(*) FROM app_receipt", &[]).await.unwrap().get(0);
    assert_eq!(live, 1, "idle cleanup expires only receipts whose retry window ended");
    replay_window_and_ranges(&store, "expiry").await;
    let rows: i64 = pg.query_one("SELECT count(*) FROM stored_range WHERE tenant='expiry'", &[]).await.unwrap().get(0);
    assert_eq!(rows, 1);
    drop((store, other, pg));
    admin.batch_execute(&format!("DROP DATABASE {db} WITH (FORCE)")).await.unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn reclaim_skips_a_scope_while_its_claim_holds_the_allocator() {
    let Some(s) = store().await else { return };
    let env = common::sql_env().unwrap();
    let (mut pg, connection) = tokio_postgres::connect(&env.postgres, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let t = tenant("claim-sweep");
    let sender = Id128(37);
    let at = 100;
    let end = at + infr_server::store::RECEIPT_NS;
    let claim = async |stream, now| s.app_receipt(&t, sender, stream, "one", 1, "one refused", now, 0, None).await.unwrap();
    let first = claim(Stream::AppLogs, at).await;
    claim(Stream::AppSpans, at).await;
    // Pause the in-window claim immediately after its first SQL statement.
    let tx = pg.transaction().await.unwrap();
    tx.query_one("SELECT receipt_scope FROM app_seq WHERE tenant=$1 AND sender=$2 AND stream='app_logs' FOR UPDATE", &[&t, &sender.to_string()]).await.unwrap();
    s.expire_receipts(end).await.unwrap();
    let retry = tx.query_one("SELECT sequence_number,fresh FROM infr_claim_receipt($1,$2,'app_logs','one',1,'one refused',$3,$4,0,NULL)",
        &[&t, &sender.to_string(), &((end-1) as i64), &((at-1) as i64)]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((retry.get::<_, i64>(0) as u64, retry.get::<_, bool>(1)), (first.seq, false));
    assert!(claim(Stream::AppSpans, end-1).await.new, "the sweep could reclaim another idle scope");
    assert!(claim(Stream::AppLogs, end).await.new, "exactly 24 hours starts a new window");
}

#[tokio::test]
async fn a_declared_projection_on_existing_parts_is_finished_after_a_failed_submission() {
    let Some(env) = common::sql_env() else { return };
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let http = reqwest::Client::new();
    let sql = async |query: String| http.post(&env.clickhouse).header("X-ClickHouse-Key", &env.password).body(query).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    sql(format!("CREATE DATABASE {db}")).await;
    let (url, asked) = recording_clickhouse(env.clickhouse.clone(), Some(db.clone())).await;
    let open = async |url: &str| SqlStore::open(url, &env.password, pair.url.as_str(), true).await?.stored_rows("test").await;
    open(&url).await.unwrap();
    sql(format!("ALTER TABLE {db}.app_points DROP PROJECTION stream_match")).await;
    sql(format!("INSERT INTO {db}.app_points (tenant,name,time_ns) VALUES ('one','counter',1)")).await;
    let (_, projection) = infr_server::store_app::projections(Stream::AppPoints).into_iter().find(|(n, _)| *n == "stream_match").unwrap();
    sql(format!("ALTER TABLE {db}.app_points ADD {projection}")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 4'")).await;
    let (broken, _) = recording_clickhouse_with_refusal(env.clickhouse.clone(), Some(db.clone()), Some("ALTER TABLE app_points MATERIALIZE PROJECTION stream_match")).await;
    let refused = open(&broken).await;
    let marker = sql(format!("SELECT comment FROM system.tables WHERE database='{db}' AND name='infrensic_records'")).await;
    asked.lock().unwrap().clear();
    open(&url).await.unwrap();
    let missing = sql(format!("SELECT countIf(NOT has(projections,'stream_match')), count() FROM system.parts WHERE active AND database='{db}' AND table='app_points'")).await;
    let fills = asked.lock().unwrap().iter().filter(|q| q.contains(" MATERIALIZE PROJECTION ")).count();
    // A previous gateway submitted the backfill and stopped waiting. Its successor finds
    // the running mutation and waits for that work to finish.
    sql(format!("ALTER TABLE {db}.app_points CLEAR PROJECTION stream_match SETTINGS mutations_sync=1")).await;
    sql(format!("SYSTEM STOP MERGES {db}.app_points")).await;
    sql(format!("ALTER TABLE {db}.app_points MATERIALIZE PROJECTION stream_match SETTINGS mutations_sync=0")).await;
    sql(format!("ALTER TABLE {db}.infrensic_records MODIFY COMMENT 'infrensic store schema 4 receipt timestamp and tenant marks'")).await;
    asked.lock().unwrap().clear();
    let pending = sql(format!("SELECT command,is_done FROM system.mutations WHERE database='{db}' AND table='app_points' AND NOT is_done")).await;
    let release = async {
        let observed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !asked.lock().unwrap().iter().any(|q| q.contains("FROM system.mutations")) {
                tokio::task::yield_now().await;
            }
        }).await;
        sql(format!("SYSTEM START MERGES {db}.app_points")).await;
        observed
    };
    let (resumed, observed) = tokio::join!(open(&url), release);
    let submitted = asked.lock().unwrap().iter().any(|q| q.starts_with("ALTER TABLE app_points MATERIALIZE"));
    sql(format!("DROP DATABASE {db} SYNC")).await;
    pair.remove().await;
    resumed.unwrap();
    observed.expect("preparation found the running mutation");
    assert!(!submitted, "a running backfill was submitted twice: {pending}");
    assert!(refused.is_err(), "preparation reported success after a failed backfill");
    assert_eq!(marker.trim(), "infrensic store schema 4");
    assert_eq!(missing.trim(), "0\t1");
    assert_eq!(fills, 1, "only the projection missing from the old part needed a backfill");
}

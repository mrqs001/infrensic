//! A window's sources, found by the rollup of each table's sources by hour and minute: as every
//! question counts their rows (each request once, at its first K, none void, none past K, to the
//! nanosecond at the window's ends), and at a cost of the sources and the window's buckets, not
//! of the rows they sent.

mod common;

use infr_model::v2::Id128;
use infr_server::otlp::{self, AppRows, Signal};
use infr_server::store::{Intent, Sender, SourceSeen, SourcesRead, Store, Stream};
use infr_server::store_memory::MemoryStore;

const S: u64 = 1_000_000_000;
const MIN: u64 = 60 * S;
const HOUR: u64 = 60 * MIN;

fn sender(tenant: &str, name: &str, id: u128) -> Sender {
    Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: "cluster:lab".into(), project: None }
}

/// A request stored again under a later K, with the sequence number its first copy was given, as
/// a gateway that stopped between storing it and noting it would leave it.
async fn again<St: Store>(store: &St, who: &Sender, signal: Signal, body: &[u8]) {
    let stream = Stream::of_signal(signal);
    let mut rows = otlp::decode(signal, body).unwrap().rows;
    otlp::of_sender(&mut rows, who.id.0);
    let receipt = store.app_receipt(&who.tenant, who.id, stream, &otlp::digest(signal, body), 0, "", infr_server::otlp_http::now_ns(), 1, None).await.unwrap();
    assert!(!receipt.new, "the request was sent before");
    let intent = Intent { query_id: infr_server::store::query_id(), stream, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: rows.len() as u64 };
    let k = store.reserve(&who.tenant, 1, &intent).await.unwrap();
    store.insert_app(&who.tenant, &intent.query_id, who, receipt.seq, k, infr_server::otlp_http::now_ns(), &rows).await.unwrap();
    store.acknowledge(&who.tenant, stream, who.id, who.id, &[(receipt.seq, receipt.seq)], k, Some(&intent.query_id)).await.unwrap();
}

/// Half of a request's lines stored under its one K, and the gateway stopped: settled as void.
async fn half<St: Store>(store: &St, who: &Sender, body: &[u8]) {
    let mut rows = otlp::decode(Signal::Logs, body).unwrap().rows;
    otlp::of_sender(&mut rows, who.id.0);
    let AppRows::Logs(all) = &rows else { unreachable!() };
    let receipt = store.app_receipt(&who.tenant, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, body), 0, "", infr_server::otlp_http::now_ns(), 1, None).await.unwrap();
    let intent = Intent { query_id: infr_server::store::query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: all.len() as u64 };
    let k = store.reserve(&who.tenant, 1, &intent).await.unwrap();
    store.insert_app(&who.tenant, &intent.query_id, who, receipt.seq, k, infr_server::otlp_http::now_ns(), &AppRows::Logs(all[..all.len() / 2].to_vec())).await.unwrap();
    store.settle(&who.tenant).await.unwrap();
}

/// What both stores are given: three hours of two senders' lines, points and spans; a request
/// stored twice; half a request stored and voided, then sent whole; and, after the first K the
/// windows are asked at, late rows in the first hour. The two Ks, and the hour it begins at.
async fn three_hours<St: Store>(store: &St, tenant: &str, h0: u64) -> (u64, u64) {
    let (a, b) = (sender(tenant, "a", 0xa1), sender(tenant, "b", 0xb2));
    for i in 0..18u64 {
        let t = h0 + i * 10 * MIN + 7 * S;
        common::send(store, &a, Signal::Logs, common::lines_request(&[("service.name", "api")], &[(t, vec![]), (t + 1, vec![]), (t + 40 * S, vec![])])).await;
        common::send(store, &b, Signal::Metrics, common::gauge_request(&[("service.name", "web")], "depth", &[(t, 1.0), (t + 15 * S, 2.0)])).await;
        if i % 3 == 0 {
            common::send(store, &a, Signal::Traces, common::spans_request(&[("service.name", "api")], &format!("{:032x}", 0x70 + i), &[(1, None, t, 1_000), (2, Some(1), t + 61 * S, 1_000)])).await;
        }
    }
    let twice = common::lines_request(&[("service.name", "api"), ("copy", "two")], &[(h0 + 85 * MIN, vec![]), (h0 + 85 * MIN + 30 * S, vec![])]);
    common::send(store, &a, Signal::Logs, twice.clone()).await;
    again(store, &a, Signal::Logs, &twice).await;
    let voided = common::lines_request(&[("service.name", "api"), ("copy", "void")], &[(h0 + 125 * MIN, vec![]), (h0 + 125 * MIN + 1, vec![]), (h0 + 125 * MIN + S, vec![]), (h0 + 126 * MIN, vec![])]);
    half(store, &a, &voided).await;
    common::send(store, &a, Signal::Logs, voided).await;
    let k_mid = store.published(tenant).await.unwrap();
    common::send(store, &a, Signal::Logs, common::lines_request(&[("service.name", "api")], &[(h0 + 20 * MIN + 3 * S, vec![])])).await;
    common::send(store, &b, Signal::Metrics, common::gauge_request(&[("service.name", "web")], "depth", &[(h0 + 150 * MIN + 1, 3.0)])).await;
    (k_mid, store.published(tenant).await.unwrap())
}

fn sorted(mut s: Vec<SourceSeen>) -> Vec<SourceSeen> {
    s.sort_by_key(|s| (s.source_id, s.sender_id));
    s
}

/// For windows aligned to hours and minutes, cut a nanosecond inside and outside rows, across a
/// request stored twice, a void one and late rows, at a K before the late rows and at the last:
/// the rollup's sources are the memory store's, which counts every row, each request once.
#[tokio::test]
async fn sql_sources_by_the_rollup_are_as_every_row_counts_them() {
    let Some(sql) = common::sql_store().await else { return };
    let memory = MemoryStore::default();
    let tenant = format!("t-rollup-{}", infr_server::store::query_id());
    let h0 = (infr_server::otlp_http::now_ns() - 2 * 86_400 * S) / HOUR * HOUR;
    let ks = three_hours(&sql, &tenant, h0).await;
    assert_eq!(three_hours(&memory, &tenant, h0).await, ks, "both stores give the same positions");
    let row = h0 + 10 * MIN + 7 * S;
    let windows = [
        (h0, h0 + 3 * HOUR - 1),
        (h0 + 1, h0 + 3 * HOUR),
        (h0 - HOUR, h0 + 4 * HOUR),
        (row, row + 2 * HOUR),
        (row + 1, row + 2 * HOUR - 1),
        (row + 2, row + 40 * S),
        (h0 + 59 * MIN, h0 + 61 * MIN),
        (h0 + 85 * MIN + 1, h0 + 3 * HOUR),
        (h0 + 85 * MIN, h0 + 85 * MIN + 30 * S - 1),
        (h0 + 125 * MIN + 1, h0 + 125 * MIN + S),
        (h0 + 20 * MIN, h0 + 21 * MIN),
        (h0 + 150 * MIN + 1, h0 + 150 * MIN + 1),
        (h0 + 2 * HOUR, h0 + 2 * HOUR + MIN - 1),
    ];
    let (a, b) = (Id128(0xa1), Id128(0xb2));
    let api = std::collections::BTreeMap::from([("service.name".to_string(), "api".to_string())]);
    for k in [ks.0, ks.1] {
        for (from, to) in windows {
            let every = |s: Result<Result<Vec<SourceSeen>, String>, _>| sorted(s.unwrap().unwrap());
            assert_eq!(every(sql.app_sources(&tenant, from, to, k).await), every(memory.app_sources(&tenant, from, to, k).await), "every source, {from}..={to} at K {k}");
            for (senders, resources) in [(vec![a, b], vec![]), (vec![a], vec![]), (vec![], vec![api.clone()]), (vec![b], vec![api.clone()])] {
                let read = SourcesRead { from_ns: from, to_ns: to, k, senders: senders.clone(), resources: resources.clone(), max_sources: 10_000, max_rows: 5_000_000 };
                let found = |f: Result<Result<infr_server::store::SourcesFound, String>, _>| sorted(f.unwrap().unwrap().sources);
                assert_eq!(found(sql.app_sources_for(&tenant, &read).await), found(memory.app_sources_for(&tenant, &read).await), "{senders:?} {resources:?}, {from}..={to} at K {k}");
            }
        }
    }
}

/// One source's lines, one a second for a week, put straight into ClickHouse. Finding the
/// sources of its last hour, day and week examines about as many rows each time, and far fewer
/// than the rows: by the rollup's buckets, and the rows of the minutes the window's ends cut.
#[tokio::test]
async fn sql_finding_sources_costs_by_the_window_not_by_the_rows() {
    let Some(env) = common::sql_env() else { return };
    let store = infr_server::store_sql::SqlStore::connect(&env.clickhouse, &env.password, &env.postgres).await.unwrap();
    let tenant = format!("t-week-{}", infr_server::store::query_id());
    let who = Id128(0x9e1);
    let week = 7 * 86_400u64;
    let end = (infr_server::otlp_http::now_ns() - HOUR) / S * S;
    let start = end - week * S;
    let insert = format!("INSERT INTO app_logs (tenant, sender, producer, epoch, seq, k, ordinal, received_ns, service, resource, source_id, time_ns, observed_ns, severity_number, severity_text, event_name, body, attrs, trace_id, span_id) SELECT '{tenant}', 'w', '{who}', '{who}', intDiv(number, 100), 1 + intDiv(number, 100), number % 100, 0, 'api', map('service.name', 'api'), 77, {start} + number * {S}, 0, 0, '', '', '', map(), '', '' FROM numbers({week})");
    let r = reqwest::Client::new().post(&env.clickhouse).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &env.password).body(insert).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let mut examined = Vec::new();
    for (name, seconds) in [("an hour", 3_600u64), ("a day", 86_400), ("a week", week)] {
        // Ends half way into a second, as a page's are.
        let read = SourcesRead { from_ns: end - seconds * S + S / 2, to_ns: end - S / 2, k: u64::MAX, senders: vec![who], resources: vec![], max_sources: 10_000, max_rows: 5_000_000 };
        let found = store.app_sources_for(&tenant, &read).await.unwrap().unwrap();
        assert_eq!(found.sources.iter().map(|s| s.rows).sum::<u64>(), seconds - 1, "{name}: {found:?}");
        examined.push((name, found.examined_rows));
    }
    eprintln!("examined by window: {examined:?}");
    let (hour, week) = (examined[0].1, examined[2].1);
    assert!(week * 20 < 604_800, "a week of 604,800 lines examined {week} rows: {examined:?}");
    assert!(week < 3 * hour + 20_000, "a week costs about what an hour does: {examined:?}");
}

/// The hour fits in the logs' first third, but the minutes of a cut hour do not.
#[tokio::test]
async fn sql_source_cost_includes_the_hours_read_before_a_short_minute_read() {
    let Some(env) = common::sql_env() else { return };
    let store = common::sql_store().await.unwrap();
    let tenant = format!("t-short-{}", infr_server::store::query_id());
    let sender = Id128(0x41);
    let at = (infr_server::otlp_http::now_ns() - HOUR) / HOUR * HOUR;
    let sql = format!("INSERT INTO app_logs (tenant,producer,epoch,source_id,seq,k,time_ns) SELECT '{tenant}','{sender}','{sender}',number % 12000,number+1,number+1,{at}+intDiv(number,12000)*{MIN} FROM numbers(24000)");
    let r = reqwest::Client::new().post(&env.clickhouse).header("X-ClickHouse-User","default").header("X-ClickHouse-Key",&env.password).body(sql).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    for max_rows in [69_000, 5_000_000] {
        let q = SourcesRead { from_ns: at + MIN, to_ns: at + HOUR - 1, k: u64::MAX, senders: vec![sender], resources: vec![], max_rows, max_sources: 15_000 };
        let before = store.rows_read();
        let found = store.app_sources_for(&tenant, &q).await.unwrap();
        let spent = store.rows_read() - before;
        assert!(spent <= max_rows, "every completed read is within the shared allowance");
        match found {
            Ok(found) => {
                assert_eq!(found.sources.len(), 12_000);
                assert_eq!(found.examined_rows, spent, "every completed read counts, including the first pass through the hours");
            }
            // Granules may also contain rows of other tenants. Only the tight allowance
            // may refuse, and it must say which budget ran out.
            Err(why) if max_rows == 69_000 => assert_eq!(why, infr_server::store::too_many_rows(max_rows)),
            Err(why) => panic!("the full allowance should answer: {why}"),
        }
    }
}

async fn receipt_time_copies<St: Store>(store: &St, tenant: &str) {
    let edge = (infr_server::otlp_http::now_ns() - HOUR) / HOUR * HOUR;
    let who = sender(tenant, "a", 0x51);
    // Two copies without event or observed time, straddling both a minute and an hour.
    let rows = otlp::decode(Signal::Logs, &common::lines_request(&[("service.name", "a")], &[(0, vec![])])).unwrap().rows;
    for (k, received) in [(1, edge - S), (2, edge + S)] {
        let intent = Intent { query_id: infr_server::store::query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: 1, last_seq: 1, rows: 1 };
        assert_eq!(store.reserve(tenant, 1, &intent).await.unwrap(), k);
        store.insert_app(tenant, &intent.query_id, &who, 1, k, received, &rows).await.unwrap();
        store.acknowledge(tenant, Stream::AppLogs, who.id, who.id, &[(1, 1)], k, Some(&intent.query_id)).await.unwrap();
    }
    for k in [1, 2] {
        for (from, to, n) in [(edge - HOUR, edge + HOUR - 1, 1), (edge - S, edge - S, 1), (edge, edge + HOUR - 1, 0)] {
            let read = SourcesRead { from_ns: from, to_ns: to, k, senders: vec![who.id], resources: vec![], max_sources: 8, max_rows: 5_000_000 };
            let sources = store.app_sources_for(tenant, &read).await.unwrap().unwrap().sources;
            assert_eq!(sources.iter().map(|s| s.rows).sum::<u64>(), n, "sources in {from}..={to} at {k}");
            use infr_server::app_logs::{Agg, Filter, LogsRead, Order, StatsRead, ValuesRead};
            let filter = Filter { from_ns: from, to_ns: to, k, text: Some("a line".into()), ..Default::default() };
            let list = LogsRead { filter: filter.clone(), order: Order::Newest, limit: 3, after: None };
            assert_eq!(store.read_logs(tenant, &list).await.unwrap().unwrap().len() as u64, n);
            let stats = StatsRead { filter: filter.clone(), by: vec![], aggs: vec![Agg::parse("count").unwrap()], sort: None, limit: 3, step_ns: None };
            assert_eq!(store.log_stats(tenant, &stats).await.unwrap().unwrap().groups[0].whole.values["count"], n);
            let values = ValuesRead { filter, field: infr_server::app_query::Field::Own("service".into()), limit: 3 };
            assert_eq!(store.log_values(tenant, &values).await.unwrap().unwrap().values.iter().map(|v| v.count).sum::<u64>(), n);
            assert_eq!(store.read_app(tenant, Stream::AppLogs, k, from, to).await.unwrap().len() as u64, n, "raw rows in {from}..={to} at {k}");
        }
    }
}

#[tokio::test]
async fn receipt_time_copies_across_buckets() {
    receipt_time_copies(&MemoryStore::default(), "t-receipt-times").await;
}

#[tokio::test]
async fn sql_receipt_time_copies_across_buckets() {
    let Some(sql) = common::sql_store().await else { return };
    receipt_time_copies(&sql, &format!("t-receipt-times-{}", infr_server::store::query_id())).await;
}

#[tokio::test]
async fn a_clockless_log_retried_after_a_void_keeps_its_first_receipt() {
    let store = MemoryStore::default();
    let who = sender("t-void-clock", "a", 0x52);
    let at = infr_server::otlp_http::now_ns() - HOUR;
    let body = common::lines_request(&[], &[(0, vec![]), (0, vec![])]);
    let send = async |time| infr_server::otlp_http::ingest(&store, &who, Signal::Logs, &body, otlp::decode(Signal::Logs, &body).unwrap(), time).await;
    store.fail_next(infr_server::store_memory::Fault::AppPartial);
    assert!(send(at).await.is_err());
    send(at + MIN).await.unwrap();
    let lines = store.read_app(&who.tenant, Stream::AppLogs, u64::MAX, at, at).await.unwrap();
    assert_eq!(lines.len(), 2);
}

#[tokio::test]
async fn sql_a_clockless_log_retried_after_a_void_keeps_its_first_receipt() {
    let Some(sql) = common::sql_store().await else { return };
    let who = sender(&format!("t-void-clock-{}", infr_server::store::query_id()), "a", 0x52);
    let at = infr_server::otlp_http::now_ns() - HOUR;
    let body = common::lines_request(&[], &[(0, vec![]), (0, vec![])]);
    let digest = otlp::digest(Signal::Logs, &body);
    let claim = sql.app_receipt(&who.tenant, who.id, Stream::AppLogs, &digest, 0, "", infr_server::otlp_http::now_ns(), 2, Some(at)).await.unwrap();
    let intent = Intent { query_id: infr_server::store::query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: claim.seq, last_seq: claim.seq, rows: 2 };
    sql.reserve(&who.tenant, 1, &intent).await.unwrap();
    // A restart after reservation, before any row was inserted.
    let reopened = common::sql_store().await.unwrap();
    infr_server::otlp_http::ingest(&reopened, &who, Signal::Logs, &body, otlp::decode(Signal::Logs, &body).unwrap(), at + MIN).await.unwrap();
    assert_eq!(reopened.read_app(&who.tenant, Stream::AppLogs, u64::MAX, at, at).await.unwrap().len(), 2);
}

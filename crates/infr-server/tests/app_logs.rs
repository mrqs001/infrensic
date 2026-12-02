//! Logs and traces questions, against both stores: paging over identical lines, ordering before
//! the limit, aggregates by group as LogsQL gives them, a field's values, traces ranked whole,
//! and what an earlier K sees.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use infr_model::v2::Id128;
use infr_server::otlp::{self, Signal};
use infr_server::store::{Registry, Sender, Store};
use infr_server::store_memory::MemoryStore;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{span::Event, status::StatusCode as SpanStatus, ResourceSpans, ScopeSpans, Span, Status};
use prost::Message;
use serde_json::Value as Json;
use tower::ServiceExt;

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Value::StringValue(v.into())) }), ..Default::default() }
}

fn resource() -> Option<Resource> {
    Some(Resource { attributes: vec![kv("service.name", "backend"), kv("k8s.namespace.name", "orchard"), kv("k8s.pod.name", "backend-1")], ..Default::default() })
}

fn line(t: u64, severity: &str, body: &str, attrs: &[(&str, &str)]) -> LogRecord {
    LogRecord {
        time_unix_nano: t,
        observed_time_unix_nano: t + 1_000,
        severity_text: severity.into(),
        body: Some(AnyValue { value: Some(Value::StringValue(body.into())) }),
        attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(),
        ..Default::default()
    }
}

fn who(tenant: &str) -> Sender {
    Sender { tenant: tenant.into(), name: "collector".into(), id: Id128(9), scope: "cluster:lab".into(), project: None }
}

fn logs_body(records: Vec<LogRecord>) -> Vec<u8> {
    ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: resource(), scope_logs: vec![ScopeLogs { log_records: records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

fn spans_body(spans: Vec<Span>) -> Vec<u8> {
    ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: resource(), scope_spans: vec![ScopeSpans { spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

async fn send<S: Store>(store: &S, tenant: &str, signal: Signal, body: &[u8]) {
    infr_server::otlp_http::ingest(store, &who(tenant), signal, body, otlp::decode(signal, body).unwrap(), infr_server::otlp_http::now_ns()).await.unwrap();
}

async fn send_logs<S: Store>(store: &S, tenant: &str, records: Vec<LogRecord>) {
    send(store, tenant, Signal::Logs, &logs_body(records)).await;
}

async fn send_spans<S: Store>(store: &S, tenant: &str, spans: Vec<Span>) {
    send(store, tenant, Signal::Traces, &spans_body(spans)).await;
}

/// The request again, under its first sequence number and a later K, acknowledged: what a
/// request stored a second time leaves.
async fn store_again<S: Store>(store: &S, tenant: &str, signal: Signal, body: &[u8]) -> u64 {
    let sender = who(tenant);
    let stream = infr_server::store::Stream::of_signal(signal);
    let mut rows = otlp::decode(signal, body).unwrap().rows;
    // Its sources and streams the sender's, as they were stored the first time.
    otlp::of_sender(&mut rows, sender.id.0);
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream, producer: sender.id, epoch: sender.id, first_seq: 0, last_seq: 0, rows: rows.len() as u64 };
    let k = store.reserve(tenant, 1, &intent).await.unwrap();
    store.insert_app(tenant, &intent.query_id, &sender, 0, k, infr_server::otlp_http::now_ns(), &rows).await.unwrap();
    store.acknowledge(tenant, stream, sender.id, sender.id, &[(0, 0)], k, Some(&intent.query_id)).await.unwrap();
    k
}

async fn get<S: Store + Registry>(store: &Arc<S>, tenant: &str, uri: &str) -> (StatusCode, Json) {
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let r = app.oneshot(Request::get(uri).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Json::Null))
}

/// A value for a query string.
fn enc(text: &str) -> String {
    form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

async fn ok<S: Store + Registry>(store: &Arc<S>, tenant: &str, uri: &str) -> Json {
    let (status, a) = get(store, tenant, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {a}");
    a
}

fn lines(a: &Json) -> &Vec<Json> {
    a["lines"].as_array().unwrap_or_else(|| panic!("no lines: {a}"))
}

/// Every line of a question, page by page, by its cursor.
async fn every_page<S: Store + Registry>(store: &Arc<S>, tenant: &str, question: &str) -> (Vec<Json>, usize) {
    let mut out = Vec::new();
    let mut pages = 0;
    let mut cursor: Option<String> = None;
    loop {
        let uri = match &cursor {
            None => format!("/v1/app/logs?{question}"),
            Some(c) => format!("/v1/app/logs?{question}&cursor={}", enc(c)),
        };
        let a = ok(store, tenant, &uri).await;
        pages += 1;
        out.extend(lines(&a).iter().cloned());
        match a["cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => return (out, pages),
        }
        assert!(pages < 1_000, "the cursor never ends");
    }
}

fn place(l: &Json) -> (u64, u64) {
    (l["k"].as_u64().unwrap(), l["ordinal"].as_u64().unwrap())
}

async fn logs_answer<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let base = infr_server::otlp_http::now_ns() - 1_800 * S;
    // An old slow request, a line with no duration, then a thousand fast ones: the newest 1,000 lines hold neither of the first two.
    let mut records = vec![line(base, "INFO", "GET /slow", &[("route", "/slow"), ("duration_ms", "9000")]), line(base + 5 * S, "INFO", "no duration", &[("route", "/none")])];
    let durations: Vec<String> = (0..1_000u64).map(|i| (5 + i % 7).to_string()).collect();
    records.extend((0..1_000u64).map(|i| line(base + 10 * S + i * MS, "INFO", "GET /a", &[("route", "/a"), ("duration_ms", &durations[i as usize])])));
    // Two identical lines in one nanosecond.
    let twin = line(base + 20 * S, "WARN", "twin", &[("route", "/twin")]);
    records.push(twin.clone());
    records.push(twin);
    // A filelog line: the backend's JSON fields are attributes, and the line's own event name is empty.
    records.push(line(base + 21 * S, "INFO", r#"{"event_name":"http_request"}"#, &[("log.file.path", "/var/log/pods/orchard_backend-1_0f6c/app/0.log"), ("event_name", "http_request"), ("trace_id", "4bf92f3577b34da6a3ce929d0e0e4736"), ("route", "/f")]));
    send_logs(&*store, tenant, records).await;
    let k_first = store.published(tenant).await.unwrap();
    send_logs(&*store, tenant, vec![line(base + 25 * S, "INFO", "later", &[])]).await;
    let (from, to) = (base - S, base + 600 * S);
    let w = format!("from={from}&to={to}");
    let all = 1_006;

    // Newest first, and the newest thousand do not hold the old slow line.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&limit=1000")).await;
    assert_eq!(lines(&a).len(), 1_000);
    assert!(a["cursor"].is_string(), "{}", a["cursor"]);
    assert!(a["available_from"].as_u64().unwrap() <= from && a["available_from"].as_u64().unwrap() > 0);
    assert_eq!(lines(&a)[0]["body"], "later");
    assert!(lines(&a).iter().all(|l| l["body"] != "GET /slow"));
    let first = &lines(&a)[1];
    assert_eq!((first["service"].as_str(), first["resource"]["k8s.pod.name"].as_str(), first["severity"].as_str()), (Some("backend"), Some("backend-1"), Some("INFO")), "{first}");
    assert_eq!(first["time_ns"].as_u64(), Some(base + 21 * S));
    assert_eq!(first["observed_ns"].as_u64(), Some(base + 21 * S + 1_000));
    // Ordered by a field before the limit: the slow line is found.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&order=attr.duration_ms:desc&limit=1")).await;
    assert_eq!(lines(&a)[0]["body"], "GET /slow", "{a}");
    assert_eq!(lines(&a)[0]["attrs"]["duration_ms"], "9000");

    // Paging, newest first: every line once.
    let (got, pages) = every_page(&store, tenant, &format!("{w}&limit=100")).await;
    assert_eq!((got.len(), pages), (all, 11));
    assert_eq!(got.iter().map(place).collect::<BTreeSet<_>>().len(), all, "a line repeated");
    let times: Vec<u64> = got.iter().map(|l| l["time_ns"].as_u64().unwrap()).collect();
    assert!(times.windows(2).all(|p| p[0] >= p[1]), "not newest first");
    // By a field, ascending: the fastest first, lines with no number last, newest first among them.
    let (got, _) = every_page(&store, tenant, &format!("{w}&order=attr.duration_ms:asc&limit=100")).await;
    assert_eq!(got.len(), all);
    assert_eq!(got.iter().map(place).collect::<BTreeSet<_>>().len(), all, "a line repeated");
    assert_eq!(got[0]["attrs"]["duration_ms"], "5");
    assert_eq!(got[1_000]["body"], "GET /slow");
    let tail: Vec<&str> = got[1_001..].iter().map(|l| l["body"].as_str().unwrap()).collect();
    assert_eq!(tail, ["later", r#"{"event_name":"http_request"}"#, "twin", "twin", "no duration"]);
    // Two identical lines in one nanosecond, one a page: neither repeated nor skipped.
    let (twins, pages) = every_page(&store, tenant, &format!("{w}&text=twin&limit=1")).await;
    assert_eq!((twins.len(), pages), (2, 2));
    assert_eq!(twins[0]["time_ns"], twins[1]["time_ns"]);
    assert_ne!(place(&twins[0]), place(&twins[1]));
    let (twins, _) = every_page(&store, tenant, &format!("{w}&where=attr.route=/twin&order=attr.duration_ms:desc&limit=1")).await;
    assert_eq!(twins.len(), 2);
    assert_ne!(place(&twins[0]), place(&twins[1]));

    // A cursor is of its question.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&text=twin&limit=1")).await;
    let cursor = enc(a["cursor"].as_str().unwrap());
    assert_eq!(get(&store, tenant, &format!("/v1/app/logs?{w}&text=GET&limit=1&cursor={cursor}")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get(&store, tenant, &format!("/v1/app/logs?{w}&limit=1&cursor=zz")).await.0, StatusCode::BAD_REQUEST);

    // The body's text, and the line's own fields apart from its attributes.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&text={}", enc("GET /slow"))).await;
    assert_eq!(lines(&a).len(), 1);
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&where=attr.event_name=http_request")).await;
    assert_eq!(lines(&a).len(), 1, "{a}");
    assert_eq!((lines(&a)[0]["event_name"].as_str(), lines(&a)[0]["trace_id"].as_str()), (Some(""), Some("4bf92f3577b34da6a3ce929d0e0e4736")));
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&where=event_name=http_request")).await;
    assert_eq!(lines(&a).len(), 0, "{a}");
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&or=severity=WARN&or=attr.route=/slow")).await;
    assert_eq!(lines(&a).len(), 3, "{a}");
    assert_eq!(a["cursor"], Json::Null);

    // An earlier K sees nothing stored after it.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&text=later&k={k_first}")).await;
    assert_eq!((lines(&a).len(), a["k"].as_u64()), (0, Some(k_first)));
    assert_eq!(lines(&ok(&store, tenant, &format!("/v1/app/logs?{w}&text=later")).await).len(), 1);
    // For a workload no source is tied to: nothing is read, and the ties say why.
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}&workload=cluster:lab,K8s,orchard,backend")).await;
    assert_eq!(lines(&a).len(), 0, "{a}");
    assert_eq!(a["ties"][0]["used"], false, "{a}");

    // A condition ending in `?` is a condition still when it has an operator: here a regular
    // expression matching /a and /ab, not the presence of a key `route=~/ab`.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&where={}&agg=count", enc("attr.route=~/ab?"))).await;
    assert_eq!(groups(&a)[0]["values"]["count"], 1_000, "{a}");

    // Questions over their bounds, or not understood, are refused with the reason. A key that
    // takes one value, given twice, is one: the first would be used, and the cursor not know it.
    for bad in ["limit=1001", "order=attr.duration_ms", "order=up", "where=label.x=1", "where=route=/a", "workload=nonsense", "order=attr.duration_ms:desc&order=newest", "limit=5&limit=6"] {
        let (status, a) = get(&store, tenant, &format!("/v1/app/logs?{w}&{bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {a}");
        assert!(a["error"].is_string(), "{bad}: {a}");
    }
    assert_eq!(get(&store, tenant, "/v1/app/logs?limit=1").await.0, StatusCode::BAD_REQUEST, "no window");
}

fn groups(a: &Json) -> &Vec<Json> {
    a["groups"].as_array().unwrap_or_else(|| panic!("no groups: {a}"))
}

fn near(v: &Json, want: f64) -> bool {
    v.as_f64().is_some_and(|g| (g - want).abs() < 1e-9)
}

async fn stats_answer<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let base = infr_server::otlp_http::now_ns() - 1_800 * S;
    send_logs(
        &*store,
        tenant,
        vec![
            line(base + S, "INFO", "a", &[("route", "/a"), ("duration_ms", "10"), ("client_ip", "192.0.2.11"), ("status_code", "200")]),
            line(base + 2 * S, "INFO", "a", &[("route", "/a"), ("duration_ms", "20"), ("client_ip", "192.0.2.11"), ("status_code", "503")]),
            // No duration: counted, never averaged as 0.
            line(base + 61 * S, "ERROR", "a", &[("route", "/a"), ("client_ip", "198.51.100.22"), ("status_code", "200")]),
            line(base + 62 * S, "WARN", "b", &[("route", "/b"), ("duration_ms", "40"), ("client_ip", "203.0.113.33"), ("status_code", "404"), ("user_id", "u1")]),
            // A duration that is not a number, and a user that is empty.
            line(base + 63 * S, "INFO", "b", &[("route", "/b"), ("duration_ms", "n/a"), ("client_ip", "203.0.113.33"), ("status_code", "200"), ("user_id", "")]),
        ],
    )
    .await;
    let k_first = store.published(tenant).await.unwrap();
    // 501 locations: 500 with two requests each, one with one.
    let names: Vec<(String, String, String)> = (0..501).map(|i| (format!("C{}", i % 5), format!("R{i}"), format!("City{i}"))).collect();
    let geo: Vec<LogRecord> = (0..1_001u64)
        .map(|i| {
            let (country, region, city) = &names[(i / 2) as usize];
            line(base + 200 * S + i * MS, "INFO", "geo", &[("route", "/geo"), ("country", country), ("region", region), ("city", city)])
        })
        .collect();
    send_logs(&*store, tenant, geo).await;
    let (from, to) = (base, base + 600 * S);
    let w = format!("from={from}&to={to}");
    let early = format!("{w}&where={}", enc("attr.route!=/geo"));

    // count and avg together: the line with no duration counted, and left out of the average.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=count&agg=avg:attr.duration_ms&by=attr.route")).await;
    assert!(a["available_from"].as_u64().unwrap() > 0 && a["available_from"].as_u64().unwrap() <= from);
    assert_eq!(a["truncated"], false);
    let g = groups(&a);
    assert_eq!(g.len(), 2, "{a}");
    assert_eq!(g[0]["by"]["attr.route"], "/a");
    assert_eq!(g[0]["values"]["count"], 3, "{a}");
    assert!(near(&g[0]["values"]["avg:attr.duration_ms"], 15.0), "{a}");
    assert_eq!(g[0]["left_out"]["avg:attr.duration_ms"], 1, "{a}");
    assert_eq!((g[1]["values"]["count"].as_u64(), g[1]["left_out"]["avg:attr.duration_ms"].as_u64()), (Some(2), Some(1)), "{a}");
    assert!(near(&g[1]["values"]["avg:attr.duration_ms"], 40.0), "{a}");
    // Distinct client addresses, repeated ones once.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=count_distinct:attr.client_ip&by=attr.route")).await;
    assert_eq!((groups(&a)[0]["values"]["count_distinct:attr.client_ip"].as_u64(), groups(&a)[1]["values"]["count_distinct:attr.client_ip"].as_u64()), (Some(2), Some(1)), "{a}");
    // Quantiles over the numbers alone, as VictoriaLogs 1.53 takes them: the value at rank
    // floor(q * n) of the sorted values, never one between two.
    // Durations 10 and 40: VictoriaLogs answers 40 at p95, not 38.5.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&where={}&agg=quantile:attr.duration_ms:0.95&agg=quantile:attr.duration_ms:0&agg=quantile:attr.duration_ms:1", enc("attr.duration_ms=~^(10|40)$"))).await;
    let v = &groups(&a)[0]["values"];
    assert!(near(&v["quantile:attr.duration_ms:0.95"], 40.0) && near(&v["quantile:attr.duration_ms:0"], 10.0) && near(&v["quantile:attr.duration_ms:1"], 40.0), "{a}");
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=quantile:attr.duration_ms:0.5&agg=quantile:attr.duration_ms:0.9")).await;
    assert_eq!(groups(&a).len(), 1, "{a}");
    assert!(near(&groups(&a)[0]["values"]["quantile:attr.duration_ms:0.5"], 20.0), "{a}");
    assert!(near(&groups(&a)[0]["values"]["quantile:attr.duration_ms:0.9"], 40.0), "{a}");
    assert_eq!(groups(&a)[0]["left_out"]["quantile:attr.duration_ms:0.5"], 2, "{a}");
    // Present and not empty.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&where={}&agg=count", enc("attr.user_id?"))).await;
    assert_eq!(groups(&a)[0]["values"]["count"], 1, "{a}");
    // Error or 5xx, as one group of `or`.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&or=severity=ERROR&or={}&agg=count", enc("attr.status_code>=500"))).await;
    assert_eq!(groups(&a)[0]["values"]["count"], 2, "{a}");
    // Nothing matches: one group with no lines, and no average of nothing.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&where=attr.route=/nothing&agg=count&agg=avg:attr.duration_ms")).await;
    assert_eq!((groups(&a).len(), groups(&a)[0]["values"]["count"].as_u64()), (1, Some(0)), "{a}");
    assert_eq!(groups(&a)[0]["values"]["avg:attr.duration_ms"], Json::Null, "{a}");

    // By step: a bucket the group has no line in is null.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?from={base}&to={}&step_s=60&agg=count&by=attr.route", base + 119 * S)).await;
    assert_eq!(a["steps"], serde_json::json!([base, base + 60 * S]), "{a}");
    let g = groups(&a);
    assert_eq!(g[0]["values"]["count"], 3);
    assert_eq!((g[0]["buckets"][0]["values"]["count"].as_u64(), g[0]["buckets"][1]["values"]["count"].as_u64()), (Some(2), Some(1)), "{a}");
    assert_eq!(g[1]["buckets"][0], Json::Null, "{a}");
    assert_eq!(g[1]["buckets"][1]["values"]["count"], 2, "{a}");
    // Without a step, one bucket for the whole window.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=count&by=attr.route")).await;
    assert_eq!((a["steps"].as_array().unwrap().len(), groups(&a)[0]["buckets"][0]["values"]["count"].as_u64()), (1, Some(3)), "{a}");

    // Sorted by an aggregate.
    let routes = |a: &Json| groups(a).iter().map(|g| g["by"]["attr.route"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=avg:attr.duration_ms&by=attr.route&sort=avg:attr.duration_ms:desc")).await;
    assert_eq!(routes(&a), ["/b", "/a"]);
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{early}&agg=avg:attr.duration_ms&by=attr.route&sort=avg:attr.duration_ms")).await;
    assert_eq!(routes(&a), ["/a", "/b"], "ascending unless asked otherwise, as LogsQL sorts");

    // Four fields, 501 locations, 500 kept: the one with a single request is the one left out, and truncation is said apart.
    let by = "by=attr.country&by=attr.region&by=attr.city&by=attr.route";
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&where=attr.route=/geo&{by}&agg=count&sort=count:desc&limit=500")).await;
    assert_eq!(groups(&a).len(), 500);
    assert_eq!(a["truncated"], true);
    assert!(groups(&a).iter().all(|g| g["values"]["count"] == 2 && g["by"]["attr.city"] != "City500" && g["by"]["attr.route"] == "/geo"), "{a}");
    assert_eq!(groups(&a).iter().map(|g| g["by"]["attr.city"].as_str().unwrap()).collect::<BTreeSet<_>>().len(), 500);
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&where=attr.route=/geo&{by}&agg=count&sort=count:asc&limit=1")).await;
    assert_eq!((groups(&a)[0]["by"]["attr.city"].as_str(), groups(&a)[0]["by"]["attr.country"].as_str(), a["truncated"].as_bool()), (Some("City500"), Some("C0"), Some(true)), "{a}");
    // An earlier K sees nothing stored after it.
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&by=attr.route&agg=count&k={k_first}")).await;
    assert_eq!(routes(&a), ["/a", "/b"], "{a}");

    // A field's values, most first.
    let a = ok(&store, tenant, &format!("/v1/app/logs/values?{w}&field=attr.route")).await;
    assert_eq!(a["values"], serde_json::json!([{ "value": "/geo", "count": 1001 }, { "value": "/a", "count": 3 }, { "value": "/b", "count": 2 }]), "{a}");
    assert_eq!(a["truncated"], false);
    let a = ok(&store, tenant, &format!("/v1/app/logs/values?{w}&field=attr.client_ip")).await;
    assert_eq!(a["values"], serde_json::json!([{ "value": "192.0.2.11", "count": 2 }, { "value": "203.0.113.33", "count": 2 }, { "value": "198.51.100.22", "count": 1 }]), "{a}");
    let a = ok(&store, tenant, &format!("/v1/app/logs/values?{w}&field=attr.client_ip&limit=1&where={}", enc("attr.client_ip@198.51.100.0/24"))).await;
    assert_eq!((a["values"][0]["value"].as_str(), a["truncated"].as_bool()), (Some("198.51.100.22"), Some(false)), "{a}");

    // Missing and malformed addresses fail membership, including in the IPv4 default route.
    let ip_time = to + S;
    send_logs(&*store, tenant, vec![line(ip_time, "INFO", "missing", &[]), line(ip_time, "INFO", "malformed", &[("client_ip", "unknown")]), line(ip_time, "INFO", "IPv6", &[("client_ip", "2001:db8::a")])]).await;
    for (condition, expected) in [("attr.client_ip!@0.0.0.0/0", 3), ("attr.client_ip@2001:db8::/32", 1), ("attr.client_ip!@2001:db8::/32", 2)] {
        let a = ok(&store, tenant, &format!("/v1/app/logs/stats?from={ip_time}&to={ip_time}&agg=count&where={}", enc(condition))).await;
        assert_eq!(groups(&a)[0]["values"]["count"], expected, "{a}");
    }

    for bad in ["agg=avg:route", "agg=quantile:attr.duration_ms:2", "agg=count&sort=avg:attr.x", "agg=count&limit=501", "agg=count&by=attr.a&by=attr.b&by=attr.c&by=attr.d&by=attr.e", "agg=sum:attr.x", "agg=count&step_s=0.5"] {
        let (status, a) = get(&store, tenant, &format!("/v1/app/logs/stats?{w}&{bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {a}");
    }
    assert_eq!(get(&store, tenant, &format!("/v1/app/logs/stats?from={from}&to={}&agg=count&step_s=1", from + 2_000 * S)).await.0, StatusCode::BAD_REQUEST, "too many steps");
    assert_eq!(get(&store, tenant, &format!("/v1/app/logs/values?{w}")).await.0, StatusCode::BAD_REQUEST, "no field");
}

fn id(trace: u8, n: u8) -> Vec<u8> {
    vec![trace, n, 0, 0, 0, 0, 0, 1]
}

fn span(trace: u8, n: u8, parent: Option<u8>, name: &str, start: u64, duration: u64, failed: bool) -> Span {
    Span {
        trace_id: vec![trace; 16],
        span_id: id(trace, n),
        parent_span_id: parent.map(|p| id(trace, p)).unwrap_or_default(),
        name: name.into(),
        kind: 2,
        start_time_unix_nano: start,
        end_time_unix_nano: start + duration,
        status: failed.then(|| Status { code: SpanStatus::Error as i32, message: "boom".into() }),
        ..Default::default()
    }
}

fn hex(trace: u8) -> String {
    format!("{trace:02x}").repeat(16)
}

fn traces(a: &Json) -> Vec<String> {
    a["traces"].as_array().unwrap_or_else(|| panic!("no traces: {a}")).iter().map(|t| t["trace_id"].as_str().unwrap().to_string()).collect()
}

async fn traces_answer<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let base = infr_server::otlp_http::now_ns() - 1_800 * S;
    let (a, b, c, d) = (0xa1, 0xb2, 0xc3, 0xd4);
    let mut root_a = span(a, 1, None, "GET /a", base + S, S, false);
    root_a.events = vec![Event { time_unix_nano: base + S + 10 * MS, name: "cache miss".into(), attributes: vec![kv("key", "user:1")], ..Default::default() }];
    let mut spans = vec![root_a, span(a, 2, Some(1), "db", base + S + 100 * MS, 500 * MS, false)];
    // A busy trace: its root and fifty children.
    spans.push(span(b, 1, None, "GET /b", base + 2 * S, 2 * S, false));
    spans.extend((2..52).map(|n| span(b, n, Some(1), "work", base + 2 * S + u64::from(n) * 10 * MS, 10 * MS, false)));
    // A trace whose root never came: its longest span is not a root's duration.
    spans.push(span(c, 2, Some(1), "db query", base + 3 * S, 5 * S, true));
    spans.push(span(c, 3, Some(1), "retry", base + 3 * S + 500 * MS, S, true));
    send_spans(&*store, tenant, spans).await;
    let k_first = store.published(tenant).await.unwrap();
    send_spans(&*store, tenant, vec![span(d, 1, None, "GET /d", base + 4 * S, 3 * S, false)]).await;
    let w = format!("from={base}&to={}", base + 600 * S);

    // Ranked by the root's duration; the trace missing its root is marked, and last.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&order=duration")).await;
    assert_eq!(traces(&a1), [hex(d), hex(b), hex(a), hex(c)], "{a1}");
    assert!(a1["available_from"].as_u64().unwrap() > 0);
    let t = &a1["traces"];
    assert_eq!((t[1]["spans"].as_u64(), t[1]["errors"].as_u64(), t[1]["root_name"].as_str(), t[1]["root_duration_ns"].as_u64(), t[1]["missing_root"].as_bool()), (Some(51), Some(0), Some("GET /b"), Some(2 * S), Some(false)), "{a1}");
    assert_eq!((t[1]["root_service"].as_str(), t[1]["start_ns"].as_u64()), (Some("backend"), Some(base + 2 * S)));
    assert_eq!((t[3]["missing_root"].as_bool(), t[3]["errors"].as_u64(), t[3]["spans"].as_u64()), (Some(true), Some(2), Some(2)), "{a1}");
    assert_eq!((t[3]["root_duration_ns"].clone(), t[3]["root_name"].clone()), (Json::Null, Json::Null));
    // The spans of one trace do not fill a list of traces.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&order=duration&limit=2")).await;
    assert_eq!((traces(&a1), a1["truncated"].as_bool()), (vec![hex(d), hex(b)], Some(true)), "{a1}");
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&order=newest&limit=3")).await;
    assert_eq!(traces(&a1), [hex(d), hex(c), hex(b)], "{a1}");
    // By failed spans anywhere in the trace.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&order=errors&limit=1")).await;
    assert_eq!(traces(&a1), [hex(c)], "{a1}");
    // Picked by a matching span, ranked whole.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&where=name=work")).await;
    assert_eq!((traces(&a1), a1["traces"][0]["spans"].as_u64()), (vec![hex(b)], Some(51)), "{a1}");
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&where={}&order=newest", enc("duration_ms>1500"))).await;
    assert_eq!(traces(&a1), [hex(d), hex(c), hex(b)], "{a1}");
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&where=status=error")).await;
    assert_eq!(traces(&a1), [hex(c)], "{a1}");
    // A span in a narrow window picks its trace, and the trace is read beyond the window.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?from={}&to={}&where=name=retry", base + 3 * S + 200 * MS, base + 3 * S + 600 * MS)).await;
    assert_eq!((traces(&a1), a1["traces"][0]["spans"].as_u64()), (vec![hex(c)], Some(2)), "{a1}");
    // An earlier K sees nothing stored after it.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces?{w}&order=duration&k={k_first}")).await;
    assert_eq!(traces(&a1), [hex(b), hex(a), hex(c)], "{a1}");

    // One trace, every span, with its events.
    let a1 = ok(&store, tenant, &format!("/v1/app/traces/{}", hex(b))).await;
    assert_eq!((a1["spans"].as_array().unwrap().len(), a1["missing_root"].as_bool()), (51, Some(false)), "{a1}");
    let a1 = ok(&store, tenant, &format!("/v1/app/traces/{}", hex(a))).await;
    let spans = a1["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 2);
    assert_eq!((spans[0]["name"].as_str(), spans[0]["events"][0]["name"].as_str(), spans[0]["events"][0]["attrs"]["key"].as_str()), (Some("GET /a"), Some("cache miss"), Some("user:1")), "{a1}");
    assert_eq!((spans[1]["parent_span_id"].as_str(), spans[1]["duration_ns"].as_u64(), spans[1]["service"].as_str()), (Some("a101000000000001"), Some(500 * MS), Some("backend")), "{a1}");
    let a1 = ok(&store, tenant, &format!("/v1/app/traces/{}", hex(c))).await;
    assert_eq!((a1["missing_root"].as_bool(), a1["spans"][0]["status"].as_str()), (Some(true), Some("error")), "{a1}");
    assert_eq!(get(&store, tenant, &format!("/v1/app/traces/{}?k={k_first}", hex(d))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ok(&store, tenant, &format!("/v1/app/traces/{}", hex(d))).await["spans"].as_array().unwrap().len(), 1);

    for bad in ["order=slowest".to_string(), "limit=1001".into(), format!("where={}", enc("attr.x>abc")), "where=label.x=1".into(), "workload=nonsense".into()] {
        assert_eq!(get(&store, tenant, &format!("/v1/app/traces?{w}&{bad}")).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(get(&store, tenant, "/v1/app/traces/xyz").await.0, StatusCode::BAD_REQUEST);
}

/// A request stored under two K is read once, at the first: in pages, aggregates, values and traces.
async fn stored_twice_read_once<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let base = infr_server::otlp_http::now_ns() - 1_800 * S;
    let logs = logs_body(vec![line(base + S, "INFO", "once", &[("route", "/a"), ("duration_ms", "3")]), line(base + 2 * S, "INFO", "once", &[("route", "/a"), ("duration_ms", "5")])]);
    send(&*store, tenant, Signal::Logs, &logs).await;
    let first = store.published(tenant).await.unwrap();
    let again = store_again(&*store, tenant, Signal::Logs, &logs).await;
    assert!(again > first && store.published(tenant).await.unwrap() >= again);
    let w = format!("from={base}&to={}", base + 600 * S);
    let a = ok(&store, tenant, &format!("/v1/app/logs?{w}")).await;
    assert_eq!(lines(&a).len(), 2, "{a}");
    assert!(lines(&a).iter().all(|l| l["k"] == first), "{a}");
    let a = ok(&store, tenant, &format!("/v1/app/logs/stats?{w}&agg=count&agg=avg:attr.duration_ms")).await;
    assert_eq!(groups(&a)[0]["values"]["count"], 2, "{a}");
    assert!(near(&groups(&a)[0]["values"]["avg:attr.duration_ms"], 4.0), "{a}");
    let a = ok(&store, tenant, &format!("/v1/app/logs/values?{w}&field=attr.route")).await;
    assert_eq!(a["values"], serde_json::json!([{ "value": "/a", "count": 2 }]), "{a}");
    // A wide window can use hourly copy counts. A retry must still be read once, at either held K.
    for k in [first, again] {
        let a = ok(&store, tenant, &format!("/v1/app/logs/stats?from={}&to={}&k={k}&agg=count", base - 7200 * S, base + 600 * S)).await;
        assert_eq!(groups(&a)[0]["values"]["count"], 2, "{a}");
    }
    // The sources, of the window and of a project, count its lines once too.
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    common::make_project(&app, r#"{ "schema": "infrensic.project/1", "name": "inv", "title": "Inv", "parts": [{ "id": "backend", "source": { "service.name": "backend" }, "from_any_sender": true }], "landing": "overview" }"#).await;
    for scope in ["", "&project=inv"] {
        let a = ok(&store, tenant, &format!("/v1/app/sources?{w}{scope}")).await;
        let rows: Vec<u64> = a["sources"].as_array().unwrap().iter().map(|s| s["source"]["rows"].as_u64().unwrap()).collect();
        assert_eq!(rows, [2], "{scope}: {a}");
    }
    let spans = spans_body(vec![span(0xe5, 1, None, "GET /e", base + S, S, false), span(0xe5, 2, Some(1), "db", base + S, S / 2, true)]);
    send(&*store, tenant, Signal::Traces, &spans).await;
    store_again(&*store, tenant, Signal::Traces, &spans).await;
    let a = ok(&store, tenant, &format!("/v1/app/traces?{w}")).await;
    assert_eq!((a["traces"][0]["spans"].as_u64(), a["traces"][0]["errors"].as_u64()), (Some(2), Some(1)), "{a}");
    assert_eq!(ok(&store, tenant, &format!("/v1/app/traces/{}", hex(0xe5))).await["spans"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_request_stored_twice_is_read_once_in_memory() {
    stored_twice_read_once(Arc::new(MemoryStore::default()), "t-twice").await;
}

#[tokio::test]
async fn sql_a_request_stored_twice_is_read_once_in_clickhouse() {
    let Some(store) = sql().await else { return };
    stored_twice_read_once(Arc::new(store), &format!("t-twice-{}", infr_server::store::query_id())).await;
}

#[tokio::test]
async fn logs_page_and_order_in_memory() {
    logs_answer(Arc::new(MemoryStore::default()), "t-logs").await;
}

#[tokio::test]
async fn logs_stats_and_values_in_memory() {
    stats_answer(Arc::new(MemoryStore::default()), "t-stats").await;
}

#[tokio::test]
async fn traces_rank_whole_in_memory() {
    traces_answer(Arc::new(MemoryStore::default()), "t-traces").await;
}

async fn sql() -> Option<infr_server::store_sql::SqlStore> {
    common::sql_store().await
}

#[tokio::test]
async fn sql_logs_page_and_order_in_clickhouse() {
    let Some(store) = sql().await else { return };
    logs_answer(Arc::new(store), &format!("t-logs-{}", infr_server::store::query_id())).await;
}

#[tokio::test]
async fn sql_logs_stats_and_values_in_clickhouse() {
    let Some(store) = sql().await else { return };
    stats_answer(Arc::new(store), &format!("t-stats-{}", infr_server::store::query_id())).await;
}

#[tokio::test]
async fn sql_traces_rank_whole_in_clickhouse() {
    let Some(store) = sql().await else { return };
    traces_answer(Arc::new(store), &format!("t-traces-{}", infr_server::store::query_id())).await;
}

async fn app_filter_bytes<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    use infr_server::app_logs::{Filter, TraceRead};
    use infr_server::app_query::Cond;
    use infr_server::store::{LabelValuesRead, NameForm, PointsRead};

    let value = "path\\new'\t\n%_end";
    let near = value.replace("%_", "XY");
    let now = infr_server::otlp_http::now_ns();
    let body = format!("saw {value} here");
    send_logs(&*store, tenant, vec![line(now, "INFO", &body, &[(value, value)]), line(now, "INFO", &format!("saw {near} here"), &[(value, &near)])]).await;
    for query in [
        format!("where={}", enc(&format!("body={body}"))),
        format!("or={}", enc(&format!("attr.{value}={value}"))),
        format!("text={}", enc(value)),
        format!("where={}", enc(r"body=~path\\new'\s+%_end")),
    ] {
        let a = ok(&store, tenant, &format!("/v1/app/logs?from={now}&to={now}&{query}")).await;
        assert_eq!(lines(&a).iter().map(|l| l["body"].as_str().unwrap()).collect::<Vec<_>>(), [body.as_str()], "{query}");
    }

    for route in [value, &near] {
        let metric = common::counter_request(&[("service.name", "orchard")], "requests", &[(value, route)], now - S, &[(now, 1.0)]);
        send(&*store, tenant, Signal::Metrics, &metric).await;
    }
    let names = vec![NameForm { name: "requests".into(), only: None }];
    let k = store.published(tenant).await.unwrap();
    let wheres = vec![Cond::parse(&format!("label.{value}={value}"), "app_points").unwrap()];
    let q = PointsRead { names: names.clone(), wheres, from_ns: now, to_ns: now, k, ..Default::default() };
    let streams = store.read_points(tenant, &q).await.unwrap().unwrap();
    assert_eq!(streams.iter().map(|s| s.keys[&format!("label.{value}")].as_str()).collect::<Vec<_>>(), [value]);
    let labels = LabelValuesRead { names, label: value.into(), sources: None, from_ns: now, to_ns: now, k, limit: 10 };
    let values = store.app_label_values(tenant, &labels).await.unwrap().unwrap();
    assert_eq!(values.values.iter().map(|v| v.value.as_str()).collect::<Vec<_>>(), [value, &near]);

    // OTLP renders binary IDs as hex. Give the store two opaque IDs to exercise its own filter.
    let spans = spans_body(vec![span(1, 1, None, "one", now, S, false), span(2, 1, None, "two", now, S, false)]);
    let mut decoded = otlp::decode(Signal::Traces, &spans).unwrap();
    let otlp::AppRows::Spans(rows) = &mut decoded.rows else { unreachable!() };
    rows[0].trace_id = value.into();
    rows[1].trace_id = near;
    infr_server::otlp_http::ingest(&*store, &who(tenant), Signal::Traces, &spans, decoded, now).await.unwrap();
    let filter = Filter { from_ns: now, to_ns: now, k: store.published(tenant).await.unwrap(), ..Default::default() };
    let spans = store.read_trace(tenant, &TraceRead { filter, trace_id: value.into() }).await.unwrap().unwrap();
    assert_eq!(spans.iter().map(|s| s.trace_id.as_str()).collect::<Vec<_>>(), [value]);
}

#[tokio::test]
async fn app_filter_bytes_in_memory() {
    app_filter_bytes(Arc::new(MemoryStore::default()), "t-filter").await;
}

#[tokio::test]
async fn sql_app_filter_bytes_in_clickhouse() {
    let Some(store) = sql().await else { return };
    app_filter_bytes(Arc::new(store), &format!("t-filter-{}", infr_server::store::query_id())).await;
}

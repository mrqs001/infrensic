//! What the integration suites share.
//!
//! The real store needs ClickHouse and PostgreSQL: `lab/server/up.sh`, then
//! `source lab/runs/server/env`. Without them a test says so and passes, unless
//! `INFR_REQUIRE_SQL=1`, under which a missing database fails it.
#![allow(dead_code)]

use std::collections::BTreeMap;

use infr_server::store_sql::SqlStore;

/// The databases' addresses and password, as `lab/runs/server/env` gives them.
pub struct SqlEnv {
    pub clickhouse: String,
    pub password: String,
    pub postgres: String,
}

/// Whether a test that needs the databases fails without them, rather than passing.
pub fn sql_required() -> bool {
    std::env::var("INFR_REQUIRE_SQL").is_ok_and(|v| v == "1")
}

pub const REQUIRED: &str = "INFR_REQUIRE_SQL=1: the databases are required: run lab/server/up.sh and source lab/runs/server/env";

/// The databases' settings, or None when they are not configured. Under `INFR_REQUIRE_SQL=1`
/// their absence panics.
pub fn sql_env() -> Option<SqlEnv> {
    match (std::env::var("INFR_CLICKHOUSE_URL"), std::env::var("INFR_CLICKHOUSE_PASSWORD"), std::env::var("INFR_POSTGRES_URL")) {
        (Ok(clickhouse), Ok(password), Ok(postgres)) => Some(SqlEnv { clickhouse, password, postgres }),
        _ if sql_required() => panic!("{REQUIRED}"),
        _ => {
            eprintln!("SKIPPED: the databases are not configured. Run lab/server/up.sh and source lab/runs/server/env");
            None
        }
    }
}

/// The real store, or None when the databases are not configured. Under `INFR_REQUIRE_SQL=1`
/// their absence panics.
pub async fn sql_store() -> Option<SqlStore> {
    let env = sql_env()?;
    Some(SqlStore::connect(&env.clickhouse, &env.password, &env.postgres).await.expect("the databases are configured and should answer"))
}

// ---- One seeded store: what each query kind's example is answered from. ----

use infr_model::v2::{Body as RecordBody, CapState, Id128, Object, Record, Samples, Subject, Tick, V2};
use infr_resolve::testkit::{Host, S, cid};
use infr_server::store::{Registry, Sender, Store, Stream};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use prost::Message;

/// What `seeded` stored, to ask by.
pub struct Seeded {
    pub from: u64,
    pub to: u64,
    /// When backend-1 runs: backend-2 replaces it between V and `to`.
    pub v: u64,
    /// H1, the host.
    pub host: Id128,
    pub sender: Sender,
    pub trace_id: String,
    /// The label of backend-1's chart: its pod's cgroup.
    pub first_pod_slice: String,
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::StringValue(v.into())) }), ..Default::default() }
}

/// Records stored as the gateway stores an agent's batch.
pub async fn put<S2: Store>(store: &S2, tenant: &str, stream: Stream, lines: Vec<Record>) {
    let (producer, epoch, last) = (lines[0].producer, lines[0].epoch, lines.last().unwrap().seq);
    let text: Vec<String> = lines.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
    let batch = lines.into_iter().zip(text.iter().map(String::as_str)).collect();
    infr_server::gateway::store(store, tenant, stream, producer, epoch, batch, last).await.unwrap();
}

/// A host H1 scanned every 15 s for 300 s. It runs the Kubernetes pod backend-1 of shop/backend
/// until 210 s, when backend-2, in a pod of its own, replaces it; its samples say the host's
/// busy CPU is 0.8 cores and each pod's CPU. A sender scoped to H1 sends, as `web` with
/// `k8s.pod.name=backend-1`, from 30 s to 200 s: a counter rising 6 a minute on route /a,
/// 7 log lines on route /a, and one trace of 2 spans. V is 120 s.
pub async fn seeded<S2: Store + Registry>(store: &S2, tenant: &str) -> Seeded {
    let h = host_one(store, tenant).await;
    seeded_telemetry(store, tenant, &h).await
}

/// H1 of `seeded`, its records and samples stored: backend-1 of shop/backend until 210 s, then
/// backend-2.
pub async fn host_one<S2: Store>(store: &S2, tenant: &str) -> Host {
    let mut h = Host::new(1);
    h.coverage(&[("metrics", CapState::Ok)]);
    let first = h.contained(100, 1, "/app/backend", &cid('a'), true);
    let Object::Process(mut second) = h.contained(200, 205, "/app/backend", &cid('b'), true) else { unreachable!() };
    second.cgroup = second.cgroup.replace("pod5abc", "pod5abd");
    let (first_pod, second_pod) = (h.pod_container(&cid('a'), "backend-1", "shop", "backend"), h.pod_container(&cid('b'), "backend-2", "shop", "backend"));
    for i in 0..=20u64 {
        h.at(i as f64 * 15.0).scan();
        if i == 0 {
            h.see(first_pod.clone());
            h.see(first.clone());
        }
        if i == 14 {
            h.unsee(&first, 14);
            h.unsee(&first_pod, 14);
            h.see(second_pod.clone());
            h.see(Object::Process(second.clone()));
        }
    }
    put(store, tenant, Stream::Records, h.records()).await;
    let mut seq = 0;
    let mut lines = Vec::new();
    for i in 0..=20u64 {
        let t = (i * 15) as f64;
        let mut line = |body: RecordBody| {
            lines.push(Record { v: V2, producer: h.producer, epoch: h.epoch, seq, boot_id: h.boot_id.clone(), boot_ns: i * 15 * S, wall_ns: h.wall(t), body });
            seq += 1;
        };
        let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
        let pod = if i < 14 { "kubepods-burstable-pod5abc.slice" } else { "kubepods-burstable-pod5abd.slice" };
        line(RecordBody::Samples(Samples { subject: Subject::Cgroup { path: format!("/kubepods.slice/kubepods-burstable.slice/{pod}"), inode: if i < 14 { 41 } else { 42 } }, values: values(&[("cpu_seconds", 0.4 * t), ("memory_working_set_bytes", 100.0 * 1024.0 * 1024.0)]) }));
        line(RecordBody::Samples(Samples { subject: Subject::Host, values: values(&[("cpu_user_seconds", 0.6 * t), ("cpu_system_seconds", 0.2 * t), ("cpu_idle_seconds", 1.2 * t), ("cpus", 2.0)]) }));
        line(RecordBody::Tick(Tick { id: i + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
    }
    put(store, tenant, Stream::Samples, lines).await;
    h
}

async fn seeded_telemetry<S2: Store + Registry>(store: &S2, tenant: &str, h: &Host) -> Seeded {
    let sender = Sender { tenant: tenant.into(), name: "web".into(), id: Id128(0x5eed), scope: format!("host:{}", h.producer), project: None };
    assert_eq!(store.ingest_token_make(&sender, &format!("hash-seeded-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    let resource = || Some(Resource { attributes: vec![kv("service.name", "web"), kv("k8s.namespace.name", "shop"), kv("k8s.pod.name", "backend-1")], ..Default::default() });
    let send = async |signal: infr_server::otlp::Signal, body: Vec<u8>| {
        let decoded = infr_server::otlp::decode(signal, &body).unwrap();
        infr_server::otlp_http::ingest(store, &sender, signal, &body, decoded, infr_server::otlp_http::now_ns()).await.unwrap();
    };
    let points = (3..=20u64).map(|i| NumberDataPoint { attributes: vec![kv("route", "/a")], start_time_unix_nano: h.wall(20.0), time_unix_nano: h.wall(i as f64 * 10.0), value: Some(number_data_point::Value::AsDouble(i as f64)), ..Default::default() }).collect();
    let metric = Metric { name: "http_requests_total".into(), data: Some(Data::Sum(Sum { data_points: points, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() };
    send(infr_server::otlp::Signal::Metrics, ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: resource(), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
    let log_records = (4..=10u64).map(|i| LogRecord { time_unix_nano: h.wall(i as f64 * 10.0), observed_time_unix_nano: h.wall(i as f64 * 10.0), severity_text: "INFO".into(), body: Some(AnyValue { value: Some(Any::StringValue("GET /a".into())) }), attributes: vec![kv("route", "/a")], ..Default::default() }).collect();
    send(infr_server::otlp::Signal::Logs, ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: resource(), scope_logs: vec![ScopeLogs { log_records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
    let trace_id = "0af7651916cd43dd8448eb211c80319c".to_string();
    let id = (0..16).map(|i| u8::from_str_radix(&trace_id[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>();
    let span = |span_id: u8, parent: Option<u8>, start: u64| Span { trace_id: id.clone(), span_id: vec![0, 0, 0, 0, 0, 0, 0, span_id], parent_span_id: parent.map(|p| vec![0, 0, 0, 0, 0, 0, 0, p]).unwrap_or_default(), name: "GET /a".into(), kind: 2, start_time_unix_nano: start, end_time_unix_nano: start + 20_000_000, attributes: vec![kv("route", "/a")], ..Default::default() };
    let spans = vec![span(1, None, h.wall(60.0)), span(2, Some(1), h.wall(60.0) + 1_000_000)];
    send(infr_server::otlp::Signal::Traces, ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: resource(), scope_spans: vec![ScopeSpans { spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
    Seeded { from: h.wall(0.0), to: h.wall(300.0), v: h.wall(120.0), host: h.producer, sender, trace_id, first_pod_slice: "kubepods-burstable-pod5abc.slice".into() }
}

/// One OTLP logs request of `n` lines from `service`, at the server's clock, as protobuf.
pub fn log_request(service: &str, n: u64) -> Vec<u8> {
    let now = infr_server::otlp_http::now_ns();
    let log_records = (0..n).map(|i| LogRecord { time_unix_nano: now - (n - i) * 1_000_000, observed_time_unix_nano: now, severity_text: "INFO".into(), body: Some(AnyValue { value: Some(Any::StringValue(format!("line {i}"))) }), ..Default::default() }).collect();
    let resource = Some(Resource { attributes: vec![kv("service.name", service)], ..Default::default() });
    ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource, scope_logs: vec![ScopeLogs { log_records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

// ---- OTLP requests of one source each, written by hand. ----

pub fn resource_of(attrs: &[(&str, &str)]) -> Option<Resource> {
    Some(Resource { attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() })
}

/// Lines of one source: each at its time, with its attributes.
pub fn lines_request(resource: &[(&str, &str)], lines: &[(u64, Vec<(&str, &str)>)]) -> Vec<u8> {
    let log_records = lines.iter().map(|(t, attrs)| LogRecord { time_unix_nano: *t, observed_time_unix_nano: *t, severity_text: "INFO".into(), body: Some(AnyValue { value: Some(Any::StringValue("a line".into())) }), attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() }).collect();
    ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: resource_of(resource), scope_logs: vec![ScopeLogs { log_records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

/// One line each of many sources, each at its time: `(resource, time)`.
pub fn many_sources_request(sources: &[(Vec<(String, String)>, u64)]) -> Vec<u8> {
    let resource_logs = sources
        .iter()
        .map(|(attrs, t)| {
            let record = LogRecord { time_unix_nano: *t, observed_time_unix_nano: *t, body: Some(AnyValue { value: Some(Any::StringValue("one".into())) }), ..Default::default() };
            ResourceLogs { resource: Some(Resource { attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() }), scope_logs: vec![ScopeLogs { log_records: vec![record], ..Default::default() }], ..Default::default() }
        })
        .collect();
    ExportLogsServiceRequest { resource_logs }.encode_to_vec()
}

fn metrics_request(resource: &[(&str, &str)], metric: Metric) -> Vec<u8> {
    ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: resource_of(resource), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

/// A cumulative counter of one source, by its labels: each point's time and value.
pub fn counter_request(resource: &[(&str, &str)], name: &str, labels: &[(&str, &str)], start: u64, points: &[(u64, f64)]) -> Vec<u8> {
    let data_points = points.iter().map(|(t, v)| NumberDataPoint { attributes: labels.iter().map(|(k, v)| kv(k, v)).collect(), start_time_unix_nano: start, time_unix_nano: *t, value: Some(number_data_point::Value::AsDouble(*v)), ..Default::default() }).collect();
    metrics_request(resource, Metric { name: name.into(), data: Some(Data::Sum(Sum { data_points, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() })
}

/// A gauge of one source: each point's time and value.
pub fn gauge_request(resource: &[(&str, &str)], name: &str, points: &[(u64, f64)]) -> Vec<u8> {
    use opentelemetry_proto::tonic::metrics::v1::Gauge;
    let data_points = points.iter().map(|(t, v)| NumberDataPoint { time_unix_nano: *t, value: Some(number_data_point::Value::AsDouble(*v)), ..Default::default() }).collect();
    metrics_request(resource, Metric { name: name.into(), data: Some(Data::Gauge(Gauge { data_points })), ..Default::default() })
}

/// A cumulative histogram of one source: each point's time and the count in each bucket.
pub fn histogram_request(resource: &[(&str, &str)], name: &str, bounds: &[f64], start: u64, points: &[(u64, Vec<u64>)]) -> Vec<u8> {
    use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint};
    let data_points = points.iter().map(|(t, counts)| HistogramDataPoint { start_time_unix_nano: start, time_unix_nano: *t, count: counts.iter().sum(), explicit_bounds: bounds.to_vec(), bucket_counts: counts.clone(), ..Default::default() }).collect();
    metrics_request(resource, Metric { name: name.into(), data: Some(Data::Histogram(Histogram { data_points, aggregation_temporality: 2 })), ..Default::default() })
}

/// Spans of one source in one trace: each its ID, its parent's, its start and its duration.
pub fn spans_request(resource: &[(&str, &str)], trace_id: &str, spans: &[(u8, Option<u8>, u64, u64)]) -> Vec<u8> {
    let id: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&trace_id[i * 2..i * 2 + 2], 16).unwrap()).collect();
    let spans = spans.iter().map(|(span, parent, start, took)| Span { trace_id: id.clone(), span_id: vec![0, 0, 0, 0, 0, 0, 0, *span], parent_span_id: parent.map(|p| vec![0, 0, 0, 0, 0, 0, 0, p]).unwrap_or_default(), name: format!("span {span}"), kind: 2, start_time_unix_nano: *start, end_time_unix_nano: start + took, ..Default::default() }).collect();
    ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: resource_of(resource), scope_spans: vec![ScopeSpans { spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

/// One request of a sender, stored as the OTLP listener stores it.
pub async fn send<S2: Store>(store: &S2, sender: &Sender, signal: infr_server::otlp::Signal, body: Vec<u8>) {
    let decoded = infr_server::otlp::decode(signal, &body).unwrap();
    let ingested = infr_server::otlp_http::ingest(store, sender, signal, &body, decoded, infr_server::otlp_http::now_ns()).await.unwrap();
    assert_eq!(ingested.rejected, 0, "{}", ingested.why);
}

// ---- Two projects and an outsider: what project questions are asked of. ----

/// `p`: parts web (service.name=web), all (k8s.namespace.name=lab), pg (service.name=postgres,
/// from any sender) and stage, with no counterpart.
pub const PROJECT_P: &str = r#"{ "schema": "infrensic.project/1", "name": "p", "title": "P", "parts": [
  { "id": "web", "source": { "service.name": "web" } },
  { "id": "all", "source": { "k8s.namespace.name": "lab" } },
  { "id": "pg", "source": { "service.name": "postgres" }, "from_any_sender": true },
  { "id": "stage", "title": "Stage" } ], "landing": "overview" }"#;

/// `q`: the part pg, from any sender.
pub const PROJECT_Q: &str = r#"{ "schema": "infrensic.project/1", "name": "q", "title": "Q", "parts": [
  { "id": "pg", "source": { "service.name": "postgres" }, "from_any_sender": true } ], "landing": "overview" }"#;

/// What `projects_seed` stored, to ask by.
pub struct ProjectsSeed {
    pub from: u64,
    pub to: u64,
    /// H1, from `host_one`.
    pub host: Id128,
    pub p_web: Sender,
    pub q_other: Sender,
    pub loose: Sender,
    pub web_trace: String,
    pub store_trace: String,
    pub loose_trace: String,
}

/// The bounds of a duration histogram, as the seed's are.
pub const BOUNDS: [f64; 5] = [0.1, 0.5, 1.0, 2.0, 5.0];

/// Makes a project through the API, as an owner would.
pub async fn make_project(app: &axum::Router, text: &str) {
    let name = serde_json::from_str::<serde_json::Value>(text).unwrap()["name"].as_str().unwrap().to_string();
    let made = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, ("if-none-match", "*")], text).await;
    assert_eq!(made.status, axum::http::StatusCode::CREATED, "{name}: {}", made.text);
}

/// A sender and its token, kept as the registry keeps them.
pub async fn sender_of<S2: Registry>(store: &S2, tenant: &str, name: &str, id: u128, scope: &str, project: Option<&str>) -> Sender {
    let sender = Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: scope.into(), project: project.map(str::to_string) };
    assert_eq!(store.ingest_token_make(&sender, &format!("hash-{tenant}-{name}")).await.unwrap(), infr_server::store::Made::Made);
    sender
}

/// H1 of `host_one`, the projects `p` and `q`, and what their tokens and an outsider send, from
/// 40 s to 200 s of H1's 300:
/// - `p`'s token `p-web` sends `web` (namespace lab): 7 lines on route /a, `requests_total` of
///   /a rising by 7, `duration_seconds` whose bins rise by 0, 95, 5, 0, 0, 0, and a trace of two
///   spans; `store` (namespace lab): 5 lines on /b, `requests_total` of /b rising by 5,
///   `duration_seconds` rising by 0, 0, 0, 95, 5, 0, and a trace of one span; `jobs` (namespace
///   batch): 3 lines;
/// - `q`'s token sends `other`: 3 lines;
/// - `loose`, of no project, sends `postgres`: 2 lines; `loose`: 4 lines and `outsider_total` of
///   zone z; `web` (namespace lab): 6 lines on /a and a trace of one span.
pub async fn projects_seed<S2: Store + Registry>(store: &std::sync::Arc<S2>, tenant: &str) -> ProjectsSeed {
    use infr_server::otlp::Signal;
    let h = host_one(&**store, tenant).await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    make_project(&app, PROJECT_P).await;
    make_project(&app, PROJECT_Q).await;
    let p_web = sender_of(&**store, tenant, "p-web", 0x9001, "", Some("p")).await;
    let q_other = sender_of(&**store, tenant, "q-other", 0x9002, "", Some("q")).await;
    let loose = sender_of(&**store, tenant, "loose", 0x9003, "cluster:lab", None).await;
    let t = |secs: u64| h.wall(secs as f64);
    let lines = |first: u64, n: u64, attrs: Vec<(&'static str, &'static str)>| (0..n).map(|i| (t(first + i * 10), attrs.clone())).collect::<Vec<_>>();
    let web = [("service.name", "web"), ("k8s.namespace.name", "lab")];
    let store_r = [("service.name", "store"), ("k8s.namespace.name", "lab")];
    send(&**store, &p_web, Signal::Logs, lines_request(&web, &lines(40, 7, vec![("route", "/a")]))).await;
    send(&**store, &p_web, Signal::Logs, lines_request(&store_r, &lines(45, 5, vec![("route", "/b")]))).await;
    send(&**store, &p_web, Signal::Logs, lines_request(&[("service.name", "jobs"), ("k8s.namespace.name", "batch")], &lines(50, 3, vec![]))).await;
    let rising = |n: u64| (0..=n).map(|i| (t(40 + i * 20), i as f64)).collect::<Vec<_>>();
    send(&**store, &p_web, Signal::Metrics, counter_request(&web, "requests_total", &[("route", "/a")], t(30), &rising(7))).await;
    send(&**store, &p_web, Signal::Metrics, counter_request(&store_r, "requests_total", &[("route", "/b")], t(30), &rising(5))).await;
    send(&**store, &p_web, Signal::Metrics, histogram_request(&web, "duration_seconds", &BOUNDS, t(30), &[(t(40), vec![0; 6]), (t(200), vec![0, 95, 5, 0, 0, 0])])).await;
    send(&**store, &p_web, Signal::Metrics, histogram_request(&store_r, "duration_seconds", &BOUNDS, t(30), &[(t(40), vec![0; 6]), (t(200), vec![0, 0, 0, 95, 5, 0])])).await;
    let (web_trace, store_trace, loose_trace) = (format!("{:032x}", 0xa1), format!("{:032x}", 0xa2), format!("{:032x}", 0xa3));
    send(&**store, &p_web, Signal::Traces, spans_request(&web, &web_trace, &[(1, None, t(60), 30_000_000), (2, Some(1), t(60) + 1_000_000, 10_000_000)])).await;
    send(&**store, &p_web, Signal::Traces, spans_request(&store_r, &store_trace, &[(1, None, t(70), 50_000_000)])).await;
    send(&**store, &q_other, Signal::Logs, lines_request(&[("service.name", "other")], &lines(40, 3, vec![]))).await;
    send(&**store, &loose, Signal::Logs, lines_request(&[("service.name", "postgres")], &lines(40, 2, vec![]))).await;
    let loose_r = [("service.name", "loose")];
    send(&**store, &loose, Signal::Logs, lines_request(&loose_r, &lines(40, 4, vec![]))).await;
    send(&**store, &loose, Signal::Metrics, counter_request(&loose_r, "outsider_total", &[("zone", "z")], t(30), &rising(3))).await;
    send(&**store, &loose, Signal::Logs, lines_request(&web, &lines(42, 6, vec![("route", "/a")]))).await;
    send(&**store, &loose, Signal::Traces, spans_request(&web, &loose_trace, &[(1, None, t(80), 20_000_000)])).await;
    ProjectsSeed { from: h.wall(0.0), to: h.wall(300.0), host: h.producer, p_web, q_other, loose, web_trace, store_trace, loose_trace }
}

// ---- Hosts running pods, and two clusters with the same names. ----

/// A host like H1 of `host_one`, numbered `n`, whose pod `pod` of shop/`workload` runs throughout.
pub async fn pod_host<S: Store>(store: &S, tenant: &str, n: u8, pod: &str, workload: &str, container: char) -> Id128 {
    let mut h = Host::new(n);
    h.coverage(&[("metrics", CapState::Ok)]);
    let process = h.contained(100, 1, &format!("/app/{workload}"), &cid(container), true);
    let described = h.pod_container(&cid(container), pod, "shop", workload);
    for i in 0..=20u64 {
        h.at(i as f64 * 15.0).scan();
        if i == 0 {
            h.see(described.clone());
            h.see(process.clone());
        }
    }
    put(store, tenant, Stream::Records, h.records()).await;
    h.producer
}

/// `secs` after the test hosts booted, on the wall clock.
pub fn wall(secs: u64) -> u64 {
    infr_resolve::testkit::T0 + secs * S
}

/// `n` lines of `service`, which names the pod `pod` of shop, from 40 s, 10 s apart.
pub fn pod_lines(pod: &str, service: &str, n: u64) -> Vec<u8> {
    lines_request(&[("service.name", service), ("k8s.namespace.name", "shop"), ("k8s.pod.name", pod)], &(0..n).map(|i| (wall(40 + i * 10), vec![])).collect::<Vec<_>>())
}

/// Hosts 1 and 2 each run backend-1 in shop; clusters a (host 1) and b (host 2); a sender scoped
/// to each sends lines of backend-1.
pub async fn two_clusters<S: Store + Registry>(store: &std::sync::Arc<S>, tenant: &str) -> (Id128, Id128) {
    let h1 = host_one(&**store, tenant).await.producer;
    let h2 = pod_host(&**store, tenant, 2, "backend-1", "backend", 'd').await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    for name in ["c", "d"] {
        let project = serde_json::json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": [{ "name": "a", "producers": [h1.to_string()] }, { "name": "b", "producers": [h2.to_string()] }], "parts": [
            { "id": "backend", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" });
        make_project(&app, &project.to_string()).await;
    }
    let a = sender_of(&**store, tenant, "ca", 0x9301, "cluster:a", None).await;
    let b = sender_of(&**store, tenant, "cb", 0x9302, "cluster:b", None).await;
    send(&**store, &a, infr_server::otlp::Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    send(&**store, &b, infr_server::otlp::Signal::Logs, pod_lines("backend-1", "api", 4)).await;
    (h1, h2)
}

// ---- Asking a router, through its HTTP interface. ----

/// The API token the route suites' routers are made with, as a header.
pub const BEARER: (&str, &str) = ("authorization", "Bearer t");

/// What a router answered: its status, its `ETag`, and its body as text.
pub struct Answered {
    pub status: axum::http::StatusCode,
    pub etag: Option<String>,
    pub text: String,
}

impl Answered {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.text).unwrap_or(serde_json::Value::Null)
    }
}

pub async fn ask(app: &axum::Router, method: &str, uri: &str, headers: &[(&str, &str)], body: impl Into<String>) -> Answered {
    use http_body_util::BodyExt;
    let mut request = axum::http::Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        request = request.header(*k, *v);
    }
    let r = tower::ServiceExt::oneshot(app.clone(), request.body(axum::body::Body::from(body.into())).unwrap()).await.unwrap();
    let status = r.status();
    let etag = r.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
    let text = String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    Answered { status, etag, text }
}

// ---- Invalid dashboard documents and their diagnostic pointers. ----

/// Each case changes one pointer of the every-type example, checked for the stand-in project:
/// the pointer, its new value, where the problem is said, and words it says.
pub fn mistakes() -> Vec<(&'static str, serde_json::Value, &'static str, &'static str)> {
    use serde_json::json;
    vec![
        ("/panels/0/type", json!("pie"), "/panels/0/type", "pie"),
        ("/panels/0/grid/w", json!(30), "/panels/0/grid/w", "24"),
        ("/panels/0/grid", json!({ "x": 20, "y": 0, "w": 8, "h": 4 }), "/panels/0/grid", "past the 24 columns"),
        ("/panels/1/grid", json!({ "x": 0, "y": 0, "w": 24, "h": 8 }), "/panels/1/grid", "overlaps panel flow"),
        // Whole numbers written with a fraction are the schema's integers, and placed as they are.
        ("/panels/1/grid", json!({ "x": 0.0, "y": 0.0, "w": 24.0, "h": 8.0 }), "/panels/1/grid", "overlaps panel flow"),
        ("/panels/1/grid", json!({ "x": 20.0, "y": 8, "w": 6, "h": 4 }), "/panels/1/grid", "past the 24 columns"),
        ("/panels/1/id", json!("flow"), "/panels/1/id", "given to panel 0"),
        ("/variables/1/name", json!("route"), "/variables/1/name", "route is declared twice"),
        ("/variables/0/query/id", json!("a"), "/variables/0/query", "id"),
        ("/panels/1/queries/0/k", json!(7), "/panels/1/queries/0/k", "the time range, V and K come from the page"),
        ("/panels/1/queries/0/project", json!("x"), "/panels/1/queries/0/project", "the project comes from the dashboard"),
        ("/panels/1/queries/0/kind", json!("promql"), "/panels/1/queries/0/kind", "promql"),
        ("/panels/1/queries/0/where", json!(["label.a=1", "attr.price=5"]), "/panels/1/queries/0/where/1", "on metric points, a condition reads label., resource."),
        ("/panels/1/queries/0/where", json!(["label.route=$route2"]), "/panels/1/queries/0/where/0", "no variable route2"),
        ("/panels/1/queries/0/fn", json!("quantile"), "/panels/1/queries/0/q", "a quantile needs q"),
        ("/panels/2/queries/0/by", json!(["label.status", "attr.route"]), "/panels/2/queries/0/by/1", "a metric stream has no attr.route"),
        ("/panels/1/queries/0/name", json!("~standin_(http"), "/panels/1/queries/0/name", "not a pattern this server reads"),
        ("/panels/3/queries/0/sort", json!("avg:attr.duration_ms:desc"), "/panels/3/queries/0/sort", "sort names one of the aggregates asked"),
        ("/panels/8/queries/0/trace_id", json!("xyz"), "/panels/8/queries/0/trace_id", "a trace ID is 32 hexadecimal digits"),
        ("/panels/0/options/parts/0/figures/0/value/query", json!("a"), "/panels/0/options/parts/0/figures/0/value/query", "names no query of this panel"),
        ("/panels/0/options/parts/0/opens", json!(["flow"]), "/panels/0/options/parts/0/opens/0", "a panel cannot open itself"),
        ("/panels/0/options/parts/0/part", json!("nope"), "/panels/0/options/parts/0/part", "no part nope in project standin"),
        // A part is drawn whatever it is, and asked only when it reads rows: landing has neither workload nor source.
        ("/panels/0/queries/2/part", json!("landing"), "/panels/0/queries/2/part", "the part landing reads no rows by itself"),
        ("/variables/1/query/part", json!("curated"), "/variables/1/query/part", "the part curated reads no rows by itself"),
        ("/panels/1/options/figure/value/field", json!("count"), "/panels/1/options/figure/value/field", "an app-series answer is one value a series"),
        ("/panels/10/queries/0/fn", json!("rate"), "/panels/10/queries/0/fn", "a heatmap reads fn=bucket_rate"),
        // Drawer panels must be reachable, and a drawing belongs to its board.
        ("/panels/9/drawer", json!(true), "/panels/9/drawer", "panel places is in the drawer and nothing opens it: name it in a part's, a table's or a logs panel's opens"),
        ("/panels/0/drawer", json!(true), "/panels/0/drawer", "a living drawing is the board's own"),
        ("/panels/8/drawer", json!("yes"), "/panels/8/drawer", "boolean"),
        ("/schema", json!("infrensic.dashboard/9"), "/schema", "this server reads infrensic.dashboard/1"),
        // A panel reads only the query kinds listed in its type’s x-reads.
        ("/panels/3/queries/0", json!({ "id": "by-route", "kind": "trace", "trace_id": "$trace" }), "/panels/3/queries/0/kind", "a bars panel reads app-series or log-stats queries, not trace"),
        ("/panels/6/queries/0", json!({ "id": "slow", "kind": "host-metrics", "host": "0123456789abcdef0123456789abcdef" }), "/panels/6/queries/0/kind", "a table panel reads traces, log-stats, app-series, app-logs, sources, label-values or log-values queries, not host-metrics"),
    ]
}

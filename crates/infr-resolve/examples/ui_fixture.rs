//! Two hosts' records and samples, and one collector's telemetry, with known facts, for the
//! page's tests in a real browser.
//!
//! alpha: front.service connects to web.service at 15 s, and the k3s node agent connects to
//! web.service at 16 s. batch.service connects at 17 s to a socket web.service and
//! worker.service hold together. cache.service starts at 120 s. Scans every 10 s to 290 s, each
//! begun 0.123456789 s after the second, so the newest time has a fraction no float holds. Its
//! agent reads metrics every 15 s: web.service uses half a CPU and 200 MiB of a 256 MiB limit;
//! its CPU limit is 2 cores until 150 s and 1 core from then; it has one OOM kill between 135 s
//! and 150 s, and two between 210 s and 225 s. front.service is read once, at the end, and
//! nothing accounts cache.service's cgroup. alpha has a disk, an interface and a mount.
//! beta: db.service runs; its agent scans to 60 s and then falls silent. It reads no metrics.
//!
//! The telemetry: one collector, `fixture-collector`, whose scope is alpha. orchard-api's
//! metrics, logs and traces from 30 s to 270 s, tied to web.service by the address of its
//! socket 7001; orchard-frontend's access lines, tied to front.service by its socket 7003;
//! and the collector's own metrics and a log line, which nothing ties. What it holds, and the
//! answers it gives, are in telemetry.json.
//!
//! Written: alpha.jsonl, alpha-samples.jsonl, beta.jsonl, beta-samples.jsonl (empty),
//! otlp/fixture-000001.cap (a capture, for `infr-server load --otlp`), telemetry.json.
//!
//! usage: cargo run -p infr-resolve --example ui_fixture -- OUT_DIR

use std::collections::BTreeMap;

use infr_model::v2::{Body, CapState, Record, Samples, Scope, ScopeResult, Subject, Tick, V2};
use infr_resolve::testkit::{Host, T0};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span::SpanKind, status::StatusCode};
use prost::Message;
use serde_json::{Value, json};

fn write(path: &std::path::Path, records: &[Record]) {
    let text: String = records.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    std::fs::write(path, text).unwrap();
}

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("an output directory"));
    std::fs::create_dir_all(&out).unwrap();

    let mut alpha = Host::new(1);
    alpha.producer_info("alpha", "0.5.0");
    alpha.coverage(&[("containers:docker", CapState::Ok), ("metrics", CapState::Ok)]);
    let (front, web, k3s) = (alpha.pkey(100, 1), alpha.pkey(200, 1), alpha.pkey(50, 1));
    let (batch, worker) = (alpha.pkey(260, 1), alpha.pkey(250, 1));
    for i in 0..30 {
        let t = i as f64 * 10.0 + 0.123456789;
        if i == 4 {
            // front.service's second connection to web.service, closed long before the end.
            alpha.at(CLOSED.1).closed(4, "10.77.0.31:40004", "10.77.0.31:7001");
        }
        alpha.at(t).scan();
        if i == 0 {
            alpha.see(alpha.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
            alpha.see(alpha.process(200, 1, "/usr/bin/web", "/system.slice/web.service"));
            alpha.see(alpha.process(50, 1, "/usr/local/bin/k3s", "/system.slice/k3s.service"));
            alpha.see(alpha.process(260, 1, "/usr/bin/batch", "/system.slice/batch.service"));
            alpha.see(alpha.process(250, 1, "/usr/bin/worker", "/system.slice/worker.service"));
            alpha.see(alpha.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], std::slice::from_ref(&web)));
            alpha.see(alpha.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], &[web.clone(), worker.clone()]));
            alpha.see(alpha.listener(13, "0.0.0.0:7003", &["10.77.0.31:7003"], std::slice::from_ref(&front)));
        }
        if i == 12 {
            alpha.see(alpha.process(300, 120, "/usr/bin/cache", "/system.slice/cache.service"));
        }
        if i == 1 {
            alpha.at(15.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7001");
            alpha.at(16.0).opened(2, Some(k3s.clone()), "10.77.0.31:40002", "10.77.0.31:7001");
            alpha.at(17.0).opened(3, Some(batch.clone()), "10.77.0.31:40003", "10.77.0.31:7002");
            alpha.at(CLOSED.0).opened(4, Some(front.clone()), "10.77.0.31:40004", "10.77.0.31:7001");
        }
        alpha.at(t + 5.0).heartbeat();
    }
    alpha.at(290.123456789).scan();
    write(&out.join("alpha.jsonl"), &alpha.records());

    // alpha's samples stream: a tick every 15 s, at the same fraction past the second as its scans.
    let mut samples = Vec::new();
    let mut seq = 0;
    for i in 0..20u64 {
        let t = i as f64 * 15.0 + 0.123456789;
        let mut line = |body: Body| {
            samples.push(Record { v: V2, producer: alpha.producer, epoch: alpha.epoch, seq, boot_id: alpha.boot_id.clone(), boot_ns: (t * 1e9) as u64, wall_ns: alpha.wall(t), body });
            seq += 1;
        };
        let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
        let (limit, kills) = (if i < QUOTA_TICK { 2.0 } else { 1.0 }, OOM.iter().filter(|(tick, _)| i >= *tick).map(|(_, n)| *n).sum::<u64>() as f64);
        line(Body::Samples(Samples { subject: Subject::Cgroup { path: "/system.slice/web.service".into(), inode: 11 }, values: values(&[("cpu_seconds", 0.5 * t), ("cpu_limit_cores", limit), ("memory_working_set_bytes", 200.0 * MIB), ("memory_limit_bytes", 256.0 * MIB), ("oom_kills", kills)]) }));
        if i == 19 {
            line(Body::Samples(Samples { subject: Subject::Cgroup { path: "/system.slice/front.service".into(), inode: 12 }, values: values(&[("cpu_seconds", 3.0), ("memory_working_set_bytes", 50.0 * MIB)]) }));
        }
        for (subject, pairs) in devices(t) {
            line(Body::Samples(Samples { subject, values: values(&pairs) }));
        }
        line(Body::Samples(Samples { subject: Subject::Host, values: values(&[("cpu_user_seconds", HOST_CPU.0 * t), ("cpu_system_seconds", HOST_CPU.1 * t), ("cpu_idle_seconds", HOST_CPU.2 * t), ("cpus", HOST.0), ("load1", HOST.1), ("memory_total_bytes", HOST.2), ("memory_available_bytes", HOST.3), ("pressure_cpu_some_seconds", HOST_CPU.3 * t)]) }));
        let failed = ScopeResult { scope: Scope::Metrics { what: "cgroups".into() }, complete: false, reason: Some("/system.slice/cache.service: nothing accounts it".into()) };
        line(Body::Tick(Tick { id: i + 1, interval_s: 15, late_s: 0.0, scopes: vec![failed] }));
    }
    write(&out.join("alpha-samples.jsonl"), &samples);

    let mut beta = Host::new(2);
    beta.producer_info("beta", "0.5.0");
    beta.coverage(&[("metrics", CapState::Absent)]);
    for i in 0..7 {
        beta.at(i as f64 * 10.0).scan();
        if i == 0 {
            beta.see(beta.process(400, 1, "/usr/lib/postgresql/bin/postgres", "/system.slice/db.service"));
        }
    }
    beta.at(60.0).scan();
    write(&out.join("beta.jsonl"), &beta.records());
    write(&out.join("beta-samples.jsonl"), &[]);

    telemetry(&out, &alpha);
}

/// alpha's disk, interface and mount: bytes read and written each second, received and sent
/// each second, and the root filesystem's size and what is free of it.
const DISK: (&str, f64, f64) = ("vda", 4096.0, 16384.0);
const INTERFACE: (&str, u64, f64, f64) = ("eth0", 2, 125_000.0, 50_000.0);
const MOUNT: (&str, &str, f64, f64, f64) = ("/", "vda1", 20.0 * 1024.0 * 1024.0 * 1024.0, 12.0 * 1024.0 * 1024.0 * 1024.0, 1_000_000.0);

fn devices(t: f64) -> Vec<(Subject, Vec<(&'static str, f64)>)> {
    vec![
        (Subject::Disk { device: DISK.0.into() }, vec![("read_bytes", DISK.1 * t), ("write_bytes", DISK.2 * t), ("io_seconds", 0.01 * t)]),
        (Subject::Interface { name: INTERFACE.0.into(), index: INTERFACE.1 }, vec![("rx_bytes", INTERFACE.2 * t), ("tx_bytes", INTERFACE.3 * t), ("rx_errors", 0.0), ("tx_errors", 0.0), ("rx_dropped", 0.0), ("tx_dropped", 0.0)]),
        (Subject::Mount { path: MOUNT.0.into(), device: MOUNT.1.into() }, vec![("size_bytes", MOUNT.2), ("available_bytes", MOUNT.3), ("inodes_free", MOUNT.4)]),
    ]
}

/// web.service's CPU limit changes at this tick of alpha's samples, and its OOM kills: how many
/// are counted from each tick on.
const QUOTA_TICK: u64 = 10;
const OOM: [(u64, u64); 2] = [(10, 1), (15, 2)];
const MIB: f64 = 1024.0 * 1024.0;
/// front.service's second connection to web.service: opened and closed at these seconds.
const CLOSED: (f64, f64) = (18.0, 40.0);
/// alpha's own readings in every tick: CPUs, load, memory in all and free, and each mode's CPU seconds a second.
const HOST: (f64, f64, f64, f64) = (2.0, 0.8, 4096.0 * 1024.0 * 1024.0, 3072.0 * 1024.0 * 1024.0);
const HOST_CPU: (f64, f64, f64, f64) = (0.6, 0.2, 1.2, 0.05);

// ---- The telemetry. ----

const SENDER: &str = "fixture-collector";
/// The first and the last metric point, in seconds after T0, and the seconds between points.
const FIRST_S: u64 = 30;
const LAST_S: u64 = 270;
const EVERY_S: u64 = 15;
/// orchard-api's requests in each 15 s: route, status, how many.
const REQUESTS: [(&str, &str, u64); 5] = [("/api/items", "200", 6), ("/api/items", "500", 1), ("/api/search", "200", 3), ("/api/search", "404", 2), ("/healthz", "200", 3)];
/// Their durations in each 15 s, by route: how many in each bucket up to BOUNDS and past the
/// last, and their sum in seconds.
const BOUNDS: [f64; 5] = [0.05, 0.1, 0.25, 0.5, 1.0];
const DURATIONS: [(&str, [u64; 6], f64); 3] = [("/api/items", [2, 3, 1, 0, 1, 0], 1.3), ("/api/search", [0, 1, 2, 1, 1, 0], 1.69), ("/healthz", [3, 0, 0, 0, 0, 0], 0.006)];
/// The response cache's requests in each 15 s: cache, result, how many.
const CACHE: [(&str, &str, u64); 5] = [("items", "hit", 8), ("items", "miss", 2), ("search", "hit", 1), ("search", "miss", 3), ("search", "expired", 1)];
/// Requests in flight: this many before 150 s, and the other from then.
const IN_FLIGHT: (i64, i64, u64) = (2, 3, 150);
/// The snapshot is ready from 60 s; the database always.
const SNAPSHOT_READY_S: u64 = 60;
const COLLECTOR_RSS: f64 = 120.0 * 1024.0 * 1024.0;
const COLLECTOR_SENT_PER_STEP: u64 = 30;
/// The collector's other counters, a step: metric points sent, and log records and metric points accepted.
const COLLECTOR_POINTS_PER_STEP: u64 = 60;
/// Log records the collector failed to send: this many a step from this second on.
const FAILED_PER_STEP: (u64, u64) = (3, 120);
/// The targets the collector scrapes: their name, resident memory, and when one went down.
const TARGETS: [(&str, f64, Option<u64>); 2] = [("backend", 300.0 * MIB, Some(210)), ("victoria-metrics", 150.0 * MIB, None)];
/// The user agent of each of orchard-api's completed requests.
const AGENTS: [(&str, &str); 9] = [
    ("req-01", "Mozilla/5.0 (Macintosh)"),
    ("req-02", "Mozilla/5.0 (Macintosh)"),
    ("req-03", "curl/8.5.0"),
    ("req-04", "Mozilla/5.0 (Windows)"),
    ("req-05", "curl/8.5.0"),
    ("req-06", "Mozilla/5.0 (Macintosh)"),
    ("req-07", "kube-probe/1.31"),
    ("req-08", "Go-http-client/1.1"),
    ("req-09", "Mozilla/5.0 (Windows)"),
];

fn agent(request: &str) -> Option<&'static str> {
    AGENTS.iter().find(|(r, _)| *r == request).map(|(_, a)| *a)
}

/// The failed log records counted by second `t`: none before the failures began.
fn failed_by(t: f64) -> u64 {
    let since = (t as u64).saturating_sub(FAILED_PER_STEP.1);
    if (t as u64) < FAILED_PER_STEP.1 { 0 } else { FAILED_PER_STEP.0 * (since / EVERY_S) }
}

/// Health routes excluded from request counts.
fn is_health(route: &str) -> bool {
    route == "/healthz" || route == "/readyz"
}

fn ns(secs: f64) -> u64 {
    T0 + (secs * 1e9).round() as u64
}

fn kv(key: &str, value: Any) -> KeyValue {
    KeyValue { key: key.into(), value: Some(AnyValue { value: Some(value) }), ..Default::default() }
}

fn text(key: &str, value: &str) -> KeyValue {
    kv(key, Any::StringValue(value.into()))
}

fn frontend_resource() -> Resource {
    // front.service's own socket 7003.
    Resource { attributes: vec![text("service.name", "orchard-frontend"), text("service.instance.id", "10.77.0.31:7003")], ..Default::default() }
}

/// orchard-frontend's access lines: when, its request ID, route, status, the seconds it took,
/// the client, and how severe. f-04 is a health check and f-05 a client on a private address.
type Access = (f64, &'static str, &'static str, i64, f64, &'static str, (&'static str, i32));
const FRONTEND: [Access; 6] = [
    (45.0, "f-01", "/", 200, 0.120, "203.0.113.10", INFO),
    (85.0, "f-02", "/search", 200, 0.340, "198.51.100.7", INFO),
    (125.0, "f-03", "/", 304, 0.015, "203.0.113.11", INFO),
    (165.0, "f-04", "/healthz", 200, 0.001, "10.42.0.1", INFO),
    (205.0, "f-05", "/items/7", 200, 0.900, "10.42.0.9", INFO),
    (245.0, "f-06", "/", 502, 2.500, "192.0.2.50", ERROR),
];
const FRONTEND_EVENT: &str = "frontend_access";

fn api_resource() -> Resource {
    // A scrape's instance: the address alpha's socket 7001 has, which web.service holds.
    Resource { attributes: vec![text("service.name", "orchard-api"), text("service.instance.id", "10.77.0.31:7001")], ..Default::default() }
}

fn collector_resource() -> Resource {
    Resource { attributes: vec![text("service.name", "otelcol-contrib"), text("service.version", "0.120.0")], ..Default::default() }
}

fn scope(name: &str) -> Option<InstrumentationScope> {
    Some(InstrumentationScope { name: name.into(), version: "1.0".into(), ..Default::default() })
}

/// Every metric point's step: `j` steps of 15 s after the first.
fn steps() -> impl Iterator<Item = (u64, f64)> {
    (0..=(LAST_S - FIRST_S) / EVERY_S).map(|j| (j, (FIRST_S + j * EVERY_S) as f64))
}

fn number(attributes: Vec<KeyValue>, t: f64, value: number_data_point::Value) -> NumberDataPoint {
    NumberDataPoint { attributes, start_time_unix_nano: ns(0.0), time_unix_nano: ns(t), value: Some(value), ..Default::default() }
}

fn counter(name: &str, points: Vec<NumberDataPoint>) -> Metric {
    Metric { name: name.into(), data: Some(Data::Sum(Sum { data_points: points, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() }
}

fn gauge(name: &str, points: Vec<NumberDataPoint>) -> Metric {
    Metric { name: name.into(), data: Some(Data::Gauge(Gauge { data_points: points })), ..Default::default() }
}

fn metrics() -> ExportMetricsServiceRequest {
    let service = || text("service", "orchard-api");
    let requests = REQUESTS.iter().flat_map(|(route, status, n)| steps().map(move |(j, t)| number(vec![service(), text("route", route), text("status_code", status)], t, number_data_point::Value::AsDouble((n * j) as f64)))).collect();
    let durations = DURATIONS
        .iter()
        .flat_map(|(route, counts, sum)| {
            steps().map(move |(j, t)| HistogramDataPoint {
                attributes: vec![service(), text("route", route)],
                start_time_unix_nano: ns(0.0),
                time_unix_nano: ns(t),
                count: counts.iter().sum::<u64>() * j,
                sum: Some(sum * j as f64),
                bucket_counts: counts.iter().map(|c| c * j).collect(),
                explicit_bounds: BOUNDS.to_vec(),
                ..Default::default()
            })
        })
        .collect();
    let cache = CACHE.iter().flat_map(|(cache, result, n)| steps().map(move |(j, t)| number(vec![service(), text("cache", cache), text("result", result)], t, number_data_point::Value::AsDouble((n * j) as f64)))).collect();
    let in_flight = steps().map(|(_, t)| number(vec![service()], t, number_data_point::Value::AsInt(if (t as u64) < IN_FLIGHT.2 { IN_FLIGHT.0 } else { IN_FLIGHT.1 }))).collect();
    let database = steps().map(|(_, t)| number(vec![service()], t, number_data_point::Value::AsInt(1))).collect();
    let snapshot = steps().map(|(_, t)| number(vec![service()], t, number_data_point::Value::AsInt(i64::from(t as u64 >= SNAPSHOT_READY_S)))).collect();
    let api = vec![
        counter("orchard_http_server_requests_total", requests),
        Metric { name: "orchard_http_server_request_duration_seconds".into(), unit: "s".into(), data: Some(Data::Histogram(Histogram { data_points: durations, aggregation_temporality: 2 })), ..Default::default() },
        counter("orchard_response_cache_requests_total", cache),
        gauge("orchard_http_server_in_flight_requests", in_flight),
        gauge("orchard_database_ready", database),
        gauge("orchard_active_snapshot_ready", snapshot),
    ];
    let collector = vec![
        gauge("otelcol_process_memory_rss", steps().map(|(_, t)| number(vec![], t, number_data_point::Value::AsDouble(COLLECTOR_RSS))).collect()),
        counter("otelcol_exporter_sent_log_records_total", steps().map(|(j, t)| number(vec![text("exporter", "otlphttp")], t, number_data_point::Value::AsDouble((COLLECTOR_SENT_PER_STEP * j) as f64))).collect()),
        counter("otelcol_exporter_sent_metric_points_total", steps().map(|(j, t)| number(vec![text("exporter", "otlphttp")], t, number_data_point::Value::AsDouble((COLLECTOR_POINTS_PER_STEP * j) as f64))).collect()),
        counter("otelcol_receiver_accepted_log_records_total", steps().map(|(j, t)| number(vec![text("receiver", "otlp")], t, number_data_point::Value::AsDouble((COLLECTOR_SENT_PER_STEP * j) as f64))).collect()),
        counter("otelcol_receiver_accepted_metric_points_total", steps().map(|(j, t)| number(vec![text("receiver", "otlp")], t, number_data_point::Value::AsDouble((COLLECTOR_POINTS_PER_STEP * j) as f64))).collect()),
        counter("otelcol_exporter_send_failed_log_records_total", steps().map(|(_, t)| number(vec![text("exporter", "otlphttp")], t, number_data_point::Value::AsDouble(failed_by(t) as f64))).collect()),
    ];
    // The targets the collector scrapes, each a resource named as Prometheus' job names it.
    let targets = TARGETS.iter().map(|(name, rss, down)| {
        let up = steps().map(|(_, t)| number(vec![], t, number_data_point::Value::AsInt(i64::from(down.is_none_or(|d| (t as u64) < d))))).collect();
        let memory = steps().map(|(_, t)| number(vec![], t, number_data_point::Value::AsDouble(*rss))).collect();
        ResourceMetrics { resource: Some(Resource { attributes: vec![text("service.name", name)], ..Default::default() }), scope_metrics: vec![ScopeMetrics { scope: scope("prometheus"), metrics: vec![gauge("up", up), gauge("process_resident_memory_bytes", memory)], ..Default::default() }], ..Default::default() }
    });
    ExportMetricsServiceRequest {
        resource_metrics: vec![
            ResourceMetrics { resource: Some(api_resource()), scope_metrics: vec![ScopeMetrics { scope: scope("orchard"), metrics: api, ..Default::default() }], ..Default::default() },
            ResourceMetrics { resource: Some(collector_resource()), scope_metrics: vec![ScopeMetrics { scope: scope("otelcol"), metrics: collector, ..Default::default() }], ..Default::default() },
        ]
        .into_iter()
        .chain(targets)
        .collect(),
    }
}

/// A trace: its ID, and its spans' IDs.
struct TraceIds {
    trace: [u8; 16],
    root: [u8; 8],
    child: [u8; 8],
}

const TRACE_A: TraceIds = TraceIds { trace: [0x0a; 16], root: [0xa1; 8], child: [0xa2; 8] };
const TRACE_B: TraceIds = TraceIds { trace: [0x0b; 16], root: [0xb1; 8], child: [0xb2; 8] };
/// A trace whose root was never received: its one span's parent is not among its spans.
const TRACE_C: TraceIds = TraceIds { trace: [0x0c; 16], root: [0xc0; 8], child: [0xc1; 8] };

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One of orchard-api's log lines.
struct Line {
    t: f64,
    request: &'static str,
    event: &'static str,
    severity: (&'static str, i32),
    body: &'static str,
    route: &'static str,
    /// For a request completed: its status, its duration in milliseconds, and its client.
    done: Option<(i64, f64, &'static str)>,
    /// The client's country, city, latitude and longitude, where they are known.
    geo: Option<(&'static str, &'static str, f64, f64)>,
    trace: Option<&'static TraceIds>,
}

const INFO: (&str, i32) = ("INFO", 9);
const WARN: (&str, i32) = ("WARN", 13);
const ERROR: (&str, i32) = ("ERROR", 17);
const LISBON: Option<(&str, &str, f64, f64)> = Some(("PT", "Lisbon", 38.72, -9.14));
const SAO_PAULO: Option<(&str, &str, f64, f64)> = Some(("BR", "São Paulo", -23.55, -46.63));
const NEW_YORK: Option<(&str, &str, f64, f64)> = Some(("US", "New York", 40.71, -74.01));
const DONE: &str = "http_request_completed";

/// req-01 and req-04 each have more than one line, and req-04's completion and req-05's are at
/// the same nanosecond. req-07 is a health check, and req-08 a client on a private address.
const LINES: [Line; 12] = [
    Line { t: 39.97, request: "req-01", event: "http_request_started", severity: INFO, body: "request started", route: "/api/items", done: None, geo: None, trace: Some(&TRACE_A) },
    Line { t: 40.0, request: "req-01", event: DONE, severity: INFO, body: "request completed", route: "/api/items", done: Some((200, 30.0, "203.0.113.10")), geo: LISBON, trace: Some(&TRACE_A) },
    Line { t: 60.0, request: "req-02", event: DONE, severity: INFO, body: "request completed", route: "/api/items", done: Some((200, 80.0, "203.0.113.11")), geo: LISBON, trace: None },
    Line { t: 80.0, request: "req-03", event: DONE, severity: INFO, body: "request completed", route: "/api/search", done: Some((200, 150.0, "198.51.100.7")), geo: SAO_PAULO, trace: None },
    Line { t: 99.7, request: "req-04", event: "http_request_started", severity: INFO, body: "request started", route: "/api/items", done: None, geo: None, trace: Some(&TRACE_B) },
    Line { t: 99.9, request: "req-04", event: "database_error", severity: ERROR, body: "database timeout", route: "/api/items", done: None, geo: None, trace: Some(&TRACE_B) },
    Line { t: 100.0, request: "req-04", event: DONE, severity: WARN, body: "request completed", route: "/api/items", done: Some((500, 300.0, "203.0.113.10")), geo: LISBON, trace: Some(&TRACE_B) },
    Line { t: 100.0, request: "req-05", event: DONE, severity: INFO, body: "request completed", route: "/api/search", done: Some((404, 20.0, "198.51.100.8")), geo: SAO_PAULO, trace: None },
    Line { t: 140.0, request: "req-06", event: DONE, severity: INFO, body: "request completed", route: "/api/search", done: Some((200, 450.0, "192.0.2.50")), geo: NEW_YORK, trace: None },
    Line { t: 160.0, request: "req-07", event: DONE, severity: INFO, body: "request completed", route: "/healthz", done: Some((200, 2.0, "10.42.0.1")), geo: None, trace: None },
    Line { t: 180.0, request: "req-08", event: DONE, severity: INFO, body: "request completed", route: "/api/items", done: Some((200, 60.0, "10.42.0.9")), geo: None, trace: None },
    Line { t: 200.0, request: "req-09", event: DONE, severity: INFO, body: "request completed", route: "/api/items", done: Some((200, 900.0, "203.0.113.12")), geo: LISBON, trace: Some(&TRACE_C) },
];
/// The collector's own line, which nothing ties.
const COLLECTOR_LINE: (f64, &str) = (120.0, "Exporting failed. Will retry the request after interval.");

fn private(ip: &str) -> bool {
    ip.starts_with("10.") || ip.starts_with("127.")
}

fn logs() -> ExportLogsServiceRequest {
    let records = LINES
        .iter()
        .map(|l| {
            let mut attributes = vec![text("event_name", l.event), text("request_id", l.request), text("route", l.route), text("method", "GET")];
            if let Some((status, duration, client)) = l.done {
                attributes.extend([kv("status_code", Any::IntValue(status)), kv("duration_ms", Any::DoubleValue(duration)), text("client_ip", client)]);
                if let Some(a) = agent(l.request) {
                    attributes.push(text("user_agent", a));
                }
            }
            if let Some((country, city, lat, lon)) = l.geo {
                attributes.extend([text("geo.country.iso_code", country), text("geo.city_name", city), kv("geo.location.lat", Any::DoubleValue(lat)), kv("geo.location.lon", Any::DoubleValue(lon))]);
            }
            if l.event == "database_error" {
                attributes.push(text("error", "timeout after 200 ms"));
            }
            LogRecord {
                time_unix_nano: ns(l.t),
                observed_time_unix_nano: ns(l.t),
                severity_text: l.severity.0.into(),
                severity_number: l.severity.1,
                body: Some(AnyValue { value: Some(Any::StringValue(l.body.into())) }),
                attributes,
                trace_id: l.trace.map(|t| t.trace.to_vec()).unwrap_or_default(),
                // A rootless trace's line is of the one span it has.
                span_id: l.trace.map(|t| if t.trace == TRACE_C.trace { t.child.to_vec() } else { t.root.to_vec() }).unwrap_or_default(),
                ..Default::default()
            }
        })
        .collect();
    let frontend = FRONTEND
        .iter()
        .map(|(t, request, route, status, seconds, client, severity)| LogRecord {
            time_unix_nano: ns(*t),
            observed_time_unix_nano: ns(*t),
            severity_text: severity.0.into(),
            severity_number: severity.1,
            body: Some(AnyValue { value: Some(Any::StringValue(format!("GET {route} {status}"))) }),
            attributes: vec![text("event_name", FRONTEND_EVENT), text("request_id", request), text("route", route), text("method", "GET"), kv("status_code", Any::IntValue(*status)), kv("request_time", Any::DoubleValue(*seconds)), text("client_ip", client)],
            ..Default::default()
        })
        .collect();
    let collector = LogRecord { time_unix_nano: ns(COLLECTOR_LINE.0), observed_time_unix_nano: ns(COLLECTOR_LINE.0), severity_text: "WARN".into(), severity_number: 13, body: Some(AnyValue { value: Some(Any::StringValue(COLLECTOR_LINE.1.into())) }), ..Default::default() };
    ExportLogsServiceRequest {
        resource_logs: vec![
            ResourceLogs { resource: Some(api_resource()), scope_logs: vec![ScopeLogs { scope: scope("orchard"), log_records: records, ..Default::default() }], ..Default::default() },
            ResourceLogs { resource: Some(frontend_resource()), scope_logs: vec![ScopeLogs { scope: scope("nginx"), log_records: frontend, ..Default::default() }], ..Default::default() },
            ResourceLogs { resource: Some(collector_resource()), scope_logs: vec![ScopeLogs { scope: scope("otelcol"), log_records: vec![collector], ..Default::default() }], ..Default::default() },
        ],
    }
}

/// The quantile VictoriaLogs gives of a log field: of the values sorted, the one at floor(q * n).
fn log_quantile(q: f64, values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[((q * sorted.len() as f64).floor() as usize).min(sorted.len() - 1)]
}

/// One span: its trace, its own ID and its parent's, its name and kind, when, and its failure.
#[allow(clippy::too_many_arguments)]
fn span(trace: &TraceIds, id: [u8; 8], parent: Option<[u8; 8]>, name: &str, kind: SpanKind, from_s: f64, to_s: f64, failed: Option<&str>, attributes: Vec<KeyValue>) -> Span {
    Span {
        trace_id: trace.trace.to_vec(),
        span_id: id.to_vec(),
        parent_span_id: parent.map(|p| p.to_vec()).unwrap_or_default(),
        name: name.into(),
        kind: kind as i32,
        start_time_unix_nano: ns(from_s),
        end_time_unix_nano: ns(to_s),
        attributes,
        status: failed.map(|why| Status { code: StatusCode::Error as i32, message: why.into() }),
        ..Default::default()
    }
}

fn traces() -> ExportTraceServiceRequest {
    let http = |status: i64| vec![text("http.route", "/api/items"), text("http.request.method", "GET"), kv("http.response.status_code", Any::IntValue(status))];
    let db = || vec![text("db.system", "postgresql")];
    let spans = vec![
        span(&TRACE_A, TRACE_A.root, None, "GET /api/items", SpanKind::Server, 39.97, 40.0, None, http(200)),
        span(&TRACE_A, TRACE_A.child, Some(TRACE_A.root), "SELECT items", SpanKind::Client, 39.975, 39.99, None, db()),
        span(&TRACE_B, TRACE_B.root, None, "GET /api/items", SpanKind::Server, 99.7, 100.0, Some("database timeout"), http(500)),
        span(&TRACE_B, TRACE_B.child, Some(TRACE_B.root), "SELECT items", SpanKind::Client, 99.71, 99.91, Some("timeout after 200 ms"), db()),
        span(&TRACE_C, TRACE_C.child, Some(TRACE_C.root), "render items", SpanKind::Internal, 199.1, 200.0, None, vec![]),
    ];
    ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: Some(api_resource()), scope_spans: vec![ScopeSpans { scope: scope("orchard"), spans, ..Default::default() }], ..Default::default() }] }
}

/// One frame of a capture, as `infr-server otlp-capture` writes it: the header's length, the
/// header, the body's length, the body, and an XXH3 of header and body.
fn frame(path: &str, received_ns: u64, body: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(&json!({ "v": 1, "path": path, "encoding": "", "sender": SENDER, "tenant": "default", "received_ns": received_ns })).unwrap();
    let mut sum = xxhash_rust::xxh3::Xxh3::new();
    sum.update(&header);
    sum.update(body);
    let mut out = Vec::new();
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(&sum.digest().to_le_bytes());
    out
}

/// The `q` quantile of a histogram's buckets, as `histogram_quantile` interpolates within the
/// bucket it falls in.
fn quantile(q: f64, counts: &[u64]) -> f64 {
    let rank = q * counts.iter().sum::<u64>() as f64;
    let mut below = 0u64;
    for (i, n) in counts.iter().enumerate() {
        if (below + n) as f64 >= rank && *n > 0 {
            if i >= BOUNDS.len() {
                return BOUNDS[BOUNDS.len() - 1];
            }
            let lower = if i == 0 { 0.0 } else { BOUNDS[i - 1] };
            return lower + (BOUNDS[i] - lower) * (rank - below as f64) / *n as f64;
        }
        below += n;
    }
    BOUNDS[BOUNDS.len() - 1]
}

fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

fn telemetry(out: &std::path::Path, alpha: &Host) {
    let capture = out.join("otlp");
    std::fs::create_dir_all(&capture).unwrap();
    // Received just after the last of it, by the fixture's clock.
    let received = ns(290.0);
    let mut segment = Vec::new();
    segment.extend(frame("/v1/metrics", received, &metrics().encode_to_vec()));
    segment.extend(frame("/v1/logs", received, &logs().encode_to_vec()));
    segment.extend(frame("/v1/traces", received, &traces().encode_to_vec()));
    std::fs::write(capture.join("fixture-000001.cap"), segment).unwrap();
    std::fs::write(out.join("telemetry.json"), serde_json::to_string_pretty(&truth(alpha)).unwrap() + "\n").unwrap();
}

/// What the telemetry holds, and the expected query results, worked out here from
/// the same constants that made it. Times are seconds after T0; nanoseconds since 1970, which no
/// float holds, are text.
fn truth(alpha: &Host) -> Value {
    let steps = (LAST_S - FIRST_S) / EVERY_S;
    let per_s = |n: u64| round(n as f64 / EVERY_S as f64);
    let api = || REQUESTS.iter().filter(|(route, _, _)| !is_health(route));
    let api_per_step: u64 = api().map(|(_, _, n)| n).sum();
    let mut by_status: BTreeMap<&str, u64> = BTreeMap::new();
    let mut by_route: BTreeMap<&str, u64> = BTreeMap::new();
    for (route, status, n) in api() {
        *by_status.entry(status).or_default() += n;
        *by_route.entry(route).or_default() += n;
    }
    let errors: u64 = api().filter(|(_, s, _)| s.starts_with('5')).map(|(_, _, n)| n).sum();
    let mut top: Vec<(&str, u64)> = by_route.into_iter().collect();
    top.sort_by_key(|(route, n)| (std::cmp::Reverse(*n), *route));
    let mut buckets = [0u64; 6];
    for (_, counts, _) in DURATIONS.iter().filter(|(route, _, _)| !is_health(route)) {
        for (b, c) in buckets.iter_mut().zip(counts) {
            *b += c;
        }
    }
    let cache_of = |cache: &str, results: &[&str]| CACHE.iter().filter(|(c, r, _)| c == &cache && results.contains(r)).map(|(_, _, n)| n).sum::<u64>();
    let cache_hits: Vec<Value> = ["items", "search"].iter().map(|c| json!({ "cache": c, "hit_share": round(cache_of(c, &["hit"]) as f64 / cache_of(c, &["hit", "miss", "expired"]) as f64) })).collect();
    let hits: u64 = CACHE.iter().filter(|(_, r, _)| *r == "hit").map(|(_, _, n)| n).sum();
    let mut by_result: BTreeMap<&str, u64> = BTreeMap::new();
    for (_, result, n) in CACHE {
        *by_result.entry(result).or_default() += n;
    }

    let lines: Vec<Value> = LINES
        .iter()
        .map(|l| {
            json!({
                "t_s": l.t, "time_ns": ns(l.t).to_string(), "request_id": l.request, "event_name": l.event, "severity": l.severity.0, "body": l.body, "route": l.route,
                "status_code": l.done.map(|d| d.0), "duration_ms": l.done.map(|d| d.1), "client_ip": l.done.map(|d| d.2), "country": l.geo.map(|g| g.0),
                "trace_id": l.trace.map(|t| hex(&t.trace)),
            })
        })
        .collect();
    // Request counts include completions outside the health routes.
    let completed = || LINES.iter().filter(|l| l.event == DONE && !is_health(l.route));
    let mut groups: BTreeMap<(&str, i64), (u64, f64)> = BTreeMap::new();
    for l in completed() {
        let (status, duration, _) = l.done.unwrap();
        let g = groups.entry((l.route, status)).or_default();
        g.0 += 1;
        g.1 += duration;
    }
    let by_route_status: Vec<Value> = groups.iter().map(|((route, status), (n, total))| json!({ "route": route, "status_code": status, "count": n, "mean_duration_ms": round(total / *n as f64) })).collect();
    let mut slowest: Vec<&Line> = completed().filter(|l| !private(l.done.unwrap().2)).collect();
    slowest.sort_by(|a, b| b.done.unwrap().1.total_cmp(&a.done.unwrap().1));
    let errors_or_5xx: Vec<Value> = LINES
        .iter()
        .filter(|l| l.severity == ERROR || l.done.is_some_and(|d| d.0 >= 500))
        .map(|l| json!({ "request_id": l.request, "event_name": l.event, "t_s": l.t, "why": if l.severity == ERROR { "severity ERROR" } else { "status 5xx" } }))
        .collect();
    let mut countries: BTreeMap<&str, u64> = BTreeMap::new();
    for l in completed() {
        if let Some(g) = l.geo {
            *countries.entry(g.0).or_default() += 1;
        }
    }
    let clients: std::collections::BTreeSet<&str> = completed().map(|l| l.done.unwrap().2).collect();
    let mut by_client: BTreeMap<&str, u64> = BTreeMap::new();
    let mut by_agent: BTreeMap<&str, u64> = BTreeMap::new();
    let mut routes_by_country: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    let mut places: BTreeMap<(&str, &str, String, String), u64> = BTreeMap::new();
    for l in completed() {
        *by_client.entry(l.done.unwrap().2).or_default() += 1;
        if let Some(a) = agent(l.request) {
            *by_agent.entry(a).or_default() += 1;
        }
        if let Some((country, city, lat, lon)) = l.geo {
            *routes_by_country.entry((country, l.route)).or_default() += 1;
            *places.entry((country, city, lat.to_string(), lon.to_string())).or_default() += 1;
        }
    }
    let mut shared: BTreeMap<&str, u64> = BTreeMap::new();
    for l in &LINES {
        *shared.entry(l.request).or_default() += 1;
    }
    shared.retain(|_, n| *n > 1);
    let web = json!({ "authority": format!("host:{}", alpha.producer), "kind": "Unit", "namespace": "-", "name": "web.service" });
    let front = json!({ "authority": format!("host:{}", alpha.producer), "kind": "Unit", "namespace": "-", "name": "front.service" });
    // Request counts exclude health checks. The slowest-request query also excludes private clients.
    // The latency percentile includes every access line.
    let front_requests = || FRONTEND.iter().filter(|f| !is_health(f.2));
    let mut front_groups: BTreeMap<(&str, i64), (u64, f64)> = BTreeMap::new();
    for f in front_requests() {
        let g = front_groups.entry((f.2, f.3)).or_default();
        g.0 += 1;
        g.1 += f.4;
    }
    let mut front_slowest: Vec<&Access> = front_requests().filter(|f| !private(f.5)).collect();
    front_slowest.sort_by(|a, b| b.4.total_cmp(&a.4));
    let tick = |i: u64| i as f64 * 15.0 + 0.123456789;

    json!({
        "says": "Telemetry and expected query results for the page fixture",
        "t0_ns": T0.to_string(),
        "sender": { "name": SENDER, "scope": format!("host:{}", alpha.producer), "loaded_by": "infr-server load --otlp OUT_DIR/otlp --scope SCOPE" },
        "sources": [
            { "service": "orchard-api", "resource": { "service.name": "orchard-api", "service.instance.id": "10.77.0.31:7001" }, "signals": ["logs", "metrics", "traces"], "tied": { "workload": web, "rule": "scrape-address" } },
            { "service": "otelcol-contrib", "resource": { "service.name": "otelcol-contrib", "service.version": "0.120.0" }, "signals": ["logs", "metrics"], "tied": null, "untied_why": "the attributes name no container, pod or address" },
        ],
        "metrics": {
            "first_s": FIRST_S, "last_s": LAST_S, "every_s": EVERY_S, "points_per_series": steps + 1,
            "filter": "label.service=orchard-api, and label.route not /healthz or /readyz",
            "requests": {
                "name": "orchard_http_server_requests_total",
                "series": REQUESTS.iter().map(|(route, status, n)| json!({ "route": route, "status_code": status, "per_step": n, "rate_per_s": per_s(*n), "increase": n * steps })).collect::<Vec<_>>(),
                "rate_per_s": per_s(api_per_step),
                "rate_by_status_per_s": by_status.iter().map(|(s, n)| (s.to_string(), json!(per_s(*n)))).collect::<serde_json::Map<_, _>>(),
                "error_share_5xx": round(errors as f64 / api_per_step as f64),
                "health_rate_per_s": per_s(REQUESTS.iter().filter(|(r, _, _)| is_health(r)).map(|(_, _, n)| n).sum()),
                "increase": api_per_step * steps,
                "top_routes_per_s": top.iter().map(|(route, n)| json!({ "route": route, "rate_per_s": per_s(*n) })).collect::<Vec<_>>(),
            },
            "latency": {
                "name": "orchard_http_server_request_duration_seconds",
                "bounds_s": BOUNDS,
                "buckets_per_step": DURATIONS.iter().map(|(route, counts, sum)| json!({ "route": route, "counts": counts, "sum_s": sum })).collect::<Vec<_>>(),
                "p50_s": round(quantile(0.5, &buckets)), "p95_s": round(quantile(0.95, &buckets)), "p99_s": round(quantile(0.99, &buckets)),
            },
            "in_flight": { "name": "orchard_http_server_in_flight_requests", "before": IN_FLIGHT.0, "from": IN_FLIGHT.1, "changes_at_s": IN_FLIGHT.2 },
            "readiness": { "orchard_database_ready": { "value": 1 }, "orchard_active_snapshot_ready": { "before": 0, "from": 1, "changes_at_s": SNAPSHOT_READY_S } },
            "cache": {
                "name": "orchard_response_cache_requests_total",
                "series": CACHE.iter().map(|(cache, result, n)| json!({ "cache": cache, "result": result, "per_step": n, "rate_per_s": per_s(*n) })).collect::<Vec<_>>(),
                "rate_by_result_per_s": by_result.iter().map(|(r, n)| (r.to_string(), json!(per_s(*n)))).collect::<serde_json::Map<_, _>>(),
                "hit_share": round(hits as f64 / CACHE.iter().map(|(_, _, n)| n).sum::<u64>() as f64),
                "hit_share_by_cache": cache_hits,
            },
            "collector": { "otelcol_process_memory_rss": COLLECTOR_RSS, "otelcol_exporter_sent_log_records_total": { "per_step": COLLECTOR_SENT_PER_STEP, "rate_per_s": per_s(COLLECTOR_SENT_PER_STEP) } },
            "platform": {
                "collector_rss_bytes": COLLECTOR_RSS,
                "targets": TARGETS.iter().map(|(name, rss, down)| json!({ "service": name, "resident_bytes": rss, "up_at_end": i64::from(down.is_none()), "down_from_s": down })).collect::<Vec<_>>(),
                "up_total_at_end": TARGETS.iter().filter(|t| t.2.is_none()).count(),
                "failed_log_records": { "name": "otelcol_exporter_send_failed_log_records_total", "rate_per_s_at_end": per_s(FAILED_PER_STEP.0), "increase": failed_by(LAST_S as f64) },
                "throughput_per_s": {
                    "otelcol_exporter_sent_log_records_total": per_s(COLLECTOR_SENT_PER_STEP),
                    "otelcol_exporter_sent_metric_points_total": per_s(COLLECTOR_POINTS_PER_STEP),
                    "otelcol_receiver_accepted_log_records_total": per_s(COLLECTOR_SENT_PER_STEP),
                    "otelcol_receiver_accepted_metric_points_total": per_s(COLLECTOR_POINTS_PER_STEP),
                },
                "operational_errors": LINES.iter().filter(|l| l.severity == ERROR || l.event == "database_error").map(|l| json!({ "service": "orchard-api", "request_id": l.request, "t_s": l.t })).chain(FRONTEND.iter().filter(|f| f.6 == ERROR).map(|f| json!({ "service": "orchard-frontend", "request_id": f.1, "t_s": f.0 }))).collect::<Vec<_>>(),
            },
        },
        "logs": {
            "filter": "service=orchard-api, attr.event_name=http_request_completed, attr.route not /healthz or /readyz",
            "lines": lines,
            "untied_line": { "t_s": COLLECTOR_LINE.0, "service": "otelcol-contrib", "severity": "WARN", "body": COLLECTOR_LINE.1 },
            "completed": completed().count(),
            "by_route_status": by_route_status,
            "slowest_public": slowest.iter().map(|l| json!({ "request_id": l.request, "duration_ms": l.done.unwrap().1 })).collect::<Vec<_>>(),
            "errors_or_5xx": errors_or_5xx,
            "countries": countries,
            "distinct_clients": clients.len(),
            "clients": by_client,
            "user_agents": by_agent,
            "routes_by_country": routes_by_country.iter().map(|((country, route), n)| json!({ "country": country, "route": route, "count": n })).collect::<Vec<_>>(),
            "places": places.iter().map(|((country, city, lat, lon), n)| json!({ "country": country, "city": city, "lat": lat, "lon": lon, "count": n })).collect::<Vec<_>>(),
            "equal_times": [{ "time_ns": ns(100.0).to_string(), "request_ids": ["req-04", "req-05"] }],
            "lines_by_request_id": shared,
        },
        "frontend": {
            "source": { "service": "orchard-frontend", "resource": { "service.name": "orchard-frontend", "service.instance.id": "10.77.0.31:7003" }, "signals": ["logs"], "tied": { "workload": front, "rule": "scrape-address" } },
            "event_name": FRONTEND_EVENT,
            "lines": FRONTEND.iter().map(|f| json!({ "t_s": f.0, "time_ns": ns(f.0).to_string(), "request_id": f.1, "route": f.2, "status_code": f.3, "request_time_s": f.4, "client_ip": f.5, "severity": f.6.0 })).collect::<Vec<_>>(),
            "requests": front_requests().count(),
            "by_route_status": front_groups.iter().map(|((route, status), (n, total))| json!({ "route": route, "status_code": status, "count": n, "mean_request_time_s": round(total / *n as f64) })).collect::<Vec<_>>(),
            "slowest_public": front_slowest.iter().map(|f| json!({ "request_id": f.1, "request_time_s": f.4 })).collect::<Vec<_>>(),
            "errors_or_5xx": FRONTEND.iter().filter(|f| f.6 == ERROR || f.3 >= 500).map(|f| json!({ "request_id": f.1, "t_s": f.0 })).collect::<Vec<_>>(),
            "p95_request_time_s": log_quantile(0.95, &FRONTEND.iter().map(|f| f.4).collect::<Vec<_>>()),
        },
        "traces": {
            "list": [
                { "trace_id": hex(&TRACE_A.trace), "outcome": "succeeded", "root": "GET /api/items", "root_duration_ms": 30.0, "spans": 2, "errors": 0, "missing_root": false, "request_id": "req-01" },
                { "trace_id": hex(&TRACE_B.trace), "outcome": "failed", "root": "GET /api/items", "root_duration_ms": 300.0, "spans": 2, "errors": 2, "missing_root": false, "request_id": "req-04" },
                { "trace_id": hex(&TRACE_C.trace), "outcome": "succeeded", "root": null, "root_duration_ms": null, "spans": 1, "errors": 0, "missing_root": true, "request_id": "req-09", "longest_span_ms": 900.0 },
            ],
            "failed": [hex(&TRACE_B.trace)],
            "by_duration": [hex(&TRACE_B.trace), hex(&TRACE_A.trace), hex(&TRACE_C.trace)],
        },
        "samples": {
            "cgroup": "/system.slice/web.service",
            "cpu_limit_cores": [{ "from_s": tick(0), "value": 2.0 }, { "from_s": tick(QUOTA_TICK), "value": 1.0 }],
            "oom_kills": OOM.iter().map(|(t, n)| json!({ "after_s": tick(t - 1), "by_s": tick(*t), "kills": n })).collect::<Vec<_>>(),
            "host": {
                "producer": alpha.producer.to_string(),
                "disk": { "device": DISK.0, "read_bytes_per_s": DISK.1, "write_bytes_per_s": DISK.2, "busy": 0.01 },
                "interface": { "name": INTERFACE.0, "rx_bytes_per_s": INTERFACE.2, "tx_bytes_per_s": INTERFACE.3, "errors": 0, "dropped": 0 },
                "mount": { "path": MOUNT.0, "device": MOUNT.1, "size_bytes": MOUNT.2, "available_bytes": MOUNT.3, "inodes_free": MOUNT.4 },
                "cpu_busy_cores": 0.8,
                "hostname": "alpha",
                "cpus": HOST.0, "load1": HOST.1, "memory_total_bytes": HOST.2, "memory_available_bytes": HOST.3, "memory_used_bytes": HOST.2 - HOST.3,
                "pressure_cpu_some": HOST_CPU.3,
            },
            "silent_host": { "producer": "00000000000000000000000000000002", "hostname": "beta", "reads_metrics": false, "last_scan_s": 60.0 },
            "workloads": {
                "web.service": { "cpu_cores": 0.5, "memory_working_set_bytes": 200.0 * MIB, "memory_limit_bytes": 256.0 * MIB, "cpu_limit_cores_at_end": 1.0 },
                "front.service": { "cpu_cores": null, "state": "waiting", "memory_working_set_bytes": 50.0 * MIB },
                "cache.service": { "cpu_cores": null, "state": "failed", "why": "nothing accounts it" },
            },
        },
        "map": {
            "end_s": 290.123456789,
            "workloads_at_end": ["batch.service", "cache.service", "front.service", "k3s.service", "web.service", "worker.service"],
            "workloads_at_60_s": ["batch.service", "db.service", "front.service", "k3s.service", "web.service", "worker.service"],
            "started": [{ "workload": "cache.service", "at_s": 120.0 }],
            "hosts": 2,
            "covered_at_end": 1,
            "connections": [
                { "client": "front.service", "server": "web.service", "opened_s": 15.0, "closed_s": null },
                { "client": "k3s.service", "server": "web.service", "opened_s": 16.0, "closed_s": null, "node_agent": true },
                { "client": "batch.service", "server": "web.service and worker.service, which hold the socket together", "opened_s": 17.0, "closed_s": null },
                { "client": "front.service", "server": "web.service", "opened_s": CLOSED.0, "closed_s": CLOSED.1 },
            ],
            "open_at_end_by_lookback": [{ "lookback_s": 60, "known": 3, "possible": 0 }, { "lookback_s": 300, "known": 4, "possible": 0 }],
        },
    })
}

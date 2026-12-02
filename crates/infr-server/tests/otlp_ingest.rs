//! OTLP requests into rows: every kind of metric, log and span, the values an attribute can
//! hold, and the bodies that are refused whole.

mod common;
mod pair;

use std::io::Write;

use infr_server::otlp::{self, AppRows, PointKind, Refused, Signal, Temporality};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, ArrayValue, InstrumentationScope, KeyValue, KeyValueList};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{
    metric::Data, number_data_point, summary_data_point::ValueAtQuantile, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, Summary, SummaryDataPoint,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{span::Event, status::StatusCode as SpanStatus, ResourceSpans, ScopeSpans, Span, Status};
use prost::Message;

/// An hour ago, once for the whole run: rows the tests store are within every retention.
fn t0() -> u64 {
    static T: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 - 3_600_000_000_000)
}

fn kv(key: &str, v: Value) -> KeyValue {
    KeyValue { key: key.into(), value: Some(AnyValue { value: Some(v) }), ..Default::default() }
}

fn s(text: &str) -> Value {
    Value::StringValue(text.into())
}

fn resource() -> Option<Resource> {
    Some(Resource { attributes: vec![kv("service.name", s("orchard-api")), kv("k8s.pod.name", s("backend-7d9f-abcde")), kv("k8s.namespace.name", s("orchard"))], ..Default::default() })
}

fn metric_request(metrics: Vec<Metric>) -> Vec<u8> {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics { resource: resource(), scope_metrics: vec![ScopeMetrics { scope: Some(InstrumentationScope { name: "app".into(), version: "1.0".into(), ..Default::default() }), metrics, ..Default::default() }], ..Default::default() }],
    }
    .encode_to_vec()
}

fn number(attrs: Vec<KeyValue>, t: u64, v: number_data_point::Value) -> NumberDataPoint {
    NumberDataPoint { attributes: attrs, start_time_unix_nano: 1_000, time_unix_nano: t0() + t, value: Some(v), ..Default::default() }
}

fn points(rows: AppRows) -> Vec<otlp::PointRow> {
    match rows {
        AppRows::Points(p) => p,
        other => panic!("not points: {other:?}"),
    }
}

#[test]
fn every_kind_of_metric_becomes_rows() {
    let body = metric_request(vec![
        Metric { name: "in_flight".into(), unit: "1".into(), data: Some(Data::Gauge(Gauge { data_points: vec![number(vec![], 10, number_data_point::Value::AsInt(3))] })), ..Default::default() },
        Metric {
            name: "requests_total".into(),
            data: Some(Data::Sum(Sum { data_points: vec![number(vec![kv("route", s("/a"))], 10, number_data_point::Value::AsDouble(5.0))], aggregation_temporality: 2, is_monotonic: true })),
            ..Default::default()
        },
        Metric { name: "bytes".into(), data: Some(Data::Sum(Sum { data_points: vec![number(vec![], 10, number_data_point::Value::AsInt(7))], aggregation_temporality: 1, is_monotonic: true })), ..Default::default() },
        Metric { name: "queue".into(), data: Some(Data::Sum(Sum { data_points: vec![number(vec![], 10, number_data_point::Value::AsInt(2))], aggregation_temporality: 2, is_monotonic: false })), ..Default::default() },
        Metric {
            name: "duration".into(),
            unit: "s".into(),
            data: Some(Data::Histogram(Histogram {
                data_points: vec![HistogramDataPoint { time_unix_nano: 10, start_time_unix_nano: 1, count: 6, sum: Some(1.5), bucket_counts: vec![1, 2, 3], explicit_bounds: vec![0.1, 0.5], ..Default::default() }],
                aggregation_temporality: 2,
            })),
            ..Default::default()
        },
        Metric {
            name: "gc".into(),
            data: Some(Data::Summary(Summary { data_points: vec![SummaryDataPoint { time_unix_nano: 10, count: 4, sum: 0.2, quantile_values: vec![ValueAtQuantile { quantile: 0.5, value: 0.01 }, ValueAtQuantile { quantile: 1.0, value: 0.1 }], ..Default::default() }] })),
            ..Default::default()
        },
        Metric { name: "exp".into(), data: Some(Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![ExponentialHistogramDataPoint::default(), ExponentialHistogramDataPoint::default()], aggregation_temporality: 2 })), ..Default::default() },
    ]);
    let decoded = otlp::decode(Signal::Metrics, &body).unwrap();
    assert_eq!(decoded.rejected_points, 2, "the exponential histogram's points are counted as not kept");
    assert!(decoded.rejected_why.unwrap().contains("exponential"));
    let rows = points(decoded.rows);
    let by = |name: &str| rows.iter().filter(|r| r.name == name).cloned().collect::<Vec<_>>();

    let g = &by("in_flight")[0];
    assert_eq!((g.kind, g.temporality, g.value, g.unit.as_str()), (PointKind::Gauge, Temporality::None, 3.0, "1"));
    assert_eq!(g.origin.service, "orchard-api");
    assert_eq!(g.origin.resource["k8s.pod.name"], "backend-7d9f-abcde");
    assert_eq!((g.scope.as_str(), g.scope_version.as_str()), ("app", "1.0"));

    let c = &by("requests_total")[0];
    assert_eq!((c.kind, c.temporality, c.monotonic, c.value), (PointKind::Sum, Temporality::Cumulative, true, 5.0));
    assert_eq!(c.labels["route"], "/a");
    assert_eq!((c.time_ns, c.start_ns), (t0() + 10, 1_000));

    assert_eq!(by("bytes")[0].temporality, Temporality::Delta);
    assert!(!by("queue")[0].monotonic, "a sum that may go down says so");

    let h = &by("duration")[0];
    assert_eq!((h.kind, h.bounds.clone(), h.counts.clone(), h.count, h.sum), (PointKind::Histogram, vec![0.1, 0.5], vec![1, 2, 3], 6, 1.5));

    let quantiles = by("gc");
    assert_eq!(quantiles.len(), 2, "a gauge per quantile, as Prometheus keeps a summary");
    assert_eq!(quantiles.iter().map(|q| (q.labels["quantile"].clone(), q.value)).collect::<Vec<_>>(), vec![("0.5".to_string(), 0.01), ("1".to_string(), 0.1)]);
    assert_eq!((by("gc_sum")[0].value, by("gc_count")[0].value), (0.2, 4.0));
    assert!(by("gc_count")[0].monotonic && by("gc_count")[0].temporality == Temporality::Cumulative);
    assert!(by("exp").is_empty());
}

#[test]
fn a_streams_identity_keeps_types_apart_and_ignores_order() {
    let request = |attrs: Vec<KeyValue>, version: &str| {
        let body = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: resource(),
                scope_metrics: vec![ScopeMetrics {
                    scope: Some(InstrumentationScope { name: "app".into(), version: version.into(), ..Default::default() }),
                    metrics: vec![Metric { name: "m".into(), data: Some(Data::Gauge(Gauge { data_points: vec![number(attrs, 10, number_data_point::Value::AsInt(1))] })), ..Default::default() }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
        .encode_to_vec();
        points(otlp::decode(Signal::Metrics, &body).unwrap().rows)[0].stream_id
    };
    let int_one = request(vec![kv("code", Value::IntValue(1)), kv("route", s("/a"))], "1");
    let text_one = request(vec![kv("code", s("1")), kv("route", s("/a"))], "1");
    let reordered = request(vec![kv("route", s("/a")), kv("code", Value::IntValue(1))], "1");
    let other_version = request(vec![kv("code", Value::IntValue(1)), kv("route", s("/a"))], "2");
    assert_ne!(int_one, text_one, "the int 1 and the string \"1\" are two streams");
    assert_eq!(int_one, reordered, "the order attributes came in does not make another stream");
    assert_ne!(int_one, other_version, "another scope version is another stream");
}

#[test]
fn a_point_with_no_recorded_value_says_so() {
    let mut p = number(vec![], 10, number_data_point::Value::AsInt(0));
    p.flags = 1;
    let body = metric_request(vec![Metric { name: "up".into(), data: Some(Data::Gauge(Gauge { data_points: vec![p] })), ..Default::default() }]);
    assert!(points(otlp::decode(Signal::Metrics, &body).unwrap().rows)[0].no_value);
}

fn log_request(records: Vec<LogRecord>) -> Vec<u8> {
    ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: resource(), scope_logs: vec![ScopeLogs { log_records: records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

fn logs(rows: AppRows) -> Vec<otlp::LogRow> {
    match rows {
        AppRows::Logs(l) => l,
        other => panic!("not logs: {other:?}"),
    }
}

#[test]
fn attribute_values_of_every_type_are_kept_as_text() {
    let attrs = vec![
        kv("s", s("text")),
        kv("i", Value::IntValue(-42)),
        kv("d", Value::DoubleValue(1.5)),
        kv("b", Value::BoolValue(true)),
        kv("a", Value::ArrayValue(ArrayValue { values: vec![AnyValue { value: Some(Value::IntValue(1)) }, AnyValue { value: Some(s("x")) }] })),
        kv("m", Value::KvlistValue(KeyValueList { values: vec![kv("k", Value::BoolValue(false))] })),
        kv("y", Value::BytesValue(vec![0xde, 0xad])),
        KeyValue { key: "none".into(), value: None, ..Default::default() },
    ];
    let body = log_request(vec![LogRecord { time_unix_nano: 5, attributes: attrs, body: Some(AnyValue { value: Some(Value::KvlistValue(KeyValueList { values: vec![kv("msg", s("hi"))] })) }), ..Default::default() }]);
    let row = &logs(otlp::decode(Signal::Logs, &body).unwrap().rows)[0];
    let a = &row.attrs;
    assert_eq!((a["s"].as_str(), a["i"].as_str(), a["d"].as_str(), a["b"].as_str()), ("text", "-42", "1.5", "true"));
    assert_eq!(a["a"], r#"[1,"x"]"#);
    assert_eq!(a["m"], r#"{"k":false}"#);
    assert_eq!(a["y"], r#""dead""#);
    assert_eq!(a["none"], "");
    assert_eq!(row.body, r#"{"msg":"hi"}"#, "a body that is not a string is kept as JSON");
}

#[test]
fn a_log_lines_trace_comes_from_the_record_or_else_from_its_fields() {
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let body = log_request(vec![
        // The JSON body supplies both IDs when the record's own IDs are empty.
        LogRecord { time_unix_nano: 1, event_name: String::new(), attributes: vec![kv("trace_id", s(trace)), kv("span_id", s("00f067aa0ba902b7")), kv("event_name", s("http_request_completed"))], body: Some(AnyValue { value: Some(s("line")) }), ..Default::default() },
        // The record's own IDs come first.
        LogRecord { time_unix_nano: 2, trace_id: vec![1; 16], span_id: vec![2; 8], attributes: vec![kv("trace_id", s(trace))], event_name: "own".into(), ..Default::default() },
        // Not an ID: too short, or all zero.
        LogRecord { time_unix_nano: 3, attributes: vec![kv("trace_id", s("abc")), kv("span_id", s("0000000000000000"))], ..Default::default() },
    ]);
    let rows = logs(otlp::decode(Signal::Logs, &body).unwrap().rows);
    assert_eq!((rows[0].trace_id.as_str(), rows[0].span_id.as_str(), rows[0].body.as_str()), (trace, "00f067aa0ba902b7", "line"));
    assert_eq!(rows[0].event_name, "", "the record's own event name is its own; the field stays a field");
    assert_eq!(rows[0].attrs["event_name"], "http_request_completed");
    assert_eq!((rows[1].trace_id.as_str(), rows[1].span_id.as_str(), rows[1].event_name.as_str()), ("01010101010101010101010101010101", "0202020202020202", "own"));
    assert_eq!((rows[2].trace_id.as_str(), rows[2].span_id.as_str()), ("", ""));
}

#[test]
fn a_log_lines_source_includes_its_file() {
    let line = |path: &str| LogRecord { time_unix_nano: 1, attributes: vec![kv("log.file.path", s(path))], ..Default::default() };
    let body = log_request(vec![line("/var/log/pods/orchard_backend-1_uid1/backend/0.log"), line("/var/log/pods/orchard_backend-2_uid2/backend/0.log"), line("/var/log/pods/orchard_backend-1_uid1/backend/0.log")]);
    let rows = logs(otlp::decode(Signal::Logs, &body).unwrap().rows);
    assert_ne!(rows[0].origin.source_id, rows[1].origin.source_id, "two pods' files are two sources under one resource");
    assert_eq!(rows[0].origin.source_id, rows[2].origin.source_id);
}

#[test]
fn spans_keep_their_ids_kind_status_and_events() {
    let body = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: resource(),
            scope_spans: vec![ScopeSpans {
                spans: vec![Span {
                    trace_id: vec![0xab; 16],
                    span_id: vec![0xcd; 8],
                    parent_span_id: vec![],
                    name: "GET /api".into(),
                    kind: 2,
                    start_time_unix_nano: 100,
                    end_time_unix_nano: 350,
                    attributes: vec![kv("http.response.status_code", Value::IntValue(500))],
                    events: vec![Event { time_unix_nano: 200, name: "exception".into(), attributes: vec![kv("exception.type", s("ValueError"))], ..Default::default() }],
                    status: Some(Status { code: SpanStatus::Error as i32, message: "boom".into() }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec();
    let AppRows::Spans(rows) = otlp::decode(Signal::Traces, &body).unwrap().rows else { panic!("not spans") };
    let span = &rows[0];
    assert_eq!((span.trace_id.as_str(), span.span_id.as_str(), span.parent_span_id.as_str()), ("abababababababababababababababab", "cdcdcdcdcdcdcdcd", ""));
    assert_eq!((span.kind.as_str(), span.start_ns, span.duration_ns), ("server", 100, 250));
    assert_eq!((span.status_code.as_str(), span.status_message.as_str()), ("error", "boom"));
    assert_eq!(span.attrs["http.response.status_code"], "500");
    assert_eq!(span.events[0].name, "exception");
    assert_eq!(span.events[0].attrs, r#"{"exception.type":"ValueError"}"#);
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}

#[test]
fn bodies_this_does_not_take_are_refused_whole() {
    let good = log_request(vec![LogRecord { time_unix_nano: 1, body: Some(AnyValue { value: Some(s("ok")) }), ..Default::default() }]);
    // Gzip is taken.
    assert_eq!(otlp::unpack(&gzip(&good), Some("gzip")).unwrap(), good);
    assert_eq!(otlp::unpack(&good, None).unwrap(), good);
    // Corrupt gzip, an encoding this does not read, and bytes that are not a request.
    assert!(matches!(otlp::unpack(b"\x1f\x8b\x08\x00garbage", Some("gzip")), Err(Refused::Malformed(_))));
    assert!(matches!(otlp::unpack(&good, Some("br")), Err(Refused::Malformed(_))));
    assert!(matches!(otlp::decode(Signal::Logs, b"\xff\xff\xff\xff\xff"), Err(Refused::Malformed(_))));
    // A body small on the wire and over the limit once decompressed stops at the limit.
    let huge = gzip(&vec![0u8; (otlp::MAX_BODY_BYTES + 10) as usize]);
    assert!(huge.len() < 1024 * 1024);
    assert!(matches!(otlp::unpack(&huge, Some("gzip")), Err(Refused::TooLarge(_))));
    // A string field holding bytes that are not UTF-8: protobuf's own rule refuses it, as the Collector never sends it.
    let mut raw = log_request(vec![LogRecord { time_unix_nano: 1, severity_text: "WARN".into(), ..Default::default() }]);
    let at = raw.windows(4).position(|w| w == b"WARN").unwrap();
    raw[at] = 0xff;
    assert!(matches!(otlp::decode(Signal::Logs, &raw), Err(Refused::Malformed(_))));
    // A resource of 1 MiB on 10,000 lines: about 1 MiB on the wire, 10 GiB in rows. Refused before the rows are made.
    let big = Resource { attributes: vec![kv("service.name", s("x")), kv("blob", s(&"r".repeat(1 << 20)))], ..Default::default() };
    let wide = ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: Some(big), scope_logs: vec![ScopeLogs { log_records: (0..10_000).map(|i| LogRecord { time_unix_nano: i, ..Default::default() }).collect(), ..Default::default() }], ..Default::default() }] }.encode_to_vec();
    assert!((wide.len() as u64) < otlp::MAX_BODY_BYTES);
    assert!(matches!(otlp::decode(Signal::Logs, &wide), Err(Refused::TooLarge(why)) if why.contains("resource on each")));
    // Over the row limit.
    let many = log_request((0..otlp::MAX_ROWS as u64 + 1).map(|i| LogRecord { time_unix_nano: i, ..Default::default() }).collect());
    assert!(matches!(otlp::decode(Signal::Logs, &many), Err(Refused::TooLarge(_))));
}

#[test]
fn a_gzip_body_of_two_members_is_read_whole() {
    // Each member a whole request of one line: the first alone decodes, and the second must not be lost.
    let one = |text: &str| gzip(&log_request(vec![LogRecord { time_unix_nano: 1, body: Some(AnyValue { value: Some(s(text)) }), ..Default::default() }]));
    let mut body = one("first");
    body.extend(one("second"));
    let rows = logs(otlp::decode(Signal::Logs, &otlp::unpack(&body, Some("gzip")).unwrap()).unwrap().rows);
    assert_eq!(rows.iter().map(|r| r.body.as_str()).collect::<Vec<_>>(), ["first", "second"]);
}

#[test]
fn a_scope_name_shared_by_many_points_is_counted_on_each() {
    // 64 KiB of scope name on 2,000 points: small on the wire, 125 MiB once each point carries it.
    let points: Vec<NumberDataPoint> = (0..2_000).map(|i| number(vec![], i, number_data_point::Value::AsInt(1))).collect();
    let body = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: resource(),
            scope_metrics: vec![ScopeMetrics { scope: Some(InstrumentationScope { name: "s".repeat(64 * 1024), ..Default::default() }), metrics: vec![Metric { name: "m".into(), data: Some(Data::Gauge(Gauge { data_points: points })), ..Default::default() }], ..Default::default() }],
            ..Default::default()
        }],
    }
    .encode_to_vec();
    assert!((body.len() as u64) < otlp::MAX_EXPANDED_BYTES);
    assert!(matches!(otlp::decode(Signal::Metrics, &body), Err(Refused::TooLarge(_))));
}

#[test]
fn a_requests_digest_is_its_signal_and_body() {
    let body = log_request(vec![LogRecord { time_unix_nano: 1, ..Default::default() }]);
    assert_eq!(otlp::digest(Signal::Logs, &body), otlp::digest(Signal::Logs, &body));
    assert_ne!(otlp::digest(Signal::Logs, &body), otlp::digest(Signal::Traces, &body));
    assert_eq!(otlp::digest(Signal::Logs, &body).len(), 64);
}

// ---- Storing a request: once, whole, under the journal, through either store. ----

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use infr_model::v2::Id128;
use infr_server::otlp_http::{self, Ingested};
use infr_server::store::{Intent, Registry, Sender, Store, Stream, query_id};
use infr_server::store_memory::{Fault, MemoryStore};
use infr_server::store_sql::SqlStore;
use tower::ServiceExt;

fn sender(tenant: &str) -> Sender {
    Sender { tenant: tenant.into(), name: "collector".into(), id: Id128(0xC011EC7), scope: "cluster:lab".into(), project: None }
}

fn lines(n: u64) -> Vec<u8> {
    log_request((0..n).map(|i| LogRecord { time_unix_nano: t0() + 1_000 + i, body: Some(AnyValue { value: Some(s(&format!("line {i}"))) }), ..Default::default() }).collect())
}

async fn send<S: Store>(store: &S, who: &Sender, body: &[u8]) -> Result<Ingested, infr_server::store::StoreError> {
    let decoded = otlp::decode(Signal::Logs, body).unwrap();
    otlp_http::ingest(store, who, Signal::Logs, body, decoded, otlp_http::now_ns()).await
}

async fn stored_lines<S: Store>(store: &S, tenant: &str) -> usize {
    let k = store.published(tenant).await.unwrap();
    store.read_app(tenant, Stream::AppLogs, k, 0, u64::MAX).await.unwrap().len()
}

#[tokio::test]
async fn a_request_sent_again_is_stored_once_and_answered_as_before() {
    let store = MemoryStore::default();
    let who = sender("t-again");
    let body = lines(3);
    send(&store, &who, &body).await.unwrap();
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, "t-again").await, 3);
    // Another request is another line of the stream.
    send(&store, &who, &lines(2)).await.unwrap();
    assert_eq!(stored_lines(&store, "t-again").await, 5);
}

#[tokio::test]
async fn an_insert_that_failed_is_stored_whole_when_sent_again() {
    let store = MemoryStore::default();
    let who = sender("t-fail");
    let body = lines(4);
    store.fail_next(Fault::Insert);
    assert!(send(&store, &who, &body).await.is_err());
    assert_eq!(stored_lines(&store, "t-fail").await, 0);
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, "t-fail").await, 4);
}

#[tokio::test]
async fn part_of_a_request_is_never_read() {
    let store = MemoryStore::default();
    let who = sender("t-part");
    let body = lines(10);
    store.fail_next(Fault::AppPartial);
    assert!(send(&store, &who, &body).await.is_err(), "half stored is not stored");
    // The next request settles the journal first: the half is void, and the retry is whole.
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, "t-part").await, 10);
}

#[tokio::test]
async fn an_export_with_no_rows_takes_no_position() {
    let store = MemoryStore::default();
    let who = sender("t-empty");
    let ingested = send(&store, &who, &log_request(vec![])).await.unwrap();
    assert_eq!(ingested.rejected, 0);
    assert_eq!(store.published("t-empty").await.unwrap(), 0);
}

#[tokio::test]
async fn an_agent_batch_and_a_request_wait_for_one_writer() {
    let store = Arc::new(MemoryStore::default());
    let who = sender("t-writer");
    let held = infr_server::store::WRITER.lock().await;
    let app = {
        let (store, who) = (store.clone(), who.clone());
        tokio::spawn(async move { send(&*store, &who, &lines(2)).await })
    };
    let agent = {
        let store = store.clone();
        tokio::spawn(async move {
            let records = vec![infr_model::v2::Record { v: 2, producer: Id128(9), epoch: Id128(9), seq: 0, boot_id: "b".into(), boot_ns: 1, wall_ns: 1, body: infr_model::v2::Body::Stopped }];
            let line = serde_json::to_string(&records[0]).unwrap();
            infr_server::gateway::store(&*store, "t-writer", Stream::Records, Id128(9), Id128(9), vec![(records[0].clone(), line.as_str())], 0).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(store.published("t-writer").await.unwrap(), 0, "neither stores while another writer holds the store");
    drop(held);
    app.await.unwrap().unwrap();
    agent.await.unwrap().unwrap();
    assert_eq!(store.published("t-writer").await.unwrap(), 2, "both stored, each at its own position");
}

async fn http(store: Arc<MemoryStore>, path: &str, token: Option<&str>, kind: &str, body: Vec<u8>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::post(path).header("content-type", kind);
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let response = otlp_http::router(store).oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = http_body_util::BodyExt::collect(response.into_body()).await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn at_most_two_requests_are_decoded_at_once() {
    let store = Arc::new(MemoryStore::default());
    let who = sender("t-decoding");
    assert_eq!(store.ingest_token_make(&who, &infr_server::pki::fingerprint(b"decoding")).await.unwrap(), infr_server::store::Made::Made);
    // Two requests already decoding: a third waits before it decodes, holding no rows.
    let held = otlp_http::DECODING.acquire_many(2).await.unwrap();
    let third = tokio::spawn(http(store.clone(), "/v1/logs", Some("decoding"), "application/x-protobuf", lines(2)));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!third.is_finished(), "the third request did not wait its turn");
    assert_eq!(store.published("t-decoding").await.unwrap(), 0);
    drop(held);
    assert_eq!(third.await.unwrap().0, StatusCode::OK);
    assert_eq!(stored_lines(&*store, "t-decoding").await, 2);
}

#[tokio::test]
async fn the_listener_answers_as_otlp_says() {
    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceResponse;
    let store = Arc::new(MemoryStore::default());
    let who = sender("t-http");
    assert_eq!(store.ingest_token_make(&who, &infr_server::pki::fingerprint(b"secret")).await.unwrap(), infr_server::store::Made::Made);
    let proto = "application/x-protobuf";
    assert_eq!(http(store.clone(), "/v1/logs", None, proto, lines(1)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(http(store.clone(), "/v1/logs", Some("wrong"), proto, lines(1)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(http(store.clone(), "/v1/logs", Some("secret"), "application/json", b"{}".to_vec()).await.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(http(store.clone(), "/v1/logs", Some("secret"), proto, b"\xff\xff\xff".to_vec()).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(http(store.clone(), "/v1/logs", Some("secret"), proto, lines(2)).await.0, StatusCode::OK);
    // A metrics request with points not kept: the answer counts them.
    let mixed = metric_request(vec![
        Metric { name: "kept".into(), data: Some(Data::Gauge(Gauge { data_points: vec![number(vec![], 10, number_data_point::Value::AsInt(1))] })), ..Default::default() },
        Metric { name: "exp".into(), data: Some(Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![ExponentialHistogramDataPoint::default(); 3], aggregation_temporality: 2 })), ..Default::default() },
    ]);
    let (status, headers, bytes) = http(store.clone(), "/v1/metrics", Some("secret"), proto, mixed.clone()).await;
    assert_eq!((status, headers["content-type"].to_str().unwrap()), (StatusCode::OK, proto));
    let answer = ExportMetricsServiceResponse::decode(&bytes[..]).unwrap();
    assert_eq!(answer.partial_success.as_ref().unwrap().rejected_data_points, 3);
    let k = store.published("t-http").await.unwrap();
    assert_eq!(store.read_app("t-http", Stream::AppPoints, k, 0, u64::MAX).await.unwrap().len(), 1, "the kept point is committed");
    // Sent again: the same answer, nothing stored twice.
    let (_, _, again) = http(store.clone(), "/v1/metrics", Some("secret"), proto, mixed).await;
    assert_eq!(ExportMetricsServiceResponse::decode(&again[..]).unwrap(), answer);
    assert_eq!(store.read_app("t-http", Stream::AppPoints, store.published("t-http").await.unwrap(), 0, u64::MAX).await.unwrap().len(), 1);
    // A store that cannot take it: 503, with when to try again.
    store.fail_next(Fault::Insert);
    let (status, headers, _) = http(store.clone(), "/v1/logs", Some("secret"), proto, lines(3)).await;
    assert_eq!((status, headers["retry-after"].to_str().unwrap()), (StatusCode::SERVICE_UNAVAILABLE, "5"));
    // A revoked token is refused.
    assert_eq!(store.ingest_token_revoke("t-http", None, "collector", who.id, false).await.unwrap(), infr_server::store::Revoke::Revoked);
    assert_eq!(http(store, "/v1/logs", Some("secret"), proto, lines(1)).await.0, StatusCode::UNAUTHORIZED);
}

// ---- Against ClickHouse and PostgreSQL. ----

async fn sql() -> Option<SqlStore> {
    common::sql_store().await
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", query_id())
}

#[tokio::test]
async fn sql_a_request_is_stored_once_through_every_crash() {
    let Some(store) = sql().await else { return };
    let t = tenant("app-once");
    let who = sender(&t);
    // Counted as stored, not as read: a read takes each request's rows once, and would hide a second copy.
    let raw = async |n: u64| assert_eq!(store.app_rows_stored(&t, Stream::AppLogs).await.unwrap(), n, "rows stored");
    // Sent, stored, and the answer lost: sent again, not stored twice.
    let body = lines(3);
    send(&store, &who, &body).await.unwrap();
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, &t).await, 3);
    raw(3).await;

    // Killed between the journal and the insert: settled as void, and the retry is stored.
    let body = lines(4);
    let decoded = otlp::decode(Signal::Logs, &body).unwrap();
    let receipt = store.app_receipt(&t, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, &body), 0, "", otlp_http::now_ns(), 4, None).await.unwrap();
    let intent = Intent { query_id: query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: 4 };
    store.reserve(&t, 1, &intent).await.unwrap();
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, &t).await, 7);
    raw(7).await;

    // Killed between the insert and the acknowledgement: settled as stored, and the retry is not stored again.
    let body = lines(5);
    let decoded5 = otlp::decode(Signal::Logs, &body).unwrap();
    let receipt = store.app_receipt(&t, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, &body), 0, "", otlp_http::now_ns(), 5, None).await.unwrap();
    let intent = Intent { query_id: query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: 5 };
    let k = store.reserve(&t, 1, &intent).await.unwrap();
    store.insert_app(&t, &intent.query_id, &who, receipt.seq, k, otlp_http::now_ns(), &decoded5.rows).await.unwrap();
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, &t).await, 12);
    raw(12).await;
    let _ = decoded;
}

#[tokio::test]
async fn sql_part_of_one_request_is_void() {
    let Some(store) = sql().await else { return };
    let t = tenant("app-part");
    let who = sender(&t);
    let body = lines(10);
    let decoded = otlp::decode(Signal::Logs, &body).unwrap();
    let AppRows::Logs(all) = &decoded.rows else { unreachable!() };
    let half = AppRows::Logs(all[..5].to_vec());
    // Under one sequence number and one position, half of the request's rows, and then the server stops.
    let receipt = store.app_receipt(&t, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, &body), 0, "", otlp_http::now_ns(), 10, None).await.unwrap();
    let intent = Intent { query_id: query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: 10 };
    let k = store.reserve(&t, 1, &intent).await.unwrap();
    store.insert_app(&t, &intent.query_id, &who, receipt.seq, k, otlp_http::now_ns(), &half).await.unwrap();
    store.settle(&t).await.unwrap();
    assert_eq!(stored_lines(&store, &t).await, 0, "five rows of ten are not the request");
    send(&store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(&store, &t).await, 10);
}

#[tokio::test]
async fn sql_every_signal_reads_back_as_it_was_sent() {
    let Some(store) = sql().await else { return };
    let t = tenant("app-roundtrip");
    let who = sender(&t);
    let metrics = metric_request(vec![
        Metric { name: "requests_total".into(), data: Some(Data::Sum(Sum { data_points: vec![number(vec![kv("route", s("/a"))], 10, number_data_point::Value::AsDouble(5.0))], aggregation_temporality: 2, is_monotonic: true })), ..Default::default() },
        Metric { name: "duration".into(), data: Some(Data::Histogram(Histogram { data_points: vec![HistogramDataPoint { time_unix_nano: t0() + 10, count: 6, sum: Some(1.5), bucket_counts: vec![1, 2, 3], explicit_bounds: vec![0.1, 0.5], ..Default::default() }], aggregation_temporality: 2 })), ..Default::default() },
    ]);
    // As sent, with the sender in every source and stream.
    let mut sent = otlp::decode(Signal::Metrics, &metrics).unwrap().rows;
    otlp::of_sender(&mut sent, who.id.0);
    otlp_http::ingest(&store, &who, Signal::Metrics, &metrics, otlp::decode(Signal::Metrics, &metrics).unwrap(), otlp_http::now_ns()).await.unwrap();
    let k = store.published(&t).await.unwrap();
    assert_eq!(store.read_app(&t, Stream::AppPoints, k, 0, u64::MAX).await.unwrap(), sent);
    let logs = lines(2);
    let mut sent = otlp::decode(Signal::Logs, &logs).unwrap().rows;
    otlp::of_sender(&mut sent, who.id.0);
    send(&store, &who, &logs).await.unwrap();
    assert_eq!(store.read_app(&t, Stream::AppLogs, store.published(&t).await.unwrap(), 0, u64::MAX).await.unwrap(), sent);
    // Not yet published, not read: an earlier K sees none of what came after it.
    assert_eq!(store.read_app(&t, Stream::AppLogs, k, 0, u64::MAX).await.unwrap().len(), 0);
}

// ---- The capture: frames as they came, and loading them later. ----

use infr_server::capture::{self, Frame};

fn frame(path: &str, body: Vec<u8>, at: u64) -> Frame {
    Frame { v: capture::VERSION, path: path.into(), encoding: String::new(), sender: "collector".into(), tenant: "t".into(), received_ns: at, body }
}

/// A frame a capture kept for a tenant.
fn frame_of(tenant: &str, path: &str, body: Vec<u8>, at: u64) -> Frame {
    Frame { tenant: tenant.into(), ..frame(path, body, at) }
}

#[test]
fn a_write_that_fails_cuts_its_frame_off_and_the_next_begins_a_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = capture::Writer::new(dir.path(), u64::MAX, 0).unwrap();
    let (a, b, c) = (frame("/v1/logs", lines(1), 1), frame("/v1/logs", lines(2), 2), frame("/v1/logs", lines(3), 3));
    writer.write(&a).unwrap();
    // The disk fills part way through the second frame, which is refused.
    writer.fail_next_write_after(10);
    assert!(writer.write(&b).is_err());
    // Then there is space again: the third is acknowledged, so loading must reach it.
    writer.write(&c).unwrap();
    assert_eq!(capture::read_capture(dir.path()).unwrap(), (vec![a, c], 0));
}

#[test]
fn a_capture_cut_short_keeps_its_whole_frames() {
    let (a, b) = (frame("/v1/logs", lines(2), 1), frame("/v1/traces", vec![1, 2, 3], 2));
    let mut bytes = capture::encode(&a);
    bytes.extend(capture::encode(&b));
    assert_eq!(capture::decode_segment(&bytes), (vec![a.clone(), b.clone()], false));
    // A crash part way through the second frame: the first is kept, and the end said to be cut.
    let cut = &bytes[..bytes.len() - 5];
    assert_eq!(capture::decode_segment(cut), (vec![a.clone()], true));
    // A frame whose bytes changed fails its checksum.
    let mut changed = bytes.clone();
    let at = capture::encode(&a).len() + 30;
    changed[at] ^= 0xff;
    assert_eq!(capture::decode_segment(&changed), (vec![a], true));
}

#[test]
fn a_capture_is_written_privately_and_stops_at_its_limit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let small = capture::encode(&frame("/v1/logs", lines(1), 1)).len() as u64;
    let mut writer = capture::Writer::new(dir.path(), small * 2, 0).unwrap();
    writer.write(&frame("/v1/logs", lines(1), 1)).unwrap();
    writer.write(&frame("/v1/logs", lines(1), 2)).unwrap();
    assert!(writer.write(&frame("/v1/logs", lines(1), 3)).is_err(), "past its limit the capture refuses");
    let (frames, torn) = capture::read_capture(dir.path()).unwrap();
    assert_eq!((frames.len(), torn), (2, 0));
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        assert_eq!(entry.unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn a_capture_started_again_keeps_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let small = capture::encode(&frame("/v1/logs", lines(1), 1)).len() as u64;
    let mut writer = capture::Writer::new(dir.path(), small * 2, 0).unwrap();
    writer.write(&frame("/v1/logs", lines(1), 1)).unwrap();
    writer.write(&frame("/v1/logs", lines(1), 2)).unwrap();
    drop(writer);
    // Started again on the same directory: what it holds counts against the limit.
    let mut writer = capture::Writer::new(dir.path(), small * 2, 0).unwrap();
    assert!(writer.write(&frame("/v1/logs", lines(1), 3)).is_err(), "a restart granted a new allowance");
}

/// A span for each trace, whose trace and span IDs differ from the others in their first byte alone.
fn spans_of(firsts: &[u8]) -> Vec<u8> {
    let id = |first: u8, len: usize| std::iter::once(first).chain(std::iter::repeat_n(0xaa, len - 1)).collect::<Vec<u8>>();
    let spans = firsts.iter().map(|f| Span { trace_id: id(*f, 16), span_id: id(*f, 8), start_time_unix_nano: t0() + 100, end_time_unix_nano: t0() + 200, ..Default::default() }).collect();
    ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: resource(), scope_spans: vec![ScopeSpans { spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

async fn trace_ids(store: &MemoryStore, tenant: &str) -> (usize, std::collections::BTreeSet<String>) {
    let AppRows::Spans(spans) = store.read_app(tenant, Stream::AppSpans, store.published(tenant).await.unwrap(), 0, u64::MAX).await.unwrap() else { unreachable!() };
    (spans.len(), spans.into_iter().map(|s| s.trace_id).collect())
}

#[tokio::test]
async fn plays_never_join_traces_that_differ_in_one_byte() {
    let store = MemoryStore::default();
    // Two traces whose IDs differ by one in their first byte.
    let frames = vec![frame_of("t-join", "/v1/traces", spans_of(&[0x10, 0x11]), 1_000_000_000)];
    infr_server::load::load_capture(&store, "cluster:lab", &frames, 2).await.unwrap();
    let (spans, traces) = trace_ids(&store, "t-join").await;
    assert_eq!((spans, traces.len()), (4, 4), "a trace of one play joined a trace of another: {traces:?}");
}

#[tokio::test]
async fn the_257th_play_is_its_own_trace() {
    let store = MemoryStore::default();
    let frames = vec![frame_of("t-257", "/v1/traces", spans_of(&[0xab]), 1_000_000_000)];
    infr_server::load::load_capture(&store, "cluster:lab", &frames, 257).await.unwrap();
    let (spans, traces) = trace_ids(&store, "t-257").await;
    assert_eq!((spans, traces.len()), (257, 257));
}

async fn read_logs(s: &impl Store, tenant: &str) -> AppRows {
    s.read_app(tenant, Stream::AppLogs, s.published(tenant).await.unwrap(), 0, u64::MAX).await.unwrap()
}

#[tokio::test]
async fn a_loaded_capture_is_stored_as_the_live_requests_were() {
    let live = MemoryStore::default();
    let loaded = MemoryStore::default();
    // The sender a load gives the capture's frames, sending live.
    let who = infr_server::load::capture_sender("t-cap", "collector", "cluster:lab");
    let frames = vec![frame_of("t-cap", "/v1/logs", lines(3), 10), frame_of("t-cap", "/v1/logs", lines(2), 20)];
    for f in &frames {
        otlp_http::ingest(&live, &who, Signal::Logs, &f.body, otlp::decode(Signal::Logs, &f.body).unwrap(), f.received_ns).await.unwrap();
    }
    let done = infr_server::load::load_capture(&loaded, "cluster:lab", &frames, 1).await.unwrap();
    assert_eq!((done.requests, done.rows, done.refused), (2, 5, 0));
    assert_eq!(read_logs(&loaded, "t-cap").await, read_logs(&live, "t-cap").await);
    // Loaded again: every request was seen, and nothing is stored twice.
    infr_server::load::load_capture(&loaded, "cluster:lab", &frames, 1).await.unwrap();
    assert_eq!(read_logs(&loaded, "t-cap").await.len(), 5);
}

#[tokio::test]
async fn a_capture_is_loaded_under_each_frames_own_sender_and_its_scope_kept() {
    let store = Arc::new(MemoryStore::default());
    let (mut a, mut b) = (frame_of("t-senders", "/v1/logs", lines(1), 10), frame_of("t-senders", "/v1/logs", lines(2), 20));
    (a.sender, b.sender) = ("a".into(), "b".into());
    // A database that has seen neither sender.
    infr_server::load::load_capture(&*store, "cluster:lab", &[a, b], 1).await.unwrap();
    let senders = store.ingest_senders("t-senders").await.unwrap();
    for name in ["a", "b"] {
        let id = infr_server::load::capture_sender("t-senders", name, "cluster:lab").id;
        let kept = senders.iter().find(|r| r.sender.id == id);
        assert_eq!(kept.map(|r| (r.sender.scope.as_str(), r.capture_only)), Some(("cluster:lab", true)), "{name}: {senders:?}");
    }
    let app = infr_server::api::router(store, "t-senders".into(), "t".into());
    let r = app.oneshot(Request::get(format!("/v1/app/sources?from=0&to={}", u64::MAX)).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let seen: serde_json::Value = serde_json::from_slice(&http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes()).unwrap();
    let mut senders: Vec<(&str, u64)> = seen["sources"].as_array().unwrap().iter().map(|s| (s["source"]["sender"].as_str().unwrap(), s["source"]["rows"].as_u64().unwrap())).collect();
    senders.sort();
    assert_eq!(senders, [("a", 1), ("b", 2)], "{seen}");
    assert!(seen["sources"].as_array().unwrap().iter().all(|s| !s["tie"]["Untied"]["why"].as_str().unwrap().contains("no scope")), "{seen}");
}

#[tokio::test]
async fn played_twice_a_capture_makes_two_traces_where_there_was_one() {
    let store = MemoryStore::default();
    let trace = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans { resource: resource(), scope_spans: vec![ScopeSpans { spans: vec![Span { trace_id: vec![0xab; 16], span_id: vec![0xcd; 8], start_time_unix_nano: t0() + 100, end_time_unix_nano: t0() + 200, ..Default::default() }], ..Default::default() }], ..Default::default() }],
    }
    .encode_to_vec();
    let frames = vec![frame_of("t-plays", "/v1/traces", trace, 1_000_000_000)];
    infr_server::load::load_capture(&store, "cluster:lab", &frames, 2).await.unwrap();
    let AppRows::Spans(spans) = store.read_app("t-plays", Stream::AppSpans, store.published("t-plays").await.unwrap(), 0, u64::MAX).await.unwrap() else { unreachable!() };
    assert_eq!(spans.len(), 2);
    assert_ne!(spans[0].trace_id, spans[1].trace_id, "each playing is its own trace");
    assert!(spans[1].start_ns > spans[0].start_ns, "the second playing comes after the first");
}

// ---- Retention: a rule of reading, and of storing. ----

const DAY: u64 = 86_400 * 1_000_000_000;

fn logs_at(times: &[u64]) -> Vec<u8> {
    log_request(times.iter().map(|t| LogRecord { time_unix_nano: *t, body: Some(AnyValue { value: Some(s("x")) }), ..Default::default() }).collect())
}

#[test]
fn retention_reads_as_the_flag_says() {
    let r = infr_server::store::Retention::parse("logs=3").unwrap();
    assert_eq!((r.metrics_days, r.logs_days, r.spans_days), (30, 3, 7));
    assert!(infr_server::store::Retention::parse("logs=0").is_err());
    assert!(infr_server::store::Retention::parse("logs=1").is_err(), "a row is stored only with a day left to live");
    assert!(infr_server::store::Retention::parse("events=3").is_err());
}

#[tokio::test]
async fn a_row_past_retention_or_expiring_within_a_day_is_refused_and_counted() {
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceResponse;
    let store = Arc::new(MemoryStore::default());
    store.set_app_retention(infr_server::store::Retention::parse("logs=3").unwrap());
    let who = sender("t-old");
    assert_eq!(store.ingest_token_make(&who, &infr_server::pki::fingerprint(b"secret")).await.unwrap(), infr_server::store::Made::Made);
    let now = otlp_http::now_ns();
    // One past retention, one that expires in half a day, one new. A merge before recovery could
    // remove the second and void the whole request: it is not kept either.
    let (status, _, bytes) = http(store.clone(), "/v1/logs", Some("secret"), "application/x-protobuf", logs_at(&[now - 4 * DAY, now - 5 * DAY / 2, now - 1_000])).await;
    assert_eq!(status, StatusCode::OK);
    let answer = ExportLogsServiceResponse::decode(&bytes[..]).unwrap();
    let partial = answer.partial_success.unwrap();
    assert_eq!(partial.rejected_log_records, 2);
    assert!(partial.error_message.contains("older than this server keeps them"));
    assert_eq!(read_logs(&*store, "t-old").await.len(), 1);
}

#[tokio::test]
async fn a_retry_after_its_row_passed_the_cutoff_is_answered_as_the_first() {
    let store = MemoryStore::default();
    let who = sender("t-cutoff");
    let now = otlp_http::now_ns();
    // Half an hour inside the cutoff when it is first sent, and past it an hour later, within
    // its receipt's day.
    let body = logs_at(&[store.app_retention().storable_from_ns(Stream::AppLogs, now) + 1_800_000_000_000]);
    let at = async |received_ns: u64| otlp_http::ingest(&store, &who, Signal::Logs, &body, otlp::decode(Signal::Logs, &body).unwrap(), received_ns).await.unwrap();
    let first = at(now).await;
    assert_eq!(first, Ingested { rejected: 0, why: String::new() }, "stored whole");
    assert_eq!(at(now + 3_600_000_000_000).await, first, "the retry is answered from the receipt, not as a row past retention");
    assert_eq!(stored_lines(&store, "t-cutoff").await, 1);
}

async fn retry_outcome<S: Store>(s: &S, t: &str) {
    let who = sender(t);
    let now = otlp_http::now_ns();
    let edge = s.app_retention().storable_from_ns(Stream::AppLogs, now);
    let send = async |bytes: &[u8], at| otlp_http::ingest(s, &who, Signal::Logs, bytes, otlp::decode(Signal::Logs, bytes).unwrap(), at).await.unwrap();
    let body = logs_at(&[edge + 1, now]);
    let receipt = s.app_receipt(t, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, &body), 0, "", now, 2, None).await.unwrap();
    let intent = Intent { query_id: query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: 2 };
    s.reserve(t, 1, &intent).await.unwrap();
    let partial = send(&body, now + 2).await;
    assert_eq!(partial.rejected, 1, "the void claim admitted two rows but its retry stored one");
    assert_eq!(stored_lines(s, t).await, 1);
    assert_eq!(send(&body, now).await, partial);

    let body = logs_at(&[edge - 1]);
    let empty = send(&body, now).await;
    assert_eq!(empty.rejected, 1);
    assert_eq!(send(&body, now - 2).await, empty, "a terminal refusal survives a more permissive admission cutoff");
    assert_eq!(stored_lines(s, t).await, 1);
}

// A single request can contain both a receipt-timed line and a line at the admission edge.
async fn retry_clockless_and_expiring<S: Store>(s: &S, tenant: &str) {
    let who = sender(tenant);
    let at = otlp_http::now_ns() - 3_600_000_000_000;
    let edge = s.read_app_retention().await.unwrap().storable_from_ns(Stream::AppLogs, at);
    let body = logs_at(&[0, edge + 1]);
    let receipt = s.app_receipt(tenant, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, &body),
        0, "", otlp_http::now_ns(), 2, Some(at)).await.unwrap();
    let intent = Intent { query_id: query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: 2 };
    s.reserve(tenant, 1, &intent).await.unwrap();
    let send = async |time| otlp_http::ingest(s, &who, Signal::Logs, &body, otlp::decode(Signal::Logs, &body).unwrap(), time).await.unwrap();
    let partial = send(at + 2).await;
    assert_eq!(partial.rejected, 1);
    assert_eq!(s.read_app(tenant, Stream::AppLogs, u64::MAX, at, at).await.unwrap().len(), 1);
    let k = s.published(tenant).await.unwrap();
    assert_eq!(send(at).await, partial);
    assert_eq!(s.published(tenant).await.unwrap(), k);
}

#[tokio::test]
async fn retry_outcome_in_memory() {
    let s = MemoryStore::default();
    retry_outcome(&s, "retry-outcome").await;
    retry_clockless_and_expiring(&s, "retry-mixed").await;
}

#[tokio::test]
async fn sql_retry_outcome() {
    let Some(s) = sql().await else { return };
    retry_outcome(&s, &tenant("retry-outcome")).await;
    retry_clockless_and_expiring(&s, &tenant("retry-mixed")).await;
}

/// A capture played later than now, then a live sender's retry within its day.
async fn replay_ahead_of_the_clock<S: Store>(store: &S, tenant: &str) {
    let who = sender(tenant);
    let body = lines(3);
    send(store, &who, &body).await.unwrap();
    // The capture's requests carry receipt times a day and an hour ahead of the server's clock.
    let played = lines(2);
    otlp_http::ingest(store, &who, Signal::Logs, &played, otlp::decode(Signal::Logs, &played).unwrap(), otlp_http::now_ns() + 25 * 3_600_000_000_000).await.unwrap();
    // The retry is answered from its receipt, not stored again.
    send(store, &who, &body).await.unwrap();
    assert_eq!(stored_lines(store, tenant).await, 5);
}

#[tokio::test]
async fn a_replay_ahead_of_the_clock_keeps_a_live_senders_receipts() {
    replay_ahead_of_the_clock(&MemoryStore::default(), "t-clock").await;
}

#[tokio::test]
async fn sql_a_replay_ahead_of_the_clock_keeps_a_live_senders_receipts() {
    let Some(store) = sql().await else { return };
    replay_ahead_of_the_clock(&store, &tenant("app-clock")).await;
}

async fn admit_old_point<S: Store>(store: &S, who: &Sender, at: u64) {
    common::send(store, who, Signal::Metrics, common::gauge_request(&[], "depth", &[(at, 1.0)])).await;
}

async fn visible_old_points<S: Store>(store: &S, who: &Sender, at: u64) -> usize {
    let read = infr_server::store::PointsRead { names: infr_server::api::name_forms("depth"),
        from_ns: at, to_ns: at, k: u64::MAX, ..Default::default() };
    store.read_points(&who.tenant, &read).await.unwrap().unwrap().iter().map(|stream| stream.values.len()).sum()
}

#[tokio::test]
async fn shortening_retention_hides_an_already_published_line_in_memory() {
    let store = MemoryStore::default();
    let who = sender("t-retention");
    let now = otlp_http::now_ns();
    let metric_sender = sender(&format!("{}-metrics", who.tenant));
    admit_old_point(&store, &metric_sender, now - 3 * DAY).await;
    assert_eq!(visible_old_points(&store, &metric_sender, now - 3 * DAY).await, 1);
    send_at(&store, &who, &logs_at(&[now - 3 * DAY, now]), now).await;
    assert_eq!(read_logs(&store, &who.tenant).await.len(), 2);
    store.set_app_retention(infr_server::store::Retention::parse("logs=2,metrics=2").unwrap());
    assert_eq!(logs(read_logs(&store, &who.tenant).await).iter().map(|l| l.time_ns).collect::<Vec<_>>(), [now]);
    let k = store.published(&who.tenant).await.unwrap();
    store.set_app_retention(infr_server::store::Retention::default());
    assert_eq!(visible_old_points(&store, &metric_sender, now - 3 * DAY).await, 0, "widening retention keeps old metric samples hidden");
    send_at(&store, &who, &logs_at(&[now - 4 * DAY]), now).await;
    assert_eq!(store.read_app(&who.tenant, Stream::AppLogs, k, 0, u64::MAX).await.unwrap().len(), 1);
    assert_eq!(read_logs(&store, &who.tenant).await.len(), 2, "a newly admitted old line is visible alongside the survivor");
}

#[tokio::test]
async fn sql_past_retention_is_invisible_before_a_merge_and_gone_after() {
    let Some(env) = common::sql_env() else { return };
    // A ClickHouse of its own is paired with a PostgreSQL of its own: a pair is prepared together.
    let pair = pair::TestDatabase::new(&env).await;
    let db = &pair.name;
    let http = reqwest::Client::new();
    let admin = async |sql: String| {
        http.post(&env.clickhouse).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &env.password)
            .body(sql).send().await.unwrap().error_for_status().unwrap().text().await.unwrap()
    };
    admin(format!("CREATE DATABASE {db}")).await;
    let mut url = reqwest::Url::parse(&env.clickhouse).unwrap();
    url.set_query(None);
    url.query_pairs_mut().append_pair("database", db).append_pair("mutations_sync", "1");
    let store = SqlStore::open(url.as_str(), &env.password, pair.url.as_str(), true).await.unwrap();
    let t = tenant("app-retention");
    let who = sender(&t);
    let now = otlp_http::now_ns();
    let metric_sender = sender(&format!("{}-metrics", who.tenant));
    admit_old_point(&store, &metric_sender, now - 3 * DAY).await;
    assert_eq!(visible_old_points(&store, &metric_sender, now - 3 * DAY).await, 1);
    store.set_app_retention(infr_server::store::Retention::default()).await.unwrap();
    // Even a client that waits for mutations must get the new read rule while merges are held.
    admin(format!("SYSTEM STOP MERGES {db}.app_logs")).await;
    // Three days ago both lines were within the old 14-day rule. Today their part is due for a
    // TTL merge by its recorded deadline. An ordinary compaction of a younger part can skip TTL.
    send_at(&store, &who, &logs_at(&[now - 15 * DAY, now - 3 * DAY]), now - 3 * DAY).await;
    send_at(&store, &who, &logs_at(&[now - 1_000]), now).await;
    assert_eq!(read_logs(&store, &t).await.len(), 2);
    let mutations = format!("SELECT count() FROM system.mutations WHERE database = '{db}' AND table = 'app_logs'");
    let before = admin(mutations.clone()).await;
    let short = infr_server::store::Retention::parse("logs=2,metrics=2").unwrap();
    let changed = tokio::time::timeout(std::time::Duration::from_secs(5), store.set_app_retention(short)).await;
    let visible = logs(read_logs(&store, &t).await);
    let stored = store.app_rows_stored(&t, Stream::AppLogs).await.unwrap();
    let after = admin(mutations).await;
    let k = store.published(&t).await.unwrap();
    // A restart finds the previous TTL. Widen it while the expired rows are still on disk.
    drop(store);
    let store = SqlStore::connect(url.as_str(), &env.password, pair.url.as_str()).await.unwrap();
    let on_restart = store.read_app(&t, Stream::AppLogs, k, 0, u64::MAX).await.unwrap().len();
    store.set_app_retention(infr_server::store::Retention::default()).await.unwrap();
    let before_merge = store.read_app(&t, Stream::AppLogs, k, 0, u64::MAX).await.unwrap().len();
    assert_eq!(visible_old_points(&store, &metric_sender, now - 3 * DAY).await, 0, "widening retention keeps old metric samples hidden");
    send_at(&store, &who, &logs_at(&[now - 4 * DAY]), now).await;
    let sources = store.app_sources(&t, 0, now, store.published(&t).await.unwrap()).await.unwrap().unwrap();
    admin(format!("SYSTEM START MERGES {db}.app_logs")).await;
    // Merged: gone, and lengthening retention again brings nothing back.
    store.merge_app_tables().await.unwrap();
    store.set_app_retention(infr_server::store::Retention::default()).await.unwrap();
    let remaining = read_logs(&store, &t).await.len();
    admin(format!("RENAME TABLE {db}.app_logs TO {db}.saved_logs")).await;
    let rejected = store.set_app_retention(short).await;
    let retention = store.app_retention();
    admin(format!("DROP DATABASE {db} SYNC")).await;
    drop(store);
    pair.remove().await;
    changed.expect("a retention change waited for a part rewrite").unwrap();
    assert_eq!(visible.iter().map(|l| l.time_ns).collect::<Vec<_>>(), [now - 1_000]);
    assert_eq!(stored, 3, "the expired lines are hidden before their parts change");
    assert_eq!(before, after, "changing the TTL must not queue a rewrite");
    assert_eq!(on_restart, 1, "a reader reopens under the persisted short policy");
    assert_eq!(before_merge, 1, "lengthening retention before cleanup cannot bring a line back at its original K");
    assert_eq!(sources.iter().map(|s| s.rows).sum::<u64>(), 2, "the source projection counts the survivor and a new backdated line");
    assert_eq!(remaining, 2, "the same two lines survive the merge");
    assert!(matches!(rejected, Err(infr_server::store::StoreError::Unavailable(why)) if why.contains("UNKNOWN_TABLE")));
    assert_eq!(retention, infr_server::store::Retention::default(), "only accepted retention is published");
}

async fn send_at<S: Store>(store: &S, who: &Sender, body: &[u8], at: u64) {
    otlp_http::ingest(store, who, Signal::Logs, body, otlp::decode(Signal::Logs, body).unwrap(), at).await.unwrap();
}

//! The generator's evidence, read through `GET /v1/projects/{name}/generated` on
//! the memory store, and on the real store where the databases are configured.
//!
//! What a project sent is read by its membership as the app questions read it: another project's
//! source, or an outsider's, is never read. Each kind of evidence is what was measured, or absent;
//! idle evidence is recorded with its numbers; a refused or cut answer makes the evidence
//! incomplete, with its words; and a held K gives the same evidence after more rows arrive.
//!
//! `tests/evidence/shop.evidence.json` is the shop's evidence as the memory store reads it, kept
//! for the writer's tests to compare shapes with: `INFR_BLESS=1` writes it again.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask, make_project, send, sender_of, wall};
use infr_server::generate::evidence::{DurationField, DurationUnit, Evidence, PartIs, PartSeen, SpansSeen};
use infr_server::otlp::Signal;
use infr_server::store::{Registry, Sender, Store};
use infr_server::store_memory::MemoryStore;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
use prost::Message;
use serde_json::{Value, json};

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

/// The whole answer of `GET …/generated` with this query, answered 200.
async fn generated(app: &Router, project: &str, query: &str) -> Value {
    let a = ask(app, "GET", &format!("/v1/projects/{project}/generated?{query}"), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{project}?{query}: {}", a.text);
    a.json()
}

/// The evidence of a project over the test hosts' five minutes, at the K given or the newest.
async fn evidence(app: &Router, project: &str, k: Option<u64>) -> Evidence {
    evidence_over(app, project, (wall(0), wall(300)), k).await
}

async fn evidence_over(app: &Router, project: &str, (from, to): (u64, u64), k: Option<u64>) -> Evidence {
    let k = k.map(|k| format!("&k={k}")).unwrap_or_default();
    let a = generated(app, project, &format!("from={from}&to={to}{k}")).await;
    // Every field is one of the evidence's, so a fixture made from it is read back whole.
    serde_json::from_value(a["evidence"].clone()).unwrap_or_else(|e| panic!("{e}: {a}"))
}

fn part<'a>(e: &'a Evidence, id: &str) -> &'a PartSeen {
    e.parts.iter().find(|p| p.id == id).unwrap_or_else(|| panic!("no part {id}: {e:?}"))
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::StringValue(v.into())) }), ..Default::default() }
}

/// Lines of one source, each at its time, with its attributes and event name.
fn lines(resource: &[(&str, &str)], lines: &[(u64, Vec<(&str, String)>, &str)]) -> Vec<u8> {
    let log_records = lines
        .iter()
        .map(|(t, attrs, event)| LogRecord { time_unix_nano: *t, observed_time_unix_nano: *t, severity_text: "INFO".into(), event_name: event.to_string(), body: Some(AnyValue { value: Some(Any::StringValue("a line".into())) }), attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() })
        .collect();
    ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: common::resource_of(resource), scope_logs: vec![ScopeLogs { log_records, ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

/// A cumulative counter of one source, one stream for each label set, each rising by its own
/// amount, a point every 5 s from 40 s: `(labels, rises)`.
fn counters(resource: &[(&str, &str)], name: &str, streams: &[(Vec<(&str, String)>, u64)]) -> Vec<u8> {
    let data_points = streams
        .iter()
        .flat_map(|(labels, rises)| (0..=*rises).map(move |i| NumberDataPoint { attributes: labels.iter().map(|(k, v)| kv(k, v)).collect(), start_time_unix_nano: wall(30), time_unix_nano: wall(40 + i * 5), value: Some(number_data_point::Value::AsDouble(i as f64)), ..Default::default() }))
        .collect();
    let metric = Metric { name: name.into(), data: Some(Data::Sum(Sum { data_points, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() };
    ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: common::resource_of(resource), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

fn route(route: &str) -> Vec<(&'static str, String)> {
    vec![("http.route", route.to_string()), ("http.response.status_code", "200".to_string())]
}

/// `n` traces of one span each, from 40 s.
async fn traces<S: Store>(store: &S, sender: &Sender, resource: &[(&str, &str)], first: u64, n: u64) {
    for i in 0..n {
        let id = format!("{:032x}", first + i);
        send(store, sender, Signal::Traces, common::spans_request(resource, &id, &[(1, None, wall(40 + i * 5), 20_000_000)])).await;
    }
}

// ---- The shop: an HTTP part, a counter-only part, and an outsider sending as the first. ----

const SHOP: &str = r#"{ "schema": "infrensic.project/1", "name": "shop", "title": "Shop", "parts": [
  { "id": "api", "source": { "service.name": "api" } },
  { "id": "worker", "source": { "service.name": "worker" } },
  { "id": "stage", "title": "Stage" } ], "landing": "overview" }"#;

/// The shop's token sends, from 40 s to 200 s:
/// - `api`: `http_server_requests_total` of /api/orders (rising 8), /healthz (5) and /metrics (3);
///   a counter of requests by method, with no route; `http_server_request_duration_seconds`,
///   100 observations, 95 of them from 0.1 to 0.5 s; 12 lines with `duration_ms`, `http.route`
///   and three client addresses; 12 traces, of which a reading asks 10: at least 10;
/// - `worker`: `http_requests_total` rising 4; a client's counter and histogram of the calls it
///   makes; 3 lines whose `duration_ms` is text; 9 traces.
///
/// An outsider, of no project, sends as `api` too: a counter of /admin rising 50, 20 lines and 5
/// traces. None of it is the shop's.
async fn shop<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    let app = app(store, tenant);
    make_project(&app, SHOP).await;
    let own = sender_of(&**store, tenant, "shop-in", 0x7001, "", Some("shop")).await;
    let outsider = sender_of(&**store, tenant, "loose", 0x7002, "", None).await;
    let api = [("service.name", "api")];
    let worker = [("service.name", "worker")];
    send(&**store, &own, Signal::Metrics, counters(&api, "http_server_requests_total", &[(route("/api/orders"), 8), (route("/healthz"), 5), (route("/metrics"), 3)])).await;
    send(&**store, &own, Signal::Metrics, counters(&api, "http_requests_by_method_total", &[(vec![("method", "GET".to_string())], 40)])).await;
    send(&**store, &own, Signal::Metrics, common::histogram_request(&api, "http_server_request_duration_seconds", &common::BOUNDS, wall(30), &[(wall(40), vec![0; 6]), (wall(200), vec![0, 95, 5, 0, 0, 0])])).await;
    let api_lines: Vec<(u64, Vec<(&str, String)>, &str)> = (0..12).map(|i| (wall(40 + i * 10), vec![("duration_ms", format!("{}", 10 + i)), ("http.route", "/api/orders".to_string()), ("client.address", format!("203.0.113.{}", i % 3))], "request")).collect();
    send(&**store, &own, Signal::Logs, lines(&api, &api_lines)).await;
    traces(&**store, &own, &api, 0x100, 12).await;
    send(&**store, &own, Signal::Metrics, counters(&worker, "http_requests_total", &[(vec![("route", "/jobs".to_string()), ("status_code", "200".to_string())], 4)])).await;
    // The calls it makes, which are not its own requests.
    send(&**store, &own, Signal::Metrics, counters(&worker, "http_client_requests_total", &[(vec![("route", "/upstream".to_string()), ("status_code", "200".to_string())], 30)])).await;
    send(&**store, &own, Signal::Metrics, common::histogram_request(&worker, "http_client_request_duration_seconds", &common::BOUNDS, wall(30), &[(wall(40), vec![0; 6]), (wall(200), vec![0, 95, 5, 0, 0, 0])])).await;
    send(&**store, &own, Signal::Logs, lines(&worker, &(0..3).map(|i| (wall(50 + i * 10), vec![("duration_ms", "fast".to_string())], "job")).collect::<Vec<_>>())).await;
    traces(&**store, &own, &worker, 0x200, 9).await;
    send(&**store, &outsider, Signal::Metrics, counters(&api, "http_server_requests_total", &[(route("/admin"), 50)])).await;
    send(&**store, &outsider, Signal::Logs, lines(&api, &(0..20).map(|i| (wall(45 + i * 5), vec![("duration_ms", "999".to_string()), ("http.route", "/admin".to_string())], "request")).collect::<Vec<_>>())).await;
    traces(&**store, &outsider, &api, 0x300, 5).await;
    app
}

fn near(got: f64, want: f64) -> bool {
    (got - want).abs() < 1e-9
}

/// The kept example of the reader's output.
fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/evidence/shop.evidence.json")
}

async fn shop_evidence<S: Store + Registry>(store: Arc<S>, tenant: &str, memory: bool) {
    let app = shop(&store, tenant).await;
    let e = evidence(&app, "shop", None).await;
    // Whole: the api's twelve traces, cut at the ten a reading asks, are "at least ten", and said so.
    assert!(e.complete, "{:?}", e.said);
    assert_eq!(e.said, ["the traces of part api were cut at 10: it sent at least 10, and a reading asks no more than 10"]);
    assert_eq!((e.project.as_str(), e.project_version, e.from_ns, e.to_ns), ("shop", 1, wall(0), wall(300)));
    assert!(e.edges.is_empty());
    let ids: Vec<(&str, PartIs)> = e.parts.iter().map(|p| (p.id.as_str(), p.is)).collect();
    assert_eq!(ids, [("api", PartIs::Source), ("worker", PartIs::Source), ("stage", PartIs::None)], "every part, in the document's order");

    // An HTTP counter, with its keys, its routes and its health routes, and none of the outsider's.
    let api = part(&e, "api");
    assert_eq!(api.state, None, "a source has no state on the map");
    assert_eq!(api.counters.len(), 1, "a counter with no route label is not an HTTP counter: {:?}", api.counters);
    let c = &api.counters[0];
    assert_eq!((c.name.as_str(), c.route_key.as_deref(), c.status_key.as_deref()), ("http_server_requests_total", Some("http.route"), Some("http.response.status_code")));
    assert_eq!(c.routes, ["/api/orders", "/healthz", "/metrics"], "the outsider's /admin is not the shop's");
    assert_eq!(c.health_routes, ["/healthz", "/metrics"]);
    assert!(near(c.increase, 16.0), "8 + 5 + 3, and not the outsider's 50: {c:?}");
    assert!(!c.idle());
    // A duration histogram, in seconds by its name, with its count and its p95.
    assert_eq!(api.histograms.len(), 1, "{:?}", api.histograms);
    let h = &api.histograms[0];
    assert_eq!((h.name.as_str(), h.unit, h.route_key.as_deref(), h.status_key.as_deref()), ("http_server_request_duration_seconds", DurationUnit::S, None, None));
    assert!(near(h.count, 100.0), "{h:?}");
    assert!(h.p95.is_some_and(|p| near(p, 0.5)), "{h:?}");
    // Its lines: 12, not the outsider's 20, with their duration, route, event name and clients.
    let logs = api.logs.as_ref().unwrap();
    assert_eq!(logs.lines, 12, "{logs:?}");
    assert_eq!(logs.duration_field, Some(DurationField { field: "attr.duration_ms".into(), unit: DurationUnit::Ms }));
    assert_eq!((logs.route_field.as_deref(), logs.event_name.as_deref()), (Some("attr.http.route"), Some("request")));
    let clients = api.clients.as_ref().unwrap();
    assert_eq!((clients.field.as_str(), clients.distinct, clients.geo_field.as_deref()), ("attr.client.address", 3, None), "no geo enricher wrote a country");
    assert_eq!(api.spans, Some(SpansSeen { traces: 10 }), "12 traces, asked with a limit of 10: at least 10, as said above");

    // A counter-only part: no histogram, and a text `duration_ms` is no duration field. Its
    // counter of 4 and its 9 traces are idle, and recorded as idle.
    let worker = part(&e, "worker");
    assert!(worker.histograms.is_empty(), "a client's durations are not the part's: {worker:?}");
    assert_eq!(worker.counters.len(), 1, "a client's requests are not the part's: {worker:?}");
    assert_eq!(worker.logs.as_ref().map(|l| (l.lines, l.duration_field.clone())), Some((3, None)), "{worker:?}");
    assert!(worker.counters[0].idle() && near(worker.counters[0].increase, 4.0), "{worker:?}");
    assert_eq!((worker.counters[0].route_key.as_deref(), worker.counters[0].status_key.as_deref()), (Some("route"), Some("status_code")));
    assert_eq!(worker.spans, Some(SpansSeen { traces: 9 }));
    assert!(worker.spans.as_ref().unwrap().idle() && worker.idle(), "9 traces, 3 lines and 4 requests are idle: {worker:?}");
    // A part with no counterpart reads nothing by itself.
    let stage = part(&e, "stage");
    assert!(stage.idle() && stage.logs.is_none() && stage.counters.is_empty(), "{stage:?}");

    // The kept example: the memory store's reading. It is read back as evidence, and is this
    // reading but for its K, which is the store's own.
    if memory && std::env::var("INFR_BLESS").is_ok_and(|v| v == "1") {
        std::fs::write(fixture_path(), serde_json::to_string_pretty(&e).unwrap() + "\n").unwrap();
    }
    let file = std::fs::read_to_string(fixture_path()).expect("tests/evidence/shop.evidence.json is kept: INFR_BLESS=1 writes it");
    let kept: Evidence = serde_json::from_str(&file).unwrap();
    assert_eq!(Evidence { k: e.k, ..kept }, e, "the kept example is this reading: INFR_BLESS=1 writes it again");
}

#[tokio::test]
async fn an_http_counter_a_counter_only_part_nine_traces_and_at_least_ten() {
    shop_evidence(Arc::new(MemoryStore::default()), &tenant("t-shop"), true).await;
}

#[tokio::test]
async fn sql_an_http_counter_a_counter_only_part_nine_traces_and_at_least_ten() {
    let Some(store) = common::sql_store().await else { return };
    shop_evidence(Arc::new(store), &tenant("t-shop"), false).await;
}

// ---- Fields of lines: a duration by its name and share, and the enricher's client field. ----

const FIELDS: &str = r#"{ "schema": "infrensic.project/1", "name": "fields", "title": "Fields", "parts": [
  { "id": "web", "source": { "service.name": "web" } },
  { "id": "app", "source": { "service.name": "app" } } ], "landing": "overview",
  "enrichers": [{ "kind": "geo", "fields": ["attr.peer", "attr.client.address"] }] }"#;

async fn fields<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, FIELDS).await;
    let own = sender_of(&*store, tenant, "fields-in", 0x7101, "", Some("fields")).await;
    // web: `request_time` is a number in 9 lines of 10, and the route is only a path.
    let mut web: Vec<(u64, Vec<(&str, String)>, &str)> = (0..9).map(|i| (wall(40 + i * 10), vec![("request_time", format!("0.0{i}")), ("path", "/p".to_string())], "access")).collect();
    web.push((wall(140), vec![("request_time", "-".to_string())], "access"));
    send(&*store, &own, Signal::Logs, lines(&[("service.name", "web")], &web)).await;
    // app: `elapsed_ms` is a number in 8 lines of 10; the enricher reads `peer` first, and wrote a country.
    let app_lines: Vec<(u64, Vec<(&str, String)>, &str)> = (0..10)
        .map(|i| {
            let elapsed = if i < 8 { format!("{i}") } else { "n/a".to_string() };
            (wall(40 + i * 10), vec![("elapsed_ms", elapsed), ("peer", format!("198.51.100.{}", i % 4)), ("client.address", "10.0.0.1".to_string()), ("geo.country.iso_code", "NL".to_string()), ("route", "/r".to_string())], "")
        })
        .collect();
    send(&*store, &own, Signal::Logs, lines(&[("service.name", "app")], &app_lines)).await;
    let e = evidence(&app, "fields", None).await;
    assert!(e.complete, "{:?}", e.said);
    let web = part(&e, "web").logs.clone().unwrap();
    assert_eq!((web.lines, web.duration_field, web.route_field, web.event_name.as_deref()), (10, Some(DurationField { field: "attr.request_time".into(), unit: DurationUnit::S }), None, Some("access")));
    let app_part = part(&e, "app");
    let logs = app_part.logs.clone().unwrap();
    assert_eq!((logs.lines, logs.duration_field, logs.route_field.as_deref()), (10, None, Some("attr.route")), "8 of 10 is not 90%");
    let clients = app_part.clients.clone().unwrap();
    assert_eq!((clients.field.as_str(), clients.distinct, clients.geo_field.as_deref()), ("attr.peer", 4, Some("attr.geo.country.iso_code")), "the enricher's first field, before client.address");
}

#[tokio::test]
async fn a_duration_field_by_name_and_share_and_the_client_field_by_the_enricher() {
    fields(Arc::new(MemoryStore::default()), &tenant("t-fields")).await;
}

#[tokio::test]
async fn sql_a_duration_field_by_name_and_share_and_the_client_field_by_the_enricher() {
    let Some(store) = common::sql_store().await else { return };
    fields(Arc::new(store), &tenant("t-fields")).await;
}

// ---- What the generated queries count, asked of the store. ----

/// A document's log-stats query asked of `/v1/app/logs/stats` over the window, as the page asks
/// it: each list as a pair for each item.
async fn asked_stats(app: &Router, project: &str, q: &Value, (from, to): (u64, u64)) -> Value {
    let mut pairs: Vec<(String, String)> = vec![("project".into(), project.into()), ("from".into(), from.to_string()), ("to".into(), to.to_string())];
    for (key, v) in q.as_object().unwrap().iter().filter(|(k, _)| !["id", "kind"].contains(&k.as_str())) {
        match v {
            Value::Array(items) => pairs.extend(items.iter().map(|i| (key.clone(), i.as_str().unwrap().to_string()))),
            Value::String(s) => pairs.push((key.clone(), s.clone())),
            other => pairs.push((key.clone(), other.to_string())),
        }
    }
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
    let a = ask(app, "GET", &format!("/v1/app/logs/stats?{query}"), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{query}: {}", a.text);
    a.json()["groups"][0]["values"].clone()
}

#[tokio::test]
async fn a_request_count_is_of_every_request_line_and_finding_a_duration_does_not_change_it() {
    // 100 lines that name a route, 10 of them with a numeric duration_ms.
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-timed");
    let app = app(&store, &t);
    make_project(&app, r#"{ "schema": "infrensic.project/1", "name": "timed", "title": "Timed", "parts": [
      { "id": "web", "source": { "service.name": "web" } }, { "id": "people" } ], "landing": "overview" }"#).await;
    let own = sender_of(&*store, &t, "timed-in", 0x7801, "", Some("timed")).await;
    let all: Vec<(u64, Vec<(&str, String)>, &str)> = (0..100u64)
        .map(|i| {
            let mut attrs = vec![("http.route", "/a".to_string()), ("client.address", format!("203.0.113.{}", i % 5))];
            if i < 10 {
                attrs.push(("duration_ms", format!("{}", 10 + i)));
            }
            (wall(40) + i * 1_000_000_000, attrs, "request")
        })
        .collect();
    send(&*store, &own, Signal::Logs, lines(&[("service.name", "web")], &all)).await;
    let window = (wall(0), wall(300));
    let a = generated(&app, "timed", &format!("from={}&to={}", window.0, window.1)).await;
    let e: Evidence = serde_json::from_value(a["evidence"].clone()).unwrap();
    assert_eq!(part(&e, "web").logs.as_ref().and_then(|l| l.duration_field.clone()), Some(DurationField { field: "attr.duration_ms".into(), unit: DurationUnit::Ms }), "a duration field was found");
    let doc = &a["document"];
    let flow = doc["panels"].as_array().unwrap().iter().find(|p| p["id"] == "flow").unwrap_or_else(|| panic!("{doc}"));
    let query = |id: &str| flow["queries"].as_array().unwrap().iter().find(|q| q["id"] == id).unwrap_or_else(|| panic!("no {id}: {flow}")).clone();
    let web = flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "web").unwrap();
    let (count, p95) = (&web["figures"][0], &web["figures"][1]);
    assert_eq!((count["label"].as_str(), p95["label"].as_str()), (Some("requests, over the range"), Some("p95 over the range")), "{web}");
    // The count is of every request line; the p95 of the ten that are timed.
    let counted = asked_stats(&app, "timed", &query(count["value"]["query"].as_str().unwrap()), window).await;
    assert_eq!(counted["count"], 100, "{counted}");
    let timed = asked_stats(&app, "timed", &query(p95["value"]["query"].as_str().unwrap()), window).await;
    assert!(timed["quantile:attr.duration_ms:0.95"].as_f64().is_some_and(|v| (10.0..=19.0).contains(&v)), "{timed}");
    // The edge from the outside counts the request lines that name a client address: all 100.
    let edge = &flow["options"]["edges"][0];
    assert_eq!((edge["from_part"].as_str(), edge["to_part"].as_str()), (Some("people"), Some("web")), "{flow}");
    let addressed = asked_stats(&app, "timed", &query(edge["rate"]["value"]["query"].as_str().unwrap()), window).await;
    assert_eq!(addressed["count"], 100, "{addressed}");
}

// ---- Whose sources: another project's, a shared one, and clusters named alike. ----

/// Projects p and q each have a part web; p also has pg, a source of any sender, which q has
/// too. p's token sends web: 7 lines and requests rising 7; q's token sends web: 30 lines and
/// requests rising 30; an outsider sends web: 20 lines, and postgres: 2 lines.
async fn whose<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    for name in ["p", "q"] {
        let doc = json!({ "schema": "infrensic.project/1", "name": name, "title": name, "parts": [
            { "id": "web", "source": { "service.name": "web" } },
            { "id": "pg", "source": { "service.name": "postgres" }, "from_any_sender": true } ], "landing": "overview" });
        make_project(&app, &doc.to_string()).await;
    }
    let p = sender_of(&*store, tenant, "p-in", 0x7201, "", Some("p")).await;
    let q = sender_of(&*store, tenant, "q-in", 0x7202, "", Some("q")).await;
    let loose = sender_of(&*store, tenant, "loose", 0x7203, "", None).await;
    let web = [("service.name", "web")];
    let some = |n: u64, route: &str| (0..n).map(|i| (wall(40 + i * 5), vec![("http.route", route.to_string())], "")).collect::<Vec<_>>();
    send(&*store, &p, Signal::Logs, lines(&web, &some(7, "/p"))).await;
    send(&*store, &p, Signal::Metrics, counters(&web, "http_requests_total", &[(vec![("route", "/p".to_string()), ("code", "200".to_string())], 7)])).await;
    send(&*store, &q, Signal::Logs, lines(&web, &some(30, "/q"))).await;
    send(&*store, &q, Signal::Metrics, counters(&web, "http_requests_total", &[(vec![("route", "/q".to_string()), ("code", "200".to_string())], 30)])).await;
    send(&*store, &loose, Signal::Logs, lines(&web, &some(20, "/loose"))).await;
    send(&*store, &loose, Signal::Logs, lines(&[("service.name", "postgres")], &some(2, "/"))).await;

    let (ep, eq) = (evidence(&app, "p", None).await, evidence(&app, "q", None).await);
    assert!(ep.complete && eq.complete, "{:?} {:?}", ep.said, eq.said);
    for (e, lines, requests, route) in [(&ep, 7, 7.0, "/p"), (&eq, 30, 30.0, "/q")] {
        let web = part(e, "web");
        assert_eq!(web.logs.as_ref().map(|l| l.lines), Some(lines), "{}'s own lines, not the other's nor the outsider's: {web:?}", e.project);
        assert_eq!(web.counters.len(), 1, "{web:?}");
        assert!(near(web.counters[0].increase, requests) && web.counters[0].routes == [route], "{}: {web:?}", e.project);
        assert_eq!(web.counters[0].status_key.as_deref(), Some("code"));
        // The shared source is read by each project that takes it from any sender: 2 lines, idle.
        let pg = part(e, "pg");
        assert_eq!(pg.logs.as_ref().map(|l| l.lines), Some(2), "{}: {pg:?}", e.project);
        assert!(pg.idle(), "{pg:?}");
    }

    // An hour later, the shared source is quiet: a part of two projects with no rows in the
    // window. It is idle, with nothing seen, in each.
    for name in ["p", "q"] {
        let e = evidence_over(&app, name, (wall(400), wall(700)), None).await;
        assert!(e.complete, "{:?}", e.said);
        let pg = part(&e, "pg");
        assert_eq!((pg.is, pg.idle()), (PartIs::Source, true), "{pg:?}");
        assert!(pg.logs.is_none() && pg.counters.is_empty() && pg.spans.is_none() && pg.clients.is_none(), "nothing, never zeros: {pg:?}");
    }
}

#[tokio::test]
async fn another_projects_source_is_never_read_and_a_shared_one_is_each_ones() {
    whose(Arc::new(MemoryStore::default()), &tenant("t-whose")).await;
}

#[tokio::test]
async fn sql_another_projects_source_is_never_read_and_a_shared_one_is_each_ones() {
    let Some(store) = common::sql_store().await else { return };
    whose(Arc::new(store), &tenant("t-whose")).await;
}

/// Projects c and d both name clusters a (host 1) and b (host 2), and their part backend is
/// cluster a's; senders scoped to a and b send 3 and 4 lines of backend-1. Then projects p, q
/// and r each name a cluster prod, p and r with host 1, q with host 2: two clusters with one
/// name. Their tokens send 3 and 4 lines of backend-1.
async fn clusters<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    common::two_clusters(&store, tenant).await;
    let app = app(&store, tenant);
    for name in ["c", "d"] {
        let e = evidence(&app, name, None).await;
        assert!(e.complete, "{name}: {:?}", e.said);
        let backend = part(&e, "backend");
        assert_eq!((backend.is, backend.state.as_deref()), (PartIs::Workload, Some("running")), "{name}: {backend:?}");
        assert_eq!(backend.logs.as_ref().map(|l| l.lines), Some(3), "{name} reads cluster a's sender only: {backend:?}");
    }
    let other = format!("{tenant}-prod");
    let h1 = common::host_one(&*store, &other).await.producer;
    let h2 = common::pod_host(&*store, &other, 2, "backend-1", "backend", 'd').await;
    let app = self::app(&store, &other);
    for (name, host) in [("p", h1), ("q", h2), ("r", h1)] {
        let project = json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": [{ "name": "prod", "producers": [host.to_string()] }], "parts": [
            { "id": "backend", "workload": { "authority": "cluster:prod", "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" });
        make_project(&app, &project.to_string()).await;
    }
    let p = sender_of(&*store, &other, "p-prod", 0x7401, "cluster:prod", Some("p")).await;
    let q = sender_of(&*store, &other, "q-prod", 0x7402, "cluster:prod", Some("q")).await;
    send(&*store, &p, Signal::Logs, common::pod_lines("backend-1", "api", 3)).await;
    send(&*store, &q, Signal::Logs, common::pod_lines("backend-1", "api", 4)).await;
    for (name, lines) in [("p", 3), ("q", 4), ("r", 3)] {
        let e = evidence(&app, name, None).await;
        assert!(e.complete, "{name}: {:?}", e.said);
        assert_eq!(part(&e, "backend").logs.as_ref().map(|l| l.lines), Some(lines), "{name}'s backend is its own cluster prod's: {e:?}");
    }
}

#[tokio::test]
async fn two_projects_naming_one_cluster_and_one_name_for_two() {
    clusters(Arc::new(MemoryStore::default()), &tenant("t-clusters")).await;
}

#[tokio::test]
async fn sql_two_projects_naming_one_cluster_and_one_name_for_two() {
    let Some(store) = common::sql_store().await else { return };
    clusters(Arc::new(store), &tenant("t-clusters")).await;
}

// ---- Incomplete: refused, cut, and past the questions a reading may ask. ----

#[tokio::test]
async fn a_refused_read_and_a_cut_answer_make_it_incomplete_in_words() {
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-refused");
    common::two_clusters(&store, &t).await;
    let app = app(&store, &t);
    // The map's read of the hosts' records fails, once.
    store.fail_next(infr_server::store_memory::Fault::ReadRanges);
    let e = evidence(&app, "c", None).await;
    assert!(!e.complete);
    assert_eq!(e.said, ["asking for the project's map at the window's end was refused: the database could not answer this question now: it is asked again at the next refresh"]);
    let backend = part(&e, "backend");
    assert_eq!(backend.state, None, "a state that was not read is absent: {backend:?}");
    assert_eq!(backend.logs.as_ref().map(|l| l.lines), Some(3), "what was answered is kept");

    // A counter of 101 routes: its routes are cut at 100.
    make_project(&app, SHOP).await;
    let own = sender_of(&*store, &t, "shop-in", 0x7501, "", Some("shop")).await;
    let streams: Vec<(Vec<(&str, String)>, u64)> = (0..101).map(|i| (route(&format!("/r{i:03}")), 1)).collect();
    send(&*store, &own, Signal::Metrics, counters(&[("service.name", "api")], "http_server_requests_total", &streams)).await;
    let e = evidence(&app, "shop", None).await;
    assert!(!e.complete);
    assert_eq!(e.said, ["the routes of http_server_requests_total of part api were cut at 100: its health routes may be among the rest"]);
    let a = generated(&app, "shop", &format!("from={}&to={}", wall(0), wall(300))).await;
    assert!(a["document"].is_null(), "nothing is written from incomplete evidence: {a}");
}

#[tokio::test]
async fn past_sixty_questions_nothing_more_is_asked() {
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-many");
    let app = app(&store, &t);
    // 31 parts, each with lines: the sources, then each part's newest lines and their count, 63 questions.
    let parts: Vec<Value> = (0..31).map(|i| json!({ "id": format!("p{i}"), "source": { "service.name": format!("s{i}") } })).collect();
    make_project(&app, &json!({ "schema": "infrensic.project/1", "name": "many", "title": "Many", "parts": parts, "landing": "overview" }).to_string()).await;
    let own = sender_of(&*store, &t, "many-in", 0x7601, "", Some("many")).await;
    for i in 0..31 {
        send(&*store, &own, Signal::Logs, lines(&[("service.name", &format!("s{i}"))], &[(wall(50), vec![], "")])).await;
    }
    let e = evidence(&app, "many", None).await;
    assert!(!e.complete);
    assert_eq!(e.said, ["the reading stopped before asking for the count of the lines of part p29: it asks at most 60 questions, and this project needs more"]);
    assert!(e.parts[28].logs.is_some() && e.parts[29].logs.is_none() && e.parts[30].logs.is_none(), "{:?}", &e.parts[28..]);
}

// ---- A held K, and the route itself. ----

async fn held<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = shop(&store, tenant).await;
    let first = generated(&app, "shop", &format!("from={}&to={}", wall(0), wall(300))).await;
    let k = first["k"].as_u64().unwrap();
    let before: Evidence = serde_json::from_value(first["evidence"].clone()).unwrap();
    assert_eq!(before.k, k);
    // More rows of the window arrive: lines, requests and traces of the shop's api.
    let own = Sender { tenant: tenant.into(), name: "shop-in".into(), id: infr_model::v2::Id128(0x7001), scope: String::new(), project: Some("shop".into()) };
    let api = [("service.name", "api")];
    send(&*store, &own, Signal::Logs, lines(&api, &(0..30).map(|i| (wall(60 + i), vec![("duration_ms", "5".to_string())], "request")).collect::<Vec<_>>())).await;
    send(&*store, &own, Signal::Metrics, counters(&api, "http_server_requests_total", &[(route("/api/late"), 6)])).await;
    assert_eq!(evidence(&app, "shop", Some(k)).await, before, "at the held K, the same evidence");
    let after = evidence(&app, "shop", None).await;
    assert!(after.k > k, "{after:?}");
    assert_eq!(part(&after, "api").logs.as_ref().map(|l| l.lines), Some(42), "at the newest K, the rows that came");
}

#[tokio::test]
async fn the_same_evidence_at_a_held_k_after_more_rows_arrive() {
    held(Arc::new(MemoryStore::default()), &tenant("t-held")).await;
}

#[tokio::test]
async fn sql_the_same_evidence_at_a_held_k_after_more_rows_arrive() {
    let Some(store) = common::sql_store().await else { return };
    held(Arc::new(store), &tenant("t-held")).await;
}

#[tokio::test]
async fn the_route_reads_the_hour_before_v_and_writes_nothing() {
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-route");
    let app = app(&store, &t);
    make_project(&app, SHOP).await;
    let own = sender_of(&*store, &t, "shop-in", 0x7701, "", Some("shop")).await;
    // Twelve lines half a minute ago: V, by telemetry's clock, is 10 s before now.
    let now = infr_server::otlp_http::now_ns();
    send(&*store, &own, Signal::Logs, lines(&[("service.name", "api")], &(0..12).map(|i| (now - 30_000_000_000 - i * 1_000_000, vec![], "")).collect::<Vec<_>>())).await;
    let before = infr_server::otlp_http::now_ns();
    let a = generated(&app, "shop", "").await;
    let keys: Vec<&str> = a.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["document", "evidence", "from", "k", "project_version", "to"], "{a}");
    let (from, to) = (a["from"].as_u64().unwrap(), a["to"].as_u64().unwrap());
    assert_eq!(to - from, 3_600_000_000_000, "the hour before V");
    assert!(to <= infr_server::otlp_http::now_ns() && to + 60_000_000_000 > before, "V by telemetry's clock: {a}");
    assert_eq!(a["project_version"], 1);
    let e: Evidence = serde_json::from_value(a["evidence"].clone()).unwrap();
    assert_eq!((e.from_ns, e.to_ns, e.k), (from, to, a["k"].as_u64().unwrap()));
    assert_eq!(part(&e, "api").logs.as_ref().map(|l| l.lines), Some(12), "{e:?}");
    // It wrote nothing: the project and its landing are as they were.
    let state = ask(&app, "GET", "/v1/projects/shop/dashboards/overview", &[BEARER], "").await;
    assert_eq!(state.etag.as_deref(), Some("\"1\""), "{}", state.text);

    for (uri, status, words) in [
        ("/v1/projects/nope/generated", StatusCode::NOT_FOUND, "no project named nope"),
        ("/v1/projects/shop/generated?from=5", StatusCode::BAD_REQUEST, "give from and to together, or neither for the hour before V"),
        ("/v1/projects/shop/generated?from=9000000000&to=5", StatusCode::BAD_REQUEST, "to is not before from"),
        ("/v1/projects/shop/generated?k=x", StatusCode::BAD_REQUEST, "k takes a whole number, not x"),
        ("/v1/projects/shop/generated?k=5", StatusCode::BAD_REQUEST, "give from and to with k"),
        ("/v1/projects/shop/generated?part=api", StatusCode::BAD_REQUEST, "this route takes from, to and k, not part"),
    ] {
        let a = ask(&app, "GET", uri, &[BEARER], "").await;
        assert_eq!(a.status, status, "{uri}: {}", a.text);
        assert!(a.json()["error"].as_str().unwrap_or_default().contains(words), "{uri}: {}", a.text);
    }
    let a = ask(&app, "GET", "/v1/projects/shop/generated", &[], "").await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);

    // A window that begins before what retention keeps is not read whole: what is gone is not idle.
    let e = evidence_over(&app, "shop", (1_000_000_000, to), None).await;
    assert!(!e.complete);
    assert_eq!(e.said.len(), 3, "{:?}", e.said);
    assert!(e.said[0].starts_with("the window begins before the metric points that are kept, from "), "{:?}", e.said);
    assert!(e.said[1].contains("log lines") && e.said[2].contains("spans") && e.said[2].ends_with("those before are gone, and were not read"), "{:?}", e.said);
}

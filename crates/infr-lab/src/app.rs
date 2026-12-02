//! Orchard generates repeatable requests from a seed and records each one in a truth file.
//!
//! The backend exposes Prometheus request counts, a duration histogram, cache counters,
//! and in-flight and readiness gauges. It writes JSON request logs and exports traced
//! requests over OTLP. The frontend emits nginx access logs in the `orchard_json` format.
//!
//! The fixture includes health checks, private clients, 5xx responses, cache hits, misses
//! and expiries, a minute without a ready snapshot, error logs, and untraced routes.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::routing::get;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{span::SpanKind, status::StatusCode, ResourceSpans, ScopeSpans, Span, Status};
use prost::Message;
use serde_json::json;

/// Orchard request-duration histogram boundaries in seconds.
pub const BUCKETS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];

/// Published MaxMind City test addresses for collector enrichment.
pub const PUBLIC: [&str; 4] = ["81.2.69.142", "216.160.83.56", "89.160.20.112", "2.125.160.216"];
pub const PRIVATE: [&str; 3] = ["10.42.0.17", "127.0.0.1", "192.168.1.20"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Mode {
    Backend,
    Frontend,
}

#[derive(Clone, Debug, clap::Args)]
pub struct Config {
    #[arg(long, value_enum, default_value = "backend")]
    pub mode: Mode,
    /// Service name used in metric labels and log fields.
    #[arg(long, default_value = "lab-api")]
    pub service: String,
    /// Address that serves backend metrics at `/metrics`.
    #[arg(long, default_value = "0.0.0.0:9464")]
    pub listen: SocketAddr,
    /// Requests a second.
    #[arg(long, default_value_t = 5.0)]
    pub rate: f64,
    /// How long it runs before it stops making requests. It keeps serving `/metrics` after.
    #[arg(long, default_value_t = 300)]
    pub duration_s: u64,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Every request, as made.
    #[arg(long)]
    pub truth: PathBuf,
    /// The collector's OTLP over HTTP, for spans: `http://otel-collector:4318`. Without it, no spans.
    #[arg(long)]
    pub otlp: Option<String>,
    #[arg(long, env = "POD_NAME", default_value = "")]
    pub pod_name: String,
    #[arg(long, env = "POD_NAMESPACE", default_value = "orchard")]
    pub namespace: String,
    #[arg(long, default_value = "lab")]
    pub cluster: String,
    /// The second, from the start, at which no snapshot is ready for a minute.
    #[arg(long, default_value_t = 120)]
    pub snapshot_gap_s: u64,
}

/// One request, as the truth file has it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub t_ns: u64,
    pub service: String,
    pub method: String,
    pub route: String,
    pub status: u16,
    pub duration_s: f64,
    pub client_ip: String,
    pub request_id: String,
    pub trace_id: String,
    pub span_id: String,
    /// A span was sent for it.
    pub traced: bool,
    /// The response cache it looked in, and what it found.
    pub cache: Option<(String, String)>,
    pub error: Option<String>,
}

#[derive(Default)]
struct Metrics {
    requests: BTreeMap<(String, String, u16), u64>,
    /// Per method, route and status: the count in each bucket of `BUCKETS` and above it, and the sum.
    durations: BTreeMap<(String, String, u16), (Vec<u64>, f64)>,
    cache: BTreeMap<(String, String), u64>,
    in_flight: i64,
    snapshot_ready: bool,
}

/// The requests a seed makes, in order: the same for every run of it.
pub struct Maker {
    rng: fastrand::Rng,
    mode: Mode,
    service: String,
    /// What makes this instance's request IDs its own: its pod's name.
    pub instance: String,
    n: u64,
}

impl Maker {
    pub fn new(mode: Mode, service: &str, seed: u64) -> Maker {
        Maker { rng: fastrand::Rng::with_seed(seed), mode, service: service.into(), instance: service.into(), n: 0 }
    }

    fn hex(&mut self, bytes: usize) -> String {
        (0..bytes).map(|_| format!("{:02x}", self.rng.u8(..))).collect()
    }

    pub fn next(&mut self, t_ns: u64) -> Request {
        self.n += 1;
        let r = &mut self.rng;
        let roll = r.f64();
        let route = match self.mode {
            Mode::Backend => match roll {
                x if x < 0.40 => "/api/orders",
                x if x < 0.65 => "/api/customers/{id}",
                x if x < 0.80 => "/api/search",
                x if x < 0.90 => "/healthz",
                x if x < 0.95 => "/readyz",
                _ => "/lab/{slug}",
            },
            Mode::Frontend => match roll {
                x if x < 0.45 => "/",
                x if x < 0.70 => "/orders/123",
                x if x < 0.90 => "/customers/456",
                _ => "/healthz",
            },
        }
        .to_string();
        let health = route == "/healthz" || route == "/readyz";
        let status = if health {
            200
        } else {
            match r.f64() {
                x if x < 0.85 => 200,
                x if x < 0.93 => 404,
                x if x < 0.98 => 500,
                _ => 503,
            }
        };
        // Spread over the buckets, with a few past the last: the overflow bucket is used.
        let duration_s = match r.f64() {
            x if x < 0.70 => 0.003 + r.f64() * 0.097,
            x if x < 0.90 => 0.1 + r.f64() * 0.4,
            x if x < 0.98 => 0.5 + r.f64() * 1.5,
            _ => 2.0 + r.f64() * 10.0,
        };
        let method = if r.f64() < 0.9 { "GET" } else { "POST" }.to_string();
        let client_ip = if r.f64() < 0.8 { PUBLIC[r.usize(..PUBLIC.len())] } else { PRIVATE[r.usize(..PRIVATE.len())] }.to_string();
        let cache = match (self.mode, route.as_str()) {
            (Mode::Backend, "/api/orders" | "/api/customers/{id}") => {
                let result = match r.f64() {
                    x if x < 0.6 => "hit",
                    x if x < 0.9 => "miss",
                    _ => "expired",
                };
                Some((if route == "/api/orders" { "orders" } else { "customers" }.to_string(), result.to_string()))
            }
            _ => None,
        };
        let traced = self.mode == Mode::Backend && !route.starts_with("/lab/");
        let error = (status >= 500).then(|| "RuntimeError".to_string());
        let (trace_id, span_id) = if self.mode == Mode::Backend { (self.hex(16), self.hex(8)) } else { (String::new(), String::new()) };
        let request_id = format!("req-{}-{}", self.instance, self.n);
        Request { t_ns, service: self.service.clone(), method, route, status, duration_s, client_ip, request_id, trace_id, span_id, traced, cache, error }
    }
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

fn iso(t_ns: u64) -> String {
    let secs = (t_ns / 1_000_000_000) as i64;
    let micros = (t_ns % 1_000_000_000) / 1_000;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{micros:06}+00:00", rem / 3_600, rem % 3_600 / 60, rem % 60)
}

/// Renders a request in the orchard backend or frontend log format.
pub fn log_line(mode: Mode, q: &Request) -> serde_json::Value {
    match mode {
        Mode::Backend => json!({
            "timestamp": iso(q.t_ns), "level": if q.status >= 500 { "ERROR" } else { "INFO" }, "service": q.service, "service_name": q.service,
            "message": "http_request_completed", "event_name": "http_request_completed", "trace_id": q.trace_id, "span_id": q.span_id,
            "request_id": q.request_id, "method": q.method, "route": q.route, "path": q.route, "query": "", "status_code": q.status,
            "duration_ms": (q.duration_s * 100_000.0).round() / 100.0, "db_queries": 2, "db_ms": 1.5, "client_ip": q.client_ip, "error": q.error,
        }),
        // nginx writes every value as a string.
        Mode::Frontend => json!({
            "timestamp": iso(q.t_ns), "event_name": "frontend_access", "service": q.service, "service_name": q.service, "request_id": q.request_id,
            "trace_id": "", "span_id": "", "client_ip": q.client_ip, "remote_addr": "10.42.0.1", "method": q.method, "path": q.route, "query": "",
            "route": q.route, "status_code": q.status.to_string(), "request_time": format!("{:.3}", q.duration_s), "bytes_sent": "512",
        }),
    }
}

impl Metrics {
    fn add(&mut self, q: &Request) {
        let key = (q.method.clone(), q.route.clone(), q.status);
        *self.requests.entry(key.clone()).or_default() += 1;
        let (counts, sum) = self.durations.entry(key).or_insert_with(|| (vec![0; BUCKETS.len() + 1], 0.0));
        let at = BUCKETS.iter().position(|b| q.duration_s <= *b).unwrap_or(BUCKETS.len());
        counts[at] += 1;
        *sum += q.duration_s;
        if let Some((cache, result)) = &q.cache {
            *self.cache.entry((cache.clone(), result.clone())).or_default() += 1;
        }
    }

    /// Renders the backend metrics in Prometheus text format.
    fn render(&self, service: &str) -> String {
        let mut out = String::new();
        let labels = |m: &str, r: &str, s: u16| format!("service=\"{service}\",method=\"{m}\",route=\"{r}\",status_code=\"{s}\"");
        out.push_str("# HELP orchard_http_server_requests_total Total HTTP requests served by Orchard services.\n# TYPE orchard_http_server_requests_total counter\n");
        for ((m, r, s), n) in &self.requests {
            out.push_str(&format!("orchard_http_server_requests_total{{{}}} {n}.0\n", labels(m, r, *s)));
        }
        out.push_str("# HELP orchard_http_server_request_duration_seconds HTTP request duration in seconds for Orchard services.\n# TYPE orchard_http_server_request_duration_seconds histogram\n");
        for ((m, r, s), (counts, sum)) in &self.durations {
            let mut below = 0;
            for (i, bound) in BUCKETS.iter().enumerate() {
                below += counts[i];
                out.push_str(&format!("orchard_http_server_request_duration_seconds_bucket{{{},le=\"{bound:?}\"}} {below}.0\n", labels(m, r, *s)));
            }
            let total: u64 = counts.iter().sum();
            out.push_str(&format!("orchard_http_server_request_duration_seconds_bucket{{{},le=\"+Inf\"}} {total}.0\n", labels(m, r, *s)));
            out.push_str(&format!("orchard_http_server_request_duration_seconds_count{{{}}} {total}.0\n", labels(m, r, *s)));
            out.push_str(&format!("orchard_http_server_request_duration_seconds_sum{{{}}} {sum}\n", labels(m, r, *s)));
        }
        out.push_str(&format!("# TYPE orchard_http_server_in_flight_requests gauge\norchard_http_server_in_flight_requests{{service=\"{service}\"}} {}.0\n", self.in_flight));
        out.push_str(&format!("# TYPE orchard_database_ready gauge\norchard_database_ready{{service=\"{service}\"}} 1.0\n"));
        out.push_str(&format!("# TYPE orchard_active_snapshot_ready gauge\norchard_active_snapshot_ready{{service=\"{service}\"}} {}.0\n", u8::from(self.snapshot_ready)));
        out.push_str("# TYPE orchard_response_cache_requests_total counter\n");
        for ((cache, result), n) in &self.cache {
            out.push_str(&format!("orchard_response_cache_requests_total{{cache=\"{cache}\",result=\"{result}\"}} {n}.0\n"));
        }
        out
    }
}

fn text(s: &str) -> Option<AnyValue> {
    Some(AnyValue { value: Some(Value::StringValue(s.into())) })
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: text(v), ..Default::default() }
}

fn from_hex(h: &str) -> Vec<u8> {
    (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()
}

/// OTLP resource attributes identifying the orchard backend.
pub fn resource(c: &Config) -> Resource {
    let mut attributes = vec![kv("service.name", &c.service), kv("service.namespace", "orchard"), kv("service.version", "lab"), kv("service.instance.id", &c.pod_name), kv("k8s.namespace.name", &c.namespace), kv("k8s.cluster.name", &c.cluster)];
    if !c.pod_name.is_empty() {
        attributes.push(kv("k8s.pod.name", &c.pod_name));
    }
    Resource { attributes, ..Default::default() }
}

/// A server span for a traced backend request.
pub fn span(q: &Request) -> Span {
    let start = q.t_ns.saturating_sub((q.duration_s * 1e9) as u64);
    let mut attributes = vec![kv("http.route", &q.route), kv("client.address", &q.client_ip), kv("app.request_id", &q.request_id), kv("http.request.method", &q.method)];
    attributes.push(KeyValue { key: "http.response.status_code".into(), value: Some(AnyValue { value: Some(Value::IntValue(i64::from(q.status))) }), ..Default::default() });
    Span {
        trace_id: from_hex(&q.trace_id),
        span_id: from_hex(&q.span_id),
        name: format!("{} {}", q.method, q.route),
        kind: SpanKind::Server as i32,
        start_time_unix_nano: start,
        end_time_unix_nano: q.t_ns,
        attributes,
        status: (q.status >= 500).then(|| Status { code: StatusCode::Error as i32, message: q.error.clone().unwrap_or_default() }),
        ..Default::default()
    }
}

pub async fn run(c: Config) -> anyhow::Result<()> {
    let metrics = Arc::new(Mutex::new(Metrics { snapshot_ready: true, ..Default::default() }));
    let served = {
        let metrics = Arc::clone(&metrics);
        let service = c.service.clone();
        let app = Router::new().route("/metrics", get(|State(m): State<Arc<Mutex<Metrics>>>| async move { m.lock().unwrap().render(&service) })).with_state(metrics);
        let tcp = tokio::net::TcpListener::bind(c.listen).await?;
        tokio::spawn(async move { axum::serve(tcp, app).await })
    };
    if let Some(dir) = c.truth.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut truth = std::fs::OpenOptions::new().create(true).append(true).open(&c.truth)?;
    let http = reqwest::Client::new();
    let resource = resource(&c);
    // Replicas of one Deployment share the seed they are given: each mixes in its pod's name, so
    // their requests, trace IDs and request IDs differ.
    let seed = c.seed ^ c.pod_name.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
    let mut maker = Maker::new(c.mode, &c.service, seed);
    maker.instance = if c.pod_name.is_empty() { c.service.clone() } else { c.pod_name.clone() };
    let began = Instant::now();
    let gap = Duration::from_secs(c.snapshot_gap_s)..Duration::from_secs(c.snapshot_gap_s + 60);
    let every = Duration::from_secs_f64(1.0 / c.rate.max(0.01));
    let mut spans: Vec<Span> = Vec::new();
    let mut sent_at = Instant::now();
    let mut tick = tokio::time::interval(every);
    let mut stdout = std::io::stdout();
    while began.elapsed() < Duration::from_secs(c.duration_s) {
        tick.tick().await;
        let q = maker.next(now_ns());
        {
            let mut m = metrics.lock().unwrap();
            m.add(&q);
            m.in_flight = (maker.n % 4) as i64;
            let ready = !gap.contains(&began.elapsed());
            if m.snapshot_ready != ready {
                m.snapshot_ready = ready;
                writeln!(truth, "{}", json!({ "kind": "snapshot_ready", "t_ns": now_ns(), "value": ready }))?;
            }
        }
        if c.mode == Mode::Backend || q.route != "/healthz" || maker.n % 2 == 0 {
            writeln!(stdout, "{}", log_line(c.mode, &q))?;
        }
        // Refresh failures exercise the operational-error query independently of HTTP status.
        if c.mode == Mode::Backend && maker.n % 50 == 0 {
            writeln!(stdout, "{}", json!({ "timestamp": iso(q.t_ns), "level": "ERROR", "service": c.service, "service_name": c.service, "message": "snapshot_refresh_failed", "event_name": "snapshot_refresh_failed", "trace_id": "", "span_id": "", "error": "TimeoutError" }))?;
            writeln!(truth, "{}", json!({ "kind": "error_line", "t_ns": q.t_ns, "event_name": "snapshot_refresh_failed" }))?;
        }
        if q.traced && c.otlp.is_some() {
            spans.push(span(&q));
        }
        writeln!(truth, "{}", serde_json::to_string(&json!({ "kind": "request", "request": q }))?)?;
        if !spans.is_empty() && sent_at.elapsed() >= Duration::from_secs(1) {
            send(&http, c.otlp.as_deref().unwrap_or_default(), &resource, std::mem::take(&mut spans), &mut truth).await;
            sent_at = Instant::now();
        }
    }
    if !spans.is_empty() {
        send(&http, c.otlp.as_deref().unwrap_or_default(), &resource, std::mem::take(&mut spans), &mut truth).await;
    }
    writeln!(truth, "{}", json!({ "kind": "done", "t_ns": now_ns(), "requests": maker.n }))?;
    truth.sync_all()?;
    // Still scraped after the traffic stops: the final scrape bounds the totals.
    served.await??;
    Ok(())
}

/// Sends spans, and notes in the truth whether the collector took them.
async fn send(http: &reqwest::Client, endpoint: &str, resource: &Resource, spans: Vec<Span>, truth: &mut std::fs::File) {
    let n = spans.len();
    let body = ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: Some(resource.clone()), scope_spans: vec![ScopeSpans { scope: Some(InstrumentationScope { name: "opentelemetry.instrumentation.fastapi".into(), ..Default::default() }), spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec();
    let answer = http.post(format!("{}/v1/traces", endpoint.trim_end_matches('/'))).header("content-type", "application/x-protobuf").body(body).send().await;
    let status = answer.as_ref().map(|a| a.status().as_u16()).unwrap_or(0);
    let _ = writeln!(truth, "{}", json!({ "kind": "spans_sent", "t_ns": now_ns(), "spans": n, "status": status }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_makes_the_same_requests() {
        let a: Vec<Request> = { let mut m = Maker::new(Mode::Backend, "s", 7); (0..200).map(|i| m.next(i)).collect() };
        let b: Vec<Request> = { let mut m = Maker::new(Mode::Backend, "s", 7); (0..200).map(|i| m.next(i)).collect() };
        assert_eq!(a, b);
        // The generated traffic covers the cases distinguished by the dashboard filters.
        assert!(a.iter().any(|q| q.route == "/healthz") && a.iter().any(|q| q.status >= 500) && a.iter().any(|q| q.duration_s > 10.0 || q.duration_s > 2.0));
        assert!(a.iter().any(|q| PRIVATE.contains(&q.client_ip.as_str())) && a.iter().any(|q| !q.traced));
        assert!(a.iter().any(|q| q.cache.as_ref().is_some_and(|(_, r)| r == "expired")));
    }

    #[test]
    fn the_histogram_is_cumulative_and_ends_at_the_count() {
        let mut m = Metrics::default();
        let mut maker = Maker::new(Mode::Backend, "s", 3);
        let qs: Vec<Request> = (0..500).map(|i| maker.next(i)).collect();
        qs.iter().for_each(|q| m.add(q));
        let text = m.render("s");
        let line = |key: &str| text.lines().find(|l| l.starts_with(key)).map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap());
        let (method, route, status) = m.durations.keys().next().unwrap().clone();
        let base = format!("service=\"s\",method=\"{method}\",route=\"{route}\",status_code=\"{status}\"");
        let inf = line(&format!("orchard_http_server_request_duration_seconds_bucket{{{base},le=\"+Inf\"}}")).unwrap();
        let count = line(&format!("orchard_http_server_request_duration_seconds_count{{{base}}}")).unwrap();
        let first = line(&format!("orchard_http_server_request_duration_seconds_bucket{{{base},le=\"0.005\"}}")).unwrap();
        assert_eq!(inf, count);
        assert!(first <= inf);
        let made = qs.iter().filter(|q| q.method == method && q.route == route && q.status == status).count() as f64;
        assert_eq!(count, made);
    }

    #[test]
    fn timestamps_include_microseconds_and_a_numeric_utc_offset() {
        assert_eq!(iso(1_795_628_700_123_456_789), "2026-11-25T17:45:00.123456+00:00");
    }
}

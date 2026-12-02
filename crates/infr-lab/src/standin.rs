//! A lab application that runs outside Kubernetes. Each instance runs a web server, a
//! store, a jobs service and their client in one process. It sends OTLP to the lab server
//! with its own token and records the expected telemetry in a truth file.
//!
//! What each instance asks is decided by its seed: routes, statuses, durations, the forwarded
//! address from `PLACES`, the agent from `AGENTS`, its trace and span IDs, and the items it
//! lands. The web server and the store take each request's decision by its request ID, sleep its
//! duration, and answer its status, so the spans, lines and counters are of real requests.
//!
//! `standin-check` reads K once and asks the API every question with it, comparing each answer
//! with the truth.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse};
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::{ExportTraceServiceRequest, ExportTraceServiceResponse};
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span::SpanKind, status::StatusCode as SpanStatus};
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::BUCKETS;

// ---- What it is set up with: lab/targets/standin/instances.toml. ----

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The lab server's OTLP listener.
    pub otlp: String,
    /// The authority the listener's certificate is signed by.
    pub ca: PathBuf,
    /// How long each client asks its web service.
    pub duration_s: u64,
    /// Requests a second, of each client.
    pub rate: f64,
    pub instance: Vec<InstanceConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceConfig {
    pub name: String,
    /// The project its token sends for, or none.
    #[serde(default)]
    pub project: Option<String>,
    pub web: Service,
    pub store: Service,
    pub jobs: Service,
    /// Its ingest token, which the gate makes.
    pub token_file: PathBuf,
    pub seed: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// Its `service.name`.
    pub service: String,
    #[serde(default)]
    pub listen: Option<SocketAddr>,
}

impl Config {
    pub fn read(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if config.rate <= 0.0 || config.instance.is_empty() {
            bail!("{}: a rate above zero and one instance at least", path.display());
        }
        Ok(config)
    }
}

// ---- Who asks, from where, with what. ----

/// The forwarded addresses clients come from: the pinned test database's four cities, with the
/// country and city it gives each, and three private addresses, which are never placed.
pub const PLACES: [(&str, Option<(&str, &str)>); 7] = [
    ("81.2.69.142", Some(("GB", "London"))),
    ("216.160.83.56", Some(("US", "Milton"))),
    ("89.160.20.112", Some(("SE", "Linköping"))),
    ("2.125.160.216", Some(("GB", "Boxford"))),
    ("10.42.0.17", None),
    ("192.168.1.20", None),
    ("127.0.0.1", None),
];

/// A proxy some public clients come through: the second entry of their forwarded list.
const PROXY: &str = "10.0.0.2";

/// The agents clients send, as woothee 0.13.0 names them (`docs/credits.md`): the agent, its
/// name, version, system and device. Where woothee cannot tell, the value is empty.
pub const AGENTS: [(&str, &str, &str, &str, &str); 4] = [
    ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36", "Chrome", "120.0.0.0", "Windows 10", "pc"),
    ("Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0", "Firefox", "121.0", "Linux", "pc"),
    ("Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1", "Safari", "17.2", "iPhone", "smartphone"),
    ("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "Googlebot", "", "", "crawler"),
];

/// The agent the web service calls its store with: one woothee names nothing of.
const WEB_AGENT: &str = "standin-web/1";

/// The web service's four routes, weighted 30, 30, 35 and 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Route {
    Root,
    Search,
    Item,
    Health,
}

impl Route {
    pub fn template(self) -> &'static str {
        match self {
            Route::Root => "/",
            Route::Search => "/search",
            Route::Item => "/item/{id}",
            Route::Health => "/healthz",
        }
    }

    /// About how long it takes, in seconds.
    fn about_s(self) -> f64 {
        match self {
            Route::Root => 0.020,
            Route::Search => 0.150,
            Route::Item => 0.040,
            Route::Health => 0.001,
        }
    }
}

/// Every route and status a request can come to: each counter's label sets, known from the start.
pub const ANSWERS: [(Route, u16); 6] = [(Route::Root, 200), (Route::Search, 200), (Route::Search, 500), (Route::Item, 200), (Route::Item, 404), (Route::Health, 200)];

/// The stages an item goes through, each narrower than the one before.
pub const STAGES: [&str; 3] = ["landing", "curated", "output"];

/// An item a request landed: 80% are curated, and 90% of those output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub curated: bool,
    pub output: bool,
}

/// One request, decided before it is made.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub route: Route,
    pub path: String,
    pub status: u16,
    pub duration_s: f64,
    /// The `X-Forwarded-For` it is sent with.
    pub client_ip: String,
    pub user_agent: String,
    pub request_id: String,
    pub trace_id: String,
    /// The web's server span; for `/item`, also its client span and the store's server span.
    pub span_ids: Vec<String>,
    /// What it lands, when it is an `/item` answered 200.
    pub item: Option<Item>,
}

/// The requests a seed makes, in order: the same for every run of it.
pub struct Maker {
    rng: fastrand::Rng,
    name: String,
    n: u64,
}

impl Maker {
    pub fn new(name: &str, seed: u64) -> Maker {
        Maker { rng: fastrand::Rng::with_seed(seed), name: name.into(), n: 0 }
    }

    fn hex(&mut self, bytes: usize) -> String {
        loop {
            let id: String = (0..bytes).map(|_| format!("{:02x}", self.rng.u8(..))).collect();
            // An ID of zeros is no ID in OTLP.
            if id.bytes().any(|b| b != b'0') {
                return id;
            }
        }
    }

    pub fn next(&mut self) -> Plan {
        self.n += 1;
        let r = &mut self.rng;
        let route = match r.u32(0..100) {
            0..30 => Route::Root,
            30..60 => Route::Search,
            60..95 => Route::Item,
            _ => Route::Health,
        };
        let failing = r.f64();
        let status = match route {
            Route::Search if failing < 0.05 => 500,
            Route::Item if failing < 0.10 => 404,
            _ => 200,
        };
        let duration_s = route.about_s() * (0.8 + 0.4 * r.f64());
        let public: Vec<&str> = PLACES.iter().filter(|(_, p)| p.is_some()).map(|(ip, _)| *ip).collect();
        let private: Vec<&str> = PLACES.iter().filter(|(_, p)| p.is_none()).map(|(ip, _)| *ip).collect();
        let client_ip = if r.f64() < 0.8 {
            let ip = public[r.usize(..public.len())];
            if r.bool() { format!("{ip}, {PROXY}") } else { ip.to_string() }
        } else {
            private[r.usize(..private.len())].to_string()
        };
        let user_agent = AGENTS[r.usize(..AGENTS.len())].0.to_string();
        let id = r.u64(1..=1_000);
        let (curated, output) = (r.f64() < 0.8, r.f64() < 0.9);
        let path = match route {
            Route::Item => format!("/item/{id}"),
            other => other.template().to_string(),
        };
        let item = (route == Route::Item && status == 200).then_some(Item { id, curated, output: curated && output });
        let trace_id = self.hex(16);
        let span_ids = (0..if route == Route::Item { 3 } else { 1 }).map(|_| self.hex(8)).collect();
        Plan { route, path, status, duration_s, client_ip, user_agent, request_id: format!("{}-{}", self.name, self.n), trace_id, span_ids, item }
    }
}

// ---- The truth file: DIR/INSTANCE.jsonl. ----

/// One request, as made and answered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub t_ns: u64,
    pub route: String,
    pub status: u16,
    pub duration_s: f64,
    pub client_ip: String,
    pub user_agent: String,
    pub request_id: String,
    pub trace_id: String,
    pub spans: Vec<TruthSpan>,
    pub item: Option<Item>,
}

/// One span a request made, with when it began: which windows its trace is listed in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TruthSpan {
    pub span_id: String,
    pub parent: Option<String>,
    pub service: String,
    pub start_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobLine {
    pub t_ns: u64,
    pub job: String,
    pub run: u64,
}

/// One export and its answer: the points of each family, the lines and the spans it sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Export {
    pub t_ns: u64,
    pub signal: String,
    pub points: BTreeMap<String, u64>,
    pub lines: u64,
    pub spans: u64,
    pub answer: Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The HTTP status, or 0 when none came.
    pub status: u16,
    /// What the answer's `partial_success` says was not kept.
    pub rejected: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Start {
        start_ns: u64,
    },
    End {
        end_ns: u64,
    },
    Request(Request),
    Job(JobLine),
    Export(Export),
}

/// A truth file read whole.
#[derive(Debug, Default)]
pub struct Truth {
    pub start_ns: u64,
    pub end_ns: u64,
    pub requests: Vec<Request>,
    pub jobs: Vec<JobLine>,
    pub exports: Vec<Export>,
}

impl Truth {
    pub fn read(path: &Path) -> Result<Truth> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut truth = Truth::default();
        for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            match serde_json::from_str::<Line>(line).with_context(|| format!("{}:{}", path.display(), n + 1))? {
                Line::Start { start_ns } => truth.start_ns = start_ns,
                Line::End { end_ns } => truth.end_ns = end_ns,
                Line::Request(r) => truth.requests.push(r),
                Line::Job(j) => truth.jobs.push(j),
                Line::Export(e) => truth.exports.push(e),
            }
        }
        if truth.start_ns == 0 || truth.end_ns < truth.start_ns {
            bail!("{} has no start and end: the stand-in did not finish", path.display());
        }
        Ok(truth)
    }
}

type TruthFile = Arc<Mutex<std::io::BufWriter<std::fs::File>>>;

fn note(truth: &TruthFile, line: &impl Serialize) -> Result<()> {
    let mut file = truth.lock().unwrap();
    serde_json::to_writer(&mut *file, line)?;
    file.write_all(b"\n")?;
    Ok(())
}

// ---- One instance: its servers, its client, and what they keep until it is exported. ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Metrics,
    Logs,
    Traces,
}

impl Signal {
    fn name(self) -> &'static str {
        match self {
            Signal::Metrics => "metrics",
            Signal::Logs => "logs",
            Signal::Traces => "traces",
        }
    }
}

/// What an export's answer says was not kept, from its `partial_success`.
pub fn rejected_of(signal: Signal, body: &[u8]) -> Result<u64, String> {
    let bad = |e: prost::DecodeError| format!("the answer is not an OTLP {} answer: {e}", signal.name());
    Ok(match signal {
        Signal::Metrics => ExportMetricsServiceResponse::decode(body).map_err(bad)?.partial_success.map_or(0, |p| p.rejected_data_points),
        Signal::Logs => ExportLogsServiceResponse::decode(body).map_err(bad)?.partial_success.map_or(0, |p| p.rejected_log_records),
        Signal::Traces => ExportTraceServiceResponse::decode(body).map_err(bad)?.partial_success.map_or(0, |p| p.rejected_spans),
    }
    .max(0) as u64)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2).filter_map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()).collect()
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

fn text(v: &str) -> Option<AnyValue> {
    Some(AnyValue { value: Some(Any::StringValue(v.into())) })
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: text(v), ..Default::default() }
}

fn kv_int(k: &str, v: i64) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::IntValue(v)) }), ..Default::default() }
}

/// What an instance's services counted and kept, until it is exported.
struct Telemetry {
    requests: BTreeMap<(Route, u16), u64>,
    /// By route and status: the count in each bucket of `BUCKETS` and above it, and the sum.
    durations: BTreeMap<(Route, u16), (Vec<u64>, f64)>,
    client: u64,
    stages: BTreeMap<&'static str, u64>,
    store_requests: u64,
    web_logs: Vec<LogRecord>,
    jobs_logs: Vec<LogRecord>,
    /// Each span with its service.
    spans: Vec<(String, Span)>,
    /// When the store's span of a request began, by request ID, until the web's is done.
    store_starts: HashMap<String, u64>,
    /// Each request's spans as made, by request ID, until its client takes them.
    made: HashMap<String, Vec<TruthSpan>>,
}

impl Telemetry {
    /// Every counter of every label set at zero.
    fn new() -> Telemetry {
        Telemetry {
            requests: ANSWERS.iter().map(|a| (*a, 0)).collect(),
            durations: ANSWERS.iter().map(|a| (*a, (vec![0; BUCKETS.len() + 1], 0.0))).collect(),
            client: 0,
            stages: STAGES.iter().map(|s| (*s, 0)).collect(),
            store_requests: 0,
            web_logs: Vec::new(),
            jobs_logs: Vec::new(),
            spans: Vec::new(),
            store_starts: HashMap::new(),
            made: HashMap::new(),
        }
    }
}

pub struct Instance {
    pub config: InstanceConfig,
    pub web_addr: SocketAddr,
    pub store_addr: SocketAddr,
    plans: Mutex<HashMap<String, Plan>>,
    telemetry: Mutex<Telemetry>,
    http: reqwest::Client,
    servers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

impl Instance {
    /// Binds its web service and its store and starts serving.
    pub async fn start(c: &InstanceConfig) -> Result<Arc<Instance>> {
        let bind = async |s: &Service| {
            let at = s.listen.ok_or_else(|| anyhow!("{} has no address to listen on", s.service))?;
            tokio::net::TcpListener::bind(at).await.with_context(|| format!("{} listening on {at}", s.service))
        };
        let (web, store) = (bind(&c.web).await?, bind(&c.store).await?);
        let instance = Arc::new(Instance {
            config: c.clone(),
            web_addr: web.local_addr()?,
            store_addr: store.local_addr()?,
            plans: Mutex::default(),
            telemetry: Mutex::new(Telemetry::new()),
            http: reqwest::Client::builder().pool_max_idle_per_host(4).build()?,
            servers: Mutex::default(),
        });
        let web_app = Router::new().route("/", get(web_request)).route("/search", get(web_request)).route("/item/{id}", get(web_request)).route("/healthz", get(web_request)).with_state(instance.clone());
        let store_app = Router::new().route("/items/{id}", get(store_request)).with_state(instance.clone());
        let servers = vec![
            tokio::spawn(async move {
                let _ = axum::serve(web, web_app).await;
            }),
            tokio::spawn(async move {
                let _ = axum::serve(store, store_app).await;
            }),
        ];
        *instance.servers.lock().unwrap() = servers;
        Ok(instance)
    }

    /// Stops serving.
    pub fn stop(&self) {
        self.servers.lock().unwrap().drain(..).for_each(|s| s.abort());
    }

    /// The client's side of one request: it asks the web service and waits for the answer.
    pub async fn ask(&self, plan: Plan) -> Result<Request> {
        let id = plan.request_id.clone();
        self.plans.lock().unwrap().insert(id.clone(), plan.clone());
        let t_ns = now_ns();
        let answer = self.http.get(format!("http://{}{}", self.web_addr, plan.path)).header("x-forwarded-for", &plan.client_ip).header("user-agent", &plan.user_agent).header("x-request-id", &id).send().await;
        self.plans.lock().unwrap().remove(&id);
        let answer = answer.with_context(|| format!("{} asking {}", self.config.web.service, plan.path))?;
        let status = answer.status().as_u16();
        let _ = answer.bytes().await;
        let spans = self.telemetry.lock().unwrap().made.remove(&id).ok_or_else(|| anyhow!("{} made no spans for {id}", self.config.web.service))?;
        Ok(Request { t_ns, route: plan.route.template().into(), status, duration_s: plan.duration_s, client_ip: plan.client_ip, user_agent: plan.user_agent, request_id: id, trace_id: plan.trace_id, spans, item: plan.item.filter(|_| status == 200) })
    }

    /// Every span kept since the last export, with its service.
    pub fn take_spans(&self) -> Vec<(String, Span)> {
        std::mem::take(&mut self.telemetry.lock().unwrap().spans)
    }

    fn plan(&self, headers: &HeaderMap) -> Option<Plan> {
        self.plans.lock().unwrap().get(header(headers, "x-request-id")).cloned()
    }

    fn resource(&self, service: &str) -> Resource {
        Resource { attributes: vec![kv("service.name", service), kv("service.namespace", "standin"), kv("service.instance.id", &self.config.name)], ..Default::default() }
    }

    /// One jobs line, as the jobs service writes it every 5 s.
    fn job(&self, t_ns: u64, run: u64) -> JobLine {
        let record = LogRecord { time_unix_nano: t_ns, observed_time_unix_nano: t_ns, severity_number: 9, severity_text: "INFO".into(), body: text("tidied the landing area"), attributes: vec![kv("job", "tidy"), kv_int("run", run as i64)], ..Default::default() };
        self.telemetry.lock().unwrap().jobs_logs.push(record);
        JobLine { t_ns, job: "tidy".into(), run }
    }

    /// Every counter, of every label set, at `t_ns`, cumulative from `start_ns`: the request's
    /// bytes and its points of each family.
    fn metrics(&self, t_ns: u64, start_ns: u64) -> (Vec<u8>, BTreeMap<String, u64>) {
        let t = self.telemetry.lock().unwrap();
        let mut points = BTreeMap::new();
        let mut counter = |name: &str, values: Vec<(Vec<KeyValue>, u64)>| {
            *points.entry(name.to_string()).or_default() += values.len() as u64;
            let data_points = values.into_iter().map(|(attributes, v)| NumberDataPoint { attributes, start_time_unix_nano: start_ns, time_unix_nano: t_ns, value: Some(number_data_point::Value::AsDouble(v as f64)), ..Default::default() }).collect();
            Metric { name: name.into(), unit: "1".into(), data: Some(Data::Sum(Sum { data_points, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() }
        };
        let labels = |(route, status): (Route, u16)| vec![kv("route", route.template()), kv("status", &status.to_string())];
        let mut web = vec![
            counter("standin_http_server_requests_total", t.requests.iter().map(|(a, n)| (labels(*a), *n)).collect()),
            counter("standin_http_client_requests_total", vec![(vec![kv("peer_service", &self.config.store.service)], t.client)]),
            counter("standin_stage_items_total", t.stages.iter().map(|(s, n)| (vec![kv("stage", s)], *n)).collect()),
        ];
        let store = vec![counter("standin_store_requests_total", vec![(vec![], t.store_requests)])];
        let histogram = "standin_http_server_request_duration_seconds";
        let data_points: Vec<HistogramDataPoint> = t
            .durations
            .iter()
            .map(|(a, (counts, sum))| HistogramDataPoint { attributes: labels(*a), start_time_unix_nano: start_ns, time_unix_nano: t_ns, count: counts.iter().sum(), sum: Some(*sum), bucket_counts: counts.clone(), explicit_bounds: BUCKETS.to_vec(), ..Default::default() })
            .collect();
        *points.entry(histogram.to_string()).or_default() += data_points.len() as u64;
        web.push(Metric { name: histogram.into(), unit: "s".into(), data: Some(Data::Histogram(Histogram { data_points, aggregation_temporality: 2 })), ..Default::default() });
        let scope = |metrics| ScopeMetrics { scope: Some(InstrumentationScope { name: "standin".into(), ..Default::default() }), metrics, ..Default::default() };
        let request = ExportMetricsServiceRequest {
            resource_metrics: vec![
                ResourceMetrics { resource: Some(self.resource(&self.config.web.service)), scope_metrics: vec![scope(web)], ..Default::default() },
                ResourceMetrics { resource: Some(self.resource(&self.config.store.service)), scope_metrics: vec![scope(store)], ..Default::default() },
            ],
        };
        (request.encode_to_vec(), points)
    }

    /// The lines kept since the last export, the web's and the jobs', or none.
    fn logs(&self) -> Option<(Vec<u8>, u64)> {
        let (web, jobs) = {
            let mut t = self.telemetry.lock().unwrap();
            (std::mem::take(&mut t.web_logs), std::mem::take(&mut t.jobs_logs))
        };
        let n = (web.len() + jobs.len()) as u64;
        let resource_logs = [(&self.config.web.service, web), (&self.config.jobs.service, jobs)]
            .into_iter()
            .filter(|(_, r)| !r.is_empty())
            .map(|(service, log_records)| ResourceLogs { resource: Some(self.resource(service)), scope_logs: vec![ScopeLogs { scope: Some(InstrumentationScope { name: "standin".into(), ..Default::default() }), log_records, ..Default::default() }], ..Default::default() })
            .collect();
        (n > 0).then(|| (ExportLogsServiceRequest { resource_logs }.encode_to_vec(), n))
    }

    /// The spans kept since the last export, by service, or none.
    fn traces(&self) -> Option<(Vec<u8>, u64)> {
        let spans = self.take_spans();
        let n = spans.len() as u64;
        let mut by: BTreeMap<String, Vec<Span>> = BTreeMap::new();
        for (service, span) in spans {
            by.entry(service).or_default().push(span);
        }
        let resource_spans = by.into_iter().map(|(service, spans)| ResourceSpans { resource: Some(self.resource(&service)), scope_spans: vec![ScopeSpans { scope: Some(InstrumentationScope { name: "standin".into(), ..Default::default() }), spans, ..Default::default() }], ..Default::default() }).collect();
        (n > 0).then(|| (ExportTraceServiceRequest { resource_spans }.encode_to_vec(), n))
    }
}

async fn sleep_s(s: f64) {
    tokio::time::sleep(Duration::from_secs_f64(s.max(0.0))).await;
}

/// The web service: it answers as its request's decision says, after its duration, calling
/// the store for an item.
async fn web_request(State(i): State<Arc<Instance>>, headers: HeaderMap) -> StatusCode {
    let start = now_ns();
    let Some(plan) = i.plan(&headers) else { return StatusCode::BAD_REQUEST };
    let request_id = plan.request_id.clone();
    let mut called = None;
    let status = if plan.route == Route::Item {
        // Half its time its own, half the store's.
        sleep_s(plan.duration_s / 2.0).await;
        let id = plan.path.rsplit('/').next().unwrap_or_default();
        let at = now_ns();
        let answer = i.http.get(format!("http://{}/items/{id}", i.store_addr)).header("traceparent", format!("00-{}-{}-01", plan.trace_id, plan.span_ids[1])).header("x-request-id", &request_id).header("user-agent", WEB_AGENT).send().await;
        let status = answer.map(|a| a.status().as_u16()).unwrap_or(502);
        called = Some((at, now_ns(), status));
        status
    } else {
        sleep_s(plan.duration_s).await;
        plan.status
    };
    let end = now_ns();
    let forwarded = header(&headers, "x-forwarded-for").to_string();
    let agent = header(&headers, "user-agent").to_string();
    let mut t = i.telemetry.lock().unwrap();
    let answered = (plan.route, status);
    *t.requests.entry(answered).or_default() += 1;
    let (counts, sum) = t.durations.entry(answered).or_insert_with(|| (vec![0; BUCKETS.len() + 1], 0.0));
    counts[BUCKETS.iter().position(|b| plan.duration_s <= *b).unwrap_or(BUCKETS.len())] += 1;
    *sum += plan.duration_s;
    if called.is_some() {
        t.client += 1;
    }
    if let (200, Some(item)) = (status, &plan.item) {
        *t.stages.entry("landing").or_default() += 1;
        *t.stages.entry("curated").or_default() += u64::from(item.curated);
        *t.stages.entry("output").or_default() += u64::from(item.output);
    }
    let attrs = vec![
        kv("route", plan.route.template()),
        kv_int("status_code", i64::from(status)),
        kv("method", "GET"),
        kv("client_ip", &forwarded),
        kv("user_agent", &agent),
        kv("request_id", &request_id),
        KeyValue { key: "duration_ms".into(), value: Some(AnyValue { value: Some(Any::DoubleValue((plan.duration_s * 1e6).round() / 1e3)) }), ..Default::default() },
    ];
    let (severity_number, severity_text) = if status >= 500 { (17, "ERROR") } else { (9, "INFO") };
    let line = LogRecord { time_unix_nano: end, observed_time_unix_nano: end, severity_number, severity_text: severity_text.into(), body: text(&format!("GET {} {status}", plan.path)), attributes: attrs, trace_id: from_hex(&plan.trace_id), span_id: from_hex(&plan.span_ids[0]), ..Default::default() };
    t.web_logs.push(line);
    let web = i.config.web.service.clone();
    let server = Span {
        trace_id: from_hex(&plan.trace_id),
        span_id: from_hex(&plan.span_ids[0]),
        name: format!("GET {}", plan.route.template()),
        kind: SpanKind::Server as i32,
        start_time_unix_nano: start,
        end_time_unix_nano: end,
        attributes: vec![
            kv("http.request.method", "GET"),
            kv("http.route", plan.route.template()),
            kv_int("http.response.status_code", i64::from(status)),
            kv("client.address", forwarded.split(',').next().unwrap_or_default().trim()),
            kv("user_agent.original", &agent),
            kv("app.request_id", &request_id),
        ],
        status: (status >= 500).then(|| Status { code: SpanStatus::Error as i32, message: "the search failed".into() }),
        ..Default::default()
    };
    t.spans.push((web.clone(), server));
    let mut made = vec![TruthSpan { span_id: plan.span_ids[0].clone(), parent: None, service: web.clone(), start_ns: start }];
    if let Some((at, done, store_status)) = called {
        let client = Span {
            trace_id: from_hex(&plan.trace_id),
            span_id: from_hex(&plan.span_ids[1]),
            parent_span_id: from_hex(&plan.span_ids[0]),
            name: "GET /items/{id}".into(),
            kind: SpanKind::Client as i32,
            start_time_unix_nano: at,
            end_time_unix_nano: done,
            attributes: vec![kv("http.request.method", "GET"), kv("server.address", &i.store_addr.ip().to_string()), kv_int("server.port", i64::from(i.store_addr.port())), kv("peer.service", &i.config.store.service), kv_int("http.response.status_code", i64::from(store_status))],
            ..Default::default()
        };
        t.spans.push((web.clone(), client));
        made.push(TruthSpan { span_id: plan.span_ids[1].clone(), parent: Some(plan.span_ids[0].clone()), service: web, start_ns: at });
        let store_start = t.store_starts.remove(&request_id).unwrap_or(0);
        made.push(TruthSpan { span_id: plan.span_ids[2].clone(), parent: Some(plan.span_ids[1].clone()), service: i.config.store.service.clone(), start_ns: store_start });
    }
    t.made.insert(request_id, made);
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// The store: an item, or 404, as the request's decision says. Its span's trace and parent come
/// from the `traceparent` the web service sent.
async fn store_request(State(i): State<Arc<Instance>>, headers: HeaderMap) -> StatusCode {
    let start = now_ns();
    let Some(plan) = i.plan(&headers) else { return StatusCode::BAD_REQUEST };
    let parent: Vec<&str> = header(&headers, "traceparent").split('-').collect();
    let (Some(trace), Some(caller)) = (parent.get(1), parent.get(2)) else { return StatusCode::BAD_REQUEST };
    sleep_s(plan.duration_s / 2.0).await;
    let status = plan.status;
    let span = Span {
        trace_id: from_hex(trace),
        span_id: from_hex(&plan.span_ids[2]),
        parent_span_id: from_hex(caller),
        name: "GET /items/{id}".into(),
        kind: SpanKind::Server as i32,
        start_time_unix_nano: start,
        end_time_unix_nano: now_ns(),
        attributes: vec![kv("http.request.method", "GET"), kv("http.route", "/items/{id}"), kv_int("http.response.status_code", i64::from(status)), kv("client.address", "127.0.0.1"), kv("user_agent.original", header(&headers, "user-agent"))],
        ..Default::default()
    };
    let mut t = i.telemetry.lock().unwrap();
    t.store_requests += 1;
    t.spans.push((i.config.store.service.clone(), span));
    t.store_starts.insert(plan.request_id.clone(), start);
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

// ---- Running: each instance's client, jobs and exports, until its last export is answered. ----

/// A client of the lab server's OTLP listener that trusts only the lab server's authority.
fn otlp_client(ca: &Path) -> Result<ureq::Agent> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};
    let pem = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
    let ca = Certificate::from_pem(&pem).map_err(|e| anyhow!("{}: {e}", ca.display()))?.to_owned();
    let tls = TlsConfig::builder().root_certs(RootCerts::new_with_certs(&[ca])).build();
    Ok(ureq::Agent::config_builder().https_only(true).http_status_as_error(false).timeout_global(Some(Duration::from_secs(30))).tls_config(tls).build().into())
}

/// Sends one export and reads its answer. Nothing is sent again: an export the server did not
/// take is in the truth as its answer says.
async fn export(agent: &ureq::Agent, otlp: &str, token: &str, signal: Signal, body: Vec<u8>) -> Answer {
    let (agent, url, token) = (agent.clone(), format!("{}/v1/{}", otlp.trim_end_matches('/'), signal.name()), token.to_string());
    let sent = tokio::task::spawn_blocking(move || {
        let mut answer = agent.post(&url).header("content-type", "application/x-protobuf").header("authorization", format!("Bearer {token}")).send(&body[..]).map_err(|e| e.to_string())?;
        let status = answer.status().as_u16();
        let bytes = answer.body_mut().read_to_vec().map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("{status}: {}", String::from_utf8_lossy(&bytes)));
        }
        rejected_of(signal, &bytes).map(|rejected| Answer { status, rejected })
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    sent.unwrap_or_else(|why| {
        eprintln!("standin: a {} export was not taken: {why}", signal.name());
        let status = why.split(':').next().and_then(|s| s.parse().ok()).unwrap_or(0);
        Answer { status, rejected: 0 }
    })
}

struct Exporter {
    instance: Arc<Instance>,
    agent: ureq::Agent,
    otlp: String,
    token: String,
    truth: TruthFile,
    start_ns: u64,
}

impl Exporter {
    async fn metrics(&self, t_ns: u64) -> Result<()> {
        let (body, points) = self.instance.metrics(t_ns, self.start_ns);
        let answer = export(&self.agent, &self.otlp, &self.token, Signal::Metrics, body).await;
        note(&self.truth, &Export { t_ns, signal: "metrics".into(), points, lines: 0, spans: 0, answer })
    }

    async fn logs_and_spans(&self) -> Result<()> {
        if let Some((body, lines)) = self.instance.logs() {
            let t_ns = now_ns();
            let answer = export(&self.agent, &self.otlp, &self.token, Signal::Logs, body).await;
            note(&self.truth, &Export { t_ns, signal: "logs".into(), points: BTreeMap::new(), lines, spans: 0, answer })?;
        }
        if let Some((body, spans)) = self.instance.traces() {
            let t_ns = now_ns();
            let answer = export(&self.agent, &self.otlp, &self.token, Signal::Traces, body).await;
            note(&self.truth, &Export { t_ns, signal: "traces".into(), points: BTreeMap::new(), lines: 0, spans, answer })?;
        }
        Ok(())
    }
}

async fn run_instance(c: InstanceConfig, config: Arc<Config>, agent: ureq::Agent, truth_dir: PathBuf) -> Result<()> {
    let token = std::fs::read_to_string(&c.token_file).with_context(|| format!("{}'s token, {}", c.name, c.token_file.display()))?.trim().to_string();
    let instance = Instance::start(&c).await?;
    let path = truth_dir.join(format!("{}.jsonl", c.name));
    let truth: TruthFile = Arc::new(Mutex::new(std::io::BufWriter::new(std::fs::File::create(&path).with_context(|| format!("writing {}", path.display()))?)));
    let start_ns = now_ns();
    note(&truth, &json!({ "start_ns": start_ns }))?;
    let exporter = Exporter { instance: instance.clone(), agent, otlp: config.otlp.clone(), token, truth: truth.clone(), start_ns };
    // Every counter of every known label set at zero, first.
    exporter.metrics(start_ns).await?;

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let jobs = {
        let (instance, truth, stop) = (instance.clone(), truth.clone(), stop.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.tick().await;
            let mut run = 0;
            loop {
                tick.tick().await;
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok::<(), anyhow::Error>(());
                }
                run += 1;
                note(&truth, &instance.job(now_ns(), run))?;
            }
        })
    };
    let mut client = {
        let (instance, truth, config, seed) = (instance.clone(), truth.clone(), config.clone(), c.seed);
        tokio::spawn(async move {
            let mut maker = Maker::new(&instance.config.name, seed);
            let mut tick = tokio::time::interval(Duration::from_secs_f64(1.0 / config.rate));
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(config.duration_s) {
                tick.tick().await;
                let request = instance.ask(maker.next()).await?;
                note(&truth, &request)?;
            }
            Ok::<(), anyhow::Error>(())
        })
    };
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.tick().await;
    let mut n = 0u64;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                n += 1;
                exporter.logs_and_spans().await?;
                if n % 5 == 0 {
                    exporter.metrics(now_ns()).await?;
                }
            }
            done = &mut client => {
                done??;
                break;
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    jobs.await??;
    // The final flush: what is left of the lines and spans, then every counter at its end.
    exporter.logs_and_spans().await?;
    let end_ns = now_ns();
    exporter.metrics(end_ns).await?;
    note(&truth, &json!({ "end_ns": end_ns }))?;
    truth.lock().unwrap().flush()?;
    instance.stop();
    eprintln!("standin: {} done, its truth in {}", c.name, path.display());
    Ok(())
}

/// `infr-lab standin`: every instance at once, in the foreground, until its last export is answered.
pub async fn run(config: &Path, truth_dir: &Path) -> Result<()> {
    let config = Arc::new(Config::read(config)?);
    let agent = otlp_client(&config.ca)?;
    std::fs::create_dir_all(truth_dir).with_context(|| format!("making {}", truth_dir.display()))?;
    let mut runs = tokio::task::JoinSet::new();
    for c in config.instance.clone() {
        runs.spawn(run_instance(c, config.clone(), agent.clone(), truth_dir.to_path_buf()));
    }
    while let Some(done) = runs.join_next().await {
        done??;
    }
    Ok(())
}

// ---- `standin-check`: what was stored, through the API at one K, against the truth. ----

/// A query string of these pairs, each value percent-encoded.
fn query(pairs: &[(&str, String)]) -> String {
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

#[derive(Clone)]
struct Api {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl Api {
    async fn send(&self, method: reqwest::Method, path: &str, headers: &[(&str, &str)], body: Option<String>) -> Result<(u16, String)> {
        let mut request = self.http.request(method, format!("{}{path}", self.base)).header("authorization", format!("Bearer {}", self.token));
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let answer = request.send().await.with_context(|| format!("asking {path}"))?;
        let status = answer.status().as_u16();
        Ok((status, answer.text().await?))
    }

    /// The answer of a question that must be 200, as JSON.
    async fn get(&self, path: &str, pairs: &[(&str, String)]) -> Result<Value> {
        let (status, text) = self.ask(path, pairs).await?;
        if status != 200 {
            bail!("{path} answered {status}: {}", text.chars().take(300).collect::<String>());
        }
        Ok(serde_json::from_str(&text)?)
    }

    async fn ask(&self, path: &str, pairs: &[(&str, String)]) -> Result<(u16, String)> {
        self.send(reqwest::Method::GET, &format!("{path}?{}", query(pairs)), &[], None).await
    }
}

/// One instance of a project, its truth, and what every question of it is asked with.
struct Case {
    api: Api,
    k: u64,
    c: InstanceConfig,
    project: String,
    truth: Truth,
    /// Its token's name and sender, as the project's tokens say.
    token_name: String,
    sender: String,
}

/// A check's outcome: nothing, or what was found instead.
type Checked = Result<(), String>;

fn failed(why: impl Into<String>) -> Checked {
    Err(why.into())
}

/// What a first entry of a forwarded list is placed as, by `PLACES`.
fn place_of(forwarded: &str) -> Option<(&'static str, &'static str)> {
    let first = forwarded.split(',').next().unwrap_or_default().trim();
    PLACES.iter().find(|(ip, _)| *ip == first).and_then(|(_, p)| *p)
}

/// Whether attributes hold the place and the browser the truth gives: all of an enricher's
/// keys, or none of them for a private address.
fn enriched(attrs: &Value, forwarded: &str, agent: &str) -> Result<(), String> {
    let get = |k: &str| attrs.get(k).and_then(Value::as_str);
    let geo_keys = ["geo.continent_code", "geo.country.iso_code", "geo.region_name", "geo.city_name", "geo.location.lat", "geo.location.lon"];
    match place_of(forwarded) {
        Some((country, city)) => {
            if (get("geo.country.iso_code"), get("geo.city_name")) != (Some(country), Some(city)) || geo_keys.iter().any(|k| get(k).is_none()) {
                return Err(format!("{forwarded} should be {city}, {country}: {attrs}"));
            }
        }
        None if geo_keys.iter().any(|k| get(k).is_some()) => return Err(format!("{forwarded} is private and was placed: {attrs}")),
        None => {}
    }
    let Some((_, name, version, os, device)) = AGENTS.iter().find(|a| a.0 == agent) else { return Err(format!("{agent} is not one of AGENTS")) };
    let named = [get("user_agent.name"), get("user_agent.version"), get("user_agent.os.name"), get("user_agent.device.type")];
    if named != [Some(*name), Some(*version), Some(*os), Some(*device)] {
        return Err(format!("{agent} should be {name} {version} on {os}, {device}: {named:?}"));
    }
    Ok(())
}

impl Case {
    fn window(&self) -> Vec<(&'static str, String)> {
        vec![("from", self.truth.start_ns.to_string()), ("to", self.truth.end_ns.to_string()), ("k", self.k.to_string()), ("project", self.project.clone())]
    }

    fn with(&self, more: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
        let mut pairs = self.window();
        pairs.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
        pairs
    }

    /// Log stats over the run: each group's `by` values and its count.
    async fn counts(&self, more: &[(&'static str, &str)]) -> Result<BTreeMap<Vec<String>, u64>> {
        let mut pairs = self.with(more);
        pairs.extend([("agg", "count".to_string()), ("limit", "500".to_string())]);
        let a = self.api.get("/v1/app/logs/stats", &pairs).await?;
        if a["truncated"] != json!(false) {
            bail!("the stats were cut short: {a}");
        }
        let by: Vec<&str> = more.iter().filter(|(k, _)| *k == "by").map(|(_, v)| *v).collect();
        Ok(a["groups"].as_array().into_iter().flatten().map(|g| (by.iter().map(|b| g["by"][*b].as_str().unwrap_or_default().to_string()).collect(), g["count"].as_u64().or_else(|| g["values"]["count"].as_u64()).unwrap_or(0))).collect())
    }

    /// One series question asked at the run's end over the whole run: each series' labels, as
    /// `by` names them, and its one value.
    async fn at_end(&self, name: &str, func: &str, by: &[&str], more: &[(&'static str, &str)]) -> Result<BTreeMap<Vec<String>, f64>> {
        let end = self.truth.end_ns.to_string();
        let window_s = ((self.truth.end_ns - self.truth.start_ns) / 1_000_000_000 + 60).to_string();
        let mut pairs = vec![("name", name.to_string()), ("fn", func.to_string()), ("from", end.clone()), ("to", end), ("step_s", "60".into()), ("window_s", window_s), ("k", self.k.to_string()), ("project", self.project.clone())];
        pairs.extend(by.iter().map(|b| ("by", b.to_string())));
        pairs.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
        let a = self.api.get("/v1/app/series", &pairs).await?;
        values_at_end(&a, name, by).map_err(|why| anyhow!(why))
    }

    fn answers(&self) -> BTreeMap<Vec<String>, u64> {
        let mut by: BTreeMap<Vec<String>, u64> = ANSWERS.iter().map(|(r, s)| (vec![r.template().to_string(), s.to_string()], 0)).collect();
        for r in &self.truth.requests {
            *by.entry(vec![r.route.clone(), r.status.to_string()]).or_default() += 1;
        }
        by
    }

    fn items(&self) -> usize {
        self.truth.requests.iter().filter(|r| r.route == Route::Item.template()).count()
    }

    async fn requests(&self) -> Checked {
        let stored = self.counts(&[("by", "attr.route"), ("by", "attr.status_code")]).await.map_err(|e| e.to_string())?;
        let stored: BTreeMap<Vec<String>, u64> = stored.into_iter().filter(|(k, _)| !k[0].is_empty()).collect();
        let truth: BTreeMap<Vec<String>, u64> = self.answers().into_iter().filter(|(_, n)| *n > 0).collect();
        if stored != truth {
            return failed(format!("stored {stored:?}, the truth {truth:?}"));
        }
        Ok(())
    }

    async fn counters(&self) -> Checked {
        let exact = |got: BTreeMap<Vec<String>, f64>, want: BTreeMap<Vec<String>, u64>, what: &str| {
            let got: BTreeMap<Vec<String>, f64> = got.into_iter().map(|(k, v)| (k, (v * 1e6).round() / 1e6)).collect();
            let want: BTreeMap<Vec<String>, f64> = want.into_iter().map(|(k, v)| (k, v as f64)).collect();
            if got == want { Ok(()) } else { Err(format!("{what}: stored {got:?}, the truth {want:?}")) }
        };
        let run = |e: anyhow::Error| e.to_string();
        let server = self.at_end("standin_http_server_requests_total", "increase", &["label.route", "label.status"], &[]).await.map_err(run)?;
        exact(server, self.answers(), "requests")?;
        let items = self.items() as u64;
        let client = self.at_end("standin_http_client_requests_total", "increase", &["label.peer_service"], &[]).await.map_err(run)?;
        exact(client, [(vec![self.c.store.service.clone()], items)].into(), "calls to the store")?;
        let store = self.at_end("standin_store_requests_total", "increase", &[], &[]).await.map_err(run)?;
        exact(store, [(vec![], items)].into(), "the store's requests")?;
        // The histogram's observations a second over the run, times the run's length: its count.
        let length_s = (self.truth.end_ns / 1_000_000 - self.truth.start_ns / 1_000_000) as f64 / 1e3;
        let rate = self.at_end("standin_http_server_request_duration_seconds", "count_rate", &["label.route", "label.status"], &[]).await.map_err(run)?;
        exact(rate.into_iter().map(|(k, v)| (k, (v * length_s).round())).collect(), self.answers(), "the duration histogram's count")
    }

    async fn stages(&self) -> Checked {
        let items: Vec<&Item> = self.truth.requests.iter().filter_map(|r| r.item.as_ref()).collect();
        let truth: BTreeMap<Vec<String>, f64> = [("landing", items.len()), ("curated", items.iter().filter(|i| i.curated).count()), ("output", items.iter().filter(|i| i.output).count())].into_iter().map(|(s, n)| (vec![s.to_string()], n as f64)).collect();
        let stored = self.at_end("standin_stage_items_total", "increase", &["label.stage"], &[]).await.map_err(|e| e.to_string())?;
        if stored != truth {
            return failed(format!("stored {stored:?}, the truth {truth:?}"));
        }
        Ok(())
    }

    /// Counted in ClickHouse at K within the run, as reads take them: no row in a void range, read
    /// from PostgreSQL, and each request's rows once, at its first position left.
    async fn points(&self) -> Checked {
        let (Ok(url), Ok(password)) = (std::env::var("INFR_CLICKHOUSE_URL"), std::env::var("INFR_CLICKHOUSE_PASSWORD")) else { return failed("INFR_CLICKHOUSE_URL and INFR_CLICKHOUSE_PASSWORD are not set: source lab/runs/server/env") };
        let (sender, k, run) = (&self.sender, self.k, (self.truth.start_ns, self.truth.end_ns));
        let void = void_ranges().await?;
        let sql = format!("SELECT seq, k, time_ns, name, count() AS n FROM app_points WHERE tenant = 'default' AND producer = '{sender}' AND k <= {k} AND time_ns BETWEEN {} AND {} GROUP BY seq, k, time_ns, name FORMAT JSONEachRow", run.0, run.1);
        let answer = self.api.http.post(&url).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", password).body(sql).send().await.map_err(|e| e.to_string())?;
        let (status, text) = (answer.status(), answer.text().await.map_err(|e| e.to_string())?);
        if !status.is_success() {
            return failed(format!("ClickHouse answered {status}: {}", text.lines().next().unwrap_or("")));
        }
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let row: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
            let number = |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
            rows.push(PointsRow { seq: number(&row["seq"]), k: number(&row["k"]), time_ns: number(&row["time_ns"]), name: row["name"].as_str().unwrap_or_default().to_string(), n: number(&row["n"]) });
        }
        points_against(&visible_points(&rows, &void, run), &self.truth)
    }

    /// Every line of the run, by request ID.
    async fn lines(&self) -> Result<BTreeMap<String, Value>> {
        let mut by = BTreeMap::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut pairs = self.with(&[("limit", "1000")]);
            if let Some(c) = &cursor {
                pairs.push(("cursor", c.clone()));
            }
            let a = self.api.get("/v1/app/logs", &pairs).await?;
            for line in a["lines"].as_array().into_iter().flatten() {
                if let Some(id) = line["attrs"]["request_id"].as_str() {
                    by.insert(id.to_string(), line["attrs"].clone());
                }
            }
            match a["cursor"].as_str() {
                Some(c) => cursor = Some(c.to_string()),
                None => return Ok(by),
            }
        }
    }

    /// Every request's trace, read by its ID at K: its spans.
    async fn traces_by_id(&self) -> Result<BTreeMap<String, Vec<Value>>> {
        let gate = Arc::new(tokio::sync::Semaphore::new(8));
        let mut reads = tokio::task::JoinSet::new();
        for r in &self.truth.requests {
            let (api, gate, trace, pairs) = (self.api.clone(), gate.clone(), r.trace_id.clone(), vec![("k", self.k.to_string()), ("project", self.project.clone())]);
            reads.spawn(async move {
                let _turn = gate.acquire().await;
                let a = api.get(&format!("/v1/app/traces/{trace}"), &pairs).await?;
                Ok::<_, anyhow::Error>((trace, a["spans"].as_array().cloned().unwrap_or_default()))
            });
        }
        let mut by = BTreeMap::new();
        while let Some(read) = reads.join_next().await {
            let (trace, spans) = read??;
            by.insert(trace, spans);
        }
        Ok(by)
    }

    async fn places(&self, lines: &BTreeMap<String, Value>, traces: &BTreeMap<String, Vec<Value>>) -> Checked {
        let mut wrong = Vec::new();
        for r in &self.truth.requests {
            match lines.get(&r.request_id) {
                None => wrong.push(format!("no line of {}", r.request_id)),
                Some(attrs) => wrong.extend(enriched(attrs, &r.client_ip, &r.user_agent).err().map(|e| format!("{}'s line: {e}", r.request_id))),
            }
            let spans = traces.get(&r.trace_id).map(Vec::as_slice).unwrap_or_default();
            let of = |id: &str| spans.iter().find(|s| s["span_id"] == id);
            match of(&r.spans[0].span_id) {
                None => wrong.push(format!("no server span of {}", r.request_id)),
                Some(s) => wrong.extend(enriched(&s["attrs"], &r.client_ip, &r.user_agent).err().map(|e| format!("{}'s server span: {e}", r.request_id))),
            }
            // The store's server span: its client is the web service, private, with an agent woothee does not name.
            if let Some(s) = r.spans.get(2).and_then(|t| of(&t.span_id))
                && s["attrs"].as_object().is_some_and(|a| a.keys().any(|k| k.starts_with("geo.") || k.starts_with("user_agent.") && k != "user_agent.original"))
            {
                wrong.push(format!("{}'s store span was enriched: {}", r.request_id, s["attrs"]));
            }
        }
        match wrong.len() {
            0 => Ok(()),
            n => failed(format!("{n} wrong, first: {}", wrong[0])),
        }
    }

    async fn traces(&self, traces: &BTreeMap<String, Vec<Value>>) -> Checked {
        let (start, end) = (self.truth.start_ns, self.truth.end_ns);
        let mut from = start;
        while from <= end {
            let to = (from + 60_000_000_000 - 1).min(end);
            let pairs = vec![("from", from.to_string()), ("to", to.to_string()), ("k", self.k.to_string()), ("project", self.project.clone()), ("limit", "1000".into())];
            let a = self.api.get("/v1/app/traces", &pairs).await.map_err(|e| e.to_string())?;
            if a["truncated"] != json!(false) {
                return failed(format!("the traces from {from} were cut short"));
            }
            let listed: BTreeSet<String> = a["traces"].as_array().into_iter().flatten().filter_map(|t| t["trace_id"].as_str().map(str::to_string)).collect();
            let truth: BTreeSet<String> = self.truth.requests.iter().filter(|r| r.spans.iter().any(|s| (from..=to).contains(&s.start_ns))).map(|r| r.trace_id.clone()).collect();
            if listed != truth {
                return failed(format!("from {from}: {} listed, {} in the truth, {} of them not listed, {} listed and not in it", listed.len(), truth.len(), truth.difference(&listed).count(), listed.difference(&truth).count()));
            }
            from += 60_000_000_000;
        }
        for r in &self.truth.requests {
            let spans = traces.get(&r.trace_id).map(Vec::as_slice).unwrap_or_default();
            let stored: BTreeSet<(String, String, String)> = spans.iter().map(|s| (s["span_id"].as_str().unwrap_or_default().into(), s["parent_span_id"].as_str().unwrap_or_default().into(), s["service"].as_str().unwrap_or_default().into())).collect();
            let truth: BTreeSet<(String, String, String)> = r.spans.iter().map(|s| (s.span_id.clone(), s.parent.clone().unwrap_or_default(), s.service.clone())).collect();
            if stored != truth || spans.len() != r.spans.len() {
                return failed(format!("the trace {} of {} holds {stored:?}, the truth {truth:?}", r.trace_id, r.request_id));
            }
        }
        Ok(())
    }

    async fn parts(&self) -> Checked {
        let web = self.counts(&[("part", "web")]).await.map_err(|e| e.to_string())?;
        if web.values().sum::<u64>() != self.truth.requests.len() as u64 {
            return failed(format!("part=web counts {web:?}, the truth {} lines", self.truth.requests.len()));
        }
        let a = self.api.get("/v1/app/traces", &self.with(&[("part", "store"), ("limit", "1000")])).await.map_err(|e| e.to_string())?;
        let listed: BTreeSet<&str> = a["traces"].as_array().into_iter().flatten().filter_map(|t| t["trace_id"].as_str()).collect();
        let truth: BTreeSet<&str> = self.truth.requests.iter().filter(|r| r.route == Route::Item.template()).map(|r| r.trace_id.as_str()).collect();
        if a["truncated"] != json!(false) || listed != truth {
            return failed(format!("part=store lists {} traces, the truth {} of /item", listed.len(), truth.len()));
        }
        let (status, text) = self.api.ask("/v1/app/logs", &self.with(&[("part", "landing")])).await.map_err(|e| e.to_string())?;
        if status != 400 || !text.contains("the part landing reads no rows by itself") {
            return failed(format!("part=landing answered {status}: {text}"));
        }
        Ok(())
    }

    async fn sources(&self, all: bool) -> Result<Vec<Value>> {
        let a = self.api.get("/v1/app/sources", &self.with(if all { &[("all", "yes")] } else { &[] })).await?;
        Ok(a["sources"].as_array().cloned().unwrap_or_default())
    }

    async fn token_alone(&self) -> Checked {
        let sources = self.sources(false).await.map_err(|e| e.to_string())?;
        let jobs: Vec<&Value> = sources.iter().filter(|s| s["source"]["service"] == self.c.jobs.service.as_str()).collect();
        let why = format!("sent with the project's token {}", self.token_name);
        if jobs.len() != 1 || jobs[0]["in_project"] != json!(true) || !jobs[0]["part"].is_null() || !jobs[0]["why"].as_str().unwrap_or_default().starts_with(&why) {
            return failed(format!("the jobs' source should be in the project, in no part, \"{why}…\": {jobs:?}"));
        }
        let lines = self.counts(&[("by", "service")]).await.map_err(|e| e.to_string())?;
        let counted = lines.get(&vec![self.c.jobs.service.clone()]).copied().unwrap_or(0);
        if counted != self.truth.jobs.len() as u64 {
            return failed(format!("{counted} jobs lines in the project, the truth {}", self.truth.jobs.len()));
        }
        Ok(())
    }

    async fn add_up(&self) -> Checked {
        let name = "~standin_(http_server|store)_requests_total";
        let run = |e: anyhow::Error| e.to_string();
        let by_part = self.at_end(name, "increase", &["part"], &[]).await.map_err(run)?;
        let whole = self.at_end(name, "increase", &[], &[]).await.map_err(run)?;
        add_up_of(&by_part, &whole, self.truth.requests.len() as u64, self.items() as u64)
    }

    async fn apart(&self, others: &[String]) -> Checked {
        let by_service = self.counts(&[("by", "service")]).await.map_err(|e| e.to_string())?;
        let services: BTreeSet<&str> = by_service.keys().map(|k| k[0].as_str()).collect();
        if services != [self.c.web.service.as_str(), self.c.jobs.service.as_str()].into() {
            return failed(format!("by=service names {services:?}"));
        }
        let own = [&self.c.web.service, &self.c.store.service, &self.c.jobs.service];
        let sources = self.sources(false).await.map_err(|e| e.to_string())?;
        if let Some(s) = sources.iter().find(|s| !own.iter().any(|o| s["source"]["service"] == o.as_str())) {
            return failed(format!("the project lists another's source: {s}"));
        }
        let all = self.sources(true).await.map_err(|e| e.to_string())?;
        let loose: Vec<&Value> = all.iter().filter(|s| s["source"]["service"].as_str().is_some_and(|n| n.starts_with("loose-"))).collect();
        let why = "sent by gate-loose, not one of the project's tokens";
        if loose.is_empty() || loose.iter().any(|s| s["in_project"] != json!(false) || !s["why"].as_str().unwrap_or_default().starts_with(why)) {
            return failed(format!("all=yes should list loose-* outside, \"{why}…\": {loose:?}"));
        }
        if let Some(s) = all.iter().find(|s| s["in_project"] == json!(true) && others.iter().any(|o| s["source"]["service"].as_str().is_some_and(|n| n.starts_with(o.as_str())))) {
            return failed(format!("another project's source is in this one: {s}"));
        }
        Ok(())
    }

    fn taken(&self) -> Checked {
        let refused: Vec<&Export> = self.truth.exports.iter().filter(|e| e.answer != Answer { status: 200, rejected: 0 }).collect();
        let metrics = self.truth.exports.iter().filter(|e| e.signal == "metrics").count();
        if !refused.is_empty() || metrics < 3 {
            return failed(format!("{} of {} exports not taken whole, first {:?}; {metrics} of metrics", refused.len(), self.truth.exports.len(), refused.first()));
        }
        Ok(())
    }

    async fn versions(&self) -> Checked {
        let (status, text) = self.api.send(reqwest::Method::GET, &format!("/v1/projects/{}", self.project), &[], None).await.map_err(|e| e.to_string())?;
        let mut doc: Value = serde_json::from_str(&text).map_err(|e| format!("{status}: {e}"))?;
        let Some(web) = doc["parts"].as_array_mut().and_then(|p| p.iter_mut().find(|p| p["id"] == "web")) else { return failed(format!("version 1 has no part web: {text}")) };
        web["id"] = json!("front");
        let (status, text) = self.api.send(reqwest::Method::PUT, &format!("/v1/projects/{}", self.project), &[("if-match", "\"1\"")], Some(serde_json::to_string_pretty(&doc).unwrap_or_default())).await.map_err(|e| e.to_string())?;
        if status != 200 || !text.contains("\"version\":2") {
            return failed(format!("making version 2 answered {status}: {text}"));
        }
        let at_1 = self.counts(&[("project_version", "1"), ("part", "web")]).await.map_err(|e| e.to_string())?;
        if at_1.values().sum::<u64>() != self.truth.requests.len() as u64 {
            return failed(format!("project_version=1&part=web counts {at_1:?}, the truth {}", self.truth.requests.len()));
        }
        let (status, text) = self.api.ask("/v1/app/logs", &self.with(&[("project_version", "2"), ("part", "web")])).await.map_err(|e| e.to_string())?;
        if status != 400 {
            return failed(format!("project_version=2&part=web answered {status}: {text}"));
        }
        Ok(())
    }
}

/// A series answer at the run's end: each series' labels, as `by` names them, and its one value.
/// A series with no value there, or one that is not a number, is not answered.
fn values_at_end(a: &Value, name: &str, by: &[&str]) -> Result<BTreeMap<Vec<String>, f64>, String> {
    if a["refused"].as_array().is_some_and(|r| !r.is_empty()) || a["truncated"] == json!(true) {
        return Err(format!("{name} was not answered whole: {a}"));
    }
    let mut out = BTreeMap::new();
    for s in a["series"].as_array().into_iter().flatten() {
        let labels: Vec<String> = by.iter().map(|b| s["labels"][*b].as_str().unwrap_or_default().to_string()).collect();
        let Some(value) = s["values"][0].as_f64().filter(|v| v.is_finite()) else { return Err(format!("{name} {labels:?} has no value at the run's end: {s}")) };
        out.insert(labels, value);
    }
    Ok(out)
}

/// Check 9: web's requests are the truth's requests and the store's its items, each apart, and
/// asked without part they are both.
fn add_up_of(by_part: &BTreeMap<Vec<String>, f64>, whole: &BTreeMap<Vec<String>, f64>, requests: u64, items: u64) -> Checked {
    let part = |p: &str| by_part.get(&vec![p.to_string()]).copied();
    let exactly = |got: Option<f64>, want: u64| got.is_some_and(|g| g.is_finite() && (g - want as f64).abs() <= 1e-6);
    let parts: BTreeSet<&str> = by_part.keys().map(|k| k[0].as_str()).collect();
    let total = whole.get(&Vec::new()).copied();
    if parts != ["store", "web"].into() || whole.len() != 1 || !exactly(part("web"), requests) || !exactly(part("store"), items) || !exactly(total, requests + items) {
        return failed(format!("by part {by_part:?}, the truth web {requests} and store {items}; asked without it {whole:?}, the truth {}", requests + items));
    }
    Ok(())
}

/// One group of check 4's rows in ClickHouse: a request's sequence number, the K it was stored
/// at, and how many points of one family it holds at one time.
#[derive(Clone, Debug, PartialEq)]
struct PointsRow {
    seq: u64,
    k: u64,
    time_ns: u64,
    name: String,
    n: u64,
}

/// The points of each time and family in the run as reads take them: a row in a void range is
/// never read, and of the rows left, each request's once, at its first K. A partial attempt
/// voided before its retry is not what is read, and a void copy alone is not stored.
fn visible_points(rows: &[PointsRow], void: &[(u64, u64)], (start_ns, end_ns): (u64, u64)) -> BTreeMap<(u64, String), u64> {
    let read: Vec<&PointsRow> = rows.iter().filter(|r| (start_ns..=end_ns).contains(&r.time_ns) && !void.iter().any(|(first, last)| (*first..=*last).contains(&r.k))).collect();
    let mut first: BTreeMap<u64, u64> = BTreeMap::new();
    for r in &read {
        let k = first.entry(r.seq).or_insert(r.k);
        *k = (*k).min(r.k);
    }
    let mut out = BTreeMap::new();
    for r in read.into_iter().filter(|r| first.get(&r.seq) == Some(&r.k)) {
        *out.entry((r.time_ns, r.name.clone())).or_default() += r.n;
    }
    out
}

/// The tenant's void ranges of K, as the server keeps them in PostgreSQL: never read.
async fn void_ranges() -> Result<Vec<(u64, u64)>, String> {
    let Ok(url) = std::env::var("INFR_POSTGRES_URL") else { return Err("INFR_POSTGRES_URL is not set: source lab/runs/server/env".into()) };
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.map_err(|e| format!("PostgreSQL: {e}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let rows = client.query("SELECT first_k, last_k FROM void_range WHERE tenant = 'default'", &[]).await.map_err(|e| format!("reading the void ranges: {e}"))?;
    Ok(rows.iter().map(|r| (r.get::<_, i64>(0) as u64, r.get::<_, i64>(1) as u64)).collect())
}

/// Check 4: the points stored of each time and family, against the truth's exports.
fn points_against(stored: &BTreeMap<(u64, String), u64>, truth: &Truth) -> Checked {
    let truth: BTreeMap<(u64, String), u64> = truth.exports.iter().filter(|e| e.signal == "metrics").flat_map(|e| e.points.iter().map(move |(f, n)| ((e.t_ns, f.clone()), *n))).collect();
    if *stored != truth {
        let missing: Vec<_> = truth.iter().filter(|(k, v)| stored.get(*k) != Some(*v)).take(3).collect();
        return failed(format!("{} family-exports stored, {} in the truth; first differing: {missing:?}", stored.len(), truth.len()));
    }
    Ok(())
}

fn say(case: &str, n: u32, what: &str, checked: &Checked) -> bool {
    match checked {
        Ok(()) => println!("ok   {case} {n}. {what}"),
        Err(why) => println!("FAIL {case} {n}. {what}: {why}"),
    }
    checked.is_ok()
}

/// `infr-lab standin-check`: every check of every instance of a project, at one K read at the
/// start. Prints one `ok` or `FAIL` line a check, and says whether every one was ok.
pub async fn check(config: &Path, truth_dir: &Path, api: &str, token_file: &Path) -> Result<bool> {
    let config = Config::read(config)?;
    let token = std::fs::read_to_string(token_file).with_context(|| format!("reading {}", token_file.display()))?.trim().to_string();
    let api = Api { http: reqwest::Client::new(), base: api.trim_end_matches('/').to_string(), token };
    let k = api.get("/v1/now", &[]).await?["k"].as_u64().ok_or_else(|| anyhow!("/v1/now gave no K"))?;
    println!("standin-check: every question at K {k}");
    let mut cases = Vec::new();
    for c in config.instance.iter().filter(|c| c.project.is_some()) {
        let project = c.project.clone().unwrap_or_default();
        let truth = Truth::read(&truth_dir.join(format!("{}.jsonl", c.name)))?;
        let tokens = api.get(&format!("/v1/projects/{project}/tokens"), &[]).await?;
        let live: Vec<&Value> = tokens["tokens"].as_array().into_iter().flatten().filter(|t| t["live"] == json!(true)).collect();
        let [only] = live.as_slice() else { bail!("{project} should have one live token: {tokens}") };
        cases.push(Case { api: api.clone(), k, c: c.clone(), project, truth, token_name: only["name"].as_str().unwrap_or_default().into(), sender: only["sender"].as_str().unwrap_or_default().into() });
    }
    // The services of each instance, by their prefix: what no other project may hold.
    let prefixes: Vec<(String, String)> = config.instance.iter().map(|c| (c.name.clone(), c.web.service.trim_end_matches("web").to_string())).collect();
    let mut all_ok = true;
    for case in &cases {
        let name = case.c.name.as_str();
        all_ok &= say(name, 1, "requests by route and status", &case.requests().await);
        all_ok &= say(name, 2, "counters and the histogram over the run", &case.counters().await);
        all_ok &= say(name, 3, "stages", &case.stages().await);
        all_ok &= say(name, 4, "points of each family and export", &case.points().await);
        let by_id = case.traces_by_id().await.map_err(|e| e.to_string());
        let places = match (case.lines().await, &by_id) {
            (Ok(lines), Ok(traces)) => case.places(&lines, traces).await,
            (Err(e), _) => Err(e.to_string()),
            (_, Err(e)) => Err(e.clone()),
        };
        all_ok &= say(name, 5, "places and browsers on lines and server spans", &places);
        let traces = match &by_id {
            Ok(traces) => case.traces(traces).await,
            Err(e) => Err(e.clone()),
        };
        all_ok &= say(name, 6, "traces in each minute, and each by its ID", &traces);
        all_ok &= say(name, 7, "parts", &case.parts().await);
        all_ok &= say(name, 8, "a token alone", &case.token_alone().await);
        all_ok &= say(name, 9, "the parts add up", &case.add_up().await);
        let others: Vec<String> = prefixes.iter().filter(|(n, _)| n != name).map(|(_, p)| p.clone()).collect();
        all_ok &= say(name, 10, "apart", &case.apart(&others).await);
        all_ok &= say(name, 12, "everything was taken", &case.taken());
    }
    // Last: it makes a new version of each project.
    for case in &cases {
        all_ok &= say(&case.c.name, 11, "versions", &case.versions().await);
    }
    Ok(all_ok)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::IpAddr;

    use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
    use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceResponse};
    use opentelemetry_proto::tonic::collector::trace::v1::{ExportTracePartialSuccess, ExportTraceServiceResponse};
    use prost::Message;

    use std::collections::BTreeMap;

    use serde_json::json;

    use crate::standin::{AGENTS, Answer, Export, Instance, InstanceConfig, Maker, PLACES, Plan, PointsRow, Route, Service, Signal, Truth, add_up_of, points_against, rejected_of, values_at_end, visible_points};

    fn metrics_export(t_ns: u64, n: u64) -> Export {
        Export { t_ns, signal: "metrics".into(), points: [("requests".to_string(), n)].into(), lines: 0, spans: 0, answer: Answer { status: 200, rejected: 0 } }
    }

    #[test]
    fn check_4_counts_each_export_as_reads_take_it() {
        // A run from 100 to 300 that exported 4 points at 100 and 4 at 200.
        let truth = Truth { start_ns: 100, end_ns: 300, exports: vec![metrics_export(100, 4), metrics_export(200, 4)], ..Default::default() };
        let row = |seq, k, time_ns, n| PointsRow { seq, k, time_ns, name: "requests".into(), n };
        let run = (truth.start_ns, truth.end_ns);
        // The first export's first attempt stored half its points at K 10 and was voided; its
        // retry is whole at K 12. An earlier run's export, at 50, is not this run's.
        let rows = [row(0, 10, 100, 2), row(0, 12, 100, 4), row(1, 13, 200, 4), row(9, 3, 50, 4)];
        assert_eq!(points_against(&visible_points(&rows, &[(10, 11)], run), &truth), Ok(()), "the retry is what reads take");
        // A void copy, whole, with no retry: never read, so its export is missing.
        let rows = [row(0, 12, 100, 4), row(1, 20, 200, 4)];
        assert!(points_against(&visible_points(&rows, &[(20, 20)], run), &truth).is_err(), "a void copy alone is not stored");
        assert_eq!(points_against(&visible_points(&rows, &[], run), &truth), Ok(()));
    }

    #[test]
    fn check_9_holds_each_part_to_its_own_truth() {
        let by_part = |web: f64, store: f64| BTreeMap::from([(vec!["store".to_string()], store), (vec!["web".to_string()], web)]);
        let whole = |n: f64| BTreeMap::from([(vec![], n)]);
        // 30 requests, 12 of them to the store.
        assert_eq!(add_up_of(&by_part(30.0, 12.0), &whole(42.0), 30, 12), Ok(()));
        assert!(add_up_of(&by_part(12.0, 30.0), &whole(42.0), 30, 12).is_err(), "web's and store's totals swapped");
        assert!(add_up_of(&by_part(f64::NAN, 12.0), &whole(42.0), 30, 12).is_err(), "a value that is not a number");
        // A series with no value at the run's end is not answered.
        let answer = json!({ "series": [{ "labels": { "part": "web" }, "values": [null] }, { "labels": { "part": "store" }, "values": [12.0] }] });
        assert!(values_at_end(&answer, "requests", &["part"]).is_err(), "{:?}", values_at_end(&answer, "requests", &["part"]));
    }

    fn plans(seed: u64, n: usize) -> Vec<Plan> {
        let mut m = Maker::new("standin", seed);
        (0..n).map(|_| m.next()).collect()
    }

    #[test]
    fn the_same_seed_makes_the_same_requests() {
        let a = plans(1, 600);
        assert_eq!(a, plans(1, 600));
        assert_ne!(a, plans(2, 600), "another seed, other requests");
        let routes: BTreeSet<(Route, u16)> = a.iter().map(|p| (p.route, p.status)).collect();
        assert_eq!(routes, [(Route::Root, 200), (Route::Search, 200), (Route::Search, 500), (Route::Item, 200), (Route::Item, 404), (Route::Health, 200)].into(), "every route and status");
        let public = a.iter().filter(|p| PLACES.iter().any(|(ip, place)| place.is_some() && p.client_ip.starts_with(ip))).count() as f64 / a.len() as f64;
        assert!((0.72..0.88).contains(&public), "80% public: {public}");
        assert_eq!(a.iter().map(|p| p.user_agent.as_str()).collect::<BTreeSet<_>>(), AGENTS.iter().map(|a| a.0).collect(), "every agent");
        assert_eq!(a.iter().map(|p| &p.request_id).collect::<BTreeSet<_>>().len(), a.len(), "request IDs are each request's own");
        assert!(a.iter().all(|p| p.span_ids.len() == if p.route == Route::Item { 3 } else { 1 } && p.trace_id.len() == 32));
    }

    #[test]
    fn items_only_narrow() {
        let a = plans(3, 6_000);
        for p in &a {
            assert_eq!(p.item.is_some(), p.route == Route::Item && p.status == 200, "an item lands from each /item answered 200, and only from it");
            assert!(p.item.as_ref().is_none_or(|i| !i.output || i.curated), "an item is output only once curated");
        }
        let landed = a.iter().filter(|p| p.item.is_some()).count() as f64;
        let curated = a.iter().filter(|p| p.item.as_ref().is_some_and(|i| i.curated)).count() as f64;
        let output = a.iter().filter(|p| p.item.as_ref().is_some_and(|i| i.output)).count() as f64;
        assert!((0.76..0.84).contains(&(curated / landed)) && (0.86..0.94).contains(&(output / curated)), "{landed} landed, {curated} curated, {output} output");
    }

    #[test]
    fn the_places_are_the_pinned_databases() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/lab-cache/GeoIP2-City-Test.mmdb");
        assert!(path.exists(), "{} is missing: run lab/server/geo-db.sh test", path.display());
        let reader = maxminddb::Reader::open_readfile(&path).unwrap();
        for (ip, place) in PLACES {
            let at: IpAddr = ip.parse().unwrap();
            let found = reader.lookup(at).unwrap().decode::<maxminddb::geoip2::City>().unwrap().map(|c| (c.country.iso_code.unwrap_or_default().to_string(), c.city.names.english.unwrap_or_default().to_string()));
            match place {
                Some((country, city)) => assert_eq!(found, Some((country.to_string(), city.to_string())), "{ip} in the test database"),
                None => assert!(matches!(at, IpAddr::V4(v4) if v4.is_private() || v4.is_loopback()) && found.is_none(), "{ip} is private, and never placed"),
            }
        }
        assert_eq!(PLACES.iter().filter(|(_, p)| p.is_some()).count(), 4, "the test database's four cities");
    }

    #[test]
    fn an_export_answer_with_partial_success_is_counted_rejected() {
        let logs = ExportLogsServiceResponse { partial_success: Some(ExportLogsPartialSuccess { rejected_log_records: 3, error_message: "three".into() }) }.encode_to_vec();
        let metrics = ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points: 2, error_message: "two".into() }) }.encode_to_vec();
        let traces = ExportTraceServiceResponse { partial_success: Some(ExportTracePartialSuccess { rejected_spans: 1, error_message: "one".into() }) }.encode_to_vec();
        assert_eq!(rejected_of(Signal::Logs, &logs), Ok(3));
        assert_eq!(rejected_of(Signal::Metrics, &metrics), Ok(2));
        assert_eq!(rejected_of(Signal::Traces, &traces), Ok(1));
        assert_eq!(rejected_of(Signal::Logs, &ExportLogsServiceResponse::default().encode_to_vec()), Ok(0), "a whole success");
        assert!(rejected_of(Signal::Logs, b"\xff\xff\xff").is_err(), "an answer that is not OTLP's is not counted as taken");
    }

    #[tokio::test]
    async fn each_request_has_its_exact_spans() {
        let local = "127.0.0.1:0".parse().unwrap();
        let config = InstanceConfig { name: "t".into(), project: None, web: Service { service: "t-web".into(), listen: Some(local) }, store: Service { service: "t-store".into(), listen: Some(local) }, jobs: Service { service: "t-jobs".into(), listen: None }, token_file: "unused".into(), seed: 4 };
        let instance = Instance::start(&config).await.unwrap();
        let mut maker = Maker::new("t", 4);
        let item = std::iter::repeat_with(|| maker.next()).find(|p| p.route == Route::Item).unwrap();
        let root = std::iter::repeat_with(|| maker.next()).find(|p| p.route == Route::Root).unwrap();
        let item = instance.ask(item).await.unwrap();
        let root = instance.ask(root).await.unwrap();
        let kept = instance.take_spans();
        let found = |id: &str| kept.iter().find(|(_, s)| crate::standin::hex(&s.span_id) == id).unwrap_or_else(|| panic!("span {id} was kept"));

        let ids: Vec<&str> = item.spans.iter().map(|s| s.span_id.as_str()).collect();
        assert_eq!(item.spans.len(), 3, "the web's server span, its client span, and the store's server span");
        assert_eq!(item.spans.iter().map(|s| s.parent.as_deref()).collect::<Vec<_>>(), vec![None, Some(ids[0]), Some(ids[1])]);
        assert_eq!(item.spans.iter().map(|s| s.service.as_str()).collect::<Vec<_>>(), vec!["t-web", "t-web", "t-store"]);
        for s in &item.spans {
            let (service, span) = found(&s.span_id);
            assert_eq!((service.as_str(), crate::standin::hex(&span.trace_id), crate::standin::hex(&span.parent_span_id), span.start_time_unix_nano), (s.service.as_str(), item.trace_id.clone(), s.parent.clone().unwrap_or_default(), s.start_ns), "{s:?}");
        }
        assert_eq!(root.spans.len(), 1);
        let (_, span) = found(&root.spans[0].span_id);
        assert!(span.parent_span_id.is_empty() && crate::standin::hex(&span.trace_id) == root.trace_id);
        assert_eq!(kept.len(), 4, "no span the truth does not name");
        assert!(matches!((item.status, root.status), (200 | 404, 200)));
    }
}

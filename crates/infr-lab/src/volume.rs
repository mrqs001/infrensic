//! The volume gate's bulk request receipts and its separately timed OTLP listener trial.
//!
//! `volume-wire` encodes the made rows at each K as one request with the fixture's
//! declared string attributes. Its receipt identifies the signal and uncompressed bytes.
//! The listener trial uses `volume-send --capture` with the collector's original typed
//! requests before enrichment. It moves their event clocks and prepares their gzip bodies
//! before starting the timer. Stored-row input remains available for older callers.
//!
//! The rate is of rows: request N is due when the rows before it, at the rate, have had their
//! time. Workers take the requests in order, each when it is due; a request no worker was free
//! to send when it was due waits, and the wait is said (`lag`). The backlog counts requests
//! still awaiting dispatch when the offer window closes, before any optional drain.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span::Event};
use prost::Message;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::standin::Signal;
use sha2::{Digest, Sha256};

/// What `volume-send` is given.
#[derive(Clone, Debug, clap::Args)]
pub struct Config {
    /// The listener, `https://127.0.0.1:4318`.
    #[arg(long)]
    pub otlp: String,
    /// The authority the listener's certificate is signed by.
    #[arg(long)]
    pub ca: PathBuf,
    /// A file holding the ingest token, read and never printed.
    #[arg(long)]
    pub token_file: PathBuf,
    /// The hour's points, lines and spans, each a file of JSONEachRow in K's order (volume.sh writes them).
    #[arg(long, required_unless_present = "capture")]
    pub points: Option<PathBuf>,
    #[arg(long, required_unless_present = "capture")]
    pub logs: Option<PathBuf>,
    #[arg(long, required_unless_present = "capture")]
    pub spans: Option<PathBuf>,
    /// Index of original, decompressed OTLP exports for a typed listener trial.
    #[arg(long, conflicts_with_all = ["points", "logs", "spans"])]
    pub capture: Option<PathBuf>,
    /// Rows a second offered.
    #[arg(long)]
    pub rate: f64,
    /// How long requests are offered, in seconds.
    #[arg(long, default_value_t = 120)]
    pub seconds: u64,
    /// Additional time to begin requests already due when the offer window closed.
    #[arg(long, default_value_t = 0)]
    pub drain_ms: u64,
    /// Requests in flight at most.
    #[arg(long, default_value_t = 16)]
    pub workers: usize,
    /// The fixture's wall clock, in nanoseconds. Defaults to the system clock.
    #[arg(long)]
    pub at_ns: Option<u64>,
    /// Compress each prepared export with gzip before sending.
    #[arg(long)]
    pub gzip: bool,
    /// Where the summary is written, as JSON.
    #[arg(long)]
    pub out: PathBuf,
}

fn strings(map: &BTreeMap<String, String>) -> Vec<KeyValue> {
    map.iter().map(|(k, v)| KeyValue { key: k.clone(), value: Some(AnyValue { value: Some(Any::StringValue(v.clone())) }), ..Default::default() }).collect()
}

fn number(text: &str) -> f64 {
    text.parse().unwrap_or(f64::NAN)
}

fn id(text: &str) -> Vec<u8> {
    (0..text.len() / 2).filter_map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

/// A time moved by `by`, unless it is none.
fn moved(t: u64, by: u64) -> u64 {
    if t == 0 { 0 } else { t.saturating_add(by) }
}

#[derive(Deserialize)]
struct PointRow {
    k: u64,
    received_ns: u64,
    resource: BTreeMap<String, String>,
    scope: String,
    scope_version: String,
    name: String,
    unit: String,
    kind: String,
    temporality: String,
    monotonic: bool,
    time_ns: u64,
    start_ns: u64,
    no_value: bool,
    value: String,
    bounds: Vec<String>,
    counts: Vec<u64>,
    count: u64,
    sum: String,
    labels: BTreeMap<String, String>,
    #[serde(default)]
    ordinal: Option<usize>,
}

#[derive(Deserialize)]
struct LogRow {
    k: u64,
    received_ns: u64,
    resource: BTreeMap<String, String>,
    time_ns: u64,
    observed_ns: u64,
    severity_number: i32,
    severity_text: String,
    event_name: String,
    body: String,
    attrs: BTreeMap<String, String>,
    trace_id: String,
    span_id: String,
    #[serde(default)]
    ordinal: Option<usize>,
}

#[derive(Deserialize)]
struct SpanRow {
    k: u64,
    received_ns: u64,
    resource: BTreeMap<String, String>,
    trace_id: String,
    span_id: String,
    parent_span_id: String,
    name: String,
    kind: String,
    start_ns: u64,
    duration_ns: u64,
    status_code: String,
    status_message: String,
    attrs: BTreeMap<String, String>,
    event_times: Vec<u64>,
    event_names: Vec<String>,
    event_attrs: Vec<String>,
    #[serde(default)]
    ordinal: Option<usize>,
}

/// One stored request's rows, made into an OTLP request again when it is sent.
enum Rows {
    Captured(Signal, Captured, usize),
    Points(Vec<PointRow>),
    Logs(Vec<LogRow>),
    Spans(Vec<SpanRow>),
}

struct Request {
    received_ns: u64,
    rows: Rows,
}

impl Request {
    fn signal(&self) -> Signal {
        match self.rows {
            Rows::Captured(s, _, _) => s,
            Rows::Points(_) => Signal::Metrics,
            Rows::Logs(_) => Signal::Logs,
            Rows::Spans(_) => Signal::Traces,
        }
    }

    fn len(&self) -> usize {
        match &self.rows {
            Rows::Captured(_, _, n) => *n,
            Rows::Points(r) => r.len(),
            Rows::Logs(r) => r.len(),
            Rows::Spans(r) => r.len(),
        }
    }

    /// The request's body, with every time moved by `by`.
    fn body(&self, by: u64) -> Result<Vec<u8>> {
        Ok(match &self.rows {
            Rows::Captured(_, req, _) => {
                let mut export = req.clone();
                export.shift(by)?;
                export.bytes()
            }
            Rows::Points(rows) => points(rows, by).encode_to_vec(),
            Rows::Logs(rows) => logs(rows, by).encode_to_vec(),
            Rows::Spans(rows) => spans(rows, by).encode_to_vec(),
        })
    }
}

/// A captured collector export. Keep native attribute types, resource/scope
/// grouping and pre-enrichment fields. Only event clocks move between plays.
#[derive(Clone)]
enum Captured {
    Metrics(ExportMetricsServiceRequest),
    Logs(ExportLogsServiceRequest),
    Traces(ExportTraceServiceRequest),
}

impl Captured {
    fn shift(&mut self, by: u64) -> Result<usize> {
        let mut rows = 0;
        match self {
            Self::Metrics(req) => for rm in &mut req.resource_metrics {
                for scope in &mut rm.scope_metrics {
                    for metric in &mut scope.metrics {
                        macro_rules! points {
                            ($points:expr, $count:expr) => {
                                for p in &mut $points.data_points {
                                    rows += $count(&*p);
                                    p.time_unix_nano = moved(p.time_unix_nano, by);
                                    p.start_time_unix_nano = moved(p.start_time_unix_nano, by);
                                }
                            }
                        }
                        match metric.data.as_mut() {
                            Some(Data::Gauge(g)) => points!(g, |_| 1),
                            Some(Data::Sum(s)) => points!(s, |_| 1),
                            Some(Data::Histogram(h)) => points!(h, |_| 1),
                            Some(Data::Summary(s)) => points!(s, |p: &opentelemetry_proto::tonic::metrics::v1::SummaryDataPoint| p.quantile_values.len() + 2),
                            _ => bail!("capture includes an unsupported metric"),
                        }
                    }
                }
            },
            Self::Logs(req) => for r in &mut req.resource_logs {
                for scope in &mut r.scope_logs {
                    for l in &mut scope.log_records {
                        l.time_unix_nano = moved(l.time_unix_nano, by);
                        l.observed_time_unix_nano = moved(l.observed_time_unix_nano, by);
                        rows += 1;
                    }
                }
            },
            Self::Traces(req) => for r in &mut req.resource_spans {
                for scope in &mut r.scope_spans {
                    for s in &mut scope.spans {
                        s.start_time_unix_nano = moved(s.start_time_unix_nano, by);
                        s.end_time_unix_nano = moved(s.end_time_unix_nano, by);
                        for e in &mut s.events { e.time_unix_nano = moved(e.time_unix_nano, by); }
                        rows += 1;
                    }
                }
            },
        }
        Ok(rows)
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Metrics(r) => r.encode_to_vec(),
            Self::Logs(r) => r.encode_to_vec(),
            Self::Traces(r) => r.encode_to_vec(),
        }
    }
}

fn captured(index: &Path) -> Result<Vec<(u64, Request)>> {
    #[derive(Deserialize)]
    struct Entry { path: String, received_ns: u64, file: PathBuf }
    let mut all = Vec::new();
    for line in BufReader::new(std::fs::File::open(index)?).lines() {
        let e: Entry = serde_json::from_str(&line?)?;
        let bytes = std::fs::read(e.file)?;
        let (signal, mut export) = match e.path.as_str() {
            "/v1/metrics" => (Signal::Metrics, Captured::Metrics(ExportMetricsServiceRequest::decode(&bytes[..])?)),
            "/v1/logs" => (Signal::Logs, Captured::Logs(ExportLogsServiceRequest::decode(&bytes[..])?)),
            "/v1/traces" => (Signal::Traces, Captured::Traces(ExportTraceServiceRequest::decode(&bytes[..])?)),
            _ => bail!("capture path does not name an OTLP signal"),
        };
        let n = export.shift(0)?;
        if n > 0 {
            all.push((all.len() as u64, Request { received_ns: e.received_ns, rows: Rows::Captured(signal, export, n) }));
        }
    }
    Ok(all)
}

fn points(rows: &[PointRow], by: u64) -> ExportMetricsServiceRequest {
    let mut out = ExportMetricsServiceRequest::default();
    // OTLP ordinals follow the wire nesting. Group only adjacent equal keys.
    let mut previous: Option<&PointRow> = None;
    for r in rows {
        let resource_changed = previous.is_none_or(|p| p.resource != r.resource);
        let scope_changed = resource_changed || previous.is_none_or(|p| (p.scope.as_str(), p.scope_version.as_str()) != (r.scope.as_str(), r.scope_version.as_str()));
        let metric_changed = scope_changed || previous.is_none_or(|p| p.name != r.name || p.unit != r.unit || p.kind != r.kind || p.temporality != r.temporality || p.monotonic != r.monotonic);
        if resource_changed {
            out.resource_metrics.push(ResourceMetrics { resource: Some(Resource { attributes: strings(&r.resource), ..Default::default() }), ..Default::default() });
        }
        let rm = out.resource_metrics.last_mut().expect("the first row opened a resource");
        if scope_changed {
            rm.scope_metrics.push(ScopeMetrics { scope: Some(InstrumentationScope { name: r.scope.clone(), version: r.scope_version.clone(), ..Default::default() }), ..Default::default() });
        }
        let sm = rm.scope_metrics.last_mut().expect("the first resource row opened a scope");
        let temporality = match r.temporality.as_str() {
            "delta" => 1,
            "cumulative" => 2,
            _ => 0,
        };
        if metric_changed {
            let data = match r.kind.as_str() {
                "sum" => Data::Sum(Sum { data_points: Vec::new(), aggregation_temporality: temporality, is_monotonic: r.monotonic }),
                "histogram" => Data::Histogram(Histogram { data_points: Vec::new(), aggregation_temporality: temporality }),
                _ => Data::Gauge(Gauge { data_points: Vec::new() }),
            };
            sm.metrics.push(Metric { name: r.name.clone(), unit: r.unit.clone(), data: Some(data), ..Default::default() });
        }
        let flags = u32::from(r.no_value);
        let point = || NumberDataPoint { attributes: strings(&r.labels), start_time_unix_nano: moved(r.start_ns, by), time_unix_nano: moved(r.time_ns, by), flags, value: Some(number_data_point::Value::AsDouble(number(&r.value))), ..Default::default() };
        previous = Some(r);
        match sm.metrics.last_mut().and_then(|m| m.data.as_mut()) {
            Some(Data::Sum(s)) => s.data_points.push(point()),
            Some(Data::Gauge(g)) => g.data_points.push(point()),
            Some(Data::Histogram(h)) => h.data_points.push(HistogramDataPoint {
                attributes: strings(&r.labels),
                start_time_unix_nano: moved(r.start_ns, by),
                time_unix_nano: moved(r.time_ns, by),
                count: r.count,
                sum: Some(number(&r.sum)).filter(|s| !s.is_nan()),
                bucket_counts: r.counts.clone(),
                explicit_bounds: r.bounds.iter().map(|b| number(b)).collect(),
                flags,
                ..Default::default()
            }),
            _ => {}
        }
    }
    out
}

fn logs(rows: &[LogRow], by: u64) -> ExportLogsServiceRequest {
    let mut out = ExportLogsServiceRequest::default();
    let mut previous = None;
    for r in rows {
        if previous != Some(&r.resource) {
            previous = Some(&r.resource);
            out.resource_logs.push(ResourceLogs { resource: Some(Resource { attributes: strings(&r.resource), ..Default::default() }), scope_logs: vec![ScopeLogs::default()], ..Default::default() });
        }
        out.resource_logs.last_mut().expect("the first row opened a resource").scope_logs[0].log_records.push(LogRecord {
            time_unix_nano: moved(r.time_ns, by),
            observed_time_unix_nano: moved(r.observed_ns, by),
            severity_number: r.severity_number,
            severity_text: r.severity_text.clone(),
            body: Some(AnyValue { value: Some(Any::StringValue(r.body.clone())) }),
            attributes: strings(&r.attrs),
            trace_id: id(&r.trace_id),
            span_id: id(&r.span_id),
            event_name: r.event_name.clone(),
            ..Default::default()
        });
    }
    out
}

fn spans(rows: &[SpanRow], by: u64) -> ExportTraceServiceRequest {
    let kinds = ["unspecified", "internal", "server", "client", "producer", "consumer"];
    let statuses = ["unset", "ok", "error"];
    let mut out = ExportTraceServiceRequest::default();
    let mut previous = None;
    for r in rows {
        if previous != Some(&r.resource) {
            previous = Some(&r.resource);
            out.resource_spans.push(ResourceSpans { resource: Some(Resource { attributes: strings(&r.resource), ..Default::default() }), scope_spans: vec![ScopeSpans::default()], ..Default::default() });
        }
        let events = r.event_times.iter().zip(&r.event_names).zip(&r.event_attrs).map(|((t, name), attrs)| {
            let attrs: BTreeMap<String, Value> = serde_json::from_str(attrs).unwrap_or_default();
            Event { time_unix_nano: moved(*t, by), name: name.clone(), attributes: attrs.into_iter().map(|(k, v)| KeyValue { key: k, value: Some(AnyValue { value: Some(Any::StringValue(v.as_str().map_or_else(|| v.to_string(), str::to_string))) }), ..Default::default() }).collect(), ..Default::default() }
        });
        let start = moved(r.start_ns, by);
        out.resource_spans.last_mut().expect("the first row opened a resource").scope_spans[0].spans.push(Span {
            trace_id: id(&r.trace_id),
            span_id: id(&r.span_id),
            parent_span_id: id(&r.parent_span_id),
            name: r.name.clone(),
            kind: kinds.iter().position(|k| *k == r.kind).unwrap_or(0) as i32,
            start_time_unix_nano: start,
            end_time_unix_nano: start.saturating_add(r.duration_ns),
            attributes: strings(&r.attrs),
            events: events.collect(),
            status: Some(Status { code: statuses.iter().position(|s| *s == r.status_code).unwrap_or(0) as i32, message: r.status_message.clone() }),
            ..Default::default()
        });
    }
    out
}

/// A file's rows, one a line, gathered by K: each K one stored request.
fn requests<T: serde::de::DeserializeOwned>(path: &Path, k: fn(&T) -> u64, received: fn(&T) -> u64, wrap: fn(Vec<T>) -> Rows) -> Result<Vec<(u64, Request)>> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut out: Vec<(u64, Request)> = Vec::new();
    let mut open: Vec<T> = Vec::new();
    let close = |open: &mut Vec<T>, out: &mut Vec<(u64, Request)>| {
        if let Some(first) = open.first() {
            let (key, received_ns) = (k(first), received(first));
            out.push((key, Request { received_ns, rows: wrap(std::mem::take(open)) }));
        }
    };
    for (n, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let row: T = serde_json::from_str(&line).with_context(|| format!("{}:{}", path.display(), n + 1))?;
        if open.first().is_some_and(|f| k(f) != k(&row)) {
            close(&mut open, &mut out);
        }
        open.push(row);
    }
    close(&mut open, &mut out);
    Ok(out)
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// A client of the listener that trusts only the lab server's authority, its connections kept.
fn client(ca: &Path, workers: usize) -> Result<ureq::Agent> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};
    let pem = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
    let ca = Certificate::from_pem(&pem).map_err(|e| anyhow!("{}: {e}", ca.display()))?.to_owned();
    let tls = TlsConfig::builder().root_certs(RootCerts::new_with_certs(&[ca])).build();
    Ok(ureq::Agent::config_builder().https_only(true).http_status_as_error(false).timeout_global(Some(Duration::from_secs(60))).max_idle_connections_per_host(workers).tls_config(tls).build().into())
}

/// A complete request on the wire is identified by the signal and its *decompressed* bytes.
fn digest(path: &str, body: &[u8]) -> String {
    format!("{:x}", Sha256::new().chain_update(path).chain_update([0]).chain_update(body).finalize())
}

#[derive(Clone, Debug, clap::Args)]
pub struct Wire {
    #[arg(long, value_parser = ["points", "logs", "spans"])]
    pub signal: String,
    /// Send the same bytes to the paired Victoria OTLP endpoint.
    #[arg(long)]
    pub receiver: Option<String>,
    /// Keep the first whole request for a byte-identical replay through the listener.
    #[arg(long)]
    pub sample: Option<PathBuf>,
}

/// Rows arrive in K and ordinal order. Keep only one request in memory.
pub fn wire(c: &Wire) -> Result<()> {
    fn encode<T: serde::de::DeserializeOwned, M: Message>(
        c: &Wire, signal: Signal, key: fn(&T) -> (u64, u64, Option<usize>), body: fn(&[T], u64) -> M,
    ) -> Result<()> {
        use std::io::Write;
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).build().into();
        let path = match signal { Signal::Metrics => "/v1/metrics", Signal::Logs => "/v1/logs", Signal::Traces => "/v1/traces" };
        let mut manifest = std::io::BufWriter::new(std::io::stdout().lock());
        let mut sample = c.sample.as_ref();
        let mut emit = |request: &[T]| -> Result<()> {
            let Some(first) = request.first() else { return Ok(()) };
            let (k, received, _) = key(first);
            let bytes = body(request, 0).encode_to_vec();
            if let Some(path) = sample.take() { std::fs::write(path, &bytes)?; }
            if let Some(url) = &c.receiver {
                let mut post = agent.post(url).header("content-type", "application/x-protobuf");
                if matches!(signal, Signal::Logs) {
                    post = post.header("VL-Stream-Fields", "service.name,service.namespace,deployment.environment.name,k8s.namespace.name");
                }
                let mut response = post.send(&bytes[..]).context("Victoria did not take an export")?;
                let (rejected, why) = export_answer(signal, &response.body_mut().read_to_vec()?)?;
                if rejected != 0 || why.is_some() { bail!("Victoria partially rejected request at K {k}"); }
            }
            writeln!(manifest, "{k}\t{received}\t{}\t{}", request.len(), digest(path,&bytes))?;
            Ok(())
        };
        let mut request = Vec::new();
        let mut line = String::new();
        let mut input = std::io::stdin().lock();
        loop {
            line.clear();
            if input.read_line(&mut line)? == 0 { break; }
            let row: T = serde_json::from_str(&line).context("reading the wire manifest input")?;
            if request.first().is_some_and(|r| key(r).0 != key(&row).0) {
                emit(&request)?;
                request.clear();
            }
            let (k, _, ordinal) = key(&row);
            if ordinal != Some(request.len()) {
                bail!("request at K {k} has a missing or repeated ordinal");
            }
            request.push(row);
        }
        emit(&request)?;
        manifest.flush()?;
        Ok(())
    }
    match c.signal.as_str() {
        "points" => encode(c, Signal::Metrics, |r: &PointRow| (r.k,r.received_ns,r.ordinal), points),
        "logs" => encode(c, Signal::Logs, |r: &LogRow| (r.k,r.received_ns,r.ordinal), logs),
        "spans" => encode(c, Signal::Traces, |r: &SpanRow| (r.k,r.received_ns,r.ordinal), spans),
        _ => bail!("unknown wire manifest signal"),
    }
}

/// What one request came to.
struct Sent {
    index: usize,
    rows: usize,
    due_ms: f64,
    begun_ms: f64,
    ended_ms: f64,
    status: u16,
    rejected: u64,
    words: Option<String>,
}

fn export_answer(signal: Signal, bytes: &[u8]) -> Result<(u64, Option<String>)> {
    use opentelemetry_proto::tonic::collector::{logs, metrics, trace};
    let partial = match signal {
        Signal::Metrics => metrics::v1::ExportMetricsServiceResponse::decode(bytes)?.partial_success.map(|p| (p.rejected_data_points, p.error_message)),
        Signal::Logs => logs::v1::ExportLogsServiceResponse::decode(bytes)?.partial_success.map(|p| (p.rejected_log_records, p.error_message)),
        Signal::Traces => trace::v1::ExportTraceServiceResponse::decode(bytes)?.partial_success.map(|p| (p.rejected_spans, p.error_message)),
    };
    let (n, why) = partial.unwrap_or_default();
    Ok((u64::try_from(n).context("negative rejected row count")?, (!why.is_empty()).then_some(why)))
}

struct Prepared {
    due_ms: f64,
    rows: usize,
    path: &'static str,
    digest: String,
    body: Vec<u8>,
    signal: Signal,
}

fn quantile(values: &mut [f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[((values.len() - 1) as f64 * q).round() as usize])
}

pub fn send(c: &Config) -> Result<()> {
    if !c.rate.is_finite() || c.rate <= 0.0 || c.workers == 0 || c.seconds == 0 {
        bail!("volume-send: --rate must be above 0 and --workers at least 1");
    }
    let token = std::fs::read_to_string(&c.token_file).with_context(|| format!("the token, {}", c.token_file.display()))?.trim().to_string();
    let mut all = if let Some(index) = &c.capture {
        captured(index)?
    } else {
        let mut all = requests(c.points.as_deref().context("supply --points")?, |r: &PointRow| r.k, |r| r.received_ns, Rows::Points)?;
        all.extend(requests(c.logs.as_deref().context("supply --logs")?, |r: &LogRow| r.k, |r| r.received_ns, Rows::Logs)?);
        all.extend(requests(c.spans.as_deref().context("supply --spans")?, |r: &SpanRow| r.k, |r| r.received_ns, Rows::Spans)?);
        all
    };
    // In the order the hour received them.
    all.sort_by_key(|(k, r)| (r.received_ns, *k));
    let hour: Vec<Request> = all.into_iter().map(|(_, r)| r).collect();
    if hour.is_empty() {
        bail!("volume-send: the hour's files hold no rows");
    }
    let hour_rows: usize = hour.iter().map(Request::len).sum();
    eprintln!("volume-send: {} requests of {hour_rows} rows, played at {} rows a second for {} s with {} in flight at most", hour.len(), c.rate, c.seconds, c.workers);
    // When each request of the playing is due, in ms from the start: the rows before it, at the rate.
    let window_ms = c.seconds as f64 * 1000.0;
    let dispatch_until_ms = window_ms + c.drain_ms as f64;
    let mut due: Vec<(usize, f64)> = Vec::new();
    let mut before = 0usize;
    loop {
        let i = due.len() % hour.len();
        let at = before as f64 / c.rate * 1000.0;
        if at >= window_ms {
            break;
        }
        due.push((i, at));
        before += hour[i].len();
    }
    // The clock starts only after serialization, hashing and compression. Receipt digests
    // identify the exact decompressed bytes, even when workers arrive out of order.
    let mut prepared = Vec::with_capacity(due.len());
    let at_ns = c.at_ns.unwrap_or_else(now_ns);
    let gzip_input = c.out.with_extension("gzip-input");
    for (i, due_ms) in due {
        let r = &hour[i];
        let signal = r.signal();
        let path = match signal { Signal::Metrics => "/v1/metrics", Signal::Logs => "/v1/logs", Signal::Traces => "/v1/traces" };
        let mut body = r.body((at_ns + (due_ms * 1e6) as u64).saturating_sub(r.received_ns))?;
        let digest = digest(path, &body);
        if c.gzip {
            std::fs::write(&gzip_input, &body)?;
            let zipped = std::process::Command::new("gzip").args(["-nc1", "--"]).arg(&gzip_input).output()?;
            std::fs::remove_file(&gzip_input)?;
            if !zipped.status.success() { bail!("gzip could not prepare an export"); }
            body = zipped.stdout;
        }
        prepared.push(Prepared { due_ms, rows: r.len(), path, digest, body, signal });
    }
    let hour_count = hour.len();
    drop(hour);
    let agent = client(&c.ca, c.workers)?;
    let (due, token) = (Arc::new(prepared), Arc::new(token));
    let gzip = c.gzip;
    let next = Arc::new(AtomicUsize::new(0));
    let sent: Arc<Mutex<Vec<Sent>>> = Arc::new(Mutex::new(Vec::new()));
    let start = Instant::now();
    let ms = move || start.elapsed().as_secs_f64() * 1000.0;
    let mut threads = Vec::new();
    for _ in 0..c.workers {
        let (due, token, next, sent, agent, otlp) = (due.clone(), token.clone(), next.clone(), sent.clone(), agent.clone(), c.otlp.trim_end_matches('/').to_string());
        threads.push(std::thread::spawn(move || {
            loop {
                let n = next.fetch_add(1, Ordering::SeqCst);
                let Some(request) = due.get(n) else { break };
                let due_ms = request.due_ms;
                let wait = due_ms - ms();
                if wait > 0.0 {
                    std::thread::sleep(Duration::from_secs_f64(wait / 1000.0));
                }
                let begun_ms = ms();
                if begun_ms >= dispatch_until_ms {
                    break;
                }
                let url = format!("{otlp}{}", request.path);
                let mut post = agent.post(&url).header("content-type", "application/x-protobuf").header("authorization", format!("Bearer {token}"));
                if gzip { post = post.header("content-encoding", "gzip"); }
                let (status, rejected, words) = match post.send(&request.body[..]) {
                    Ok(mut answer) => {
                        let status = answer.status().as_u16();
                        let retry = answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).unwrap_or("absent").to_owned();
                        match answer.body_mut().read_to_vec() {
                            Err(e) => (status, request.rows as u64, Some(format!("cannot read the export response: {e}"))),
                            Ok(bytes) if status == 200 => match export_answer(request.signal, &bytes) {
                                Ok((n, words)) if n <= request.rows as u64 => (status, n, words),
                                _ => (status, request.rows as u64, Some("invalid OTLP response".into())),
                            },
                            Ok(bytes) => (status, 0, Some(format!("{} (Retry-After {retry})",
                                String::from_utf8_lossy(&bytes).chars().take(300).collect::<String>()))),
                        }
                    }
                    Err(e) => (0, 0, Some(e.to_string())),
                };
                sent.lock().unwrap().push(Sent { index: n, rows: request.rows, due_ms, begun_ms, ended_ms: ms(), status, rejected, words });
            }
        }));
    }
    for t in threads {
        t.join().map_err(|_| anyhow!("volume-send: a worker stopped"))?;
    }
    let sent = std::mem::take(&mut *sent.lock().unwrap());
    let begun = sent.len();
    let backlog = due.len() - sent.iter().filter(|s| s.begun_ms < window_ms).count();
    let mut statuses: BTreeMap<String, usize> = BTreeMap::new();
    let mut words: BTreeMap<String, usize> = BTreeMap::new();
    for s in &sent {
        *statuses.entry(s.status.to_string()).or_default() += 1;
        if let Some(w) = &s.words {
            *words.entry(format!("{}: {w}", s.status)).or_default() += 1;
        }
    }
    let taken: Vec<&Sent> = sent.iter().filter(|s| s.status == 200).collect();
    let rows_sent: usize = sent.iter().map(|s| s.rows).sum();
    let rows_taken: u64 = taken.iter().map(|s| s.rows as u64 - s.rejected.min(s.rows as u64)).sum();
    let rejected: u64 = sent.iter().filter(|s| s.status != 0).map(|s| if s.status==200 { s.rejected } else { s.rows as u64 }).sum();
    let unanswered: usize = sent.iter().filter(|s| s.status==0).map(|s| s.rows).sum();
    let mut events: Vec<(f64,i32)> = due.iter().map(|r| (r.due_ms,1)).collect();
    events.extend(sent.iter().map(|r| (r.begun_ms,-1)));
    events.sort_by(|a,b| a.0.total_cmp(&b.0));
    let mut queued = 0;
    let mut peak_queue = 0;
    for (_, change) in events {
        queued += change;
        peak_queue = peak_queue.max(queued);
    }
    let last_ms = sent.iter().map(|s| s.ended_ms).fold(0.0, f64::max);
    let mut latency: Vec<f64> = sent.iter().map(|s| s.ended_ms - s.begun_ms).collect();
    let mut lag: Vec<f64> = sent.iter().map(|s| s.begun_ms - s.due_ms).collect();
    let offered: usize = due.iter().map(|r| r.rows).sum();
    let round = |v: Option<f64>| v.map(|x| (x * 10.0).round() / 10.0);
    let intervals: Vec<_> = (0..c.seconds).step_by(10).map(|sec| {
        let within = |ms: f64| ms >= sec as f64 * 1000.0 && ms < ((sec + 10).min(c.seconds) as f64 * 1000.0);
        json!({"from_s":sec, "due":due.iter().filter(|r| within(r.due_ms)).map(|r|r.rows).sum::<usize>(),
            "begun":sent.iter().filter(|r| within(r.begun_ms)).map(|r|r.rows).sum::<usize>(),
            "taken":taken.iter().filter(|r| within(r.ended_ms)).map(|r|r.rows as u64 - r.rejected.min(r.rows as u64)).sum::<u64>()})
    }).collect();
    let receipts: Vec<_> = taken.iter().filter(|s| s.words.is_none() && s.rejected == 0).map(|s| {
        let r = &due[s.index];
        json!({"digest":r.digest,"path":r.path,"rows":r.rows})
    }).collect();
    let summary = json!({
        "receipts": receipts,
        "intervals": intervals,
        "gzip": gzip,
        "offered_rows_per_s": c.rate,
        "seconds": c.seconds,
        "workers": c.workers,
        "hour": { "requests": hour_count, "rows": hour_rows },
        "requests_due": due.len(),
        "rows_due": offered,
        "requests_begun": begun,
        "backlog_requests": backlog,
        "rows_sent": rows_sent,
        "rows_taken": rows_taken,
        "rows_rejected": rejected,
        "rows_unanswered": unanswered,
        "peak_due_unsent": peak_queue,
        "taken_after_window": taken.iter().filter(|r| r.ended_ms>=window_ms).map(|r|r.rows as u64-r.rejected.min(r.rows as u64)).sum::<u64>(),
        "last_answer_ms": round(Some(last_ms)),
        "held_rows_per_s": if last_ms > 0.0 { (rows_taken as f64 / (last_ms / 1000.0)).round() } else { 0.0 },
        "statuses": statuses,
        "words": words,
        "latency_ms": { "p50": round(quantile(&mut latency, 0.5)), "p95": round(quantile(&mut latency, 0.95)), "max": round(quantile(&mut latency, 1.0)) },
        "lag_ms": { "p50": round(quantile(&mut lag, 0.5)), "p95": round(quantile(&mut lag, 0.95)), "max": round(quantile(&mut lag, 1.0)) },
    });
    std::fs::write(&c.out, serde_json::to_string_pretty(&summary)?).with_context(|| format!("writing {}", c.out.display()))?;
    println!("{summary}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(k: u64, resource: &str, name: &str, kind: &str, time_ns: u64) -> String {
        json!({ "k": k, "received_ns": 1_000, "resource": { "service.name": resource }, "scope": "s", "scope_version": "1", "name": name, "unit": "", "kind": kind, "temporality": if kind == "gauge" { "none" } else { "cumulative" }, "monotonic": kind != "gauge", "time_ns": time_ns, "start_ns": 0, "no_value": false, "value": "nan", "bounds": ["0.5", "1"], "counts": [1, 2, 3], "count": 6, "sum": "2.5", "labels": { "route": "/a" } }).to_string()
    }

    #[test]
    fn captured_exports_keep_native_types_and_zero_times() {
        let typed = KeyValue {
            key: "attempts".into(),
            value: Some(AnyValue { value: Some(Any::IntValue(3)) }),
            ..Default::default()
        };
        let mut export = Captured::Logs(ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                scope_logs: vec![ScopeLogs {
                    log_records: vec![LogRecord {
                        observed_time_unix_nano: 500,
                        attributes: vec![typed.clone()],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        });
        assert_eq!(export.shift(100).unwrap(), 1);
        let decoded=ExportLogsServiceRequest::decode(export.bytes().as_slice()).unwrap();
        let line=&decoded.resource_logs[0].scope_logs[0].log_records[0];
        assert_eq!((line.time_unix_nano,line.observed_time_unix_nano),(0,600));
        assert_eq!(line.attributes,[typed]);
    }

    #[test]
    fn a_malformed_success_and_a_partial_success_are_visible() {
        use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
        assert!(export_answer(Signal::Logs, &[255]).is_err());
        let body = ExportLogsServiceResponse { partial_success: Some(ExportLogsPartialSuccess { rejected_log_records: 2, error_message: "two expired lines".into() }) }.encode_to_vec();
        assert_eq!(export_answer(Signal::Logs, &body).unwrap(), (2, Some("two expired lines".into())));
    }

    #[test]
    fn each_k_is_one_request_and_its_rows_are_sent_whole_and_moved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("points.jsonl");
        let lines = [point(7, "web", "up", "gauge", 900), point(7, "web", "hits", "sum", 900), point(7, "store", "hits", "sum", 950), point(7, "web", "took", "histogram", 900), point(9, "web", "up", "gauge", 990)];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let got = requests(&path, |r: &PointRow| r.k, |r| r.received_ns, Rows::Points).unwrap();
        assert_eq!(got.iter().map(|(k, r)| (*k, r.len())).collect::<Vec<_>>(), vec![(7, 4), (9, 1)]);
        let sent = ExportMetricsServiceRequest::decode(&got[0].1.body(100).unwrap()[..]).unwrap();
        // Reappearing resources start a new envelope so decode preserves each ordinal.
        assert_eq!(sent.resource_metrics.len(), 3);
        let web = &sent.resource_metrics[0].scope_metrics[0].metrics;
        assert_eq!(web.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["up", "hits"]);
        assert_eq!(sent.resource_metrics[1].scope_metrics[0].metrics.len(), 1);
        match sent.resource_metrics[2].scope_metrics[0].metrics[0].data.as_ref().unwrap() {
            Data::Histogram(h) => {
                let p = &h.data_points[0];
                assert_eq!((p.time_unix_nano, p.start_time_unix_nano, p.count, p.bucket_counts.clone(), p.explicit_bounds.clone(), p.sum), (1000, 0, 6, vec![1, 2, 3], vec![0.5, 1.0], Some(2.5)));
                assert_eq!(h.aggregation_temporality, 2);
            }
            other => panic!("not a histogram: {other:?}"),
        }
        match web[0].data.as_ref().unwrap() {
            Data::Gauge(g) => assert!(matches!(g.data_points[0].value, Some(number_data_point::Value::AsDouble(v)) if v.is_nan())),
            other => panic!("not a gauge: {other:?}"),
        }
    }

    #[test]
    fn lines_and_spans_keep_their_ids_as_bytes_and_their_kinds() {
        let log: LogRow = serde_json::from_value(json!({ "k": 1, "received_ns": 5, "resource": {}, "time_ns": 0, "observed_ns": 4, "severity_number": 9, "severity_text": "INFO", "event_name": "", "body": "hi", "attrs": { "route": "/a" }, "trace_id": "0af7651916cd43dd8448eb211c80319c", "span_id": "b7ad6b7169203331" })).unwrap();
        let sent = logs(&[log], 10);
        let record = &sent.resource_logs[0].scope_logs[0].log_records[0];
        assert_eq!((record.time_unix_nano, record.observed_time_unix_nano, record.trace_id.len(), record.span_id.len()), (0, 14, 16, 8));
        let span: SpanRow = serde_json::from_value(json!({ "k": 2, "received_ns": 5, "resource": {}, "trace_id": "0af7651916cd43dd8448eb211c80319c", "span_id": "b7ad6b7169203331", "parent_span_id": "", "name": "GET", "kind": "server", "start_ns": 3, "duration_ns": 2, "status_code": "error", "status_message": "no", "attrs": {}, "event_times": [4], "event_names": ["e"], "event_attrs": ["{\"a\":1}"] })).unwrap();
        let sent = spans(&[span], 10);
        let s = &sent.resource_spans[0].scope_spans[0].spans[0];
        assert_eq!((s.kind, s.start_time_unix_nano, s.end_time_unix_nano, s.status.as_ref().unwrap().code, s.parent_span_id.len(), s.events[0].time_unix_nano), (2, 13, 15, 2, 0, 14));
    }
}

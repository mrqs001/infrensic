//! What an OTLP request becomes: rows for one of the app tables, from a protobuf body as the
//! OpenTelemetry Collector's `otlphttp` exporter sends it.
//!
//! Attribute values are stored as text, but a value's type is part of every identity made from
//! it, so the int `1` and the string `"1"` never become one series.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point};
use prost::Message;

/// At most this much once decompressed.
pub const MAX_BODY_BYTES: u64 = 16 * 1024 * 1024;
/// At most this many rows from one request, so that its insert is one block.
pub const MAX_ROWS: usize = 100_000;
/// At most this many bytes in a request's rows, counting its resource once on every row.
pub const MAX_EXPANDED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Signal {
    Metrics,
    Logs,
    Traces,
}

impl Signal {
    pub fn from_path(path: &str) -> Option<Signal> {
        match path {
            "/v1/metrics" => Some(Signal::Metrics),
            "/v1/logs" => Some(Signal::Logs),
            "/v1/traces" => Some(Signal::Traces),
            _ => None,
        }
    }

    pub fn path(self) -> &'static str {
        match self {
            Signal::Metrics => "/v1/metrics",
            Signal::Logs => "/v1/logs",
            Signal::Traces => "/v1/traces",
        }
    }
}

/// Why a request is refused whole.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// 400: not an OTLP request of this signal, or not one this reads.
    Malformed(String),
    /// 413: larger than this takes.
    TooLarge(String),
}

/// What every row carries about where it came from.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Origin {
    /// The resource's `service.name`, or empty.
    pub service: String,
    pub resource: BTreeMap<String, String>,
    /// The resource's typed attributes and, for a log line, its `log.file.path`.
    pub source_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointKind {
    Gauge,
    Sum,
    Histogram,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Temporality {
    None,
    Cumulative,
    Delta,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PointRow {
    pub origin: Arc<Origin>,
    pub name: String,
    pub unit: String,
    pub kind: PointKind,
    pub temporality: Temporality,
    pub monotonic: bool,
    pub scope: String,
    pub scope_version: String,
    pub stream_id: u64,
    pub time_ns: u64,
    pub start_ns: u64,
    /// The point says it has no recorded value: its stream ended.
    pub no_value: bool,
    pub value: f64,
    /// A histogram's explicit bounds, and its count in each bucket: one more count than bounds.
    pub bounds: Vec<f64>,
    pub counts: Vec<u64>,
    pub count: u64,
    pub sum: f64,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogRow {
    pub origin: Arc<Origin>,
    pub time_ns: u64,
    pub observed_ns: u64,
    pub severity_number: i32,
    pub severity_text: String,
    pub event_name: String,
    pub body: String,
    pub attrs: BTreeMap<String, String>,
    pub trace_id: String,
    pub span_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpanEvent {
    pub time_ns: u64,
    pub name: String,
    /// The event's attributes as a JSON object.
    pub attrs: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpanRow {
    pub origin: Arc<Origin>,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: String,
    pub name: String,
    pub kind: String,
    pub start_ns: u64,
    pub duration_ns: u64,
    pub status_code: String,
    pub status_message: String,
    pub attrs: BTreeMap<String, String>,
    pub events: Vec<SpanEvent>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AppRows {
    Points(Vec<PointRow>),
    Logs(Vec<LogRow>),
    Spans(Vec<SpanRow>),
}

impl AppRows {
    pub fn len(&self) -> usize {
        match self {
            AppRows::Points(r) => r.len(),
            AppRows::Logs(r) => r.len(),
            AppRows::Spans(r) => r.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A request's rows, and what of it was not kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    pub rows: AppRows,
    /// Data points not kept, with why: exponential histograms.
    pub rejected_points: u64,
    pub rejected_why: Option<String>,
}

/// A log line's time: its own, or when it was observed. Retention and windows go by it.
pub fn log_time(row: &LogRow) -> u64 {
    if row.time_ns > 0 { row.time_ns } else { row.observed_ns }
}

/// Undoes `Content-Encoding`, reading no more than the limit.
pub fn unpack(body: &[u8], encoding: Option<&str>) -> Result<Vec<u8>, Refused> {
    match encoding.map(str::trim).filter(|e| !e.is_empty() && *e != "identity") {
        None => {
            if body.len() as u64 > MAX_BODY_BYTES {
                return Err(Refused::TooLarge(format!("the body is over {MAX_BODY_BYTES} bytes")));
            }
            Ok(body.to_vec())
        }
        Some("gzip") => {
            let mut out = Vec::new();
            // Every member, as gzip allows several one after another: a decoder of one would stop after the first.
            let read = flate2::read::MultiGzDecoder::new(body).take(MAX_BODY_BYTES + 1).read_to_end(&mut out);
            match read {
                Ok(n) if n as u64 > MAX_BODY_BYTES => Err(Refused::TooLarge(format!("the body is over {MAX_BODY_BYTES} bytes once decompressed"))),
                Ok(_) => Ok(out),
                Err(e) => Err(Refused::Malformed(format!("the body is not valid gzip: {e}"))),
            }
        }
        Some(other) => Err(Refused::Malformed(format!("the body's encoding {other:?} is not one this reads: send it uncompressed or gzip"))),
    }
}

/// The rows of one request of a signal, from its decompressed protobuf body.
pub fn decode(signal: Signal, body: &[u8]) -> Result<Decoded, Refused> {
    let malformed = |e: prost::DecodeError| Refused::Malformed(format!("the body is not an OTLP {signal:?} request: {e}"));
    let resource_bytes = |r: Option<&opentelemetry_proto::tonic::resource::v1::Resource>| r.map_or(0, |r| r.encoded_len() as u64);
    // Measured before a row is made: how many rows, and their bytes with what each row carries
    // copied onto it. A small resource or scope on many rows is cheap on the wire and large in rows.
    let within = |rows: u64, bytes: u64| {
        if rows > MAX_ROWS as u64 {
            return Err(Refused::TooLarge(format!("the request would make {rows} rows, over {MAX_ROWS}: send smaller batches")));
        }
        if bytes > MAX_EXPANDED_BYTES {
            return Err(Refused::TooLarge(format!("the request's rows would take {bytes} bytes, counting its resource on each and its scope on each point, over {MAX_EXPANDED_BYTES}: send smaller batches or a smaller resource")));
        }
        Ok(())
    };
    match signal {
        Signal::Metrics => {
            let request = ExportMetricsServiceRequest::decode(body).map_err(malformed)?;
            let (mut rows, mut bytes) = (0u64, 0u64);
            for rm in &request.resource_metrics {
                let resource = resource_bytes(rm.resource.as_ref());
                bytes += rm.encoded_len() as u64;
                for sm in &rm.scope_metrics {
                    let scope = sm.scope.as_ref().map_or(0, |s| (s.name.len() + s.version.len()) as u64);
                    for m in &sm.metrics {
                        let points = match &m.data {
                            Some(Data::Gauge(g)) => g.data_points.len() as u64,
                            Some(Data::Sum(x)) => x.data_points.len() as u64,
                            Some(Data::Histogram(h)) => h.data_points.len() as u64,
                            Some(Data::Summary(x)) => x.data_points.iter().map(|p| p.quantile_values.len() as u64 + 2).sum(),
                            _ => 0,
                        };
                        // Each point carries the resource, the scope's name and version, and the metric's name and unit.
                        rows += points;
                        bytes += points * (resource + scope + (m.name.len() + m.unit.len()) as u64);
                    }
                }
            }
            within(rows, bytes)?;
            Ok(metrics(request))
        }
        Signal::Logs => {
            let request = ExportLogsServiceRequest::decode(body).map_err(malformed)?;
            let (mut rows, mut bytes) = (0u64, 0u64);
            for rl in &request.resource_logs {
                let n: u64 = rl.scope_logs.iter().map(|sl| sl.log_records.len() as u64).sum();
                rows += n;
                bytes += resource_bytes(rl.resource.as_ref()) * n + rl.encoded_len() as u64;
            }
            within(rows, bytes)?;
            Ok(Decoded { rows: AppRows::Logs(logs(request)), rejected_points: 0, rejected_why: None })
        }
        Signal::Traces => {
            let request = ExportTraceServiceRequest::decode(body).map_err(malformed)?;
            let (mut rows, mut bytes) = (0u64, 0u64);
            for rs in &request.resource_spans {
                let n: u64 = rs.scope_spans.iter().map(|ss| ss.spans.len() as u64).sum();
                rows += n;
                bytes += resource_bytes(rs.resource.as_ref()) * n + rs.encoded_len() as u64;
            }
            within(rows, bytes)?;
            Ok(Decoded { rows: AppRows::Spans(spans(request)), rejected_points: 0, rejected_why: None })
        }
    }
}

/// Makes a request's sources and streams its sender's: the same resource sent by two senders is
/// two sources, and the same stream two streams. Done when the rows are stored.
pub fn of_sender(rows: &mut AppRows, sender: u128) {
    let id = sender.to_le_bytes();
    let mix = |x: u64| identity([id.as_slice(), x.to_le_bytes().as_slice()]);
    // Rows of one source share one origin, as they were decoded.
    let mut origins: BTreeMap<u64, Arc<Origin>> = BTreeMap::new();
    let mut own = |o: &mut Arc<Origin>| {
        let mixed = origins.entry(o.source_id).or_insert_with(|| Arc::new(Origin { source_id: mix(o.source_id), ..(**o).clone() }));
        *o = mixed.clone();
    };
    match rows {
        AppRows::Points(r) => r.iter_mut().for_each(|p| {
            own(&mut p.origin);
            p.stream_id = mix(p.stream_id);
        }),
        AppRows::Logs(r) => r.iter_mut().for_each(|l| own(&mut l.origin)),
        AppRows::Spans(r) => r.iter_mut().for_each(|s| own(&mut s.origin)),
    }
}

/// An attribute value as text, and a tag for its type.
pub fn value(v: Option<&AnyValue>) -> (char, String) {
    match v.and_then(|v| v.value.as_ref()) {
        None => ('n', String::new()),
        Some(Value::StringValue(s)) => ('s', s.clone()),
        Some(Value::BoolValue(b)) => ('b', b.to_string()),
        Some(Value::IntValue(i)) => ('i', i.to_string()),
        Some(Value::DoubleValue(d)) => ('d', d.to_string()),
        Some(Value::BytesValue(b)) => ('y', serde_json::Value::String(hex(b)).to_string()),
        Some(Value::ArrayValue(_)) => ('a', json(v).to_string()),
        Some(Value::KvlistValue(_)) => ('m', json(v).to_string()),
        // An index into a profile's string table: meaningless outside one, kept as the number it is.
        Some(Value::StringValueStrindex(i)) => ('x', i.to_string()),
    }
}

/// A value as JSON: what an array, a key-value list or bytes is stored as.
fn json(v: Option<&AnyValue>) -> serde_json::Value {
    use serde_json::Value as J;
    match v.and_then(|v| v.value.as_ref()) {
        None => J::Null,
        Some(Value::StringValue(s)) => J::String(s.clone()),
        Some(Value::BoolValue(b)) => J::Bool(*b),
        Some(Value::IntValue(i)) => J::from(*i),
        Some(Value::DoubleValue(d)) => serde_json::Number::from_f64(*d).map_or(J::Null, J::Number),
        Some(Value::BytesValue(b)) => J::String(hex(b)),
        Some(Value::ArrayValue(a)) => J::Array(a.values.iter().map(|x| json(Some(x))).collect()),
        Some(Value::KvlistValue(l)) => J::Object(l.values.iter().map(|kv| (kv.key.clone(), json(kv.value.as_ref()))).collect()),
        Some(Value::StringValueStrindex(i)) => J::from(*i),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Attributes as text, and their typed form for identities, both by key.
fn attributes(kvs: &[KeyValue]) -> (BTreeMap<String, String>, BTreeMap<String, (char, String)>) {
    let typed: BTreeMap<String, (char, String)> = kvs.iter().map(|kv| (kv.key.clone(), value(kv.value.as_ref()))).collect();
    (typed.iter().map(|(k, (_, v))| (k.clone(), v.clone())).collect(), typed)
}

/// An identity from parts: each part's length, then the part, so no two lists of parts meet.
fn identity<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part);
    }
    xxhash_rust::xxh3::xxh3_64(&bytes)
}

fn typed_parts(typed: &BTreeMap<String, (char, String)>) -> Vec<Vec<u8>> {
    typed.iter().flat_map(|(k, (t, v))| [k.as_bytes().to_vec(), vec![*t as u8], v.as_bytes().to_vec()]).collect()
}

fn origin(resource: Option<&opentelemetry_proto::tonic::resource::v1::Resource>, log_path: Option<&str>) -> Arc<Origin> {
    let kvs = resource.map(|r| r.attributes.as_slice()).unwrap_or_default();
    let (plain, typed) = attributes(kvs);
    let mut parts = typed_parts(&typed);
    if let Some(path) = log_path {
        parts.push(b"log.file.path".to_vec());
        parts.push(path.as_bytes().to_vec());
    }
    let source_id = identity(parts.iter().map(Vec::as_slice));
    let service = typed.get("service.name").filter(|(t, _)| *t == 's').map(|(_, v)| v.clone()).unwrap_or_default();
    Arc::new(Origin { service, resource: plain, source_id })
}

fn metrics(request: ExportMetricsServiceRequest) -> Decoded {
    let mut rows = Vec::new();
    let mut rejected = 0u64;
    for rm in &request.resource_metrics {
        let origin = origin(rm.resource.as_ref(), None);
        for sm in &rm.scope_metrics {
            let (scope, scope_version) = sm.scope.as_ref().map(|s| (s.name.clone(), s.version.clone())).unwrap_or_default();
            for m in &sm.metrics {
                let base = |name: &str, kind: PointKind, temporality: Temporality, monotonic: bool, attrs: &[KeyValue], extra: Option<(&str, String)>, time_ns: u64, start_ns: u64, flags: u32| {
                    let (mut labels, mut typed) = attributes(attrs);
                    if let Some((k, v)) = extra {
                        labels.insert(k.to_string(), v.clone());
                        typed.insert(k.to_string(), ('s', v));
                    }
                    let kind_tag = format!("{kind:?}/{temporality:?}/{monotonic}");
                    let source = origin.source_id.to_le_bytes();
                    let mut parts: Vec<Vec<u8>> = vec![source.to_vec(), scope.as_bytes().to_vec(), scope_version.as_bytes().to_vec(), name.as_bytes().to_vec(), m.unit.as_bytes().to_vec(), kind_tag.into_bytes()];
                    parts.extend(typed_parts(&typed));
                    PointRow {
                        origin: origin.clone(),
                        name: name.to_string(),
                        unit: m.unit.clone(),
                        kind,
                        temporality,
                        monotonic,
                        scope: scope.clone(),
                        scope_version: scope_version.clone(),
                        stream_id: identity(parts.iter().map(Vec::as_slice)),
                        time_ns,
                        start_ns,
                        no_value: flags & 1 == 1,
                        value: 0.0,
                        bounds: Vec::new(),
                        counts: Vec::new(),
                        count: 0,
                        sum: 0.0,
                        labels,
                    }
                };
                let temporality = |t: i32| match t {
                    1 => Temporality::Delta,
                    2 => Temporality::Cumulative,
                    _ => Temporality::None,
                };
                let number = |p: &opentelemetry_proto::tonic::metrics::v1::NumberDataPoint| match p.value {
                    Some(number_data_point::Value::AsDouble(d)) => d,
                    Some(number_data_point::Value::AsInt(i)) => i as f64,
                    None => f64::NAN,
                };
                match &m.data {
                    Some(Data::Gauge(g)) => {
                        for p in &g.data_points {
                            let mut row = base(&m.name, PointKind::Gauge, Temporality::None, false, &p.attributes, None, p.time_unix_nano, p.start_time_unix_nano, p.flags);
                            row.value = number(p);
                            rows.push(row);
                        }
                    }
                    Some(Data::Sum(s)) => {
                        for p in &s.data_points {
                            let mut row = base(&m.name, PointKind::Sum, temporality(s.aggregation_temporality), s.is_monotonic, &p.attributes, None, p.time_unix_nano, p.start_time_unix_nano, p.flags);
                            row.value = number(p);
                            rows.push(row);
                        }
                    }
                    Some(Data::Histogram(h)) => {
                        for p in &h.data_points {
                            let mut row = base(&m.name, PointKind::Histogram, temporality(h.aggregation_temporality), true, &p.attributes, None, p.time_unix_nano, p.start_time_unix_nano, p.flags);
                            row.bounds = p.explicit_bounds.clone();
                            row.counts = p.bucket_counts.clone();
                            row.count = p.count;
                            row.sum = p.sum.unwrap_or(f64::NAN);
                            rows.push(row);
                        }
                    }
                    Some(Data::Summary(s)) => {
                        // As Prometheus keeps a summary: a gauge per quantile, and a sum and a count that only grow.
                        for p in &s.data_points {
                            for q in &p.quantile_values {
                                let mut row = base(&m.name, PointKind::Gauge, Temporality::None, false, &p.attributes, Some(("quantile", q.quantile.to_string())), p.time_unix_nano, p.start_time_unix_nano, p.flags);
                                row.value = q.value;
                                rows.push(row);
                            }
                            let mut sum = base(&format!("{}_sum", m.name), PointKind::Sum, Temporality::Cumulative, true, &p.attributes, None, p.time_unix_nano, p.start_time_unix_nano, p.flags);
                            sum.value = p.sum;
                            rows.push(sum);
                            let mut count = base(&format!("{}_count", m.name), PointKind::Sum, Temporality::Cumulative, true, &p.attributes, None, p.time_unix_nano, p.start_time_unix_nano, p.flags);
                            count.value = p.count as f64;
                            rows.push(count);
                        }
                    }
                    Some(Data::ExponentialHistogram(e)) => rejected += e.data_points.len() as u64,
                    None => {}
                }
            }
        }
    }
    let rejected_why = (rejected > 0).then(|| format!("{rejected} points of exponential histograms are not kept: send explicit-bucket histograms"));
    Decoded { rows: AppRows::Points(rows), rejected_points: rejected, rejected_why }
}

/// Hex of a trace or span ID of the right length, or empty.
fn id_hex(bytes: &[u8], len: usize) -> String {
    if bytes.len() == len && bytes.iter().any(|b| *b != 0) { hex(bytes) } else { String::new() }
}

/// A trace or span ID written as text in an attribute, when it is hex of the right length.
fn id_text(text: Option<&String>, len: usize) -> String {
    match text {
        Some(t) if t.len() == len * 2 && t.bytes().all(|b| b.is_ascii_hexdigit()) && t.bytes().any(|b| b != b'0') => t.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn logs(request: ExportLogsServiceRequest) -> Vec<LogRow> {
    let mut rows = Vec::new();
    for rl in &request.resource_logs {
        for sl in &rl.scope_logs {
            for l in &sl.log_records {
                let (attrs, _) = attributes(&l.attributes);
                let origin = origin(rl.resource.as_ref(), attrs.get("log.file.path").map(String::as_str));
                let body = match l.body.as_ref().and_then(|b| b.value.as_ref()) {
                    Some(Value::StringValue(s)) => s.clone(),
                    None => String::new(),
                    Some(_) => json(l.body.as_ref()).to_string(),
                };
                // JSON log bodies can carry trace and span IDs as fields.
                let trace_id = Some(id_hex(&l.trace_id, 16)).filter(|t| !t.is_empty()).unwrap_or_else(|| id_text(attrs.get("trace_id"), 16));
                let span_id = Some(id_hex(&l.span_id, 8)).filter(|t| !t.is_empty()).unwrap_or_else(|| id_text(attrs.get("span_id"), 8));
                rows.push(LogRow {
                    origin,
                    time_ns: l.time_unix_nano,
                    observed_ns: l.observed_time_unix_nano,
                    severity_number: l.severity_number,
                    severity_text: l.severity_text.clone(),
                    event_name: l.event_name.clone(),
                    body,
                    attrs,
                    trace_id,
                    span_id,
                });
            }
        }
    }
    rows
}

fn spans(request: ExportTraceServiceRequest) -> Vec<SpanRow> {
    let kinds = ["unspecified", "internal", "server", "client", "producer", "consumer"];
    let statuses = ["unset", "ok", "error"];
    let mut rows = Vec::new();
    for rs in &request.resource_spans {
        let origin = origin(rs.resource.as_ref(), None);
        for ss in &rs.scope_spans {
            for s in &ss.spans {
                let (attrs, _) = attributes(&s.attributes);
                let status = s.status.as_ref();
                rows.push(SpanRow {
                    origin: origin.clone(),
                    trace_id: id_hex(&s.trace_id, 16),
                    span_id: id_hex(&s.span_id, 8),
                    parent_span_id: id_hex(&s.parent_span_id, 8),
                    name: s.name.clone(),
                    kind: kinds.get(s.kind as usize).copied().unwrap_or("unspecified").to_string(),
                    start_ns: s.start_time_unix_nano,
                    duration_ns: s.end_time_unix_nano.saturating_sub(s.start_time_unix_nano),
                    status_code: status.and_then(|st| statuses.get(st.code as usize)).copied().unwrap_or("unset").to_string(),
                    status_message: status.map(|st| st.message.clone()).unwrap_or_default(),
                    attrs,
                    events: s.events.iter().map(|e| SpanEvent { time_ns: e.time_unix_nano, name: e.name.clone(), attrs: serde_json::Value::Object(e.attributes.iter().map(|kv| (kv.key.clone(), json(kv.value.as_ref()))).collect()).to_string() }).collect(),
                });
            }
        }
    }
    rows
}

/// What a request is known by when it is sent again: its signal and its decompressed body.
pub fn digest(signal: Signal, body: &[u8]) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(signal.path().as_bytes());
    ctx.update(&[0]);
    ctx.update(body);
    hex(ctx.finish().as_ref())
}

/// Takes out the rows older than `horizon_ns`, by their own time, and says how many.
pub fn drop_before(rows: &mut AppRows, horizon_ns: u64) -> u64 {
    let before = rows.len();
    match rows {
        AppRows::Points(r) => r.retain(|p| p.time_ns >= horizon_ns),
        AppRows::Logs(r) => r.retain(|l| log_time(l) == 0 || log_time(l) >= horizon_ns),
        AppRows::Spans(r) => r.retain(|s| s.start_ns >= horizon_ns),
    }
    (before - rows.len()) as u64
}

/// Moves a request's rows later in time, and makes its trace and span IDs another trace's: for
/// playing a capture more than once, with no trace joining across playings.
pub fn shift(rows: &mut AppRows, by_ns: u64, play: u64) {
    let later = |t: &mut u64| {
        if *t > 0 {
            *t = t.saturating_add(by_ns);
        }
    };
    // A hash of the play and the whole ID, of the ID's length: IDs that differ anywhere differ
    // after, and no two plays share one. The first play keeps the IDs it was sent with.
    let other = |id: &mut String| {
        if play > 0 && !id.is_empty() {
            let hashed = format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&[&play.to_le_bytes()[..], id.as_bytes()].concat()));
            *id = hashed[..id.len().min(32)].to_string();
        }
    };
    match rows {
        AppRows::Points(r) => r.iter_mut().for_each(|p| {
            later(&mut p.time_ns);
            later(&mut p.start_ns);
        }),
        AppRows::Logs(r) => r.iter_mut().for_each(|l| {
            later(&mut l.time_ns);
            later(&mut l.observed_ns);
            other(&mut l.trace_id);
            other(&mut l.span_id);
        }),
        AppRows::Spans(r) => r.iter_mut().for_each(|s| {
            later(&mut s.start_ns);
            s.events.iter_mut().for_each(|e| later(&mut e.time_ns));
            other(&mut s.trace_id);
            other(&mut s.span_id);
            other(&mut s.parent_span_id);
        }),
    }
}

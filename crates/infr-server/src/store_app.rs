//! The app tables in ClickHouse: their shape, and app rows written to and read from them.
//!
//! Every row carries the request it came in: its sender as producer and epoch, its sequence
//! number, its position K, and its own place in the request. One request is one insert into one
//! table, of one block: stored whole or not at all, and counted by its rows when that is not
//! known.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;

use crate::otlp::{AppRows, LogRow, Origin, PointKind, PointRow, SpanEvent, SpanRow, Temporality};
use crate::store::{Sender, Stream};

/// What every app table begins with: where the row came from.
const COMMON: &str = "
    tenant LowCardinality(String),
    sender LowCardinality(String),
    producer String,
    epoch String,
    seq UInt64 CODEC(Delta, ZSTD(1)),
    k UInt64 CODEC(Delta, ZSTD(1)),
    ordinal UInt32,
    received_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    service LowCardinality(String),
    resource Map(LowCardinality(String), String) CODEC(ZSTD(3)),
    source_id UInt64,";

/// Log attributes used in whole-window statistics. The stored string is exactly the map
/// lookup, including the empty string for a missing key. Other attributes stay in the map.
pub const LOG_FIELDS: &[(&str, &str)] = &[
    ("client_ip", "read_client_ip"), ("event_name", "read_event_name"),
    ("route", "read_route"), ("duration_ms", "read_duration_ms"),
    ("request_time", "read_request_time"), ("geo.country.iso_code", "read_geo_country_iso_code"),
];

/// Telemetry tables avoid synchronous fsync on every small OTLP batch to keep ClickHouse CPU and I/O low.
const SETTINGS: &str = "";

pub fn schemas() -> [String; 3] {
    let kept = |stream: Stream| projections(stream).into_iter().map(|(_, p)| format!(",\n    {p}")).collect::<String>();
    let (points, logs, spans) = (kept(Stream::AppPoints), kept(Stream::AppLogs), kept(Stream::AppSpans));
    [
        format!(
            "CREATE TABLE IF NOT EXISTS app_points ({COMMON}
    name LowCardinality(String),
    unit LowCardinality(String),
    kind Enum8('gauge' = 1, 'sum' = 2, 'histogram' = 3),
    temporality Enum8('none' = 0, 'cumulative' = 1, 'delta' = 2),
    monotonic Bool,
    scope LowCardinality(String),
    scope_version LowCardinality(String),
    stream_id UInt64,
    time_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    start_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    no_value Bool,
    value Float64 CODEC(Gorilla, ZSTD(1)),
    bounds Array(Float64),
    counts Array(UInt64),
    count UInt64,
    sum Float64,
    labels Map(LowCardinality(String), String),
    INDEX ks k TYPE minmax GRANULARITY 1,
    INDEX times time_ns TYPE minmax GRANULARITY 1,
    INDEX senders producer TYPE bloom_filter(0.001) GRANULARITY 1{points}
) ENGINE = MergeTree ORDER BY (tenant, name, stream_id, time_ns) {SETTINGS}"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS app_logs ({COMMON}
    time_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    observed_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    event_ns UInt64 MATERIALIZED if(time_ns > 0, time_ns, if(observed_ns > 0, observed_ns, received_ns)),
    severity_number Int32,
    severity_text LowCardinality(String),
    event_name LowCardinality(String),
    body String CODEC(ZSTD(3)),
    attrs Map(LowCardinality(String), String) CODEC(ZSTD(3)),
    trace_id String,
    span_id String,
    INDEX ks k TYPE minmax GRANULARITY 1,
    INDEX senders producer TYPE bloom_filter(0.001) GRANULARITY 1{logs}
) ENGINE = MergeTree ORDER BY (tenant, service, event_ns) {SETTINGS}"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS app_spans ({COMMON}
    trace_id String,
    span_id String,
    parent_span_id String,
    name LowCardinality(String),
    kind LowCardinality(String),
    start_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    duration_ns UInt64,
    status_code LowCardinality(String),
    status_message String,
    attrs Map(LowCardinality(String), String) CODEC(ZSTD(3)),
    event_times Array(UInt64),
    event_names Array(String),
    event_attrs Array(String),
    INDEX ks k TYPE minmax GRANULARITY 1,
    INDEX senders producer TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX traces trace_id TYPE bloom_filter GRANULARITY 1{spans}
) ENGINE = MergeTree ORDER BY (tenant, service, start_ns) {SETTINGS}"
        ),
    ]
}

/// 5-minute rollup bucket width for multi-hour and multi-week metric queries.
pub const ROLLUP_5M_NS: u64 = 300 * 1_000_000_000;

/// ClickHouse 5-minute AggregatingMergeTree rollup table + materialized view for `app_points`.
/// Partitioned by day so 7d/14d/30d queries scan only a few thousand pre-aggregated buckets.
pub fn rollup_schemas() -> [&'static str; 2] {
    [
        "CREATE TABLE IF NOT EXISTS app_points_5m (
    tenant LowCardinality(String),
    name LowCardinality(String),
    kind Enum8('gauge' = 1, 'sum' = 2, 'histogram' = 3),
    monotonic Bool,
    stream_id UInt64,
    bucket_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    producer AggregateFunction(any, String),
    first_t AggregateFunction(min, UInt64),
    last_t AggregateFunction(max, UInt64),
    first_start AggregateFunction(argMin, UInt64, UInt64),
    last_start AggregateFunction(argMax, UInt64, UInt64),
    first_val AggregateFunction(argMin, Float64, UInt64),
    last_val AggregateFunction(argMax, Float64, UInt64),
    bounds AggregateFunction(argMax, Array(Float64), UInt64),
    first_counts AggregateFunction(argMin, Array(UInt64), UInt64),
    last_counts AggregateFunction(argMax, Array(UInt64), UInt64),
    first_count AggregateFunction(argMin, UInt64, UInt64),
    last_count AggregateFunction(argMax, UInt64, UInt64),
    max_k AggregateFunction(max, UInt64)
) ENGINE = AggregatingMergeTree
PARTITION BY toYYYYMMDD(toDateTime(intDiv(bucket_ns, 1000000000)))
ORDER BY (tenant, name, kind, monotonic, stream_id, bucket_ns)
TTL toDateTime(intDiv(bucket_ns, 1000000000)) + toIntervalDay(35)",
        "CREATE MATERIALIZED VIEW IF NOT EXISTS app_points_5m_mv TO app_points_5m AS
SELECT
    tenant,
    name,
    kind,
    monotonic,
    stream_id,
    intDiv(time_ns, 300000000000) * 300000000000 AS bucket_ns,
    anyState(producer) AS producer,
    minState(time_ns) AS first_t,
    maxState(time_ns) AS last_t,
    argMinState(start_ns, time_ns) AS first_start,
    argMaxState(start_ns, time_ns) AS last_start,
    argMinState(value, time_ns) AS first_val,
    argMaxState(value, time_ns) AS last_val,
    argMaxState(bounds, time_ns) AS bounds,
    argMinState(counts, time_ns) AS first_counts,
    argMaxState(counts, time_ns) AS last_counts,
    argMinState(count, time_ns) AS first_count,
    argMaxState(count, time_ns) AS last_count,
    maxState(k) AS max_k
FROM app_points
WHERE NOT no_value
GROUP BY tenant, name, kind, monotonic, stream_id, bucket_ns",
    ]
}

/// A project's sources are found by their senders without reading every other sender's rows:
/// granules with none of a sender's rows are passed over. Merged from small inserts, a part's
/// granules can be of a few hundred rows, so few false matches are allowed: one in a thousand.
/// Added to tables made before it; it applies to the parts written after.
pub fn indexes() -> [String; 3] {
    ["app_points", "app_logs", "app_spans"].map(|t| format!("ALTER TABLE {t} ADD INDEX IF NOT EXISTS senders producer TYPE bloom_filter(0.001) GRANULARITY 1"))
}

/// How a table's sources are found without reading every row: its projection `sources`, each
/// request's rows of each source in each bucket of time, counted, with their first and last
/// times and what the source is. ClickHouse keeps it in each part, made from that part's rows, so
/// it holds exactly the rows the part holds. A request's rows of a bucket the window cuts are
/// placed by their first and last times; when they lie on both sides of an end, every row of the
/// window is read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub bucket_ns: u64,
}

/// The summary a table's sources are found by, if it keeps one: points, by the second. A
/// window's ends are mostly whole seconds, and a request's points of a source mostly one instant.
/// Lines keep none: ClickHouse makes a part's projection in memory whenever it rewrites the part,
/// and the lab's 6,000,000 lines in one part are past the memory it has, beside what an insert
/// of 5,000,000 needs. Spans are few beside their sources.
pub fn summary(stream: Stream) -> Option<Summary> {
    match stream {
        Stream::AppPoints => Some(Summary { bucket_ns: 1_000_000_000 }),
        _ => None,
    }
}

/// The path a source's lines name, as its rows hold it: part of what the source is.
pub fn path_column(stream: Stream) -> Option<&'static str> {
    match stream {
        Stream::AppLogs => Some("attrs['log.file.path']"),
        _ => None,
    }
}

/// The projection a table's summary is: what the sources' reads ask for, as they ask it.
pub fn summary_projection(stream: Stream) -> Option<String> {
    let s = summary(stream)?;
    let time = time_column(stream);
    let bucket = format!("intDiv({time}, {})", s.bucket_ns);
    let path = path_column(stream).map(|p| format!(", any({p})")).unwrap_or_default();
    Some(format!("PROJECTION sources (SELECT tenant, producer, source_id, epoch, seq, k, {bucket}, count(), min({time}), max({time}), any(sender), any(service), any(resource){path} GROUP BY tenant, producer, source_id, epoch, seq, k, {bucket})"))
}

/// A level of the kept rollup a table's sources are found by over a long window: each source's
/// rows of each bucket of time, across requests, counted, with their first and last times, the
/// least and greatest K they were stored at, and the requests and the copies they came in (one
/// copy is one K). Its size is the sources times the buckets, whatever the rows they sent.
///
/// ClickHouse keeps it in each part, made from that part's rows, so it holds exactly the rows the
/// part holds, through every merge, retention's removal and rewrite. What it does not know is
/// what is read by K, void ranges and first copies: a bucket is counted from it only when every
/// copy in it is visible at K and none is void (by its least and greatest K) and no request came
/// in two copies (as many requests as copies). Any other bucket, and one a window's end cuts, is
/// read at the next level, and at the last by the rows themselves as `sources_plan` reads them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rollup {
    pub name: &'static str,
    pub bucket_ns: u64,
    /// Whether it keeps what the source is (its sender's name, service, resource and path). The
    /// finer level is read only for sources the coarser has named.
    pub attributes: bool,
}

/// The levels, coarsest first: hours, then minutes.
pub const ROLLUPS: [Rollup; 2] = [Rollup { name: "sources_h", bucket_ns: 3_600_000_000_000, attributes: true }, Rollup { name: "sources_m", bucket_ns: 60_000_000_000, attributes: false }];

/// The aggregates a rollup keeps and a read of it asks for, in the read's names: the projection
/// is used only for a read that asks them as it keeps them.
pub fn rollup_columns(stream: Stream, level: &Rollup) -> String {
    let time = time_column(stream);
    let mut out = format!("count() AS g_n, min({time}) AS g_f, max({time}) AS g_l, min(k) AS g_k0, max(k) AS g_k1, groupBitmap(seq) AS g_requests, groupBitmap(k) AS g_copies");
    if level.attributes {
        out.push_str(", any(sender) AS g_sender, any(service) AS g_service, any(resource) AS g_resource");
        if let Some(p) = path_column(stream) {
            out.push_str(&format!(", any({p}) AS g_path"));
        }
    }
    out
}

/// The projection a level of the rollup is.
pub fn rollup_projection(stream: Stream, level: &Rollup) -> String {
    let time = time_column(stream);
    let bucket = format!("intDiv({time}, {})", level.bucket_ns);
    let aggregates: Vec<String> = rollup_columns(stream, level).split(", ").map(|c| c.split(" AS ").next().unwrap_or(c).to_string()).collect();
    format!("PROJECTION {} (SELECT tenant, producer, source_id, {bucket}, {} GROUP BY tenant, producer, source_id, {bucket})", level.name, aggregates.join(", "))
}

/// Every distinct selector of a point stream in a part, including its sender for legacy IDs.
pub const STREAM_KEYS: &str = "tenant, name, kind, monotonic, producer, source_id, stream_id, service, labels, resource";

/// The source summaries each table keeps, and the stream selectors of the points table.
pub fn projections(stream: Stream) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = summary_projection(stream).map(|p| ("sources", p)).into_iter().collect();
    out.extend(ROLLUPS.iter().map(|level| (level.name, rollup_projection(stream, level))));
    if stream == Stream::AppPoints {
        out.push(("stream_match", format!("PROJECTION stream_match (SELECT {STREAM_KEYS} GROUP BY {STREAM_KEYS})")));
    }
    out
}

/// The column of a table that a row's time is in.
pub fn time_column(stream: Stream) -> &'static str {
    match stream {
        Stream::AppLogs => "event_ns",
        Stream::AppSpans => "start_ns",
        _ => "time_ns",
    }
}

fn kind_name(kind: PointKind) -> &'static str {
    match kind {
        PointKind::Gauge => "gauge",
        PointKind::Sum => "sum",
        PointKind::Histogram => "histogram",
    }
}

fn temporality_name(t: Temporality) -> &'static str {
    match t {
        Temporality::None => "none",
        Temporality::Cumulative => "cumulative",
        Temporality::Delta => "delta",
    }
}

/// A float as JSON: ClickHouse reads `nan` and `inf` as text.
fn float(v: f64) -> serde_json::Value {
    serde_json::Number::from_f64(v).map_or_else(|| json!(if v.is_nan() { "nan" } else if v > 0.0 { "inf" } else { "-inf" }), serde_json::Value::Number)
}

/// The request's rows as `JSONEachRow`, one line each.
pub fn body(tenant: &str, sender: &Sender, seq: u64, k: u64, received_ns: u64, rows: &AppRows) -> String {
    let id = sender.id.to_string();
    let common = |o: &Origin, ordinal: usize| {
        json!({ "tenant": tenant, "sender": sender.name, "producer": id, "epoch": id, "seq": seq, "k": k, "ordinal": ordinal, "received_ns": received_ns, "service": o.service, "resource": o.resource, "source_id": o.source_id })
    };
    let mut out = String::new();
    let mut push = |mut base: serde_json::Value, rest: serde_json::Value| {
        if let (Some(b), serde_json::Value::Object(r)) = (base.as_object_mut(), rest) {
            b.extend(r);
        }
        out.push_str(&base.to_string());
        out.push('\n');
    };
    match rows {
        AppRows::Points(rows) => {
            for (i, r) in rows.iter().enumerate() {
                push(
                    common(&r.origin, i),
                    json!({ "name": r.name, "unit": r.unit, "kind": kind_name(r.kind), "temporality": temporality_name(r.temporality), "monotonic": r.monotonic, "scope": r.scope, "scope_version": r.scope_version, "stream_id": r.stream_id, "time_ns": r.time_ns, "start_ns": r.start_ns, "no_value": r.no_value, "value": float(r.value), "bounds": r.bounds.iter().map(|b| float(*b)).collect::<Vec<_>>(), "counts": r.counts, "count": r.count, "sum": float(r.sum), "labels": r.labels }),
                );
            }
        }
        AppRows::Logs(rows) => {
            for (i, r) in rows.iter().enumerate() {
                push(common(&r.origin, i), json!({ "time_ns": r.time_ns, "observed_ns": r.observed_ns, "severity_number": r.severity_number, "severity_text": r.severity_text, "event_name": r.event_name, "body": r.body, "attrs": r.attrs, "trace_id": r.trace_id, "span_id": r.span_id }));
            }
        }
        AppRows::Spans(rows) => {
            for (i, r) in rows.iter().enumerate() {
                push(
                    common(&r.origin, i),
                    json!({ "trace_id": r.trace_id, "span_id": r.span_id, "parent_span_id": r.parent_span_id, "name": r.name, "kind": r.kind, "start_ns": r.start_ns, "duration_ns": r.duration_ns, "status_code": r.status_code, "status_message": r.status_message, "attrs": r.attrs, "event_times": r.events.iter().map(|e| e.time_ns).collect::<Vec<_>>(), "event_names": r.events.iter().map(|e| &e.name).collect::<Vec<_>>(), "event_attrs": r.events.iter().map(|e| &e.attrs).collect::<Vec<_>>() }),
                );
            }
        }
    }
    out
}

/// The columns a read asks for, in the order `parse` takes them.
pub fn columns(stream: Stream) -> &'static str {
    match stream {
        Stream::AppLogs => "service, resource, source_id, time_ns, observed_ns, severity_number, severity_text, event_name, body, attrs, trace_id, span_id",
        Stream::AppSpans => "service, resource, source_id, trace_id, span_id, parent_span_id, name, kind, start_ns, duration_ns, status_code, status_message, attrs, event_times, event_names, event_attrs",
        _ => "service, resource, source_id, name, unit, kind, temporality, monotonic, scope, scope_version, stream_id, time_ns, start_ns, no_value, toString(value) AS value, arrayMap(b -> toString(b), bounds) AS bounds, counts, count, toString(sum) AS sum, labels",
    }
}

#[derive(Deserialize)]
struct Head {
    service: String,
    resource: BTreeMap<String, String>,
    source_id: u64,
}

#[derive(Deserialize)]
struct PointLine {
    #[serde(flatten)]
    head: Head,
    name: String,
    unit: String,
    kind: String,
    temporality: String,
    monotonic: bool,
    scope: String,
    scope_version: String,
    stream_id: u64,
    time_ns: u64,
    start_ns: u64,
    no_value: bool,
    value: String,
    bounds: Vec<String>,
    counts: Vec<u64>,
    count: u64,
    sum: String,
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct LogLine {
    #[serde(flatten)]
    head: Head,
    time_ns: u64,
    observed_ns: u64,
    severity_number: i32,
    severity_text: String,
    event_name: String,
    body: String,
    attrs: BTreeMap<String, String>,
    trace_id: String,
    span_id: String,
}

#[derive(Deserialize)]
struct SpanLine {
    #[serde(flatten)]
    head: Head,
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
}

fn origin(h: Head) -> Arc<Origin> {
    Arc::new(Origin { service: h.service, resource: h.resource, source_id: h.source_id })
}

fn number(text: &str) -> f64 {
    text.parse().unwrap_or(f64::NAN)
}

/// Rows of a table read back, from `JSONEachRow` lines of `columns(stream)`.
pub fn parse(stream: Stream, text: &str) -> Result<AppRows, serde_json::Error> {
    let lines = text.lines().filter(|l| !l.is_empty());
    Ok(match stream {
        Stream::AppLogs => AppRows::Logs(
            lines
                .map(|l| {
                    serde_json::from_str::<LogLine>(l).map(|r| LogRow { origin: origin(r.head), time_ns: r.time_ns, observed_ns: r.observed_ns, severity_number: r.severity_number, severity_text: r.severity_text, event_name: r.event_name, body: r.body, attrs: r.attrs, trace_id: r.trace_id, span_id: r.span_id })
                })
                .collect::<Result<_, _>>()?,
        ),
        Stream::AppSpans => AppRows::Spans(
            lines
                .map(|l| {
                    serde_json::from_str::<SpanLine>(l).map(|r| SpanRow {
                        origin: origin(r.head),
                        trace_id: r.trace_id,
                        span_id: r.span_id,
                        parent_span_id: r.parent_span_id,
                        name: r.name,
                        kind: r.kind,
                        start_ns: r.start_ns,
                        duration_ns: r.duration_ns,
                        status_code: r.status_code,
                        status_message: r.status_message,
                        attrs: r.attrs,
                        events: r.event_times.iter().zip(r.event_names).zip(r.event_attrs).map(|((t, name), attrs)| SpanEvent { time_ns: *t, name, attrs }).collect(),
                    })
                })
                .collect::<Result<_, _>>()?,
        ),
        _ => AppRows::Points(
            lines
                .map(|l| {
                    serde_json::from_str::<PointLine>(l).map(|r| PointRow {
                        origin: origin(r.head),
                        name: r.name,
                        unit: r.unit,
                        kind: match r.kind.as_str() {
                            "sum" => PointKind::Sum,
                            "histogram" => PointKind::Histogram,
                            _ => PointKind::Gauge,
                        },
                        temporality: match r.temporality.as_str() {
                            "cumulative" => Temporality::Cumulative,
                            "delta" => Temporality::Delta,
                            _ => Temporality::None,
                        },
                        monotonic: r.monotonic,
                        scope: r.scope,
                        scope_version: r.scope_version,
                        stream_id: r.stream_id,
                        time_ns: r.time_ns,
                        start_ns: r.start_ns,
                        no_value: r.no_value,
                        value: number(&r.value),
                        bounds: r.bounds.iter().map(|b| number(b)).collect(),
                        counts: r.counts,
                        count: r.count,
                        sum: number(&r.sum),
                        labels: r.labels,
                    })
                })
                .collect::<Result<_, _>>()?,
        ),
    })
}

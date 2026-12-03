//! What the gateway needs of a store, and what a reader gets from it.
//!
//! Records are kept as the lines they arrived as, each with K, its place in the tenant's log.
//! Storing a batch takes three steps, in this order: reserve a run of K, insert the records
//! under it, and note which sequence numbers of the epoch are now stored. A failure between
//! the second and the third leaves records stored that the agent will send again. They are
//! then stored again under a later K, and a reader takes each record once, at the K it was
//! first given.
//!
//! What is noted is the sequence numbers that arrived, as runs, not a high mark. A batch that
//! holds 0 and 2 has not brought 1, and a batch sent out of order does not hide one before it.
//!
//! An agent sends two streams, each with its own sequence numbers under the run's epoch:
//! records, which the map is made from, and samples of resource counters. Both share the log's
//! positions and its publication. Every insert of either is written in a journal, with the
//! positions it was given, before it is sent: a gateway that stops while one runs leaves it
//! there, and nothing is published past it until the next gateway has made its outcome final.

use std::future::Future;

use std::collections::BTreeMap;

use infr_model::v2::{Body, Id128, Record};
use infr_resolve::window::{Marks, Range};
use infr_resolve::{Rules, Stored};

#[derive(Debug)]
pub enum StoreError {
    /// Not now. The sender keeps what it has and tries again.
    Unavailable(String),
}

/// A record as stored: its place, the record, and the line it arrived as.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub stored: Stored,
    pub line: String,
}

/// Which stream a line is of: an agent's two, or one of the app tables, where a line is one
/// OTLP request from one sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stream {
    Records,
    Samples,
    AppPoints,
    AppLogs,
    AppSpans,
}

impl Stream {
    pub fn name(self) -> &'static str {
        match self {
            Stream::Records => "records",
            Stream::Samples => "samples",
            Stream::AppPoints => "app_points",
            Stream::AppLogs => "app_logs",
            Stream::AppSpans => "app_spans",
        }
    }

    /// Any stream, as the journal names it.
    pub fn parse(text: &str) -> Option<Stream> {
        [Stream::Records, Stream::Samples, Stream::AppPoints, Stream::AppLogs, Stream::AppSpans].into_iter().find(|s| s.name() == text)
    }

    /// A stream an agent may send, as its batch names it. The app streams are not one.
    pub fn of_agent(text: &str) -> Option<Stream> {
        Stream::parse(text).filter(|s| !s.is_app())
    }

    pub fn is_app(self) -> bool {
        matches!(self, Stream::AppPoints | Stream::AppLogs | Stream::AppSpans)
    }

    /// The ClickHouse table the stream's lines are stored in.
    pub fn table(self) -> &'static str {
        match self {
            Stream::Records => "infrensic_records",
            Stream::Samples => "metric_samples",
            Stream::AppPoints => "app_points",
            Stream::AppLogs => "app_logs",
            Stream::AppSpans => "app_spans",
        }
    }

    pub fn of_signal(signal: crate::otlp::Signal) -> Stream {
        match signal {
            crate::otlp::Signal::Metrics => Stream::AppPoints,
            crate::otlp::Signal::Logs => Stream::AppLogs,
            crate::otlp::Signal::Traces => Stream::AppSpans,
        }
    }

    /// Whether an agent's line belongs in this stream. A gap can be in either of an agent's.
    pub fn holds(self, body: &Body) -> bool {
        match body {
            _ if self.is_app() => false,
            Body::Gap(_) => true,
            Body::Samples(_) | Body::Tick(_) => self == Stream::Samples,
            _ => self == Stream::Records,
        }
    }
}

/// One writer per server: an agent batch and an OTLP request are stored, and the journal
/// settled, one at a time. Settling stops any insert left in the journal, so it must never run
/// while another is being made.
pub static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long each app table keeps its rows, in days. A row past it is invisible to every
/// question from the moment it expires, whether or not ClickHouse has removed it yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub metrics_days: u64,
    pub logs_days: u64,
    pub spans_days: u64,
}

impl Default for Retention {
    fn default() -> Retention {
        Retention { metrics_days: 30, logs_days: 14, spans_days: 7 }
    }
}

impl Retention {
    /// `metrics=30,logs=14,spans=7`, any of them, the rest as by default.
    pub fn parse(text: &str) -> Result<Retention, String> {
        let mut r = Retention::default();
        for part in text.split(',').filter(|p| !p.trim().is_empty()) {
            let (what, days) = part.split_once('=').ok_or_else(|| format!("{part:?} is not WHAT=DAYS"))?;
            // A row is stored only with a day left to live, so a day's retention would store nothing.
            let days: u64 = days.trim().parse().ok().filter(|d| *d >= 2).ok_or_else(|| format!("{part:?}: days are a whole number of at least 2: a row is stored only with a day left to live"))?;
            match what.trim() {
                "metrics" => r.metrics_days = days,
                "logs" => r.logs_days = days,
                "spans" => r.spans_days = days,
                other => return Err(format!("{other:?} is not metrics, logs or spans")),
            }
        }
        Ok(r)
    }

    pub fn days(&self, stream: Stream) -> u64 {
        match stream {
            Stream::AppLogs => self.logs_days,
            Stream::AppSpans => self.spans_days,
            _ => self.metrics_days,
        }
    }

    /// The earliest time still kept, at `now_ns`.
    pub fn horizon_ns(&self, stream: Stream, now_ns: u64) -> u64 {
        now_ns.saturating_sub(self.days(stream).saturating_mul(STORABLE_LIFE_NS))
    }

    /// The earliest time a row may have to be stored at `now_ns`: one that expires within a day
    /// could be removed by a merge before a crash is recovered, and void its whole request.
    pub fn storable_from_ns(&self, stream: Stream, now_ns: u64) -> u64 {
        self.horizon_ns(stream, now_ns).saturating_add(STORABLE_LIFE_NS)
    }
}

/// How long a row must have left before retention removes it, to be stored.
pub const STORABLE_LIFE_NS: u64 = 86_400 * 1_000_000_000;

/// What app metric streams to read: by name or name pattern, the conditions on them, a window
/// of time, and up to K.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointsRead {
    /// The names asked, in every form they may have been sent under.
    pub names: Vec<NameForm>,
    /// Or every name this anchored regular expression matches.
    pub name_pattern: Option<String>,
    pub wheres: Vec<crate::app_query::Cond>,
    pub ors: Vec<crate::app_query::Cond>,
    /// Only these sources, when a workload's are asked.
    pub sources: Option<Vec<SourceKey>>,
    pub from_ns: u64,
    pub to_ns: u64,
    pub k: u64,
    /// At most this many points, `MAX_POINTS` when not said.
    pub max_points: Option<usize>,
    /// A smaller decoded-byte allowance, when the caller has one.
    pub max_bytes: Option<usize>,
    /// Optional chart step width in nanoseconds: when >= 60s, SQL stores downsample per step (or
    /// read from `app_points_5m` when >= 5m) instead of streaming raw scrape rows.
    pub step_ns: Option<u64>,
    /// Skip reading histogram `bounds` and `counts` array columns when the caller only evaluates
    /// scalar values (`rate`, `increase`, `sum`, `avg`, `min`, `max`, `last`).
    pub skip_buckets: bool,
}

/// A name a metric may be stored under, and the kind it must be to match under that name: the
/// `_total` form of a name is a monotonic sum's, and the `_bucket`, `_count` and `_sum` forms a
/// histogram's.
#[derive(Clone, Debug, PartialEq)]
pub struct NameForm {
    pub name: String,
    pub only: Option<FormKind>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FormKind {
    MonotonicSum,
    Histogram,
}

impl NameForm {
    /// Whether a stored point matches this form.
    pub fn matches(&self, p: &crate::otlp::PointRow) -> bool {
        p.name == self.name
            && match self.only {
                None => true,
                Some(FormKind::MonotonicSum) => p.kind == crate::otlp::PointKind::Sum && p.monotonic,
                Some(FormKind::Histogram) => p.kind == crate::otlp::PointKind::Histogram,
            }
    }
}

/// A source of app telemetry seen in a window: who sent it, what its resource says, and what it sent.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SourceSeen {
    #[serde(serialize_with = "as_text")]
    pub source_id: u64,
    /// The sender's ID, which its scope is kept by, and its name.
    pub sender_id: Id128,
    pub sender: String,
    pub service: String,
    pub resource: BTreeMap<String, String>,
    pub log_path: Option<String>,
    pub signals: Vec<String>,
    pub rows: u64,
    pub first_ns: u64,
    pub last_ns: u64,
}

impl SourceSeen {
    /// What the source is known by in every read of its rows.
    pub fn key(&self) -> SourceKey {
        SourceKey { sender_id: self.sender_id, source_id: self.source_id }
    }
}

/// A source as its rows are read by: its sender and its ID. A source ID alone does not tell two
/// senders apart: rows stored before a sender was part of its sources' IDs carry one ID for two
/// senders of one resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceKey {
    pub sender_id: Id128,
    pub source_id: u64,
}

/// Whether a row of this sender and source is one of these sources: every row is, when none are given.
pub fn among(sources: Option<&[SourceKey]>, sender_id: Option<Id128>, source_id: u64) -> bool {
    sources.is_none_or(|s| sender_id.is_some_and(|sender_id| s.contains(&SourceKey { sender_id, source_id })))
}

/// Only these sources, when some are given, as a condition on an app table's rows: by the
/// sender, which its index reads by, and then by the pair.
pub fn sources_sql(sources: Option<&[SourceKey]>) -> String {
    match sources {
        None => String::new(),
        Some([]) => " AND 0".into(),
        Some(s) => {
            let senders: std::collections::BTreeSet<String> = s.iter().map(|k| format!("'{}'", k.sender_id)).collect();
            let pairs: Vec<String> = s.iter().map(|k| format!("('{}', {})", k.sender_id, k.source_id)).collect();
            format!(" AND producer IN ({}) AND (producer, source_id) IN ({})", senders.into_iter().collect::<Vec<_>>().join(","), pairs.join(","))
        }
    }
}

/// Where a project's sources are looked for: every source of these senders, and every source
/// whose resource has all of one of these attribute sets, in a window up to K. An empty set
/// matches every source. The read is refused past either bound, before anything is used.
#[derive(Clone, Debug, PartialEq)]
pub struct SourcesRead {
    pub from_ns: u64,
    pub to_ns: u64,
    pub k: u64,
    pub senders: Vec<Id128>,
    pub resources: Vec<BTreeMap<String, String>>,
    pub max_sources: usize,
    pub max_rows: u64,
}

/// The values of one label of a metric's streams, in a window up to K: of these sources alone
/// when given, at most `limit` and one more, so the reader knows they were cut.
#[derive(Clone, Debug, PartialEq)]
pub struct LabelValuesRead {
    pub names: Vec<NameForm>,
    pub label: String,
    pub sources: Option<Vec<SourceKey>>,
    pub from_ns: u64,
    pub to_ns: u64,
    pub k: u64,
    pub limit: usize,
}

/// A label's value, and how many streams have it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LabelValue {
    pub value: String,
    pub streams: u64,
}

/// A label's values, in the order of their text, and whether there were more than the limit.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LabelValues {
    pub values: Vec<LabelValue>,
    pub truncated: bool,
}

/// The sources a read found, and how many rows it examined to find them.
#[derive(Clone, Debug, PartialEq)]
pub struct SourcesFound {
    pub sources: Vec<SourceSeen>,
    pub examined_rows: u64,
}

/// Why a sources read is refused: past the rows it may examine, or the sources it may hold.
pub fn too_many_rows(max: u64) -> String {
    format!("finding the project's sources would read more than {max} rows: ask a shorter window")
}

pub fn too_many_sources(max: usize) -> String {
    format!("the project has more than {max} sources in this window: ask a shorter window")
}

/// A 64-bit ID as text: a page's JavaScript cannot hold it as a number.
fn as_text<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&v.to_string())
}

/// Sources seen in rows, merged across signals.
pub fn merge_sources(seen: impl IntoIterator<Item = SourceSeen>) -> Vec<SourceSeen> {
    let mut by: BTreeMap<(u64, Id128), SourceSeen> = BTreeMap::new();
    for s in seen {
        let e = by.entry((s.source_id, s.sender_id)).or_insert_with(|| SourceSeen { first_ns: u64::MAX, last_ns: 0, rows: 0, signals: Vec::new(), ..s.clone() });
        e.rows += s.rows;
        e.first_ns = e.first_ns.min(s.first_ns);
        e.last_ns = e.last_ns.max(s.last_ns);
        for signal in s.signals {
            if !e.signals.contains(&signal) {
                e.signals.push(signal);
            }
        }
    }
    by.into_values().collect()
}

/// A metric name seen in a window: its kind, unit, label keys and how many streams it has.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MetricName {
    pub name: String,
    pub kind: String,
    /// One of its streams' units.
    pub unit: String,
    /// Every unit its streams report in the window, in order: two streams of one name may be in
    /// seconds and milliseconds.
    pub units: Vec<String>,
    pub label_keys: Vec<String>,
    pub streams: u64,
}

/// At most this many metric names in a catalogue's answer.
pub const MAX_NAMES: usize = 10_000;

/// At most this many streams, and points, in one question's read.
pub const MAX_STREAMS: usize = 500;
pub const MAX_POINTS: usize = 2_000_000;

/// Live point buffers while reading, independently of the normalized samples kept in the cache.
pub(crate) const DECODED_BYTES: usize = 512 * 1024 * 1024;
pub(crate) const DECODED_LIMIT: &str = "the decoded metric samples need more memory than one read may take: ask a shorter window or fewer series";

impl PointsRead {
    pub(crate) fn byte_limit(&self) -> usize {
        self.max_bytes.unwrap_or(DECODED_BYTES).min(DECODED_BYTES)
    }
}

/// The backing allocation after pushing one more element, including the space Vec reserves.
pub(crate) fn next_bytes<T>(v: &Vec<T>) -> usize {
    let cap = if v.len() == v.capacity() { v.capacity().saturating_mul(2).max(4) } else { v.capacity() };
    cap.saturating_mul(std::mem::size_of::<T>())
}

/// Why a read of more than `max` points is refused.
pub fn too_many_points(max: usize) -> String {
    format!("the question reads more than {max} points: ask a shorter window or fewer series")
}

/// The streams of app metric rows, each with its points in time order, as the engine takes them.
pub fn streams_of(rows: Vec<crate::otlp::PointRow>) -> Vec<crate::app_metrics::Stream> {
    sender_streams(rows.into_iter().map(|r| (Id128(0), r)))
}

pub(crate) fn sender_streams(rows: impl IntoIterator<Item = (Id128, crate::otlp::PointRow)>) -> Vec<crate::app_metrics::Stream> {
    let mut heads = BTreeMap::new();
    let cores = rows
        .into_iter()
        .map(|(sender, r)| {
            let core = Core::of(sender, &r);
            heads.entry(core.stream).or_insert(r);
            core
        })
        .collect();
    streams_from(cores, &heads)
}

/// One point as the engine needs it. What its stream shares (name, labels, resource, kind) is in
/// the stream's head, read once, not on every point.
#[derive(Clone, Debug, PartialEq)]
pub struct Core {
    pub stream: (Id128, u64),
    pub time_ns: u64,
    pub start_ns: u64,
    pub no_value: bool,
    pub value: f64,
    pub count: u64,
    pub bounds: std::sync::Arc<[f64]>,
    pub counts: Vec<u64>,
}

impl Core {
    pub fn of(sender: Id128, p: &crate::otlp::PointRow) -> Core {
        Core { stream: (sender, p.stream_id), time_ns: p.time_ns, start_ns: p.start_ns, no_value: p.no_value, value: p.value, count: p.count, bounds: p.bounds.as_slice().into(), counts: p.counts.clone() }
    }
}

/// Streams from points and each stream's head: the head gives the stream's keys and kind.
pub fn streams_from<T: std::borrow::Borrow<crate::otlp::PointRow>>(mut cores: Vec<Core>, heads: &BTreeMap<(Id128, u64), T>) -> Vec<crate::app_metrics::Stream> {
    // Stable for points at the same instant, which arrive in first-copy order.
    cores.sort_by_key(|p| (p.stream.1, p.stream.0, p.time_ns));
    ordered_streams(cores.into_iter(), heads)
}

/// Keep the first point at a nanosecond and the last valued point at a millisecond.
/// A change of histogram bounds begins a new stream even when the stream ID is the same.
fn runs_of(cores: impl Iterator<Item = Core>) -> impl Iterator<Item = Vec<Core>> {
    let mut previous = None;
    let mut valued = cores.filter(move |c| {
        let key = (c.stream, c.time_ns);
        previous.replace(key) != Some(key) && !c.no_value
    }).peekable();
    let mut points = std::iter::from_fn(move || {
        while let Some(p) = valued.next() {
            if valued.peek().is_none_or(|n| n.stream != p.stream || n.time_ns / 1_000_000 != p.time_ns / 1_000_000) {
                return Some(p);
            }
        }
        None
    }).peekable();
    std::iter::from_fn(move || {
        let mut run = vec![points.next()?];
        while let Some(next) = points.next_if(|p| p.stream == run[0].stream && (std::sync::Arc::ptr_eq(&p.bounds, &run[0].bounds) || p.bounds == run[0].bounds)) {
            run.push(next);
        }
        Some(run)
    })
}

/// Points already ordered by stream, time and first copy.
pub fn ordered_streams<T: std::borrow::Borrow<crate::otlp::PointRow>>(cores: impl Iterator<Item = Core>, heads: &BTreeMap<(Id128, u64), T>) -> Vec<crate::app_metrics::Stream> {
    runs_of(cores).filter_map(|run| {
        let head = heads.get(&run[0].stream)?.borrow();
        stream_of(run, head)
    }).collect()
}

/// Price the normalized streams before copying their keys and arrays. In particular a
/// changing histogram can repeat one large head at every point.
pub(crate) fn read_streams<T: std::borrow::Borrow<crate::otlp::PointRow>>(cores: impl Iterator<Item = Core>, heads: &BTreeMap<(Id128, u64), T>, limit: usize) -> Result<Vec<crate::app_metrics::Stream>, String> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for run in runs_of(cores) {
        let Some(head) = heads.get(&run[0].stream).map(T::borrow) else { continue };
        bytes += head.labels.iter().chain(&head.origin.resource).map(|(k, v)| k.len() + v.len() + 160).sum::<usize>();
        bytes += head.name.len() + head.unit.len() + head.scope.len() + head.origin.service.len() + 512;
        let delta = head.temporality == crate::otlp::Temporality::Delta;
        bytes += (run.len() + usize::from(delta)) * (if delta { 32 } else { 16 });
        if head.kind == crate::otlp::PointKind::Histogram {
            bytes += (run.len() + usize::from(delta)) * std::mem::size_of::<Vec<u64>>() + run[0].bounds.len() * 8;
            bytes += run.iter().map(|p| p.counts.capacity() * 8 + 16).sum::<usize>();
            if delta { bytes += run[0].counts.len() * 8 + 16 }
        }
        if bytes + next_bytes(&out) > limit { return Err(DECODED_LIMIT.into()) }
        out.extend(stream_of(run, head));
    }
    Ok(out)
}

/// One stream's points, in time order, as the engine takes them.
fn stream_of(points: Vec<Core>, head: &crate::otlp::PointRow) -> Option<crate::app_metrics::Stream> {
    use crate::otlp::{PointKind, Temporality};
    let first = points.first()?;
    let mut keys: BTreeMap<String, String> = head.labels.iter().map(|(k, v)| (format!("label.{k}"), v.clone())).collect();
    keys.extend(head.origin.resource.iter().map(|(k, v)| (format!("resource.{k}"), v.clone())));
    keys.insert("__name__".into(), head.name.clone());
    keys.insert("service".into(), head.origin.service.clone());
    // The instrumentation scope is a label, as Victoria's `otel_scope_name`: two scopes are two series.
    if !head.scope.is_empty() {
        keys.insert("otel_scope_name".into(), head.scope.clone());
    }
    let histogram = head.kind == PointKind::Histogram;
    let mut times_ms: Vec<i64> = points.iter().map(|p| (p.time_ns / 1_000_000) as i64).collect();
    // A histogram's value is its own count: its rate is the observations a second, buckets or none.
    let mut values: Vec<f64> = points.iter().map(|p| if histogram { p.count as f64 } else { p.value }).collect();
    let (sender_id, start_ns, bins, bounds) = (first.stream.0, first.start_ns, first.counts.len(), first.bounds.to_vec());
    let start_ms = (start_ns / 1_000_000) as i64;
    let synthetic = head.temporality == Temporality::Delta && start_ns > 0 && start_ms < times_ms[0];
    // Collecting in place can retain the much larger allocation for the input Core rows.
    let mut counts = Vec::new();
    if histogram {
        counts.reserve_exact(points.len() + usize::from(synthetic));
        for point in points { counts.push(point.counts); }
    }
    if head.temporality == Temporality::Delta {
        // A delta's running sum is a counter, from a zero at the first delta's start: increase over
        // a window is then the deltas that ended in it, and a lone delta counts whole.
        if synthetic {
            times_ms.insert(0, start_ms);
            values.insert(0, 0.0);
            if histogram { counts.insert(0, vec![0; bins]); }
        }
        let mut sum = 0.0;
        values.iter_mut().for_each(|v| {
            sum += *v;
            *v = sum;
        });
        // And so for each bucket of a histogram.
        let mut sums: Vec<u64> = Vec::new();
        for c in counts.iter_mut() {
            sums.resize(sums.len().max(c.len()), 0);
            for (s, x) in sums.iter_mut().zip(c.iter_mut()) {
                *s = s.saturating_add(*x);
                *x = *s;
            }
        }
    }
    Some(crate::app_metrics::Stream { keys, sender_id, source_id: head.origin.source_id, unit: head.unit.clone(), monotonic: histogram || (head.kind == PointKind::Sum && head.monotonic), histogram, times_ms, values, bounds, counts })
}

/// A retry strictly before 24 hours from the first claim keeps its sequence and final reply.
/// At exactly 24 hours and afterwards, identical bytes may be stored as a new export.
pub const RECEIPT_NS: u64 = 24 * 3600 * 1_000_000_000;

/// What a receipt says about a request seen before: its sequence number, and the answer it got.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub seq: u64,
    /// First receipt time for a log request that needs it for placement.
    pub first_received_ns: Option<u64>,
    /// Points this admission refused, and why.
    pub rejected: u64,
    pub why: String,
    /// A stored range or a final zero-row reply settles this request.
    pub terminal: bool,
    /// The request had not been seen before: the sequence number is new.
    pub new: bool,
}

/// Who sends app telemetry: an ingest token's sender, bound to a tenant, a scope, and a project
/// or none.
#[derive(Clone, Debug, PartialEq)]
pub struct Sender {
    pub tenant: String,
    pub name: String,
    /// Its sequence numbers are its own, as a producer's are: this is its producer and epoch.
    pub id: Id128,
    /// `cluster:NAME` or `host:ID`: the only workloads its telemetry can be tied to. Empty for a
    /// project's token that names none, which ties to no workload.
    pub scope: String,
    /// The project whose telemetry it sends, whatever a tie rule says.
    pub project: Option<String>,
}

/// The workloads a sender's telemetry may be tied to: those of one cluster, those of one host,
/// or none, which only a project's token may have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Cluster(String),
    Host(Id128),
    None,
}

impl Scope {
    /// The one reading of a scope, for the CLI, the API and the ties.
    pub fn parse(text: &str) -> Result<Scope, String> {
        let refused = || format!("a scope is cluster:NAME, the name of lowercase letters, digits and hyphens, or host:ID, the ID 32 hexadecimal digits, not {:?}", text.chars().take(80).collect::<String>());
        if text.is_empty() {
            return Ok(Scope::None);
        }
        if let Some(name) = text.strip_prefix("cluster:") {
            return if crate::store::is_name(name) { Ok(Scope::Cluster(name.to_string())) } else { Err(refused()) };
        }
        if let Some(id) = text.strip_prefix("host:") {
            return match u128::from_str_radix(id, 16) {
                Ok(n) if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(Scope::Host(Id128(n))),
                _ => Err(refused()),
            };
        }
        Err(refused())
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Scope::Cluster(name) => write!(f, "cluster:{name}"),
            Scope::Host(id) => write!(f, "host:{id}"),
            Scope::None => Ok(()),
        }
    }
}

/// A scope in its one form, as `Scope::parse` reads it and a token keeps it: a host's ID in
/// lowercase. Text that is no scope is given as it is, to be compared as it is.
pub fn canonical_scope(text: &str) -> String {
    Scope::parse(text).map_or_else(|_| text.to_string(), |s| s.to_string())
}

/// A name, slug or id, as the schemas say them: `^[a-z0-9][a-z0-9-]{0,62}$`.
pub fn is_name(text: &str) -> bool {
    let b = text.as_bytes();
    (1..=63).contains(&b.len()) && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// A sender as the registry keeps it: whether it has no live token, and whether it was only ever
/// kept for a capture's rows, with no token at all.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderRow {
    pub sender: Sender,
    pub revoked: bool,
    pub capture_only: bool,
}

/// What making a token came to: one live token to a name in a tenant.
#[derive(Clone, Debug, PartialEq)]
pub enum Made {
    Made,
    NameTaken { project: Option<String> },
}

/// What rotating a name's token came to: the same sender with a new token, the old one revoked.
#[derive(Clone, Debug, PartialEq)]
pub enum Rotate {
    Missing,
    OtherSender,
    Rotated,
}

/// What revoking a name's token came to. The last live token of a project is revoked only when
/// that is said.
#[derive(Clone, Debug, PartialEq)]
pub enum Revoke {
    Missing,
    OtherSender,
    LastLive,
    Revoked,
}

/// A new sender and its token, which the CLI and the API both make this way. What is kept is the
/// token's hash, `pki::fingerprint` of it.
pub fn new_sender(tenant: &str, name: &str, scope: Scope, project: Option<&str>) -> Result<(Sender, String), String> {
    if !is_name(name) {
        return Err(format!("a sender's name is 1 to 63 lowercase letters, digits and hyphens, the first a letter or a digit, not {:?}", name.chars().take(80).collect::<String>()));
    }
    if scope == Scope::None && project.is_none() {
        return Err("a token of no project names its scope: cluster:NAME or host:ID".into());
    }
    let id = u128::from_le_bytes(crate::pki::random_bytes::<16>().map_err(|e| e.to_string())?);
    Ok((Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: scope.to_string(), project: project.map(str::to_string) }, new_token()?))
}

/// A new ingest token: 32 random bytes, as hexadecimal.
pub fn new_token() -> Result<String, String> {
    Ok(crate::pki::random_bytes::<32>().map_err(|e| e.to_string())?.iter().map(|b| format!("{b:02x}")).collect())
}

/// Why a name's token cannot be made: it has a live one.
pub fn name_taken(name: &str, project: Option<&str>) -> String {
    match project {
        Some(p) => format!("the name {name} has a live token (project {p}): rotate it, or choose another name"),
        None => format!("the name {name} has a live token (of no project): rotate it, or choose another name"),
    }
}

/// An insert about to be sent, written in the journal with its positions before it leaves.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub query_id: String,
    pub stream: Stream,
    pub producer: Id128,
    pub epoch: Id128,
    pub first_seq: u64,
    pub last_seq: u64,
    /// For an app request, the rows its insert must store: recovery counts them, not its one
    /// sequence number. Zero for an agent's batch, whose lines are counted.
    pub rows: u64,
}

/// An ID for one insert, by which it can be found and stopped.
pub fn query_id() -> String {
    let bytes = crate::pki::random_bytes::<12>().unwrap_or_default();
    format!("infr-insert-{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// One value of one sample line as stored: a line of `n` values is `n` rows, each carrying the
/// line's run, sequence number and position. A tick or a gap is one row, with the line in `note`.
#[derive(Clone, Debug, PartialEq)]
pub struct SampleRow {
    pub k: u64,
    pub producer: Id128,
    pub epoch: Id128,
    pub seq: u64,
    pub boot_id: String,
    pub boot_ns: u64,
    pub wall_ns: u64,
    /// The subject as canonical JSON. Empty for a tick or a gap.
    pub subject: String,
    /// The metric's name, or `tick`, or `gap`.
    pub metric: String,
    pub value: f64,
    pub note: String,
}

/// The rows a batch of the samples stream is stored as.
pub fn sample_rows(rows: &[Row]) -> Vec<SampleRow> {
    let mut out = Vec::new();
    for row in rows {
        let r = &row.stored.record;
        let base = |subject: String, metric: &str, value: f64, note: String| SampleRow { k: row.stored.k, producer: r.producer, epoch: r.epoch, seq: r.seq, boot_id: r.boot_id.clone(), boot_ns: r.boot_ns, wall_ns: r.wall_ns, subject, metric: metric.to_string(), value, note };
        match &r.body {
            Body::Samples(s) => {
                let subject = serde_json::to_string(&s.subject).unwrap_or_default();
                if s.values.is_empty() {
                    // A line with nothing in it is still a line that was stored.
                    out.push(base(subject.clone(), "", 0.0, String::new()));
                }
                for (metric, value) in &s.values {
                    out.push(base(subject.clone(), metric, *value, String::new()));
                }
            }
            Body::Tick(t) => out.push(base(String::new(), "tick", t.id as f64, serde_json::to_string(t).unwrap_or_default())),
            other => out.push(base(String::new(), "gap", 0.0, serde_json::to_string(other).unwrap_or_default())),
        }
    }
    out
}

/// What samples to read: one producer's, or every producer's, of some subjects or all, between
/// two wall-clock times, as stored by K.
#[derive(Clone, Debug, Default)]
pub struct SampleQuery {
    pub producer: Option<Id128>,
    pub subjects: Option<Vec<String>>,
    /// Subjects whose canonical JSON starts with one of these: a cgroup by its path, whatever its inode.
    pub subject_prefixes: Option<Vec<String>>,
    /// At most this many rows. A reader that gets this many knows there were more.
    pub limit: Option<usize>,
    pub from_wall_ns: u64,
    pub to_wall_ns: u64,
    pub k: u64,
}

/// Consecutive sequence numbers, first and last, as runs.
pub fn runs(seqs: impl IntoIterator<Item = u64>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for seq in seqs {
        match out.last_mut() {
            Some((_, last)) if seq == *last + 1 => *last = seq,
            _ => out.push((seq, seq)),
        }
    }
    out
}

pub trait Store: Send + Sync + 'static {
    /// The runs of this epoch's sequence numbers of one stream already stored that meet `first..=last`.
    fn stored_runs(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, first: u64, last: u64) -> impl Future<Output = Result<Vec<(u64, u64)>, StoreError>> + Send;

    /// Takes the next `n` positions of the tenant's log and returns the first, and writes the
    /// insert that will use them in the journal, in the same step. A position is never given
    /// twice, whether or not anything is stored under it.
    fn reserve(&self, tenant: &str, n: u64, intent: &Intent) -> impl Future<Output = Result<u64, StoreError>> + Send;

    /// The same for one app request's one position, with what its enrichers came to: kept beside
    /// the journal's row, in the same step, and added to the counts only when the insert is
    /// final as stored, by its acknowledgment or by settlement. A void insert adds nothing.
    fn reserve_app(&self, tenant: &str, intent: &Intent, pending: &crate::enrich::Tally) -> impl Future<Output = Result<u64, StoreError>> + Send;

    /// What every enricher came to, for every insert made final as stored.
    fn enrich_counts(&self, tenant: &str) -> impl Future<Output = Result<crate::enrich::Tally, StoreError>> + Send;

    /// Stores the rows of a records batch, as the journal's insert `query_id`. It returns only
    /// when every one of them is stored. When that is not known, the insert stays in the journal.
    fn insert(&self, tenant: &str, query_id: &str, rows: &[Row]) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// The same for a samples batch: all its lines at once, or none of them.
    fn insert_samples(&self, tenant: &str, query_id: &str, rows: &[Row]) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Gives a request of an app stream its sequence number, the first time its digest is seen,
    /// and preserves its first clockless log time. Retries keep the sequence and the final admission.
    /// `now_ns` is the server's clock, never a request's own receipt time: a capture played
    /// ahead of the clock would otherwise prune every sender's receipts.
    #[allow(clippy::too_many_arguments)]
    fn app_receipt(&self, tenant: &str, sender: Id128, stream: Stream, digest: &str, rejected: u64, why: &str, now_ns: u64, accepted: u64, log_received_ns: Option<u64>) -> impl Future<Output = Result<Receipt, StoreError>> + Send;

    /// Stores one app request's rows under one position, all or none, as the journal's insert
    /// `query_id`.
    fn insert_app(&self, tenant: &str, query_id: &str, sender: &Sender, seq: u64, k: u64, received_ns: u64, rows: &crate::otlp::AppRows) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// How long the app tables keep their rows.
    fn app_retention(&self) -> Retention;

    /// A newly opened reader or importer takes the retention already in force in storage.
    fn read_app_retention(&self) -> impl Future<Output = Result<Retention, StoreError>> + Send {
        async { Ok(self.app_retention()) }
    }

    /// The sources of app telemetry seen between two times, up to K. Or refused, past
    /// ClickHouse's limits for one question.
    fn app_sources(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64) -> impl Future<Output = Result<Result<Vec<SourceSeen>, String>, StoreError>> + Send;

    /// The sources a read names, with the rows it examined to find them: or refused in plain
    /// words past its rows or its sources.
    fn app_sources_for(&self, tenant: &str, q: &SourcesRead) -> impl Future<Output = Result<Result<SourcesFound, String>, StoreError>> + Send;

    /// A metric's label values, with the streams of each. Or refused, past ClickHouse's limits.
    fn app_label_values(&self, tenant: &str, q: &LabelValuesRead) -> impl Future<Output = Result<Result<LabelValues, String>, StoreError>> + Send;

    /// The metric names seen between two times, up to K, in name order: at most `MAX_NAMES`
    /// and one more, so the reader knows they were cut.
    /// With `sources`, only theirs: a workload's. Or refused, past ClickHouse's limits.
    fn app_metric_names(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64, sources: Option<&[SourceKey]>) -> impl Future<Output = Result<Result<Vec<MetricName>, String>, StoreError>> + Send;

    /// App metric rows that match, up to K, within retention: at most `MAX_STREAMS` streams and
    /// `max_points` points, or refused, saying which.
    fn read_points(&self, tenant: &str, q: &PointsRead) -> impl Future<Output = Result<Result<Vec<crate::app_metrics::Stream>, String>, StoreError>> + Send;

    /// A page of log lines that match, up to K, within retention: in the order asked, after the
    /// cursor's line, the limit and one more so the reader knows there are more. Or refused,
    /// saying why.
    fn read_logs(&self, tenant: &str, q: &crate::app_logs::LogsRead) -> impl Future<Output = Result<Result<Vec<crate::app_logs::LogLine>, String>, StoreError>> + Send;

    /// Aggregates of the log lines that match, by group and bucket, up to K, within retention.
    fn log_stats(&self, tenant: &str, q: &crate::app_logs::StatsRead) -> impl Future<Output = Result<Result<crate::app_logs::Stats, String>, StoreError>> + Send;

    /// A field's values in the log lines that match, with how many lines hold each, most first.
    fn log_values(&self, tenant: &str, q: &crate::app_logs::ValuesRead) -> impl Future<Output = Result<Result<crate::app_logs::Values, String>, StoreError>> + Send;

    /// The traces of the spans that match, each read whole and ranked, up to K, within retention.
    fn read_traces(&self, tenant: &str, q: &crate::app_logs::TracesRead) -> impl Future<Output = Result<Result<crate::app_logs::Traces, String>, StoreError>> + Send;

    /// Every span of one trace, up to K, within retention, in order of start: at most
    /// `MAX_TRACE_SPANS` and one more.
    fn read_trace(&self, tenant: &str, q: &crate::app_logs::TraceRead) -> impl Future<Output = Result<Result<Vec<crate::app_logs::SpanLine>, String>, StoreError>> + Send;

    /// An app table's rows stored up to K, each request once, between two times, none past retention.
    fn read_app(&self, tenant: &str, stream: Stream, k: u64, from_ns: u64, to_ns: u64) -> impl Future<Output = Result<crate::otlp::AppRows, StoreError>> + Send;

    /// Samples stored up to K: each line's values once, at its earliest position, in order of
    /// subject, metric and time.
    fn read_samples(&self, tenant: &str, query: &SampleQuery) -> impl Future<Output = Result<Vec<SampleRow>, StoreError>> + Send;

    /// Downsampled samples for long windows (`step_ns >= 60s`): returns first/last boundary samples
    /// per `(subject, metric, step)` bucket directly from ClickHouse SQL / 5m rollups, optionally
    /// restricted to `metrics` (e.g. overview's 4 metrics).
    fn read_samples_stepped(&self, tenant: &str, query: &SampleQuery, _step_ns: Option<u64>, _metrics: Option<&[&str]>) -> impl Future<Output = Result<Vec<SampleRow>, StoreError>> + Send {
        self.read_samples(tenant, query)
    }

    /// Of the sequence numbers `first..=last` of an epoch, the ones stored already, each with
    /// the earliest position it was stored at. After a gateway stopped between storing a batch
    /// and noting it, they are there and noted nowhere.
    fn present(&self, tenant: &str, producer: Id128, epoch: Id128, first: u64, last: u64) -> impl Future<Output = Result<BTreeMap<u64, u64>, StoreError>> + Send;

    /// Puts a run on the tenant's roster, if it is not there, with the first position it may
    /// have records at. Done before its records are stored: a run on the roster with nothing
    /// stored costs a look, and a run missing from it would hide records.
    fn enlist(&self, tenant: &str, producer: Id128, epoch: Id128, first_k: u64) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Notes that these runs of one stream of the epoch are stored, removes the insert that
    /// stored them from the journal, and publishes the log through position `through_k`, all in
    /// one step. Publication stops below any other insert still in the journal.
    #[allow(clippy::too_many_arguments)]
    fn acknowledge(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, runs: &[(u64, u64)], through_k: u64, query_id: Option<&str>) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Makes final every insert left in the journal: stops it if it still runs, notes what it
    /// stored, and takes it out. Called before each batch is stored, and when a gateway starts.
    fn settle(&self, tenant: &str) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// The end of the log a reader may ask about. Past it, positions may still be filled.
    fn published(&self, tenant: &str) -> impl Future<Output = Result<u64, StoreError>> + Send;

    /// What places each run's range for a question at V by K: see `infr_resolve::window`.
    /// Enough to place the ranges as every record would, and no more.
    fn marks(&self, tenant: &str, k: u64, v: u64, rules: &Rules) -> impl Future<Output = Result<Marks, StoreError>> + Send;

    /// Reads ahead what every moment's marks at K share, while what chooses the moments is read:
    /// nothing a reader sees changes by it, and one that fails is read again when marked.
    fn ready_marks(&self, tenant: &str, k: u64) -> impl Future<Output = ()> + Send {
        let _ = (tenant, k);
        async {}
    }

    /// Each producer's latest scan start at K. A question that names no time is asked at the
    /// earliest of them, the latest moment every host had looked; the page follows the newest.
    fn latest_scans(&self, tenant: &str, k: u64) -> impl Future<Output = Result<BTreeMap<Id128, u64>, StoreError>> + Send;

    /// Each producer's latest sample of its host at K, on the wall clock, of those at or after
    /// `from_ns`: a producer with none since is not there. Samples come after the scan they were
    /// taken at: the newest moment waits for them. Only the recent ones are read, however long
    /// the history.
    fn latest_host_samples(&self, tenant: &str, k: u64, from_ns: u64) -> impl Future<Output = Result<BTreeMap<Id128, u64>, StoreError>> + Send;

    /// The records of these ranges stored up to K, each once, at its earliest position.
    fn read_ranges(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> impl Future<Output = Result<Vec<Stored>, StoreError>> + Send;

    /// Like `read_ranges`, omitting `kind = 'conn'` records (~93% of rows) for topology-only
    /// callers (`tie_these`, `metrics`, `overview`, `ports`) that never read connection edges.
    fn read_ranges_topology(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> impl Future<Output = Result<Vec<Stored>, StoreError>> + Send {
        self.read_ranges(tenant, ranges, k)
    }

    /// The tenant's rows up to position `up_to_k`, or all of them: each producer, epoch and
    /// sequence number once, at its earliest position, in order of position.
    fn read_lines(&self, tenant: &str, up_to_k: Option<u64>) -> impl Future<Output = Result<Vec<Row>, StoreError>> + Send;

    /// The same, as records.
    fn read(&self, tenant: &str, up_to_k: Option<u64>) -> impl Future<Output = Result<Vec<Stored>, StoreError>> + Send {
        async move { Ok(self.read_lines(tenant, up_to_k).await?.into_iter().map(|row| row.stored).collect()) }
    }

    /// Storage engine health, active table/rollup sizes, and published record watermark.
    fn storage_stats(&self, tenant: &str) -> impl Future<Output = Result<StorageStats, StoreError>> + Send {
        async move {
            let published_k = self.published(tenant).await?;
            Ok(StorageStats { engine: "memory".into(), published_k, memory_bytes: None, memory_limit_bytes: None, tables: Vec::new(), rollups_active: false })
        }
    }
}

/// Row count and disk usage for one active storage table or materialized rollup.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct StorageTableStat {
    pub name: String,
    pub role: String,
    pub rows: u64,
    pub bytes_on_disk: u64,
    pub bytes_uncompressed: u64,
    pub parts: u64,
}

/// Live storage telemetry returned by `GET /v1/storage/stats`.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct StorageStats {
    pub engine: String,
    pub published_k: u64,
    pub memory_bytes: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
    pub tables: Vec<StorageTableStat>,
    pub rollups_active: bool,
}

/// Each record once, at its earliest position, in order of position.
pub fn earliest(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by_key(|row| row.stored.k);
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|row| seen.insert((row.stored.record.producer, row.stored.record.epoch, row.stored.record.seq)));
    rows
}

/// A row for a record that has no line of its own yet: the line is the record written out.
pub fn row(k: u64, record: Record) -> Row {
    let line = serde_json::to_string(&record).unwrap_or_default();
    Row { stored: Stored { k, record }, line }
}

/// What enrolling a producer came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bound {
    /// It is enrolled, now or before, with this key.
    Enrolled,
    /// It is enrolled already with another key. Nothing was changed.
    OtherKey,
}

// ---- Kept documents: projects, their dashboards and the map's places, each by version. ----
//
// A head row for each document and one row for each version, keyed by tenant, kind, project and
// slug. A project's key is its name with an empty slug. The map's places are a project's, keyed
// by its name with an empty slug, or Everything's, keyed by an empty name and slug. Each version is the text sent, byte for
// byte. A change names the version it was made from. Writes that depend on each other lock the
// project's head first, then the dashboard's, in one transaction.

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DocKind {
    Project,
    Dashboard,
    /// Where a person placed the map's nodes and which groups they folded.
    MapPlaces,
}

impl DocKind {
    pub fn name(self) -> &'static str {
        match self {
            DocKind::Project => "project",
            DocKind::Dashboard => "dashboard",
            DocKind::MapPlaces => "map-places",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DocKey {
    pub kind: DocKind,
    pub project: String,
    /// A dashboard's slug; empty for a project.
    pub slug: String,
}

impl DocKey {
    pub fn project(name: &str) -> DocKey {
        DocKey { kind: DocKind::Project, project: name.to_string(), slug: String::new() }
    }

    pub fn dashboard(project: &str, slug: &str) -> DocKey {
        DocKey { kind: DocKind::Dashboard, project: project.to_string(), slug: slug.to_string() }
    }

    /// The map's places: a project's, or Everything's when `project` is empty.
    pub fn map_places(project: &str) -> DocKey {
        DocKey { kind: DocKind::MapPlaces, project: project.to_string(), slug: String::new() }
    }

    /// Whether the document is kept only while its project is live: a dashboard, and a project's
    /// map places. Everything's places are of no project.
    pub fn needs_project(&self) -> bool {
        match self.kind {
            DocKind::Project => false,
            DocKind::Dashboard => true,
            DocKind::MapPlaces => !self.project.is_empty(),
        }
    }

    /// The key of this document's project's head.
    pub fn of_project(&self) -> DocKey {
        DocKey::project(&self.project)
    }
}

/// The version a change was made from: none, for a document made new.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    New,
    At(u64),
}

/// Who made a change, why, and when.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub author: String,
    pub note: String,
    pub at_ns: u64,
}

/// What a head holds besides its version, for lists: the title, a project's landing, and its
/// count of parts or a dashboard's of panels.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HeadInfo {
    pub title: String,
    pub landing: Option<String>,
    pub count: u32,
}

/// What a write is stored only while it holds: a dashboard while its project is at the version it
/// was checked against, a project's landing while that dashboard is live.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Guard {
    pub project_version: Option<u64>,
    pub landing: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VersionMeta {
    pub version: u64,
    pub author: String,
    pub note: String,
    pub at_ns: u64,
    /// The text's length in bytes: none for a removal.
    pub bytes: u64,
    pub removed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Head {
    Missing,
    Live(VersionMeta, HeadInfo),
    /// Removed at this version.
    Removed(VersionMeta),
}

/// A project's live head and what its state is read from, at one moment: how many of its senders
/// have a live token and how many of its dashboards are live, exactly, and its landing's head.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectState {
    pub meta: VersionMeta,
    pub info: HeadInfo,
    pub live_tokens: u64,
    pub dashboards: u64,
    pub landing: Head,
}

/// A page of a project's dashboards and the head they were read with, at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardPage {
    pub meta: VersionMeta,
    pub info: HeadInfo,
    pub dashboards: Vec<(DocKey, VersionMeta, HeadInfo)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeptDoc {
    pub meta: VersionMeta,
    pub text: String,
}

/// What a write came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Put {
    Stored(VersionMeta),
    /// The text is the current version's: nothing was stored.
    Unchanged(VersionMeta),
    /// Made from a version that is not the current one.
    Stale { current: u64 },
    /// Made new, and the document is there.
    Exists { current: u64 },
    /// The document, or its project, is not there.
    Missing,
    /// Removed already, at this version.
    Removed { at: u64 },
    /// A dashboard checked against a version of its project that is no longer the current one.
    ProjectMoved { current: u64 },
    /// A landing that names no live dashboard.
    NoLanding { slug: String },
    /// The project's landing, which is never removed.
    IsLanding,
    /// No permit within its wait: too many changes at once.
    Busy,
}

/// How many document writes run at once, and how long one waits for its turn.
pub const DOC_WRITES: usize = 4;
pub const DOC_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Who made what the server makes itself, and the note of a project's starter.
pub const STARTER_AUTHOR: &str = "infrensic";
pub const STARTER_NOTE: &str = "made with the project";
/// The note of a landing's version the generator wrote, before the K its evidence was read at:
/// "made from what the project sent, at K 4242".
pub const GENERATED_NOTE: &str = "made from what the project sent, at K";

/// The note of a version the generator wrote from evidence read at K `k`.
pub fn generated_note(k: u64) -> String {
    format!("{GENERATED_NOTE} {k}")
}

/// The starter a project is made with when its landing names no dashboard: no panels. Its schema
/// is `/1`, which is read for as long as the server reads dashboards.
pub fn starter_text(project: &str, title: &str) -> String {
    let doc = serde_json::json!({ "schema": "infrensic.dashboard/1", "title": title, "project": project, "time": { "default": "1h" }, "panels": [] });
    serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n"
}

/// A head as a write finds it under its locks.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadRow {
    pub version: u64,
    pub removed: bool,
    pub landing: Option<String>,
}

/// What a write found under its locks: its project's head, its own, whether its text is the
/// current version's, and whether the landing it sets is a live dashboard.
pub struct Found {
    pub project: Option<HeadRow>,
    pub doc: Option<HeadRow>,
    pub same_text: bool,
    pub landing_live: bool,
}

/// Whether a `doc_put` stops, and with what, or stores its version: both stores decide by this.
pub fn put_outcome(key: &DocKey, base: Base, guard: &Guard, found: &Found, current: impl FnOnce() -> Option<VersionMeta>) -> Result<u64, Put> {
    if key.needs_project() && found.project.as_ref().is_none_or(|p| p.removed) {
        return Err(Put::Missing);
    }
    let next = match (base, &found.doc) {
        (Base::New, Some(head)) => return Err(Put::Exists { current: head.version }),
        (Base::New, None) => 1,
        (Base::At(_), None) => return Err(Put::Missing),
        (Base::At(n), Some(head)) if head.version != n => return Err(Put::Stale { current: head.version }),
        (Base::At(n), Some(head)) => {
            if !head.removed && found.same_text {
                return Err(current().map(Put::Unchanged).unwrap_or(Put::Missing));
            }
            n + 1
        }
    };
    if let (Some(asked), Some(project)) = (guard.project_version, &found.project)
        && project.version != asked
    {
        return Err(Put::ProjectMoved { current: project.version });
    }
    if let Some(slug) = &guard.landing
        && !found.landing_live
    {
        return Err(Put::NoLanding { slug: slug.clone() });
    }
    Ok(next)
}

/// The same for a `doc_remove`: the version the removal is, or why there is none.
pub fn remove_outcome(key: &DocKey, base: u64, found: &Found) -> Result<u64, Put> {
    let Some(head) = &found.doc else { return Err(Put::Missing) };
    if head.removed {
        return Err(Put::Removed { at: head.version });
    }
    if head.version != base {
        return Err(Put::Stale { current: head.version });
    }
    if key.kind == DocKind::Dashboard && found.project.as_ref().and_then(|p| p.landing.as_deref()) == Some(key.slug.as_str()) {
        return Err(Put::IsLanding);
    }
    Ok(base + 1)
}

/// Where projects and dashboards are kept, each by version.
pub trait Documents: Send + Sync + 'static {
    /// Stores a version of a document made from `base`, while `guard` holds. The same text as the
    /// current version is `Unchanged`, and stores nothing.
    #[allow(clippy::too_many_arguments)]
    fn doc_put(&self, tenant: &str, key: &DocKey, base: Base, text: &str, info: &HeadInfo, guard: &Guard, change: &Change) -> impl Future<Output = Result<Put, StoreError>> + Send;
    /// Makes a project at version 1, and its starter dashboard with it when one is given: the slug
    /// its landing names, and its head. Without a starter, the landing must be a live dashboard.
    fn doc_make_project(&self, tenant: &str, name: &str, text: &str, info: &HeadInfo, starter: Option<(&str, &HeadInfo)>, change: &Change) -> impl Future<Output = Result<Put, StoreError>> + Send;
    /// Marks a document removed, as a version of its own made from `base`.
    fn doc_remove(&self, tenant: &str, key: &DocKey, base: u64, change: &Change) -> impl Future<Output = Result<Put, StoreError>> + Send;
    fn doc_head(&self, tenant: &str, key: &DocKey) -> impl Future<Output = Result<Head, StoreError>> + Send;
    /// One version's text and what is known of it.
    fn doc_get(&self, tenant: &str, key: &DocKey, version: u64) -> impl Future<Output = Result<Option<KeptDoc>, StoreError>> + Send;
    /// Versions before `before`, newest first, at most `limit`.
    fn doc_versions(&self, tenant: &str, key: &DocKey, before: Option<u64>, limit: usize) -> impl Future<Output = Result<Vec<VersionMeta>, StoreError>> + Send;
    /// Live documents of a kind, of one project or of every one, by slug (or name) after `after`,
    /// at most `limit`, each with its current version.
    fn doc_list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> impl Future<Output = Result<Vec<(DocKey, VersionMeta, HeadInfo)>, StoreError>> + Send;
    /// A project's live head and a page of its live dashboards, as `doc_list` gives them, read at
    /// one moment: none when the project is not live.
    fn doc_dashboards(&self, tenant: &str, project: &str, after: Option<&str>, limit: usize) -> impl Future<Output = Result<Option<DashboardPage>, StoreError>> + Send;
}

/// Who may send: join tokens, and the producers that have enrolled with them. And, wider than its
/// name, what the server keeps besides telemetry: its documents.
pub trait Registry: Documents + Send + Sync + 'static {
    /// Keeps the hash of a new token, good until `expires_s`.
    fn token_add(&self, tenant: &str, hash: &str, expires_s: u64) -> impl Future<Output = Result<(), StoreError>> + Send;
    /// Spends a token. The tenant it was made for, if it was there, unspent and in time. It is spent by this call and by no other.
    fn token_take(&self, hash: &str, now_s: u64) -> impl Future<Output = Result<Option<String>, StoreError>> + Send;
    /// Enrols a producer with a key, or notes its new certificate's end if it is enrolled with that key already.
    fn producer_bind(&self, tenant: &str, producer: Id128, key_hash: &str, cert_ends_s: u64) -> impl Future<Output = Result<Bound, StoreError>> + Send;
    /// Every producer enrolled for this tenant.
    fn producers(&self, tenant: &str) -> impl Future<Output = Result<Vec<Id128>, StoreError>> + Send;
    /// The key a producer enrolled with, if it is enrolled.
    fn producer_key(&self, tenant: &str, producer: Id128) -> impl Future<Output = Result<Option<String>, StoreError>> + Send;
    /// Keeps the hash of a new sender's ingest token, unless its name has a live token in the
    /// tenant: one live token to a name.
    fn ingest_token_make(&self, sender: &Sender, hash: &str) -> impl Future<Output = Result<Made, StoreError>> + Send;
    /// Gives a name's sender a new token and revokes its old one, in one step, while the name's
    /// live token is still that sender's, of that project.
    fn ingest_token_rotate(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, hash: &str) -> impl Future<Output = Result<Rotate, StoreError>> + Send;
    /// Revokes a name's live token, in one step, while it is still that sender's, of that project.
    /// A project's last live token needs `last`.
    fn ingest_token_revoke(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, last: bool) -> impl Future<Output = Result<Revoke, StoreError>> + Send;
    /// The sender a token is for, unless it was revoked.
    fn ingest_sender(&self, hash: &str) -> impl Future<Output = Result<Option<Sender>, StoreError>> + Send;
    /// Every sender of the tenant, one row each, by its ID: a name given again to a new token is
    /// another sender, and the rows already stored keep the scope they were sent in.
    fn ingest_senders(&self, tenant: &str) -> impl Future<Output = Result<Vec<SenderRow>, StoreError>> + Send;

    /// The senders of a project, and those whose scope is one of `scopes`: one row for each,
    /// filtered in storage.
    fn ingest_senders_for(&self, tenant: &str, project: &str, scopes: &[String]) -> impl Future<Output = Result<Vec<SenderRow>, StoreError>> + Send;
    /// These senders, by their IDs, one row for each as `ingest_senders` gives it: the senders
    /// of sources a part takes from any sender, read alone, never with every other.
    fn ingest_senders_by_id(&self, tenant: &str, ids: &[Id128]) -> impl Future<Output = Result<Vec<SenderRow>, StoreError>> + Send;
    /// A page of the senders that have, or had, a token of the project, one row each as
    /// `ingest_senders` gives it: by name, the live one first, then by ID, after the sender
    /// `after`, at most `limit`. Read by the project, not the tenant.
    fn project_tokens(&self, tenant: &str, project: &str, after: Option<Id128>, limit: usize) -> impl Future<Output = Result<Vec<SenderRow>, StoreError>> + Send;
    /// What a project's state is read from, at one moment: none when the project is not live.
    fn project_state(&self, tenant: &str, project: &str) -> impl Future<Output = Result<Option<ProjectState>, StoreError>> + Send;
    /// Keeps senders that have no token, each with its scope: ones whose telemetry is loaded from
    /// a capture, not sent. All of them or none, in one step: when one was kept before with
    /// another scope, none is kept, and that one is given with the scope it was first kept with.
    fn ingest_senders_keep(&self, senders: &[Sender]) -> impl Future<Output = Result<Option<(Sender, String)>, StoreError>> + Send;
}

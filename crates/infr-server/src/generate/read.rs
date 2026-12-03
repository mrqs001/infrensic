//! The evidence, read from the store: what a project sent over a window, by its membership at its
//! current version, as the app questions read it.
//!
//! **Only the project's own telemetry is read.** Every question is an app question of the project,
//! or of one of its parts, at the version read once at the start: it is read by the same readers
//! of its parameters (`questions`), the same choice of the project's sources (`chosen_sources`,
//! `app_filter`, so the same placement, ties and clusters) and the same store reads as its route.
//! A source that the page would not show as the project's is never read here either.
//!
//! **What is asked,** in this order, each question counted:
//! - the map at the window's end, when the project has a workload part: each part's state, and
//!   the connections between parts in the 5 minutes before;
//! - the project's sources in the window, each in its part: a part with none sent nothing, and
//!   is asked nothing more; a part's other questions are of the signals its sources sent;
//! - for each part, in the document's order: its metric names; for each HTTP counter, its
//!   increase and its routes; for each duration histogram, the increase of its count and its p95;
//!   for each GPU metric, its maximum; its newest 1,000 lines, and its lines and distinct client
//!   addresses counted; its traces, asked with a limit of 10.
//!
//! **Evidence is what was measured, or it is absent.** A discovery question refused, cut, or
//! unanswered within [`MAX_TIME`] makes the evidence incomplete, with its words in `said`.
//! Panel checks have their own deadline and share discovery's [`MAX_QUESTIONS`]. Idle evidence
//! is recorded with its numbers, as `evidence.rs`'s one rule judges it.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};

use crate::api::{Api, Early};
use crate::generate::evidence::{ClientsSeen, DurationField, DurationHistogram, DurationUnit, EdgeSeen, Evidence, GpuSeen, HttpCounter, LogsSeen, PartIs, PartSeen, SpansSeen};
use crate::projects::{Counterpart, EnricherKind, Project};
use crate::store::{Registry, Store};

/// At most this many questions are asked for one reading.
pub const MAX_QUESTIONS: usize = 60;
/// Discovery asks nothing after this long.
pub const MAX_TIME: Duration = Duration::from_secs(30);
/// A part's newest lines, of which its fields are read.
pub const NEWEST_LINES: usize = 1_000;
/// At most this many route values of a counter.
pub const MAX_ROUTES: usize = 100;
/// Traces are asked with this limit: a part's traces are counted up to it.
pub const TRACES_ASKED: usize = 10;
/// The connections between parts are those of the map in this long before the window's end.
pub const EDGES_LOOKBACK_S: u64 = 300;
/// A duration field is numeric in at least this share of the lines that hold it.
pub const NUMERIC_SHARE: f64 = 0.9;

/// A route label's keys, the first a metric has first.
const ROUTE_KEYS: [&str; 3] = ["http.route", "route", "http_route"];
/// A status label's keys, the first a metric has first.
const STATUS_KEYS: [&str; 7] = ["http.response.status_code", "http.status_code", "status_code", "http_response_status_code", "http_status_code", "status", "code"];
/// The routes that are a health check's, in the order `HttpCounter::health_routes` gives them.
const HEALTH_ROUTES: [&str; 8] = ["/healthz", "/readyz", "/livez", "/health", "/ready", "/live", "/ping", "/metrics"];
/// A line's duration attributes, the first that qualifies taken.
const DURATION_FIELDS: [&str; 6] = ["duration_ms", "request_time", "duration", "latency_ms", "elapsed_ms", "response_time"];
/// A line's route attributes, the first lines hold taken. A path is never a route.
const ROUTE_FIELDS: [&str; 2] = ["http.route", "route"];
/// A client's address, when the project's geo enricher names no field its lines hold.
const CLIENT_FIELDS: [&str; 2] = ["attr.client.address", "attr.client_ip"];
/// What the geo enricher writes of a line's country.
const GEO_FIELD: &str = "attr.geo.country.iso_code";
/// The labels that name a GPU metric's device, the first it has taken.
const DEVICE_KEYS: [&str; 7] = ["device", "gpu", "gpu_index", "index", "uuid", "UUID", "minor_number"];

// ---- What counts HTTP server requests, or times them: the one list. ----
//
// A request figure comes only from an instrument that counts HTTP server requests or times them,
// as the catalogue tells it by the words of the metric's name (split at anything not a letter or
// a digit) and its unit. Anything else is not read as requests: a panel missed is better than one
// that calls bytes or a database's queries requests.
// - **Counts them:** a `sum` whose name has the word `http` and `request` or `requests`, none of
//   `NOT_A_COUNT`, in a unit of `COUNT_UNITS`.
// - **Times them:** a `histogram` whose name has the word `http`, `request`, `requests` or
//   `server`, and `duration` or `latency`; its unit is then s or ms (`unit_of`).
// A name with the word `client` is a client's calls, never a part's own requests.

/// A request counter's name has none of these words: a size, or a time, is not a count.
const NOT_A_COUNT: [&str; 11] = ["byte", "bytes", "size", "body", "duration", "latency", "seconds", "milliseconds", "ms", "time", "active"];
/// A request counter's unit: none, or a count of requests.
const COUNT_UNITS: [&str; 4] = ["", "1", "{request}", "{requests}"];

fn name_words(name: &str) -> Vec<String> {
    name.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Whether a `sum` of this name and unit counts HTTP server requests.
fn counts_http_requests(name: &str, unit: &str) -> bool {
    let w = name_words(name);
    let has = |word: &str| w.iter().any(|x| x == word);
    has("http") && (has("request") || has("requests")) && !has("client") && !NOT_A_COUNT.iter().any(|x| has(x)) && COUNT_UNITS.contains(&unit)
}

/// Whether a histogram of this name times HTTP server requests.
fn times_http_requests(name: &str) -> bool {
    let w = name_words(name);
    let has = |word: &str| w.iter().any(|x| x == word);
    has("http") && ["request", "requests", "server"].iter().any(|x| has(x)) && (has("duration") || has("latency")) && !has("client")
}

/// The evidence of the project `project` (its name) over `[from_ns, to_ns]` at K `k`, by its
/// membership at its current version, which `project_version` records. K is the one asked, or
/// the end of the published log when that is earlier, as every question takes it.
///
/// Never an error: a project that cannot be read gives evidence with no part, incomplete, and
/// its words.
pub(crate) async fn evidence<S: Store + Registry>(api: &std::sync::Arc<Api<S>>, headers: &axum::http::HeaderMap, kept: Option<&Value>, project: &str, from_ns: u64, to_ns: u64, k: u64) -> Evidence {
    let began = tokio::time::Instant::now();
    let unread = |k: u64, why: String| Evidence { probing: false, empty: Default::default(), unchecked: Default::default(), first_ns: None, project: project.to_string(), project_version: 0, k, from_ns, to_ns, parts: vec![], edges: vec![], complete: false, said: vec![why] };
    let read = async {
        let (version, doc) = crate::api_projects::project_at(api, project, None).await?;
        let k = crate::api::k_for(api, Some(k)).await?;
        Ok::<_, Early>((version, doc, k))
    };
    let (version, doc, k) = match tokio::time::timeout(MAX_TIME, read).await {
        Err(_) => return unread(k, format!("the project {project} was not read within {} s: nothing was asked", MAX_TIME.as_secs())),
        Ok(Err(e)) => return unread(k, format!("the project {project} was not read: {}", words(e).await)),
        Ok(Ok(found)) => found,
    };
    let asker = Questions { api, project: &doc, workload: None };
    let mut reading = Reading { asker: &asker, began, asked: 0, stopped: false, complete: true, said: Vec::new() };
    let mut e = discover(&mut reading, Window { name: project, version, from_ns, to_ns, k }, &doc).await;
    past_retention(api, &mut e);
    if e.complete {
        e.probing = true;
        if let Err(why) = super::check::panels(api, headers, &mut e, &doc, kept, MAX_QUESTIONS - reading.asked).await {
            e.complete = false;
            e.said.push(why);
        }
    }
    e
}

/// Rows past retention are gone, not absent: evidence of a window that begins before them is not
/// whole, and says so first.
pub(crate) fn past_retention<S: Store>(api: &Api<S>, e: &mut Evidence) {
    let from_ns = e.from_ns;
    let now = crate::otlp_http::now_ns();
    let gone: Vec<String> = [(crate::store::Stream::AppPoints, "metric points"), (crate::store::Stream::AppLogs, "log lines"), (crate::store::Stream::AppSpans, "spans")]
        .into_iter()
        .filter_map(|(stream, what)| {
            let horizon = api.store.app_retention().horizon_ns(stream, now);
            (from_ns < horizon).then(|| format!("the window begins before the {what} that are kept, from {horizon}: those before are gone, and were not read"))
        })
        .collect();
    if !gone.is_empty() {
        e.complete = false;
        e.said.splice(0..0, gone);
    }
}

/// What a reading is of: the project's name, the version read, the window and K.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window<'a> {
    pub(crate) name: &'a str,
    pub(crate) version: u64,
    pub(crate) from_ns: u64,
    pub(crate) to_ns: u64,
    pub(crate) k: u64,
}

/// The kind of app question asked: each is answered as its route answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `/v1/graph?project=`: each part's state, and the project's share of the map.
    Map,
    /// `/v1/app/sources?project=`: the project's sources, each in its part.
    Sources,
    /// `/v1/app/metrics`: the metric names of the sources asked.
    Metrics,
    /// `/v1/app/series`.
    Series,
    /// `/v1/app/series` of a histogram's count, as the counter `NAME_count` is: `fn=increase`.
    HistogramCount,
    /// `/v1/app/metrics/values`.
    LabelValues,
    /// `/v1/app/logs`.
    Logs,
    /// `/v1/app/logs/stats`.
    LogStats,
    /// `/v1/app/traces`.
    Traces,
}

/// Who answers a reading's questions: each kind with its route's query string, answered with the
/// fields of its route's answer, or refused in words.
pub(crate) trait Asker {
    fn ask(&self, kind: Kind, raw: &str) -> impl Future<Output = Result<Value, String>> + Send;
}

/// The words of an answer that ended a question early: its `error`, as a page says it.
async fn words(e: Early) -> String {
    let response = *e;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap_or_default();
    serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| format!("it was answered {status}"))
}

pub(crate) async fn or_words<T>(found: Result<T, Early>) -> Result<T, String> {
    match found {
        Ok(v) => Ok(v),
        Err(e) => Err(words(e).await),
    }
}

/// A store's answer to an app question, or its refusal, or the database's words.
async fn stored<T>(found: Result<Result<T, String>, crate::store::StoreError>) -> Result<T, String> {
    match found {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(why)) => Err(why),
        Err(e) => Err(words(crate::api::not_now_early(e)).await),
    }
}

/// The questions asked of a store, each as its route asks it: its parameters read by its
/// route's reader, its sources chosen by the project's membership, and its store read.
pub(crate) struct Questions<'a, S> {
    pub(crate) api: &'a Api<S>,
    /// The project at the version every question names.
    pub(crate) project: &'a Project,
    /// A service page reads label values from sources tied to this workload. A project landing
    /// reads them across the project.
    pub(crate) workload: Option<&'a infr_resolve::WorkloadKey>,
}

impl<S: Store + Registry> Asker for Questions<'_, S> {
    async fn ask(&self, kind: Kind, raw: &str) -> Result<Value, String> {
        use crate::api::{asking, chosen_sources};
        use crate::questions::Asked;
        let api = self.api;
        let asked = Asked::of(Some(raw));
        let q = asked.pairs.clone();
        let turn = || async { crate::app_logs::QUESTIONS.acquire().await.map_err(|_| "the server is stopping".to_string()) };
        let k_of = |k: Option<u64>| k.ok_or_else(|| "a question of the evidence names its K".to_string());
        match kind {
            // As `/v1/graph?project=` answers it, at the time given.
            Kind::Map => {
                let m = crate::questions::map(&asked).map_err(|e| e.why)?;
                or_words(asking(api, &m.scope).await).await?;
                let crate::questions::At::Time(at) = m.at else { return Err("the map is asked at the window's end".into()) };
                let k = k_of(m.k)?;
                let found = or_words(crate::api::answer(api, crate::api::When::At(at), k, &crate::api::rules_of(m.lookback_s), self.project.associations()).await).await?;
                let (graph, _) = crate::projects::of_project(self.project, &found.graph);
                Ok(json!({ "k": found.k, "parts": crate::projects::part_states(self.project, &found.graph), "graph": graph }))
            }
            // As `/v1/app/sources?project=` lists them: the project's, each with its part.
            Kind::Sources => {
                let s = crate::questions::sources(&asked).map_err(|e| e.why)?;
                let Some(a) = or_words(asking(api, &s.scope).await).await? else { return Err("the sources are asked of the project".into()) };
                let k = k_of(s.k)?;
                let _turn = turn().await?;
                let chosen = or_words(chosen_sources(api, &q, Some(&a), None, (s.from, s.to), k).await).await?;
                let Some(p) = chosen.placement else { return Err("the project's sources were not placed".into()) };
                let sources: Vec<Value> = p.found.iter().zip(&p.placed).filter(|(_, placed)| placed.in_project).map(|(s, placed)| json!({ "source": s, "part": placed.part })).collect();
                Ok(json!({ "k": k, "sources": sources }))
            }
            // As `/v1/app/metrics` answers it, cut at its limit.
            Kind::Metrics => {
                let m = crate::questions::metric_names(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &m.scope).await).await?;
                let k = k_of(m.k)?;
                let _turn = turn().await?;
                let chosen = or_words(chosen_sources(api, &q, asking.as_ref(), m.workload.as_ref(), (m.from, m.to), k).await).await?;
                let mut names = stored(api.store.app_metric_names(&api.tenant, m.from, m.to, k, chosen.sources.as_deref()).await).await?;
                let truncated = names.len() > crate::store::MAX_NAMES;
                names.truncate(crate::store::MAX_NAMES);
                Ok(json!({ "metrics": names, "truncated": truncated }))
            }
            // As `/v1/app/series` answers it; a histogram's count as the counter its `_count` is.
            Kind::Series | Kind::HistogramCount => {
                use crate::app_metrics::Question;
                let s = crate::questions::series(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &s.scope).await).await?;
                let k = k_of(s.k)?;
                let (from, to) = (s.from, s.to);
                let (step_ns, steps) = (s.step_ns(), s.steps());
                let window_ns = (s.window_s * 1e9) as u64;
                let (names, name_pattern) = match s.name.strip_prefix('~') {
                    Some(pattern) => (Vec::new(), Some(pattern.to_string())),
                    None => (crate::api::name_forms(&s.name), None),
                };
                let read_from = from.saturating_sub(window_ns.max(step_ns)).saturating_sub(crate::api::LOOKBEHIND_NS);
                let _turn = turn().await?;
                let chosen = or_words(chosen_sources(api, &q, asking.as_ref(), s.workload.as_ref(), (read_from, to), k).await).await?;
                let read = crate::store::PointsRead { names, name_pattern, wheres: s.wheres.clone(), ors: s.ors.clone(), sources: chosen.sources, from_ns: read_from, to_ns: to, k, max_points: None, max_bytes: None, step_ns: None, skip_buckets: !matches!(s.ask, crate::app_metrics::Ask::Quantile(_) | crate::app_metrics::Ask::BucketRate) };
                let mut streams = stored(api.store.read_points(&api.tenant, &read).await).await?;
                if kind == Kind::HistogramCount {
                    // A histogram's count is a counter of its observations: `NAME_count`. Its
                    // values are its count at each point.
                    for stream in streams.iter_mut().filter(|s| s.histogram) {
                        (stream.histogram, stream.monotonic) = (false, true);
                        stream.bounds.clear();
                        stream.counts.clear();
                    }
                }
                let times_ms: Vec<i64> = (0..steps as u64).map(|i| ((from + i * step_ns) / 1_000_000) as i64).collect();
                let question = Question { ask: s.ask.clone(), agg: s.agg, by: s.by.clone(), times_ms, step_ms: (step_ns / 1_000_000) as i64, window_ms: (window_ns / 1_000_000) as i64, topk: s.topk, instant: from == to };
                crate::app_metrics::preflight(&streams, &question)?;
                let answered = crate::app_metrics::answer(&streams, &question);
                if answered.series.len() * steps > crate::app_metrics::MAX_CELLS {
                    return Err(format!("{} series of {steps} steps is more than {} values", answered.series.len(), crate::app_metrics::MAX_CELLS));
                }
                Ok(json!({ "series": answered.series, "refused": answered.refused }))
            }
            // As `/v1/app/metrics/values` answers it.
            Kind::LabelValues => {
                let v = crate::questions::label_values(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &v.scope).await).await?;
                let k = k_of(v.k)?;
                let _turn = turn().await?;
                let chosen = or_words(chosen_sources(api, &q, asking.as_ref(), self.workload, (v.from, v.to), k).await).await?;
                let read = crate::store::LabelValuesRead { names: crate::api::name_forms(&v.metric), label: v.label.clone(), sources: chosen.sources, from_ns: v.from, to_ns: v.to, k, limit: v.limit };
                let values = stored(api.store.app_label_values(&api.tenant, &read).await).await?;
                Ok(json!({ "values": values.values, "truncated": values.truncated }))
            }
            // As `/v1/app/logs` answers its first page.
            Kind::Logs => {
                let l = crate::questions::logs(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &l.scope).await).await?;
                let k = k_of(l.k)?;
                let _turn = turn().await?;
                let (filter, _) = or_words(crate::api::app_filter(api, &q, l.filters, (l.from, l.to), k, asking.as_ref(), (l.from, l.to)).await).await?;
                let mut lines = stored(api.store.read_logs(&api.tenant, &crate::app_logs::LogsRead { filter, order: l.order, limit: l.limit, after: None }).await).await?;
                let more = lines.len() > l.limit;
                lines.truncate(l.limit);
                Ok(json!({ "lines": lines, "more": more }))
            }
            // As `/v1/app/logs/stats` answers it.
            Kind::LogStats => {
                let s = crate::questions::log_stats(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &s.scope).await).await?;
                let k = k_of(s.k)?;
                let _turn = turn().await?;
                let (filter, _) = or_words(crate::api::app_filter(api, &q, s.filters, (s.from, s.to), k, asking.as_ref(), (s.from, s.to)).await).await?;
                let read = crate::app_logs::StatsRead { filter, by: s.by, aggs: s.aggs, sort: s.sort, limit: s.limit, step_ns: s.step_ns };
                let stats = stored(api.store.log_stats(&api.tenant, &read).await).await?;
                Ok(json!({ "groups": stats.groups, "truncated": stats.truncated }))
            }
            // As `/v1/app/traces` answers it: the membership chosen over all a trace may read.
            Kind::Traces => {
                let t = crate::questions::traces(&asked).map_err(|e| e.why)?;
                let asking = or_words(asking(api, &t.scope).await).await?;
                let k = k_of(t.k)?;
                let _turn = turn().await?;
                let margin = crate::app_logs::TRACE_MARGIN_NS;
                let (filter, _) = or_words(crate::api::app_filter(api, &q, t.filters, (t.from, t.to), k, asking.as_ref(), (t.from.saturating_sub(margin), t.to.saturating_add(margin))).await).await?;
                let traces = stored(api.store.read_traces(&api.tenant, &crate::app_logs::TracesRead { filter, order: t.order, limit: t.limit }).await).await?;
                Ok(json!({ "traces": traces.traces, "truncated": traces.truncated }))
            }
        }
    }
}

// ---- The reading: its questions counted and timed, and what each answer says. ----

/// A reading in progress: what it asked, and what it has to say.
struct Reading<'a, A> {
    asker: &'a A,
    began: tokio::time::Instant,
    asked: usize,
    /// No question is asked after a time-out or the last question allowed.
    stopped: bool,
    complete: bool,
    said: Vec<String>,
}

impl<A: Asker> Reading<'_, A> {
    /// Says why the evidence is not whole.
    fn not_whole(&mut self, why: String) {
        self.complete = false;
        self.said.push(why);
    }

    fn stop(&mut self, why: String) {
        self.stopped = true;
        self.not_whole(why);
    }

    /// One question, counted and within the time left: its answer, or nothing, with why said.
    async fn ask(&mut self, what: &str, kind: Kind, raw: &str) -> Option<Value> {
        if self.stopped {
            return None;
        }
        if self.asked >= MAX_QUESTIONS {
            self.stop(format!("the reading stopped before asking for {what}: it asks at most {MAX_QUESTIONS} questions, and this project needs more"));
            return None;
        }
        let left = MAX_TIME.saturating_sub(self.began.elapsed());
        if left.is_zero() {
            self.stop(format!("the reading stopped before asking for {what}: it asks nothing after {} s", MAX_TIME.as_secs()));
            return None;
        }
        self.asked += 1;
        match tokio::time::timeout(left, self.asker.ask(kind, raw)).await {
            Err(_) => {
                self.stop(format!("asking for {what} took longer than the reading's {} s: nothing after it was asked", MAX_TIME.as_secs()));
                None
            }
            Ok(Err(why)) => {
                self.not_whole(format!("asking for {what} was refused: {why}"));
                None
            }
            Ok(Ok(answer)) => Some(answer),
        }
    }

    /// A series question's one value at its one step: none when it has none, and nothing when
    /// it was refused, whole or for any of its streams.
    async fn value(&mut self, what: &str, kind: Kind, raw: &str) -> Option<Option<f64>> {
        let answer = self.ask(what, kind, raw).await?;
        if let Some(refused) = answer["refused"].as_array().filter(|r| !r.is_empty()) {
            let why: Vec<&str> = refused.iter().filter_map(|r| r["why"].as_str()).collect();
            self.not_whole(format!("asking for {what} was refused for {} of its series: {}", refused.len(), why.join("; ")));
            return None;
        }
        let series = answer["series"].as_array().cloned().unwrap_or_default();
        if series.len() > 1 {
            self.not_whole(format!("asking for {what} gave {} series, not one", series.len()));
            return None;
        }
        Some(series.first().and_then(|s| s["values"].as_array().and_then(|v| v.last()).and_then(Value::as_f64)))
    }
}

/// A query string of these pairs.
fn query(pairs: &[(&str, String)]) -> String {
    form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str()))).finish()
}

/// Reads the evidence with these questions: the project at the version read, over the window.
pub(crate) async fn read_with<A: Asker>(asker: &A, w: Window<'_>, project: &Project, began: tokio::time::Instant) -> Evidence {
    let mut r = Reading { asker, began, asked: 0, stopped: false, complete: true, said: Vec::new() };
    discover(&mut r, w, project).await
}

async fn discover<A: Asker>(r: &mut Reading<'_, A>, w: Window<'_>, project: &Project) -> Evidence {
    let mut parts: Vec<PartSeen> = project.parts.iter().map(|p| PartSeen { id: p.id.clone(), is: part_is(&p.is), state: None, counters: vec![], histograms: vec![], logs: None, spans: None, clients: None, instruments: vec![], resources: vec![], resource_at_v: None, gpu: vec![] }).collect();
    let of_project = |extra: &[(&str, String)]| {
        let mut pairs = vec![("project", w.name.to_string()), ("project_version", w.version.to_string()), ("k", w.k.to_string())];
        pairs.extend(extra.iter().cloned());
        query(&pairs)
    };
    let mut edges = Vec::new();
    if project.parts.iter().any(|p| matches!(p.is, Counterpart::Workload(_))) {
        let raw = of_project(&[("at", w.to_ns.to_string()), ("lookback_s", EDGES_LOOKBACK_S.to_string())]);
        if let Some(map) = r.ask("the project's map at the window's end", Kind::Map, &raw).await {
            for state in map["parts"].as_array().map(Vec::as_slice).unwrap_or_default() {
                if let Some(part) = parts.iter_mut().find(|p| state["id"] == p.id.as_str()) {
                    part.state = state["state"].as_str().map(str::to_string);
                }
            }
            edges = edges_between(project, &map["graph"]["edges"]);
        }
    }
    let window = [("from", w.from_ns.to_string()), ("to", w.to_ns.to_string())];
    // What each part's sources sent in the window.
    let mut first_ns = None;
    let mut signals: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Some(found) = r.ask("the project's sources in the window", Kind::Sources, &of_project(&window)).await {
        for s in found["sources"].as_array().map(Vec::as_slice).unwrap_or_default() {
            if let Some(part) = s["part"].as_str() {
                if let Some(t) = s["source"]["first_ns"].as_u64() {
                    first_ns = Some(first_ns.map_or(t, |old: u64| old.min(t)));
                }
                let sent = signals.entry(part.to_string()).or_default();
                sent.extend(s["source"]["signals"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string));
            }
        }
    }
    for (part, seen) in project.parts.iter().zip(&mut parts) {
        let Some(sent) = signals.get(&part.id) else { continue };
        let of_part = |extra: &[(&str, String)]| {
            let mut pairs = vec![("part", part.id.clone())];
            pairs.extend(extra.iter().cloned());
            of_project(&pairs)
        };
        if sent.contains("metrics") {
            metrics(r, &part.id, seen, &of_part, w).await;
        }
        if sent.contains("logs") {
            logs(r, &part.id, seen, &of_part, &window, project).await;
        }
        if sent.contains("traces") {
            let raw = of_part(&[window[0].clone(), window[1].clone(), ("limit", TRACES_ASKED.to_string())]);
            if let Some(found) = r.ask(&format!("the traces of part {}", part.id), Kind::Traces, &raw).await {
                let traces = found["traces"].as_array().map_or(0, Vec::len) as u64;
                seen.spans = (traces > 0).then_some(SpansSeen { traces });
                // Ten are asked, to tell busy from idle: a cut there is "at least ten", which is
                // all the question asks. It is said so, and the evidence is still whole.
                if found["truncated"] == true {
                    r.said.push(format!("the traces of part {} were cut at {traces}: it sent at least {traces}, and a reading asks no more than {TRACES_ASKED}", part.id));
                }
            }
        }
    }
    Evidence { probing: false, empty: Default::default(), unchecked: Default::default(), first_ns, project: w.name.to_string(), project_version: w.version, k: w.k, from_ns: w.from_ns, to_ns: w.to_ns, parts, edges, complete: r.complete, said: std::mem::take(&mut r.said) }
}

fn part_is(is: &Counterpart) -> PartIs {
    match is {
        Counterpart::Workload(_) => PartIs::Workload,
        Counterpart::Source(_) => PartIs::Source,
        Counterpart::None => PartIs::None,
    }
}

/// The connections from one part to another, from the project's share of the map: an edge whose
/// two ends are each one workload of a part, and two parts, in a known direction, with
/// connections known to have been open. An end that may be several workloads, or one that is not
/// known, is no part's.
fn edges_between(project: &Project, edges: &Value) -> Vec<EdgeSeen> {
    let part_of = |party: &Value| match serde_json::from_value::<infr_resolve::Party>(party.clone()) {
        Ok(infr_resolve::Party::Workload(key)) => project.parts.iter().find(|p| p.is == Counterpart::Workload(key.clone())).map(|p| p.id.clone()),
        _ => None,
    };
    let mut between: BTreeMap<(String, String), u64> = BTreeMap::new();
    for e in edges.as_array().map(Vec::as_slice).unwrap_or_default() {
        let connections = e["connections"].as_u64().unwrap_or(0);
        if connections == 0 || e["direction_known"] != true {
            continue;
        }
        if let (Some(from), Some(to)) = (part_of(&e["client"]), part_of(&e["server"]))
            && from != to
        {
            *between.entry((from, to)).or_default() += connections;
        }
    }
    between.into_iter().map(|((from_part, to_part), connections)| EdgeSeen { from_part, to_part, connections }).collect()
}

/// The window as one step at its end, over all of it: a series question's one value.
fn whole_window(w: Window<'_>) -> [(&'static str, String); 4] {
    let secs = format!("{}", (w.to_ns - w.from_ns) as f64 / 1e9);
    [("from", w.to_ns.to_string()), ("to", w.to_ns.to_string()), ("step_s", secs.clone()), ("window_s", secs)]
}

fn first_key<'k>(keys: &[String], among: &[&'k str]) -> Option<&'k str> {
    among.iter().find(|k| keys.iter().any(|have| have == *k)).copied()
}

/// A histogram's unit: by its own unit, or with none, by its name.
fn unit_of(name: &str, unit: &str) -> Option<DurationUnit> {
    match unit {
        "s" => Some(DurationUnit::S),
        "ms" => Some(DurationUnit::Ms),
        "" => {
            let name = name.to_ascii_lowercase();
            if name.ends_with("_seconds") || name.contains("_seconds_") {
                Some(DurationUnit::S)
            } else if name.ends_with("_ms") || name.ends_with("_milliseconds") || name.contains("_ms_") || name.contains("_milliseconds_") {
                Some(DurationUnit::Ms)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A part's metrics: its HTTP counters, its duration histograms and its GPU metrics.
async fn metrics<A: Asker>(r: &mut Reading<'_, A>, part: &str, seen: &mut PartSeen, of_part: &impl Fn(&[(&str, String)]) -> String, w: Window<'_>) {
    let window = [("from", w.from_ns.to_string()), ("to", w.to_ns.to_string())];
    let Some(found) = r.ask(&format!("the metric names of part {part}"), Kind::Metrics, &of_part(&window)).await else { return };
    if found["truncated"] == true {
        r.not_whole(format!("the metric names of part {part} were cut at {}: the rest were not read", crate::store::MAX_NAMES));
    }
    let whole = whole_window(w);
    for m in found["metrics"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let (Some(name), Some(kind)) = (m["name"].as_str(), m["kind"].as_str()) else { continue };
        let keys: Vec<String> = m["label_keys"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string).collect();
        if super::write::db_metric(name).is_some() || name == "kube_pod_container_status_restarts_total" {
            seen.instruments.push(name.to_string());
        }
        let lower = name.to_ascii_lowercase();
        let (route_key, status_key) = (first_key(&keys, &ROUTE_KEYS), first_key(&keys, &STATUS_KEYS));
        // A client's requests, and their durations, are the calls a part makes, not those it
        // answers: never read as its own.
        if lower.contains("client") {
            continue;
        }
        if kind == "sum" && counts_http_requests(name, m["unit"].as_str().unwrap_or_default()) {
            if route_key.is_none() && status_key.is_none() { continue; }
            let what = format!("the increase of {name} of part {part}");
            let mut asked = vec![("name", name.to_string()), ("fn", "increase".to_string())];
            asked.extend(whole.iter().cloned());
            let Some(Some(increase)) = r.value(&what, Kind::Series, &of_part(&asked)).await else { continue };
            let routes: Vec<String> = if let Some(route_key) = route_key {
                let raw = of_part(&[("metric", name.to_string()), ("label", route_key.to_string()), ("limit", MAX_ROUTES.to_string()), window[0].clone(), window[1].clone()]);
                let Some(values) = r.ask(&format!("the routes of {name} of part {part}"), Kind::LabelValues, &raw).await else { continue };
                if values["truncated"] == true {
                    r.not_whole(format!("the routes of {name} of part {part} were cut at {MAX_ROUTES}: its health routes may be among the rest"));
                }
                values["values"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|v| v["value"].as_str()).map(str::to_string).collect()
            } else { Vec::new() };
            let health_routes = HEALTH_ROUTES.iter().filter(|h| routes.iter().any(|r| r == *h)).map(|h| h.to_string()).collect();
            seen.counters.push(HttpCounter { name: name.to_string(), route_key: route_key.map(str::to_string), status_key: status_key.map(str::to_string), routes, health_routes, increase });
        } else if kind == "histogram" && times_http_requests(name) {
            // Streams of one name in several units would pool seconds with milliseconds under one
            // threshold: left out, and said. The catalogue gives `units` when it reads each one.
            let units: BTreeSet<&str> = m["units"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).collect();
            if units.len() > 1 {
                r.said.push(format!("{name} of part {part} has streams in {}: one percentile of them would mix units, so it is not read as a duration", units.into_iter().map(|u| format!("{u:?}")).collect::<Vec<_>>().join(" and ")));
                continue;
            }
            let unit_text = m["unit"].as_str().unwrap_or_default();
            let Some(unit) = unit_of(name, unit_text) else {
                r.said.push(format!("{name} of part {part} is in {unit_text:?}, neither seconds nor milliseconds by its unit or its name: it is not read as a duration"));
                continue;
            };
            let base = ["_bucket", "_count", "_sum"].iter().find_map(|s| name.strip_suffix(s)).unwrap_or(name);
            let mut asked = vec![("name", format!("{base}_count")), ("fn", "increase".to_string())];
            asked.extend(whole.iter().cloned());
            let Some(Some(count)) = r.value(&format!("the count of {base} of part {part}"), Kind::HistogramCount, &of_part(&asked)).await else { continue };
            // No observation has no percentile, and is not asked one.
            let p95 = if count > 0.0 {
                let mut asked = vec![("name", base.to_string()), ("fn", "quantile".to_string()), ("q", "0.95".to_string())];
                asked.extend(whole.iter().cloned());
                let Some(p95) = r.value(&format!("the p95 of {base} of part {part}"), Kind::Series, &of_part(&asked)).await else { continue };
                p95
            } else {
                None
            };
            seen.histograms.push(DurationHistogram { name: base.to_string(), unit, route_key: route_key.map(str::to_string), status_key: status_key.map(str::to_string), count, p95 });
        } else if kind != "histogram" && lower.contains("gpu") && (lower.contains("util") || lower.contains("memory")) {
            let mut asked = vec![("name", name.to_string()), ("fn", "max".to_string()), ("agg", "max".to_string())];
            asked.extend(whole.iter().cloned());
            let Some(Some(max)) = r.value(&format!("the largest value of {name} of part {part}"), Kind::Series, &of_part(&asked)).await else { continue };
            seen.gpu.push(GpuSeen { name: name.to_string(), device_key: first_key(&keys, &DEVICE_KEYS).map(str::to_string), max });
        }
    }
    seen.instruments.sort();
    seen.instruments.dedup();
    seen.counters.sort_by(|a, b| b.increase.total_cmp(&a.increase).then_with(|| a.name.cmp(&b.name)));
    seen.histograms.sort_by(|a, b| b.count.total_cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
}

/// What a part's newest lines say of its fields.
#[derive(Debug, Default, PartialEq)]
struct Fields {
    route_field: Option<String>,
    duration_field: Option<DurationField>,
    event_name: Option<String>,
    client_field: Option<String>,
    geo_field: Option<String>,
}

/// A field of a line, as a query names it: `attr.KEY` or `resource.KEY`.
fn field_of<'l>(line: &'l Value, field: &str) -> Option<&'l str> {
    let (map, key) = if let Some(key) = field.strip_prefix("attr.") { ("attrs", key) } else if let Some(key) = field.strip_prefix("resource.") { ("resource", key) } else { return None };
    line[map][key].as_str().filter(|v| !v.is_empty())
}

/// The fields of these lines: a route, a duration numeric in at least 90% of the lines that hold
/// it, the event name those lines share, a client's address, and the geo enricher's country.
fn fields_of(lines: &[Value], project: &Project) -> Fields {
    let held = |field: &str| lines.iter().any(|l| field_of(l, field).is_some());
    let route_field = ROUTE_FIELDS.iter().map(|f| format!("attr.{f}")).find(|f| held(f));
    let duration_field = DURATION_FIELDS.iter().map(|f| format!("attr.{f}")).find(|f| {
        let holding: Vec<&str> = lines.iter().filter_map(|l| field_of(l, f)).collect();
        let numeric = holding.iter().filter(|v| v.trim().parse::<f64>().is_ok_and(f64::is_finite)).count();
        !holding.is_empty() && numeric as f64 >= NUMERIC_SHARE * holding.len() as f64
    });
    let event_name = duration_field.as_ref().and_then(|f| {
        let names: BTreeSet<&str> = lines.iter().filter(|l| field_of(l, f).is_some()).map(|l| l["event_name"].as_str().unwrap_or_default()).collect();
        match names.into_iter().collect::<Vec<_>>()[..] {
            [one] if !one.is_empty() => Some(one.to_string()),
            _ => None,
        }
    });
    let geo = project.enrichers.iter().find(|e| e.kind == EnricherKind::Geo);
    let client_field = geo.map(|g| g.fields.as_slice()).unwrap_or_default().iter().map(String::as_str).chain(CLIENT_FIELDS).find(|f| held(f)).map(str::to_string);
    let geo_field = (geo.is_some() && client_field.is_some() && held(GEO_FIELD)).then(|| GEO_FIELD.to_string());
    let duration_field = duration_field.map(|field| {
        let unit = if field.ends_with("_ms") { DurationUnit::Ms } else { DurationUnit::S };
        DurationField { field, unit }
    });
    Fields { route_field, duration_field, event_name, client_field, geo_field }
}

/// A part's lines: its newest 1,000 for their fields, then its lines and client addresses
/// counted over the window.
async fn logs<A: Asker>(r: &mut Reading<'_, A>, part: &str, seen: &mut PartSeen, of_part: &impl Fn(&[(&str, String)]) -> String, window: &[(&'static str, String); 2], project: &Project) {
    let raw = of_part(&[window[0].clone(), window[1].clone(), ("limit", NEWEST_LINES.to_string()), ("order", "newest".to_string())]);
    let Some(newest) = r.ask(&format!("the newest lines of part {part}"), Kind::Logs, &raw).await else { return };
    let lines = newest["lines"].as_array().cloned().unwrap_or_default();
    if lines.is_empty() {
        return;
    }
    let fields = fields_of(&lines, project);
    let mut asked = vec![window[0].clone(), window[1].clone(), ("agg", "count".to_string())];
    let distinct = fields.client_field.as_ref().map(|f| format!("count_distinct:{f}"));
    if let Some(d) = &distinct {
        asked.push(("agg", d.clone()));
    }
    let Some(stats) = r.ask(&format!("the count of the lines of part {part}"), Kind::LogStats, &of_part(&asked)).await else { return };
    let group = &stats["groups"][0]["values"];
    let count = group["count"].as_u64().unwrap_or(0);
    if count == 0 {
        return;
    }
    let status_field = ["attr.http.response.status_code", "attr.http.status_code", "attr.status_code", "attr.http_status_code", "attr.http_status", "attr.statusCode", "attr.status"]
        .into_iter().find(|f| lines.iter().any(|l| field_of(l, f).and_then(|v| v.parse::<u16>().ok()).is_some_and(|n| (100..600).contains(&n)))).map(str::to_string);
    let level_field = ["attr.level", "attr.severity", "attr.log.level"].into_iter().find(|f| lines.iter().any(|l| field_of(l, f).is_some()))
        .or_else(|| lines.iter().any(|l| l["severity"].as_str().is_some_and(|s| !s.is_empty())).then_some("severity")).map(str::to_string);
    seen.logs = Some(LogsSeen { status_field, level_field, lines: count, route_field: fields.route_field, duration_field: fields.duration_field, event_name: fields.event_name });
    if let (Some(field), Some(d)) = (fields.client_field, distinct)
        && let Some(n) = group[d.as_str()].as_u64()
    {
        seen.clients = Some(ClientsSeen { field, distinct: n, geo_field: fields.geo_field });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers each question from a script, counting them, after a pause of its own.
    struct Script<F> {
        answer: F,
        asked: AtomicUsize,
        kinds: Mutex<Vec<(Kind, String)>>,
        pause: Duration,
    }

    impl<F: Fn(Kind, &[(String, String)]) -> Result<Value, String> + Sync> Asker for Script<F> {
        async fn ask(&self, kind: Kind, raw: &str) -> Result<Value, String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.kinds.lock().unwrap().push((kind, raw.to_string()));
            tokio::time::sleep(self.pause).await;
            let pairs = crate::questions::Asked::of(Some(raw)).pairs;
            (self.answer)(kind, &pairs)
        }
    }

    fn script<F: Fn(Kind, &[(String, String)]) -> Result<Value, String> + Sync>(answer: F, pause: Duration) -> Script<F> {
        Script { answer, asked: AtomicUsize::new(0), kinds: Mutex::new(Vec::new()), pause }
    }

    fn one<'a>(pairs: &'a [(String, String)], key: &str) -> &'a str {
        pairs.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str())
    }

    /// A project of `n` source parts, `p0` to `pN`.
    fn project(n: usize) -> Project {
        let parts: Vec<Value> = (0..n).map(|i| json!({ "id": format!("p{i}"), "source": { "service.name": format!("s{i}") } })).collect();
        Project::of(&json!({ "name": "many", "title": "Many", "parts": parts, "landing": "overview" })).unwrap()
    }

    /// Every part sends everything: a counter, a histogram, lines with a duration, and traces.
    fn busy(kind: Kind, q: &[(String, String)]) -> Result<Value, String> {
        let one_value = |v: f64| json!({ "series": [{ "labels": {}, "values": [v] }], "refused": [] });
        Ok(match kind {
            Kind::Sources => {
                let n: usize = 30;
                json!({ "sources": (0..n).map(|i| json!({ "source": { "signals": ["metrics", "logs", "traces"] }, "part": format!("p{i}") })).collect::<Vec<_>>() })
            }
            Kind::Metrics => json!({ "metrics": [
                { "name": "http_requests_total", "kind": "sum", "unit": "", "label_keys": ["route", "status_code"], "streams": 2 },
                { "name": "http_request_duration_seconds", "kind": "histogram", "unit": "", "label_keys": ["route"], "streams": 2 } ], "truncated": false }),
            Kind::Series if one(q, "fn") == "quantile" => one_value(0.25),
            Kind::Series | Kind::HistogramCount => one_value(120.0),
            Kind::LabelValues => json!({ "values": [{ "value": "/a", "streams": 1 }, { "value": "/healthz", "streams": 1 }], "truncated": false }),
            Kind::Logs => json!({ "lines": [{ "attrs": { "duration_ms": "12", "route": "/a" }, "resource": {}, "event_name": "done" }], "more": false }),
            Kind::LogStats => json!({ "groups": [{ "by": {}, "values": { "count": 400 } }], "truncated": false }),
            Kind::Traces => json!({ "traces": (0..10).map(|_| json!({})).collect::<Vec<_>>(), "truncated": false }),
            Kind::Map => json!({ "parts": [], "graph": { "edges": [] } }),
        })
    }

    fn window(name: &str) -> Window<'_> {
        Window { name, version: 3, from_ns: 1_000_000_000_000, to_ns: 1_000_000_000_000 + 3_600_000_000_000, k: 77 }
    }

    #[tokio::test]
    async fn at_most_sixty_questions_are_asked() {
        let asker = script(busy, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(30), tokio::time::Instant::now()).await;
        assert_eq!(asker.asked.load(Ordering::SeqCst), MAX_QUESTIONS, "{:?}", asker.kinds.lock().unwrap());
        assert!(!e.complete);
        assert_eq!(e.said.len(), 1, "{:?}", e.said);
        assert_eq!(e.said[0], "the reading stopped before asking for the count of http_request_duration_seconds of part p7: it asks at most 60 questions, and this project needs more");
        // What was asked before the last question is kept: the first parts' evidence.
        assert_eq!(e.parts[0].counters[0].increase, 120.0);
        assert!(e.parts[29].idle() && e.parts[29].logs.is_none(), "the last parts were never asked: {:?}", e.parts[29]);
    }

    #[tokio::test]
    async fn a_busy_part_takes_nine_questions_and_a_small_project_is_whole() {
        let asker = script(busy, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(4), tokio::time::Instant::now()).await;
        // The sources, then each part: names, increase, routes, count, p95, lines, counted, traces.
        assert_eq!(asker.asked.load(Ordering::SeqCst), 1 + 4 * 8);
        assert!(e.complete && e.said.is_empty(), "{:?}", e.said);
        let p = &e.parts[0];
        assert_eq!(p.counters[0].health_routes, ["/healthz"]);
        assert_eq!((p.histograms[0].name.as_str(), p.histograms[0].unit, p.histograms[0].count, p.histograms[0].p95), ("http_request_duration_seconds", DurationUnit::S, 120.0, Some(0.25)));
        assert_eq!(p.logs.as_ref().unwrap().duration_field, Some(DurationField { field: "attr.duration_ms".into(), unit: DurationUnit::Ms }));
        assert_eq!(p.spans, Some(SpansSeen { traces: 10 }));
        // Every question names the project, its version, K and the part.
        for (_, raw) in asker.kinds.lock().unwrap().iter() {
            let pairs = crate::questions::Asked::of(Some(raw)).pairs;
            assert_eq!((one(&pairs, "project"), one(&pairs, "project_version"), one(&pairs, "k")), ("many", "3", "77"), "{raw}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reading_stops_at_max_time() {
        // Each answer takes 11 s: the third is not answered within MAX_TIME (30 s).
        let asker = script(busy, Duration::from_secs(11));
        let e = read_with(&asker, window("many"), &project(4), tokio::time::Instant::now()).await;
        assert_eq!(asker.asked.load(Ordering::SeqCst), 3);
        assert!(!e.complete);
        assert_eq!(e.said, ["asking for the increase of http_requests_total of part p0 took longer than the reading's 30 s: nothing after it was asked"]);
        assert!(e.parts[0].counters.is_empty(), "a time-out is never a value: {:?}", e.parts[0]);
    }

    #[tokio::test]
    async fn a_refusal_or_a_cut_answer_is_said_and_never_a_value() {
        let refusing = |kind: Kind, q: &[(String, String)]| match kind {
            Kind::Series if one(q, "fn") == "quantile" => Err("the question matches more than 500 series: narrow it".to_string()),
            Kind::HistogramCount => Ok(json!({ "series": [{ "labels": {}, "values": [3.0] }], "refused": [{ "labels": {}, "why": "the histogram has 300 bounds, more than 200 this answers" }] })),
            Kind::LabelValues => Ok(json!({ "values": [{ "value": "/a", "streams": 1 }], "truncated": true })),
            _ => busy(kind, q),
        };
        let asker = script(refusing, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(1), tokio::time::Instant::now()).await;
        assert!(!e.complete);
        assert_eq!(
            e.said,
            [
                "the routes of http_requests_total of part p0 were cut at 100: its health routes may be among the rest",
                "asking for the count of http_request_duration_seconds of part p0 was refused for 1 of its series: the histogram has 300 bounds, more than 200 this answers",
            ]
        );
        assert!(e.parts[0].histograms.is_empty(), "{:?}", e.parts[0]);
        // A refused question.
        let refusing = |kind: Kind, q: &[(String, String)]| match kind {
            Kind::Series if one(q, "fn") == "quantile" => Err("the question matches more than 500 series: narrow it".to_string()),
            _ => busy(kind, q),
        };
        let asker = script(refusing, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(1), tokio::time::Instant::now()).await;
        assert_eq!(e.said, ["asking for the p95 of http_request_duration_seconds of part p0 was refused: the question matches more than 500 series: narrow it"]);
        assert!(!e.complete && e.parts[0].histograms.is_empty());
    }

    #[tokio::test]
    async fn the_map_gives_states_and_edges_between_parts() {
        let doc = json!({ "name": "w", "title": "W", "clusters": [{ "name": "lab", "producers": [] }], "parts": [
            { "id": "web", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "shop", "name": "web" } },
            { "id": "api", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "shop", "name": "api" } },
            { "id": "db", "source": { "service.name": "db" } }, { "id": "people" } ], "landing": "overview" });
        let w = |name: &str| json!({ "Workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "shop", "name": name } });
        let edge = |from: Value, to: Value, n: u64, known: bool| json!({ "client": from, "server": to, "connections": n, "possible": 0, "direction_known": known });
        let map = json!({ "parts": [{ "id": "web", "is": "workload", "state": "running" }, { "id": "api", "is": "workload", "state": "gone" }, { "id": "db", "is": "source", "state": null }, { "id": "people", "is": "none", "state": null }],
            "graph": { "edges": [edge(w("web"), w("api"), 4, true), edge(w("web"), w("api"), 2, true), edge(w("api"), w("api"), 9, true), edge(w("api"), w("web"), 3, false), edge(w("web"), w("outside"), 5, true),
                edge(w("api"), json!({ "Candidates": [] }), 1, true), edge(w("api"), w("web"), 0, true)] } });
        let answer = move |kind: Kind, _: &[(String, String)]| match kind {
            Kind::Map => Ok(map.clone()),
            _ => Ok(json!({ "sources": [] })),
        };
        let asker = script(answer, Duration::ZERO);
        let e = read_with(&asker, window("w"), &Project::of(&doc).unwrap(), tokio::time::Instant::now()).await;
        assert!(e.complete, "{:?}", e.said);
        assert_eq!(e.edges, [EdgeSeen { from_part: "web".into(), to_part: "api".into(), connections: 6 }]);
        let states: Vec<(PartIs, Option<&str>)> = e.parts.iter().map(|p| (p.is, p.state.as_deref())).collect();
        assert_eq!(states, [(PartIs::Workload, Some("running")), (PartIs::Workload, Some("gone")), (PartIs::Source, None), (PartIs::None, None)]);
        assert!(e.parts.iter().all(PartSeen::idle), "a part with no source in the window sent nothing");
        let kinds: Vec<Kind> = asker.kinds.lock().unwrap().iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [Kind::Map, Kind::Sources], "a part with no source is asked nothing");
        let map_asked = crate::questions::Asked::of(Some(&asker.kinds.lock().unwrap()[0].1)).pairs;
        assert_eq!((one(&map_asked, "at"), one(&map_asked, "lookback_s")), (window("w").to_ns.to_string().as_str(), "300"));
    }

    fn line(attrs: &[(&str, &str)], event: &str) -> Value {
        json!({ "attrs": attrs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(), "resource": {}, "event_name": event })
    }

    #[test]
    fn a_duration_field_is_numeric_in_nine_lines_of_ten() {
        let p = project(1);
        let mut lines: Vec<Value> = (0..9).map(|i| line(&[("request_time", &format!("0.{i}")), ("path", "/x")], "access")).collect();
        lines.push(line(&[("request_time", "-")], "access"));
        let f = fields_of(&lines, &p);
        assert_eq!(f.duration_field, Some(DurationField { field: "attr.request_time".into(), unit: DurationUnit::S }));
        assert_eq!((f.event_name.as_deref(), f.route_field.as_deref()), (Some("access"), None), "a path is never a route");
        // Eight of ten is not enough, and a text field of that name is none.
        lines[8] = line(&[("request_time", "slow")], "access");
        assert_eq!(fields_of(&lines, &p).duration_field, None);
        let text: Vec<Value> = (0..10).map(|_| line(&[("duration_ms", "fast"), ("http.route", "/a"), ("route", "/b")], "")).collect();
        let f = fields_of(&text, &p);
        assert_eq!((f.duration_field, f.route_field.as_deref()), (None, Some("attr.http.route")));
        // Lines that do not share one event name have none.
        let mixed = vec![line(&[("duration_ms", "3")], "a"), line(&[("duration_ms", "4")], "b"), line(&[("route", "/c")], "c")];
        let f = fields_of(&mixed, &p);
        assert_eq!((f.duration_field.map(|d| d.unit), f.event_name), (Some(DurationUnit::Ms), None));
    }

    #[test]
    fn the_client_field_is_the_geo_enrichers_first() {
        let doc = |enrichers: Value| Project::of(&json!({ "name": "e", "title": "E", "parts": [], "landing": "overview", "enrichers": enrichers })).unwrap();
        let lines = vec![line(&[("client.address", "203.0.113.9"), ("peer", "198.51.100.7"), ("geo.country.iso_code", "NL")], "")];
        let enriched = doc(json!([{ "kind": "geo", "fields": ["attr.nothing", "attr.peer"] }]));
        let f = fields_of(&lines, &enriched);
        assert_eq!((f.client_field.as_deref(), f.geo_field.as_deref()), (Some("attr.peer"), Some("attr.geo.country.iso_code")));
        // Without a geo enricher: the usual field, and no country it wrote.
        let f = fields_of(&lines, &doc(json!([])));
        assert_eq!((f.client_field.as_deref(), f.geo_field), (Some("attr.client.address"), None));
    }

    #[test]
    fn only_what_counts_or_times_http_server_requests_is_read_as_requests() {
        // The OpenTelemetry semantic conventions' names, and Prometheus's, count or time requests.
        for (name, unit) in [("http_server_requests_total", ""), ("http_requests_total", "1"), ("http.server.request.count", "{request}"), ("orchard_http_server_requests_total", "")] {
            assert!(counts_http_requests(name, unit), "{name} in {unit:?}");
        }
        for name in ["http.server.request.duration", "http_server_request_duration_seconds", "orchard_http_server_request_duration_seconds", "http_request_duration_seconds", "http.server.duration"] {
            assert!(times_http_requests(name), "{name}");
        }
        // Bytes, sizes, durations on a counter, a unit of anything else, and a histogram of
        // something other than an HTTP server's requests are not.
        for (name, unit) in [
            ("http_request_body_bytes_total", ""),
            ("http_server_request_size_total", ""),
            ("http_server_request_duration_seconds_total", ""),
            ("http_requests_total", "By"),
            ("http_requests_total", "s"),
            ("http.server.active_requests", "{request}"),
        ] {
            assert!(!counts_http_requests(name, unit), "{name} in {unit:?}");
        }
        for name in ["db_query_duration_seconds", "job_duration_seconds", "http_request_body_size", "rpc.server.duration", "request_latency_ms"] {
            assert!(!times_http_requests(name), "{name}");
        }
    }

    #[tokio::test]
    async fn bytes_and_a_databases_durations_are_no_requests() {
        // A counter of request bytes with route and status labels, and a
        // worker's histogram of database queries.
        let catalogue = |kind: Kind, q: &[(String, String)]| match kind {
            Kind::Sources => Ok(json!({ "sources": [{ "source": { "signals": ["metrics"] }, "part": "p0" }] })),
            Kind::Metrics => Ok(json!({ "metrics": [
                { "name": "http_request_body_bytes_total", "kind": "sum", "unit": "", "label_keys": ["route", "status_code"], "streams": 2 },
                { "name": "db_query_duration_seconds", "kind": "histogram", "unit": "s", "label_keys": ["route", "status"], "streams": 2 } ], "truncated": false })),
            _ => busy(kind, q),
        };
        let asker = script(catalogue, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(1), tokio::time::Instant::now()).await;
        assert!(e.complete, "{:?}", e.said);
        assert!(e.parts[0].counters.is_empty() && e.parts[0].histograms.is_empty(), "{:?}", e.parts[0]);
        assert_eq!(asker.asked.load(Ordering::SeqCst), 2, "neither is asked anything more");
    }

    #[tokio::test]
    async fn twelve_traces_cut_at_ten_are_at_least_ten_said_so_and_the_evidence_is_whole() {
        // Ten traces are asked, to tell busy from idle: a listing cut at ten says "at least ten".
        let cut = |kind: Kind, q: &[(String, String)]| match kind {
            Kind::Traces => Ok(json!({ "traces": (0..10).map(|_| json!({})).collect::<Vec<_>>(), "truncated": true })),
            _ => busy(kind, q),
        };
        let asker = script(cut, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(1), tokio::time::Instant::now()).await;
        assert!(e.complete, "a cut at the limit asked is all the question asks: {:?}", e.said);
        assert_eq!(e.parts[0].spans, Some(SpansSeen { traces: 10 }), "the count stays 10");
        assert_eq!(e.said, ["the traces of part p0 were cut at 10: it sent at least 10, and a reading asks no more than 10"]);
    }

    #[tokio::test]
    async fn a_histogram_whose_streams_are_in_two_units_is_left_out_and_said() {
        // One name, its streams in seconds and in milliseconds: a percentile of them would pool both.
        let mixed = |kind: Kind, q: &[(String, String)]| match kind {
            Kind::Sources => Ok(json!({ "sources": [{ "source": { "signals": ["metrics"] }, "part": "p0" }] })),
            Kind::Metrics => Ok(json!({ "metrics": [
                { "name": "http_server_request_duration", "kind": "histogram", "unit": "s", "units": ["ms", "s"], "label_keys": ["route"], "streams": 2 },
                { "name": "http_server_request_duration_seconds", "kind": "histogram", "unit": "s", "units": ["s"], "label_keys": ["route"], "streams": 2 } ], "truncated": false })),
            _ => busy(kind, q),
        };
        let asker = script(mixed, Duration::ZERO);
        let e = read_with(&asker, window("many"), &project(1), tokio::time::Instant::now()).await;
        assert!(e.complete, "a histogram left out is no question unanswered: {:?}", e.said);
        assert_eq!(e.said, [r#"http_server_request_duration of part p0 has streams in "ms" and "s": one percentile of them would mix units, so it is not read as a duration"#]);
        let names: Vec<&str> = e.parts[0].histograms.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["http_server_request_duration_seconds"], "one unit is read as it was");
    }

    #[test]
    fn a_histograms_unit_is_its_own_or_its_names() {
        assert_eq!(unit_of("http_server_request_duration_seconds", ""), Some(DurationUnit::S));
        assert_eq!(unit_of("latency_ms", ""), Some(DurationUnit::Ms));
        assert_eq!(unit_of("http.server.request.duration", "s"), Some(DurationUnit::S));
        assert_eq!(unit_of("rpc_duration_seconds", "ms"), Some(DurationUnit::Ms), "its own unit first");
        assert_eq!(unit_of("request_duration", ""), None, "never guessed");
        assert_eq!(unit_of("request_duration", "us"), None);
    }
}

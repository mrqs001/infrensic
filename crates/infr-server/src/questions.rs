//! Each route's parameters, read into what its handler asks: one typed reader for the route of
//! each query kind. The handler calls its reader, and the dashboard check calls the same reader
//! through `read`, so a query is refused at its check exactly as its route would refuse it.
//!
//! A refusal names the parameter it is about, and, for one given more than once, which of them:
//! the check turns that back into the pointer of the query's own field.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::v2::Id128;
use infr_resolve::WorkloadKey;

use crate::app_logs::{Agg as LogAgg, AggKind, Order, TraceOrder};
use crate::app_metrics::{Agg, Ask, Func};
use crate::app_query::{Cond, Field};

/// A question as its route was asked it: the path's parameters by name, and the query string's
/// pairs in order, repeated keys and all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    pub path: BTreeMap<String, String>,
    pub pairs: Vec<(String, String)>,
}

impl Asked {
    pub fn of(raw: Option<&str>) -> Asked {
        Asked { path: BTreeMap::new(), pairs: form_urlencoded::parse(raw.unwrap_or("").as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect() }
    }

    pub fn one(&self, key: &str) -> Option<&str> {
        asked_for(key, &self.pairs);
        self.pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn all(&self, key: &str) -> Vec<&str> {
        asked_for(key, &self.pairs);
        self.pairs.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }
}

// ---- The keys a route asked for: what the API's document is tested against (`api_doc.rs`). ----

/// While a test records: the query string it sent, as pairs, and the keys asked of it.
#[cfg(test)]
type Recording = Option<(Vec<(String, String)>, BTreeSet<String>)>;

#[cfg(test)]
thread_local! {
    static ASKED_FOR: std::cell::RefCell<Recording> = const { std::cell::RefCell::new(None) };
}

/// A key was asked of a query string's pairs, by `Asked::one`, `Asked::all` or `api::one`. It is
/// kept only while a test records, on that test's thread, and only when the pairs are those of
/// the request the test sent: a route that asks another question inside, as `/generated` asks
/// the clock, asks it of pairs of its own. Outside tests this is no code at all.
#[cfg(test)]
pub(crate) fn asked_for(key: &str, pairs: &[(String, String)]) {
    ASKED_FOR.with(|kept| {
        if let Some((sent, keys)) = kept.borrow_mut().as_mut()
            && sent.as_slice() == pairs
        {
            keys.insert(key.to_string());
        }
    });
}

#[cfg(not(test))]
#[inline(always)]
pub(crate) fn asked_for(_key: &str, _pairs: &[(String, String)]) {}

/// Records the keys asked of this query string on this thread from now, until `recorded`.
#[cfg(test)]
pub(crate) fn record_asked(query: &str) {
    ASKED_FOR.with(|kept| *kept.borrow_mut() = Some((Asked::of(Some(query)).pairs, BTreeSet::new())));
}

/// The keys asked for since `record_asked`, and recording stops.
#[cfg(test)]
pub(crate) fn recorded() -> BTreeSet<String> {
    ASKED_FOR.with(|kept| kept.borrow_mut().take().map(|(_, keys)| keys).unwrap_or_default())
}

/// Why a question was refused, and the parameter it is about: `index` is which of a repeated
/// parameter's values, from 0.
#[derive(Clone, Debug, PartialEq)]
pub struct AskError {
    pub field: Option<String>,
    pub index: Option<usize>,
    pub why: String,
}

fn bad(field: &str, why: impl Into<String>) -> AskError {
    AskError { field: Some(field.to_string()), index: None, why: why.into() }
}

fn whole_question(why: impl Into<String>) -> AskError {
    AskError { field: None, index: None, why: why.into() }
}

/// Refused when a key that takes one value is given twice, any but the keys `repeated` names:
/// the first would be used, and a cursor made from the question would not know which.
pub fn once_each(a: &Asked, repeated: &[&str]) -> Result<(), AskError> {
    let mut seen = BTreeSet::new();
    match a.pairs.iter().find(|(k, _)| !repeated.contains(&k.as_str()) && !seen.insert(k.as_str())) {
        Some((k, _)) => Err(bad(k, format!("{k} is given twice, and takes one value"))),
        None => Ok(()),
    }
}

/// A time in nanoseconds since 1970, when given.
fn ns(a: &Asked, key: &str) -> Result<Option<u64>, AskError> {
    a.one(key).map(|v| v.parse::<u64>().map_err(|_| bad(key, format!("{key} takes nanoseconds since 1970, not {v}")))).transpose()
}

/// A whole number, when given.
fn whole(a: &Asked, key: &str) -> Result<Option<u64>, AskError> {
    a.one(key).map(|v| v.parse::<u64>().map_err(|_| bad(key, format!("{key} takes a whole number, not {v}")))).transpose()
}

/// The K asked for, when given.
pub fn asked_k(a: &Asked) -> Result<Option<u64>, AskError> {
    whole(a, "k")
}

/// `from` and `to` of an app question, in nanoseconds since 1970.
fn window(a: &Asked) -> Result<(u64, u64), AskError> {
    match (ns(a, "from")?, ns(a, "to")?) {
        (Some(f), Some(t)) if t >= f => Ok((f, t)),
        (None, _) => Err(bad("from", "give from and to, in nanoseconds since 1970, to not before from")),
        _ => Err(bad("to", "give from and to, in nanoseconds since 1970, to not before from")),
    }
}

/// `limit`, from 1 to `max`, or `default` when not given.
fn limit(a: &Asked, default: usize, max: usize) -> Result<usize, AskError> {
    match a.one("limit") {
        None => Ok(default),
        Some(v) => v.parse::<usize>().ok().filter(|n| (1..=max).contains(n)).ok_or_else(|| bad("limit", format!("limit takes a whole number from 1 to {max}, not {v}"))),
    }
}

/// Each of a repeated parameter's conditions, on the table's rows, refused at its own index.
fn conds(a: &Asked, key: &str, table: &str) -> Result<Vec<Cond>, AskError> {
    a.all(key).into_iter().enumerate().map(|(i, text)| Cond::parse(text, table).map_err(|why| AskError { field: Some(key.into()), index: Some(i), why })).collect()
}

/// `workload=AUTHORITY,KIND,NAMESPACE,NAME`, as the map names it.
pub fn workload_of(text: &str) -> Option<WorkloadKey> {
    let mut parts = text.splitn(4, ',');
    let (authority, kind, namespace, name) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let kind = serde_json::from_value(serde_json::Value::String(kind.to_string())).ok()?;
    Some(WorkloadKey { authority: authority.into(), kind, namespace: namespace.into(), name: name.into() })
}

fn joined_workload(a: &Asked) -> Result<Option<WorkloadKey>, AskError> {
    a.one("workload").map(|text| workload_of(text).ok_or_else(|| bad("workload", "workload is AUTHORITY,KIND,NAMESPACE,NAME, as the map names it"))).transpose()
}

/// The project a question is asked of, the version asked, and the part: each read by the
/// route that takes it, and refused in plain words where it cannot be. Or what no project claims
/// (`unclaimed=yes`): never with a project or a part. The dashboard schema names no
/// `unclaimed`, so no document's query can ask it: Explore alone does.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    pub project: Option<String>,
    pub version: Option<u64>,
    pub part: Option<String>,
    pub unclaimed: bool,
}

/// What `unclaimed=yes` beside a project or a part is refused with.
pub const UNCLAIMED_ALONE: &str = "unclaimed=yes asks what no project claims: ask it without project and part";
/// What a route that does not answer what no project claims refuses `unclaimed=yes` with.
pub const NOT_UNCLAIMED: &str = "this route does not answer unclaimed=yes: what no project claims is asked of /v1/graph, /v1/workload, /v1/metrics, /v1/service, /v1/app/sources, /v1/app/series, /v1/app/metrics, /v1/app/metrics/values, and the logs and traces routes";

fn scope(a: &Asked, takes_part: bool) -> Result<Scope, AskError> {
    let unclaimed = match a.one("unclaimed") {
        None | Some("no") => false,
        Some("yes") => true,
        Some(other) => return Err(bad("unclaimed", format!("unclaimed is yes or no, not {other}"))),
    };
    if unclaimed && (a.one("project").is_some() || a.one("part").is_some()) {
        return Err(bad("unclaimed", UNCLAIMED_ALONE));
    }
    let project = a.one("project").map(str::to_string);
    let version = whole(a, "project_version")?;
    if version.is_some() && project.is_none() {
        return Err(bad("project_version", "project_version is a version of a project: give project=NAME with it"));
    }
    let part = if takes_part { a.one("part").map(str::to_string) } else { None };
    if part.is_some() && project.is_none() {
        return Err(bad("part", "a part is of a project: give project=NAME with part=ID"));
    }
    if part.is_some() && a.one("workload").is_some() {
        return Err(bad("part", "ask workload or part, not both: a part names its own sources"));
    }
    Ok(Scope { project, version, part, unclaimed })
}

/// The scope of a route that does not answer what no project claims: `unclaimed=yes` refused, never ignored.
fn claimed(s: Scope) -> Result<Scope, AskError> {
    if s.unclaimed {
        return Err(bad("unclaimed", NOT_UNCLAIMED));
    }
    Ok(s)
}

/// A question of the project or of the whole store, and no part: what the map, the workload
/// charts and the clock take. A part asked is refused, never answered for the whole project.
fn project_only(a: &Asked) -> Result<Scope, AskError> {
    if a.one("part").is_some() {
        return Err(bad("part", "this route answers for a whole project, not for a part: ask it without part"));
    }
    scope(a, false)
}

/// What every logs and traces question is read by: its conditions, the words of a line's body,
/// and a workload whose sources alone are read.
#[derive(Clone, Debug)]
pub struct Filters {
    pub wheres: Vec<Cond>,
    pub ors: Vec<Cond>,
    pub text: Option<String>,
    pub workload: Option<WorkloadKey>,
}

fn filters(a: &Asked, table: &str) -> Result<Filters, AskError> {
    let wheres = conds(a, "where", table)?;
    let ors = conds(a, "or", table)?;
    let text = a.one("text").filter(|t| table == "app_logs" && !t.is_empty()).map(str::to_string);
    Ok(Filters { wheres, ors, text, workload: joined_workload(a)? })
}

/// A field of a table's rows, refused as the field's parameter.
fn field_of(key: &str, text: &str, table: &str) -> Result<Field, AskError> {
    crate::app_logs::field(text, table).map_err(|why| bad(key, why))
}

// ---- The app metrics' series: `/v1/app/series`. ----

/// At most this many steps in one series answer.
pub const MAX_STEPS: usize = 1_000;

#[derive(Clone, Debug)]
pub struct Series {
    pub name: String,
    pub from: u64,
    pub to: u64,
    pub step_s: f64,
    pub window_s: f64,
    pub k: Option<u64>,
    pub ask: Ask,
    pub agg: Agg,
    pub topk: Option<usize>,
    pub by: Vec<String>,
    pub wheres: Vec<Cond>,
    pub ors: Vec<Cond>,
    pub workload: Option<WorkloadKey>,
    pub scope: Scope,
}

impl Series {
    pub fn step_ns(&self) -> u64 {
        (self.step_s * 1e9) as u64
    }

    pub fn steps(&self) -> usize {
        ((self.to - self.from) / self.step_ns()) as usize + 1
    }
}

/// A key a metric stream has, and so one its series can be grouped by: a group made by any
/// other would hold every stream, and answer as one total.
fn metric_key(key: &str) -> bool {
    matches!(key, "__name__" | "service" | "otel_scope_name" | "part") || ["label.", "resource."].iter().any(|p| key.strip_prefix(p).is_some_and(|k| !k.is_empty()))
}

pub fn series(a: &Asked) -> Result<Series, AskError> {
    once_each(a, &["where", "or", "by"])?;
    let Some(name) = a.one("name") else { return Err(bad("name", "name the metric: name=NAME, or name=~REGEX")) };
    let secs = |key: &str| a.one(key).map(|v| v.parse::<f64>().ok().filter(|s| *s >= 1.0).ok_or_else(|| bad(key, format!("{key} takes seconds, at least 1, not {v}")))).transpose();
    let (from, to, step_s, window_s, k) = match (ns(a, "from")?, ns(a, "to")?, secs("step_s")?, secs("window_s")?, asked_k(a)?) {
        (Some(f), Some(t), Some(s), w, k) if t >= f => (f, t, s, w.unwrap_or(0.0), k),
        (_, _, None, ..) => return Err(bad("step_s", "give from and to, in nanoseconds since 1970, to not before from, and step_s")),
        _ => return Err(bad("from", "give from and to, in nanoseconds since 1970, to not before from, and step_s")),
    };
    let steps = ((to - from) / (step_s * 1e9) as u64) as usize + 1;
    if steps > MAX_STEPS {
        return Err(bad("step_s", format!("{steps} steps is more than {MAX_STEPS}: ask a longer step")));
    }
    let ask = match (a.one("fn").unwrap_or("rate"), a.one("q")) {
        ("quantile", Some(phi)) => match phi.parse::<f64>() {
            Ok(phi) => Ask::Quantile(phi),
            Err(_) => return Err(bad("q", format!("q is a quantile such as 0.95, not {phi}"))),
        },
        ("quantile", None) => return Err(bad("q", "a quantile needs q, such as q=0.95")),
        ("count_rate", _) => Ask::CountRate,
        ("bucket_rate", _) => Ask::BucketRate,
        (f, _) => match Func::parse(f) {
            Some(func) => Ask::Values(func),
            None => return Err(bad("fn", format!("fn is rate, increase, last, avg, min, max, quantile, count_rate or bucket_rate, not {f}"))),
        },
    };
    let Some(agg) = Agg::parse(a.one("agg").unwrap_or("sum")) else { return Err(bad("agg", "agg is sum, max, min, avg or none")) };
    let topk = a.one("topk").map(str::parse::<usize>).transpose().map_err(|_| bad("topk", "topk takes a whole number"))?;
    let wheres = conds(a, "where", "app_points")?;
    let ors = conds(a, "or", "app_points")?;
    let workload = joined_workload(a)?;
    if let Some(pattern) = name.strip_prefix('~') {
        // As every store reads it: the whole name, by the pattern syntax the memory store matches with.
        if let Err(e) = regex_lite::Regex::new(&format!("^(?:{pattern})$")) {
            return Err(bad("name", format!("name=~{pattern} is not a pattern this server reads: {e}")));
        }
    }
    let by: Vec<String> = a.all("by").into_iter().map(str::to_string).collect();
    if let Some(i) = by.iter().position(|b| !metric_key(b)) {
        return Err(AskError { field: Some("by".into()), index: Some(i), why: format!("a metric stream has no {}: by takes label.KEY, resource.KEY, __name__, service, otel_scope_name or part", by[i]) });
    }
    let scope = scope(a, true)?;
    if let Some(i) = by.iter().position(|b| b == "part").filter(|_| scope.project.is_none()) {
        return Err(AskError { field: Some("by".into()), index: Some(i), why: "by=part groups by the project's parts: give project=NAME with it".into() });
    }
    Ok(Series { name: name.to_string(), from, to, step_s, window_s, k, ask, agg, topk, by, wheres, ors, workload, scope })
}

// ---- The apps' logs and traces. ----

#[derive(Clone, Debug)]
pub struct Logs {
    pub from: u64,
    pub to: u64,
    pub limit: usize,
    pub order: Order,
    pub k: Option<u64>,
    pub cursor: Option<String>,
    pub filters: Filters,
    pub scope: Scope,
}

pub fn logs(a: &Asked) -> Result<Logs, AskError> {
    once_each(a, &["where", "or"])?;
    let (from, to) = window(a)?;
    let limit = limit(a, crate::app_logs::DEFAULT_LINES, crate::app_logs::MAX_LINES)?;
    let order = Order::parse(a.one("order").unwrap_or("newest")).map_err(|why| bad("order", why))?;
    let k = asked_k(a)?;
    Ok(Logs { from, to, limit, order, k, cursor: a.one("cursor").map(str::to_string), filters: filters(a, "app_logs")?, scope: scope(a, true)? })
}

#[derive(Clone, Debug)]
pub struct LogStats {
    pub from: u64,
    pub to: u64,
    pub step_ns: Option<u64>,
    pub by: Vec<(String, Field)>,
    pub aggs: Vec<LogAgg>,
    pub sort: Option<(usize, bool)>,
    pub limit: usize,
    pub k: Option<u64>,
    pub filters: Filters,
    pub scope: Scope,
}

pub fn log_stats(a: &Asked) -> Result<LogStats, AskError> {
    use crate::app_logs::{MAX_AGGS, MAX_BY, MAX_GROUPS, MAX_STEPS};
    once_each(a, &["where", "or", "by", "agg"])?;
    if let Some(i) = a.all("by").iter().position(|b| *b == "part") {
        return Err(AskError { field: Some("by".into()), index: Some(i), why: "by=part is answered by /v1/app/series alone: ask a part's lines with part=ID".into() });
    }
    let (from, to) = window(a)?;
    let step_ns = match a.one("step_s") {
        None => None,
        Some(v) => Some(v.parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 1.0).map(|s| (s * 1e9) as u64).ok_or_else(|| bad("step_s", format!("step_s takes seconds, at least 1, not {v}")))?),
    };
    if let Some(step) = step_ns {
        let steps = (to - from) / step + 1;
        if steps > MAX_STEPS as u64 {
            return Err(bad("step_s", format!("{steps} steps is more than {MAX_STEPS}: ask a longer step")));
        }
    }
    let by: Vec<(String, Field)> = a.all("by").into_iter().enumerate().map(|(i, b)| crate::app_logs::field(b, "app_logs").map(|f| (b.to_string(), f)).map_err(|why| AskError { field: Some("by".into()), index: Some(i), why })).collect::<Result<_, _>>()?;
    if by.len() > MAX_BY {
        return Err(bad("by", format!("by takes at most {MAX_BY} fields")));
    }
    let mut aggs: Vec<LogAgg> = a.all("agg").into_iter().enumerate().map(|(i, text)| LogAgg::parse(text).map_err(|why| AskError { field: Some("agg".into()), index: Some(i), why })).collect::<Result<_, _>>()?;
    if aggs.is_empty() {
        aggs.push(LogAgg { name: "count".into(), kind: AggKind::Count });
    }
    if aggs.len() > MAX_AGGS {
        return Err(bad("agg", format!("agg is given at most {MAX_AGGS} times")));
    }
    let names: Vec<&str> = by.iter().map(|(n, _)| n.as_str()).chain(aggs.iter().map(|a| a.name.as_str())).collect();
    if names.iter().collect::<BTreeSet<_>>().len() < names.len() {
        return Err(bad("agg", "a field is given to by, or an aggregate to agg, twice"));
    }
    // `sort=AGG`, `sort=AGG:asc` or `sort=AGG:desc`: ascending unless asked otherwise, as LogsQL sorts.
    let sort = match a.one("sort") {
        None => None,
        Some(text) => {
            let (name, desc) = match (text.strip_suffix(":desc"), text.strip_suffix(":asc")) {
                (Some(name), _) => (name, true),
                (_, Some(name)) => (name, false),
                _ => (text, false),
            };
            match aggs.iter().position(|a| a.name == name) {
                Some(i) => Some((i, desc)),
                None => return Err(bad("sort", format!("sort names one of the aggregates asked, {}, not {name:?}", aggs.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")))),
            }
        }
    };
    let limit = limit(a, MAX_GROUPS, MAX_GROUPS)?;
    let k = asked_k(a)?;
    Ok(LogStats { from, to, step_ns, by, aggs, sort, limit, k, filters: filters(a, "app_logs")?, scope: scope(a, true)? })
}

#[derive(Clone, Debug)]
pub struct LogValues {
    pub from: u64,
    pub to: u64,
    pub name: String,
    pub field: Field,
    pub limit: usize,
    pub k: Option<u64>,
    pub filters: Filters,
    pub scope: Scope,
}

pub fn log_values(a: &Asked) -> Result<LogValues, AskError> {
    once_each(a, &["where", "or"])?;
    let (from, to) = window(a)?;
    let Some(name) = a.one("field") else { return Err(bad("field", "name the field: field=attr.KEY, resource.KEY or one of the line's own")) };
    let field = field_of("field", name, "app_logs")?;
    let limit = limit(a, crate::app_logs::DEFAULT_LIST, crate::app_logs::MAX_VALUES)?;
    let k = asked_k(a)?;
    Ok(LogValues { from, to, name: name.to_string(), field, limit, k, filters: filters(a, "app_logs")?, scope: scope(a, true)? })
}

#[derive(Clone, Debug)]
pub struct Traces {
    pub from: u64,
    pub to: u64,
    pub order: TraceOrder,
    pub order_name: String,
    pub limit: usize,
    pub k: Option<u64>,
    pub filters: Filters,
    pub scope: Scope,
}

pub fn traces(a: &Asked) -> Result<Traces, AskError> {
    once_each(a, &["where", "or"])?;
    let (from, to) = window(a)?;
    let order_name = a.one("order").unwrap_or("newest");
    let order = TraceOrder::parse(order_name).map_err(|why| bad("order", why))?;
    let limit = limit(a, crate::app_logs::DEFAULT_LIST, crate::app_logs::MAX_TRACES)?;
    let k = asked_k(a)?;
    Ok(Traces { from, to, order, order_name: order_name.to_string(), limit, k, filters: filters(a, "app_spans")?, scope: scope(a, true)? })
}

#[derive(Clone, Debug)]
pub struct Trace {
    pub trace_id: String,
    /// Without one, every span still kept.
    pub window: Option<(u64, u64)>,
    pub k: Option<u64>,
    pub workload: Option<WorkloadKey>,
    pub scope: Scope,
}

pub fn trace(a: &Asked) -> Result<Trace, AskError> {
    once_each(a, &[])?;
    let trace_id = a.path.get("trace_id").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
    if trace_id.len() != 32 || !trace_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("trace_id", "a trace ID is 32 hexadecimal digits"));
    }
    let window = match (a.one("from"), a.one("to")) {
        (None, None) => None,
        _ => Some(window(a)?),
    };
    Ok(Trace { trace_id, window, k: asked_k(a)?, workload: joined_workload(a)?, scope: claimed(scope(a, true)?)? })
}

// ---- The app metrics' label values: `/v1/app/metrics/values`. ----

pub const DEFAULT_LABEL_VALUES: usize = 100;
pub const MAX_LABEL_VALUES: usize = 1_000;

#[derive(Clone, Debug)]
pub struct LabelValues {
    pub from: u64,
    pub to: u64,
    pub metric: String,
    pub label: String,
    pub limit: usize,
    pub k: Option<u64>,
    pub scope: Scope,
}

pub fn label_values(a: &Asked) -> Result<LabelValues, AskError> {
    once_each(a, &[])?;
    let (from, to) = window(a)?;
    let Some(metric) = a.one("metric").filter(|m| !m.is_empty()) else { return Err(bad("metric", "name the metric: metric=NAME")) };
    let Some(label) = a.one("label").filter(|l| !l.is_empty()) else { return Err(bad("label", "name the label: label=KEY, without label.")) };
    let limit = limit(a, DEFAULT_LABEL_VALUES, MAX_LABEL_VALUES)?;
    Ok(LabelValues { from, to, metric: metric.to_string(), label: label.to_string(), limit, k: asked_k(a)?, scope: scope(a, true)? })
}

// ---- The app metrics' catalogue: `/v1/app/metrics`. ----

#[derive(Clone, Debug)]
pub struct MetricNames {
    pub from: u64,
    pub to: u64,
    pub k: Option<u64>,
    pub workload: Option<WorkloadKey>,
    pub scope: Scope,
}

pub fn metric_names(a: &Asked) -> Result<MetricNames, AskError> {
    once_each(a, &[])?;
    let (Some(from), Some(to)) = (ns(a, "from")?, ns(a, "to")?) else { return Err(bad("from", "give from and to, in nanoseconds since 1970")) };
    Ok(MetricNames { from, to, k: asked_k(a)?, workload: joined_workload(a)?, scope: scope(a, true)? })
}

// ---- A following page's clock: `/v1/now`. ----

/// Always at the current K, the one it gives: a K asked is refused, never answered at another.
pub fn now(a: &Asked) -> Result<Scope, AskError> {
    once_each(a, &[])?;
    if a.one("k").is_some() {
        return Err(bad("k", "the clock is read at the current K: ask it without k, and ask every question after it at the K it gives"));
    }
    claimed(project_only(a)?)
}

// ---- Sources: `/v1/app/sources`. ----

#[derive(Clone, Debug)]
pub struct Sources {
    pub from: u64,
    pub to: u64,
    pub k: Option<u64>,
    /// Every source of the window, each with why it is in the project or out of it.
    pub all: bool,
    pub scope: Scope,
}

pub fn sources(a: &Asked) -> Result<Sources, AskError> {
    once_each(a, &[])?;
    let (Some(from), Some(to)) = (ns(a, "from")?, ns(a, "to")?) else { return Err(bad("from", "give from and to, in nanoseconds since 1970")) };
    let all = match a.one("all") {
        None | Some("no") => false,
        Some("yes") => true,
        Some(other) => return Err(bad("all", format!("all is yes or no, not {other}"))),
    };
    let scope = scope(a, true)?;
    if all && scope.project.is_none() {
        return Err(bad("all", "all=yes says why each source is in a project or out of it: give project=NAME with it"));
    }
    Ok(Sources { from, to, k: asked_k(a)?, all, scope })
}

// ---- The map and the agents' charts: `/v1/graph`, `/v1/metrics`, `/v1/metrics/host`. ----

/// The longest lookback answered: the longest the page offers. A longer one would read the
/// records of that much time before V, at every time a question builds the map at.
pub const MAX_LOOKBACK_S: u64 = 900;
/// The longest window a chart is of (30 days, matching default metrics retention).
pub const MAX_WINDOW_NS: u64 = 30 * 24 * 3_600 * 1_000_000_000;

/// When the map is asked at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    /// No time: the latest moment every host had looked.
    AllHadLooked,
    /// `at=newest`: the latest moment every live host had looked and its samples had arrived.
    Newest,
    Time(u64),
}

fn producer_list(text: &str) -> Option<Vec<Id128>> {
    text.split(',').map(|p| if p.len() == 32 { u128::from_str_radix(p, 16).ok().map(Id128) } else { None }).collect()
}

/// The lookback asked for, and the cluster: a name and the producers that are its nodes.
fn map_rules(a: &Asked) -> Result<(Option<u64>, Option<(String, Vec<Id128>)>), AskError> {
    let lookback_s = whole(a, "lookback_s")?;
    if let Some(s) = lookback_s.filter(|s| *s > MAX_LOOKBACK_S) {
        return Err(bad("lookback_s", format!("lookback_s is at most {MAX_LOOKBACK_S} seconds, not {s}")));
    }
    let cluster = match (a.one("cluster"), a.one("producers").map(producer_list)) {
        (None, None) => None,
        (Some(cluster), Some(Some(producers))) => Some((cluster.to_string(), producers.into_iter().collect::<BTreeSet<_>>().into_iter().collect())),
        (Some(_), None) => return Err(bad("producers", "a cluster is the producers named with it: give producers=ID,ID")),
        (None, Some(_)) => return Err(bad("cluster", "producers are given with the cluster they are the nodes of")),
        (_, Some(None)) => return Err(bad("producers", "producers takes identifiers of 32 hexadecimal digits, joined by commas")),
    };
    Ok((lookback_s, cluster))
}

/// A chart's window: from and to, in nanoseconds since 1970, at most 30 days long.
fn chart_window(a: &Asked) -> Result<(u64, u64), AskError> {
    let (Some(from), Some(to)) = (whole(a, "from")?, whole(a, "to")?) else {
        return Err(bad("from", "a chart is of a window: give from and to, in nanoseconds since 1970"));
    };
    if to <= from || to - from > MAX_WINDOW_NS {
        return Err(bad("to", "a window ends after it begins and is at most 30 days long"));
    }
    Ok((from, to))
}

#[derive(Clone, Debug)]
pub struct MapAsk {
    pub at: At,
    pub k: Option<u64>,
    pub lookback_s: Option<u64>,
    pub cluster: Option<(String, Vec<Id128>)>,
    pub scope: Scope,
}

pub fn map(a: &Asked) -> Result<MapAsk, AskError> {
    once_each(a, &[])?;
    let k = asked_k(a)?;
    let (lookback_s, cluster) = map_rules(a)?;
    let at = match a.one("at") {
        None => At::AllHadLooked,
        Some("newest") => At::Newest,
        Some(_) => At::Time(whole(a, "at")?.unwrap_or_default()),
    };
    let scope = project_only(a)?;
    if scope.project.is_some() && cluster.is_some() {
        return Err(bad("cluster", "the project names its clusters: ask it without cluster and producers"));
    }
    Ok(MapAsk { at, k, lookback_s, cluster, scope })
}

/// A `yes`/`no` flag, defaulting to `default` when omitted.
fn yes_no(a: &Asked, key: &str, default: bool) -> Result<bool, AskError> {
    match a.one(key) {
        None => Ok(default),
        Some("yes") => Ok(true),
        Some("no") => Ok(false),
        Some(v) => Err(bad(key, format!("{key} is yes or no, not {v}"))),
    }
}

#[derive(Clone, Debug)]
pub struct WorkloadMetrics {
    pub key: WorkloadKey,
    pub from: u64,
    pub to: u64,
    /// When the members are chosen, in the window: its end when not given.
    pub members_at: u64,
    pub k: Option<u64>,
    pub lookback_s: Option<u64>,
    pub cluster: Option<(String, Vec<Id128>)>,
    pub scope: Scope,
    /// Whether to include each host's own series in `hosts`.
    pub hosts: bool,
    /// Whether to include per-device (disk/interface/mount) series inside `hosts`.
    pub devices: bool,
}

pub fn workload_metrics(a: &Asked) -> Result<WorkloadMetrics, AskError> {
    once_each(a, &[])?;
    let k = asked_k(a)?;
    let (lookback_s, cluster) = map_rules(a)?;
    let named = ["authority", "kind", "namespace", "name"].map(|key| (key, a.one(key)));
    if let Some((missing, _)) = named.iter().find(|(_, v)| v.is_none()) {
        return Err(bad(missing, "a workload is named by all four of authority, kind, namespace and name"));
    }
    let [authority, kind, namespace, name] = named.map(|(_, v)| v.unwrap_or_default().to_string());
    let Ok(kind) = serde_json::from_value(serde_json::Value::String(kind)) else { return Err(bad("kind", "kind is one of K8s, Compose, Container, Unit, Process, Unidentified")) };
    let key = WorkloadKey { authority, kind, namespace, name };
    let (from, to) = chart_window(a)?;
    let members_at = match whole(a, "members_at")? {
        None => to,
        Some(at) if (from..=to).contains(&at) => at,
        Some(at) => return Err(bad("members_at", format!("members_at is a time in the window, from {from} to {to}, not {at}"))),
    };
    let scope = project_only(a)?;
    if scope.project.is_some() && cluster.is_some() {
        return Err(bad("cluster", "the project names its clusters: ask it without cluster and producers"));
    }
    let hosts = yes_no(a, "hosts", true)?;
    let devices = yes_no(a, "devices", true)?;
    Ok(WorkloadMetrics { key, from, to, members_at, k, lookback_s, cluster, scope, hosts, devices })
}

/// What a route of hosts and their sockets refuses `unclaimed=yes` with: what no project claims
/// would be every host, so the question is the one of everything.
pub const HOSTS_UNCLAIMED: &str = "no project claims a host or a socket, so what no project claims holds every one: ask this without unclaimed, for everything";

/// The scope of one of Explore's routes of the map, its hosts and its sockets: a project
/// or everything, never a part, and `unclaimed=yes` refused with the route's own words.
pub fn explore(a: &Asked, unclaimed: &str) -> Result<Scope, AskError> {
    let s = project_only(a)?;
    if s.unclaimed {
        return Err(bad("unclaimed", unclaimed));
    }
    Ok(s)
}

/// The same, of a route that answers what no project claims too: `/v1/workload`, which asks a
/// workload again on the map that listed it. `unclaimed=yes` is taken alone, as everywhere.
pub fn explore_or_unclaimed(a: &Asked) -> Result<Scope, AskError> {
    project_only(a)
}

#[derive(Clone, Debug)]
pub struct HostMetrics {
    pub producer: Id128,
    pub from: u64,
    pub to: u64,
    pub k: Option<u64>,
    /// Of a project: the host is one of its hosts at the version read.
    pub scope: Scope,
    /// Whether to include per-device (disk/interface/mount) series.
    pub devices: bool,
}

pub fn host_metrics(a: &Asked) -> Result<HostMetrics, AskError> {
    once_each(a, &[])?;
    let scope = explore(a, HOSTS_UNCLAIMED)?;
    let Some(producer) = a.one("producers").and_then(producer_list).and_then(|p| p.first().copied()) else {
        return Err(bad("producers", "give the host as producers=ID"));
    };
    let (from, to) = chart_window(a)?;
    let devices = yes_no(a, "devices", true)?;
    Ok(HostMetrics { producer, from, to, k: asked_k(a)?, scope, devices })
}

/// Reads a question of one query kind by the readers of `version`, as its route reads it. The
/// dashboard check calls this; each route's handler calls its own reader.
pub fn read(version: &str, kind: &str, asked: &Asked) -> Result<(), AskError> {
    if version != "1" {
        return Err(whole_question(format!("this server has no readers of version {version}: it has 1")));
    }
    match kind {
        "app-series" => series(asked).map(drop),
        "app-logs" => logs(asked).map(drop),
        "log-stats" => log_stats(asked).map(drop),
        "log-values" => log_values(asked).map(drop),
        "label-values" => label_values(asked).map(drop),
        "traces" => traces(asked).map(drop),
        "trace" => trace(asked).map(drop),
        "workload-metrics" => workload_metrics(asked).map(drop),
        "host-metrics" => host_metrics(asked).map(drop),
        "map" => map(asked).map(drop),
        "sources" => sources(asked).map(drop),
        other => Err(bad("kind", format!("no query kind {other}"))),
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    fn asked(query: &str) -> Asked {
        Asked::of(Some(query))
    }

    const WINDOW: &str = "from=0&to=60000000000";

    #[test]
    fn unclaimed_is_read_by_the_routes_that_answer_it() {
        assert!(logs(&asked(&format!("{WINDOW}&unclaimed=yes"))).unwrap().scope.unclaimed);
        assert!(!logs(&asked(&format!("{WINDOW}&unclaimed=no"))).unwrap().scope.unclaimed);
        assert!(!logs(&asked(WINDOW)).unwrap().scope.unclaimed);
        assert!(log_stats(&asked(&format!("{WINDOW}&agg=count&unclaimed=yes"))).unwrap().scope.unclaimed);
        assert!(traces(&asked(&format!("{WINDOW}&unclaimed=yes"))).unwrap().scope.unclaimed);
        assert!(sources(&asked(&format!("{WINDOW}&unclaimed=yes"))).unwrap().scope.unclaimed);
        assert!(map(&asked("unclaimed=yes")).unwrap().scope.unclaimed);
        assert_eq!(logs(&asked(&format!("{WINDOW}&unclaimed=maybe"))).unwrap_err().why, "unclaimed is yes or no, not maybe");
    }

    #[test]
    fn unclaimed_with_a_project_or_a_part_is_refused_in_words() {
        for q in [format!("{WINDOW}&unclaimed=yes&project=orchard"), format!("{WINDOW}&unclaimed=yes&part=backend"), format!("{WINDOW}&unclaimed=yes&project=orchard&part=backend")] {
            let e = logs(&asked(&q)).unwrap_err();
            assert_eq!((e.field.as_deref(), e.why.as_str()), (Some("unclaimed"), UNCLAIMED_ALONE), "{q}");
        }
        assert_eq!(map(&asked("unclaimed=yes&project=orchard")).unwrap_err().why, UNCLAIMED_ALONE);
    }

    #[test]
    fn a_route_that_does_not_answer_unclaimed_refuses_it() {
        let refused = |r: Result<(), AskError>, what: &str| assert_eq!(r.unwrap_err().why, NOT_UNCLAIMED, "{what}");
        let mut by_id = asked("unclaimed=yes");
        by_id.path.insert("trace_id".into(), "0b".repeat(16));
        refused(trace(&by_id).map(drop), "trace");
        refused(now(&asked("unclaimed=yes")).map(drop), "now");
    }

    #[test]
    fn a_workload_no_project_claims_has_its_series_metrics_and_charts_asked_again_by_its_key() {
        assert!(series(&asked(&format!("{WINDOW}&name=x&fn=rate&step_s=60&unclaimed=yes"))).unwrap().scope.unclaimed, "series");
        assert!(metric_names(&asked(&format!("{WINDOW}&unclaimed=yes"))).unwrap().scope.unclaimed, "metric names");
        assert!(label_values(&asked(&format!("{WINDOW}&metric=x&label=y&unclaimed=yes"))).unwrap().scope.unclaimed, "label values");
        assert_eq!(label_values(&asked(&format!("{WINDOW}&metric=x&label=y&unclaimed=yes&project=p"))).unwrap_err().why, UNCLAIMED_ALONE);
        assert!(workload_metrics(&asked(&format!("{WINDOW}&authority=a&kind=Unit&namespace=-&name=n&unclaimed=yes"))).unwrap().scope.unclaimed, "workload metrics");
        let e = workload_metrics(&asked(&format!("{WINDOW}&authority=a&kind=Unit&namespace=-&name=n&unclaimed=yes&project=p"))).unwrap_err();
        assert_eq!(e.why, UNCLAIMED_ALONE);
    }

    #[test]
    fn no_dashboard_can_ask_unclaimed() {
        let text = include_str!("../../../schema/examples/every-type.dashboard.json");
        let mut doc: serde_json::Value = serde_json::from_str(text).unwrap();
        let query = doc["panels"].as_array_mut().unwrap().iter_mut().find_map(|p| p["queries"].as_array_mut().and_then(|q| q.first_mut())).unwrap();
        query["unclaimed"] = serde_json::json!("yes");
        let schemas = crate::schema::Schemas::embedded();
        let problems = schemas.check_dashboard(&doc.to_string(), None).expect_err("a query that names unclaimed is not taken");
        assert!(problems.iter().any(|p| p.at.starts_with("/panels/0/queries/0") && p.why.contains("'unclaimed' was unexpected")), "{problems:?}");
    }
}

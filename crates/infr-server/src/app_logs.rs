//! Logs and traces questions: pages of lines, aggregates by group, a field's values, and traces
//! ranked whole.
//!
//! Both stores answer the same questions. ClickHouse answers in SQL, built here, and computes
//! every aggregate itself; the store in memory answers with the functions here, over the rows it
//! holds. A line is known by its K and its place in its request, so a cursor names the last line
//! of a page exactly, even among lines identical to the nanosecond.
//!
//! A field is read as a number as ClickHouse's `toFloat64OrNull` reads it, and only when finite.
//! A line whose field is not a number is left out of an average or a quantile and counted as left
//! out, never read as 0; ordered by that field, it comes after every line that has a number. A
//! quantile is VictoriaLogs' own, a value of the field, never one between two.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app_query::{Cond, Field, own_fields, sql_of};

/// At most this many lines a page, and by default this many.
pub const MAX_LINES: usize = 1_000;
pub const DEFAULT_LINES: usize = 100;
/// At most this many groups, fields to group by, and aggregates in one stats question.
pub const MAX_GROUPS: usize = 500;
pub const MAX_BY: usize = 4;
pub const MAX_AGGS: usize = 8;
/// At most this many buckets, and values over all buckets of all groups.
pub const MAX_STEPS: usize = 1_000;
pub const MAX_CELLS: usize = 200_000;
/// At most this many values of a field, or traces, in one answer, and by default this many.
pub const MAX_VALUES: usize = 1_000;
pub const MAX_TRACES: usize = 1_000;
pub const DEFAULT_LIST: usize = 100;
/// At most this many spans in the answer for one trace.
pub const MAX_TRACE_SPANS: usize = 10_000;
/// A trace picked in a window is read this far either side of it: its root may have begun
/// before the window, and its children may end after it.
pub const TRACE_MARGIN_NS: u64 = 15 * 60 * 1_000_000_000;

/// At most twelve app questions run at once; the rest wait their turn.
pub static QUESTIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);

/// ClickHouse's own limits on one question. Past one it stops, and the question is refused.
/// Of memory it may take 256 MiB, so that the four at once leave room for the rest. Past 64
/// MiB a sort or a group goes on disk, by this threshold and not by how much memory the server
/// has free.
pub const LIMITS: &str = "max_execution_time = 25, max_rows_to_read = 100000000, max_bytes_to_read = 10000000000, max_memory_usage = 268435456, max_bytes_before_external_sort = 67108864, max_bytes_ratio_before_external_sort = 0, max_bytes_before_external_group_by = 67108864, max_bytes_ratio_before_external_group_by = 0";

/// What a ClickHouse error says a question went past of its own limits: rows, bytes, time or
/// memory. Memory is the question's own part only: when the whole server's is taken, the
/// question was not too large, and may be answered when it is asked again.
pub fn limit_passed(why: &str) -> Option<&'static str> {
    let limits = [("TOO_MANY_ROWS", "rows"), ("TOO_MANY_BYTES", "bytes"), ("TOO_MANY_ROWS_OR_BYTES", "rows or bytes"), ("TIMEOUT_EXCEEDED", "time")];
    let own_memory = why.contains("(MEMORY_LIMIT_EXCEEDED)") && (why.contains("Query memory limit exceeded") || why.contains("Memory limit (for query) exceeded"));
    limits.iter().find(|(code, _)| why.contains(&format!("({code})"))).map(|(_, what)| *what).or(own_memory.then_some("memory"))
}

/// The question a ClickHouse error says went past one of `LIMITS`, said as a refusal.
pub fn over_limit(why: &str) -> Option<String> {
    limit_passed(why).map(|what| format!("the question needs more {what} than one app question may take: ask a shorter window, or narrow it"))
}

/// A 64-bit ID as text: a page's JavaScript cannot hold it as a number.
fn as_text<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&v.to_string())
}

/// A field's text as a number, when it is a finite one.
pub fn number(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// The same in SQL: a `Nullable(Float64)`, null where the text is not a finite number.
pub fn number_sql(expr: &str) -> String {
    format!("if(isFinite(ifNull(toFloat64OrNull({expr}), nan)), toFloat64OrNull({expr}), NULL)")
}

fn label(k: &str) -> String {
    format!("label.{k} is a metric point's attribute: a log line's or a span's is attr.{k}")
}

/// A field of a table's rows, named as a condition names it: `attr.k`, `resource.k` or one of
/// the row's own fields.
pub fn field(key: &str, table: &str) -> Result<Field, String> {
    // A condition's parser reads the field: `KEY?` is the field and nothing else, when KEY holds no operator.
    let c = Cond::parse(&format!("{key}?"), table)?;
    match c.field {
        _ if c.op != crate::app_query::Op::Present => Err(format!("{key:?} is a condition, not a field")),
        Field::Label(k) => Err(label(&k)),
        f => Ok(f),
    }
}

/// Conditions on a table's rows, as `where` or `or` give them.
pub fn conds(texts: &[&str], table: &str) -> Result<Vec<Cond>, String> {
    texts
        .iter()
        .map(|t| {
            let c = Cond::parse(t, table)?;
            match &c.field {
                Field::Label(k) => Err(label(k)),
                _ => Ok(c),
            }
        })
        .collect()
}

/// A field as a SQL expression of text, its key a parameter `{name}`.
pub fn field_sql(field: &Field, table: &str, name: &str, params: &mut Vec<(String, String)>) -> String {
    if let Field::Attr(k) = field && table == "app_logs"
        && let Some((_, column)) = crate::store_app::LOG_FIELDS.iter().find(|(key, _)| key == k)
    {
        return column.to_string();
    }
    let mut map = |column: &str, k: &str| {
        params.push((name.to_string(), k.to_string()));
        format!("{column}[{{{name}:String}}]")
    };
    match field {
        Field::Attr(k) => map("attrs", k),
        Field::Resource(k) => map("resource", k),
        Field::Label(k) => map("labels", k),
        Field::Own(f) => own_fields(table).iter().find(|(n, _)| n == f).map_or_else(|| "''".to_string(), |(_, c)| c.to_string()),
    }
}

/// Which rows a question reads: conditions, a substring of the body for logs, the sources of a
/// workload, a window, and up to K.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub wheres: Vec<Cond>,
    pub ors: Vec<Cond>,
    pub text: Option<String>,
    /// Only these sources, when a workload's are asked.
    pub sources: Option<Vec<crate::store::SourceKey>>,
    pub from_ns: u64,
    pub to_ns: u64,
    pub k: u64,
}

fn sources_sql(sources: &Option<Vec<crate::store::SourceKey>>) -> String {
    crate::store::sources_sql(sources.as_deref())
}

/// A filter's conditions and text as SQL.
fn conditions_sql(f: &Filter, table: &str, params: &mut Vec<(String, String)>) -> String {
    let mut out = sql_of(table, &f.wheres, &f.ors, false, params);
    if let Some(t) = &f.text {
        params.push(("text".into(), t.clone()));
        out.push_str(" AND position(body, {text:String}) > 0");
    }
    out
}

/// The rows a question reads: the tenant's, up to K, none void, in the window, matching `rest`,
/// and each request once, at the first K it was stored at. A request stored again under a later
/// K has the same rows, so the later copy is left out whole.
fn first_copies(table: &str, rows: &str) -> String {
    format!("{rows} AND (producer, epoch, seq, k) NOT IN (SELECT producer, epoch, seq, later FROM (SELECT producer, epoch, seq, groupUniqArray(k) AS ks, min(k) AS first_k FROM {table} WHERE {rows} GROUP BY producer, epoch, seq HAVING length(ks) > 1) ARRAY JOIN ks AS later WHERE later != first_k)")
}

fn scoped_rows(time: &str, void: &str, k: u64, from: u64, to: u64, rest: &str) -> String {
    format!("tenant = {{tenant:String}}{void} AND k <= {k} AND {time} BETWEEN {from} AND {to}{rest}")
}

pub fn scope_sql(table: &str, time: &str, void: &str, k: u64, from: u64, to: u64, rest: &str) -> String {
    first_copies(table, &scoped_rows(time, void, k, from, to, rest))
}

/// The log lines a filter reads from `from` on, as SQL.
pub fn logs_where(f: &Filter, void: &str, from: u64, params: &mut Vec<(String, String)>) -> String {
    selected_logs_where(f, void, from, false, &sources_sql(&f.sources), params)
}

pub(crate) fn selected_logs_where(f: &Filter, void: &str, from: u64, unique: bool, sources: &str, params: &mut Vec<(String, String)>) -> String {
    let rows = scoped_rows("event_ns", void, f.k, from, f.to_ns, sources);
    let scope = if unique { rows } else { first_copies("app_logs", &rows) };
    format!("{scope}{}", conditions_sql(f, "app_logs", params))
}

// ---- Lines. ----

/// A log line as an answer gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    /// Its own time, else when it was observed, else when it was received.
    #[serde(alias = "event_ns")]
    pub time_ns: u64,
    pub observed_ns: u64,
    #[serde(alias = "severity_text")]
    pub severity: String,
    pub severity_number: i32,
    pub event_name: String,
    pub body: String,
    pub attrs: BTreeMap<String, String>,
    pub resource: BTreeMap<String, String>,
    pub service: String,
    #[serde(serialize_with = "as_text")]
    pub source_id: u64,
    pub trace_id: String,
    pub span_id: String,
    pub k: u64,
    pub ordinal: u32,
    /// The sort field's text, when it is a number: what the next page starts after.
    #[serde(default, skip_serializing, alias = "sort_text")]
    pub sort: Option<String>,
    /// Its sender, which a project's sources are read by. Not said in an answer.
    #[serde(skip)]
    pub sender: Option<infr_model::v2::Id128>,
}

impl LogLine {
    /// A stored row as a line, with its K, its place in its request, and when the request came.
    pub fn of(row: &crate::otlp::LogRow, k: u64, ordinal: u32, received_ns: u64) -> LogLine {
        let time_ns = if row.time_ns > 0 {
            row.time_ns
        } else if row.observed_ns > 0 {
            row.observed_ns
        } else {
            received_ns
        };
        LogLine {
            time_ns,
            observed_ns: row.observed_ns,
            severity: row.severity_text.clone(),
            severity_number: row.severity_number,
            event_name: row.event_name.clone(),
            body: row.body.clone(),
            attrs: row.attrs.clone(),
            resource: row.origin.resource.clone(),
            service: row.origin.service.clone(),
            source_id: row.origin.source_id,
            trace_id: row.trace_id.clone(),
            span_id: row.span_id.clone(),
            k,
            ordinal,
            sort: None,
            sender: None,
        }
    }

    fn own(&self, f: &str) -> String {
        match f {
            "service" => self.service.clone(),
            "severity" => self.severity.clone(),
            "event_name" => self.event_name.clone(),
            "body" => self.body.clone(),
            "trace_id" => self.trace_id.clone(),
            "span_id" => self.span_id.clone(),
            _ => String::new(),
        }
    }

    /// A field's text: empty where the line has none.
    pub fn get(&self, field: &Field) -> String {
        match field {
            Field::Attr(k) => self.attrs.get(k).cloned().unwrap_or_default(),
            Field::Resource(k) => self.resource.get(k).cloned().unwrap_or_default(),
            Field::Own(f) => self.own(f),
            Field::Label(_) => String::new(),
        }
    }

    /// Whether the line is one the filter asks for, its window apart.
    fn holds(&self, f: &Filter) -> bool {
        holds(f, self.sender, self.source_id, &|name| self.own(name), &self.attrs, &self.resource) && f.text.as_ref().is_none_or(|t| self.body.contains(t.as_str()))
    }
}

fn holds(f: &Filter, sender: Option<infr_model::v2::Id128>, source_id: u64, own: &dyn Fn(&str) -> String, attrs: &BTreeMap<String, String>, resource: &BTreeMap<String, String>) -> bool {
    let none = BTreeMap::new();
    crate::store::among(f.sources.as_deref(), sender, source_id) && f.wheres.iter().all(|c| c.holds(own, &none, attrs, resource, false)) && (f.ors.is_empty() || f.ors.iter().any(|c| c.holds(own, &none, attrs, resource, false)))
}

/// How a page of lines is ordered.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Newest,
    /// By a field read as a number, before the limit. Lines where it is not one come after the rest.
    Field { field: Field, desc: bool },
}

impl Order {
    pub fn parse(text: &str) -> Result<Order, String> {
        if text == "newest" {
            return Ok(Order::Newest);
        }
        let bad = || format!("order is newest, or FIELD:desc or FIELD:asc such as attr.duration_ms:desc, not {text:?}");
        let (key, dir) = text.rsplit_once(':').ok_or_else(bad)?;
        let desc = match dir {
            "desc" => true,
            "asc" => false,
            _ => return Err(bad()),
        };
        Ok(Order::Field { field: field(key, "app_logs")?, desc })
    }
}

/// Where a page ended: the last line's sort value, then its time, K and place, which break ties.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct After {
    /// The sort field's text, when it was a number. None when ordered by time, or among the lines with no number.
    pub value: Option<String>,
    pub time_ns: u64,
    pub k: u64,
    pub ordinal: u32,
}

impl After {
    pub fn of(line: &LogLine) -> After {
        After { value: line.sort.clone(), time_ns: line.time_ns, k: line.k, ordinal: line.ordinal }
    }
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    q: String,
    k: u64,
    /// The version of the project the first page was read at, when it was asked of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v: Option<u64>,
    /// Of what no project claims: the digests of the projects' versions and of the senders the
    /// first page was made at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    m: Option<(String, String)>,
    after: After,
}

/// What a first page was made at: the project's version, when it was asked of one, or the moment
/// of what no project claims, by its two digests.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MadeAt {
    pub version: Option<u64>,
    pub moment: Option<(String, String)>,
}

/// A page's cursor: the question it is of, by a digest, its K, what its first page was made at,
/// and where the page ended. Opaque to whoever holds it. The question is given without its cursor
/// and its project's version: a later page is read at the version the cursor carries.
pub fn cursor_text(question: &str, k: u64, made: &MadeAt, after: &After) -> String {
    let c = Cursor { q: format!("{:016x}", xxhash_rust::xxh3::xxh3_64(question.as_bytes())), k, v: made.version, m: made.moment.clone(), after: after.clone() };
    crate::otlp::hex(serde_json::to_string(&c).unwrap_or_default().as_bytes())
}

/// The K, what the first page was made at and the place a cursor names, if it is one this server
/// gave for this question.
pub fn cursor_read(text: &str, question: &str) -> Result<(u64, MadeAt, After), String> {
    let bytes: Option<Vec<u8>> = (text.len() % 2 == 0).then(|| (0..text.len()).step_by(2).map(|i| text.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect()).flatten();
    let c: Cursor = bytes.and_then(|b| serde_json::from_slice(&b).ok()).ok_or("the cursor is not one this server gave")?;
    if c.q != format!("{:016x}", xxhash_rust::xxh3::xxh3_64(question.as_bytes())) {
        return Err("the cursor is of another question: ask again without it".into());
    }
    if c.after.value.as_deref().is_some_and(|v| number(v).is_none()) {
        return Err("the cursor is not one this server gave".into());
    }
    Ok((c.k, MadeAt { version: c.v, moment: c.m }, c.after))
}

/// A page of lines to read: after the cursor's line, in the order asked, at most `limit`.
#[derive(Clone, Debug)]
pub struct LogsRead {
    pub filter: Filter,
    pub order: Order,
    pub limit: usize,
    pub after: Option<After>,
}

type Place = (Option<f64>, u64, u64, u32);

/// How two lines are ordered: by the sort value, then newest first, then by K and place.
fn compare(order: &Order, a: Place, b: Place) -> Ordering {
    let newest = (b.1, b.2, b.3).cmp(&(a.1, a.2, a.3));
    match order {
        Order::Newest => newest,
        Order::Field { desc, .. } => match (a.0, b.0) {
            (Some(x), Some(y)) => {
                let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
                (if *desc { o.reverse() } else { o }).then(newest)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => newest,
        },
    }
}

/// A page from a window's lines, in memory: the limit and one more, so the reader knows there are more.
pub fn page(lines: Vec<LogLine>, q: &LogsRead) -> Vec<LogLine> {
    let mut lines: Vec<LogLine> = lines
        .into_iter()
        .filter(|l| l.holds(&q.filter))
        .map(|mut l| {
            if let Order::Field { field, .. } = &q.order {
                l.sort = Some(l.get(field)).filter(|t| number(t).is_some());
            }
            l
        })
        .collect();
    let place = |l: &LogLine| (l.sort.as_deref().and_then(number), l.time_ns, l.k, l.ordinal);
    if let Some(a) = &q.after {
        let at = (a.value.as_deref().and_then(number), a.time_ns, a.k, a.ordinal);
        lines.retain(|l| compare(&q.order, place(l), at) == Ordering::Greater);
    }
    lines.sort_by(|a, b| compare(&q.order, place(a), place(b)));
    lines.truncate(q.limit + 1);
    lines
}

/// The same in SQL, over the rows `scope` names.
pub fn logs_sql(q: &LogsRead, scope: &str, params: &mut Vec<(String, String)>) -> String {
    let columns = "event_ns, observed_ns, severity_text, severity_number, event_name, body, attrs, resource, service, source_id, trace_id, span_id, k, ordinal";
    let newest = "event_ns DESC, k DESC, ordinal DESC";
    let (sort, order) = match &q.order {
        Order::Newest => (String::new(), newest.to_string()),
        Order::Field { field, desc } => {
            let text = field_sql(field, "app_logs", "sf", params);
            (format!(", {} AS sort_n, if(isNull(sort_n), NULL, {text}) AS sort_text", number_sql(&text)), format!("sort_n {} NULLS LAST, {newest}", if *desc { "DESC" } else { "ASC" }))
        }
    };
    let after = match &q.after {
        None => String::new(),
        Some(a) => {
            let place = format!("(event_ns, k, ordinal) < ({}, {}, {})", a.time_ns, a.k, a.ordinal);
            match (&q.order, &a.value) {
                (Order::Newest, _) => format!(" AND event_ns <= {} AND {place}", a.time_ns),
                (Order::Field { desc, .. }, Some(v)) => {
                    // The cursor's value is the line's own text, read as the line's was.
                    params.push(("av".into(), v.clone()));
                    let beyond = if *desc { "<" } else { ">" };
                    format!(" AND (sort_n {beyond} toFloat64OrNull({{av:String}}) OR (sort_n = toFloat64OrNull({{av:String}}) AND {place}) OR isNull(sort_n))")
                }
                (Order::Field { .. }, None) => format!(" AND isNull(sort_n) AND {place}"),
            }
        }
    };
    format!("SELECT {columns}{sort} FROM app_logs WHERE {scope}{after} ORDER BY {order} LIMIT {} SETTINGS {LIMITS} FORMAT JSONEachRow", q.limit + 1)
}

// ---- Aggregates. ----

#[derive(Clone, Debug, PartialEq)]
pub enum AggKind {
    /// Every line that matched.
    Count,
    Avg(Field),
    Quantile(Field, f64),
    /// The field's distinct text values, not counting empty.
    CountDistinct(Field),
}

/// An aggregate, by the name it was asked by.
#[derive(Clone, Debug, PartialEq)]
pub struct Agg {
    pub name: String,
    pub kind: AggKind,
}

impl Agg {
    pub fn parse(text: &str) -> Result<Agg, String> {
        let kind = match text.split_once(':') {
            None if text == "count" => AggKind::Count,
            Some(("avg", f)) => AggKind::Avg(field(f, "app_logs")?),
            Some(("count_distinct", f)) => AggKind::CountDistinct(field(f, "app_logs")?),
            Some(("quantile", rest)) => {
                let (f, q) = rest.rsplit_once(':').ok_or_else(|| format!("{text:?}: a quantile is quantile:FIELD:Q, such as quantile:attr.duration_ms:0.95"))?;
                let q = q.parse::<f64>().ok().filter(|q| (0.0..=1.0).contains(q)).ok_or_else(|| format!("{text:?}: Q is a number from 0 to 1"))?;
                AggKind::Quantile(field(f, "app_logs")?, q)
            }
            _ => return Err(format!("agg is count, avg:FIELD, quantile:FIELD:Q or count_distinct:FIELD, not {text:?}")),
        };
        Ok(Agg { name: text.to_string(), kind })
    }
}

/// Lines to aggregate by group: by up to four fields, sorted by an aggregate and cut to a limit
/// as LogsQL's `stats by (…) … | sort by (…) | limit N` gives them, and with a step, each kept
/// group's buckets.
#[derive(Clone, Debug)]
pub struct StatsRead {
    pub filter: Filter,
    /// Each field by the name it was asked by.
    pub by: Vec<(String, Field)>,
    pub aggs: Vec<Agg>,
    /// The aggregate the groups are sorted by, and whether descending.
    pub sort: Option<(usize, bool)>,
    pub limit: usize,
    pub step_ns: Option<u64>,
}

impl StatsRead {
    /// Where each bucket begins: one for the whole window without a step.
    pub fn steps(&self) -> Vec<u64> {
        let from = self.filter.from_ns;
        match self.step_ns {
            None => vec![from],
            Some(s) => (0..=(self.filter.to_ns.saturating_sub(from)) / s).map(|i| from + i * s).collect(),
        }
    }

    /// Refused when the answer would hold too many values.
    pub fn check_cells(&self, groups: usize) -> Result<(), String> {
        let steps = self.steps().len();
        if groups * steps * self.aggs.len() > MAX_CELLS {
            return Err(format!("{groups} groups of {steps} steps and {} aggregates is more than {MAX_CELLS} values: ask fewer groups, or a longer step", self.aggs.len()));
        }
        Ok(())
    }
}

/// Aggregates over some lines, each by its name; for `avg` and `quantile`, the lines left out
/// because the field was not a number.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cell {
    pub values: BTreeMap<String, Value>,
    pub left_out: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub by: BTreeMap<String, String>,
    /// Over the whole window.
    #[serde(flatten)]
    pub whole: Cell,
    /// One for each step, null where the group has no line, as LogsQL gives no row.
    pub buckets: Vec<Option<Cell>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stats {
    pub groups: Vec<Group>,
    /// More groups matched than the limit kept.
    pub truncated: bool,
}

/// The quantile as VictoriaLogs 1.53 gives it (`histogram.quantile` in its
/// `lib/logstorage/stats_quantile.go`): of the values sorted, the one at `floor(q * n)`, or the
/// largest when that is `n`. Never a value between two: for 10 and 40, p95 is 40. Victoria
/// samples past 10,000 values; this does not.
fn quantile(nums: &mut [f64], q: f64) -> Option<f64> {
    if nums.is_empty() {
        return None;
    }
    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    Some(nums[((q * nums.len() as f64).floor() as usize).min(nums.len() - 1)])
}

/// The same in SQL, over a column of numbers that may be null: the nulls are not values.
fn quantile_sql(column: &str, q: f64) -> String {
    let n = format!("count({column})");
    format!("if({n} = 0, NULL, arraySort(groupArray({column}))[least(toUInt64(floor({q} * {n})), {n} - 1) + 1])")
}

fn cell(lines: &[&LogLine], aggs: &[Agg]) -> Cell {
    let mut values = BTreeMap::new();
    let mut left_out = BTreeMap::new();
    for a in aggs {
        let v = match &a.kind {
            AggKind::Count => json!(lines.len()),
            AggKind::CountDistinct(f) => json!(lines.iter().map(|l| l.get(f)).filter(|t| !t.is_empty()).collect::<BTreeSet<_>>().len()),
            AggKind::Avg(f) | AggKind::Quantile(f, _) => {
                let mut nums: Vec<f64> = lines.iter().filter_map(|l| number(&l.get(f))).collect();
                left_out.insert(a.name.clone(), (lines.len() - nums.len()) as u64);
                let v = match &a.kind {
                    AggKind::Quantile(_, q) => quantile(&mut nums, *q),
                    _ => (!nums.is_empty()).then(|| nums.iter().sum::<f64>() / nums.len() as f64),
                };
                v.map_or(Value::Null, |x| json!(x))
            }
        };
        values.insert(a.name.clone(), v);
    }
    Cell { values, left_out }
}

/// Two groups by the value of the aggregate they are sorted by: absent last either way.
fn by_value(a: Option<f64>, b: Option<f64>, desc: bool) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if desc { o.reverse() } else { o }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// A stats question over a window's lines, in memory. Groups tied on the sort value keep the
/// order of their fields' values, as the SQL orders them.
pub fn stats(lines: &[LogLine], q: &StatsRead) -> Result<Stats, String> {
    let mut by: BTreeMap<Vec<String>, Vec<&LogLine>> = BTreeMap::new();
    for l in lines.iter().filter(|l| l.holds(&q.filter)) {
        by.entry(q.by.iter().map(|(_, f)| l.get(f)).collect()).or_default().push(l);
    }
    if q.by.is_empty() && by.is_empty() {
        // With no fields to group by there is one group, of every line, even of none.
        by.insert(Vec::new(), Vec::new());
    }
    let mut groups: Vec<(Vec<String>, Vec<&LogLine>, Cell)> = by.into_iter().map(|(key, ls)| {
        let c = cell(&ls, &q.aggs);
        (key, ls, c)
    }).collect();
    if let Some((i, desc)) = q.sort {
        let name = &q.aggs[i].name;
        groups.sort_by(|a, b| by_value(a.2.values.get(name).and_then(Value::as_f64), b.2.values.get(name).and_then(Value::as_f64), desc));
    }
    let truncated = groups.len() > q.limit;
    groups.truncate(q.limit);
    q.check_cells(groups.len())?;
    let steps = q.steps();
    let groups = groups
        .into_iter()
        .map(|(key, ls, whole)| {
            let buckets = match q.step_ns {
                None => vec![Some(whole.clone())],
                Some(step) => {
                    let mut per: Vec<Vec<&LogLine>> = vec![Vec::new(); steps.len()];
                    for l in ls {
                        if let Some(b) = per.get_mut(((l.time_ns - q.filter.from_ns) / step) as usize) {
                            b.push(l);
                        }
                    }
                    per.iter().map(|b| (!b.is_empty()).then(|| cell(b, &q.aggs))).collect()
                }
            };
            Group { by: q.by.iter().map(|(n, _)| n.clone()).zip(key).collect(), whole, buckets }
        })
        .collect();
    Ok(Stats { groups, truncated })
}

/// The SQL of a stats question over the rows `scope` names: its groups over the whole window,
/// sorted and cut to the limit and one more; and, with a step, the kept groups' buckets.
/// Builds `(groups_sql, buckets_sql_filtered, buckets_sql_all)`: when the groups query returns
/// `<= q.limit` groups (not truncated), callers use `buckets_sql_all` to avoid scanning `app_logs`
/// a second time inside an unnecessary `WHERE (...) IN (SELECT ...)` subquery.
pub fn stats_sql_pair(q: &StatsRead, scope: &str, params: &mut Vec<(String, String)>) -> (String, Option<(String, String)>) {
    let mut inner = Vec::new();
    for (i, (_, f)) in q.by.iter().enumerate() {
        inner.push(format!("{} AS b{i}", field_sql(f, "app_logs", &format!("bf{i}"), params)));
    }
    for (i, a) in q.aggs.iter().enumerate() {
        match &a.kind {
            AggKind::Avg(f) | AggKind::Quantile(f, _) => {
                let text = field_sql(f, "app_logs", &format!("af{i}"), params);
                inner.push(format!("{} AS n{i}", number_sql(&text)));
            }
            AggKind::CountDistinct(f) => inner.push(format!("{} AS t{i}", field_sql(f, "app_logs", &format!("af{i}"), params))),
            AggKind::Count => {}
        }
    }
    if let Some(step) = q.step_ns {
        inner.push(format!("intDiv(event_ns - {}, {step}) AS bucket", q.filter.from_ns));
    }
    if inner.is_empty() {
        inner.push("1 AS one".into());
    }
    let inner = format!("SELECT {} FROM app_logs WHERE {scope}", inner.join(", "));
    let aggs: Vec<String> = q
        .aggs
        .iter()
        .enumerate()
        .map(|(i, a)| match &a.kind {
            AggKind::Count => format!("count() AS a{i}"),
            AggKind::Avg(_) => format!("avg(n{i}) AS a{i}, count() - count(n{i}) AS l{i}"),
            AggKind::Quantile(_, p) => format!("{} AS a{i}, count() - count(n{i}) AS l{i}", quantile_sql(&format!("n{i}"), *p)),
            AggKind::CountDistinct(_) => format!("uniqExactIf(t{i}, t{i} != '') AS a{i}"),
        })
        .collect();
    let keys: Vec<String> = (0..q.by.len()).map(|i| format!("b{i}")).collect();
    let group_by = if keys.is_empty() { String::new() } else { format!(" GROUP BY {}", keys.join(", ")) };
    let mut order: Vec<String> = q.sort.map(|(i, desc)| format!("a{i} {} NULLS LAST", if desc { "DESC" } else { "ASC" })).into_iter().collect();
    order.extend(keys.iter().cloned());
    let order = if order.is_empty() { String::new() } else { format!(" ORDER BY {}", order.join(", ")) };
    let columns = keys.iter().cloned().chain(aggs).collect::<Vec<_>>().join(", ");
    let groups = |limit: usize| format!("SELECT {columns} FROM ({inner}){group_by}{order} LIMIT {limit}");
    let first = format!("{} SETTINGS {LIMITS} FORMAT JSONEachRow", groups(q.limit + 1));
    let buckets = q.step_ns.map(|_| {
        let kept = if keys.is_empty() { String::new() } else { format!(" WHERE ({}) IN (SELECT {} FROM ({}))", keys.join(", "), keys.join(", "), groups(q.limit)) };
        let by: String = keys.iter().map(|k| format!(", {k}")).collect();
        let filtered = format!("SELECT bucket, {columns} FROM ({inner}){kept} GROUP BY bucket{by} SETTINGS {LIMITS} FORMAT JSONEachRow");
        let unfiltered = format!("SELECT bucket, {columns} FROM ({inner}) GROUP BY bucket{by} SETTINGS {LIMITS} FORMAT JSONEachRow");
        (filtered, unfiltered)
    });
    (first, buckets)
}

pub fn stats_sql(q: &StatsRead, scope: &str, params: &mut Vec<(String, String)>) -> (String, Option<String>) {
    let (first, buckets) = stats_sql_pair(q, scope, params);
    (first, buckets.map(|(f, _)| f))
}

/// A group's key and its aggregates, from a row of `stats_sql`'s answer.
pub fn stats_row(q: &StatsRead, row: &Value) -> (Vec<String>, Cell) {
    let key = (0..q.by.len()).map(|i| row[format!("b{i}")].as_str().unwrap_or_default().to_string()).collect();
    let mut values = BTreeMap::new();
    let mut left_out = BTreeMap::new();
    for (i, a) in q.aggs.iter().enumerate() {
        values.insert(a.name.clone(), row[format!("a{i}")].clone());
        if matches!(a.kind, AggKind::Avg(_) | AggKind::Quantile(..)) {
            left_out.insert(a.name.clone(), row[format!("l{i}")].as_u64().unwrap_or_default());
        }
    }
    (key, Cell { values, left_out })
}

/// The answer to a stats question from the rows of `stats_sql`'s two answers.
pub fn stats_of(q: &StatsRead, groups: &[Value], buckets: &[Value]) -> Stats {
    let truncated = groups.len() > q.limit;
    let steps = q.steps().len();
    let mut out: Vec<Group> = groups
        .iter()
        .take(q.limit)
        .map(|row| {
            let (key, whole) = stats_row(q, row);
            let buckets = if q.step_ns.is_none() { vec![Some(whole.clone())] } else { vec![None; steps] };
            Group { by: q.by.iter().map(|(n, _)| n.clone()).zip(key).collect(), whole, buckets }
        })
        .collect();
    let at: BTreeMap<Vec<String>, usize> = out.iter().enumerate().map(|(i, g)| (q.by.iter().map(|(n, _)| g.by[n].clone()).collect(), i)).collect();
    for row in buckets {
        let (key, c) = stats_row(q, row);
        let bucket = row["bucket"].as_u64().unwrap_or(u64::MAX) as usize;
        if let Some(slot) = at.get(&key).and_then(|g| out[*g].buckets.get_mut(bucket)) {
            *slot = Some(c);
        }
    }
    Stats { groups: out, truncated }
}

// ---- A field's values. ----

#[derive(Clone, Debug)]
pub struct ValuesRead {
    pub filter: Filter,
    pub field: Field,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Counted {
    pub value: String,
    #[serde(alias = "n")]
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Values {
    /// Most lines first, then by the value. A line without the field is not a value.
    pub values: Vec<Counted>,
    pub truncated: bool,
}

pub fn values(lines: &[LogLine], q: &ValuesRead) -> Values {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for l in lines.iter().filter(|l| l.holds(&q.filter)) {
        let v = l.get(&q.field);
        if !v.is_empty() {
            *counts.entry(v).or_default() += 1;
        }
    }
    let mut values: Vec<Counted> = counts.into_iter().map(|(value, count)| Counted { value, count }).collect();
    values.sort_by(|a, b| b.count.cmp(&a.count));
    let truncated = values.len() > q.limit;
    values.truncate(q.limit);
    Values { values, truncated }
}

pub fn values_sql(q: &ValuesRead, scope: &str, params: &mut Vec<(String, String)>) -> String {
    let f = field_sql(&q.field, "app_logs", "vf", params);
    format!("SELECT value, count() AS n FROM (SELECT {f} AS value FROM app_logs WHERE {scope}) WHERE value != '' GROUP BY value ORDER BY n DESC, value LIMIT {} SETTINGS {LIMITS} FORMAT JSONEachRow", q.limit + 1)
}

// ---- Traces. ----

/// How traces are ranked: by when they began, by the root span's duration, or by failed spans
/// anywhere in them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TraceOrder {
    Newest,
    Duration,
    Errors,
}

impl TraceOrder {
    pub fn parse(text: &str) -> Result<TraceOrder, String> {
        match text {
            "newest" => Ok(TraceOrder::Newest),
            "duration" => Ok(TraceOrder::Duration),
            "errors" => Ok(TraceOrder::Errors),
            _ => Err(format!("order is duration, errors or newest, not {text:?}")),
        }
    }
}

/// Traces to list: picked by the spans that match in the window, then each read whole and ranked.
#[derive(Clone, Debug)]
pub struct TracesRead {
    pub filter: Filter,
    pub order: TraceOrder,
    pub limit: usize,
}

/// One trace in a list: one entry however many spans it has.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceSummary {
    pub trace_id: String,
    /// No span of the trace without a parent was among those read.
    pub missing_root: bool,
    pub root_name: Option<String>,
    pub root_service: Option<String>,
    pub root_duration_ns: Option<u64>,
    pub spans: u64,
    /// Spans whose status is error.
    pub errors: u64,
    /// When its earliest span began.
    pub start_ns: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Traces {
    pub traces: Vec<TraceSummary>,
    pub truncated: bool,
}

/// One trace's spans to read, by its ID.
#[derive(Clone, Debug)]
pub struct TraceRead {
    pub filter: Filter,
    pub trace_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SpanEventLine {
    pub time_ns: u64,
    pub name: String,
    pub attrs: Value,
}

/// A span as an answer gives it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SpanLine {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: String,
    pub name: String,
    pub kind: String,
    pub service: String,
    pub resource: BTreeMap<String, String>,
    #[serde(serialize_with = "as_text")]
    pub source_id: u64,
    pub start_ns: u64,
    pub duration_ns: u64,
    pub status: String,
    pub status_message: String,
    pub attrs: BTreeMap<String, String>,
    pub events: Vec<SpanEventLine>,
    pub k: u64,
    pub ordinal: u32,
    /// Its sender, which a project's membership is read by. Not said in an answer.
    #[serde(skip)]
    pub sender: Option<infr_model::v2::Id128>,
}

fn events(times: &[u64], names: &[String], attrs: &[String]) -> Vec<SpanEventLine> {
    times.iter().zip(names).zip(attrs).map(|((t, name), a)| SpanEventLine { time_ns: *t, name: name.clone(), attrs: serde_json::from_str(a).unwrap_or_else(|_| Value::String(a.clone())) }).collect()
}

impl SpanLine {
    pub fn of(row: &crate::otlp::SpanRow, k: u64, ordinal: u32) -> SpanLine {
        let times: Vec<u64> = row.events.iter().map(|e| e.time_ns).collect();
        let names: Vec<String> = row.events.iter().map(|e| e.name.clone()).collect();
        let attrs: Vec<String> = row.events.iter().map(|e| e.attrs.clone()).collect();
        SpanLine {
            trace_id: row.trace_id.clone(),
            span_id: row.span_id.clone(),
            parent_span_id: row.parent_span_id.clone(),
            name: row.name.clone(),
            kind: row.kind.clone(),
            service: row.origin.service.clone(),
            resource: row.origin.resource.clone(),
            source_id: row.origin.source_id,
            start_ns: row.start_ns,
            duration_ns: row.duration_ns,
            status: row.status_code.clone(),
            status_message: row.status_message.clone(),
            attrs: row.attrs.clone(),
            events: events(&times, &names, &attrs),
            k,
            ordinal,
            sender: None,
        }
    }

    fn own(&self, f: &str) -> String {
        match f {
            "service" => self.service.clone(),
            "name" => self.name.clone(),
            "status" => self.status.clone(),
            "kind" => self.kind.clone(),
            "trace_id" => self.trace_id.clone(),
            "span_id" => self.span_id.clone(),
            // As ClickHouse writes `duration_ns / 1e6`.
            "duration_ms" => (self.duration_ns as f64 / 1e6).to_string(),
            _ => String::new(),
        }
    }

    fn holds(&self, f: &Filter) -> bool {
        holds(f, self.sender, self.source_id, &|name| self.own(name), &self.attrs, &self.resource)
    }
}

/// The columns of a span, as `spans_parse` reads them.
pub const SPAN_COLUMNS: &str = "trace_id, span_id, parent_span_id, name, kind, service, resource, source_id, start_ns, duration_ns, status_code, status_message, attrs, event_times, event_names, event_attrs, k, ordinal, producer";

#[derive(Deserialize)]
struct SpanRaw {
    trace_id: String,
    span_id: String,
    parent_span_id: String,
    name: String,
    kind: String,
    service: String,
    resource: BTreeMap<String, String>,
    source_id: u64,
    start_ns: u64,
    duration_ns: u64,
    status_code: String,
    status_message: String,
    attrs: BTreeMap<String, String>,
    event_times: Vec<u64>,
    event_names: Vec<String>,
    event_attrs: Vec<String>,
    k: u64,
    ordinal: u32,
    #[serde(default)]
    producer: String,
}

/// Spans read back, from `JSONEachRow` lines of `SPAN_COLUMNS`.
pub fn spans_parse(text: &str) -> Result<Vec<SpanLine>, serde_json::Error> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<SpanRaw>(l).map(|r| SpanLine {
                events: events(&r.event_times, &r.event_names, &r.event_attrs),
                trace_id: r.trace_id,
                span_id: r.span_id,
                parent_span_id: r.parent_span_id,
                name: r.name,
                kind: r.kind,
                service: r.service,
                resource: r.resource,
                source_id: r.source_id,
                start_ns: r.start_ns,
                duration_ns: r.duration_ns,
                status: r.status_code,
                status_message: r.status_message,
                attrs: r.attrs,
                k: r.k,
                ordinal: r.ordinal,
                sender: u128::from_str_radix(&r.producer, 16).ok().map(infr_model::v2::Id128),
            })
        })
        .collect()
}

fn trace_order(order: TraceOrder, a: &TraceSummary, b: &TraceSummary) -> Ordering {
    let newest = b.start_ns.cmp(&a.start_ns).then_with(|| a.trace_id.cmp(&b.trace_id));
    match order {
        TraceOrder::Newest => newest,
        TraceOrder::Errors => b.errors.cmp(&a.errors).then(newest),
        TraceOrder::Duration => a.missing_root.cmp(&b.missing_root).then(b.root_duration_ns.cmp(&a.root_duration_ns)).then(newest),
    }
}

fn summary(trace_id: &str, spans: &[&SpanLine]) -> TraceSummary {
    let root = spans.iter().filter(|s| s.parent_span_id.is_empty()).min_by_key(|s| s.start_ns);
    TraceSummary {
        trace_id: trace_id.to_string(),
        missing_root: root.is_none(),
        root_name: root.map(|r| r.name.clone()),
        root_service: root.map(|r| r.service.clone()),
        root_duration_ns: root.map(|r| r.duration_ns),
        spans: spans.len() as u64,
        errors: spans.iter().filter(|s| s.status == "error").count() as u64,
        start_ns: spans.iter().map(|s| s.start_ns).min().unwrap_or_default(),
    }
}

/// A traces question in memory, over the spans of the window and its margins, the window
/// itself beginning at `from_ns`.
pub fn traces(spans: &[SpanLine], q: &TracesRead, from_ns: u64) -> Traces {
    let picked: BTreeSet<&str> = spans.iter().filter(|s| !s.trace_id.is_empty() && (from_ns..=q.filter.to_ns).contains(&s.start_ns) && s.holds(&q.filter)).map(|s| s.trace_id.as_str()).collect();
    let mut by: BTreeMap<&str, Vec<&SpanLine>> = BTreeMap::new();
    for s in spans.iter().filter(|s| picked.contains(s.trace_id.as_str()) && crate::store::among(q.filter.sources.as_deref(), s.sender, s.source_id)) {
        by.entry(s.trace_id.as_str()).or_default().push(s);
    }
    let mut out: Vec<TraceSummary> = by.into_iter().map(|(id, ss)| summary(id, &ss)).collect();
    out.sort_by(|a, b| trace_order(q.order, a, b));
    let truncated = out.len() > q.limit;
    out.truncate(q.limit);
    Traces { traces: out, truncated }
}

/// The SQL of a traces question: trace IDs picked by the spans that match in `from..=to`, then
/// every span of those traces in `wide` gathered by trace and ranked.
pub fn traces_sql(q: &TracesRead, void: &str, from: u64, wide: (u64, u64), params: &mut Vec<(String, String)>) -> String {
    let f = &q.filter;
    let sources = sources_sql(&f.sources);
    let conditions = sql_of("app_spans", &f.wheres, &f.ors, false, params);
    // Which traces: a request stored twice names the same ones, so the pick is not made once per request.
    let pick = format!("SELECT trace_id FROM app_spans WHERE tenant = {{tenant:String}}{void} AND k <= {} AND start_ns BETWEEN {from} AND {}{sources}{conditions} AND trace_id != ''", f.k, f.to_ns);
    let scope = scope_sql("app_spans", "start_ns", void, f.k, wide.0, wide.1, &format!("{sources} AND trace_id IN ({pick})"));
    let order = match q.order {
        TraceOrder::Newest => "first_ns DESC, trace_id",
        TraceOrder::Errors => "errors DESC, first_ns DESC, trace_id",
        TraceOrder::Duration => "has_root DESC, root_duration_ns DESC, first_ns DESC, trace_id",
    };
    let root = "parent_span_id = ''";
    format!(
        "SELECT trace_id, toUInt8(countIf({root}) > 0) AS has_root, argMinIf(name, start_ns, {root}) AS root_name, argMinIf(service, start_ns, {root}) AS root_service, argMinIf(duration_ns, start_ns, {root}) AS root_duration_ns, count() AS spans, countIf(status_code = 'error') AS errors, min(start_ns) AS first_ns FROM app_spans WHERE {scope} GROUP BY trace_id ORDER BY {order} LIMIT {} SETTINGS {LIMITS} FORMAT JSONEachRow",
        q.limit + 1
    )
}

#[derive(Deserialize)]
struct TraceRaw {
    trace_id: String,
    has_root: u8,
    root_name: String,
    root_service: String,
    root_duration_ns: u64,
    spans: u64,
    errors: u64,
    first_ns: u64,
}

/// The answer to a traces question from the rows of `traces_sql`'s answer.
pub fn traces_parse(q: &TracesRead, text: &str) -> Result<Traces, serde_json::Error> {
    let mut traces: Vec<TraceSummary> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<TraceRaw>(l).map(|r| {
                let root = r.has_root > 0;
                TraceSummary { trace_id: r.trace_id, missing_root: !root, root_name: root.then_some(r.root_name), root_service: root.then_some(r.root_service), root_duration_ns: root.then_some(r.root_duration_ns), spans: r.spans, errors: r.errors, start_ns: r.first_ns }
            })
        })
        .collect::<Result<_, _>>()?;
    let truncated = traces.len() > q.limit;
    traces.truncate(q.limit);
    Ok(Traces { traces, truncated })
}

/// One trace's spans in memory, in order of start: at most `MAX_TRACE_SPANS` and one more.
pub fn trace(spans: Vec<SpanLine>, q: &TraceRead) -> Vec<SpanLine> {
    let mut out: Vec<SpanLine> = spans.into_iter().filter(|s| s.trace_id == q.trace_id && crate::store::among(q.filter.sources.as_deref(), s.sender, s.source_id)).collect();
    out.sort_by_key(|s| (s.start_ns, s.k, s.ordinal));
    out.truncate(MAX_TRACE_SPANS + 1);
    out
}

/// The same in SQL, from `from` on.
pub fn trace_sql(q: &TraceRead, void: &str, from: u64, params: &mut Vec<(String, String)>) -> String {
    params.push(("trace".into(), q.trace_id.clone()));
    let scope = scope_sql("app_spans", "start_ns", void, q.filter.k, from, q.filter.to_ns, &format!("{} AND trace_id = {{trace:String}}", sources_sql(&q.filter.sources)));
    format!("SELECT {SPAN_COLUMNS} FROM app_spans WHERE {scope} ORDER BY start_ns, k, ordinal LIMIT {} SETTINGS {LIMITS} FORMAT JSONEachRow", MAX_TRACE_SPANS + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_are_victorialogs_ones() {
        assert_eq!(quantile(&mut [40.0, 10.0], 0.95), Some(40.0));
        assert_eq!(quantile(&mut [40.0, 10.0, 20.0], 0.9), Some(40.0));
        assert_eq!(quantile(&mut [40.0, 10.0, 20.0], 0.5), Some(20.0));
        assert_eq!(quantile(&mut [40.0, 10.0, 20.0, 30.0], 0.5), Some(30.0));
        assert_eq!(quantile(&mut [40.0, 10.0, 20.0], 0.0), Some(10.0));
        assert_eq!(quantile(&mut [40.0, 10.0, 20.0], 1.0), Some(40.0));
        assert_eq!(quantile(&mut [7.0], 0.99), Some(7.0));
        assert_eq!(quantile(&mut [], 0.5), None);
    }

    #[test]
    fn a_question_past_clickhouse_limits_is_refused_saying_which() {
        let rows = "ClickHouse: 500 Internal Server Error: Code: 158. DB::Exception: Limit for rows (controlled by 'max_rows_to_read' setting) exceeded, max rows: 10.00, current rows: 100.00 thousand. (TOO_MANY_ROWS) (version 26.8.44.3 (official build))";
        assert!(over_limit(rows).unwrap().contains("more rows"));
        assert!(over_limit("ClickHouse: error sending request").is_none());
        let own = "ClickHouse: 500 Internal Server Error: Code: 241. DB::Exception: Query memory limit exceeded: would use 21.39 MiB (attempt to allocate chunk of 4.00 MiB), maximum: 19.07 MiB: While executing AggregatingTransform. (MEMORY_LIMIT_EXCEEDED) (version 26.8.44.3 (official build))";
        assert!(over_limit(own).unwrap().contains("more memory"));
        let all = "ClickHouse: 500 Internal Server Error: Code: 241. DB::Exception: (total) memory limit exceeded: would use 430.36 MiB (attempt to allocate chunk of 48.09 MiB), current RSS: 1.22 GiB, maximum: 1.25 GiB. (MEMORY_LIMIT_EXCEEDED) (version 26.8.44.3 (official build))";
        assert_eq!(over_limit(all), None, "the whole server's memory taken is not the question's limit");
    }

    #[test]
    fn a_cursor_is_of_its_question() {
        let after = After { value: Some("12.5".into()), time_ns: 5, k: 3, ordinal: 2 };
        let c = cursor_text("from=1&to=2", 7, &MadeAt::default(), &after);
        assert_eq!(cursor_read(&c, "from=1&to=2"), Ok((7, MadeAt::default(), after.clone())));
        let at_3 = MadeAt { version: Some(3), moment: None };
        let c2 = cursor_text("from=1&to=2&project=p", 7, &at_3, &after);
        assert_eq!(cursor_read(&c2, "from=1&to=2&project=p"), Ok((7, at_3, after.clone())));
        // Of what no project claims, the moment's two digests.
        let moment = MadeAt { version: None, moment: Some(("a1".into(), "b2".into())) };
        let c3 = cursor_text("from=1&to=2&unclaimed=yes", 7, &moment, &after);
        assert_eq!(cursor_read(&c3, "from=1&to=2&unclaimed=yes"), Ok((7, moment, after)));
        assert!(cursor_read(&c, "from=1&to=3").is_err());
        assert!(cursor_read("zz", "from=1&to=2").is_err());
        assert!(cursor_read("abc", "from=1&to=2").is_err());
    }

    #[test]
    fn lines_without_a_number_come_last_either_way() {
        let order = |desc| Order::Field { field: Field::Attr("d".into()), desc };
        let (some, none) = ((Some(1.0), 1, 1, 0), (None, 9, 9, 0));
        assert_eq!(compare(&order(true), some, none), Ordering::Less);
        assert_eq!(compare(&order(false), some, none), Ordering::Less);
        assert_eq!(compare(&order(false), (Some(1.0), 1, 1, 0), (Some(2.0), 9, 9, 0)), Ordering::Less);
        assert_eq!(compare(&Order::Newest, (None, 2, 1, 0), (None, 1, 9, 9)), Ordering::Less);
    }
}

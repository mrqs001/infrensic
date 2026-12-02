//! What a figure is, and how one is read: a single value at V from the answers to a panel's
//! queries, with its state. A figure is shown only for the time it answers, and only when its
//! answer is complete. Where either is not so, it has no value, and says why.
//!
//! `schema/examples/figures.cases.json` holds the cases this reader passes, and the page
//! passes them too: the same value to 1e-9, the same state and incompleteness, and a why that
//! holds the words each case gives.
//!
//! Three things a page needs are read here too, so that both readers do them alike:
//! - a rate of log lines, `per_second`: a count divided by the seconds it was counted over;
//! - a ring's share, `share`: a figure over its whole, divided only on one basis;
//! - retention: rows the server no longer holds make a reading that needs them incomplete.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One figure of a part, a stat, a ring or a tile:
/// `{ value, unit?, slow_above?, failing_above?, label?, tone?, per_second? }`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Figure {
    pub value: Source,
    pub unit: Option<String>,
    pub slow_above: Option<f64>,
    pub failing_above: Option<f64>,
    pub label: Option<String>,
    /// `traffic`: requests and people, which the page draws in violet. Never beside a threshold.
    pub tone: Option<String>,
    /// A count of log lines divided by the seconds it was counted over: the step when its
    /// answer is stepped, the range when it is not.
    pub per_second: Option<bool>,
}

/// What a ring's figure is a part of: another figure, or a number.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Whole {
    Figure(Figure),
    Number(f64),
}

/// Where a figure's value comes from: one query's answer, or the ratio of two. A side of a ratio
/// is a query's id, or `ID.FIELD` for one series of a workload or host answer, such as
/// `w.cpu_cores`: a query's id never holds a dot.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Source {
    Query { query: String, reduce: Option<Reduce>, field: Option<String> },
    Ratio { ratio: [String; 2] },
}

/// How an answer of several series, groups or contributors becomes one value.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Reduce {
    /// Added: rates and counts, and a workload's contributors when every one has a value.
    Sum,
    /// One alone: a quantile, an average, a minimum, a maximum or a last value.
    One,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Fine,
    Slow,
    Failing,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Reading {
    pub value: Option<f64>,
    pub state: State,
    /// The answer was cut short, refused a stream, or missed a contributor at V.
    pub incomplete: bool,
    pub why: Option<String>,
}

/// Each answer by query id, with the kind and `fn` it was asked with.
pub struct Answer<'a> {
    pub kind: &'a str,
    pub func: Option<&'a str>,
    pub json: &'a Value,
}

/// Why there is no value, and whether it is because the answer is incomplete.
struct No {
    incomplete: bool,
    why: String,
}

fn no(why: impl Into<String>) -> No {
    No { incomplete: false, why: why.into() }
}

fn short(why: impl Into<String>) -> No {
    No { incomplete: true, why: why.into() }
}

/// A figure's value at V, and its state: `failing` above `failing_above`, `slow` above
/// `slow_above`, otherwise `fine`, and `unknown` with no value.
pub fn read(figure: &Figure, answers: &BTreeMap<String, Answer>, v: u64) -> Reading {
    let per_second = figure.per_second == Some(true);
    let got = match &figure.value {
        Source::Query { query, reduce, field } => value_of(answers, query, *reduce, field.as_deref(), per_second, v),
        Source::Ratio { .. } if per_second => Err(no(format!("{PER_SECOND}: this figure reads a ratio"))),
        Source::Ratio { ratio: [numerator, denominator] } => {
            let side = |s: &str| {
                let (id, field) = side_of(s);
                value_of(answers, id, None, field, false, v)
            };
            // A ratio needs both sides complete at V, of one K, and of the same contributors.
            match (side(numerator), side(denominator)) {
                (Err(e), _) | (_, Err(e)) => Err(e),
                (Ok(n), Ok(d)) => match one_basis(answers, side_of(numerator).0, side_of(denominator).0, "the ratio's sides") {
                    Err(e) => Err(e),
                    Ok(()) if d == 0.0 => Err(no("the denominator is 0 at V")),
                    Ok(()) => Ok(n / d),
                },
            }
        }
    };
    match got {
        Ok(value) => Reading { value: Some(value), state: state_of(figure, value), incomplete: false, why: None },
        Err(No { incomplete, why }) => Reading { value: None, state: State::Unknown, incomplete, why: Some(why) },
    }
}

/// A ring's share: the figure over its whole, on one basis, with the figure's state. The state
/// is the figure's own, by its thresholds on its own value, so a ring is coloured as the same
/// figure is anywhere else.
/// - Either with no value has no share, and says whose value is missing.
/// - A figure and a whole that are both read from answers divide only on one basis, as a ratio's
///   sides do: one K, and the same contributors for two workload or two host answers.
/// - A whole of 0 has no share.
pub fn share(figure: &Figure, of: &Whole, answers: &BTreeMap<String, Answer>, v: u64) -> Reading {
    let part = read(figure, answers, v);
    let Some(value) = part.value else { return part };
    let none = |incomplete: bool, why: String| Reading { value: None, state: State::Unknown, incomplete, why: Some(why) };
    let whole = match of {
        Whole::Number(n) => *n,
        Whole::Figure(whole) => {
            let read_whole = read(whole, answers, v);
            let Some(w) = read_whole.value else { return none(read_whole.incomplete, format!("the whole has no value: {}", read_whole.why.unwrap_or_default())) };
            for a in queries_of(figure) {
                for b in queries_of(whole) {
                    if let Err(No { incomplete, why }) = one_basis(answers, a, b, "the figure and its whole") {
                        return none(incomplete, why);
                    }
                }
            }
            w
        }
    };
    if whole == 0.0 {
        return none(false, "the whole is 0 at V".into());
    }
    Reading { value: Some(value / whole), state: part.state, incomplete: false, why: None }
}

/// The ids of the queries a figure reads: its one, or its ratio's two.
fn queries_of(figure: &Figure) -> Vec<&str> {
    match &figure.value {
        Source::Query { query, .. } => vec![query.as_str()],
        Source::Ratio { ratio } => ratio.iter().map(|s| side_of(s).0).collect(),
    }
}

/// A ratio's side: a query's id, and the field of `ID.FIELD`.
fn side_of(side: &str) -> (&str, Option<&str>) {
    side.split_once('.').map_or((side, None), |(id, f)| (id, Some(f)))
}

/// Whether two answers can be divided, as a ratio's sides or a share's figure and whole (`what`
/// names them): answered at one K, and, for two workload or two host answers, of the same
/// contributors. Each is reduced to one value before the division, so a CPU of one host over a
/// quota of another would otherwise be a number.
fn one_basis(answers: &BTreeMap<String, Answer>, a: &str, b: &str, what: &str) -> Result<(), No> {
    let (Some(x), Some(y)) = (answers.get(a), answers.get(b)) else { return Ok(()) };
    if a == b {
        return Ok(());
    }
    if let (Some(kx), Some(ky)) = (x.json["k"].as_u64(), y.json["k"].as_u64())
        && kx != ky
    {
        return Err(short(format!("{what} were answered at different K, {kx} and {ky}: ask them with one K")));
    }
    let contributors = |a: &Answer| -> Option<std::collections::BTreeSet<(String, String)>> {
        match a.kind {
            "workload-metrics" => Some(a.json["charts"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|c| (c["producer"].as_str().unwrap_or_default().to_string(), c["path"].as_str().or(c["label"].as_str()).unwrap_or_default().to_string())).collect()),
            "host-metrics" => Some([(a.json["producer"].as_str().unwrap_or_default().to_string(), String::new())].into()),
            _ => None,
        }
    };
    match (x.kind == y.kind).then(|| (contributors(x), contributors(y))) {
        Some((Some(cx), Some(cy))) if cx != cy => Err(short(format!("{what} have different contributors: {} of {a} and {} of {b}, not the same ones", cx.len(), cy.len()))),
        _ => Ok(()),
    }
}

fn state_of(figure: &Figure, value: f64) -> State {
    if figure.failing_above.is_some_and(|f| value > f) {
        State::Failing
    } else if figure.slow_above.is_some_and(|s| value > s) {
        State::Slow
    } else {
        State::Fine
    }
}

/// A part's or a tile's health: the worst of its figures and its workload's state. `gone` counts
/// as failing; `maybe running` and `not covered` as unknown. Unknown is the least of them, so it
/// never hides a failure, and it is the health only when nothing else is known.
pub fn health(readings: &[Reading], workload: Option<&str>) -> State {
    let from_workload = workload.map(|w| match w {
        "running" => State::Fine,
        "gone" => State::Failing,
        _ => State::Unknown,
    });
    let rank = |s: &State| match s {
        State::Unknown => 0,
        State::Fine => 1,
        State::Slow => 2,
        State::Failing => 3,
    };
    readings.iter().map(|r| r.state).chain(from_workload).max_by_key(rank).unwrap_or(State::Unknown)
}

/// What `per_second` is, in a refusal: what follows says what the figure reads instead.
pub const PER_SECOND: &str = "per_second divides a count of log lines by the seconds it was counted over";

/// Refused at the check: a reduction the kind and `fn` do not allow, and `per_second` on
/// anything but a count of log lines. For `log-stats`, `func` is the aggregate the figure reads,
/// such as `count` or `avg:attr.duration_ms`.
pub fn reduction_allowed(kind: &str, func: Option<&str>, reduce: Option<Reduce>, per_second: bool) -> Result<(), String> {
    allowed(kind, func, None, reduce, per_second)
}

/// As `reduction_allowed`, naming a quantile by its `q` where it is known: a p95.
fn allowed(kind: &str, func: Option<&str>, q: Option<f64>, reduce: Option<Reduce>, per_second: bool) -> Result<(), String> {
    if per_second {
        let reads = match kind {
            "log-stats" => Some(func.unwrap_or("count")).filter(|agg| *agg != "count").map(|agg| article(agg_word(agg))),
            "app-series" => Some(name(func.unwrap_or("rate"), q)),
            other => Some(format!("a {other} answer")),
        };
        if let Some(reads) = reads {
            return Err(format!("{PER_SECOND}: this figure reads {reads}"));
        }
    }
    match kind {
        "app-series" => match func.unwrap_or("rate") {
            "rate" | "increase" | "count_rate" => Ok(()),
            f @ ("quantile" | "avg" | "min" | "max" | "last") => match reduce {
                Some(Reduce::Sum) => Err(format!("{} of several series cannot be added: group them into one, or pick one with where", name(f, q))),
                _ => Ok(()),
            },
            "bucket_rate" => Err("fn=bucket_rate gives a heatmap its buckets, not one value: a figure reads rate, increase, count_rate, quantile, avg, min, max or last".into()),
            f => Err(format!("a figure cannot read fn {f}")),
        },
        "log-stats" => match func.unwrap_or("count") {
            "count" => Ok(()),
            agg => match reduce {
                Some(Reduce::Sum) => Err(format!("{} of several groups cannot be added: group them into one, or pick one with where", article(agg_word(agg)))),
                _ => Ok(()),
            },
        },
        "workload-metrics" | "host-metrics" => Ok(()),
        other => Err(format!("a figure reads an app-series, log-stats, workload-metrics or host-metrics query, not {other}")),
    }
}

/// What a series' function is called in a refusal: a p95, an avg.
fn name(func: &str, q: Option<f64>) -> String {
    match (func, q) {
        ("quantile", Some(q)) => format!("a p{}", (q * 100.0 * 1e6).round() / 1e6),
        ("last", _) => "a last value".into(),
        (f, _) => article(f),
    }
}

fn article(word: &str) -> String {
    match word.chars().next() {
        Some('a' | 'e' | 'i' | 'o' | 'u') => format!("an {word}"),
        _ => format!("a {word}"),
    }
}

/// A log aggregate's kind: `avg` for `avg:attr.duration_ms`.
fn agg_word(agg: &str) -> &str {
    agg.split(':').next().unwrap_or(agg)
}

fn value_of(answers: &BTreeMap<String, Answer>, id: &str, reduce: Option<Reduce>, field: Option<&str>, per_second: bool, v: u64) -> Result<f64, No> {
    let Some(a) = answers.get(id) else { return Err(no(format!("no answer to query {id}"))) };
    match a.kind {
        "app-series" => series_value(a, reduce, per_second, v),
        "log-stats" => stats_value(a, reduce, field, per_second, v),
        "workload-metrics" | "host-metrics" if per_second => Err(no(allowed(a.kind, a.func, None, reduce, true).err().unwrap_or_default())),
        "workload-metrics" => workload_value(a, reduce, field, v),
        "host-metrics" => host_value(a, field, v),
        other => Err(no(allowed(other, a.func, None, reduce, per_second).err().unwrap_or_default())),
    }
}

/// Where the server's rows begin, when the answer says: rows before it are past retention.
fn available_from(json: &Value) -> Option<u64> {
    json["available_from"].as_u64()
}

const BEFORE_HELD: &str = "V is before what the server still holds";
const ROWS_GONE: &str = "rows before the server's retention are gone";

/// The index of V's step: the latest step at or before V, whose interval, one step long, holds
/// it, within the answer's window: an answer that ended before V has nothing of V.
fn step_at(json: &Value, v: u64) -> Result<usize, No> {
    let steps: Vec<u64> = json["steps"].as_array().map(|s| s.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    let step_ns = json["step_s"].as_f64().map(|s| (s * 1e9) as u64);
    let i = steps.partition_point(|&t| t <= v);
    let outside = || no("V is outside the times this answer has");
    if i == 0 || json["from"].as_u64().is_some_and(|from| v < from) || json["to"].as_u64().is_some_and(|to| v > to) {
        return Err(outside());
    }
    let ends = match step_ns {
        Some(step) => steps[i - 1].saturating_add(step),
        // No step: one bucket, the whole window.
        None => json["to"].as_u64().map_or(u64::MAX, |to| to.saturating_add(1)),
    };
    if v >= ends { Err(outside()) } else { Ok(i - 1) }
}

fn series_value(a: &Answer, reduce: Option<Reduce>, per_second: bool, v: u64) -> Result<f64, No> {
    let func = a.func.unwrap_or("rate");
    let q = a.json["q"].as_f64();
    allowed(a.kind, Some(func), q, reduce, per_second).map_err(no)?;
    if let Some(refused) = a.json["refused"].as_array().and_then(|r| r.first()) {
        return Err(short(format!("a stream of the answer was refused: {}", refused["why"].as_str().unwrap_or("no reason given"))));
    }
    let i = step_at(a.json, v)?;
    if available_from(a.json).is_some_and(|held| v < held) {
        return Err(short(BEFORE_HELD));
    }
    let values: Vec<Option<f64>> = a.json["series"].as_array().map(|s| s.iter().map(|s| s["values"][i].as_f64()).collect()).unwrap_or_default();
    let adds = matches!(func, "rate" | "increase" | "count_rate");
    match (reduce.unwrap_or(if adds { Reduce::Sum } else { Reduce::One }), values.as_slice()) {
        (_, []) => Err(no("no series in the answer")),
        (Reduce::One, [one]) => one.ok_or_else(|| no("no value at V's step")),
        (Reduce::One, many) => Err(no(format!("{} reads one series; this answer has {}", name(func, q), many.len()))),
        (Reduce::Sum, all) => {
            // Added only when every series has a value: a total from fewer is that much short.
            let present: Vec<f64> = all.iter().copied().flatten().collect();
            match all.len() - present.len() {
                _ if present.is_empty() => Err(no("no value at V's step")),
                0 => Ok(present.iter().sum()),
                missing => Err(short(format!("{missing} of {} series had no value at V's step", all.len()))),
            }
        }
    }
}

fn stats_value(a: &Answer, reduce: Option<Reduce>, field: Option<&str>, per_second: bool, v: u64) -> Result<f64, No> {
    let aggs: Vec<&str> = a.json["aggs"].as_array().map(|x| x.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let agg = match (field, aggs.as_slice()) {
        (Some(f), _) => f,
        (None, [one]) => *one,
        (None, _) => return Err(no(format!("name the aggregate the figure reads with field: one of {}", aggs.join(", ")))),
    };
    if !aggs.contains(&agg) {
        return Err(no(format!("the answer has no aggregate {agg}")));
    }
    allowed(a.kind, Some(agg), None, reduce, per_second).map_err(no)?;
    if a.json["truncated"].as_bool() == Some(true) {
        return Err(short("the answer was cut short: its total is not known"));
    }
    let step_ns = a.json["step_s"].as_f64().map(|s| (s * 1e9) as u64);
    let stepped = step_ns.is_some();
    let i = step_at(a.json, v)?;
    // What the reading is of: V's bucket when the answer is stepped, the whole range when it is
    // not. The range holds its end, and a bucket ends there too.
    let (from, to) = (a.json["from"].as_u64(), a.json["to"].as_u64());
    let begins = if stepped { a.json["steps"][i].as_u64() } else { from };
    let ends = match (step_ns, begins, to) {
        (Some(step), Some(b), Some(to)) => Some(b.saturating_add(step).min(to)),
        (Some(step), Some(b), None) => Some(b.saturating_add(step)),
        (None, _, to) => to,
        _ => None,
    };
    // Rows the server no longer holds would have been counted here: the reading is short of them.
    if let (Some(held), Some(b)) = (available_from(a.json), begins)
        && held > b
    {
        return Err(short(match (stepped, v < held) {
            (true, true) => BEFORE_HELD.to_string(),
            (true, false) => format!("{ROWS_GONE}: V's bucket is not whole"),
            (false, _) => format!("{ROWS_GONE}: the range's total is not known"),
        }));
    }
    // An answer that gives no groups says nothing of its lines: that is not a count of none.
    let Some(groups) = a.json["groups"].as_array() else {
        return Err(no("the answer gives no groups: what it counts is not known"));
    };
    // A group that gives no bucket of V's step says nothing of it: that is not a count of none.
    if stepped && groups.iter().any(|g| g["buckets"].as_array().is_none_or(|b| i >= b.len())) {
        return Err(no("the answer gives no bucket of V's step for a group: what it counts there is not known"));
    }
    // A group with no line in V's bucket has none there: LogsQL gives no row, and the server a null
    // bucket. A bucket or a group given, but without the aggregate, says nothing of it: that is
    // not a count of none.
    let given = |g: &Value| {
        let cell = if stepped { &g["buckets"][i] } else { g };
        (stepped && cell.is_null()) || cell["values"].as_object().is_some_and(|v| v.contains_key(agg))
    };
    if !groups.iter().all(given) {
        return Err(no(format!("the answer gives no {agg} for a group{}: what it counts there is not known", if stepped { " in V's bucket" } else { "" })));
    }
    let cells: Vec<Option<f64>> = groups.iter().map(|g| if stepped { g["buckets"][i]["values"][agg].as_f64() } else { g["values"][agg].as_f64() }).collect();
    // Lines whose field was not a number are not in an avg or a quantile: it is of fewer lines.
    let left: u64 = groups.iter().map(|g| if stepped { g["buckets"][i]["left_out"][agg].as_u64() } else { g["left_out"][agg].as_u64() }.unwrap_or(0)).sum();
    let adds = agg == "count";
    let how = reduce.unwrap_or(if adds { Reduce::Sum } else { Reduce::One });
    // Lines left out make the reading short, whether or not the rest give a value.
    if left > 0 && (matches!(how, Reduce::Sum) || cells.len() == 1) {
        return Err(short(format!("{left} {} left out: their field was not a number", if left == 1 { "line" } else { "lines" })));
    }
    let value = match (how, cells.as_slice()) {
        // A count over no groups is no line at all.
        (Reduce::Sum, all) => Ok(all.iter().map(|c| c.unwrap_or(0.0)).sum()),
        (Reduce::One, [one]) => one.ok_or_else(|| no("no value at V's step")),
        (Reduce::One, []) => Err(no("no group in the answer")),
        (Reduce::One, many) => Err(no(format!("a figure of {} reads one group; this answer has {}", agg_word(agg), many.len()))),
    }?;
    if !per_second {
        return Ok(value);
    }
    // A rate of lines: the count over the seconds it was counted in. A bucket the range's end
    // cuts short was counted over less than a step, and one that begins at the end over none.
    match (begins, ends) {
        (Some(b), Some(e)) if e > b => Ok(value / ((e - b) as f64 / 1e9)),
        (Some(_), Some(_)) if stepped => Err(no("V's bucket covers no time: it begins where the range ends")),
        _ => Err(no("the range covers no time")),
    }
}

/// One series' value in the bucket that holds V: the latest bucket starting at or before it,
/// within the answer's window.
fn in_bucket(points: &Value, json: &Value, v: u64) -> Option<(f64, f64)> {
    let (from, to) = (json["from"].as_u64()?, json["to"].as_u64()?);
    if v < from || v > to {
        return None;
    }
    let p = points.as_array()?.iter().filter(|p| p["t"].as_u64().is_some_and(|t| t <= v)).last()?;
    Some((p["value"].as_f64()?, p["covered"].as_f64().unwrap_or(1.0)))
}

/// One contributor's value at V: its incarnations joined over the bucket as `/v1/metrics` joins
/// them, never added; a limit is the latest one's, by when each incarnation was first seen, as
/// the server joins them, and not by the order of their subjects.
fn contributor_at(chart: &Value, field: &str, json: &Value, v: u64) -> Option<f64> {
    let mut incarnations: Vec<&Value> = chart["incarnations"].as_array()?.iter().collect();
    incarnations.sort_by_key(|i| i["first"].as_u64());
    let points: Vec<(f64, f64)> = incarnations.iter().filter_map(|i| in_bucket(&i["series"][field], json, v)).collect();
    match points.as_slice() {
        [] => None,
        [(one, _)] => Some(*one),
        _ if crate::rates::kind(field) == crate::rates::Kind::Limit => points.last().map(|(v, _)| *v),
        _ => {
            let weight: f64 = points.iter().map(|(_, c)| c.max(1e-9)).sum();
            Some(points.iter().map(|(v, c)| v * c.max(1e-9)).sum::<f64>() / weight)
        }
    }
}

fn workload_value(a: &Answer, reduce: Option<Reduce>, field: Option<&str>, v: u64) -> Result<f64, No> {
    let Some(field) = field else { return Err(no("name the series the figure reads with field, such as cpu_cores")) };
    let charts = a.json["charts"].as_array().map(Vec::as_slice).unwrap_or_default();
    let values: Vec<Option<f64>> = charts.iter().map(|c| contributor_at(c, field, a.json, v)).collect();
    match (reduce.unwrap_or(Reduce::Sum), values.as_slice()) {
        (_, []) => Err(no("the workload has no contributors in the answer")),
        (Reduce::One, [one]) => one.ok_or_else(|| no("no value at V's bucket")),
        (Reduce::One, many) => Err(no(format!("reduce one reads one contributor; this answer has {}", many.len()))),
        (Reduce::Sum, all) => {
            // Added only when every contributor has a value: a total from fewer is that much short.
            let missing = all.iter().filter(|v| v.is_none()).count();
            if missing > 0 { Err(short(format!("{missing} of {} contributors had no value at V", all.len()))) } else { Ok(all.iter().copied().flatten().sum()) }
        }
    }
}

fn host_value(a: &Answer, field: Option<&str>, v: u64) -> Result<f64, No> {
    let Some(field) = field else { return Err(no("name the series the figure reads with field, such as cpu_busy_cores")) };
    in_bucket(&a.json["series"][field], a.json, v).map(|(value, _)| value).ok_or_else(|| no("no value at V's bucket"))
}

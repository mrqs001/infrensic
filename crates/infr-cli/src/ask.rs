//! `infr ask KIND FIELD=VALUE… --project P` sends the same query as a dashboard panel.
//!
//! **The question is a panel's.** It is a query kind and that kind's fields, as a panel's
//! `queries` entry writes them (`app-series name=… fn=rate by=label.route 'where=…'`), or one
//! query's JSON from `--query FILE`. The fields are typed by the kind's schema, as the server
//! publishes it (`GET /v1/schema/queries`): a list (`by`, `agg`, `where`, `or`) is given once a
//! value and kept in order, a number is read as one, a workload is `AUTHORITY,KIND,NAMESPACE,NAME`
//! and the rest is text. The query is then checked as a dashboard holds it, by the server's own
//! check (`POST /v1/check/dashboard`, a one-panel document holding it, against the project at its
//! version), so a query `ask` takes is one a dashboard can hold; each problem is said at its
//! pointer in the query. The request is built by the kind's binding with
//! `infr_server::schema::request_of`, the function that check uses.
//!
//! **The time is the page's** (`ops::window`): `--last`, a held address (`--at`), or
//! `--from/--to`, with the page's step for the range (`step_of`, as `ui/src/time.ts` has it). It
//! is asked as a panel that does not draw over time, a table's or a stat's: a log-stats query
//! answers over the whole range; an app series is stepped, as its route needs.
//!
//! **The answer is read as the page reads it.** A series is its value at V, read by
//! `infr_server::figures::read` as a figure of that series alone, with its least and greatest
//! over the range, and for `increase` read a step at a time what the steps inside the range add
//! to, only when each has a value; groups are a table, each cell a figure of that group alone;
//! lines and traces are rows. What an answer says of itself is said in words, never as a zero or
//! an empty table: streams refused, an answer cut (at the server's bound or the query's limit),
//! lines past the page read, lines left out of an aggregate, rows before the server's retention.
//! Any of those, or a reading that lacks a value (one read incomplete, a total withheld, a trace
//! whose root has no duration), makes the answer not whole: it is printed, with status 1. A whole
//! answer that holds nothing is an answer: `empty`, said in the window and K asked, status 0.
//!
//! **`--json`** gives `{ project, kind, query, request, window, answer, read, said, complete, empty }`:
//! the server's answer whole, the request sent, and the reading. `-v` prints the request on
//! standard error, the path alone: no header is ever printed.

use std::collections::BTreeMap;

use infr_server::figures::{self, Figure, Reduce, Source};
use infr_server::schema::{Binding, Page};
use serde_json::{Map, Value, json};

use crate::client::{self, Client, Exit, Problem, Refusal};
use crate::ops::{self, Args, Window};
use crate::out::Text;
use crate::read::{columns, count, number, utc};

// ---- The page's step. ----

/// The clean lengths a step is, in seconds: `ui/src/time.ts`'s `NICE_S`.
const NICE_S: [u64; 17] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200];
const SECOND: u64 = 1_000_000_000;

/// The step V moves by and a chart is read in, in nanoseconds: the shortest clean length of which
/// 240 cover the range, else whole seconds, rounded up (`ui/src/time.ts`'s `stepOf`).
pub fn step_of(length_ns: u64) -> u64 {
    if let Some(s) = NICE_S.iter().find(|s| 240 * **s * SECOND >= length_ns) {
        return s * SECOND;
    }
    let most = 240 * SECOND;
    length_ns.div_ceil(most) * SECOND
}

/// What the page gives every question of a frame: its range, V, K, step, and the project at its
/// version. `over_time` is whether the panel draws over time.
pub fn page_of(w: &Window, project: &str, project_version: Option<u64>, over_time: bool) -> Page {
    Page { from: w.from, to: w.to, v: w.v, k: w.k, step_s: Some(step_of(w.to - w.from) as f64 / 1e9), over_time, project: Some(project.to_string()), project_version }
}

// ---- The kinds, as the server publishes them. ----

/// Each query kind the server reads, its schema with its `x-binding`: `GET /v1/schema/queries`,
/// of the dashboard schema `version` (`infrensic.dashboard/1`), or its newest.
pub fn kinds(c: &Client, version: Option<&str>) -> Result<Map<String, Value>, Refusal> {
    let query: Vec<(&str, &str)> = version.map(|v| vec![("version", v)]).unwrap_or_default();
    match c.get_json(&client::path(&["v1", "schema", "queries"], &query))? {
        Value::Object(o) => Ok(o),
        _ => Err(Refusal::new(Exit::Refused, "the server's /v1/schema/queries is not an object of query kinds")),
    }
}

/// A kind's binding, or a refusal that names the kinds there are.
pub fn binding_of(kinds: &Map<String, Value>, kind: &str) -> Result<Binding, Refusal> {
    let Some(schema) = kinds.get(kind) else {
        return Err(Refusal::usage(format!("no query kind is named {kind}: the kinds are {}", kinds.keys().cloned().collect::<Vec<_>>().join(", "))));
    };
    serde_json::from_value(schema["x-binding"].clone()).map_err(|e| Refusal::new(Exit::Refused, format!("the server's binding of {kind} is not one infr reads: {e}")))
}

/// The dashboard schema a kind's schema file is of, by its `$id`
/// (`…/schema/dashboard/1/queries/app-series.schema.json` is `infrensic.dashboard/1`).
fn schema_of(kind_schema: &Value) -> String {
    let id = kind_schema["$id"].as_str().unwrap_or("");
    id.split("/schema/dashboard/").nth(1).and_then(|rest| rest.split('/').next()).filter(|n| n.parse::<u64>().is_ok()).map_or_else(|| "infrensic.dashboard/1".to_string(), |n| format!("infrensic.dashboard/{n}"))
}

// ---- A query from its fields. ----

/// What a field's value is, by its schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    List,
    Number,
    Workload,
    Text,
}

fn shape_of(prop: &Value) -> Shape {
    let r = prop["$ref"].as_str().unwrap_or("");
    let t = prop["type"].as_str().unwrap_or("");
    if t == "array" || r.ends_with("/conditions") {
        Shape::List
    } else if t == "number" || t == "integer" || r.ends_with("/number") || r.ends_with("/integer") {
        Shape::Number
    } else if r.ends_with("/workload") {
        Shape::Workload
    } else {
        Shape::Text
    }
}

/// What the page gives every question, which a query never names.
const PAGE_FIELDS: [&str; 9] = ["from", "to", "at", "k", "step_s", "members_at", "cursor", "project", "project_version"];

/// One query, as a panel writes it, from its kind and its `FIELD=VALUE` words, each typed by the
/// kind's schema. A list's values keep their order; any other field is given once.
pub fn query_of_words(kind: &str, words: &[&str], schema: &Value) -> Result<Value, Refusal> {
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    let names = || props.keys().cloned().collect::<Vec<_>>().join(", ");
    let mut q = Map::new();
    q.insert("kind".into(), json!(kind));
    for word in words {
        let Some((field, value)) = word.split_once('=') else {
            return Err(Refusal::usage(format!("a field is FIELD=VALUE, such as fn=rate, not {word}")));
        };
        if field == "kind" {
            return Err(Refusal::usage(format!("the kind is the first word, {kind}: give it once")));
        }
        if PAGE_FIELDS.contains(&field) {
            return Err(Refusal::usage(format!("{field} is the page's, never a query's: the time comes from --last, --at or --from and --to, and the project from --project")));
        }
        if field == "id" {
            q.insert("id".into(), json!(value));
            continue;
        }
        let Some(prop) = props.get(field) else {
            return Err(Refusal::usage(format!("{kind} has no field {field}: its fields are {}", names())));
        };
        let shape = shape_of(prop);
        let typed = match shape {
            Shape::List => json!(value),
            Shape::Text => json!(value),
            Shape::Number => match value.parse::<i64>() {
                Ok(n) => json!(n),
                Err(_) => match value.parse::<f64>() {
                    Ok(x) if x.is_finite() => json!(x),
                    _ if value.starts_with('$') => return Err(Refusal::usage(format!("infr ask puts in no variable: give {field} its value, not {value}"))),
                    _ => return Err(Refusal::usage(format!("{field} takes a number, not {value}"))),
                },
            },
            Shape::Workload => workload_of(field, value)?,
        };
        match (shape, q.get_mut(field)) {
            (Shape::List, Some(Value::Array(items))) => items.push(typed),
            (Shape::List, _) => _ = q.insert(field.into(), json!([typed])),
            (_, Some(_)) => return Err(Refusal::usage(format!("{field} is given twice: it takes one value"))),
            (_, None) => _ = q.insert(field.into(), typed),
        }
    }
    Ok(Value::Object(q))
}

/// A workload as a field gives it: `AUTHORITY,KIND,NAMESPACE,NAME`, or its JSON object.
fn workload_of(field: &str, value: &str) -> Result<Value, Refusal> {
    if value.trim_start().starts_with('{') {
        return serde_json::from_str(value).map_err(|e| Refusal::usage(format!("{field} is not a JSON object: {e}")));
    }
    match value.split(',').collect::<Vec<_>>().as_slice() {
        [authority, kind, namespace, name] => Ok(json!({ "authority": authority, "kind": kind, "namespace": namespace, "name": name })),
        _ => Err(Refusal::usage(format!("{field} is AUTHORITY,KIND,NAMESPACE,NAME, such as {field}=cluster:lab,K8s,orchard,backend, not {value}"))),
    }
}

/// One query's JSON, as `--query FILE` gives it: an object with its kind.
pub fn query_of_text(text: &str, file: Option<&str>) -> Result<Value, Refusal> {
    let from = file.map(|f| format!(" in {f}")).unwrap_or_default();
    let q: Value = serde_json::from_str(text).map_err(|e| Refusal::usage(format!("the query{from} is not JSON: {e}")))?;
    if !q["kind"].is_string() {
        return Err(Refusal::usage(format!("the query{from} is a JSON object with its kind, as a panel's queries entry is: {{\"kind\": \"app-series\", \"name\": …}}")));
    }
    Ok(q)
}

/// The id a query is held by in the one-panel document of the check.
const ASKED: &str = "asked";

/// The query checked as a dashboard holds it: the server's own check of a one-panel document,
/// against the project at its version, or its current one. Its problems are said at their
/// pointers in the query. Answers the version of the project it was checked against.
pub fn check_query(c: &Client, project: &str, project_version: Option<u64>, schema: &str, query: &Value) -> Result<Option<u64>, Refusal> {
    let mut q = query.clone();
    if q.get("id").is_none() {
        q["id"] = json!(ASKED);
    }
    let doc = json!({ "schema": schema, "title": "infr ask", "project": project,
        "panels": [{ "id": "ask", "type": "html", "title": "infr ask", "grid": { "x": 0, "y": 0, "w": 24, "h": 4 }, "options": { "html": "" }, "queries": [q] }] });
    let pv = project_version.map(|v| v.to_string());
    let mut params = vec![("project", project)];
    if let Some(v) = &pv {
        params.push(("project_version", v));
    }
    let answer = c.send("POST", &client::path(&["v1", "check", "dashboard"], &params), &[("content-type", "application/json")], Some(doc.to_string().as_bytes()))?;
    if answer.status != 422 {
        return Ok(answer.ok()?.json()?["project_version"].as_u64().or(project_version));
    }
    let r = Refusal::from_answer(&answer);
    let problems: Vec<Problem> = r.problems.iter().map(|p| Problem { at: p.at.strip_prefix("/panels/0/queries/0").map(|rest| if rest.is_empty() { "/".to_string() } else { rest.to_string() }).unwrap_or_else(|| p.at.clone()), why: p.why.clone() }).collect();
    let error = format!("the query is not one a dashboard can hold: {}, each said at its JSON pointer in the query", count(problems.len() as u64, "problem", "problems"));
    let body = json!({ "error": error, "problems": problems });
    Err(Refusal { exit: Exit::NotTaken, http: Some(422), error, problems, body: Some(Box::new(body)), answer: None })
}

// ---- What an answer says of itself. ----

/// A whole number from a value, as an answer gives it.
fn u64_of(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// What an answer says of itself, in words, and whether it is whole: streams refused, a list cut
/// (at the query's own limit, a list is the first of more, and whole), lines left out of an
/// aggregate, rows before the server's retention; and, whole, lines past this page and a trace
/// whose root was never received.
pub fn said_of(kind: &str, query: &Value, json: &Value) -> (bool, Vec<String>) {
    said_as(kind, query, json, false)
}

/// As `said_of`, for a list a panel draws (`drawn`): as the page draws one, lines left out of an
/// aggregate are said beside its bars and lines, which are still drawn, and rows before retention
/// cut only the series and counts that would have held them, not a list of lines or traces.
pub fn said_as(kind: &str, query: &Value, json: &Value, drawn: bool) -> (bool, Vec<String>) {
    let mut whole = true;
    let mut said = Vec::new();
    if let Some(refused) = json["refused"].as_array().filter(|r| !r.is_empty()) {
        whole = false;
        let why = refused[0]["why"].as_str().unwrap_or("no reason given");
        said.push(if refused.len() == 1 { format!("a stream of the answer was refused: {why}") } else { format!("{} streams of the answer were refused, the first because {why}", refused.len()) });
    }
    if json["truncated"] == true {
        let what = match kind {
            "log-stats" => "groups",
            "traces" => "traces",
            "app-logs" => "lines",
            _ => "values",
        };
        match query["limit"].as_u64() {
            // A panel draws the first of more, as asked; an answer asked of it is cut by it.
            Some(n) if drawn => said.push(format!("the first {n} {what}, as the query asks: more were found")),
            Some(n) => {
                whole = false;
                said.push(format!("the first {n} {what}, at the query's limit: more were found, and are not in this answer"));
            }
            None => {
                whole = false;
                said.push(format!("the answer was cut at the server's bound: more {what} were found than it gives"));
            }
        }
    }
    if let (Some(held), Some(from)) = (u64_of(&json["available_from"]), u64_of(&json["from"]))
        && held > from
    {
        whole &= drawn && !matches!(kind, "app-series" | "log-stats");
        said.push(format!("rows before {} are past the server's retention: what the range held before then is gone", utc(held)));
    }
    if kind == "log-stats" {
        let mut left: BTreeMap<String, u64> = BTreeMap::new();
        for g in json["groups"].as_array().map(Vec::as_slice).unwrap_or_default() {
            for (agg, n) in g["left_out"].as_object().into_iter().flatten() {
                *left.entry(agg.clone()).or_default() += n.as_u64().unwrap_or(0);
            }
        }
        for (agg, n) in left.into_iter().filter(|(_, n)| *n > 0) {
            whole &= drawn;
            said.push(format!("{} left out of {agg}: their field was not a number, so it is of fewer lines", count(n, "line", "lines")));
        }
    }
    if kind == "app-logs" && !json["cursor"].is_null() && json.get("cursor").is_some() {
        let n = json["lines"].as_array().map_or(0, Vec::len) as u64;
        whole &= drawn;
        said.push(format!("more lines than these {n}: the next page is not read"));
    }
    if kind == "trace" && json["missing_root"] == true {
        whole &= drawn;
        said.push("the trace's root span was never received, so how long it took is not known".into());
    }
    (whole, said)
}

// ---- Reading an answer as the page reads it. ----

/// A figure of one query, `a`, with its field and reduction.
fn figure_of(field: Option<&str>, reduce: Option<Reduce>) -> Figure {
    Figure { value: Source::Query { query: "a".into(), reduce, field: field.map(str::to_string) }, unit: None, slow_above: None, failing_above: None, label: None, tone: None, per_second: None }
}

/// A reading as an answer holds it: `{ value, state, incomplete, why }`.
pub fn reading_json(r: &figures::Reading) -> Value {
    serde_json::to_value(r).unwrap_or(Value::Null)
}

/// An answer of one query read as a figure at V: `field` names a log aggregate or a workload's or
/// host's series; `reduce` how several become one.
pub fn read_at(kind: &str, func: Option<&str>, json: &Value, field: Option<&str>, reduce: Option<Reduce>, v: u64) -> figures::Reading {
    let answers = BTreeMap::from([("a".to_string(), figures::Answer { kind, func, json })]);
    figures::read(&figure_of(field, reduce), &answers, v)
}

/// An answer with only one of its series, or groups, or charts.
fn only(json: &Value, key: &str, one: &Value) -> Value {
    let mut out = json.clone();
    out[key] = json!([one]);
    out
}

/// The label set of a series or a group, as `k=v k=v`, or what it is when it has none.
pub fn labels_text(labels: &Value, none: &str) -> String {
    let all: Vec<String> = labels.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect();
    if all.is_empty() { none.to_string() } else { all.join(" ") }
}

/// What a series' increases add to over the range asked, or why they do not: each step's value is
/// the increase over the step before it, `(t - step, t]` (`api.rs`'s `app_series`, the window
/// the step), so the step at `from`, whose interval is before the range, is not of it; the steps
/// after it are, to `to`. The total is theirs only when every one has a value and they reach `to`.
fn in_all(json: &Value, values: &[Value]) -> Result<(f64, usize), String> {
    let (Some(from), Some(to), Some(step)) = (json["from"].as_u64(), json["to"].as_u64(), json["step_s"].as_f64()) else { return Err("no total: the answer does not say its range and step".into()) };
    let step_ns = (step * 1e9).round() as u64;
    let times: Vec<Option<u64>> = json["steps"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(Value::as_u64).collect();
    let inside: Vec<usize> = (0..values.len()).filter(|i| times.get(*i).copied().flatten().is_some_and(|t| t >= from.saturating_add(step_ns) && t <= to)).collect();
    let Some(last) = inside.last().and_then(|i| times[*i]) else { return Err("no total: no step of the answer is inside the range asked".into()) };
    let missing: Vec<usize> = inside.iter().copied().filter(|i| !values[*i].is_number()).collect();
    if let Some(first) = missing.first() {
        let at = times[*first].map_or_else(|| "a step of no time".to_string(), utc);
        return Err(format!("no total: {} of the {} steps inside the range {} no value, the first at {at}", missing.len(), inside.len(), if missing.len() == 1 { "has" } else { "have" }));
    }
    if last < to {
        return Err(format!("no total: the steps end at {}, before the range's end at {}", utc(last), utc(to)));
    }
    Ok((inside.iter().filter_map(|i| values[*i].as_f64()).sum(), inside.len()))
}

/// The series of an app-series answer, each read at V alone, with its least and greatest over the
/// range, and, for an increase read a step at a time, what its steps add to (`in_all`, with the
/// steps it adds in `steps_added`), or why there is no total (`in_all_why`).
pub fn series_read(func: Option<&str>, query: &Value, json: &Value, v: u64) -> Vec<Value> {
    let step = json["step_s"].as_f64();
    let window = query["window_s"].as_f64();
    let adds_up = func == Some("increase") && (window.is_none() || window == step);
    json["series"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|s| {
        let raw = s["values"].as_array().map(Vec::as_slice).unwrap_or_default();
        let values: Vec<f64> = raw.iter().filter_map(Value::as_f64).collect();
        let at_v = if func == Some("bucket_rate") { Value::Null } else { reading_json(&read_at("app-series", func, &only(json, "series", s), None, Some(Reduce::One), v)) };
        let least = values.iter().copied().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
        let greatest = values.iter().copied().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
        let total = adds_up.then(|| in_all(json, raw));
        json!({ "labels": s["labels"], "at_v": at_v, "least": least, "greatest": greatest, "points": values.len(),
            "in_all": total.as_ref().and_then(|t| t.as_ref().ok()).map(|(sum, _)| *sum),
            "steps_added": total.as_ref().and_then(|t| t.as_ref().ok()).map(|(_, n)| *n),
            "in_all_why": total.as_ref().and_then(|t| t.as_ref().err()).cloned() })
    }).collect()
}

/// The groups of a log-stats answer: each aggregate of each group read alone, over the range or
/// in V's bucket.
pub fn groups_read(json: &Value, v: u64) -> (Vec<String>, Vec<Value>) {
    let aggs: Vec<String> = json["aggs"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string).collect();
    let groups = json["groups"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|g| {
        let one = only(json, "groups", g);
        let cells: Map<String, Value> = aggs.iter().map(|agg| (agg.clone(), reading_json(&read_at("log-stats", None, &one, Some(agg), Some(Reduce::One), v)))).collect();
        json!({ "by": g["by"], "values": cells })
    }).collect();
    (aggs, groups)
}

/// What a whole answer comes to at V, where its parts add: the series of a rate or an increase,
/// the groups' count. Null where they do not add, or there is one.
fn total_of(kind: &str, func: Option<&str>, json: &Value, v: u64) -> Value {
    match kind {
        "app-series" if matches!(func.unwrap_or("rate"), "rate" | "increase" | "count_rate") && json["series"].as_array().is_some_and(|s| s.len() > 1) => reading_json(&read_at(kind, func, json, None, None, v)),
        "log-stats" if json["aggs"].as_array().is_some_and(|a| a.iter().any(|x| x == "count")) && json["groups"].as_array().is_some_and(|g| g.len() > 1) => reading_json(&read_at(kind, None, json, Some("count"), None, v)),
        _ => Value::Null,
    }
}

/// The series names a workload's or a host's answer holds.
fn fields_of(kind: &str, json: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |series: &Value| {
        for k in series.as_object().into_iter().flatten().map(|(k, _)| k) {
            if !out.contains(k) {
                out.push(k.clone());
            }
        }
    };
    if kind == "host-metrics" {
        add(&json["series"]);
    } else {
        for c in json["charts"].as_array().map(Vec::as_slice).unwrap_or_default() {
            for i in c["incarnations"].as_array().map(Vec::as_slice).unwrap_or_default() {
                add(&i["series"]);
            }
        }
    }
    out
}

/// The reading of an answer, by its kind: `{ shape, … }`.
pub fn read_answer(kind: &str, query: &Value, json: &Value, v: u64) -> Value {
    let func = query["fn"].as_str();
    let list = |key: &str| json[key].as_array().cloned().unwrap_or_default();
    match kind {
        "app-series" => json!({ "shape": "series", "fn": func.unwrap_or("rate"), "series": series_read(func, query, json, v), "total": total_of(kind, func, json, v) }),
        "log-stats" => {
            let (aggs, groups) = groups_read(json, v);
            json!({ "shape": "groups", "stepped": !json["step_s"].is_null(), "aggs": aggs, "groups": groups, "total": total_of(kind, None, json, v) })
        }
        "app-logs" => json!({ "shape": "lines", "lines": list("lines").len() }),
        "traces" => json!({ "shape": "traces", "traces": list("traces").len() }),
        "trace" => json!({ "shape": "spans", "spans": list("spans").len() }),
        "label-values" | "log-values" => json!({ "shape": "values", "values": list("values").len() }),
        "sources" => json!({ "shape": "sources", "sources": list("sources").len() }),
        "map" => json!({ "shape": "map", "parts": list("parts").len(), "edges": json["graph"]["edges"].as_array().map_or(0, Vec::len) }),
        "workload-metrics" | "host-metrics" => {
            let fields: Map<String, Value> = fields_of(kind, json).into_iter().map(|f| {
                let r = read_at(kind, None, json, Some(&f), None, v);
                (f, reading_json(&r))
            }).collect();
            json!({ "shape": "charts", "charts": list("charts").len(), "at_v": fields })
        }
        _ => json!({ "shape": "json" }),
    }
}

/// What the reading made from an answer lacks, in words: a value it could not read whole (a
/// reading marked incomplete), a total withheld, a trace's root with no duration. Each makes the
/// answer not whole. `whole` is whether the answer itself said it was: then what its reading
/// lacks is the reading's own, and said; else the answer's words already say why.
pub fn gaps_of(read: &Value, answer: &Value, whole: bool) -> Vec<String> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut gaps = Vec::new();
    let short = |r: &Value| whole && r["incomplete"] == true;
    match read["shape"].as_str() {
        Some("series") => {
            for s in list(&read["series"]) {
                let name = labels_text(&s["labels"], "the series");
                if short(&s["at_v"]) {
                    gaps.push(format!("{name}: no value at V: {}", s["at_v"]["why"].as_str().unwrap_or("its reading is not whole")));
                }
                if let Some(why) = s["in_all_why"].as_str() {
                    gaps.push(format!("{name}: {why}"));
                }
            }
        }
        Some("groups") => {
            for g in list(&read["groups"]) {
                for (agg, cell) in g["values"].as_object().into_iter().flatten().filter(|(_, c)| short(c)) {
                    gaps.push(format!("{} {agg}: {}", labels_text(&g["by"], "(all lines)"), cell["why"].as_str().unwrap_or("its reading is not whole")));
                }
            }
        }
        Some("charts") => {
            for (field, r) in read["at_v"].as_object().into_iter().flatten().filter(|(_, r)| short(r)) {
                gaps.push(format!("{field}: {}", r["why"].as_str().unwrap_or("its reading is not whole")));
            }
        }
        Some("traces") => {
            for t in list(&answer["traces"]).iter().filter(|t| u64_of(&t["root_duration_ns"]).is_none()) {
                let why = if t["missing_root"] == true { "its root span was never received" } else { "the server gave none" };
                gaps.push(format!("trace {}: how long it took is not known: {why}", t["trace_id"].as_str().unwrap_or("")));
            }
        }
        _ => {}
    }
    if gaps.len() > 5 {
        let more = gaps.len() - 4;
        gaps.truncate(4);
        gaps.push(format!("and {more} more like these (--json has each)"));
    }
    gaps
}

/// Whether a reading holds nothing: no series, group, line, trace, span, value, source or part.
pub fn empty_of(read: &Value) -> bool {
    let none = |key: &str| read[key].as_array().is_some_and(Vec::is_empty) || read[key].as_u64() == Some(0);
    match read["shape"].as_str() {
        Some("series") => none("series"),
        Some("groups") => none("groups"),
        Some("lines") => none("lines"),
        Some("traces") => none("traces"),
        Some("spans") => none("spans"),
        Some("values") => none("values"),
        Some("sources") => none("sources"),
        Some("map") => none("parts"),
        Some("charts") => read["at_v"].as_object().is_some_and(Map::is_empty),
        _ => false,
    }
}

// ---- The operation. ----

/// Args: `project`, and `kind` with `fields` (each `FIELD=VALUE`) or `query` (one query's JSON
/// text, with `file`), `verbose`; the times. Answers `{ project, kind, query, request, window,
/// answer, read, said, complete, verbose }`; an answer that is not whole is the same answer with
/// status 1.
pub fn ask(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let project = a.str("project")?;
    // One form of the question: a query given whole leaves nothing to fields, which are never dropped.
    let fields_given = a.get("fields").is_some();
    let query = match (a.opt_str("query")?, a.opt_str("kind")?) {
        (Some(_), Some(_)) => return Err(Refusal::usage("give KIND and its fields, or --query FILE, not both")),
        (Some(_), None) if fields_given => return Err(Refusal::usage("give a query whole (query), or its kind and its fields (kind and fields), not both: fields are never left out of a query")),
        (Some(text), None) => Some(query_of_text(text, a.opt_str("file")?)?),
        (None, Some(_)) => None,
        (None, None) => return Err(Refusal::usage("give KIND and its fields, such as infr ask app-series name=NAME fn=rate --project P, or --query FILE")),
    };
    let kinds = kinds(c, None)?;
    let query = match query {
        Some(q) => q,
        None => {
            let kind = a.str("kind")?;
            let schema = kinds.get(kind).ok_or_else(|| binding_of(&kinds, kind).err().unwrap_or_else(|| Refusal::usage(format!("no query kind {kind}"))))?;
            query_of_words(kind, &a.strs("fields")?, schema)?
        }
    };
    let kind = query["kind"].as_str().unwrap_or("").to_string();
    let binding = binding_of(&kinds, &kind)?;
    let w = ops::window(c, a, project)?;
    let pv = check_query(c, project, w.project_version, &schema_of(&kinds[&kind]), &query)?;
    let page = page_of(&w, project, pv, false);
    let request = infr_server::schema::request_of(&binding, &query, &page).map_err(|why| Refusal::new(Exit::NotTaken, format!("the query is not asked: {why}")))?;
    let answer = c.get_json(&request)?;
    // Whole only when the answer says so and the reading made from it holds what was asked.
    let (whole, mut said) = said_of(&kind, &query, &answer);
    let read = read_answer(&kind, &query, &answer, w.v);
    let gaps = gaps_of(&read, &answer, whole);
    let complete = whole && gaps.is_empty();
    said.extend(gaps);
    // A whole answer of nothing is an answer: it is said, with status 0.
    let empty = empty_of(&read);
    let v = json!({
        "project": project, "kind": kind, "query": query, "request": request,
        "window": { "from": w.from, "to": w.to, "v": w.v, "k": w.k, "link_k": w.link_k, "step_s": page.step_s, "project_version": pv },
        "answer": answer, "read": read, "said": said, "complete": complete, "empty": empty, "verbose": a.flag("verbose")?,
    });
    if complete { Ok(v) } else { Err(Refusal::with_answer(Exit::NotTaken, "the answer is not whole", v)) }
}

// ---- The text. ----

/// A time as UTC to the millisecond: `2026-11-27 16:32:08.512 UTC`.
pub fn utc_ms(ns: u64) -> String {
    let whole = utc(ns);
    format!("{}.{:03} UTC", whole.trim_end_matches(" UTC"), ns / 1_000_000 % 1000)
}

/// A length of time in words: `43 ms`, `1.564 s`.
pub fn took(ns: u64) -> String {
    if ns < 1_000_000_000 { format!("{} ms", number(ns as f64 / 1e6)) } else { format!("{} s", number(ns as f64 / 1e9)) }
}

/// A reading in words: its value, or that it has none and why.
pub fn reading_text(r: &Value) -> String {
    match r["value"].as_f64() {
        Some(x) => number(x),
        None => format!("no value: {}", r["why"].as_str().unwrap_or("none was read")),
    }
}

/// Text cut to `most` characters, with `…` where it was cut.
fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most { text.to_string() } else { format!("{}…", text.chars().take(most - 1).collect::<String>()) }
}

/// The answer's own words: what is not whole first, as discover says it; the rest after.
fn said_text(v: &Value) -> (String, String) {
    let said: Vec<&str> = v["said"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).collect();
    if v["complete"] == false {
        let mut head = "NOT WHOLE: what follows is only what was answered, because\n".to_string();
        for s in &said {
            head.push_str(&format!("  {s}\n"));
        }
        head.push('\n');
        (head, String::new())
    } else {
        (String::new(), said.iter().map(|s| format!("note: {s}\n")).collect())
    }
}

/// A time, or that it was not given: never a zero read as 1970.
fn time_or(v: &Value) -> String {
    u64_of(v).map_or_else(|| "no time".to_string(), utc_ms)
}

/// A length of time, or that it was not given: never 0 ms.
fn took_or(v: &Value) -> String {
    u64_of(v).map_or_else(|| "no duration".to_string(), took)
}

/// The rows of an answer, as text: series, groups, lines, traces, spans, values, sources, parts.
/// `within` is where nothing was found, as an empty answer says it: `from … to … at K 7`. A value
/// the answer does not give is said so, never written as a zero.
pub fn body_text(kind: &str, answer: &Value, read: &Value, within: &str) -> String {
    let list = |key: &str| answer[key].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    match read["shape"].as_str() {
        Some("series") => {
            let series = read["series"].as_array().cloned().unwrap_or_default();
            if series.is_empty() {
                return format!("no series: nothing this query names was found {within}\n");
            }
            let adds = series.iter().any(|s| !s["in_all"].is_null() || !s["in_all_why"].is_null());
            out.push_str(&format!("{}, each at V, and its least and greatest over the range{}:\n", count(series.len() as u64, "series", "series"), if adds { ", and what its steps add to" } else { "" }));
            let rows: Vec<Vec<String>> = series.iter().map(|s| {
                let at = if s["at_v"].is_null() { "a bucket a series: see --json".to_string() } else { format!("at V {}", reading_text(&s["at_v"])) };
                let mut row = vec![format!("  {}", labels_text(&s["labels"], "(one series)")), at];
                match (s["least"].as_f64(), s["greatest"].as_f64()) {
                    (Some(l), Some(g)) => row.extend([format!("least {}", number(l)), format!("greatest {}", number(g))]),
                    _ => row.push("no value in the range".into()),
                }
                match (s["in_all"].as_f64(), s["in_all_why"].is_string()) {
                    (Some(n), _) => row.push(format!("in all {} over {}", number(n), count(s["steps_added"].as_u64().unwrap_or(0), "step", "steps"))),
                    (None, true) => row.push("no total in all: a step has no value".into()),
                    (None, false) => {}
                }
                row
            }).collect();
            out.push_str(&columns(&rows));
            if !read["total"].is_null() {
                out.push_str(&format!("all {} at V: {}\n", series.len(), reading_text(&read["total"])));
            }
        }
        Some("groups") => {
            let groups = read["groups"].as_array().cloned().unwrap_or_default();
            let aggs: Vec<String> = read["aggs"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string).collect();
            let when = if read["stepped"] == true { "in V's bucket" } else { "over the range" };
            if groups.is_empty() {
                return format!("no group: no line matched {within}\n");
            }
            let keys: Vec<String> = groups.iter().flat_map(|g| g["by"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default()).fold(Vec::new(), |mut all, k| {
                if !all.contains(&k) {
                    all.push(k);
                }
                all
            });
            out.push_str(&format!("{} {when}:\n", count(groups.len() as u64, "group", "groups")));
            let mut rows = vec![keys.iter().chain(aggs.iter()).cloned().collect::<Vec<_>>()];
            if keys.is_empty() {
                rows[0].insert(0, String::new());
            }
            for g in &groups {
                let mut row: Vec<String> = keys.iter().map(|k| g["by"][k].as_str().map_or_else(|| g["by"][k].to_string(), str::to_string)).collect();
                if keys.is_empty() {
                    row.push("(all lines)".into());
                }
                row.extend(aggs.iter().map(|a| reading_text(&g["values"][a])));
                rows.push(row);
            }
            let mut text = columns(&rows);
            text = text.lines().map(|l| format!("  {l}\n")).collect();
            out.push_str(&text);
            if !read["total"].is_null() {
                out.push_str(&format!("all {}: count {}\n", groups.len(), reading_text(&read["total"])));
            }
        }
        Some("lines") => {
            let lines = list("lines");
            if lines.is_empty() {
                return format!("no line {within}\n");
            }
            out.push_str(&format!("{}:\n", count(lines.len() as u64, "line", "lines")));
            // A line's body comes scrubbed of every secret infr knows (`out.rs` scrubs the value
            // before any text form is made of it), so it is cut after, never before.
            let rows: Vec<Vec<String>> = lines.iter().map(|l| vec![format!("  {}", time_or(&l["time_ns"])), l["severity"].as_str().unwrap_or("").to_string(), l["service"].as_str().unwrap_or("").to_string(), cut(l["body"].as_str().unwrap_or(""), 120)]).collect();
            out.push_str(&columns(&rows));
        }
        Some("traces") => {
            let traces = list("traces");
            if traces.is_empty() {
                return format!("no trace {within}\n");
            }
            out.push_str(&format!("{}:\n", count(traces.len() as u64, "trace", "traces")));
            let mut rows = vec![["  TRACE", "STARTED", "ROOT", "TOOK", "SPANS", "ERRORS"].map(String::from).to_vec()];
            rows.extend(traces.iter().map(|t| {
                let root = if t["missing_root"] == true { "(its root was never received)".to_string() } else { format!("{} {}", t["root_service"].as_str().unwrap_or(""), t["root_name"].as_str().unwrap_or("")) };
                vec![format!("  {}", t["trace_id"].as_str().unwrap_or("")), time_or(&t["start_ns"]), root, took_or(&t["root_duration_ns"]), t["spans"].to_string(), t["errors"].to_string()]
            }));
            out.push_str(&columns(&rows));
        }
        Some("spans") => {
            let spans = list("spans");
            if spans.is_empty() {
                return "no span of this trace is held\n".into();
            }
            let start = spans.iter().filter_map(|s| u64_of(&s["start_ns"])).min().unwrap_or(0);
            out.push_str(&format!("{} of trace {}, from {}:\n", count(spans.len() as u64, "span", "spans"), answer["trace_id"].as_str().unwrap_or(""), utc_ms(start)));
            let mut rows = vec![["  SPAN", "SERVICE", "AFTER", "TOOK", "STATUS"].map(String::from).to_vec()];
            rows.extend(spans.iter().map(|s| vec![format!("  {}", s["name"].as_str().unwrap_or("")), s["service"].as_str().unwrap_or("").to_string(), u64_of(&s["start_ns"]).map_or_else(|| "no time".to_string(), |t| took(t.saturating_sub(start))), took_or(&s["duration_ns"]), s["status"].as_str().unwrap_or("").to_string()]));
            out.push_str(&columns(&rows));
        }
        Some("values") => {
            let values = list("values");
            if values.is_empty() {
                return format!("no value {within}\n");
            }
            let (key, one, many) = if kind == "log-values" { ("count", "line", "lines") } else { ("streams", "stream", "streams") };
            out.push_str(&format!("{}:\n", count(values.len() as u64, "value", "values")));
            let rows: Vec<Vec<String>> = values.iter().map(|x| vec![format!("  {}", x["value"].as_str().unwrap_or("")), x[key].as_u64().map_or_else(|| format!("{many} not counted"), |n| count(n, one, many))]).collect();
            out.push_str(&columns(&rows));
        }
        Some("sources") => {
            let sources = list("sources");
            if sources.is_empty() {
                return format!("no source sent {within}\n");
            }
            out.push_str(&format!("{}:\n", count(sources.len() as u64, "source", "sources")));
            let rows: Vec<Vec<String>> = sources.iter().map(|s| {
                let src = &s["source"];
                let signals: Vec<&str> = src["signals"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).collect();
                vec![format!("  {}", src["service"].as_str().unwrap_or("")), format!("from {}", src["sender"].as_str().unwrap_or("")), s["part"].as_str().map_or_else(|| "no part".to_string(), |p| format!("part {p}")), signals.join(", "), src["rows"].as_u64().map_or_else(|| "rows not counted".to_string(), |n| count(n, "row", "rows"))]
            }).collect();
            out.push_str(&columns(&rows));
        }
        Some("map") => {
            let parts = list("parts");
            out.push_str(&format!("{} at V, {} on the map:\n", count(parts.len() as u64, "part", "parts"), count(read["edges"].as_u64().unwrap_or(0), "edge", "edges")));
            let rows: Vec<Vec<String>> = parts.iter().map(|p| vec![format!("  {}", p["id"].as_str().unwrap_or("")), p["is"].as_str().unwrap_or("").to_string(), p["state"].as_str().unwrap_or("no state").to_string(), format!("edges {}", p["edges"].as_str().unwrap_or(""))]).collect();
            out.push_str(&columns(&rows));
        }
        Some("charts") => {
            let at = read["at_v"].as_object().cloned().unwrap_or_default();
            if at.is_empty() {
                return format!("no series in this answer {within}\n");
            }
            out.push_str(&format!("{} at V:\n", count(at.len() as u64, "series", "series")));
            let rows: Vec<Vec<String>> = at.iter().map(|(f, r)| vec![format!("  {f}"), reading_text(r)]).collect();
            out.push_str(&columns(&rows));
        }
        _ => out.push_str(&crate::out::json_text(answer)),
    }
    out
}

/// For a person: what is not whole first; the question and its frame; the answer's rows; its
/// notes. With `-v`, the request on standard error.
pub fn ask_text(v: &Value) -> Text {
    let (head, notes) = said_text(v);
    let w = &v["window"];
    let pv = w["project_version"].as_u64().map(|n| format!(" at version {n}")).unwrap_or_default();
    let step = w["step_s"].as_f64().map(|s| format!(", a step of {} s", number(s))).unwrap_or_default();
    let mut out = head;
    out.push_str(&format!("{} of {}{pv}: from {} to {}, V {}, K {}{step}\n", crate::discover::ask_words(&v["query"]), v["project"].as_str().unwrap_or(""), utc(w["from"].as_u64().unwrap_or(0)), utc(w["to"].as_u64().unwrap_or(0)), utc(w["v"].as_u64().unwrap_or(0)), w["k"]));
    if let Some(asked) = w["link_k"].as_u64() {
        out.push_str(&format!("note: K {asked} was asked, past the end of the server's log: it is asked at its end, K {}, as the page reads it\n", w["k"]));
    }
    let within = format!("from {} to {} at K {}", utc(w["from"].as_u64().unwrap_or(0)), utc(w["to"].as_u64().unwrap_or(0)), w["k"]);
    out.push_str(&body_text(v["kind"].as_str().unwrap_or(""), &v["answer"], &v["read"], &within));
    out.push_str(&notes);
    let stderr = if v["verbose"] == true { format!("GET {}\n", v["request"].as_str().unwrap_or("")) } else { String::new() };
    Text { stdout: out, stderr }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_step() {
        assert_eq!(step_of(3_600 * SECOND), 15 * SECOND);
        assert_eq!(step_of(240 * SECOND), SECOND);
        assert_eq!(step_of(241 * SECOND), 2 * SECOND);
        assert_eq!(step_of(86_400 * SECOND), 600 * SECOND);
        // Past every clean length: whole seconds, rounded up.
        assert_eq!(step_of(240 * 43_201 * SECOND), 43_201 * SECOND);
    }

    #[test]
    fn fields_are_typed_by_the_kinds_schema() {
        let schemas = infr_server::schema::Schemas::embedded().queries(None).unwrap();
        let q = query_of_words("app-series", &["name=x_total", "fn=quantile", "q=0.95", "window_s=60", "by=label.route", "by=label.status_code", "where=label.route!~/healthz"], &schemas["app-series"]).unwrap();
        assert_eq!(q, json!({ "kind": "app-series", "name": "x_total", "fn": "quantile", "q": 0.95, "window_s": 60, "by": ["label.route", "label.status_code"], "where": ["label.route!~/healthz"] }));
        let w = query_of_words("workload-metrics", &["workload=cluster:lab,K8s,orchard,backend"], &schemas["workload-metrics"]).unwrap();
        assert_eq!(w["workload"], json!({ "authority": "cluster:lab", "kind": "K8s", "namespace": "orchard", "name": "backend" }));
        let refused = |words: &[&str]| query_of_words("app-series", words, &schemas["app-series"]).unwrap_err().error;
        assert_eq!(refused(&["nmae=x"]), "app-series has no field nmae: its fields are agg, by, fn, name, or, part, q, topk, where, window_s, workload");
        assert_eq!(refused(&["q=high"]), "q takes a number, not high");
        assert_eq!(refused(&["fn=rate", "fn=increase"]), "fn is given twice: it takes one value");
        assert_eq!(refused(&["rate"]), "a field is FIELD=VALUE, such as fn=rate, not rate");
        assert!(refused(&["from=1"]).starts_with("from is the page's, never a query's"));
        assert_eq!(refused(&["q=$q"]), "infr ask puts in no variable: give q its value, not $q");
    }

    #[test]
    fn a_kinds_schema_names_its_dashboard_schema() {
        assert_eq!(schema_of(&json!({ "$id": "https://infrensic.invalid/schema/dashboard/1/queries/app-series.schema.json" })), "infrensic.dashboard/1");
        assert_eq!(schema_of(&json!({})), "infrensic.dashboard/1");
    }

    #[test]
    fn what_an_answer_says_of_itself() {
        let q = json!({ "kind": "log-stats" });
        let (whole, said) = said_of("log-stats", &q, &json!({ "from": 10, "available_from": 20, "truncated": true, "groups": [{ "left_out": { "avg:attr.x": 2 } }] }));
        assert!(!whole);
        assert_eq!(said, vec![
            "the answer was cut at the server's bound: more groups were found than it gives".to_string(),
            format!("rows before {} are past the server's retention: what the range held before then is gone", utc(20)),
            "2 lines left out of avg:attr.x: their field was not a number, so it is of fewer lines".to_string(),
        ]);
        // Cut at the query's own limit: the first of more, not the whole answer asked.
        let (whole, said) = said_of("traces", &json!({ "limit": 20 }), &json!({ "truncated": true, "from": 30, "available_from": 20 }));
        assert!(!whole, "{said:?}");
        assert_eq!(said, vec!["the first 20 traces, at the query's limit: more were found, and are not in this answer".to_string()]);
        let (whole, said) = said_of("app-series", &json!({}), &json!({ "refused": [{ "why": "too many" }, { "why": "x" }] }));
        assert_eq!((whole, said), (false, vec!["2 streams of the answer were refused, the first because too many".to_string()]));
    }

    #[test]
    fn a_series_at_v_and_over_the_range() {
        let json = json!({ "k": 7, "from": 1000, "to": 3000, "step_s": 0.000001, "steps": [1000, 2000, 3000], "series": [{ "labels": { "label.route": "/a" }, "values": [1.0, null, 3.0] }, { "labels": { "label.route": "/b" }, "values": [2.0, 4.0, 6.0] }], "refused": [] });
        let read = read_answer("app-series", &json!({ "fn": "increase" }), &json, 2500);
        let s = &read["series"];
        assert_eq!(s[0]["at_v"]["value"], Value::Null, "a step with no value is not a zero");
        assert_eq!(s[0]["at_v"]["why"], "no value at V's step");
        // The step at `from` is the increase before the
        // range, and a step with no value is a gap: the total is of the steps inside, all valued.
        assert_eq!((s[1]["at_v"]["value"].as_f64(), s[1]["least"].as_f64(), s[1]["greatest"].as_f64(), s[1]["in_all"].as_f64(), s[1]["steps_added"].as_u64()), (Some(4.0), Some(2.0), Some(6.0), Some(10.0), Some(2)));
        assert_eq!(s[0]["in_all"], Value::Null, "a step inside the range has no value");
        assert_eq!(s[0]["in_all_why"], format!("no total: 1 of the 2 steps inside the range has no value, the first at {}", utc(2000)));
        assert_eq!(read["total"]["incomplete"], true, "1 of 2 series had no value at V's step");
        let text = body_text("app-series", &json, &read, "from a to b at K 7");
        let row = |route: &str| text.lines().find(|l| l.trim_start().starts_with(route)).unwrap().split("  ").filter(|c| !c.is_empty()).map(str::trim).collect::<Vec<_>>();
        assert_eq!(row("label.route=/a"), ["label.route=/a", "at V no value: no value at V's step", "least 1", "greatest 3", "no total in all: a step has no value"], "{text}");
        assert_eq!(row("label.route=/b"), ["label.route=/b", "at V 4", "least 2", "greatest 6", "in all 10 over 2 steps"], "{text}");
        assert!(text.contains("all 2 at V: no value: 1 of 2 series had no value at V's step\n"), "{text}");
        // The steps must reach the range's end: a range that is not whole steps has no total.
        let short = json!({ "from": 1000, "to": 3500, "step_s": 0.000001, "steps": [1000, 2000, 3000], "series": [{ "labels": {}, "values": [1.0, 2.0, 3.0] }] });
        let read = read_answer("app-series", &json!({ "fn": "increase" }), &short, 3000);
        assert_eq!(read["series"][0]["in_all_why"], format!("no total: the steps end at {}, before the range's end at {}", utc(3000), utc(3500)));
        // A window that is not the step does not add up at all: no total, and no words of one.
        let read = read_answer("app-series", &json!({ "fn": "increase", "window_s": 60 }), &json, 2500);
        assert_eq!((read["series"][1]["in_all"].clone(), read["series"][1]["in_all_why"].clone()), (Value::Null, Value::Null));
    }

    // What a reading lacks makes the answer not whole,
    // and a value not given is said so, never shown as a zero.
    #[test]
    fn what_a_reading_lacks_is_said_and_a_missing_value_is_never_a_zero() {
        let traces = json!({ "traces": [{ "trace_id": "t1", "start_ns": 5_000_000, "root_name": "GET /", "root_service": "web", "root_duration_ns": null, "spans": 2, "errors": 0 }] });
        let read = read_answer("traces", &json!({}), &traces, 1);
        assert_eq!(gaps_of(&read, &traces, true), vec!["trace t1: how long it took is not known: the server gave none".to_string()]);
        let text = body_text("traces", &traces, &read, "from a to b at K 7");
        assert!(text.contains("  no duration  ") && !text.contains("0 ms"), "{text}");
        let none = json!({ "groups": [], "aggs": ["count"], "step_s": null });
        let read = read_answer("log-stats", &json!({}), &none, 1);
        assert!(empty_of(&read) && gaps_of(&read, &none, true).is_empty());
        assert_eq!(body_text("log-stats", &none, &read, "from a to b at K 7"), "no group: no line matched from a to b at K 7\n");
        // A list cut at the query's own limit is not the whole answer asked; a panel draws it.
        let cut = json!({ "truncated": true });
        assert!(!said_of("traces", &json!({ "limit": 20 }), &cut).0);
        assert!(said_as("traces", &json!({ "limit": 20 }), &cut, true).0);
    }
}

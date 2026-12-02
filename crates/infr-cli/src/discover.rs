//! `infr discover PROJECT`: what a project is and what it sends, in one answer.
//! The report describes the data available to a dashboard: each
//! part and what it is, what each sends in the window, the connections between parts, the
//! dashboards there are, and which panel fits each kind of evidence, with its query ready.
//!
//! **What is taken from where.** Every question is the project's, at one version, over one
//! window and K (`ops::window`: `--last`, `--at` or `--from/--to`):
//! - `GET /v1/projects/{name}` (`?version=` from a held address): the parts, the landing, the
//!   enrichers, and the version every later question names. A refusal here ends the command;
//! - `GET /v1/projects/{name}/state`: ready, its live tokens, its dashboards counted;
//! - `GET /v1/projects/{name}/dashboards`, every page: each dashboard's version and author;
//! - `GET /v1/projects/{name}/generated`: the generator's evidence, exactly as it reads it,
//!   scoped to the project: each part's state on the map, its HTTP counters with their
//!   increase, routes and health routes, its duration histograms with their unit, count and
//!   p95, its lines counted with their route and duration fields and event name, its traces,
//!   its clients, its GPU metrics, the connections between parts, and what the generator would
//!   write. A server without the route "does not generate yet", and the rest is read without;
//! - `GET /v1/app/sources?project&all=yes`: each part's sources and why each is in; the
//!   project's sources no part claims; and sources outside it that a part's attributes match;
//! - for each part, by the signals its sources sent: `GET /v1/app/metrics` (every metric with
//!   its kind, unit, label keys and streams), `GET /v1/app/metrics/values` (each HTTP
//!   counter's status values, and its routes when there is no evidence), `GET /v1/app/logs`
//!   (its newest 1,000 lines, whose fields are counted here: the share that holds each, and
//!   the share of those that read as a number; at most 50 fields, the most held first, the
//!   rest counted), `GET /v1/app/logs/stats` (its lines counted, only when there is no
//!   evidence and more than 1,000), and `GET /v1/app/traces` (counted to 1,000, and said so).
//!
//! **Idle** is the evidence's one rule (`generate::evidence`): fewer than 10 of a thing in the
//! window. A part that sent nothing "sends nothing in this window", never an empty list.
//!
//! **Incomplete is said.** A question refused, cut or timed out, or evidence the generator did
//! not read whole, makes the answer's `complete` false, with each reason in `said`; the text
//! says so first, then shows what was read, and the exit status is 1. Nothing is guessed.
//!
//! **Fits** are queries as a panel writes them, in the idioms the generator writes, for the
//! evidence that is not idle: no fit is offered for what is idle, a heatmap only "when asked",
//! latency only from a duration histogram or a numeric duration field.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::client::{self, Client, Exit, Refusal};
use crate::ops::{self, Args};
use crate::out::Text;
use crate::read::{count, number, utc};

/// A part's newest lines, whose fields are counted.
pub const NEWEST_LINES: usize = 1_000;
/// At most this many fields a part.
pub const MAX_FIELDS: usize = 50;
/// A part's traces are counted up to this.
pub const TRACES_ASKED: usize = 1_000;
/// At most this many routes, and statuses, of a counter.
pub const ROUTES_ASKED: usize = 100;
pub const STATUSES_ASKED: usize = 50;
/// At most this many values of a text field are shown.
const VALUES_SHOWN: usize = 5;
/// A field is numeric when this share of the lines that hold it read as a number: the
/// generator's rule for a duration field.
pub const NUMERIC_SHARE: f64 = 0.9;
/// At most this many pages of dashboards are read.
const DASHBOARD_PAGES: usize = 20;

const ROUTE_KEYS: [&str; 3] = ["http.route", "route", "http_route"];
const STATUS_KEYS: [&str; 4] = ["http.response.status_code", "status_code", "status", "code"];
const HEALTH_ROUTES: [&str; 8] = ["/healthz", "/readyz", "/livez", "/health", "/ready", "/live", "/ping", "/metrics"];
const DURATION_FIELDS: [&str; 6] = ["duration_ms", "request_time", "duration", "latency_ms", "elapsed_ms", "response_time"];
const ROUTE_FIELDS: [&str; 2] = ["http.route", "route"];
const CLIENT_FIELDS: [&str; 2] = ["attr.client.address", "attr.client_ip"];
const GEO_FIELD: &str = "attr.geo.country.iso_code";

/// Where each part of the answer is read from, as the answer says it.
fn read_from() -> Value {
    json!({
        "parts": "GET /v1/projects/{name}",
        "state": "GET /v1/projects/{name}/state",
        "dashboards": "GET /v1/projects/{name}/dashboards",
        "evidence": "GET /v1/projects/{name}/generated",
        "sources": "GET /v1/app/sources?project&all=yes",
        "metrics": "GET /v1/app/metrics?project&part",
        "label_values": "GET /v1/app/metrics/values?project&part",
        "log_fields": "GET /v1/app/logs?project&part&limit=1000&order=newest",
        "lines": "the evidence, else GET /v1/app/logs/stats?project&part&agg=count",
        "traces": "GET /v1/app/traces?project&part&limit=1000",
    })
}

/// The questions asked, and what they had to say.
struct Reading<'c> {
    c: &'c Client,
    asked: usize,
    complete: bool,
    /// Why the reading is not whole.
    said: Vec<String>,
    /// What is worth saying that does not make it less than whole.
    notes: Vec<String>,
    /// A question the server did not answer now (a 5xx, or no answer): the status is then 5.
    not_now: bool,
}

/// A refusal as one clause: `refused (404): no project named x`, `not now: …`.
fn clause(r: &Refusal) -> String {
    match r.http {
        Some(status) => format!("refused ({status}): {}", r.error),
        None => r.error.clone(),
    }
}

impl Reading<'_> {
    fn not_whole(&mut self, why: String) {
        self.complete = false;
        self.said.push(why);
    }

    /// One question of the API; its refusal is said, and the reading goes on.
    fn ask(&mut self, what: &str, path: &str) -> Option<Value> {
        self.asked += 1;
        match self.c.get_json(path) {
            Ok(v) => Some(v),
            Err(r) => {
                self.not_now |= r.exit == Exit::NotNow;
                self.not_whole(format!("asking for {what} was {}", clause(&r)));
                None
            }
        }
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn strs(v: &Value) -> Vec<String> {
    list(v).iter().filter_map(Value::as_str).map(str::to_string).collect()
}

/// A share to three places: 0.997.
fn share(n: usize, of: usize) -> f64 {
    if of == 0 { 0.0 } else { (n as f64 / of as f64 * 1000.0).round() / 1000.0 }
}

/// A line's fields, each with its text: `attr.KEY`, `resource.KEY`, and its own `event_name`,
/// `severity` and `trace_id` where they are not empty.
fn line_fields(line: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (map, prefix) in [("attrs", "attr."), ("resource", "resource.")] {
        for (k, v) in line[map].as_object().into_iter().flatten() {
            if let Some(v) = v.as_str().filter(|v| !v.is_empty()) {
                out.push((format!("{prefix}{k}"), v.to_string()));
            }
        }
    }
    for own in ["event_name", "severity", "trace_id"] {
        if let Some(v) = line[own].as_str().filter(|v| !v.is_empty()) {
            out.push((own.to_string(), v.to_string()));
        }
    }
    out
}

fn is_number(text: &str) -> bool {
    text.trim().parse::<f64>().is_ok_and(f64::is_finite)
}

/// What the newest lines say of their fields.
#[derive(Default)]
struct Fields {
    /// Each field, the most held first, at most `MAX_FIELDS`.
    fields: Vec<Value>,
    /// The fields past `MAX_FIELDS`, counted.
    more: usize,
    route_field: Option<String>,
    duration_field: Option<(String, &'static str)>,
    event_names: Vec<String>,
    client_field: Option<String>,
    geo_field: Option<String>,
    /// The health routes among the route field's values.
    health: Vec<String>,
}

fn fields_of(lines: &[Value], geo_fields: &[String]) -> Fields {
    struct Seen {
        held: usize,
        numeric: usize,
        values: BTreeMap<String, usize>,
        min: f64,
        max: f64,
    }
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
    for line in lines {
        for (field, text) in line_fields(line) {
            let s = seen.entry(field).or_insert(Seen { held: 0, numeric: 0, values: BTreeMap::new(), min: f64::INFINITY, max: f64::NEG_INFINITY });
            s.held += 1;
            if is_number(&text) {
                let x: f64 = text.trim().parse().unwrap_or(0.0);
                s.numeric += 1;
                s.min = s.min.min(x);
                s.max = s.max.max(x);
            }
            *s.values.entry(text).or_default() += 1;
        }
    }
    let rank = |f: &str| if f.starts_with("attr.") { 0 } else if f.starts_with("resource.") { 2 } else { 1 };
    let mut order: Vec<(&String, &Seen)> = seen.iter().collect();
    order.sort_by(|(a, x), (b, y)| y.held.cmp(&x.held).then(rank(a).cmp(&rank(b))).then(a.cmp(b)));
    let numeric = |s: &Seen| s.held > 0 && s.numeric as f64 >= NUMERIC_SHARE * s.held as f64;
    let mut out = Fields { more: order.len().saturating_sub(MAX_FIELDS), ..Fields::default() };
    for (field, s) in order.iter().take(MAX_FIELDS) {
        let mut f = json!({ "field": field, "lines": s.held, "held": share(s.held, lines.len()), "numeric": share(s.numeric, s.held), "distinct": s.values.len() });
        if numeric(s) {
            f["min"] = json!(s.min);
            f["max"] = json!(s.max);
        } else if !matches!(field.as_str(), "trace_id") {
            let mut top: Vec<(&String, &usize)> = s.values.iter().collect();
            top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let values: Vec<Value> = top.iter().take(VALUES_SHOWN).map(|(v, n)| json!({ "value": cut(v, 60), "lines": n })).collect();
            f["values"] = json!(values);
        }
        out.fields.push(f);
    }
    let held = |f: &str| seen.get(f).is_some_and(|s| s.held > 0);
    out.route_field = ROUTE_FIELDS.iter().map(|f| format!("attr.{f}")).find(|f| held(f));
    if let Some(r) = &out.route_field {
        out.health = HEALTH_ROUTES.iter().filter(|h| seen[r].values.contains_key(**h)).map(|h| h.to_string()).collect();
    }
    out.duration_field = DURATION_FIELDS.iter().map(|f| format!("attr.{f}")).find(|f| seen.get(f).is_some_and(numeric)).map(|f| {
        let unit = if f.ends_with("_ms") { "ms" } else { "s" };
        (f, unit)
    });
    out.event_names = seen.get("event_name").map(|s| {
        let mut top: Vec<(&String, &usize)> = s.values.iter().collect();
        top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        top.into_iter().take(VALUES_SHOWN).map(|(v, _)| v.clone()).collect()
    }).unwrap_or_default();
    out.client_field = geo_fields.iter().map(String::as_str).chain(CLIENT_FIELDS).find(|f| held(f)).map(str::to_string);
    out.geo_field = (out.client_field.is_some() && held(GEO_FIELD)).then(|| GEO_FIELD.to_string());
    out
}

/// Text cut to `most` characters, with `…` where it was cut.
fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most { text.to_string() } else { format!("{}…", text.chars().take(most - 1).collect::<String>()) }
}

/// A query, its fields in the order a panel writes them, with no null.
fn query(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().filter(|(_, v)| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty())).map(|(k, v)| (k.to_string(), v)).collect())
}

fn fit(what: &str, of: &str, panel: &str, q: Value) -> Value {
    json!({ "for": of, "panel": panel, "what": what, "query": q })
}

/// The condition that leaves health checks out: `label.route!~/healthz|/readyz`.
fn not_health(field: &str, health: &[String]) -> Value {
    if health.is_empty() { Value::Null } else { json!(format!("{field}!~{}", health.join("|"))) }
}

fn conditions(all: Vec<Value>) -> Value {
    json!(all.into_iter().filter(|c| !c.is_null()).collect::<Vec<_>>())
}

/// The panels that fit a part's evidence that is not idle, each with its query.
fn fits_of(part: &str, p: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let idle_below = infr_server::generate::evidence::IDLE_BELOW;
    for m in list(&p["metrics"]["names"]) {
        let name = m["name"].as_str().unwrap_or("");
        if let Some(h) = m.get("http").filter(|h| h["idle"] != true && h["increase"].as_f64().is_none_or(|n| n >= idle_below)) {
            let (route, status) = (format!("label.{}", h["route_key"].as_str().unwrap_or("")), format!("label.{}", h["status_key"].as_str().unwrap_or("")));
            let health = not_health(&route, &strs(&h["health_routes"]));
            let series = |func: &str, window: u64, by: Option<&str>, wheres: Vec<Value>| query(vec![("kind", json!("app-series")), ("name", json!(name)), ("fn", json!(func)), ("part", json!(part)), ("by", by.map_or(Value::Null, |b| json!([b]))), ("where", conditions(wheres)), ("window_s", json!(window))]);
            out.push(fit("requests a second, health checks left out", name, "timeseries", series("rate", 60, None, vec![health.clone()])));
            out.push(fit("failed requests a second by status, on their own scale", name, "timeseries", series("rate", 300, Some(&status), vec![health.clone(), json!(format!("{status}=~5.."))])));
            out.push(fit("share failed with 5xx: this over the requests a second", name, "ring", series("rate", 60, None, vec![health.clone(), json!(format!("{status}=~5.."))])));
            out.push(fit("most used routes", name, "bars", series("rate", 300, Some(&route), vec![health])));
        }
        if let Some(d) = m.get("duration").filter(|d| d["idle"] != true && d["count"].as_f64().is_none_or(|n| n >= idle_below)) {
            let unit = d["unit"].as_str().unwrap_or("s");
            let route = d["route_key"].as_str().map(|k| format!("label.{k}"));
            let health = route.as_deref().map_or(Value::Null, |r| not_health(r, &strs(&d["health_routes"])));
            let p95 = |window: u64, by: Option<&str>| query(vec![("kind", json!("app-series")), ("name", json!(name)), ("fn", json!("quantile")), ("q", json!(0.95)), ("part", json!(part)), ("by", by.map_or(Value::Null, |b| json!([b]))), ("where", conditions(vec![health.clone()])), ("window_s", json!(window))]);
            out.push(fit(&format!("the slowest 5% wait over this, in {unit}: a threshold makes it amber"), name, "stat", p95(60, None)));
            if let Some(r) = &route {
                out.push(fit(&format!("slowest routes, p95 in {unit}"), name, "bars", p95(300, Some(r))));
            }
            out.push(fit("how the durations spread: only when the owner asks for a heatmap", name, "heatmap", query(vec![("kind", json!("app-series")), ("name", json!(name)), ("fn", json!("bucket_rate")), ("part", json!(part))])));
        }
    }
    let logs = &p["logs"];
    if logs.is_object() && logs["lines"].as_u64().is_none_or(|n| n as f64 >= idle_below) {
        let route = logs["route_field"].as_str();
        let health = route.map_or(Value::Null, |r| not_health(r, &strs(&logs["health_routes"])));
        let stats = |pairs: Vec<(&str, Value)>| {
            let mut all = vec![("kind", json!("log-stats")), ("part", json!(part))];
            all.extend(pairs);
            query(all)
        };
        if let Some(d) = logs["duration_field"]["field"].as_str() {
            let unit = logs["duration_field"]["unit"].as_str().unwrap_or("s");
            let agg = format!("quantile:{d}:0.95");
            out.push(fit(&format!("the slowest 5% wait over this, in {unit}, from the lines"), d, "stat", stats(vec![("agg", json!(["count", agg])), ("where", json!([format!("{d}>=0")]))])));
            if let Some(r) = route {
                out.push(fit(&format!("slowest routes, p95 in {unit}, from the lines"), d, "bars", stats(vec![("by", json!([r])), ("agg", json!([agg])), ("where", conditions(vec![json!(format!("{r}?")), health.clone(), json!(format!("{d}>=0"))])), ("sort", json!(format!("{agg}:desc"))), ("limit", json!(20))])));
            }
        } else if let Some(r) = route {
            out.push(fit("most used routes, from the lines", r, "bars", stats(vec![("by", json!([r])), ("agg", json!(["count"])), ("where", conditions(vec![json!(format!("{r}?")), health.clone()])), ("sort", json!("count:desc")), ("limit", json!(20))])));
        }
        out.push(fit("the newest lines", "lines", "logs", query(vec![("kind", json!("app-logs")), ("part", json!(part)), ("limit", json!(100))])));
    }
    if let Some(cl) = p["clients"].as_object().filter(|c| c["distinct"].as_u64().unwrap_or(0) > 0) {
        let field = cl["field"].as_str().unwrap_or("");
        out.push(fit("people in the range: distinct client addresses", field, "stat", query(vec![("kind", json!("log-stats")), ("part", json!(part)), ("agg", json!([format!("count_distinct:{field}")]))])));
        if let Some(geo) = cl["geo_field"].as_str() {
            out.push(fit("where people are, by country", geo, "geo", query(vec![("kind", json!("log-stats")), ("part", json!(part)), ("by", json!([geo])), ("agg", json!(["count"])), ("sort", json!("count:desc")), ("limit", json!(250))])));
        }
    }
    if p["traces"]["count"].as_u64().is_some_and(|n| n as f64 >= idle_below) {
        out.push(fit("the slowest requests, each a trace to open", "traces", "table", query(vec![("kind", json!("traces")), ("part", json!(part)), ("order", json!("duration")), ("limit", json!(20))])));
    }
    out
}

/// The evidence's part of an id, when there is evidence.
fn evidence_part<'e>(evidence: Option<&'e Value>, id: &str) -> Option<&'e Value> {
    list(&evidence?["parts"]).iter().find(|p| p["id"] == id)
}

/// Whether a source's resource has every attribute a source part asks for.
fn matches(resource: &Value, wanted: &Map<String, Value>) -> bool {
    !wanted.is_empty() && wanted.iter().all(|(k, v)| resource.get(k) == Some(v))
}

fn source_json(s: &Value) -> Value {
    let src = &s["source"];
    json!({ "service": src["service"], "sender": src["sender"], "signals": src["signals"], "rows": src["rows"], "first_ns": src["first_ns"], "last_ns": src["last_ns"], "resource": src["resource"], "why": s["why"] })
}

/// Args: `project`; the times. Answers what the project is and sends (see the module's words);
/// a reading that is not whole is the same answer with status 1.
pub fn discover(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let project = a.str("project")?;
    let w = ops::window(c, a, project)?;
    let held = w.project_version.map(|v| v.to_string());
    let asked: Vec<(&str, &str)> = held.as_deref().map(|v| vec![("version", v)]).unwrap_or_default();
    let answer = c.get(&client::path(&["v1", "projects", project], &asked))?.ok()?;
    let doc = answer.json()?;
    let version = answer.version().or(w.project_version).unwrap_or(0);
    let mut r = Reading { c, asked: 1, complete: true, said: Vec::new(), notes: Vec::new(), not_now: false };

    let state = r.ask("the project's state", &client::path(&["v1", "projects", project, "state"], &[]));
    // Every page of dashboards: as they are now, whatever version of the project was read. The
    // landing is the version's; the one the listing names is now's, and each dashboard is marked
    // by it.
    let mut dashboards: Option<Vec<Value>> = Some(Vec::new());
    let landing = doc["landing"].as_str().map(str::to_string);
    let mut landing_now = landing.clone();
    let mut after: Option<String> = None;
    for page in 0.. {
        if page == DASHBOARD_PAGES {
            r.not_whole(format!("the dashboards were read to {DASHBOARD_PAGES} pages, and there are more"));
            break;
        }
        let mut q = vec![("limit", "500")];
        if let Some(a) = &after {
            q.push(("after", a));
        }
        let Some(found) = r.ask("the project's dashboards", &client::path(&["v1", "projects", project, "dashboards"], &q)) else {
            dashboards = None;
            break;
        };
        if let Some(l) = found["landing"].as_str() {
            landing_now = Some(l.to_string());
        }
        let items = list(&found["dashboards"]).to_vec();
        let next = found["next"].as_str().map(str::to_string);
        if let Some(d) = dashboards.as_mut() {
            d.extend(items.iter().cloned());
        }
        match next {
            Some(n) if !items.is_empty() && after.as_deref() != Some(n.as_str()) => after = Some(n),
            _ => break,
        }
    }
    let dashboards = dashboards.map(|all| all.into_iter().map(|mut d| {
        d["landing"] = json!(landing_now.as_deref() == d["slug"].as_str());
        d
    }).collect::<Vec<_>>());

    // The generator's evidence.
    r.asked += 1;
    let (evidence, generator) = match crate::read::generated_answer(c, project, &w) {
        Ok(g) => {
            let e = g["evidence"].clone();
            if e["complete"] == false {
                for s in strs(&e["said"]) {
                    r.not_whole(format!("the generator's evidence is not whole: {s}"));
                }
                if e["said"].as_array().is_none_or(Vec::is_empty) {
                    r.not_whole("the generator's evidence is not whole, and says no why".into());
                }
            } else {
                r.notes.extend(strs(&e["said"]));
            }
            let doc = &g["document"];
            let would = (!doc.is_null()).then(|| json!({ "title": doc["title"], "panels": list(&doc["panels"]).len(), "types": crate::read::panel_types(doc) }));
            let generator = json!({ "present": true, "words": null, "complete": e["complete"], "would_write": would, "why_not": crate::read::why_not(&g), "project_version": e["project_version"] });
            // Evidence is of the project's parts at the version it was read for: of another
            // version (the generator reads the current one), a part of the same id may be another
            // part, so none of it is joined to the parts read here, and the reading is not whole.
            match e["project_version"].as_u64() {
                Some(other) if other != version && other != 0 => {
                    r.not_whole(format!("the generator's evidence is of version {other} of the project, not version {version}, the one read: it is not joined to its parts, and what the generator saw is not said"));
                    (None, generator)
                }
                _ => (Some(e), generator),
            }
        }
        Err(refusal) if refusal.error == crate::read::NO_GENERATOR => (None, json!({ "present": false, "words": refusal.error, "complete": null, "would_write": null, "why_not": null })),
        Err(refusal) => {
            r.not_now |= refusal.exit == Exit::NotNow;
            r.not_whole(format!("asking for the generator's evidence was {}", clause(&refusal)));
            (None, json!({ "present": null, "words": clause(&refusal), "complete": null, "would_write": null, "why_not": null }))
        }
    };

    let (from, to, k, pv) = (w.from.to_string(), w.to.to_string(), w.k.to_string(), version.to_string());
    let app = |segments: &[&str], more: &[(&str, &str)]| -> String {
        let mut q: Vec<(&str, &str)> = vec![("project", project), ("project_version", pv.as_str())];
        q.extend_from_slice(more);
        q.extend_from_slice(&[("from", from.as_str()), ("to", to.as_str()), ("k", k.as_str())]);
        client::path(segments, &q)
    };
    let sources = r.ask("the project's sources", &app(&["v1", "app", "sources"], &[("all", "yes")]));
    let all_sources: Vec<Value> = sources.as_ref().map(|s| list(&s["sources"]).to_vec()).unwrap_or_default();

    let geo_fields: Vec<String> = list(&doc["enrichers"]).iter().filter(|e| e["kind"] == "geo").flat_map(|e| strs(&e["fields"])).collect();
    let mut parts = Vec::new();
    for part in list(&doc["parts"]) {
        let id = part["id"].as_str().unwrap_or("").to_string();
        let ev = evidence_part(evidence.as_ref(), &id);
        // A question of this part that was not answered leaves what it sends not known.
        let said_before = r.said.len();
        let is = if part.get("workload").is_some() { "workload" } else if part.get("source").is_some() { "source" } else { "none" };
        let mine: Vec<&Value> = all_sources.iter().filter(|s| s["in_project"] == true && s["part"] == id.as_str()).collect();
        let signals: BTreeSet<String> = mine.iter().flat_map(|s| strs(&s["source"]["signals"])).collect();
        // Without the sources, every signal is asked of.
        let sends = |signal: &str| sources.is_none() || signals.contains(signal);
        let of_part = |segments: &[&str], more: &[(&str, &str)]| -> String {
            let mut q: Vec<(&str, &str)> = vec![("part", id.as_str())];
            q.extend_from_slice(more);
            app(segments, &q)
        };
        let mut p = json!({
            "id": id, "title": part["title"], "is": is, "workload": part["workload"], "source": part["source"],
            "from_any_sender": part["from_any_sender"].as_bool().unwrap_or(false),
            "state": ev.map_or(Value::Null, |e| e["state"].clone()),
            "sources": mine.iter().map(|s| source_json(s)).collect::<Vec<_>>(),
            "metrics": null, "logs": null, "traces": null,
            "clients": ev.map_or(Value::Null, |e| e["clients"].clone()),
            "gpu": ev.map_or(json!([]), |e| e["gpu"].clone()),
        });

        if sends("metrics") && let Some(found) = r.ask(&format!("the metrics of part {id}"), &of_part(&["v1", "app", "metrics"], &[])) {
            if found["truncated"] == true {
                r.not_whole(format!("the metric names of part {id} were cut at the server's limit: the rest were not read"));
            }
            let mut names = Vec::new();
            for m in list(&found["metrics"]) {
                let mut m = m.clone();
                let name = m["name"].as_str().unwrap_or("").to_string();
                let lower = name.to_ascii_lowercase();
                let keys = strs(&m["label_keys"]);
                let first = |among: &[&str]| among.iter().find(|k| keys.iter().any(|h| h == *k)).map(|k| k.to_string());
                let (route_key, status_key) = (first(&ROUTE_KEYS), first(&STATUS_KEYS));
                let http = m["kind"] == "sum" && lower.contains("http") && lower.contains("request") && !lower.contains("client");
                if let (true, Some(rk), Some(sk)) = (http, &route_key, &status_key) {
                    let e = ev.and_then(|e| list(&e["counters"]).iter().find(|c| c["name"] == name.as_str()));
                    let routes = match e {
                        Some(e) => Some(strs(&e["routes"])),
                        None => r.ask(&format!("the routes of {name} of part {id}"), &of_part(&["v1", "app", "metrics", "values"], &[("metric", &name), ("label", rk), ("limit", &ROUTES_ASKED.to_string())])).map(|v| list(&v["values"]).iter().filter_map(|x| x["value"].as_str().map(str::to_string)).collect()),
                    };
                    let statuses = r.ask(&format!("the statuses of {name} of part {id}"), &of_part(&["v1", "app", "metrics", "values"], &[("metric", &name), ("label", sk), ("limit", &STATUSES_ASKED.to_string())]));
                    if statuses.as_ref().is_some_and(|s| s["truncated"] == true) {
                        r.notes.push(format!("the statuses of {name} of part {id} were cut at {STATUSES_ASKED}"));
                    }
                    let statuses: Option<Vec<String>> = statuses.map(|v| list(&v["values"]).iter().filter_map(|x| x["value"].as_str().map(str::to_string)).collect());
                    let health: Vec<String> = routes.as_ref().map(|rs| HEALTH_ROUTES.iter().filter(|h| rs.iter().any(|r| r == *h)).map(|h| h.to_string()).collect()).unwrap_or_default();
                    let increase = e.and_then(|e| e["increase"].as_f64());
                    m["http"] = json!({ "route_key": rk, "status_key": sk, "routes": routes, "health_routes": health, "statuses": statuses, "increase": increase, "idle": increase.map(|n| n < infr_server::generate::evidence::IDLE_BELOW) });
                }
                if m["kind"] == "histogram" && (lower.contains("duration") || lower.contains("latency")) {
                    let e = ev.and_then(|e| list(&e["histograms"]).iter().find(|h| h["name"] == name.as_str()));
                    let unit = e.map(|e| e["unit"].clone()).unwrap_or_else(|| {
                        let u = m["unit"].as_str().unwrap_or("");
                        if u == "s" || u == "ms" { json!(u) } else if lower.ends_with("_seconds") { json!("s") } else if lower.ends_with("_ms") || lower.ends_with("_milliseconds") { json!("ms") } else { Value::Null }
                    });
                    if !unit.is_null() {
                        let count = e.and_then(|e| e["count"].as_f64());
                        m["duration"] = json!({ "unit": unit, "route_key": route_key, "status_key": status_key, "count": count, "p95": e.map_or(Value::Null, |e| e["p95"].clone()), "health_routes": [], "idle": count.map(|n| n < infr_server::generate::evidence::IDLE_BELOW) });
                    }
                }
                names.push(m);
            }
            // A histogram's health routes are those of the part's counter with its route key.
            let health: BTreeMap<String, Value> = names.iter().filter_map(|m| m.get("http")).filter_map(|h| Some((h["route_key"].as_str()?.to_string(), h["health_routes"].clone()))).collect();
            for m in names.iter_mut() {
                if let Some(d) = m.get_mut("duration")
                    && let Some(h) = d["route_key"].as_str().and_then(|k| health.get(k))
                {
                    d["health_routes"] = h.clone();
                }
            }
            p["metrics"] = json!({ "names": names, "truncated": found["truncated"] == true });
        }

        if sends("logs") && let Some(found) = r.ask(&format!("the newest lines of part {id}"), &of_part(&["v1", "app", "logs"], &[("limit", &NEWEST_LINES.to_string()), ("order", "newest")])) {
            let lines = list(&found["lines"]);
            if !lines.is_empty() {
                let more = !found["cursor"].is_null();
                let f = fields_of(lines, &geo_fields);
                let e = ev.and_then(|e| e["logs"].as_object());
                let count = match (e.and_then(|e| e["lines"].as_u64()), more) {
                    (Some(n), _) => Some(n),
                    (None, false) => Some(lines.len() as u64),
                    (None, true) => r.ask(&format!("the count of the lines of part {id}"), &of_part(&["v1", "app", "logs", "stats"], &[("agg", "count")])).and_then(|s| s["groups"][0]["values"]["count"].as_u64()),
                };
                let route_field = e.map_or_else(|| json!(f.route_field), |e| e["route_field"].clone());
                let duration_field = e.map_or_else(|| f.duration_field.as_ref().map_or(Value::Null, |(f, u)| json!({ "field": f, "unit": u })), |e| e["duration_field"].clone());
                p["logs"] = json!({
                    "lines": count, "read": lines.len(), "more": more,
                    "route_field": route_field, "duration_field": duration_field, "health_routes": f.health,
                    "event_names": f.event_names, "fields": f.fields, "fields_more": f.more,
                });
                if p["clients"].is_null()
                    && evidence.is_none()
                    && let Some(field) = &f.client_field
                {
                    let distinct = f.fields.iter().find(|x| x["field"] == field.as_str()).and_then(|x| x["distinct"].as_u64()).unwrap_or(0);
                    p["clients"] = json!({ "field": field, "distinct": distinct, "geo_field": f.geo_field, "of_newest": lines.len() });
                }
            }
        }

        if sends("traces") && let Some(found) = r.ask(&format!("the traces of part {id}"), &of_part(&["v1", "app", "traces"], &[("limit", &TRACES_ASKED.to_string())])) {
            let traces = list(&found["traces"]);
            if !traces.is_empty() {
                let spans: Vec<u64> = traces.iter().filter_map(|t| t["spans"].as_u64()).collect();
                let mut roots: BTreeMap<String, u64> = BTreeMap::new();
                for t in traces {
                    *roots.entry(t["root_name"].as_str().unwrap_or("(no root)").to_string()).or_default() += 1;
                }
                let mut roots: Vec<(String, u64)> = roots.into_iter().collect();
                roots.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                p["traces"] = json!({
                    "count": traces.len(), "at_least": found["truncated"] == true,
                    "spans": { "least": spans.iter().min(), "most": spans.iter().max() },
                    "errors": traces.iter().filter_map(|t| t["errors"].as_u64()).sum::<u64>(),
                    "roots": roots.iter().take(VALUES_SHOWN).map(|(name, n)| json!({ "name": name, "traces": n })).collect::<Vec<_>>(),
                });
            }
        }

        let nothing = p["metrics"]["names"].as_array().is_none_or(Vec::is_empty) && p["logs"].is_null() && p["traces"].is_null() && list(&p["gpu"]).is_empty();
        // Nothing read because a question failed is not known, never "sends nothing".
        let unread = r.said.len() > said_before || sources.is_none();
        let sends_nothing = (!unread || !nothing).then_some(nothing);
        let idle = match ev.and_then(|e| serde_json::from_value::<infr_server::generate::evidence::PartSeen>(e.clone()).ok()) {
            Some(seen) => Some(seen.idle()),
            None => sends_nothing,
        };
        p["sends_nothing"] = json!(sends_nothing);
        p["idle"] = json!(idle);
        p["fits"] = json!(if idle == Some(true) { Vec::new() } else { fits_of(&id, &p) });
        parts.push(p);
    }

    // The project's sources that no part claims, and sources outside it a part's attributes match.
    let unclaimed: Vec<Value> = all_sources.iter().filter(|s| s["in_project"] == true && s["part"].is_null()).map(source_json).collect();
    let mut near = Vec::new();
    for s in all_sources.iter().filter(|s| s["in_project"] != true) {
        for part in list(&doc["parts"]) {
            if let Some(wanted) = part["source"].as_object()
                && matches(&s["source"]["resource"], wanted)
            {
                near.push(json!({ "part": part["id"], "source": source_json(s) }));
            }
        }
    }

    let mut fits = Vec::new();
    if parts.iter().any(|p| p["idle"] == false) {
        fits.push(json!({ "for": "parts", "panel": "living-drawing", "what": "the parts drawn on top, each with its figures, and requests moving along the connections", "query": null }));
        fits.push(json!({ "for": "parts", "panel": "health", "what": "each part's state in one tile, from its rate, p95 and failures", "query": null }));
    }
    // The project's version now, from its state: the dashboards are named as now's when it differs.
    let current = state.as_ref().and_then(|s| s["version"].as_u64());
    let v = json!({
        "project": project, "title": doc["title"], "version": version, "current_version": current, "landing": landing, "landing_now": landing_now, "enrichers": doc["enrichers"].as_array().cloned().unwrap_or_default(),
        "window": { "from": w.from, "to": w.to, "v": w.v, "k": w.k, "link_k": w.link_k, "project_version": version },
        "complete": r.complete, "said": r.said, "notes": r.notes,
        "state": state, "parts": parts,
        "edges": evidence.as_ref().map(|e| e["edges"].clone()),
        "unclaimed": unclaimed, "near": near,
        "dashboards": dashboards, "generator": generator, "fits": fits,
        "read_from": read_from(), "asked": r.asked,
    });
    match (r.complete, r.not_now) {
        (true, _) => Ok(v),
        (false, false) => Err(Refusal::with_answer(Exit::NotTaken, "the reading is not whole", v)),
        (false, true) => Err(Refusal::with_answer(Exit::NotNow, "not now: the server did not answer every question of the reading", v)),
    }
}

// ---- The text. ----

/// A value as `infr ask` takes it, quoted for a shell when it must be.
fn shell_word(text: &str) -> String {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+:=,@%".contains(&b)) { text.to_string() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

/// A query as `infr ask` takes it: `app-series name=… fn=rate 'where=…'`.
pub fn ask_words(q: &Value) -> String {
    const ORDER: [&str; 13] = ["name", "fn", "q", "part", "by", "agg", "where", "or", "text", "sort", "order", "limit", "window_s"];
    let mut words = vec![q["kind"].as_str().unwrap_or("?").to_string()];
    let mut fields: Vec<(&String, &Value)> = q.as_object().into_iter().flatten().filter(|(k, _)| *k != "kind").collect();
    fields.sort_by_key(|(k, _)| ORDER.iter().position(|o| o == k).unwrap_or(ORDER.len()));
    for (k, v) in fields {
        let values: Vec<String> = match v {
            Value::Array(items) => items.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string)).collect(),
            Value::String(s) => vec![s.clone()],
            other => vec![other.to_string()],
        };
        words.extend(values.iter().map(|x| shell_word(&format!("{k}={x}"))));
    }
    words.join(" ")
}

fn what_it_is(p: &Value) -> String {
    match p["is"].as_str() {
        Some("workload") => {
            let w = &p["workload"];
            let at = w["authority"].as_str().map(|a| format!(" in {a}")).unwrap_or_default();
            let state = p["state"].as_str().map(|s| format!(", {s}")).unwrap_or_default();
            format!("a workload: {} {}/{}{at}{state}", w["kind"].as_str().unwrap_or(""), w["namespace"].as_str().unwrap_or(""), w["name"].as_str().unwrap_or(""))
        }
        Some("source") => {
            let attrs: Vec<String> = p["source"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect();
            format!("a source: {}{}", attrs.join(" "), if p["from_any_sender"] == true { ", from any sender" } else { "" })
        }
        _ => "the outside: a part with no counterpart".into(),
    }
}

/// A part's lines in the text, each `label  words`.
fn part_rows(p: &Value) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    for s in list(&p["sources"]) {
        rows.push(("sources".into(), format!("{} from {}: {}, {}", s["service"].as_str().unwrap_or("?"), s["sender"].as_str().unwrap_or("?"), strs(&s["signals"]).join(", "), count(s["rows"].as_u64().unwrap_or(0), "row", "rows"))));
    }
    let mut others = Vec::new();
    for m in list(&p["metrics"]["names"]) {
        let name = m["name"].as_str().unwrap_or("");
        let idle = |x: &Value| if x["idle"] == true { ", idle" } else { "" };
        if let Some(h) = m.get("http") {
            let routes = strs(&h["routes"]);
            let health = strs(&h["health_routes"]);
            let plain: Vec<&String> = routes.iter().filter(|r| !health.contains(r)).collect();
            let shown: Vec<String> = plain.iter().take(8).map(|r| r.to_string()).collect();
            let more = if plain.len() > 8 { format!(" and {} more", plain.len() - 8) } else { String::new() };
            let health = if health.is_empty() { String::new() } else { format!("; health {}", health.join(" ")) };
            let statuses = h["statuses"].as_array().map(|s| format!(": {}", s.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))).unwrap_or_default();
            let n = h["increase"].as_f64().map(|n| format!("{} requests; ", number(n))).unwrap_or_default();
            rows.push(("counter".into(), format!("{name}: {n}route {}: {}{more}{health}; status {}{statuses}{}", h["route_key"].as_str().unwrap_or(""), shown.join(" "), h["status_key"].as_str().unwrap_or(""), idle(h))));
        } else if let Some(d) = m.get("duration") {
            let unit = d["unit"].as_str().unwrap_or("");
            let n = d["count"].as_f64().map(|n| format!(": {} observations", number(n))).unwrap_or_default();
            let p95 = d["p95"].as_f64().map(|x| format!(", p95 {} {unit}", number(x))).unwrap_or_default();
            let keys: Vec<String> = [("route", &d["route_key"]), ("status", &d["status_key"])].iter().filter_map(|(w, k)| k.as_str().map(|k| format!("{w} {k}"))).collect();
            let keys = if keys.is_empty() { String::new() } else { format!("; {}", keys.join(", ")) };
            rows.push(("histogram".into(), format!("{name} in {unit}{n}{p95}{keys}{}", idle(d))));
        } else {
            let labels = strs(&m["label_keys"]);
            let labels = if labels.is_empty() { String::new() } else { format!(" by {}", labels.join(" ")) };
            others.push(format!("{name} ({}{labels})", m["kind"].as_str().unwrap_or("?")));
        }
    }
    if !others.is_empty() {
        let shown = others.iter().take(12).cloned().collect::<Vec<_>>().join(", ");
        let more = if others.len() > 12 { format!(", and {} more (--json lists them)", others.len() - 12) } else { String::new() };
        rows.push(("metrics".into(), format!("{shown}{more}")));
    }
    let l = &p["logs"];
    if l.is_object() {
        let lines = l["lines"].as_u64().map_or_else(|| "lines".to_string(), |n| count(n, "line", "lines"));
        let fields: Vec<String> = list(&l["fields"]).iter().filter(|f| !f["field"].as_str().unwrap_or("").starts_with("resource.")).map(|f| {
            let kind = if f["numeric"].as_f64().unwrap_or(0.0) >= NUMERIC_SHARE { "number" } else { "text" };
            format!("{} {}% {kind}", f["field"].as_str().unwrap_or(""), number((f["held"].as_f64().unwrap_or(0.0) * 100.0).round()))
        }).collect();
        let more = l["fields_more"].as_u64().filter(|n| *n > 0).map(|n| format!(", and {n} more")).unwrap_or_default();
        let of = if l["more"] == true { format!("of the newest {}", l["read"]) } else { "of them all".into() };
        let idle = if l["lines"].as_u64().is_some_and(|n| (n as f64) < infr_server::generate::evidence::IDLE_BELOW) { ", idle" } else { "" };
        rows.push(("lines".into(), format!("{lines} in the window{idle}; {of}: {}{more}", fields.join(", "))));
        let resource: Vec<String> = list(&l["fields"]).iter().filter_map(|f| f["field"].as_str()?.strip_prefix("resource.")).map(str::to_string).collect();
        let mut said = Vec::new();
        if let Some(r) = l["route_field"].as_str() {
            said.push(format!("route {r}"));
        }
        if let Some(d) = l["duration_field"].as_object() {
            said.push(format!("duration {} in {}", d["field"].as_str().unwrap_or(""), d["unit"].as_str().unwrap_or("")));
        }
        let events = strs(&l["event_names"]);
        if !events.is_empty() {
            said.push(format!("events {}", events.join(" ")));
        }
        if !resource.is_empty() {
            said.push(format!("resource {}", resource.join(" ")));
        }
        if !said.is_empty() {
            rows.push((String::new(), said.join("; ")));
        }
    }
    let t = &p["traces"];
    if t.is_object() {
        let n = t["count"].as_u64().unwrap_or(0);
        let n = if t["at_least"] == true { format!("at least {n}, the most asked") } else { n.to_string() };
        let (least, most) = (t["spans"]["least"].as_u64().unwrap_or(0), t["spans"]["most"].as_u64().unwrap_or(0));
        let spans = if least == most { format!("{} each", count(least, "span", "spans")) } else { format!("{least} to {most} spans") };
        let roots: Vec<String> = list(&t["roots"]).iter().map(|r| format!("{} ({})", r["name"].as_str().unwrap_or(""), r["traces"])).collect();
        let errors = t["errors"].as_u64().filter(|e| *e > 0).map(|e| format!("; {} with error", count(e, "span", "spans"))).unwrap_or_default();
        let idle = if (t["count"].as_u64().unwrap_or(0) as f64) < infr_server::generate::evidence::IDLE_BELOW { ", idle" } else { "" };
        rows.push(("traces".into(), format!("{n}{idle}, {spans}{errors}; roots {}", roots.join(", "))));
    }
    if let Some(c) = p["clients"].as_object() {
        let places = c["geo_field"].as_str().map(|g| format!("; places {g}")).unwrap_or_default();
        let of = c.get("of_newest").and_then(Value::as_u64).map(|n| format!(" in the newest {n} lines")).unwrap_or_default();
        rows.push(("clients".into(), format!("{}: {} distinct{of}{places}", c["field"].as_str().unwrap_or(""), c["distinct"])));
    }
    for g in list(&p["gpu"]) {
        rows.push(("gpu".into(), format!("{}: largest {}", g["name"].as_str().unwrap_or(""), number(g["max"].as_f64().unwrap_or(0.0)))));
    }
    for (i, f) in list(&p["fits"]).iter().enumerate() {
        rows.push((if i == 0 { "fits".into() } else { String::new() }, format!("{}: {}", f["panel"].as_str().unwrap_or(""), f["what"].as_str().unwrap_or(""))));
        rows.push((String::new(), format!("  {}", ask_words(&f["query"]))));
    }
    rows
}

/// For a person: what is not whole first, then each part, the connections, the dashboards,
/// the generator, and where it was read from.
pub fn discover_text(v: &Value) -> Text {
    let mut out = String::new();
    let project = v["project"].as_str().unwrap_or("");
    if v["complete"] == false {
        out.push_str("NOT WHOLE: what follows is only what was read, because\n");
        for s in strs(&v["said"]) {
            out.push_str(&format!("  {s}\n"));
        }
        out.push('\n');
    }
    let w = &v["window"];
    out.push_str(&format!("{project}  {}  project version {}, K {}, from {} to {}\n", v["title"].as_str().unwrap_or(""), v["version"], w["k"], utc(w["from"].as_u64().unwrap_or(0)), utc(w["to"].as_u64().unwrap_or(0))));
    let mut head = Vec::new();
    match v["state"].as_object() {
        Some(s) if s["ready"] == true => head.push(format!("ready, {}", count(s["tokens"].as_u64().unwrap_or(0), "live token", "live tokens"))),
        Some(s) => head.push(format!("not ready: it lacks {}", strs(&s["lacks"]).join(", "))),
        None => {}
    }
    if let Some(l) = v["landing"].as_str() {
        head.push(format!("landing {l}"));
    }
    let enrichers: Vec<String> = list(&v["enrichers"]).iter().map(|e| format!("{} ({})", e["kind"].as_str().unwrap_or(""), strs(&e["fields"]).join(", "))).collect();
    if !enrichers.is_empty() {
        head.push(format!("enrichers {}", enrichers.join(", ")));
    }
    if !head.is_empty() {
        out.push_str(&format!("{}\n", head.join("; ")));
    }
    if let Some(asked) = w["link_k"].as_u64() {
        out.push_str(&format!("note: K {asked} was asked, past the end of the server's log: it is read at its end, K {}, as the page reads it\n", w["k"]));
    }
    for n in strs(&v["notes"]) {
        out.push_str(&format!("note: {n}\n"));
    }
    for p in list(&v["parts"]) {
        out.push('\n');
        let id = p["id"].as_str().unwrap_or("");
        let idle = if p["sends_nothing"] == true {
            ": sends nothing in this window".to_string()
        } else if p["sends_nothing"].is_null() {
            ": what it sends is not known, as a question of it was not answered".to_string()
        } else if p["idle"] == true {
            "; idle: fewer than 10 of anything in this window, so no panel fits it".to_string()
        } else {
            String::new()
        };
        out.push_str(&format!("{id}  {}{idle}\n", what_it_is(p)));
        let rows = part_rows(p);
        let wide = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
        for (label, words) in rows {
            out.push_str(&format!("  {label:wide$}  {words}\n"));
        }
    }
    out.push('\n');
    let mut rows: Vec<(String, String)> = Vec::new();
    for s in list(&v["unclaimed"]) {
        rows.push(("unclaimed".into(), format!("{} from {}: sent with the project's token, and no part claims it ({})", s["service"].as_str().unwrap_or("?"), s["sender"].as_str().unwrap_or("?"), strs(&s["signals"]).join(", "))));
    }
    for n in list(&v["near"]) {
        rows.push(("outside".into(), format!("{} from {} matches part {}, and is not the project's: {}", n["source"]["service"].as_str().unwrap_or("?"), n["source"]["sender"].as_str().unwrap_or("?"), n["part"].as_str().unwrap_or(""), n["source"]["why"].as_str().unwrap_or(""))));
    }
    match v["edges"].as_array() {
        Some(edges) if edges.is_empty() => rows.push(("connections".into(), "none between the parts on the map in the 5 minutes before the end".into())),
        Some(edges) => {
            for (i, e) in edges.iter().enumerate() {
                rows.push((if i == 0 { "connections".into() } else { String::new() }, format!("{} -> {}: {} in the 5 minutes before the end", e["from_part"].as_str().unwrap_or(""), e["to_part"].as_str().unwrap_or(""), e["connections"])));
            }
        }
        None => {}
    }
    match v["dashboards"].as_array() {
        None => rows.push(("dashboards".into(), "not read".into())),
        Some(all) if all.is_empty() => rows.push(("dashboards".into(), "none yet".into())),
        Some(all) => {
            // The landing first, then the rest in the server's order: as they are now, said so
            // when the version read is not the project's current one.
            let label = if v["current_version"].as_u64().is_some_and(|c| Some(c) != v["version"].as_u64()) { "dashboards now" } else { "dashboards" };
            let mut all: Vec<&Value> = all.iter().collect();
            all.sort_by_key(|d| d["landing"] != true);
            let names: Vec<String> = all.iter().map(|d| format!("{} ({}{})", d["slug"].as_str().unwrap_or(""), if d["landing"] == true { "landing, " } else { "" }, count(d["panels"].as_u64().unwrap_or(0), "panel", "panels"))).collect();
            let wide = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
            for (i, (d, name)) in all.iter().zip(&names).enumerate() {
                let note = d["note"].as_str().filter(|n| !n.is_empty()).map(|n| format!(": {n}")).unwrap_or_default();
                rows.push((if i == 0 { label.into() } else { String::new() }, format!("{name:wide$}  version {} by {}, {}{note}", d["version"], d["author"].as_str().unwrap_or("?"), utc(d["at_ns"].as_u64().unwrap_or(0)))));
            }
        }
    }
    let g = &v["generator"];
    let generator = if g["present"] == false {
        g["words"].as_str().unwrap_or("").to_string()
    } else if let Some(would) = g["would_write"].as_object() {
        format!("would write \"{}\", {}: {} (infr generate {project} --dry shows it)", would["title"].as_str().unwrap_or(""), count(would["panels"].as_u64().unwrap_or(0), "panel", "panels"), would["types"].as_str().unwrap_or(""))
    } else if let Some(why) = g["why_not"].as_str() {
        format!("would write nothing: {why}")
    } else {
        format!("not read: {}", g["words"].as_str().unwrap_or(""))
    };
    rows.push(("generator".into(), generator));
    for (i, f) in list(&v["fits"]).iter().enumerate() {
        rows.push((if i == 0 { "fits".into() } else { String::new() }, format!("{}: {}", f["panel"].as_str().unwrap_or(""), f["what"].as_str().unwrap_or(""))));
    }
    rows.push(("read from".into(), format!("GET /v1/projects/{project}, its state, dashboards and generated; /v1/app/sources; and for each part /v1/app/metrics, /v1/app/metrics/values, /v1/app/logs and /v1/app/traces: {} questions", v["asked"])));
    let wide = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
    for (label, words) in rows {
        out.push_str(&format!("{label:wide$}  {words}\n"));
    }
    out.push_str(&format!("each fit is a query, as infr ask takes it: infr ask KIND FIELD=VALUE… --project {project}\n"));
    Text::out(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(attrs: Value) -> Value {
        json!({ "attrs": attrs, "resource": { "service.name": "web" }, "event_name": "", "severity": "INFO", "trace_id": "" })
    }

    #[test]
    fn fields_are_counted_the_most_held_first() {
        let mut lines: Vec<Value> = (0..9).map(|i| line(json!({ "route": "/a", "duration_ms": format!("{}", 10 + i) }))).collect();
        lines.push(line(json!({ "route": "/healthz", "duration_ms": "slow", "client_ip": "192.0.2.7" })));
        let f = fields_of(&lines, &[]);
        let names: Vec<&str> = f.fields.iter().filter_map(|x| x["field"].as_str()).collect();
        assert_eq!(names, vec!["attr.duration_ms", "attr.route", "severity", "resource.service.name", "attr.client_ip"]);
        assert_eq!(f.fields[0]["numeric"], json!(0.9));
        assert_eq!((f.fields[0]["min"].as_f64(), f.fields[0]["max"].as_f64()), (Some(10.0), Some(18.0)));
        assert_eq!(f.fields[1]["numeric"], json!(0.0));
        assert_eq!(f.fields[1]["values"][0], json!({ "value": "/a", "lines": 9 }));
        assert_eq!(f.fields[4]["held"], json!(0.1));
        assert_eq!(f.route_field.as_deref(), Some("attr.route"));
        assert_eq!(f.duration_field, Some(("attr.duration_ms".to_string(), "ms")));
        assert_eq!(f.health, vec!["/healthz".to_string()]);
        assert_eq!(f.client_field.as_deref(), Some("attr.client_ip"));
    }

    #[test]
    fn at_most_fifty_fields_and_the_rest_counted() {
        let attrs: Map<String, Value> = (0..60).map(|i| (format!("k{i:02}"), json!("x"))).collect();
        let f = fields_of(&[line(Value::Object(attrs))], &[]);
        assert_eq!((f.fields.len(), f.more), (MAX_FIELDS, 60 + 2 - MAX_FIELDS));
    }

    #[test]
    fn a_query_as_ask_takes_it() {
        let q = json!({ "kind": "app-series", "name": "x_total", "fn": "rate", "by": ["label.route"], "where": ["label.route!~/healthz|/readyz"], "window_s": 60 });
        assert_eq!(ask_words(&q), "app-series name=x_total fn=rate by=label.route 'where=label.route!~/healthz|/readyz' window_s=60");
    }
}

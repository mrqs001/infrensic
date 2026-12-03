//! A landing dashboard written from evidence alone.
//!
//! **What makes what.** The busiest part supplies traffic and latency. Each part can also
//! supply database metrics, host resources, or log rates and observed error levels:
//! - the drawing, `flow`, of two parts or more, or of one with a connection: each part with its
//!   figures (its rate, its p95 with `slow_above`, its share failed with `failing_above`), and the
//!   map's edges with no rate. The project's one part with no counterpart, when it has exactly
//!   one, stands for the outside, and says no more than the lines say of it: when some part's
//!   lines name client addresses it is drawn first with the count of distinct addresses, and an
//!   edge goes from it only to a part whose own request lines name one, at the rate of those
//!   lines, "requests naming a client address, a second". A part known only by a counter or a
//!   histogram has no edge from it, and its own request rate stays on the part. With no address
//!   seen, the outside has no figure and no edge;
//! - the instruments, for the busiest part alone: the one with the largest counter increase, else
//!   the most observations of a duration histogram, else the most lines. An HTTP counter gives
//!   `requests`, `failed`, `answered` and `failures`, each leaving the health routes out; a
//!   histogram with no counter gives them from its `count_rate` (`failed` and the rest only with
//!   a status label); a histogram gives `latency` and, with a route label, `route-latency`; lines
//!   alone give `lines`, and their duration field `latency`; lines with a route field give
//!   `routes`, and with a duration field `slowest`, else the counter's and the histogram's do;
//! - `parts`, health tiles, when two parts or more have figures; `people` and `places` of client
//!   addresses; `slowest-requests` of spans; `gpu` of a GPU metric; the variable `route` of a
//!   counter's route label with two routes or more besides health.
//!
//! Latency is read only from a duration histogram or a duration field, in the unit the evidence
//! gives: slow above 1 s is written `1` in seconds and `1000` in milliseconds. A part's request
//! lines are those that name a route (`FIELD?`): they are counted whole, by a query of their own.
//! A quantile is a query apart, of the timed lines alone: those whose duration field is a number
//! (`FIELD>=0`), of the event that holds it, so a line of another event is neither read nor said
//! as left out. The slowest requests leave the health routes out by their span's name. A
//! heatmap or an `html` panel is never made, nor a `trace` panel on the grid.
//!
//! **The drawer** holds what a click opens beside the board, and nothing new is ever
//! placed on the grid for it: `request`, a `trace` panel of `$trace`, which a row of
//! `slowest-requests` opens with its trace (the variable `trace`, a log-values of `trace_id`);
//! and for each drawn part that sent lines, `PART-lines`, its newest lines with the fields its
//! evidence names, which its part opens first. A drawer panel is half the board wide, and
//! nothing on the grid opening it any more takes it away (`tidied`).
//!
//! The drawing comes first. Traffic, latency, errors, people, databases, resources and logs
//! each share one row. On a landing with several charts, distribute the available height
//! among those rows. The drawer has its own layout.
//!
//! The current generated landing contributes candidates for the next run. Check its queries
//! again, drop figures that no longer answer and use the connections on the current map.
//!
//! **A query id names one measure for good:** its kind, metric or field, function or aggregates,
//! and the unit its figures give it. A new measure under an id the kept panel has for another is
//! given a fresh id, so an old query and its figures leave or stay together. **A panel reads at
//! most 16 queries,** the union's as a run's: a figure is added only when every query it reads
//! is there or fits, and what does not fit is left out, in words (`landing_and_words`).
//!
//! The same evidence gives the same document: nothing here reads a clock, makes an id at random,
//! or follows a map's order into the output. Its text is `serde_json::to_string_pretty` of the
//! value with a final newline, as the starter's is: the caller writes it so.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::generate::evidence::{ClientsSeen, DurationHistogram, DurationUnit, Evidence, GpuSeen, HttpCounter, LogsSeen, PartIs, PartSeen, SpansSeen};
use crate::projects::Project;

/// A p95 over this many seconds is slow.
pub const SLOW_ABOVE_S: u64 = 1;
/// A share failed over this is failing.
pub const FAILING_ABOVE: f64 = 0.05;
/// A panel's queries, at most, as the schema takes them.
const MAX_QUERIES: usize = 16;
/// The whole landing, including its drawer, fits the dashboard schema.
const MAX_PANELS: usize = 100;
/// An id, at most, as the schema's names take them.
const MAX_ID: usize = 63;
const COLUMNS: u64 = 24;
/// A drawer panel's width, half the board's; the request's and the lines' heights; the lines asked.
const DRAWER_W: u64 = 12;
const REQUEST_H: u64 = 10;
const LINES_H: u64 = 12;
const LINES: u64 = 200;

/// The landing the evidence makes for `project`, an `infrensic.dashboard/1` document; or `None`
/// when the evidence is incomplete or makes no panel. `kept` is the generator's own current
/// document, when there is one. Its surviving panels are candidates alongside new ones.
///
/// `None` says nothing of why: a caller says it from the evidence, its `said` when it is
/// incomplete, and "nothing in it makes a panel" otherwise.
pub fn landing(evidence: &Evidence, project: &Project, kept: Option<&Value>) -> Option<Value> {
    landing_and_words(evidence, project, kept).0
}

/// [`landing`]'s document, and what it left out, in sentences: each figure that a panel's 16
/// queries did not hold, and each panel that did not fit the merged landing.
pub fn landing_and_words(evidence: &Evidence, project: &Project, kept: Option<&Value>) -> (Option<Value>, Vec<String>) {
    document(evidence, project, kept, true)
}

pub(crate) fn document(evidence: &Evidence, project: &Project, kept: Option<&Value>, checked: bool) -> (Option<Value>, Vec<String>) {
    if !evidence.complete {
        return (None, Vec::new());
    }
    let mut surviving = kept.map(|doc| still_the_projects(doc, project));
    if evidence.probing && let Some((panels, _)) = &mut surviving {
        for p in panels.iter_mut().filter(|p| p["type"] == "living-drawing") {
            if let Some(options) = p["options"].as_object_mut() { options.remove("edges"); }
        }
    }
    let mut made = made(evidence, project, surviving.as_ref().map_or(&[], |(panels, _)| panels.as_slice()));
    supporting_parts(evidence, project, &mut made);
    // Current measurements can restore a series trimmed on the last run and change its source.
    if evidence.probing && let Some((old, variables)) = &mut surviving {
        for v in variables.iter_mut() {
            if let Some(current) = made.variables.iter().find(|new| new["name"] == v["name"]) {
                v.clone_from(current);
            }
        }
        old.retain(|p| !made.panels.iter().any(|new| new["id"] == p["id"] && entries_key(p).is_none()));
    }
    let mut said = std::mem::take(&mut made.said);
    let (panels, variables) = match surviving {
        Some((panels, variables)) => union(panels, variables, made, &mut said),
        None => (made.panels, made.variables),
    };
    let (mut panels, mut variables) = tidied(panels, variables);
    if panels.len() > MAX_PANELS {
        // Keep a usable panel already on the board first, then new grid panels before drawers.
        let kept_ids: BTreeSet<&str> = kept.into_iter().flat_map(|d| list(d, "panels")).filter_map(|p| p["id"].as_str()).collect();
        let mut order: Vec<usize> = (0..panels.len()).collect();
        order.sort_by_key(|&i| {
            let p = &panels[i];
            (!kept_ids.contains(p["id"].as_str().unwrap_or_default()), crate::schema::in_drawer(p))
        });
        let omitted: BTreeSet<_> = order[MAX_PANELS..].iter().map(|&i| panels[i]["id"].as_str().unwrap_or_default().to_string()).collect();
        said.push(format!("a dashboard holds at most {MAX_PANELS} panels: left out {}", omitted.iter().cloned().collect::<Vec<_>>().join(", ")));
        panels.retain(|p| !omitted.contains(p["id"].as_str().unwrap_or_default()));
        (panels, variables) = tidied(panels, variables);
    }
    if checked && evidence.probing {
        said.extend(evidence.unchecked_words());
        panels.retain(|p| !evidence.unchecked.contains_key(p["id"].as_str().unwrap_or_default()));
        (panels, variables) = tidied(answered_panels(panels, evidence, &mut said), variables);
        variables.retain(|v| panels.iter().any(|p| uses(&p["queries"].to_string()).contains(&v["name"].as_str().unwrap_or_default())));
    }
    if panels.is_empty() {
        return (None, said);
    }
    let mut doc = Map::new();
    doc.insert("schema".into(), json!("infrensic.dashboard/1"));
    doc.insert("title".into(), json!(project.title));
    doc.insert("project".into(), json!(project.name));
    let age = evidence.to_ns.saturating_sub(evidence.first_ns.unwrap_or(evidence.from_ns).max(evidence.from_ns));
    let range = [(900, "15m"), (3600, "1h"), (21600, "6h"), (86400, "24h")].into_iter()
        .find(|(seconds, _)| age <= seconds * 1_000_000_000u64).map_or("24h", |(_, name)| name);
    doc.insert("time".into(), json!({ "default": range }));
    if !variables.is_empty() {
        doc.insert("variables".into(), Value::Array(variables));
    }
    doc.insert("panels".into(), Value::Array(landing_layout(panels, checked, &mut said)));
    (Some(Value::Object(doc)), said)
}

/// Only keep a figure when every side of it answered, and a chart entry when its own query did.
fn answered_panels(mut panels: Vec<Value>, e: &Evidence, said: &mut Vec<String>) -> Vec<Value> {
    panels.retain_mut(|p| {
        let id = p["id"].as_str().unwrap_or_default();
        let empty = e.empty.get(id).map(Vec::as_slice).unwrap_or_default();
        if empty.is_empty() && entries_key(p).is_none() {
            return true;
        }
        let has = |id: &str| !empty.iter().any(|q| q == id);
        let figure = |f: &Value| reads(f).into_iter().all(&has);
        if let Some(key) = entries_key(p) {
            for entry in p["options"][key].as_array_mut().into_iter().flatten() {
                if let Some(figures) = entry.get_mut("figures").and_then(Value::as_array_mut) {
                    figures.retain(&figure);
                    let resource = |f: &Value| matches!(f["value"]["field"].as_str(), Some("cpu_cores" | "memory_working_set_bytes" | "memory_rss_bytes"));
                    if figures.iter().any(|f| !resource(f)) {
                        figures.retain(|f| !resource(f));
                    } else {
                        figures.truncate(1);
                    }
                    if figures.is_empty() {
                        entry.as_object_mut().expect("entry").remove("figures");
                    }
                }
            }
            if key == "tiles" {
                p["options"][key].as_array_mut().expect("tiles").retain(|t| !list(t, "figures").is_empty());
                if list(&p["options"], key).is_empty() {
                    return false;
                }
            } else {
                for edge in p["options"].get_mut("edges").and_then(Value::as_array_mut).into_iter().flatten() {
                    if edge.get("rate").is_some_and(|r| !figure(r)) {
                        edge.as_object_mut().expect("edge").remove("rate");
                    }
                }
            }
        } else if p["type"] == "timeseries" {
            if let Some(entries) = p["options"].get_mut("series").and_then(Value::as_array_mut) {
                entries.retain(|entry| entry["query"].as_str().is_some_and(&has));
            }
            if p["id"] == "answered" && empty.iter().any(|q| q == "failed") {
                p["title"] = json!("Answered requests a second");
            }
        } else {
            return false;
        }
        let used = entries_key(p).map(|_| figures_in(p).into_iter().flat_map(reads).map(str::to_string).collect::<BTreeSet<_>>());
        if let Some(q) = p.get_mut("queries").and_then(Value::as_array_mut) {
            q.retain(|q| q["id"].as_str().is_some_and(|id| has(id) && used.as_ref().is_none_or(|u| u.contains(id))));
            if q.is_empty() {
                p.as_object_mut().expect("panel").remove("queries");
                return p["type"] == "living-drawing" && !list(&p["options"], "edges").is_empty();
            }
        }
        p["type"] != "living-drawing" || !list(p, "queries").is_empty() || !list(&p["options"], "edges").is_empty()
    });
    let metric_errors = panels.iter().any(|p| p["id"] == "failures");
    let log_errors = panels.iter().any(|p| p["id"] == "http-errors");
    let mut trace_shown = false;
    panels.retain(|p| match p["id"].as_str().unwrap_or_default() {
        "http-errors" => !metric_errors,
        id if id.starts_with("failed-traces-") => {
            let show = !metric_errors && !log_errors && !trace_shown;
            trace_shown |= show;
            show
        }
        _ => true,
    });
    if !metric_errors && !log_errors && !trace_shown && !panels.iter().any(|p| p["id"] == "failed") {
        if e.unchecked.keys().any(|id| matches!(id.as_str(), "failed" | "failures" | "http-errors") || id.starts_with("failed-traces-")) {
            return panels;
        }
        said.push("No HTTP error panel was written. No request metric, log status or failed span answered with errors in this window.".into());
    }
    panels
}

// ---- What each part sent that is busy enough to show. ----

/// The first of the largest: ties go to the earlier, so the reader's order never decides.
fn largest<'a, T>(items: impl IntoIterator<Item = &'a T>, size: impl Fn(&T) -> f64) -> Option<&'a T> {
    items.into_iter().fold(None, |best: Option<&T>, item| match best {
        Some(b) if size(b) >= size(item) => Some(b),
        _ => Some(item),
    })
}

/// One part, and what of it is not idle.
struct Busy<'a> {
    index: usize,
    id: &'a str,
    /// What its made ids begin with when its own id leaves no room: see `id`.
    stem: String,
    /// A part with no counterpart: no workload and no source.
    none: bool,
    counter: Option<&'a HttpCounter>,
    histogram: Option<&'a DurationHistogram>,
    logs: Option<&'a LogsSeen>,
    spans: Option<&'a SpansSeen>,
    clients: Option<&'a ClientsSeen>,
    gpu: Option<&'a GpuSeen>,
}

impl<'a> Busy<'a> {
    /// The part at `index`, among parts whose own ids are `ids`.
    fn of(index: usize, p: &'a PartSeen, ids: &BTreeSet<&str>) -> Busy<'a> {
        let gpu: Vec<&GpuSeen> = p.gpu.iter().filter(|g| !g.idle()).collect();
        // `p{index}`, or the first `p{index}-N` that is no part's own id: the made ids of two parts
        // then differ, whatever their parts are called.
        let stem = std::iter::once(format!("p{index}")).chain((2..).map(|n| format!("p{index}-{n}"))).find(|s| !ids.contains(s.as_str())).expect("names without end");
        Busy {
            index,
            id: &p.id,
            stem,
            none: p.is == PartIs::None,
            counter: largest(p.counters.iter().filter(|c| !c.idle()), |c| c.increase),
            histogram: largest(p.histograms.iter().filter(|h| !h.idle()), |h| h.count),
            logs: p.logs.as_ref().filter(|l| !l.idle()),
            spans: p.spans.as_ref().filter(|s| !s.idle()),
            // Addresses are read from lines: with the lines idle, so are they.
            clients: p.clients.as_ref().filter(|c| !c.idle() && p.logs.as_ref().is_some_and(|l| !l.idle())),
            // Utilisation before memory, when both are busy.
            gpu: gpu.iter().find(|g| g.name.to_ascii_lowercase().contains("util")).or(gpu.first()).copied(),
        }
    }

    /// An id of this part's own, `PART-WHAT`, within the schema's 63 characters, else `STEM-WHAT`.
    /// Unique among the ids made: no WHAT has a `-`, so two ids are one only with one PART or
    /// STEM, and a stem is no part's id and no other part's stem.
    fn id(&self, what: &str) -> String {
        let id = format!("{}-{what}", self.id);
        if id.len() <= MAX_ID { id } else { format!("{}-{what}", self.stem) }
    }

    /// Where its requests are counted from: its counter, else its histogram's count.
    fn rate(&self) -> Option<Rate<'a>> {
        match (self.counter, self.histogram) {
            (Some(c), _) => Some(Rate { name: &c.name, func: "rate", status_key: c.status_key.as_deref(), route_key: c.route_key.as_deref(), health: c.route_key.as_deref().and_then(|k| self.health_on(k)) }),
            (None, Some(h)) => Some(Rate { name: &h.name, func: "count_rate", status_key: h.status_key.as_deref(), route_key: h.route_key.as_deref(), health: None }),
            _ => None,
        }
    }

    /// The condition that leaves the counter's health routes out, on a label or field `key`
    /// (`label.route`, `attr.route`); none when the counter saw no health route.
    fn health_on(&self, key: &str) -> Option<String> {
        let c = self.counter?;
        if c.health_routes.is_empty() {
            return None;
        }
        let key = if key.starts_with("attr.") { key.to_string() } else { format!("label.{key}") };
        Some(format!("{key}!~{}", c.health_routes.join("|")))
    }

    /// The health condition on the histogram's route label, when it is the counter's.
    fn histogram_health(&self) -> Option<String> {
        let (c, h) = (self.counter?, self.histogram?);
        c.route_key.as_deref().filter(|k| Some(*k) == h.route_key.as_deref()).and_then(|k| self.health_on(k))
    }

    /// The routes besides health the counter saw.
    fn routes(&self) -> usize {
        self.counter.map_or(0, |c| c.routes.iter().filter(|r| !c.health_routes.contains(r)).count())
    }

    /// The health routes as a span name ends with them, `METHOD ROUTE`: none without a counter.
    fn health_spans(&self) -> Option<String> {
        let c = self.counter.filter(|c| !c.health_routes.is_empty())?;
        Some(format!("name!~({})$", c.health_routes.join("|")))
    }

    fn is_busy(&self) -> bool {
        self.counter.is_some() || self.histogram.is_some() || self.logs.is_some() || self.spans.is_some() || self.clients.is_some() || self.gpu.is_some()
    }
}

/// Where a part's requests are counted from.
struct Rate<'a> {
    name: &'a str,
    func: &'static str,
    status_key: Option<&'a str>,
    route_key: Option<&'a str>,
    health: Option<String>,
}

/// A duration's unit as written, and slow above 1 s in it.
fn slow(unit: DurationUnit) -> (&'static str, Value) {
    match unit {
        DurationUnit::S => ("s", json!(SLOW_ABOVE_S)),
        DurationUnit::Ms => ("ms", json!(SLOW_ABOVE_S * 1000)),
    }
}

/// The lines of one event, by the row's own field or the attribute: a reader may find the name
/// in either.
fn event_of(l: &LogsSeen) -> Vec<String> {
    l.event_name.as_ref().map(|e| vec![format!("event_name={e}"), format!("attr.event_name={e}")]).unwrap_or_default()
}

// ---- Queries. ----

/// An object of the pairs given, leaving out an empty list and an absent value.
fn object(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().filter(|(_, v)| !(v.is_null() || v.as_array().is_some_and(Vec::is_empty))).map(|(k, v)| (k.to_string(), v)).collect())
}

fn conditions(items: impl IntoIterator<Item = Option<String>>) -> Value {
    Value::Array(items.into_iter().flatten().map(Value::String).collect())
}

/// An app series of `name` read by `func`, over 60 s unless said.
fn series(id: &str, name: &str, func: &str, part: &str, window: u64, wheres: Value, more: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![("id", json!(id)), ("kind", json!("app-series")), ("name", json!(name)), ("fn", json!(func)), ("window_s", json!(window)), ("part", json!(part)), ("where", wheres)];
    pairs.extend(more);
    object(pairs)
}

fn log_stats(id: &str, part: Option<&str>, agg: Vec<String>, more: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![("id", json!(id)), ("kind", json!("log-stats")), ("part", part.map_or(Value::Null, |p| json!(p))), ("agg", json!(agg))];
    pairs.extend(more);
    object(pairs)
}

fn quantile(field: &str, q: &str) -> String {
    format!("quantile:{field}:{q}")
}

pub(crate) fn panel(id: &str, kind: &str, title: &str, options: Value, queries: Vec<Value>) -> Value {
    object(vec![("id", json!(id)), ("type", json!(kind)), ("title", json!(title)), ("grid", json!({ "x": 0, "y": 0, "w": COLUMNS, "h": 4 })), ("options", options), ("queries", Value::Array(queries))])
}

/// A panel in the board's drawer: never on the grid, `h` rows high and half the
/// board wide when it opens.
fn in_the_drawer(id: &str, kind: &str, title: &str, h: u64, options: Value, queries: Vec<Value>) -> Value {
    object(vec![("id", json!(id)), ("type", json!(kind)), ("title", json!(title)), ("drawer", json!(true)), ("grid", json!({ "x": 0, "y": 0, "w": DRAWER_W, "h": h })), ("options", options), ("queries", Value::Array(queries))])
}

/// A part's lines, newest first, with the fields its evidence names: its route and its duration.
fn lines_panel(b: &Busy, l: &LogsSeen, kept: &[Value], taken: &mut BTreeSet<String>) -> Value {
    let fields: Vec<&str> = [l.route_field.as_deref(), l.duration_field.as_ref().map(|d| d.field.as_str())].into_iter().flatten().collect();
    let options = if fields.is_empty() { Value::Null } else { json!({ "fields": fields }) };
    let queries = vec![json!({ "id": "lines", "kind": "app-logs", "part": b.id, "limit": LINES })];
    // A kept drawer belongs to its query, even if its old fallback id now names another part.
    let old = kept.iter().find(|p| p["drawer"] == true && p["type"] == "logs" && list(p, "queries") == queries);
    let id = match old.and_then(|p| p["id"].as_str()) {
        Some(id) => id.to_string(),
        None => {
            let id = b.id("lines");
            if taken.contains(&id) { fresh_id(&id, taken) } else { id }
        }
    };
    taken.insert(id.clone());
    in_the_drawer(&id, "logs", &format!("Lines of {}", b.id), LINES_H, options, queries)
}

// ---- A part's figures, in the drawing and in its tile. ----

/// The lines whose field is a number: a quantile or an average reads only those, so that a line
/// of another event, which lacks the field, is neither read nor said as left out. A duration is
/// never below 0.
fn numeric(field: &str) -> String {
    format!("{field}>=0")
}

/// The lines that have a field: a route ranks only the lines that name one.
fn present(field: &str) -> String {
    format!("{field}?")
}

/// A part's figures, and the queries they read: its rate, its p95 and its share failed, each from
/// what it sent that is busy. A part that sent nothing busy has none. Lines that name a route are
/// its requests, counted whole by a query of their own; their p95 is of the timed ones alone, by
/// another.
fn figures_of(b: &Busy) -> (Vec<Value>, Vec<Value>) {
    let (mut figures, mut queries) = (Vec::new(), Vec::new());
    let rate = b.rate();
    let route = b.logs.and_then(|l| l.route_field.as_deref());
    if let Some(r) = &rate {
        let id = b.id("rate");
        queries.push(series(&id, r.name, r.func, b.id, 60, conditions([r.health.clone()]), vec![]));
        figures.push(json!({ "value": { "query": id }, "unit": "req/s", "label": "requests a second", "tone": "traffic" }));
    } else if b.logs.is_some() {
        // Every request line, or with no route field every line: no number or event is asked of them.
        let (id, figure) = match route {
            Some(_) => {
                let id = b.id("requests");
                let figure = json!({ "value": { "query": id, "field": "count" }, "unit": "req/s", "label": "requests, over the range", "tone": "traffic", "per_second": true });
                (id, figure)
            }
            None => {
                let id = b.id("lines");
                let figure = json!({ "value": { "query": id, "field": "count" }, "unit": "lines/s", "label": "lines, over the range", "per_second": true });
                (id, figure)
            }
        };
        queries.push(log_stats(&id, Some(b.id), vec!["count".into()], vec![("where", conditions([route.map(present)]))]));
        figures.push(figure);
    }
    if let Some(h) = b.histogram {
        let id = b.id("p95");
        let (unit, above) = slow(h.unit);
        queries.push(series(&id, &h.name, "quantile", b.id, 60, conditions([b.histogram_health()]), vec![("q", json!(0.95))]));
        figures.push(json!({ "value": { "query": id }, "unit": unit, "slow_above": above, "label": "p95" }));
    } else if let Some((l, field)) = b.logs.and_then(|l| Some((l, l.duration_field.as_ref()?))) {
        // The timed request lines: those that hold a number in the field, of its event.
        let (id, agg) = (b.id("durations"), quantile(&field.field, "0.95"));
        let (unit, above) = slow(field.unit);
        queries.push(log_stats(&id, Some(b.id), vec![agg.clone()], vec![("where", conditions([route.map(present), Some(numeric(&field.field))])), ("or", json!(event_of(l)))]));
        figures.push(json!({ "value": { "query": id, "field": agg }, "unit": unit, "slow_above": above, "label": "p95 over the range" }));
    }
    if let Some(r) = rate.as_ref().filter(|r| r.status_key.is_some()) {
        let id = b.id("failed");
        queries.push(series(&id, r.name, r.func, b.id, 60, conditions([r.health.clone(), r.status_key.map(|s| format!("label.{s}=~5.."))]), vec![]));
        figures.push(json!({ "value": { "ratio": [id, b.id("rate")] }, "unit": "%", "failing_above": FAILING_ABOVE, "label": "failed with 5xx" }));
    }
    (figures, queries)
}

/// The edge from the outside to a part whose own request lines, those that name a route, name a
/// client address, and the query it reads: the rate of those lines, said as no more than that.
/// None for a part whose lines name no client or no route, or that is known only by a counter or
/// a histogram.
fn addressed(b: &Busy) -> Option<(Value, Value)> {
    let (c, route) = (b.clients?, b.logs?.route_field.as_deref()?);
    let id = b.id("addressed");
    let q = log_stats(&id, Some(b.id), vec!["count".into()], vec![("where", conditions([Some(present(route)), Some(present(&c.field))]))]);
    let rate = json!({ "value": { "query": id, "field": "count" }, "unit": "req/s", "label": "requests naming a client address, a second", "tone": "traffic", "per_second": true });
    Some((rate, q))
}

/// What a figure is called in words: its label, else "a figure".
fn named(f: &Value) -> &str {
    f["label"].as_str().unwrap_or("a figure")
}

/// A panel's queries as they are added to: a figure is added only when every query it reads is
/// there already or fits within the 16 a panel reads; what does not fit is said.
struct Budget {
    /// What the panel is, in words: "the drawing".
    what: &'static str,
    queries: Vec<Value>,
    said: Vec<String>,
}

impl Budget {
    fn of(what: &'static str, queries: Vec<Value>) -> Budget {
        Budget { what, queries, said: Vec::new() }
    }

    fn has(&self, id: &str) -> bool {
        self.queries.iter().any(|q| q["id"] == id)
    }

    /// Adds the queries `figure` reads, from `offered`, when all of them are here or fit: whether
    /// they do. `name` is what is left out, in words, when they do not.
    fn admit(&mut self, figure: &Value, offered: &[Value], name: &str) -> bool {
        let mut need: Vec<Value> = Vec::new();
        for id in reads(figure) {
            if self.has(id) || need.iter().any(|q| q["id"] == id) {
                continue;
            }
            match offered.iter().find(|q| q["id"] == id) {
                Some(q) => need.push(q.clone()),
                None => return false,
            }
        }
        if self.queries.len() + need.len() > MAX_QUERIES {
            self.said.push(format!("{} reads at most {MAX_QUERIES} queries: {name} is left out", self.what));
            return false;
        }
        self.queries.extend(need);
        true
    }
}

// ---- The panels the evidence makes. ----

pub(crate) struct Made {
    pub(crate) panels: Vec<Value>,
    pub(crate) variables: Vec<Value>,
    /// What was left out, in words: a figure past the 16 queries a panel reads.
    pub(crate) said: Vec<String>,
}

pub(crate) fn made(e: &Evidence, project: &Project, kept: &[Value]) -> Made {
    // Only the project's parts, in the evidence's order, which is the project document's.
    let ids: BTreeSet<&str> = e.parts.iter().map(|p| p.id.as_str()).collect();
    let parts: Vec<Busy> = e.parts.iter().filter(|p| project.part(&p.id).is_some()).enumerate().map(|(i, p)| Busy::of(i, p, &ids)).collect();
    let mut panels = Vec::new();
    let mut variables = Vec::new();
    // The busiest part: the most requests counted, else observed, else the most lines.
    let main = largest(parts.iter().filter(|b| b.counter.is_some()), |b| b.counter.map_or(0.0, |c| c.increase))
        .or_else(|| largest(parts.iter().filter(|b| b.histogram.is_some()), |b| b.histogram.map_or(0.0, |h| h.count)))
        .or_else(|| largest(parts.iter().filter(|b| b.logs.is_some()), |b| b.logs.map_or(0.0, |l| l.lines as f64)));
    if let Some(m) = main {
        instruments(m, &mut panels, &mut variables);
    }
    // People, of the busiest part's addresses, else of the part with the most.
    let with_clients = main.filter(|m| m.clients.is_some()).or_else(|| largest(parts.iter().filter(|b| b.clients.is_some()), |b| b.clients.map_or(0.0, |c| c.distinct as f64)));
    let people_query = with_clients.map(|b| {
        let c = b.clients.expect("chosen for its clients");
        // Over the whole project when every part names its addresses by one field.
        let one_field = parts.iter().filter_map(|p| p.clients).all(|o| o.field == c.field);
        let part = (!one_field).then_some(b.id);
        log_stats("clients", part, vec![format!("count_distinct:{}", c.field)], vec![])
    });
    if let Some(q) = &people_query {
        panels.push(panel("people", "stat", "People in the range", json!({ "figure": { "value": { "query": "clients" }, "label": "client addresses in the range", "tone": "traffic" } }), vec![q.clone()]));
    }
    let with_geo = main.filter(|m| m.clients.is_some_and(|c| c.geo_field.is_some())).or_else(|| largest(parts.iter().filter(|b| b.clients.is_some_and(|c| c.geo_field.is_some())), |b| b.clients.map_or(0.0, |c| c.distinct as f64)));
    if let Some(b) = with_geo {
        let geo = b.clients.and_then(|c| c.geo_field.as_deref()).expect("chosen for its geo field");
        // The requests' places, from every line that names a route, when its lines do; else the lines'.
        let route = b.logs.and_then(|l| l.route_field.as_deref());
        let unit = if route.is_none() { "lines" } else { "requests" };
        let q = log_stats("countries", Some(b.id), vec!["count".into()], vec![("by", json!([geo])), ("where", conditions([route.map(present)])), ("sort", json!("count:desc")), ("limit", json!(250))]);
        panels.push(panel("places", "geo", "Where people are", json!({ "by": "country", "unit": unit }), vec![q]));
    }
    let with_spans = main.filter(|m| m.spans.is_some()).or_else(|| largest(parts.iter().filter(|b| b.spans.is_some()), |b| b.spans.map_or(0.0, |s| s.traces as f64)));
    if let Some(b) = with_spans {
        // A row opens its request's waterfall beside the board, in the drawer: the row's trace_id
        // is the variable trace the panel reads. A trace is picked by its spans, so a health
        // check's trace is left out by its span's name, `METHOD ROUTE`.
        let q = object(vec![("id", json!("slowest")), ("kind", json!("traces")), ("order", json!("duration")), ("limit", json!(20)), ("part", json!(b.id)), ("where", conditions([b.health_spans()]))]);
        panels.push(object(vec![("id", json!("slowest-requests")), ("type", json!("table")), ("title", json!("Slowest requests")), ("grid", json!({ "x": 0, "y": 0, "w": COLUMNS, "h": 6 })), ("options", json!({ "opens": ["request"] })), ("queries", json!([q]))]));
        variables.push(json!({ "name": "trace", "title": "Request", "query": { "kind": "log-values", "field": "trace_id", "part": b.id } }));
        panels.push(in_the_drawer("request", "trace", "The request", REQUEST_H, Value::Null, vec![json!({ "id": "trace", "kind": "trace", "trace_id": "$trace" })]));
    }
    let with_gpu = main.filter(|m| m.gpu.is_some()).or_else(|| parts.iter().find(|b| b.gpu.is_some()));
    if let Some(b) = with_gpu {
        let g = b.gpu.expect("chosen for its GPU");
        let by = g.device_key.as_ref().map(|k| json!([format!("label.{k}")])).unwrap_or(Value::Null);
        let q = object(vec![("id", json!("gpu")), ("kind", json!("app-series")), ("name", json!(g.name)), ("fn", json!("max")), ("part", json!(b.id)), ("by", by)]);
        panels.push(panel("gpu", "timeseries", "GPU, by device", Value::Null, vec![q]));
    }
    // The outside: the project's one part with no counterpart, when some part's lines name client
    // addresses. It is drawn first with their distinct count, and an edge goes from it only to a
    // part whose own request lines name one, at the rate of those lines: nothing more is said of it.
    let nones: Vec<&Busy> = parts.iter().filter(|b| b.none).collect();
    let outside = nones.first().copied().filter(|_| nones.len() == 1 && people_query.is_some());
    // Figures, each part's, as many as the drawing's 16 queries hold; then the drawing and the tiles.
    let mut flow = Budget::of("the drawing", Vec::new());
    let mut shown: Vec<(&Busy, Vec<Value>)> = Vec::new();
    let mut edges: Vec<(&str, &str, Option<Value>)> = Vec::new();
    for b in outside.into_iter().chain(parts.iter().filter(|b| outside.is_none_or(|o| o.index != b.index))) {
        let (mut figures, mut queries) = figures_of(b);
        let seen = e.parts.iter().find(|p| p.id == b.id).expect("a drawn part is in the evidence");
        if figures.is_empty() || (e.probing && seen.resource_at_v.is_some()) {
            let id = b.id("usage");
            if let Some(field) = &seen.resource_at_v
                && let Some(crate::projects::Counterpart::Workload(key)) = project.part(b.id).map(|p| &p.is)
            {
                let (unit, label) = match field.as_str() {
                    "cpu_cores" => ("cores", "CPU"),
                    "memory_rss_bytes" => ("bytes", "resident memory"),
                    _ => ("bytes", "memory working set"),
                };
                queries.push(workload_query(&id,key));
                figures.push(json!({"value":{"query":id,"field":field},"unit":unit,"label":label}));
            } else if seen.logs.is_some() && seen.counters.is_empty() && seen.histograms.is_empty() && seen.spans.is_none() {
                queries.push(log_stats(&id, Some(b.id), vec!["count".into()], vec![]));
                figures.push(json!({"value":{"query":id,"field":"count"},"unit":"lines/s","label":"lines a second","per_second":true}));
            } else if let Some((name, (_,label,func,unit))) = seen.instruments.iter().filter_map(|name| Some((name, db_metric(name)?))).find(|(_, (id, ..))| *id != "database-cache") {
                queries.push(series(&id,name,func,b.id,60,Value::Null,vec![]));
                figures.push(json!({"value":{"query":id},"unit":unit,"label":label}));
            }
        }
        if outside.is_some_and(|o| o.index == b.index)
            && let Some(q) = &people_query
        {
            let mut q = q.clone();
            q["id"] = json!(b.id("clients"));
            figures.insert(0, json!({ "value": { "query": b.id("clients") }, "label": "client addresses in the range", "tone": "traffic" }));
            queries.insert(0, q);
        }
        let figures: Vec<Value> = figures.into_iter().filter(|f| flow.admit(f, &queries, &format!("{} of part {}", named(f), b.id))).collect();
        shown.push((b, figures));
        if let Some(o) = outside.filter(|o| o.index != b.index)
            && let Some((rate, q)) = addressed(b)
        {
            let fits = flow.admit(&rate, &[q], &format!("the rate of the edge from {} to {}, which is drawn with none", o.id, b.id));
            edges.push((o.id, b.id, fits.then_some(rate)));
        }
    }
    for x in e.edges.iter().filter(|x| x.connections > 0 && project.part(&x.from_part).is_some() && project.part(&x.to_part).is_some()) {
        if !edges.iter().any(|(from, to, _)| *from == x.from_part && *to == x.to_part) {
            edges.push((&x.from_part, &x.to_part, None));
        }
    }
    let something = parts.iter().any(Busy::is_busy) || shown.iter().any(|(_,f)| !f.is_empty()) || !edges.is_empty();
    let mut said = Vec::new();
    if something && (parts.len() >= 2 || !edges.is_empty()) {
        let instruments: Vec<&str> = ["answered", "failures", "slowest", "route-latency", "routes", "latency"].into_iter().filter(|id| panels.iter().any(|p| p["id"] == *id)).take(3).collect();
        // A part that sent lines opens them, in the drawer, before the busiest part's instruments.
        let mut taken: BTreeSet<String> = kept.iter().filter_map(|p| p["id"].as_str().map(str::to_string)).collect();
        let mut lines = Vec::new();
        let drawn: Vec<Value> = shown
            .iter()
            .map(|(b, figures)| {
                let mut opens = Vec::new();
                if let Some(l) = b.logs {
                    let panel = lines_panel(b, l, kept, &mut taken);
                    opens.push(panel["id"].clone());
                    lines.push(panel);
                }
                if main.is_some_and(|m| m.index == b.index) {
                    opens.extend(instruments.iter().map(|id| json!(id)));
                }
                object(vec![("part", json!(b.id)), ("x", json!(0)), ("y", json!(0)), ("figures", json!(figures)), ("opens", json!(opens))])
            })
            .collect();
        panels.append(&mut lines);
        if edges.len() > 400 {
            said.push(format!("The drawing holds 400 connections. Left out {} more.", edges.len() - 400));
            edges.truncate(400);
        }
        let edges: Vec<Value> = edges.iter().map(|(from, to, rate)| object(vec![("from_part", json!(from)), ("to_part", json!(to)), ("rate", rate.clone().unwrap_or(Value::Null))])).collect();
        said.append(&mut flow.said);
        panels.push(panel("flow", "living-drawing", &project.title, object(vec![("parts", json!(drawn)), ("edges", json!(edges))]), flow.queries.clone()));
    }
    // The outside has no health of its own: no tile. The tiles read what their figures read.
    let with_figures: Vec<&(&Busy, Vec<Value>)> = shown.iter().filter(|(b, f)| !f.is_empty() && outside.is_none_or(|o| o.index != b.index)).collect();
    if with_figures.len() >= 2 {
        let tiles: Vec<Value> = with_figures.iter().map(|(b, figures)| json!({ "part": b.id, "figures": figures })).collect();
        let read: BTreeSet<&str> = with_figures.iter().flat_map(|(_, figures)| figures.iter().flat_map(reads)).collect();
        let queries: Vec<Value> = flow.queries.iter().filter(|q| q["id"].as_str().is_some_and(|id| read.contains(id))).cloned().collect();
        panels.push(panel("parts", "health", "Parts of the app", json!({ "tiles": tiles }), queries));
    }
    Made { panels, variables, said }
}

/// A catalogue name and the measure it reports. A metric is only proposed for its own part.
pub(crate) fn db_metric(name: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    Some(match name.strip_suffix("_total").unwrap_or(name) {
        "pg_stat_database_numbackends" => ("database-connections", "Database connections", "last", "connections"),
        "pg_stat_database_xact_commit" | "pg_stat_database_xact_rollback" => ("database-transactions", "Database transactions", "rate", "/s"),
        "pg_database_size_bytes" | "pg_stat_database_size" => ("database-size", "Database size", "last", "bytes"),
        "pg_stat_database_deadlocks" => ("database-deadlocks", "Database deadlocks", "rate", "/s"),
        "pg_up" => ("database-up", "Database reachable", "last", ""),
        "pg_stat_database_blks_hit" | "pg_stat_database_blks_read" => ("database-cache", "Database cache hit ratio", "rate", "%"),
        _ => return None,
    })
}

fn workload_query(id: &str, key: &infr_resolve::WorkloadKey) -> Value {
    json!({ "id": id, "kind": "workload-metrics", "workload": key })
}

/// Each plot shares one unit. Multiple parts get independently scoped queries and labels.
fn add_series(panels: &mut Vec<Value>, id: &str, title: &str, unit: &str, q: Value, field: Option<&str>, label: &str, said: &mut Vec<String>) {
    let at = panels.iter().position(|p| p["id"] == id).unwrap_or_else(|| {
        panels.push(panel(id, "timeseries", title, json!({ "unit": unit, "series": [] }), vec![]));
        panels.len() - 1
    });
    let p = &mut panels[at];
    if list(p, "queries").len() == MAX_QUERIES {
        said.push(format!("{title} already reads {MAX_QUERIES} queries. Left out {label}."));
        return;
    }
    let entry = object(vec![("query", q["id"].clone()), ("field", json!(field)), ("label", json!(label.chars().take(60).collect::<String>()))]);
    push_to(&mut p["options"], "series", entry);
    push_to(p, "queries", q);
}

fn supporting_parts(e: &Evidence, project: &Project, made: &mut Made) {
    for (i, seen) in e.parts.iter().enumerate() {
        let Some(part) = project.part(&seen.id) else { continue };
        let title = part.title.as_deref().unwrap_or(&part.id);
        let id = format!("p{i}");
        // A quieter part can be the only source of HTTP failures. Keep one measured plot.
        if e.probing {
            for (j, counter) in seen.counters.iter().enumerate() {
                let Some(status) = &counter.status_key else { continue };
                let already_read = made
                    .panels
                    .iter()
                    .filter(|p| p["id"] == "failures")
                    .flat_map(|p| list(p, "queries"))
                    .any(|q| q["part"] == part.id && q["name"] == counter.name);
                if already_read {
                    continue;
                }
                let health = counter
                    .route_key
                    .as_ref()
                    .filter(|_| !counter.health_routes.is_empty())
                    .map(|key| format!("label.{key}!~{}", counter.health_routes.join("|")));
                let field = format!("label.{status}");
                let q = series(
                    &format!("status-{i}-{j}"),
                    &counter.name,
                    "rate",
                    &part.id,
                    300,
                    conditions([health, Some(format!("{field}=~[45][0-9][0-9]"))]),
                    vec![("by", json!([field]))],
                );
                add_series(&mut made.panels, "failures", "Errors by status, a second", "req/s", q, None, title, &mut made.said);
            }
        }
        for (j, name) in seen.instruments.iter().enumerate() {
            if name == "kube_pod_container_status_restarts_total" {
                let q = series(&id, name, "increase", &part.id, 60, Value::Null, vec![]);
                add_series(&mut made.panels, "restarts", "Container restarts per minute", "", q, None, title, &mut made.said);
                continue;
            }
            let Some((panel_id, heading, func, unit)) = db_metric(name) else { continue };
            if panel_id == "database-cache" {
                let cache = format!("database-cache-{i}");
                if !name.contains("blks_hit") || made.panels.iter().any(|p| p["id"] == cache) {
                    continue;
                }
                let Some(read) = seen.instruments.iter().find(|n| n.contains("blks_read")) else { continue };
                // One name-pattern query adds the rates of hits and reads before the ratio.
                let both = format!("~^({name}|{read})$");
                let q = |id, name: &str| series(id, name, "rate", &part.id, 300, Value::Null, vec![]);
                made.panels.push(panel(
                    &cache,
                    "stat",
                    &format!("{heading} · {title}").chars().take(200).collect::<String>(),
                    json!({"figure":{"value":{"ratio":["hits","accesses"]},"unit":"%"}}),
                    vec![q("hits", name), q("accesses", &both)],
                ));
                continue;
            }
            let label = if panel_id == "database-transactions" {
                format!("{title} {}", if name.contains("commit") { "commits" } else { "rollbacks" })
            } else {
                title.to_string()
            };
            let aggregation = if panel_id == "database-up" { vec![("agg", json!("min"))] } else { vec![] };
            let q = series(&format!("p{i}-{j}"), name, func, &part.id, 60, Value::Null, aggregation);
            add_series(&mut made.panels, panel_id, heading, unit, q, None, &label, &mut made.said);
        }
        if let crate::projects::Counterpart::Workload(key) = &part.is {
            for field in &seen.resources {
                let (panel_id, heading, unit) =
                    if field == "cpu_cores" { ("cpu", "CPU by part", "cores") } else { ("memory", "Memory working set by part", "bytes") };
                add_series(&mut made.panels, panel_id, heading, unit, workload_query(&id, key), Some(field), title, &mut made.said);
            }
        }
        if let Some(logs) = &seen.logs {
            if let Some(field) = &logs.status_field {
                let q =
                    log_stats(&id, Some(&part.id), vec!["count".into()], vec![("by", json!([field])), ("where", json!([format!("{field}=~[45][0-9][0-9]")]))]);
                add_series(&mut made.panels, "http-errors", "HTTP errors by status", "requests", q, None, title, &mut made.said);
            }
            if seen.counters.is_empty() && seen.histograms.is_empty() && seen.spans.is_none() && seen.instruments.is_empty() {
                if !made.panels.iter().any(|p| p["id"] == "lines" && p["queries"][0]["part"] == part.id) {
                    let at = made.panels.iter().position(|p| p["id"] == "log-rates").unwrap_or_else(|| {
                        made.panels.push(panel("log-rates", "health", "Log lines a second", json!({"tiles":[]}), vec![]));
                        made.panels.len() - 1
                    });
                    let rates = &mut made.panels[at];
                    if list(rates, "queries").len() < MAX_QUERIES {
                        let rate = json!({"value":{"query":id,"field":"count"},"unit":"lines/s","label":"lines a second","per_second":true});
                        push_to(&mut rates["options"], "tiles", json!({"part":part.id,"figures":[rate]}));
                        push_to(rates, "queries", log_stats(&id, Some(&part.id), vec!["count".into()], vec![]));
                    } else {
                        made.said.push(format!("Log rates already reads {MAX_QUERIES} queries. Left out {title}."));
                    }
                }
                if let Some(field) = &logs.level_field {
                    let q = log_stats(
                        &id,
                        Some(&part.id),
                        vec!["count".into()],
                        vec![("by", json!([field])), ("where", json!([format!("{field}=~(?i)(error|err|fatal|critical|panic).*")]))],
                    );
                    add_series(&mut made.panels, "log-errors", "Log errors by level", "lines", q, None, title, &mut made.said);
                }
            }
        }
        if seen.spans.is_some() && e.probing {
            let filters = [
                "attr.http.response.status_code=~[45][0-9][0-9]",
                "attr.http.status_code=~[45][0-9][0-9]",
                "attr.status_code=~[45][0-9][0-9]",
                "attr.http_status_code=~[45][0-9][0-9]",
                "status=error",
            ];
            let q = json!({"id":"errors","kind":"traces","part":part.id,"order":"errors","or":filters,"limit":20});
            made.panels.push(panel(
                &format!("failed-traces-{i}"),
                "table",
                &format!("{title} failed requests").chars().take(200).collect::<String>(),
                Value::Null,
                vec![q],
            ));
        }
    }
}

/// The busiest part's instruments, and the route variable they read.
fn instruments(m: &Busy, panels: &mut Vec<Value>, variables: &mut Vec<Value>) {
    let part = m.id;
    let rate = m.rate();
    // A route label of two routes or more besides health: the reader picks one, or any.
    let var = m.counter.filter(|_| m.routes() >= 2).and_then(|c| {
        let key = c.route_key.as_deref()?;
        variables.push(json!({ "name": "route", "title": "Route", "any": true, "query": { "kind": "label-values", "metric": c.name, "label": c.route_key, "part": part } }));
        Some(format!("label.{key}=$route"))
    });
    let var_on = |key: Option<&str>| var.clone().filter(|_| key.is_some() && key == m.counter.and_then(|c| c.route_key.as_deref()));
    if let Some(r) = &rate {
        let v = var_on(r.route_key);
        let q = |id: &str, status: Option<String>, window: u64, by: Value| series(id, r.name, r.func, part, window, conditions([r.health.clone(), status, v.clone()]), vec![("by", by)]);
        panels.push(panel("requests", "stat", "Requests a second", json!({ "figure": { "value": { "query": "rate" }, "unit": "req/s", "tone": "traffic" }, "area": { "query": "rate" } }), vec![q("rate", None, 60, Value::Null)]));
        if let Some(status) = r.status_key {
            let five = || Some(format!("label.{status}=~5.."));
            panels.push(panel("failed", "ring", "Failed with 5xx", json!({ "figure": { "value": { "ratio": ["failed", "rate"] }, "unit": "%", "failing_above": FAILING_ABOVE }, "of": 1 }), vec![q("failed", five(), 60, Value::Null), q("rate", None, 60, Value::Null)]));
            panels.push(panel(
                "answered",
                "timeseries",
                "Answered and failed, a second",
                json!({ "unit": "req/s", "series": [{ "query": "answered", "label": "answered, 2xx to 4xx", "state": "fine" }, { "query": "failed", "label": "failed, 5xx", "state": "failing" }] }),
                vec![q("answered", Some(format!("label.{status}!~5..")), 60, Value::Null), q("failed", five(), 60, Value::Null)],
            ));
            let by = json!([format!("label.{status}")]);
            panels.push(panel(
                "failures",
                "timeseries",
                "Errors by status, a second",
                json!({ "unit": "req/s", "series": [{ "query": "client", "label": "client" }, { "query": "server", "label": "server" }] }),
                vec![q("client", Some(format!("label.{status}=~4..")), 300, by.clone()), q("server", five(), 300, by)],
            ));
        }
    } else if m.logs.is_some() {
        // Over the range, with no area: a count a second read stepped is of V's step, and at the
        // range's end V's step covers no time.
        panels.push(panel("lines", "stat", "Lines a second", json!({ "figure": { "value": { "query": "lines", "field": "count" }, "unit": "lines/s", "label": "over the range", "per_second": true } }), vec![log_stats("lines", Some(part), vec!["count".into()], vec![])]));
    }
    // Latency: a histogram's, else a duration field's; never a counter's.
    if let Some(h) = m.histogram {
        let (unit, above) = slow(h.unit);
        let v = var_on(h.route_key.as_deref());
        let q = |id: &str, at: f64| series(id, &h.name, "quantile", part, 60, conditions([m.histogram_health(), v.clone()]), vec![("q", json!(at))]);
        panels.push(panel(
            "latency",
            "stat",
            "Slowest 5% wait over",
            json!({ "figure": { "value": { "query": "p95" }, "unit": unit, "slow_above": above }, "also": [{ "value": { "query": "p50" }, "unit": unit, "label": "half under" }], "area": { "query": "p95" } }),
            vec![q("p95", 0.95), q("p50", 0.5)],
        ));
        if let Some(key) = &h.route_key {
            let q = series("p95", &h.name, "quantile", part, 300, conditions([m.histogram_health()]), vec![("q", json!(0.95)), ("by", json!([format!("label.{key}")]))]);
            panels.push(panel("route-latency", "timeseries", "p95 by route", json!({ "unit": unit }), vec![q]));
        }
    } else if let Some((l, field)) = m.logs.and_then(|l| Some((l, l.duration_field.as_ref()?))) {
        let (unit, above) = slow(field.unit);
        let (p95, p50) = (quantile(&field.field, "0.95"), quantile(&field.field, "0.5"));
        panels.push(panel(
            "latency",
            "stat",
            "Slowest 5% wait over",
            json!({ "figure": { "value": { "query": "p95", "field": p95 }, "unit": unit, "slow_above": above }, "also": [{ "value": { "query": "p95", "field": p50 }, "unit": unit, "label": "half under" }], "area": { "query": "p95" } }),
            vec![log_stats("p95", Some(part), vec![p95.clone(), p50.clone()], vec![("where", json!([numeric(&field.field)])), ("or", json!(event_of(l)))])],
        ));
    }
    // The slowest routes: of the lines' duration by their route, else of the histogram by its label.
    let lines_by_route = m.logs.and_then(|l| Some((l, l.route_field.as_deref()?)));
    if let Some((l, route, field)) = lines_by_route.and_then(|(l, r)| Some((l, r, l.duration_field.as_ref()?))) {
        let (unit, above) = slow(field.unit);
        let agg = quantile(&field.field, "0.95");
        let q = log_stats("by-route", Some(part), vec![agg.clone()], vec![("by", json!([route])), ("where", conditions([Some(present(route)), m.health_on(route), Some(numeric(&field.field))])), ("or", json!(event_of(l))), ("sort", json!(format!("{agg}:desc"))), ("limit", json!(20))]);
        panels.push(panel("slowest", "bars", "Slowest routes, p95", json!({ "unit": unit, "limit": 6, "slow_above": above }), vec![q]));
    } else if let Some((h, key)) = m.histogram.and_then(|h| Some((h, h.route_key.as_deref()?))) {
        let (unit, above) = slow(h.unit);
        let q = series("by-route", &h.name, "quantile", part, 300, conditions([m.histogram_health()]), vec![("q", json!(0.95)), ("by", json!([format!("label.{key}")]))]);
        panels.push(panel("slowest", "bars", "Slowest routes, p95", json!({ "unit": unit, "limit": 6, "slow_above": above }), vec![q]));
    }
    // The most used routes: of the lines, else of the requests counted.
    if let Some((_, route)) = lines_by_route {
        // Every request line counts: no number or event is asked of them.
        let q = log_stats("by-route", Some(part), vec!["count".into()], vec![("by", json!([route])), ("where", conditions([Some(present(route)), m.health_on(route)])), ("sort", json!("count:desc")), ("limit", json!(20))]);
        panels.push(panel("routes", "bars", "Most used routes", json!({ "limit": 6, "tone": "traffic" }), vec![q]));
    } else if let Some((r, key)) = rate.as_ref().and_then(|r| Some((r, r.route_key?))) {
        // The routes the counter saw are known: as many bars as there are, at most 6.
        let limit = if m.counter.is_some() { m.routes().clamp(1, 6) } else { 6 };
        let q = series("by-route", r.name, r.func, part, 300, conditions([r.health.clone()]), vec![("by", json!([format!("label.{key}")]))]);
        panels.push(panel("routes", "bars", "Most used routes", json!({ "limit": limit, "unit": "req/s", "tone": "traffic" }), vec![q]));
    }
}

// ---- Kept, and the union. ----

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The part a query reads, when it names one.
fn part_of(q: &Value) -> Option<&str> {
    q["part"].as_str()
}

/// The query ids a figure reads: its query, or each side of its ratio.
fn reads(figure: &Value) -> Vec<&str> {
    let v = &figure["value"];
    match v["query"].as_str() {
        Some(q) => vec![q],
        None => list(v, "ratio").iter().filter_map(Value::as_str).map(|s| s.split_once('.').map_or(s, |(id, _)| id)).collect(),
    }
}

/// Whether a panel is one of parts: the drawing or the tiles, whose parts are each an entry.
fn entries_key(p: &Value) -> Option<&'static str> {
    match p["type"].as_str() {
        Some("living-drawing") => Some("parts"),
        Some("health") => Some("tiles"),
        _ => None,
    }
}

/// `kept`'s panels and variables, less each part that has left the project: a panel that reads
/// such a part goes whole, and a drawing or tiles lose its entry, its figures and its queries.
fn still_the_projects(kept: &Value, project: &Project) -> (Vec<Value>, Vec<Value>) {
    let ours = |q: &Value| part_of(q).is_none_or(|p| project.part(p).is_some()) && (q["kind"] != "workload-metrics" ||
        project.parts.iter().any(|p| matches!(&p.is, crate::projects::Counterpart::Workload(key) if json!(key) == q["workload"])));
    let mut panels = Vec::new();
    for p in list(kept, "panels") {
        let mut p = p.clone();
        if let Some(key) = entries_key(&p) {
            let queries: Vec<Value> = list(&p, "queries").iter().filter(|q| ours(q)).cloned().collect();
            let ids: BTreeSet<String> = queries.iter().filter_map(|q| q["id"].as_str().map(str::to_string)).collect();
            let entries: Vec<Value> = list(&p["options"], key)
                .iter()
                .filter(|e| e["part"].as_str().is_some_and(|part| project.part(part).is_some()))
                .map(|e| {
                    let mut e = e.clone();
                    // Older generator versions could leave a link to another part's lines.
                    let part = e["part"].clone();
                    if let Some(opens) = e.get_mut("opens").and_then(Value::as_array_mut) {
                        opens.retain(|id| !list(kept, "panels").iter().any(|p| p["id"] == *id && p["drawer"] == true && p["type"] == "logs" && p["queries"][0]["part"] != part));
                    }
                    if let Some(figures) = e.get_mut("figures").and_then(Value::as_array_mut) {
                        figures.retain(|f| reads(f).iter().all(|id| ids.contains(*id)));
                    }
                    if let Some(o) = e.as_object_mut()
                        && o.get("figures").and_then(Value::as_array).is_some_and(Vec::is_empty)
                    {
                        o.remove("figures");
                    }
                    e
                })
                .collect();
            if entries.is_empty() {
                continue;
            }
            p["options"][key] = Value::Array(entries);
            if let Some(edges) = p["options"].get_mut("edges").and_then(Value::as_array_mut) {
                edges.retain(|e| [&e["from_part"], &e["to_part"]].iter().all(|x| x.as_str().is_some_and(|part| project.part(part).is_some())));
                for e in edges.iter_mut() {
                    if let Some(o) = e.as_object_mut()
                        && o.get("rate").is_some_and(|r| !reads(r).iter().all(|id| ids.contains(*id)))
                    {
                        o.remove("rate");
                    }
                }
            }
            // A query leaves with the last figure that read it.
            let read: BTreeSet<String> = figures_in(&p).into_iter().flat_map(reads).map(str::to_string).collect();
            p["queries"] = Value::Array(queries.into_iter().filter(|q| q["id"].as_str().is_some_and(|id| read.contains(id))).collect());
            panels.push(p);
        } else if list(&p, "queries").iter().all(ours) {
            panels.push(p);
        }
    }
    let variables = list(kept, "variables").iter().filter(|v| ours(&v["query"])).cloned().collect();
    (panels, variables)
}

/// Kept's panels with the newly possible ones: a panel whose id kept has is kept's, but a
/// drawing's or tiles' new parts and figures, and the queries they read, are added to it. A new
/// query takes the id of kept's query of its measure, or its own when kept has no query of that
/// id, or a fresh one; a figure is added only when what it reads fits, and what does not is said.
fn union(mut panels: Vec<Value>, mut variables: Vec<Value>, made: Made, said: &mut Vec<String>) -> (Vec<Value>, Vec<Value>) {
    for new in made.panels {
        let Some(old) = panels.iter_mut().find(|p| p["id"] == new["id"]) else {
            panels.push(new);
            continue;
        };
        // A kept table or logs panel takes the panels its rows now open:
        // an addition to its opens, nothing else of it changed.
        if entries_key(old).is_none() && old["type"] == new["type"] {
            for item in list(&new["options"], "opens") {
                if !list(&old["options"], "opens").contains(item) {
                    if !old.get("options").is_some_and(Value::is_object) {
                        old["options"] = json!({});
                    }
                    push_to(&mut old["options"], "opens", item.clone());
                }
            }
            continue;
        }
        let Some(key) = entries_key(old).filter(|_| old["type"] == new["type"]) else { continue };
        let ids = ids_for(old, &new);
        let offered: Vec<Value> = list(&new, "queries").iter().map(|q| renamed(q, &ids, false)).collect();
        let mut budget = Budget::of(if key == "parts" { "the drawing" } else { "the panel of tiles" }, list(old, "queries").to_vec());
        let mut entries = list(&old["options"], key).to_vec();
        for entry in list(&new["options"], key) {
            let at = match entries.iter().position(|e| e["part"] == entry["part"]) {
                Some(at) => at,
                None => {
                    let mut e = entry.clone();
                    if let Some(o) = e.as_object_mut() {
                        o.remove("figures");
                        o.remove("opens");
                    }
                    entries.push(e);
                    entries.len() - 1
                }
            };
            let part = entry["part"].as_str().unwrap_or_default();
            for figure in list(entry, "figures").iter().map(|f| renamed(f, &ids, true)) {
                if list(&entries[at], "figures").contains(&figure) || !budget.admit(&figure, &offered, &format!("{} of part {part}", named(&figure))) {
                    continue;
                }
                push_to(&mut entries[at], "figures", figure);
            }
            for item in list(entry, "opens") {
                if !list(&entries[at], "opens").contains(item) {
                    push_to(&mut entries[at], "opens", item.clone());
                }
            }
        }
        if key == "parts" {
            let mut edges = list(&old["options"], "edges").to_vec();
            for edge in list(&new["options"], "edges") {
                let at = edges.iter().position(|e| e["from_part"] == edge["from_part"] && e["to_part"] == edge["to_part"]);
                // A kept rate stays; a kept edge with no rate takes the rate now known, when it fits.
                if at.is_some_and(|at| edges[at].get("rate").is_some()) {
                    continue;
                }
                let name = format!("the rate of the edge from {} to {}, which is drawn with none", edge["from_part"].as_str().unwrap_or_default(), edge["to_part"].as_str().unwrap_or_default());
                let rate = edge.get("rate").map(|r| renamed(r, &ids, true)).filter(|r| budget.admit(r, &offered, &name));
                let at = at.unwrap_or_else(|| {
                    let mut e = edge.clone();
                    e.as_object_mut().map(|o| o.remove("rate"));
                    edges.push(e);
                    edges.len() - 1
                });
                if let (Some(rate), Some(o)) = (rate, edges[at].as_object_mut()) {
                    o.insert("rate".into(), rate);
                }
            }
            if let Some(o) = old["options"].as_object_mut()
                && !edges.is_empty()
            {
                o.insert("edges".into(), Value::Array(edges));
            }
        }
        old["options"][key] = Value::Array(entries);
        old["queries"] = Value::Array(budget.queries);
        said.append(&mut budget.said);
    }
    for v in made.variables {
        if !variables.iter().any(|k| k["name"] == v["name"]) {
            variables.push(v);
        }
    }
    (panels, variables)
}

/// Adds `item` to the list `field` of an entry, making the list when it has none.
fn push_to(entry: &mut Value, field: &str, item: Value) {
    if let Some(items) = entry.as_object_mut().map(|o| o.entry(field).or_insert_with(|| json!([]))).and_then(Value::as_array_mut) {
        items.push(item);
    }
}

/// Every figure of a drawing or tiles: its entries' figures and its edges' rates.
pub(super) fn figures_in(p: &Value) -> Vec<&Value> {
    let entries = list(&p["options"], "parts").iter().chain(list(&p["options"], "tiles"));
    entries.flat_map(|e| list(e, "figures")).chain(list(&p["options"], "edges").iter().filter_map(|e| e.get("rate"))).collect()
}

/// What a query reads and how, less its id, and less its conditions when `loose`; with the units
/// of the figures in the panel that read its value.
fn measure_of<'p>(p: &'p Value, q: &Value, loose: bool) -> (String, BTreeSet<&'p str>) {
    let id = q["id"].as_str().unwrap_or_default();
    let mut bare = q.clone();
    if let Some(o) = bare.as_object_mut() {
        o.remove("id");
        if loose {
            o.remove("where");
            o.remove("or");
        }
    }
    let units = figures_in(p).into_iter().filter(|f| f["value"]["query"] == id).map(|f| f["unit"].as_str().unwrap_or_default()).collect();
    (bare.to_string(), units)
}

/// Two measures are one when they read the same, in the same units: a query that no figure reads
/// gives its units to none.
fn same_measure(a: &(String, BTreeSet<&str>), b: &(String, BTreeSet<&str>)) -> bool {
    a.0 == b.0 && (a.1 == b.1 || a.1.is_empty() || b.1.is_empty())
}

/// For each of `new`'s queries, the id it is added to `old` by: that of old's query of the same
/// measure, conditions and all, the same id first; else of old's query of its id (or one made
/// fresh from it) that reads the same but by other conditions (a health route seen since), whose
/// conditions stay; else its own, when old has no query of it; else a fresh one.
fn ids_for(old: &Value, new: &Value) -> BTreeMap<String, String> {
    let olds = list(old, "queries");
    let mut taken: BTreeSet<String> = olds.iter().chain(list(new, "queries")).filter_map(|q| q["id"].as_str().map(str::to_string)).collect();
    let mut out = BTreeMap::new();
    for q in list(new, "queries") {
        let Some(id) = q["id"].as_str() else { continue };
        let (exact, loose) = (measure_of(new, q, false), measure_of(new, q, true));
        let is_exact = |o: &&Value| same_measure(&measure_of(old, o, false), &exact);
        let of_id = |o: &&Value| o["id"].as_str().is_some_and(|o| o == id || o.strip_prefix(id).and_then(|n| n.strip_prefix('-')).is_some_and(|n| n.parse::<u32>().is_ok()));
        let found = olds.iter().filter(is_exact).find(|o| o["id"] == id).or_else(|| olds.iter().find(is_exact)).or_else(|| olds.iter().filter(of_id).find(|o| same_measure(&measure_of(old, o, true), &loose)));
        let to = match found {
            Some(o) => o["id"].as_str().unwrap_or(id).to_string(),
            None if !olds.iter().any(|o| o["id"] == id) => id.to_string(),
            None => fresh_id(id, &taken),
        };
        taken.insert(to.clone());
        out.insert(id.to_string(), to);
    }
    out
}

fn fresh_id(id: &str, taken: &BTreeSet<String>) -> String {
    (2..).map(|n| {
        let end = format!("-{n}");
        let base: String = id.chars().take(MAX_ID - end.len()).collect();
        base + &end
    }).find(|id| !taken.contains(id)).expect("names without end")
}

/// A query, or a figure (`figure`), with the ids it names given by `ids`.
fn renamed(v: &Value, ids: &BTreeMap<String, String>, figure: bool) -> Value {
    let mut v = v.clone();
    let to = |id: &str| ids.get(id).cloned().unwrap_or_else(|| id.to_string());
    if !figure {
        if let Some(id) = v["id"].as_str().map(str::to_string) {
            v["id"] = json!(to(&id));
        }
        return v;
    }
    if let Some(id) = v["value"]["query"].as_str().map(str::to_string) {
        v["value"]["query"] = json!(to(&id));
    }
    if let Some(ratio) = v["value"].get_mut("ratio").and_then(Value::as_array_mut) {
        for side in ratio.iter_mut() {
            if let Some(s) = side.as_str().map(str::to_string) {
                let (id, rest) = s.split_once('.').map_or((s.as_str(), None), |(id, rest)| (id, Some(rest)));
                *side = json!(rest.map_or_else(|| to(id), |rest| format!("{}.{rest}", to(id))));
            }
        }
    }
    v
}

/// The `$name`s a text uses.
pub(crate) fn uses(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        let after = &rest[at + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            rest = stripped;
            continue;
        }
        let end = after.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).unwrap_or(after.len());
        if end > 0 {
            out.push(&after[..end]);
        }
        rest = &after[end..];
    }
    out
}

/// The `opens` of an object, a part's or a panel's options', less the panels not in `ids`; gone
/// when none is left.
fn opens_within(o: &mut Map<String, Value>, ids: &BTreeSet<String>) {
    if let Some(opens) = o.get_mut("opens").and_then(Value::as_array_mut) {
        opens.retain(|id| id.as_str().is_some_and(|id| ids.contains(id)));
    }
    if o.get("opens").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        o.remove("opens");
    }
}

/// What no panel can keep: a variable no longer declared, a panel no longer there to open, an
/// empty list of opens or edges, and a panel in the drawer that nothing on the grid opens any
/// more (`schema::drawer_reached`, the check's own rule), with what opened only it.
pub(crate) fn tidied(panels: Vec<Value>, variables: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let declared: BTreeSet<String> = variables.iter().filter_map(|v| v["name"].as_str().map(str::to_string)).collect();
    let mut panels: Vec<Value> = panels.into_iter().filter(|p| uses(&p["queries"].to_string()).iter().all(|name| declared.contains(*name))).collect();
    loop {
        let ids: BTreeSet<String> = panels.iter().filter_map(|p| p["id"].as_str().map(str::to_string)).collect();
        for p in &mut panels {
            // Read with get_mut: indexing a Value mutably would write an options of null.
            let Some(options) = p.get_mut("options") else { continue };
            for part in options.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(o) = part.as_object_mut() {
                    opens_within(o, &ids);
                }
            }
            let Some(o) = options.as_object_mut() else { continue };
            opens_within(o, &ids);
            if o.get("edges").and_then(Value::as_array).is_some_and(Vec::is_empty) {
                o.remove("edges");
            }
            // A table that opened only what has gone is the table it was before it opened anything.
            if o.is_empty()
                && let Some(p) = p.as_object_mut()
            {
                p.remove("options");
            }
        }
        let reached: BTreeSet<String> = crate::schema::drawer_reached(&panels).into_iter().map(str::to_string).collect();
        let before = panels.len();
        panels.retain(|p| !crate::schema::in_drawer(p) || p["id"].as_str().is_some_and(|id| reached.contains(id)));
        if panels.len() == before {
            return (panels, variables);
        }
    }
}

// ---- The layout. ----

/// Where a panel goes: its band (the drawing, the figures, the plots, the rest), and its rank in
/// the band. A panel the generator does not name (a kept one) goes by its type, after the rest.
fn band_of(p: &Value) -> (usize, usize) {
    const BANDS: [&[&str]; 4] = [&["flow"], &["requests", "lines", "latency", "failed", "parts", "people"], &["answered", "failures", "route-latency", "slowest", "routes"], &["places", "slowest-requests", "gpu"]];
    let id = p["id"].as_str().unwrap_or_default();
    if let Some((band, rank)) = BANDS.iter().enumerate().find_map(|(b, ids)| ids.iter().position(|i| *i == id).map(|r| (b, r))) {
        return (band, rank);
    }
    let band = match p["type"].as_str().unwrap_or_default() {
        "living-drawing" => 0,
        "stat" | "ring" | "health" => 1,
        "timeseries" | "bars" => 2,
        _ => 3,
    };
    (band, usize::MAX)
}

/// The most panels a row of each band holds.
const ROW_OF: [usize; 4] = [1, 6, 3, 3];

/// The rows a panel needs: the drawing by its parts, a figure 4, a plot 5 (bars of 3 or fewer, 4;
/// a time series whose lines are named by their labels, 6, for a legend of six), the rest 6.
fn height_of(p: &Value, band: usize) -> u64 {
    let by_labels = p["type"] == "timeseries" && p["options"].get("series").is_none() && list(p, "queries").iter().any(|q| !list(q, "by").is_empty());
    match band {
        // By its parts, and by its deepest column: three cards one under another need 10 rows.
        0 => {
            let rows = |n: usize| match n {
                0..=1 => 6,
                2 => 8,
                _ => 10,
            };
            let by_parts = match list(&p["options"], "parts").len() {
                0..=4 => 6,
                5..=8 => 8,
                _ => 10,
            };
            by_parts.max(rows(columns_of(p).iter().map(Vec::len).max().unwrap_or(0)))
        }
        1 => 4,
        2 if p["type"] == "bars" && p["options"]["limit"].as_u64().is_some_and(|l| l <= 3) => 4,
        2 if by_labels => 6,
        2 => 5,
        _ => 6,
    }
}

/// `n` split into `parts` as evenly as can be, the larger first.
fn split(n: u64, parts: u64) -> Vec<u64> {
    (0..parts).map(|i| n / parts + u64::from(i < n % parts)).collect()
}

/// The grid's panels laid out by the rules above, then the drawer's, as they are: a panel in the
/// drawer is never on the grid, and its grid is its size there.
pub(crate) fn laid_out(panels: Vec<Value>) -> Vec<Value> {
    let (drawer, panels): (Vec<Value>, Vec<Value>) = panels.into_iter().partition(crate::schema::in_drawer);
    let mut out = on_the_grid(panels);
    out.extend(drawer);
    out
}

/// Keep each concern on one row, in reading order. Drawer sizes belong to the drawer.
fn landing_layout(panels: Vec<Value>, checked: bool, said: &mut Vec<String>) -> Vec<Value> {
    let (drawer, grid): (Vec<_>, Vec<_>) = panels.into_iter().partition(crate::schema::in_drawer);
    let mut rows: BTreeMap<usize, Vec<Value>> = BTreeMap::new();
    for p in grid {
        let row = match p["id"].as_str().unwrap_or_default() {
            "flow" => 0,
            "requests" | "parts" | "answered" | "routes" => 1,
            "latency" | "route-latency" | "slowest" | "slowest-requests" => 2,
            "failed" | "failures" | "http-errors" | "failed-traces" => 3,
            "people" | "places" => 4,
            id if id.starts_with("failed-traces-") => 3,
            id if id.starts_with("database-") => 5,
            "cpu" | "memory" | "restarts" | "gpu" => 6,
            _ => 7,
        };
        rows.entry(row).or_default().push(p);
    }
    let height = |row: usize, panels: &[Value]| {
        if row == 0 {
            height_of(&panels[0], 0)
        } else if panels.iter().all(|p| p["type"] == "stat") {
            4
        } else {
            8
        }
    };
    let used: u64 = rows.iter().map(|(row, panels)| height(*row, panels)).sum();
    let charts = rows.iter().filter(|(row, panels)| **row != 0 && height(**row, panels) == 8).count();
    // At 42 px per grid unit, 54 units fill the tall overview beneath the board controls.
    // Small landings keep their natural size; extra space goes to charts and tables.
    let mut extra = if charts >= 3 { split(54u64.saturating_sub(used), charts as u64) } else { Vec::new() }.into_iter();
    let mut out = Vec::new();
    let mut y = 0;
    for (row, mut panels) in rows {
        panels.sort_by_key(|p| band_of(p));
        if checked && panels.len() > COLUMNS as usize {
            let omitted = panels.split_off(COLUMNS as usize);
            let names: Vec<_> = omitted.iter().filter_map(|p| p["id"].as_str()).collect();
            said.push(format!("A concern fits {COLUMNS} panels across the board. Left out {}.", names.join(", ")));
        }
        let base = height(row, &panels);
        let h = base + if row != 0 && base == 8 { extra.next().unwrap_or(0) } else { 0 };
        for group in panels.chunks_mut(COLUMNS as usize) {
            let mut x = 0;
            let widths = split(COLUMNS, group.len() as u64);
            for (p, w) in group.iter_mut().zip(widths) {
                p["grid"] = json!({ "x": x, "y": y, "w": w, "h": h });
                if row == 0 {
                    place_parts(p, h);
                }
                x += w;
            }
            y += h;
        }
        out.extend(panels);
    }
    out.extend(drawer);
    out
}

fn on_the_grid(panels: Vec<Value>) -> Vec<Value> {
    let mut placed: Vec<((usize, usize, usize), Value)> = panels
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let (band, rank) = band_of(&p);
            ((band, rank, i), p)
        })
        .collect();
    placed.sort_by_key(|(at, _)| *at);
    let mut out = Vec::new();
    let mut y = 0;
    for (band, most) in ROW_OF.iter().enumerate() {
        let mut these: Vec<Value> = placed.iter().filter(|((b, _, _), _)| *b == band).map(|(_, p)| p.clone()).collect();
        if these.is_empty() {
            continue;
        }
        let rows = these.len().div_ceil(*most) as u64;
        let mut at = 0;
        for size in split(these.len() as u64, rows) {
            let row = &mut these[at..at + size as usize];
            at += size as usize;
            let h = row.iter().map(|p| height_of(p, band)).max().unwrap_or(4);
            let mut x = 0;
            for (p, w) in row.iter_mut().zip(split(COLUMNS, size)) {
                p["grid"] = json!({ "x": x, "y": y, "w": w, "h": h });
                x += w;
                if band == 0 {
                    place_parts(p, h);
                }
            }
            y += h;
        }
        out.extend(these);
    }
    out
}

// ---- The drawing's parts on its stage. ----

/// A card's width on the stage, and the least room between cards, as the page draws them.
const CARD: f64 = 184.0;
const GAP_X: f64 = 64.0;
const GAP_Y: f64 = 32.0;

/// A card's height on the stage by its figures, as the page draws it: its head, its first
/// figure large, and each other small.
fn card_height(figures: usize) -> f64 {
    52.0 + if figures > 0 { 34.0 } else { 18.0 } + figures.saturating_sub(1) as f64 * 17.0
}

/// The stage's shape, its width over its height, for a drawing `h` rows high on a board 1440 px
/// wide: 24 columns are 1,408 px, a row is 30 px and its gap 12, less the panel's head and the
/// 24 px the view keeps from each edge.
fn stage_shape(h: u64) -> f64 {
    let height = (42 * h) as f64 - 12.0 - 50.0 - 48.0;
    (1408.0 - 48.0 - 48.0) / height.max(40.0)
}

/// The drawing's parts placed by who calls whom: a part each edge reaches is right of its
/// callers, in columns; a part with no edge fills columns after them, as many deep as the
/// drawing's height holds rows of cards. The columns are then spread, or the rows, so that the
/// drawing has its stage's shape and fills it edge to edge.
fn place_parts(p: &mut Value, h: u64) {
    let parts = list(&p["options"], "parts");
    let n = parts.len();
    if n == 0 {
        return;
    }
    let columns = columns_of(p);
    // The least the drawing takes: its columns side by side, each its cards one under another.
    let heights: Vec<f64> = parts.iter().map(|e| card_height(list(e, "figures").len())).collect();
    place_columns(p, h, &columns, &heights);
}

/// The drawing's columns of parts, by index: a part each edge reaches is right of its callers;
/// a part with no edge fills columns after them, 1, 2 or 3 deep for up to 4, 8 or more parts.
fn columns_of(p: &Value) -> Vec<Vec<usize>> {
    let parts = list(&p["options"], "parts");
    let n = parts.len();
    let index: BTreeMap<&str, usize> = parts.iter().enumerate().filter_map(|(i, e)| Some((e["part"].as_str()?, i))).collect();
    let arcs: Vec<(usize, usize)> = list(&p["options"], "edges").iter().filter_map(|e| Some((*index.get(e["from_part"].as_str()?)?, *index.get(e["to_part"].as_str()?)?))).filter(|(a, b)| a != b).collect::<BTreeSet<_>>().into_iter().collect();
    let joined: BTreeSet<usize> = arcs.iter().flat_map(|(a, b)| [*a, *b]).collect();
    // Each joined part's column: one past its furthest caller. A loop is broken at its first part.
    let mut column = vec![0usize; n];
    let mut done = vec![false; n];
    for _ in 0..joined.len() {
        let next = joined.iter().copied().find(|&i| !done[i] && arcs.iter().all(|(a, b)| *b != i || done[*a])).or_else(|| joined.iter().copied().find(|&i| !done[i]));
        let Some(i) = next else { break };
        column[i] = arcs.iter().filter(|(a, b)| *b == i && done[*a]).map(|(a, _)| column[*a] + 1).max().unwrap_or(0);
        done[i] = true;
    }
    let mut columns: Vec<Vec<usize>> = Vec::new();
    for i in (0..n).filter(|i| joined.contains(i)) {
        if columns.len() <= column[i] {
            columns.resize(column[i] + 1, Vec::new());
        }
        columns[column[i]].push(i);
    }
    let deep = match n {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    }
    .max(columns.iter().map(Vec::len).max().unwrap_or(0));
    for i in (0..n).filter(|i| !joined.contains(i)) {
        match columns.last_mut().filter(|c| c.len() < deep && c.iter().all(|j| !joined.contains(j))) {
            Some(c) => c.push(i),
            None => columns.push(vec![i]),
        }
    }
    columns
}

/// The columns spread across the stage, or their cards down it, to the stage's shape.
fn place_columns(p: &mut Value, h: u64, columns: &[Vec<usize>], heights: &[f64]) {
    let n = heights.len();
    let tall = |c: &Vec<usize>| c.iter().map(|&i| heights[i]).sum::<f64>() + c.len().saturating_sub(1) as f64 * GAP_Y;
    let cols = columns.len() as f64;
    let least_w = cols * CARD + (cols - 1.0) * GAP_X;
    let least_h = columns.iter().map(tall).fold(0.0, f64::max);
    // Then widened, or deepened, to the stage's shape.
    let shape = stage_shape(h);
    let (width, height) = if least_w / least_h < shape { (shape * least_h, least_h) } else { (least_w, least_w / shape) };
    let step_x = if cols > 1.0 { (width - CARD) / (cols - 1.0) } else { 0.0 };
    // Within the stage's 10,000 a side, however many parts.
    let fit = (9_000.0 / width).min(9_000.0 / height).min(1.0);
    let mut at: Vec<(f64, f64)> = vec![(0.0, 0.0); n];
    for (c, members) in columns.iter().enumerate() {
        // A column of several reaches from the drawing's top to its foot; a card alone is centred.
        let sum: f64 = members.iter().map(|&i| heights[i]).sum();
        let (mut y, gap) = if members.len() > 1 { (0.0, (height - sum) / (members.len() - 1) as f64) } else { ((height - sum) / 2.0, 0.0) };
        for &i in members {
            at[i] = (c as f64 * step_x, y);
            y += heights[i] + gap;
        }
    }
    let top = at.iter().map(|(_, y)| *y).fold(f64::INFINITY, f64::min);
    let entries = p["options"]["parts"].as_array_mut().expect("parts were read above");
    for (entry, (x, y)) in entries.iter_mut().zip(at) {
        entry["x"] = json!((x * fit).round() as u64);
        entry["y"] = json!(((y - top) * fit).round() as u64);
    }
}

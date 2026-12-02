//! `infr dashboard verify P SLUG` asks each panel’s questions and reports what it draws.
//!
//! **It asks what the page would ask.**
//! - The document is read at its version: the held address's `dv` when `--at` gives one of this
//!   dashboard, else the current one. It is checked by the server's own check against the
//!   project at the frame's version (`POST /v1/check/dashboard`): a query the check stops is not
//!   asked, as the page does not ask it, and its panel says the check's words.
//! - Each variable is chosen as `ui/src/board/Variables.tsx`'s `chosen` chooses it: the value
//!   given (`--var NAME=VALUE`, else the address's `var.NAME`), else any when the address says
//!   so and the variable allows it, else its default, else any when it allows any, else none,
//!   and its panels wait. For one with none, its list is asked, and the first value it gives is
//!   said with the `--var` that chooses it: the page waits for a choice, so verify does too.
//! - Each query is filled with those values as `ui/src/dash/request.ts`'s `filled` fills it (a
//!   condition that names a variable set to any is left out), and built by its kind's binding
//!   with `infr_server::schema::request_of`, at the frame (`--last`, `--at`, `--from/--to`) with
//!   the page's step, and over time when the panel's type draws over time. A query of a kind its
//!   type does not draw is not asked, as the page does not ask it. A type that needs the parts
//!   asks the map at V too, as one of its requests.
//!
//! **It says what the page would draw.** Each figure is read by `infr_server::figures` (`read`,
//! `share`, `health`), named as the page's readout names it: `PANEL/figure`, `PANEL/also/N`,
//! `PANEL/PART/N`, `PANEL/FROM>TO/rate`. Each panel is then, by its type's rule in `TYPES`:
//! - `answered`: every request answered whole, and something drawn: each figure with its value,
//!   or lines, bars, rows, places or spans;
//! - `refused`: a request refused by the server, or stopped by the check or by the type, in their
//!   words;
//! - `waiting`: a variable it reads has no value;
//! - `cut`: an answer it draws from is not whole (streams refused, cut at the server's bound, lines
//!   left out, rows before retention), or a figure's reading is incomplete;
//! - `empty`: nothing came back to draw, or no figure has a value;
//! - `partial`: some figures have a value and some have none, each said with why;
//! - `unjudged`: a type infr does not know how to judge (an `html` panel's markup, a type it does
//!   not know): said as that, and not passed.
//!
//! Nothing is shown as a zero that was not answered. The text is one line a panel, then a count;
//! `--json` gives each panel's state, its figures with value, state and why, and each request.
//! The status is 0 only when every panel is answered and the check found nothing; else 1, with
//! the answer (`Refusal::with_answer`), so that a loop of write, verify, fix has a clear signal.
//! A panel in the drawer (`"drawer": true`) is asked as it is drawn once opened, and said with
//! `drawer: true`; one waiting there for a value, which the row or line that opens it gives, is
//! not failed for it. Any other state of it is, as on the grid.

use std::collections::{BTreeMap, BTreeSet};

use infr_server::figures::{self, Figure, Reading, State, Whole};
use infr_server::schema::{Binding, FieldType, How};
use serde_json::{Map, Value, json};

use crate::ask;
use crate::client::{self, Client, Exit, Problem, Refusal};
use crate::ops::{self, Args};
use crate::out::Text;
use crate::read::{count, number, utc};

// ---- What each panel type reads: the page's `reads`, `overTime` and `needsParts`. ----

/// How a panel of a type is judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judge {
    /// Figures: stat, ring, living-drawing, health.
    Figures,
    /// Lines over the range: timeseries.
    Lines,
    Bars,
    Table,
    Logs,
    Trace,
    Geo,
    Heatmap,
    /// What infr cannot tell: an html panel's markup.
    Unjudged,
}

/// A panel type as the page has it (`ui/src/paneltypes/NAME.tsx`): the query kinds it reads,
/// whether it draws over time, and whether it asks the map. The query kinds match the panel schema’s `x-reads`.
pub struct PanelType {
    pub name: &'static str,
    pub reads: &'static [&'static str],
    pub over_time: fn(&Value) -> bool,
    pub needs_parts: bool,
    pub judge: Judge,
}

/// Every query kind: what an html panel reads.
pub const ALL_KINDS: [&str; 11] = ["app-logs", "app-series", "host-metrics", "label-values", "log-stats", "log-values", "map", "sources", "trace", "traces", "workload-metrics"];
const FIGURE_KINDS: &[&str] = &["app-series", "log-stats", "workload-metrics", "host-metrics"];

fn never(_: &Value) -> bool {
    false
}
fn always(_: &Value) -> bool {
    true
}
/// A stat draws over time when it has an area.
fn has_area(options: &Value) -> bool {
    options.get("area").is_some_and(|a| !a.is_null())
}

pub static TYPES: &[PanelType] = &[
    PanelType { name: "bars", reads: &["app-series", "log-stats"], over_time: never, needs_parts: false, judge: Judge::Bars },
    PanelType { name: "geo", reads: &["log-stats"], over_time: never, needs_parts: false, judge: Judge::Geo },
    PanelType { name: "health", reads: FIGURE_KINDS, over_time: never, needs_parts: true, judge: Judge::Figures },
    PanelType { name: "heatmap", reads: &["app-series"], over_time: always, needs_parts: false, judge: Judge::Heatmap },
    PanelType { name: "html", reads: &ALL_KINDS, over_time: never, needs_parts: false, judge: Judge::Unjudged },
    PanelType { name: "living-drawing", reads: FIGURE_KINDS, over_time: never, needs_parts: true, judge: Judge::Figures },
    PanelType { name: "logs", reads: &["app-logs"], over_time: never, needs_parts: false, judge: Judge::Logs },
    PanelType { name: "ring", reads: FIGURE_KINDS, over_time: never, needs_parts: false, judge: Judge::Figures },
    PanelType { name: "stat", reads: FIGURE_KINDS, over_time: has_area, needs_parts: false, judge: Judge::Figures },
    PanelType { name: "table", reads: &["traces", "log-stats", "app-series", "app-logs", "sources", "label-values", "log-values"], over_time: never, needs_parts: false, judge: Judge::Table },
    PanelType { name: "timeseries", reads: FIGURE_KINDS, over_time: always, needs_parts: false, judge: Judge::Lines },
    PanelType { name: "trace", reads: &["trace"], over_time: never, needs_parts: false, judge: Judge::Trace },
];

pub fn type_of(name: &str) -> Option<&'static PanelType> {
    TYPES.iter().find(|t| t.name == name)
}

// ---- Variables, chosen as the page chooses them. ----

/// A variable's value for a frame: one value, any, or none yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chosen {
    Value(String),
    Any,
    None,
}

/// `Variables.tsx`'s `chosen`: the value given, else any when the place says so and the
/// variable allows it, else its default, else any when it allows any, else none. With the words
/// of why.
pub fn chosen(variable: &Value, values: &BTreeMap<String, (String, &'static str)>, anys: &[String]) -> (Chosen, String) {
    let name = variable["name"].as_str().unwrap_or("");
    let allows_any = variable["any"] == true;
    if let Some((value, by)) = values.get(name) {
        return (Chosen::Value(value.clone()), format!("as {by} gives it"));
    }
    if allows_any && anys.iter().any(|a| a == name) {
        return (Chosen::Any, "as the address gives it".into());
    }
    if let Some(d) = variable["default"].as_str() {
        return (Chosen::Value(d.to_string()), "its default".into());
    }
    if allows_any {
        return (Chosen::Any, "it may be any, and has no default".into());
    }
    (Chosen::None, "it has no default, and may not be any".into())
}

/// Why a substitution stopped: a variable's own words, or the text grew past its bound.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Why(String),
    Over,
}

/// Each `$name` of a text given to `put`, and `$$` to `dollar` (`request.ts`'s `substituted`),
/// in at most `most` bytes: each piece is weighed before it is added, so a text that would grow
/// past its bound is stopped before it is made, never after.
fn substituted(text: &str, put: &mut dyn FnMut(&str) -> Result<String, String>, dollar: &str, most: usize) -> Result<String, Stop> {
    let mut out = String::new();
    let add = |out: &mut String, piece: &str| {
        if out.len() + piece.len() > most {
            return Err(Stop::Over);
        }
        out.push_str(piece);
        Ok(())
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(at) = text[i..].find('$').map(|j| i + j) {
        add(&mut out, &text[i..at])?;
        if bytes.get(at + 1) == Some(&b'$') {
            add(&mut out, dollar)?;
            i = at + 2;
            continue;
        }
        let rest = &text[at + 1..];
        let len = rest.bytes().enumerate().take_while(|(j, b)| b.is_ascii_lowercase() || *b == b'_' || (*j > 0 && b.is_ascii_digit())).count();
        if len == 0 {
            add(&mut out, "$")?;
            i = at + 1;
            continue;
        }
        add(&mut out, &put(&rest[..len]).map_err(Stop::Why)?)?;
        i = at + 1 + len;
    }
    add(&mut out, &text[i..])?;
    Ok(out)
}

/// The variables a text names.
pub fn names_in(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    _ = substituted(
        text,
        &mut |n| {
            found.push(n.to_string());
            Ok(String::new())
        },
        "",
        usize::MAX,
    );
    found
}

const MAX_STRING: usize = 4 * 1024;
const MAX_QUERY: usize = 16 * 1024;

/// A query with its variables' values put in, before its request is built (`request.ts`'s
/// `filled`): each `$name` of a field its binding names replaced by its value, each dollar of a
/// value written `$$`; a condition that names a variable set to any left out of its list, and
/// any other use of one refused; a name with no value refused as `$name is not given a value`.
pub fn filled(query: &Value, binding: &Binding, values: &BTreeMap<String, String>, anys: &BTreeSet<String>) -> Result<Value, String> {
    let mut total = 0usize;
    // A value longer than a string's bound is refused before it is put in anywhere.
    let of = |name: &str| -> Result<String, String> {
        if anys.contains(name) {
            return Err(format!("{name} is any, and this needs one value"));
        }
        match values.get(name) {
            Some(v) if v.len() > MAX_STRING => Err(format!("the value of ${name} is longer than 4 KiB")),
            Some(v) => Ok(v.clone()),
            None => Err(format!("${name} is not given a value")),
        }
    };
    let put = |value: &Value, total: &mut usize| -> Result<Value, String> {
        let Some(text) = value.as_str() else {
            *total += match value {
                Value::Number(n) => n.to_string().len(),
                Value::Bool(b) => if *b { 3 } else { 2 },
                _ => 0,
            };
            return Ok(value.clone());
        };
        // Checked against what is left of both bounds as it is built: the string's 4 KiB, and the
        // query's 16 KiB less what its other fields came to.
        let left = MAX_QUERY.saturating_sub(*total);
        let over = || if left < MAX_STRING { "with its variables put in, the query is longer than 16 KiB" } else { "with its variables put in, this is longer than 4 KiB" }.to_string();
        let stopped = |s: Stop| match s {
            Stop::Why(why) => why,
            Stop::Over => over(),
        };
        let sent = substituted(text, &mut |n| of(n), "$", MAX_STRING.min(left)).map_err(stopped)?.len();
        *total += sent;
        // Written with each dollar of a value twice: at most twice the bytes just weighed.
        Ok(json!(substituted(text, &mut |n| of(n).map(|v| v.replace('$', "$$")), "$$", 2 * sent).map_err(stopped)?))
    };
    let mut out = query.as_object().cloned().unwrap_or_default();
    for f in &binding.fields {
        let Some(value) = query.get(&f.from) else { continue };
        match f.how {
            How::Repeated => {
                let items: Vec<Value> = value.as_array().cloned().unwrap_or_else(|| vec![value.clone()]);
                let kept: Vec<&Value> = items.iter().filter(|item| !(f.kind == FieldType::Condition && item.as_str().is_some_and(|s| names_in(s).iter().any(|n| anys.contains(n))))).collect();
                if kept.is_empty() && !items.is_empty() {
                    out.remove(&f.from);
                } else if value.is_array() {
                    let mut all = Vec::new();
                    for item in kept {
                        all.push(put(item, &mut total)?);
                    }
                    out.insert(f.from.clone(), Value::Array(all));
                } else {
                    out.insert(f.from.clone(), put(value, &mut total)?);
                }
            }
            How::WorkloadJoined | How::WorkloadSplit => {
                let mut w = value.as_object().cloned().unwrap_or_default();
                for key in ["authority", "kind", "namespace", "name"] {
                    if let Some(part) = value.get(key) {
                        w.insert(key.into(), put(part, &mut total)?);
                    }
                }
                out.insert(f.from.clone(), Value::Object(w));
            }
            How::Once | How::Path => {
                out.insert(f.from.clone(), put(value, &mut total)?);
            }
        }
    }
    if total > MAX_QUERY {
        return Err("with its variables put in, the query is longer than 16 KiB".into());
    }
    Ok(Value::Object(out))
}

/// The variable a refusal of `filled` waits for, when it is one.
fn waits_for(why: &str) -> Option<&str> {
    let name = why.strip_prefix('$')?.strip_suffix(" is not given a value")?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')).then_some(name)
}

// ---- Answers, and figures read from them. ----

/// What a request of a panel came to.
#[derive(Clone, Debug)]
pub enum Answered {
    /// The server's answer, with the kind and `fn` it was asked with.
    Answer { kind: String, func: Option<String>, json: Value },
    /// The server's refusal, in its words.
    Refused(String),
    /// A variable it reads has no value yet.
    Waiting(String),
    /// Not asked: the check, the type or the binding stopped it.
    Stopped(String),
}

impl Answered {
    fn json(&self) -> Option<&Value> {
        match self {
            Answered::Answer { json, .. } => Some(json),
            _ => None,
        }
    }

    fn said(&self) -> Option<&str> {
        match self {
            Answered::Answer { .. } => None,
            Answered::Refused(w) | Answered::Waiting(w) | Answered::Stopped(w) => Some(w),
        }
    }
}

/// The ids of the queries a figure reads: its one, or its ratio's two.
fn queries_of(figure: &Value) -> Vec<String> {
    match (figure["value"]["query"].as_str(), figure["value"]["ratio"].as_array()) {
        (Some(q), _) => vec![q.to_string()],
        (None, Some(sides)) => sides.iter().filter_map(Value::as_str).map(|s| s.split('.').next().unwrap_or(s).to_string()).collect(),
        _ => Vec::new(),
    }
}

fn none(incomplete: bool, why: impl Into<String>) -> Reading {
    Reading { value: None, state: State::Unknown, incomplete, why: Some(why.into()) }
}

/// A figure at V, as the page reads it (`ui/src/dash/readings.ts`): when a query it reads has no
/// answer, no value, and that request's words (incomplete when the server refused it); else
/// `figures::read`, or `figures::share` of its whole `of` for a ring.
pub fn read_figure(figure: &Value, of: Option<&Value>, answers: &BTreeMap<String, Answered>, v: u64) -> Reading {
    let mut ids = queries_of(figure);
    if let Some(whole) = of.filter(|o| o.is_object()) {
        ids.extend(queries_of(whole));
    }
    for id in &ids {
        if let Some(a) = answers.get(id)
            && let Some(said) = a.said()
        {
            return none(matches!(a, Answered::Refused(_)), said);
        }
    }
    let Ok(f) = serde_json::from_value::<Figure>(figure.clone()) else { return none(false, "the figure is not one the reader takes: it has no value to read") };
    let read: BTreeMap<String, figures::Answer> = answers.iter().filter_map(|(id, a)| match a {
        Answered::Answer { kind, func, json } => Some((id.clone(), figures::Answer { kind, func: func.as_deref(), json })),
        _ => None,
    }).collect();
    match of {
        None => figures::read(&f, &read, v),
        Some(o) => match serde_json::from_value::<Whole>(o.clone()) {
            Ok(whole) => figures::share(&f, &whole, &read, v),
            Err(_) => none(false, "the ring's of is neither a number nor a figure"),
        },
    }
}

/// A tile's health: the worst of its figures and its workload's state (`figures::health`).
pub fn tile_health(readings: &[Reading], workload: Option<&str>) -> State {
    figures::health(readings, workload)
}

// ---- Judging a panel. ----

/// What a panel would draw.
struct Judged {
    state: &'static str,
    words: String,
    figures: Map<String, Value>,
    drawn: usize,
    said: Vec<String>,
}

fn judged(state: &'static str, words: impl Into<String>) -> Judged {
    Judged { state, words: words.into(), figures: Map::new(), drawn: 0, said: Vec::new() }
}

/// A value in its unit: `6.817 req/s`, a share as `6.357%`.
pub fn in_unit(x: f64, unit: Option<&str>) -> String {
    match unit {
        Some("%") => format!("{}%", number(x * 100.0)),
        Some(u) if !u.is_empty() => format!("{} {u}", number(x)),
        _ => number(x),
    }
}

fn state_word(s: State) -> &'static str {
    match s {
        State::Fine => "fine",
        State::Slow => "slow",
        State::Failing => "failing",
        State::Unknown => "unknown",
    }
}

/// One figure as the answer holds it.
fn figure_json(figure: &Value, r: &Reading) -> Value {
    json!({ "label": figure["label"], "unit": figure["unit"], "value": r.value, "state": state_word(r.state), "incomplete": r.incomplete, "why": r.why })
}

/// A figure in words: `6.817 req/s`, `1.565 s, slow`, or `no value: why`.
fn figure_words(figure: &Value, r: &Reading) -> String {
    match r.value {
        Some(x) => {
            let state = if figure.get("slow_above").is_some() || figure.get("failing_above").is_some() { format!(", {}", state_word(r.state)) } else { String::new() };
            format!("{}{state}", in_unit(x, figure["unit"].as_str()))
        }
        None => format!("no value ({})", r.why.as_deref().unwrap_or("none read")),
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The figures of a stat, a ring, a living drawing or a health panel, each named as the page's
/// readout names it, read; then the panel's state from them.
fn judge_figures(id: &str, kind: &str, options: &Value, answers: &BTreeMap<String, Answered>, v: u64) -> Judged {
    // (name, group for the words, the figure, its reading)
    let mut read: Vec<(String, String, Value, Reading)> = Vec::new();
    let mut one = |name: String, group: String, figure: &Value, of: Option<&Value>| {
        let r = read_figure(figure, of, answers, v);
        read.push((name, group, figure.clone(), r));
    };
    let mut tiles: Vec<(String, Option<String>)> = Vec::new();
    match kind {
        "stat" => {
            if options.get("figure").is_some() {
                one(format!("{id}/figure"), String::new(), &options["figure"], None);
            }
            for (i, f) in list(&options["also"]).iter().enumerate() {
                one(format!("{id}/also/{i}"), "also".into(), f, None);
            }
        }
        "ring" => one(format!("{id}/figure"), String::new(), &options["figure"], Some(&options["of"])),
        "living-drawing" | "health" => {
            let map_parts: Option<Vec<Value>> = answers.get(MAP).and_then(Answered::json).map(|m| list(&m["parts"]).to_vec());
            let key = if kind == "health" { "tiles" } else { "parts" };
            for p in list(&options[key]) {
                let part = p["part"].as_str().unwrap_or("");
                for (i, f) in list(&p["figures"]).iter().enumerate() {
                    one(format!("{id}/{part}/{i}"), part.to_string(), f, None);
                }
                if kind == "health" {
                    let workload = match &map_parts {
                        Some(parts) => parts.iter().find(|m| m["id"] == part && m["is"] == "workload").map(|m| m["state"].as_str().unwrap_or("not known").to_string()),
                        None => None,
                    };
                    tiles.push((part.to_string(), workload));
                }
            }
            for e in list(&options["edges"]) {
                if e.get("rate").is_some() {
                    let edge = format!("{}>{}", e["from_part"].as_str().unwrap_or(""), e["to_part"].as_str().unwrap_or(""));
                    one(format!("{id}/{edge}/rate"), edge, &e["rate"], None);
                }
            }
        }
        _ => {}
    }
    let mut j = judged("answered", "");
    for (name, _, figure, r) in &read {
        j.figures.insert(name.clone(), figure_json(figure, r));
    }
    let valued = read.iter().filter(|(.., r)| r.value.is_some()).count();
    j.drawn = valued;
    // The words: each group's figures together, `backend 6.357%, 1.565 s`.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for (_, group, figure, r) in &read {
        let w = figure_words(figure, r);
        match groups.iter_mut().find(|(g, _)| g == group) {
            Some((_, all)) => all.push(w),
            None => groups.push((group.clone(), vec![w])),
        }
    }
    let mut words: Vec<String> = groups.iter().map(|(g, all)| if g.is_empty() { all.join(", ") } else { format!("{g} {}", all.join(", ")) }).collect();
    // A health panel draws its tiles' states (`health.tsx`: its values are the tiles whose state
    // is known): one of no tiles draws nothing, and a tile is known by a figure or its workload.
    let mut known_tiles = 0;
    if kind == "health" {
        let states: Vec<String> = tiles.iter().map(|(part, workload)| {
            let readings: Vec<Reading> = read.iter().filter(|(_, g, ..)| g == part).map(|(.., r)| r.clone()).collect();
            let s = tile_health(&readings, workload.as_deref());
            known_tiles += usize::from(s != State::Unknown);
            j.figures.insert(format!("{id}/{part}"), json!({ "label": "health", "unit": null, "value": null, "state": state_word(s), "incomplete": false, "why": null, "workload": workload }));
            format!("{part} {}", state_word(s))
        }).collect();
        if !states.is_empty() {
            words.insert(0, format!("tiles: {}", states.join(", ")));
        }
    }
    j.words = words.join("; ");
    if kind == "health" {
        j.drawn = known_tiles;
        j.state = if tiles.is_empty() {
            j.words = "the panel has no tiles".into();
            "empty"
        } else if read.iter().any(|(.., r)| r.incomplete) {
            "cut"
        } else if known_tiles == 0 {
            "empty"
        } else if known_tiles < tiles.len() {
            "partial"
        } else {
            "answered"
        };
        return j;
    }
    // Answered only where the page draws a value: a drawing of parts with no figure, and edges
    // with no rate, draws none (`living-drawing.tsx`: its values are its figures' and rates').
    j.state = if read.is_empty() {
        j.words = if kind == "living-drawing" { "draws its parts, with no figure".into() } else { "no figure to draw".into() };
        "empty"
    } else if read.iter().any(|(.., r)| r.incomplete) {
        "cut"
    } else if valued == 0 {
        "empty"
    } else if valued < read.len() {
        "partial"
    } else {
        "answered"
    };
    j
}

/// The first query of a panel its type draws, with its answer: what a table, a bar chart, a map
/// of places or a list of lines draws from.
fn first_drawn<'a>(queries: &'a [Value], answers: &'a BTreeMap<String, Answered>, reads: &[&str]) -> Option<(&'a Value, &'a Answered)> {
    queries.iter().filter(|q| q["kind"].as_str().is_some_and(|k| reads.contains(&k))).find_map(|q| Some((q, answers.get(q["id"].as_str()?)?)))
}

/// A line's value at V and whether it draws anything over the range.
struct Line {
    label: String,
    at_v: Reading,
    drawn: bool,
}

/// The lines of one query's answer, as a time series draws them: each series of an app series;
/// each group of a log-stats answer for each aggregate (or the one its entry names); the series
/// a workload or host entry names.
fn lines_of(q: &Value, field: Option<&str>, json: &Value, v: u64) -> Vec<Line> {
    let kind = q["kind"].as_str().unwrap_or("");
    let func = q["fn"].as_str();
    let id = q["id"].as_str().unwrap_or("");
    match kind {
        "app-series" => list(&json["series"]).iter().map(|s| {
            let mut one = json.clone();
            one["series"] = json!([s]);
            Line { label: ask::labels_text(&s["labels"], id), at_v: ask::read_at(kind, func, &one, None, Some(figures::Reduce::One), v), drawn: list(&s["values"]).iter().any(|x| !x.is_null()) }
        }).collect(),
        "log-stats" => {
            let aggs: Vec<String> = match field {
                Some(f) => vec![f.to_string()],
                None => list(&json["aggs"]).iter().filter_map(Value::as_str).map(str::to_string).collect(),
            };
            let mut out = Vec::new();
            for g in list(&json["groups"]) {
                let mut one = json.clone();
                one["groups"] = json!([g]);
                for agg in &aggs {
                    let drawn = !g["values"][agg].is_null() || list(&g["buckets"]).iter().any(|b| !b["values"][agg].is_null());
                    out.push(Line { label: format!("{} {agg}", ask::labels_text(&g["by"], id)), at_v: ask::read_at(kind, None, &one, Some(agg), Some(figures::Reduce::One), v), drawn });
                }
            }
            out
        }
        "workload-metrics" | "host-metrics" => match field {
            Some(f) => {
                let at_v = ask::read_at(kind, None, json, Some(f), None, v);
                let drawn = at_v.value.is_some() || serde_json::to_string(json).is_ok_and(|t| t.contains(&format!("\"{f}\"")));
                vec![Line { label: format!("{id} {f}"), at_v, drawn }]
            }
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// The words of the answers a panel draws from that are not whole, and what else they say.
fn said_of_all(queries: &[&Value], answers: &BTreeMap<String, Answered>) -> (bool, Vec<String>) {
    let mut whole = true;
    let mut said = Vec::new();
    for q in queries {
        let Some(json) = q["id"].as_str().and_then(|id| answers.get(id)).and_then(Answered::json) else { continue };
        let (w, s) = ask::said_as(q["kind"].as_str().unwrap_or(""), q, json, true);
        whole &= w;
        let id = q["id"].as_str().unwrap_or("");
        said.extend(s.into_iter().map(|s| format!("query {id}: {s}")));
    }
    (whole, said)
}

/// Some of a list in words: the first `n`, and how many more.
fn some(all: &[String], n: usize) -> String {
    let shown = all.iter().take(n).cloned().collect::<Vec<_>>().join(", ");
    if all.len() > n { format!("{shown}, and {} more", all.len() - n) } else { shown }
}

/// The geo panel's place fields (`ui/src/paneltypes/geo.tsx`).
const COUNTRY: &str = "attr.geo.country.iso_code";
const CITY: &str = "attr.geo.city_name";
const LAT: &str = "attr.geo.location.lat";
const LON: &str = "attr.geo.location.lon";

/// A log-stats query's sort as the server reads it (`ui/src/dash/lines.ts`'s `sortOf`): its
/// aggregate, and whether the most come first.
fn sort_of(q: &Value) -> Option<(String, bool)> {
    let s = q["sort"].as_str()?;
    Some(match (s.strip_suffix(":desc"), s.strip_suffix(":asc")) {
        (Some(agg), _) => (agg.to_string(), true),
        (_, Some(agg)) => (agg.to_string(), false),
        _ => (s.to_string(), false),
    })
}

fn texts(v: &Value) -> Vec<&str> {
    list(v).iter().filter_map(Value::as_str).collect()
}

/// Whether an answer's range begins before the rows the server holds.
fn before_retention(json: &Value) -> bool {
    matches!((json["available_from"].as_u64(), json["from"].as_u64()), (Some(held), Some(from)) if held > from)
}

/// What a type drew from its answers, as its page file reads them.
enum Drew {
    /// `n` values drawn, in words, and the lines asked for that drew nothing.
    Values { n: usize, words: String, missing: Vec<String> },
    /// The type draws nothing from what it was given, and says why: its rule, not the server's.
    Cannot(String),
}

fn drew(n: usize, words: String) -> Drew {
    Drew::Values { n, words, missing: Vec::new() }
}

/// Bars, as `bars.tsx`'s `barsOf` and `Bars` read them: each query's bars (an app series' lines
/// at V; a log-stats group's value over the range, of the aggregate its sort names, else of its
/// only one, else of none), ranked as the page ranks them, and the first `limit` of them shown.
fn bars_of(queries: &[&Value], json_of: &dyn Fn(&Value) -> Option<Value>, limit: usize, unit: Option<&str>, v: u64) -> Drew {
    struct Ranked {
        bars: Vec<(String, Option<f64>)>,
        basis: String,
        least: bool,
    }
    let mut all = Vec::new();
    let mut notes = Vec::new();
    for q in queries {
        let Some(json) = json_of(q) else { continue };
        let sort = sort_of(q);
        let (bars, basis) = match q["kind"].as_str() {
            Some("log-stats") => {
                let aggs = texts(&json["aggs"]);
                let field = match &sort {
                    Some((agg, _)) if aggs.contains(&agg.as_str()) => Some(agg.clone()),
                    _ if aggs.len() == 1 => Some(aggs[0].to_string()),
                    _ => None,
                };
                let Some(field) = field else {
                    notes.push(format!("name the aggregate the bars read: give the query a sort by one of {}", aggs.join(", ")));
                    continue;
                };
                if before_retention(&json) {
                    notes.push("rows before the server's retention are gone: the range's total is not known".into());
                    continue;
                }
                let bars = list(&json["groups"]).iter().map(|g| (ask::labels_text(&g["by"], "all"), g["values"][&field].as_f64())).collect::<Vec<_>>();
                (bars, format!("log-stats {field}"))
            }
            _ => {
                let bars = lines_of(q, None, &json, v).into_iter().map(|l| (l.label, l.at_v.value)).collect();
                (bars, format!("app-series {}", q["fn"].as_str().unwrap_or("rate")))
            }
        };
        let mut bars = bars;
        if json["truncated"] != true && sort.is_none() {
            bars.sort_by(|a, b| b.1.unwrap_or(f64::NEG_INFINITY).total_cmp(&a.1.unwrap_or(f64::NEG_INFINITY)));
        }
        all.push(Ranked { bars, basis, least: sort.is_some_and(|(_, desc)| !desc) });
    }
    let ranked: Vec<&Ranked> = all.iter().filter(|r| !r.bars.is_empty()).collect();
    let shown: Vec<(String, Option<f64>)> = if ranked.len() < 2 {
        all.iter().flat_map(|r| r.bars.clone()).take(limit).collect()
    } else if ranked.iter().map(|r| &r.basis).collect::<BTreeSet<_>>().len() > 1 {
        all.iter().flat_map(|r| r.bars.iter().take(limit).cloned()).collect()
    } else {
        let least = ranked.iter().all(|r| r.least);
        let none = if least { f64::INFINITY } else { f64::NEG_INFINITY };
        let mut bars: Vec<(String, Option<f64>)> = all.iter().flat_map(|r| r.bars.clone()).collect();
        bars.sort_by(|a, b| if least { a.1.unwrap_or(none).total_cmp(&b.1.unwrap_or(none)) } else { b.1.unwrap_or(none).total_cmp(&a.1.unwrap_or(none)) });
        bars.into_iter().take(limit).collect()
    };
    let valued: Vec<String> = shown.iter().filter_map(|(name, x)| x.map(|x| format!("{name} {}", in_unit(x, unit)))).collect();
    if valued.is_empty() && !notes.is_empty() {
        return Drew::Cannot(notes.join("; "));
    }
    let mut words = format!("{}: {}", count(valued.len() as u64, "bar", "bars"), some(&valued, limit.min(6)));
    for n in notes {
        words.push_str(&format!("; {n}"));
    }
    drew(valued.len(), words)
}

/// Places, as `geo.tsx`'s `placesOf` reads them: its first log-stats query, counted (its
/// aggregate count, sorted by count when sorted), grouped by the place its options draw (a
/// country, or a city or its coordinates), and, when the answer is cut, only by that. A place is
/// drawn when it has one; a group with none is counted apart, and a city with no coordinates is
/// listed, not drawn.
fn places_of(queries: &[Value], json_of: &dyn Fn(&Value) -> Option<Value>, options: &Value) -> Drew {
    let Some(q) = queries.iter().find(|q| q["kind"] == "log-stats") else { return Drew::Cannot("a geo panel reads a log-stats query of its places, and this has none".into()) };
    let Some(json) = json_of(q) else { return drew(0, String::new()) };
    if before_retention(&json) {
        return Drew::Cannot("rows before the server's retention are gone: the range's total is not known".into());
    }
    let aggs = texts(&json["aggs"]);
    let sort = sort_of(q);
    let sorted_else = sort.as_ref().map(|(agg, _)| agg.as_str()).filter(|agg| *agg != "count");
    if !aggs.contains(&"count") || sorted_else.is_some() {
        return Drew::Cannot(format!("a map is shaded by its lines' count: give the query the aggregate count{}", sorted_else.map(|agg| format!(", and sort it by count, not {agg}")).unwrap_or_default()));
    }
    let by = texts(&q["by"]);
    let city = options["by"] == "city";
    if !city && !by.contains(&COUNTRY) {
        return Drew::Cannot(format!("a map by country reads groups by {COUNTRY}; this query groups by {}", if by.is_empty() { "nothing".to_string() } else { by.join(", ") }));
    }
    if city && !by.contains(&CITY) && !(by.contains(&LAT) && by.contains(&LON)) {
        return Drew::Cannot(format!("a map by city reads groups by {CITY}, or by {LAT} and {LON}; this query groups by {}", if by.is_empty() { "nothing".to_string() } else { by.join(", ") }));
    }
    let own: &[&str] = if city { &[CITY, LAT, LON] } else { &[COUNTRY] };
    let cut = json["truncated"] == true;
    let keyed = if city { CITY } else { COUNTRY };
    let distinct: BTreeSet<&str> = by.iter().copied().collect();
    if cut && (by.iter().any(|b| !own.contains(b)) || (city && (by.contains(&LAT) || by.contains(&LON))) || distinct != BTreeSet::from([keyed])) {
        return Drew::Cannot(format!("the answer was cut short and its groups are not one place each, so no place's count is known: group by {keyed} alone"));
    }
    let (mut drawn, mut unnamed) = (BTreeMap::<String, f64>::new(), 0f64);
    let mut listed = 0usize;
    for g in list(&json["groups"]) {
        let Some(n) = g["values"]["count"].as_f64() else { continue };
        let label = |k: &str| g["by"][k].as_str().map_or_else(|| if g["by"][k].is_null() { String::new() } else { g["by"][k].to_string() }, str::to_string);
        if city {
            let (name, lat, lon) = (label(CITY), label(LAT).parse::<f64>(), label(LON).parse::<f64>());
            let placed = matches!((&lat, &lon), (Ok(a), Ok(o)) if a.is_finite() && o.is_finite() && a.abs() <= 90.0 && o.abs() <= 180.0);
            if name.is_empty() && !placed {
                unnamed += n;
            } else if placed {
                *drawn.entry(format!("{name}@{},{}", lat.unwrap_or(0.0), lon.unwrap_or(0.0))).or_default() += n;
            } else {
                listed += 1;
            }
        } else {
            match label(COUNTRY) {
                iso if iso.is_empty() => unnamed += n,
                iso => *drawn.entry(iso).or_default() += n,
            }
        }
    }
    let mut places: Vec<(&String, &f64)> = drawn.iter().collect();
    places.sort_by(|a, b| b.1.total_cmp(a.1));
    let named: Vec<String> = places.iter().map(|(p, n)| format!("{} {}", p.split('@').next().unwrap_or(p), number(**n))).collect();
    let mut words = format!("{}: {}", count(named.len() as u64, "place", "places"), some(&named, 4));
    if listed > 0 {
        words.push_str(&format!("; {} with no coordinates, listed and not drawn", count(listed as u64, "place", "places")));
    }
    if unnamed > 0.0 {
        words.push_str(&format!("; {} lines from places not known", number(unnamed)));
    }
    drew(named.len(), words)
}

/// A heatmap, as `heatmap.tsx`'s `readHeat` reads it: the panel's one query, an app series of
/// fn=bucket_rate, of one group (its labels less `le`), with no topk; its cells are its buckets'
/// values at each step the server holds.
fn heat_of(queries: &[Value], json_of: &dyn Fn(&Value) -> Option<Value>) -> Drew {
    let q = match queries {
        [] => return Drew::Cannot("This panel has no query: a heatmap reads one app-series query with fn=bucket_rate.".into()),
        [one] => one,
        many => return Drew::Cannot(format!("This panel has {} queries: a heatmap draws one.", many.len())),
    };
    const READS: &str = "a heatmap reads fn=bucket_rate: one series a bucket, of each bucket's observations a second";
    if q["kind"] != "app-series" || q["fn"] != "bucket_rate" {
        return Drew::Cannot(READS.into());
    }
    let Some(json) = json_of(q) else { return drew(0, String::new()) };
    if let Some(k) = q.get("topk") {
        return Drew::Cannot(format!("This answer keeps the {k} busiest buckets at each step (topk): a heatmap of part of it would draw the others too low, so nothing is drawn."));
    }
    let series = list(&json["series"]);
    let mut groups: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for s in series {
        let Some(le) = s["labels"]["le"].as_str() else { return Drew::Cannot(format!("A series of this answer has no bucket bound, le: {READS}.")) };
        let mut rest = s["labels"].as_object().cloned().unwrap_or_default();
        rest.remove("le");
        *groups.entry(Value::Object(rest).to_string()).or_default().entry(le.to_string()).or_default() += 1;
    }
    let many: usize = groups.values().map(|g| g.values().copied().max().unwrap_or(0)).sum();
    if many > 1 {
        return Drew::Cannot(format!("This answer has {many} groups: a heatmap draws one. Pick one with where, or ask without by."));
    }
    let held = json["available_from"].as_u64();
    let steps: Vec<Option<u64>> = list(&json["steps"]).iter().map(Value::as_u64).collect();
    let kept = |i: usize| held.is_none_or(|h| steps.get(i).copied().flatten().is_some_and(|t| t >= h));
    let cells: usize = series.iter().map(|s| list(&s["values"]).iter().enumerate().filter(|(i, x)| !x.is_null() && kept(*i)).count()).sum();
    if series.is_empty() {
        return drew(0, "No observations in this range.".into());
    }
    if cells == 0 {
        return drew(0, format!("The answer has {} and no rate at any step it holds: a rate needs two samples of a bucket in its window. That is not a count of no observations.", count(series.len() as u64, "bucket", "buckets")));
    }
    drew(cells, format!("{} over the range, {} with a value", count(series.len() as u64, "bucket", "buckets"), count(cells as u64, "cell", "cells")))
}

/// A panel of lines, bars, rows, places, spans or buckets: drawn from its answers.
fn judge_drawn(p: &Value, ty: &PanelType, answers: &BTreeMap<String, Answered>, v: u64) -> Judged {
    let queries = list(&p["queries"]);
    let options = &p["options"];
    let unit = options["unit"].as_str();
    let drawn_from: Vec<&Value> = match ty.judge {
        Judge::Lines | Judge::Heatmap | Judge::Bars => queries.iter().filter(|q| q["kind"].as_str().is_some_and(|k| ty.reads.contains(&k))).collect(),
        _ => first_drawn(queries, answers, ty.reads).map(|(q, _)| vec![q]).unwrap_or_default(),
    };
    let (whole, said) = said_of_all(&drawn_from, answers);
    let json_of = |q: &Value| q["id"].as_str().and_then(|id| answers.get(id)).and_then(Answered::json).cloned();
    let got = match ty.judge {
        Judge::Lines => {
            // The lines its series entries name, or every query's: each entry is a line asked for,
            // and one that draws nothing is said, never dropped. A line that came back with no
            // value in the range is a line missing (the panel is partial); an entry whose answer
            // holds no line at all, such as failures where none happened, is said and draws none.
            let entries: Vec<(Value, Option<String>)> = match list(&options["series"]) {
                [] => drawn_from.iter().map(|q| ((*q).clone(), None)).collect(),
                entries => entries.iter().filter_map(|e| {
                    let q = queries.iter().find(|q| q["id"] == e["query"])?;
                    Some((q.clone(), e["field"].as_str().map(str::to_string)))
                }).collect(),
            };
            let mut lines: Vec<Line> = Vec::new();
            let (mut missing, mut none) = (Vec::new(), Vec::new());
            for (q, field) in &entries {
                let Some(json) = json_of(q) else { continue };
                let all = lines_of(q, field.as_deref(), &json, v);
                let of = format!("query {}{}", q["id"].as_str().unwrap_or(""), field.as_ref().map(|f| format!(" {f}")).unwrap_or_default());
                if all.is_empty() {
                    none.push(format!("{of}: nothing it names came back in the range"));
                } else if all.iter().all(|l| !l.drawn) {
                    missing.push(format!("{of}: its line has no value in the range"));
                }
                lines.extend(all.into_iter().filter(|l| l.drawn));
            }
            let at: Vec<String> = lines.iter().map(|l| format!("{} {}", l.label, l.at_v.value.map_or_else(|| format!("no value ({})", l.at_v.why.as_deref().unwrap_or("")), |x| in_unit(x, unit)))).collect();
            let mut words = format!("{}; at V: {}", count(lines.len() as u64, "line", "lines"), some(&at, 4));
            for m in missing.iter().chain(&none) {
                words.push_str(&format!("; {m}"));
            }
            Drew::Values { n: lines.len(), words, missing }
        }
        Judge::Bars => bars_of(&drawn_from, &json_of, options["limit"].as_u64().unwrap_or(10) as usize, unit, v),
        Judge::Geo => places_of(queries, &json_of, options),
        Judge::Heatmap => heat_of(queries, &json_of),
        Judge::Table => {
            let Some(q) = drawn_from.first() else { return judged("empty", "no query it draws") };
            let json = json_of(q).unwrap_or(Value::Null);
            let key = match q["kind"].as_str().unwrap_or("") {
                "traces" => "traces",
                "log-stats" => "groups",
                "app-series" => "series",
                "app-logs" => "lines",
                "sources" => "sources",
                _ => "values",
            };
            let rows = list(&json[key]).len();
            let more = queries.len().saturating_sub(1);
            let others = if more > 0 { format!("; {} not drawn: a table draws its first", count(more as u64, "other query", "other queries")) } else { String::new() };
            drew(rows, if rows == 0 { format!("no row of query {}{others}", q["id"].as_str().unwrap_or("")) } else { format!("{} of query {}{others}", count(rows as u64, "row", "rows"), q["id"].as_str().unwrap_or("")) })
        }
        Judge::Logs => {
            let Some(q) = drawn_from.first() else { return judged("empty", "no query it draws") };
            let json = json_of(q).unwrap_or(Value::Null);
            let lines = list(&json["lines"]);
            let newest = lines.iter().filter_map(|l| l["time_ns"].as_u64()).max().map(|t| format!(", the newest at {}", ask::utc_ms(t))).unwrap_or_default();
            drew(lines.len(), format!("{}{newest}", count(lines.len() as u64, "line", "lines")))
        }
        Judge::Trace => {
            let Some(q) = drawn_from.first() else { return judged("empty", "no query it draws") };
            let json = json_of(q).unwrap_or(Value::Null);
            let spans = list(&json["spans"]);
            let root = spans.iter().find(|s| s["parent_span_id"].as_str().is_none_or(str::is_empty)).map(|s| match s["duration_ns"].as_u64() {
                Some(ns) => format!(", its root {} took {}", s["name"].as_str().unwrap_or(""), ask::took(ns)),
                None => format!(", its root {} has no duration", s["name"].as_str().unwrap_or("")),
            }).unwrap_or_default();
            drew(spans.len(), format!("{} of trace {}{root}", count(spans.len() as u64, "span", "spans"), json["trace_id"].as_str().unwrap_or("")))
        }
        Judge::Figures | Judge::Unjudged => drew(0, String::new()),
    };
    let (n, words, missing, cannot) = match got {
        Drew::Values { n, words, missing } => (n, words, missing, false),
        Drew::Cannot(why) => (0, why, Vec::new(), true),
    };
    let state = if cannot {
        "refused"
    } else if !whole {
        "cut"
    } else if n == 0 {
        "empty"
    } else if !missing.is_empty() {
        "partial"
    } else {
        "answered"
    };
    let words = if n == 0 && !cannot {
        match ty.judge {
            Judge::Lines => "no line: nothing its queries name came back in the range".to_string(),
            Judge::Logs => "no line in the range".into(),
            Judge::Trace => "no span of the trace".into(),
            Judge::Bars => "no bar: nothing its query names came back in the range".into(),
            Judge::Geo => format!("no place: no line came back from a place in the range{}", words.split_once("; ").map(|(_, rest)| format!("; {rest}")).unwrap_or_default()),
            Judge::Heatmap if words.is_empty() => "no bucket: nothing its query names came back in the range".into(),
            Judge::Heatmap => words,
            Judge::Table => words,
            _ => format!("nothing to draw: {words}"),
        }
    } else {
        words
    };
    Judged { state, words, figures: Map::new(), drawn: n, said }
}

/// What a panel would draw from its answers, by its type's rule: each query by its id, the map's
/// by `MAP` for a type that needs the parts.
fn judge(p: &Value, ty: &PanelType, answers: &BTreeMap<String, Answered>, v: u64) -> Judged {
    let (id, kind) = (p["id"].as_str().unwrap_or(""), p["type"].as_str().unwrap_or(""));
    match ty.judge {
        Judge::Figures => judge_figures(id, kind, &p["options"], answers, v),
        Judge::Unjudged => {
            let n = answers.iter().filter(|(id, a)| *id != MAP && matches!(a, Answered::Answer { .. })).count();
            judged("unjudged", format!("an {kind} panel draws its own markup from its answers, which infr does not judge: {} of its {} answered", count(n as u64, "query", "queries"), list(&p["queries"]).len()))
        }
        _ => judge_drawn(p, ty, answers, v),
    }
}

/// A panel's state and words from its answers alone, as `verify` judges it before what stops a
/// query (a refusal, the check, a wait) is said over it: `{ state, words, drawn, said }`. For the
/// cases the page is held to beside it (`schema/examples/panels.cases.json`).
pub fn judge_panel(p: &Value, answers: &BTreeMap<String, Answered>, v: u64) -> Value {
    let Some(ty) = type_of(p["type"].as_str().unwrap_or("")) else { return json!({ "state": "unjudged", "words": "a type infr does not know", "drawn": 0, "said": [] }) };
    let j = judge(p, ty, answers, v);
    json!({ "state": j.state, "words": j.words, "drawn": j.drawn, "said": j.said })
}

// ---- Asking. ----

/// The id the map's request is kept by, which no query of a document can have.
pub const MAP: &str = "@map";

/// A refusal in words, as a panel says it: `refused (404): the server's words`.
fn words_of(r: &Refusal) -> String {
    match r.http {
        Some(422) => format!("not taken (422): {}", r.error),
        Some(s) if (400..500).contains(&s) => format!("refused ({s}): {}", r.error),
        Some(s) => format!("not now ({s}): {}", r.error),
        None => r.error.clone(),
    }
}

/// The requests asked, each once.
struct Asker<'c> {
    c: &'c Client,
    seen: BTreeMap<String, Result<Value, String>>,
    /// The requests the server did not answer now (a 5xx): the verify's status is then 5.
    not_now: usize,
}

impl Asker<'_> {
    /// A request's answer, or the server's refusal in words. No answer at all ends the verify; a
    /// 5xx is its panel's refusal, and makes the verify's status "not now".
    fn ask(&mut self, request: &str) -> Result<Result<Value, String>, Refusal> {
        if let Some(got) = self.seen.get(request) {
            return Ok(got.clone());
        }
        let got = match self.c.get_json(request) {
            Ok(v) => Ok(v),
            Err(r) if r.http.is_none() && r.exit == Exit::NotNow => return Err(r),
            Err(r) => {
                if r.exit == Exit::NotNow {
                    self.not_now += 1;
                }
                Err(words_of(&r))
            }
        };
        self.seen.insert(request.to_string(), got.clone());
        Ok(got)
    }
}

/// `--var NAME=VALUE`, each.
fn vars_of(a: &Args) -> Result<BTreeMap<String, String>, Refusal> {
    let mut out = BTreeMap::new();
    for given in a.strs("vars")? {
        let Some((name, value)) = given.split_once('=') else {
            return Err(Refusal::usage(format!("--var takes NAME=VALUE, such as --var route=/api/orders, not {given}")));
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return Err(Refusal::usage(format!("{name:?} is not a variable's name: a name is lowercase letters, digits and _")));
        }
        out.insert(name.to_string(), value.to_string());
    }
    Ok(out)
}

/// The dashboard's own check against the project at a version: its problems, each at its pointer.
fn check(c: &Client, project: &str, pv: Option<u64>, text: &str) -> Result<Vec<Problem>, Refusal> {
    let pv = pv.map(|v| v.to_string());
    let mut params = vec![("project", project)];
    if let Some(v) = &pv {
        params.push(("project_version", v.as_str()));
    }
    let answer = c.send("POST", &client::path(&["v1", "check", "dashboard"], &params), &[("content-type", "application/json")], Some(text.as_bytes()))?;
    if answer.status == 422 {
        return Ok(Refusal::from_answer(&answer).problems);
    }
    answer.ok()?;
    Ok(Vec::new())
}

/// Args: `project`, `slug`, `vars` (each `NAME=VALUE`); the times. Answers `{ project, slug,
/// version, project_version, window, variables, problems, panels, count, ok }`; when any panel
/// is not answered, or the check found a problem, the same answer with status 1.
pub fn verify_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug) = (a.str("project")?, a.str("slug")?);
    let given = vars_of(a)?;
    let asked_version = a.opt_u64("version")?;
    // One frame for every question: its V, its K (clamped once), and below, the project's version
    // and the dashboard's, each resolved once and sent on every request.
    let w = ops::window(c, a, project)?;
    if let Some(d) = w.dashboard.as_deref().filter(|d| *d != slug) {
        return Err(Refusal::usage(format!("the address is of the dashboard {d}, not {slug}: give its slug, or an address of {slug}")));
    }
    // The project, for its version and its landing, when the frame does not say them.
    let mut pv = w.project_version;
    let mut dv = w.dashboard_version;
    if pv.is_none() || (dv.is_some() && w.dashboard.is_none()) {
        let at = pv.map(|v| v.to_string());
        let q: Vec<(&str, &str)> = at.as_deref().map(|v| vec![("version", v)]).unwrap_or_default();
        let answer = c.get(&client::path(&["v1", "projects", project], &q))?.ok()?;
        pv = pv.or(answer.version());
        let landing = answer.json()?["landing"].as_str().map(str::to_string);
        if let (Some(d), None) = (dv, &w.dashboard)
            && landing.as_deref() != Some(slug)
        {
            // An address with a dashboard version and no dash is of the landing it shows.
            let of = landing.map_or_else(|| "a landing the project does not name".to_string(), |l| format!("the landing {l}"));
            return Err(Refusal::usage(format!("the address holds version {d} of {of}, not of {slug}: give its slug, or an address of {slug}")));
        }
    }
    match (asked_version, dv) {
        (Some(n), Some(d)) if n != d => return Err(Refusal::usage(format!("the address holds version {d} of {slug}, not version {n}: give one of them"))),
        (Some(n), _) => dv = Some(n),
        _ => {}
    }
    let asked_v = dv.map(|v| v.to_string());
    let q: Vec<(&str, &str)> = asked_v.as_deref().map(|v| vec![("version", v)]).unwrap_or_default();
    let got = c.get(&client::path(&["v1", "projects", project, "dashboards", slug], &q))?.ok()?;
    let version = got.version().or(dv);
    if let (Some(want), Some(have)) = (dv, version)
        && want != have
    {
        return Err(Refusal::new(Exit::Refused, format!("the server gave version {have} of {slug}, not version {want}, the one asked: nothing was verified")));
    }
    let text = got.text()?.to_string();
    let doc: Value = serde_json::from_str(&text).map_err(|e| Refusal::new(Exit::Refused, format!("the dashboard {slug} the server gave is not JSON: {e}")))?;
    let schema = doc["schema"].as_str().unwrap_or("infrensic.dashboard/1").to_string();
    let kinds = ask::kinds(c, Some(&schema))?;
    let problems = check(c, project, pv, &text)?;
    let mut asker = Asker { c, seen: BTreeMap::new(), not_now: 0 };

    // The variables, chosen as the page chooses them.
    let mut values: BTreeMap<String, (String, &'static str)> = w.vars.iter().map(|(k, v)| (k.clone(), (v.clone(), "the address"))).collect();
    for (k, v) in &given {
        values.insert(k.clone(), (v.clone(), "--var"));
    }
    let variables = list(&doc["variables"]);
    let declared: BTreeSet<String> = variables.iter().filter_map(|v| v["name"].as_str()).map(str::to_string).collect();
    for name in given.keys() {
        if !declared.contains(name) {
            return Err(Refusal::usage(format!("the dashboard {slug} has no variable {name}: its variables are {}", if declared.is_empty() { "none".to_string() } else { declared.iter().cloned().collect::<Vec<_>>().join(", ") })));
        }
    }
    let mut chosen_values: BTreeMap<String, String> = BTreeMap::new();
    let mut anys: BTreeSet<String> = BTreeSet::new();
    let mut said_vars = Vec::new();
    let list_page = ask::page_of(&w, project, pv, false);
    for var in variables {
        let name = var["name"].as_str().unwrap_or("").to_string();
        let (choice, by) = chosen(var, &values, &w.any);
        let mut entry = json!({ "name": name, "value": null, "any": false, "by": by, "first": null });
        match choice {
            Chosen::Value(x) => {
                entry["value"] = json!(x);
                chosen_values.insert(name.clone(), x);
            }
            Chosen::Any => {
                entry["any"] = json!(true);
                anys.insert(name.clone());
            }
            Chosen::None => {
                // Its list, for the first value it gives: what the reader would choose from.
                let kind = var["query"]["kind"].as_str().unwrap_or("");
                if let Ok(binding) = ask::binding_of(&kinds, kind)
                    && let Ok(put) = filled(&var["query"], &binding, &chosen_values, &anys)
                    && let Ok(request) = infr_server::schema::request_of(&binding, &put, &list_page)
                    && let Ok(Ok(answer)) = asker.ask(&request)
                {
                    entry["first"] = answer["values"][0]["value"].clone();
                }
            }
        }
        said_vars.push(entry);
    }

    // The panels.
    let mut panels = Vec::new();
    for (i, p) in list(&doc["panels"]).iter().enumerate() {
        let id = p["id"].as_str().unwrap_or("").to_string();
        let kind = p["type"].as_str().unwrap_or("").to_string();
        let under = format!("/panels/{i}");
        let mine: Vec<&Problem> = problems.iter().filter(|x| x.at == under || x.at.starts_with(&format!("{under}/"))).collect();
        let Some(ty) = type_of(&kind) else {
            panels.push(json!({ "id": id, "type": kind, "title": p["title"], "state": "unjudged", "words": format!("infr does not know how to judge a panel of type {kind}"), "figures": {}, "drawn": 0, "said": [], "queries": [] }));
            continue;
        };
        let page = ask::page_of(&w, project, pv, (ty.over_time)(&p["options"]));
        let mut answers: BTreeMap<String, Answered> = BTreeMap::new();
        let mut asked = Vec::new();
        let mut queries: Vec<Value> = list(&p["queries"]).to_vec();
        for (j, q) in queries.iter_mut().enumerate() {
            if q.get("id").is_none() {
                q["id"] = json!(j.to_string());
            }
        }
        if ty.needs_parts {
            queries.insert(0, json!({ "id": MAP, "kind": "map", "lookback_s": 300 }));
        }
        let first_query = if ty.needs_parts { 1 } else { 0 };
        for (j, q) in queries.iter().enumerate() {
            let qid = q["id"].as_str().unwrap_or("").to_string();
            let qkind = q["kind"].as_str().unwrap_or("").to_string();
            let at = format!("{under}/queries/{}", j.wrapping_sub(first_query));
            let stopped: Vec<&str> = if j < first_query { Vec::new() } else { mine.iter().filter(|x| x.at == at || x.at.starts_with(&format!("{at}/"))).map(|x| x.why.as_str()).collect() };
            let mut request = Value::Null;
            let answered = if !stopped.is_empty() {
                Answered::Stopped(format!("the check: {}", stopped.join("; ")))
            } else if j >= first_query && !ty.reads.contains(&qkind.as_str()) {
                let reads = match ty.reads {
                    [one] => one.to_string(),
                    [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
                    [] => String::new(),
                };
                Answered::Stopped(format!("a {kind} panel draws {reads} queries; query {qid} is a{} {qkind} query", if qkind.starts_with(['a', 'e', 'i', 'o', 'u']) { "n" } else { "" }))
            } else {
                match ask::binding_of(&kinds, &qkind) {
                    Err(_) => Answered::Stopped(format!("the server does not know the query kind {qkind}")),
                    Ok(binding) => match filled(q, &binding, &chosen_values, &anys) {
                        Err(why) => match waits_for(&why).filter(|n| declared.contains(*n)) {
                            Some(n) => Answered::Waiting(format!("choose a value for {n}: this panel reads ${n}")),
                            None => Answered::Stopped(why),
                        },
                        Ok(put) => match infr_server::schema::request_of(&binding, &put, &page) {
                            Err(why) => Answered::Stopped(why),
                            Ok(url) => {
                                request = json!(url);
                                match asker.ask(&url)? {
                                    Ok(json) => Answered::Answer { kind: qkind.clone(), func: q["fn"].as_str().map(str::to_string), json },
                                    Err(words) => Answered::Refused(words),
                                }
                            }
                        },
                    },
                }
            };
            let (status, why) = match &answered {
                Answered::Answer { .. } => ("answered", Value::Null),
                Answered::Refused(w) => ("refused", json!(w)),
                Answered::Waiting(w) => ("waiting", json!(w)),
                Answered::Stopped(w) => ("stopped", json!(w)),
            };
            asked.push(json!({ "id": qid, "kind": qkind, "request": request, "status": status, "why": why }));
            answers.insert(qid, answered);
        }
        if ty.needs_parts {
            queries.remove(0);
        }
        // The panel's own problems, not of a query: its options'.
        let own: Vec<String> = mine.iter().filter(|x| !x.at.starts_with(&format!("{under}/queries/"))).map(|x| format!("{}: {}", x.at.strip_prefix(&under).unwrap_or(&x.at), x.why)).collect();
        let mut p = p.clone();
        p["queries"] = json!(queries);
        let mut j = judge(&p, ty, &answers, w.v);
        // What stops it drawing comes first: the check, a refusal, a wait.
        let said = |want: fn(&Answered) -> bool| -> Vec<String> { answers.iter().filter(|(_, a)| want(a)).map(|(id, a)| if id == MAP { format!("the map: {}", a.said().unwrap_or("")) } else { format!("query {id}: {}", a.said().unwrap_or("")) }).collect() };
        let refused = said(|a| matches!(a, Answered::Refused(_) | Answered::Stopped(_)));
        let waiting = said(|a| matches!(a, Answered::Waiting(_)));
        if !own.is_empty() || !refused.is_empty() {
            j.state = "refused";
            j.words = own.iter().map(|o| format!("the check, at {o}")).chain(refused).collect::<Vec<_>>().join("; ");
        } else if !waiting.is_empty() {
            j.state = "waiting";
            j.words = waiting.join("; ");
        }
        let mut panel = json!({ "id": id, "type": kind, "title": p["title"], "state": j.state, "words": j.words, "figures": j.figures, "drawn": j.drawn, "said": j.said, "queries": asked });
        // A panel in the drawer is asked as the page asks it once opened. Waiting there is what it
        // does until a row or a line that opens it gives the value: it is said, and not failed.
        if infr_server::schema::in_drawer(&p) {
            panel["drawer"] = json!(true);
            if j.state == "waiting" {
                panel["words"] = json!(format!("in the drawer, until what opens it gives the value: {}", j.words));
            }
        }
        panels.push(panel);
    }

    let elsewhere: Vec<&Problem> = problems.iter().filter(|x| !x.at.starts_with("/panels/")).collect();
    let mut counted: BTreeMap<String, u64> = BTreeMap::new();
    for p in &panels {
        *counted.entry(p["state"].as_str().unwrap_or("").to_string()).or_default() += 1;
    }
    let ok = elsewhere.is_empty() && panels.iter().all(|p| p["state"] == "answered" || (p["drawer"] == true && p["state"] == "waiting"));
    // A dashboard of no panels draws nothing: it is not verified.
    let ok = ok && !panels.is_empty();
    let said: Vec<String> = if panels.is_empty() { vec!["the dashboard has no panels".into()] } else { Vec::new() };
    let v = json!({
        "project": project, "slug": slug, "version": version, "project_version": pv,
        "window": { "from": w.from, "to": w.to, "v": w.v, "k": w.k, "link_k": w.link_k, "step_s": list_page.step_s },
        "variables": said_vars, "problems": elsewhere, "panels": panels,
        "count": counted, "ok": ok, "said": said, "not_now": asker.not_now,
    });
    match (ok, asker.not_now) {
        (true, _) => Ok(v),
        (false, 0) => Err(Refusal::with_answer(Exit::NotTaken, "not every panel would draw", v)),
        (false, _) => Err(Refusal::with_answer(Exit::NotNow, "not now: the server did not answer every question of the panels", v)),
    }
}

// ---- The text. ----

/// The states in the order a count says them.
const STATES: [&str; 7] = ["answered", "partial", "cut", "empty", "waiting", "refused", "unjudged"];

/// For a person: the frame; each variable's choice; what the check found beyond the panels; one
/// line a panel; then a count.
pub fn verify_dashboard_text(v: &Value) -> Text {
    let w = &v["window"];
    let mut out = format!(
        "{} of {}, version {}, at project version {}: from {} to {}, V {}, K {}\n",
        v["slug"].as_str().unwrap_or(""),
        v["project"].as_str().unwrap_or(""),
        v["version"],
        v["project_version"],
        utc(w["from"].as_u64().unwrap_or(0)),
        utc(w["to"].as_u64().unwrap_or(0)),
        utc(w["v"].as_u64().unwrap_or(0)),
        w["k"]
    );
    if let Some(asked) = w["link_k"].as_u64() {
        out.push_str(&format!("note: the address asks K {asked}, past the end of the server's log: every panel is asked at its end, K {}, as the page reads it\n", w["k"]));
    }
    for s in list(&v["said"]).iter().filter_map(Value::as_str) {
        out.push_str(&format!("{s}: nothing is verified\n"));
    }
    if let Some(n) = v["not_now"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!("not now: the server did not answer {} now: verify again later\n", count(n, "question", "questions")));
    }
    for var in list(&v["variables"]) {
        let name = var["name"].as_str().unwrap_or("");
        let by = var["by"].as_str().unwrap_or("");
        let line = match (var["value"].as_str(), var["any"] == true) {
            (Some(x), _) => format!("{name} is {x}: {by}"),
            (None, true) => format!("{name} is any: {by}"),
            (None, false) => {
                let first = var["first"].as_str().map(|f| format!("; the first of its list is {f}: --var {name}={f}")).unwrap_or_else(|| format!("; give it with --var {name}=VALUE"));
                format!("{name} has no value, so the panels that read it wait, as the page's do: {by}{first}")
            }
        };
        out.push_str(&format!("variable {line}\n"));
    }
    for p in list(&v["problems"]) {
        out.push_str(&format!("the check: {}  {}\n", p["at"].as_str().unwrap_or(""), p["why"].as_str().unwrap_or("")));
    }
    let panels = list(&v["panels"]);
    let rows: Vec<Vec<String>> = panels.iter().map(|p| {
        let mut words = p["words"].as_str().unwrap_or("").to_string();
        let said: Vec<&str> = list(&p["said"]).iter().filter_map(Value::as_str).collect();
        if !said.is_empty() {
            words.push_str(&format!("; {}", said.join("; ")));
        }
        vec![p["id"].as_str().unwrap_or("").to_string(), p["type"].as_str().unwrap_or("").to_string(), p["state"].as_str().unwrap_or("").to_string(), words]
    }).collect();
    out.push_str(&crate::read::columns(&rows));
    let counted: Vec<String> = STATES.iter().filter_map(|s| v["count"][*s].as_u64().filter(|n| *n > 0).map(|n| format!("{n} {s}"))).collect();
    out.push_str(&format!("{}: {}\n", count(panels.len() as u64, "panel", "panels"), if counted.is_empty() { "none".to_string() } else { counted.join(", ") }));
    Text::out(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The quoted names of a `[ "a", "b" ]` list's text.
    fn quoted(text: &str) -> Vec<String> {
        text.split('"').skip(1).step_by(2).map(str::to_string).collect()
    }

    /// A type's `reads`, `overTime` and `needsParts`, as its file says them.
    fn page_type(name: &str) -> (Vec<String>, String, bool) {
        let path = root().join(format!("ui/src/paneltypes/{name}.tsx"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let def = text.split("PanelType = {").nth(1).unwrap_or_else(|| panic!("{name}.tsx has no PanelType"));
        let field = |key: &str| def.lines().map(str::trim).find_map(|l| l.strip_prefix(&format!("{key}: "))).unwrap_or_else(|| panic!("{name}.tsx has no {key}")).trim_end_matches(',').to_string();
        let reads = field("reads");
        let reads = if reads.starts_with('[') {
            quoted(&reads)
        } else {
            assert!(reads.starts_with("Object.keys(SCHEMAS[") && reads.ends_with("].queries)"), "{name}: reads {reads}");
            let mut all: Vec<String> = std::fs::read_dir(root().join("schema/dashboard/1/queries")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".schema.json").to_string()).collect();
            all.sort();
            all
        };
        (reads, field("overTime"), field("needsParts") == "true")
    }

    #[test]
    fn the_table_of_types_is_the_pages() {
        let mut names: Vec<String> = std::fs::read_dir(root().join("schema/dashboard/1/panels")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".schema.json").to_string()).collect();
        names.sort();
        assert_eq!(names.len(), 12);
        assert_eq!(TYPES.iter().map(|t| t.name).collect::<Vec<_>>(), names, "one entry a type, in order");
        for t in TYPES {
            let (reads, over_time, needs_parts) = page_type(t.name);
            assert_eq!(t.reads.iter().map(|r| r.to_string()).collect::<Vec<_>>(), reads, "{}: reads", t.name);
            assert_eq!(t.needs_parts, needs_parts, "{}: needsParts", t.name);
            match over_time.as_str() {
                "() => true" => assert!((t.over_time)(&json!({})), "{}: overTime", t.name),
                "() => false" => assert!(!(t.over_time)(&json!({ "area": { "query": "a" } })), "{}: overTime", t.name),
                area => {
                    assert!(area.contains(".area !== null"), "{}: an overTime infr does not read: {area}", t.name);
                    assert!((t.over_time)(&json!({ "area": { "query": "a" } })) && !(t.over_time)(&json!({})), "{}: over time with an area", t.name);
                }
            }
        }
    }

    #[test]
    fn a_variable_is_chosen_as_the_page_chooses_it() {
        let var = |v: Value| v;
        let given: BTreeMap<String, (String, &'static str)> = BTreeMap::from([("route".to_string(), ("/a".to_string(), "the address"))]);
        let none: BTreeMap<String, (String, &'static str)> = BTreeMap::new();
        let anys = vec!["route".to_string()];
        // By the address.
        assert_eq!(chosen(&var(json!({ "name": "route", "default": "/b", "any": true })), &given, &anys).0, Chosen::Value("/a".into()));
        // Any, as the address says, over the default, where the variable allows it.
        assert_eq!(chosen(&var(json!({ "name": "route", "default": "/b", "any": true })), &none, &anys).0, Chosen::Any);
        assert_eq!(chosen(&var(json!({ "name": "route", "default": "/b" })), &none, &anys).0, Chosen::Value("/b".into()));
        // The default; else any; else none.
        assert_eq!(chosen(&var(json!({ "name": "route", "default": "/b" })), &none, &[]).0, Chosen::Value("/b".into()));
        assert_eq!(chosen(&var(json!({ "name": "route", "any": true })), &none, &[]), (Chosen::Any, "it may be any, and has no default".to_string()));
        assert_eq!(chosen(&var(json!({ "name": "route" })), &none, &[]).0, Chosen::None);
    }

    fn series_binding() -> Binding {
        infr_server::schema::Schemas::embedded().binding("infrensic.dashboard/1", "app-series").unwrap().clone()
    }

    #[test]
    fn a_query_is_filled_as_the_page_fills_it() {
        let b = series_binding();
        let q = json!({ "id": "a", "kind": "app-series", "name": "x", "where": ["label.route!~/healthz", "label.route=$route"], "by": ["label.$key"] });
        let values = BTreeMap::from([("route".to_string(), "/a$b".to_string()), ("key".to_string(), "route".to_string())]);
        let put = filled(&q, &b, &values, &BTreeSet::new()).unwrap();
        assert_eq!(put["where"], json!(["label.route!~/healthz", "label.route=/a$$b"]), "a dollar of a value is written twice");
        assert_eq!(put["by"], json!(["label.route"]));
        // Any leaves its condition out; elsewhere it is refused.
        let anys = BTreeSet::from(["route".to_string()]);
        assert_eq!(filled(&q, &b, &values, &anys).unwrap()["where"], json!(["label.route!~/healthz"]));
        let only = json!({ "kind": "app-series", "name": "x", "where": ["label.route=$route"] });
        assert!(filled(&only, &b, &values, &anys).unwrap().get("where").is_none(), "a list left with nothing is left out");
        assert_eq!(filled(&json!({ "kind": "app-series", "name": "$route" }), &b, &values, &anys).unwrap_err(), "route is any, and this needs one value");
        let why = filled(&only, &b, &BTreeMap::new(), &BTreeSet::new()).unwrap_err();
        assert_eq!((why.as_str(), waits_for(&why)), ("$route is not given a value", Some("route")));
        // What the request is then: each $$ one dollar.
        let page = infr_server::schema::Page { from: 1, to: 2, v: 2, k: 3, step_s: Some(15.0), over_time: false, project: Some("p".into()), project_version: Some(1) };
        assert!(infr_server::schema::request_of(&b, &put, &page).unwrap().contains("where=label.route%3D%2Fa%24b"));
    }

    #[test]
    fn a_substitution_is_weighed_before_it_is_built() {
        // Each piece is weighed before it is added: past the bound, no more is asked or built.
        let mut asked = 0;
        let mut put = |_: &str| -> Result<String, String> {
            asked += 1;
            Ok("x".repeat(8))
        };
        assert_eq!(substituted("$a$a$a$a$a$a", &mut put, "$", 20), Err(Stop::Over));
        assert_eq!(asked, 3, "the third piece goes past 20 bytes, and the rest are never made");
        let b = series_binding();
        let value = "y".repeat(100);
        let many = format!("label.route={}", "$route".repeat(1000));
        let q = json!({ "kind": "app-series", "name": "x", "where": [many] });
        let values = BTreeMap::from([("route".to_string(), value.clone())]);
        assert_eq!(filled(&q, &b, &values, &BTreeSet::new()).unwrap_err(), "with its variables put in, this is longer than 4 KiB");
        // A value past a string's bound is refused before it is put in anywhere.
        let huge = BTreeMap::from([("route".to_string(), "z".repeat(MAX_STRING + 1))]);
        assert_eq!(filled(&json!({ "kind": "app-series", "name": "$route" }), &b, &huge, &BTreeSet::new()).unwrap_err(), "the value of $route is longer than 4 KiB");
        // Within both, as before.
        let few = json!({ "kind": "app-series", "name": "x", "where": [format!("label.route={}", "$route".repeat(3))] });
        assert_eq!(filled(&few, &b, &values, &BTreeSet::new()).unwrap()["where"][0], json!(format!("label.route={}", value.repeat(3))));
        // The query's 16 KiB, over strings each within 4 KiB.
        let wide: Vec<String> = (0..5).map(|_| format!("label.route={}", "$route".repeat(39))).collect();
        assert_eq!(filled(&json!({ "kind": "app-series", "name": "x", "where": wide }), &b, &values, &BTreeSet::new()).unwrap_err(), "with its variables put in, the query is longer than 16 KiB");
    }

    #[test]
    fn values_in_their_units() {
        assert_eq!(in_unit(0.06356968215158924, Some("%")), "6.357%");
        assert_eq!(in_unit(6.8166666666666655, Some("req/s")), "6.817 req/s");
        assert_eq!(in_unit(7.0, None), "7");
    }
}

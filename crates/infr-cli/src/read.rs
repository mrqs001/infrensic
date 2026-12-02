//! Reading: `infr schema`, `infr dashboard get`, `infr dashboard history`, and
//! `infr generate --dry`.
//!
//! - **`schema [WHAT]`** gives the schema bundle in one answer, `{ what, dashboard, panels, queries,
//!   example }`: the dashboard's schema (`GET /v1/schema/dashboard`), each panel type's options
//!   schema (`/v1/schema/panels`), each query kind's schema with its `x-binding` and route
//!   (`/v1/schema/queries`), and `schema/examples/every-type.dashboard.json`, a dashboard of all
//!   twelve types, built into infr. WHAT is `dashboard`, `panels`, `queries`, `example`, or one
//!   name: a panel type, a query kind, or both when a name is both (`trace`); `panel/NAME` and
//!   `query/NAME` say which. The answer holds only what was asked, in the same keys.
//! - **`dashboard get`** gives a version's text byte for byte (`GET …/dashboards/{slug}`, its
//!   ETag the version). On standard output it is the text alone, and the version is said on
//!   standard error; with `-o FILE` the text goes to the file and the version to standard output.
//! - **`dashboard history`** gives a page of versions, newest first, each with its author, note
//!   and time (`GET …/dashboards/{slug}/versions`, `limit` and `before`), and the next page's
//!   `before` when there are older ones.
//! - **`generate --dry`** gives what the generator would write, writing nothing
//!   (`GET /v1/projects/{p}/generated`): its evidence, its document, and `why_not` when the
//!   document is none. A server without the route "does not generate yet".

use serde_json::{Map, Value, json};

use crate::client::{self, Client, Exit, Refusal};
use crate::ops::{self, Args};
use crate::out::Text;

/// The dashboard of all twelve types, as the repository keeps it.
pub const EVERY_TYPE: &str = include_str!("../../../schema/examples/every-type.dashboard.json");

/// What a server without the generator's route answers, in words.
pub const NO_GENERATOR: &str = "this server does not generate yet: it has no GET /v1/projects/{name}/generated";

// ---- Words shared with discover. ----

/// A time in nanoseconds since 1970 as UTC, to the second: `2026-11-27 10:13:10 UTC`.
pub fn utc(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC", rest / 3_600, rest % 3_600 / 60, rest % 60)
}

/// `n thing` or `n things`.
pub fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A number as a person reads it: whole when it is, else to 4 significant digits.
pub fn number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else if x.abs() >= 1000.0 {
        format!("{x:.0}")
    } else {
        let digits = (3 - x.abs().log10().floor() as i32).clamp(0, 6) as usize;
        let s = format!("{x:.digits$}");
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
    }
}

/// A 404 of the server's own words that the project is not there.
fn no_project(r: &Refusal, project: &str) -> bool {
    r.http == Some(404) && r.error == format!("no project named {project}")
}

// ---- schema ----

fn schema_part(c: &Client, route: &str) -> Result<Value, Refusal> {
    c.get_json(&client::path(&["v1", "schema", route], &[]))
}

fn example() -> Value {
    serde_json::from_str(EVERY_TYPE).expect("every-type.dashboard.json is JSON")
}

/// Args: `what` (dashboard, panels, queries, example, a panel type or a query kind, or
/// `panel/NAME`, `query/NAME`), or none for the whole schema bundle.
pub fn schema(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let what = a.opt_str("what")?;
    let mut out = Map::new();
    out.insert("what".into(), json!(what));
    match what {
        None => {
            out.insert("dashboard".into(), schema_part(c, "dashboard")?);
            out.insert("panels".into(), schema_part(c, "panels")?);
            out.insert("queries".into(), schema_part(c, "queries")?);
            out.insert("example".into(), example());
        }
        Some("dashboard") => _ = out.insert("dashboard".into(), schema_part(c, "dashboard")?),
        Some("panels") => _ = out.insert("panels".into(), schema_part(c, "panels")?),
        Some("queries") => _ = out.insert("queries".into(), schema_part(c, "queries")?),
        Some("example") => _ = out.insert("example".into(), example()),
        Some(name) => {
            let (only, name) = match name.split_once('/') {
                Some(("panel" | "panels", n)) => (Some("panels"), n),
                Some(("query" | "queries", n)) => (Some("queries"), n),
                _ => (None, name),
            };
            let panels = schema_part(c, "panels")?;
            let queries = schema_part(c, "queries")?;
            for (key, all) in [("panels", &panels), ("queries", &queries)] {
                if only.is_none_or(|o| o == key)
                    && let Some(one) = all.get(name)
                {
                    out.insert(key.into(), json!({ name: one }));
                }
            }
            if !out.contains_key("panels") && !out.contains_key("queries") {
                let names = |v: &Value| v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
                let of = match only {
                    Some("panels") => "panel type",
                    Some(_) => "query kind",
                    None => "panel type or query kind",
                };
                return Err(Refusal::usage(format!("no {of} is named {name}: the panel types are {}; the query kinds are {}", names(&panels), names(&queries))));
            }
        }
    }
    Ok(Value::Object(out))
}

/// A query kind's fields, as its binding names them.
fn binding_fields(q: &Value) -> String {
    let fields: Vec<String> = q["x-binding"]["fields"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|f| f["from"].as_str()).map(str::to_string).collect();
    fields.join(" ")
}

/// For a person: a summary of the bundle, panels and queries; one schema, the dashboard's, or
/// the example in full, as JSON.
pub fn schema_text(v: &Value) -> Text {
    let o = v.as_object().cloned().unwrap_or_default();
    let single = |v: &Value| crate::out::json_text(v);
    if v["what"].is_string() && !matches!(v["what"].as_str(), Some("panels" | "queries")) {
        let mut out = String::new();
        if let Some(d) = o.get("dashboard") {
            out.push_str(&single(d));
        }
        if let Some(e) = o.get("example") {
            out.push_str(&single(e));
        }
        let both = o.contains_key("panels") && o.contains_key("queries");
        for (key, what) in [("panels", "the panel type"), ("queries", "the query kind")] {
            for (name, s) in o.get(key).and_then(Value::as_object).into_iter().flatten() {
                if both {
                    out.push_str(&format!("{what} {name}:\n"));
                }
                out.push_str(&single(s));
            }
        }
        return Text::out(out);
    }
    let mut out = String::new();
    if let Some(d) = o.get("dashboard") {
        out.push_str(&format!("dashboard  {}: {}\n", d["x-version"].as_str().unwrap_or("?"), d["description"].as_str().unwrap_or("")));
    }
    let wide = |m: &Value| m.as_object().map(|m| m.keys().map(|k| k.chars().count()).max().unwrap_or(0)).unwrap_or(0);
    if let Some(panels) = o.get("panels").and_then(Value::as_object) {
        out.push_str(&format!("{} panel types:\n", panels.len()));
        let w = wide(&o["panels"]);
        for (name, s) in panels {
            let reads = match &s["x-reads"] {
                Value::Array(r) => format!(" It reads {}.", r.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
                Value::String(any) if any == "any" => " It reads any kind.".to_string(),
                _ => String::new(),
            };
            out.push_str(&format!("  {name:w$}  {}{reads}\n", s["description"].as_str().unwrap_or("")));
        }
    }
    if let Some(queries) = o.get("queries").and_then(Value::as_object) {
        out.push_str(&format!("{} query kinds, each asked of its route with its fields:\n", queries.len()));
        let w = wide(&o["queries"]);
        for (name, s) in queries {
            out.push_str(&format!("  {name:w$}  GET {}  {}: {}\n", s["x-binding"]["route"].as_str().unwrap_or("?"), s["title"].as_str().unwrap_or(""), binding_fields(s)));
        }
    }
    if o.contains_key("example") {
        out.push_str("example: a dashboard of all twelve types, with infr schema example\n");
    }
    out.push_str("infr schema NAME prints one panel type's or query kind's schema whole; --json prints all of it\n");
    Text::out(out)
}

// ---- dashboard get ----

/// Args: `project`, `slug`, `version`, and `output`, a path to write the text to. Answers
/// `{ project, slug, version, bytes, text, output }`, `text` the stored text byte for byte.
pub fn get_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug) = (a.str("project")?, a.str("slug")?);
    let version = a.opt_u64("version")?;
    let output = a.opt_str("output")?;
    let asked = version.map(|v| v.to_string());
    let query: Vec<(&str, &str)> = asked.as_deref().map(|v| vec![("version", v)]).unwrap_or_default();
    let answer = c.get(&client::path(&["v1", "projects", project, "dashboards", slug], &query))?.ok()?;
    if !answer.is_json() {
        return Err(answer.json().unwrap_err());
    }
    let text = answer.text()?.to_string();
    let version = answer.version().or(version).ok_or_else(|| Refusal::new(Exit::Refused, format!("the server gave the dashboard {slug} with no version in its ETag")))?;
    // The text is given byte for byte or not at all: one that holds a credential infr holds, in
    // its bytes or in what its JSON decodes to, is refused before any file is opened.
    if client::holds_secret(&text) || serde_json::from_str::<Value>(&text).is_ok_and(|v| crate::out::holds_secret(&v)) {
        let given = output.map(|p| format!("written to {p}")).unwrap_or_else(|| "given".into());
        return Err(Refusal::new(Exit::Refused, format!("the text of version {version} of {slug} in {project} holds a token this infr holds, so it is not {given}: a dashboard is no place for a token. Save a version without it, then read that one")));
    }
    // An export is the dashboard's text, which holds no credential: it takes the umask's mode.
    if let Some(path) = output {
        std::fs::write(path, text.as_bytes()).map_err(|e| Refusal::usage(format!("{path} is not written: {e}")))?;
    }
    Ok(json!({ "project": project, "slug": slug, "version": version, "bytes": text.len(), "text": text, "output": output }))
}

/// The text alone on standard output, and its version on standard error; or, written to a
/// file, where it went.
pub fn get_dashboard_text(v: &Value) -> Text {
    let said = format!("version {} of {} in {}", v["version"], v["slug"].as_str().unwrap_or(""), v["project"].as_str().unwrap_or(""));
    match v["output"].as_str() {
        Some(path) => Text::out(format!("{said}, {} bytes, written to {path}\n", v["bytes"])),
        None => Text { stdout: v["text"].as_str().unwrap_or("").to_string(), stderr: format!("{said}\n") },
    }
}

// ---- dashboard history ----

/// Args: `project`, `slug`, and `limit` (1 to 200, 50 when absent) and `before` (versions
/// before this one) for a page. Answers the server's page, `{ project, dashboard, versions:
/// [ { version, author, note, at_ns, bytes, removed } ], next }`, newest first; `next` is the
/// `before` of the next page, or null.
pub fn history(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug) = (a.str("project")?, a.str("slug")?);
    let (limit, before) = (a.opt_u64("limit")?.map(|n| n.to_string()), a.opt_u64("before")?.map(|n| n.to_string()));
    let mut query = Vec::new();
    if let Some(l) = &limit {
        query.push(("limit", l.as_str()));
    }
    if let Some(b) = &before {
        query.push(("before", b.as_str()));
    }
    c.get_json(&client::path(&["v1", "projects", project, "dashboards", slug, "versions"], &query))
}

/// One line a version: `3  2026-11-27 10:13:10 UTC  owner  the note`, then how to read the
/// older ones.
pub fn history_text(v: &Value) -> Text {
    let versions = v["versions"].as_array().cloned().unwrap_or_default();
    let (project, slug) = (v["project"].as_str().unwrap_or(""), v["dashboard"].as_str().unwrap_or(""));
    if versions.is_empty() {
        return Text::out(format!("no versions of {slug} in {project} on this page\n"));
    }
    let wide = |f: &dyn Fn(&Value) -> String| versions.iter().map(|x| f(x).chars().count()).max().unwrap_or(0);
    let num = |x: &Value| x["version"].to_string();
    let who = |x: &Value| x["author"].as_str().unwrap_or("").to_string();
    let (nw, aw) = (wide(&num), wide(&who));
    let mut out = String::new();
    for x in &versions {
        let removed = if x["removed"] == true { "  (removed)" } else { "" };
        let line = format!("{:>nw$}  {}  {:aw$}  {}{removed}", num(x), utc(x["at_ns"].as_u64().unwrap_or(0)), who(x), x["note"].as_str().unwrap_or(""));
        out.push_str(line.trim_end());
        out.push('\n');
    }
    if let Some(next) = v["next"].as_u64() {
        out.push_str(&format!("older versions: infr dashboard history {project} {slug} --before {next}\n"));
    }
    Text::out(out)
}

// ---- generate --dry ----

/// The generator's answer for a project over a window, or why there is none: a server without
/// the route is refused with [`NO_GENERATOR`], status 4; the project's own 404 is passed on.
pub fn generated_answer(c: &Client, project: &str, w: &ops::Window) -> Result<Value, Refusal> {
    let (from, to, k) = (w.from.to_string(), w.to.to_string(), w.k.to_string());
    let answer = c.get(&client::path(&["v1", "projects", project, "generated"], &[("from", &from), ("to", &to), ("k", &k)]))?;
    let absent = || Refusal::new(Exit::Refused, NO_GENERATOR);
    if answer.status == 404 {
        let r = Refusal::from_answer(&answer);
        return Err(if no_project(&r, project) { r } else { absent() });
    }
    let answer = answer.ok()?;
    // The page's own file, from a server that has the page and not the route.
    if !answer.is_json() {
        return Err(absent());
    }
    answer.json()
}

/// Why the generator would write nothing, from its evidence: what `generate::write::landing`
/// leaves to its caller to say.
pub fn why_not(v: &Value) -> Option<String> {
    if !v["document"].is_null() {
        return None;
    }
    let e = &v["evidence"];
    if e["complete"] == false {
        let said: Vec<&str> = e["said"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).collect();
        return Some(format!("the generator writes nothing from evidence that is not whole: {}", said.join("; ")));
    }
    Some("nothing the project sent in this window makes a panel: every part is idle, or sent nothing the generator reads".into())
}

/// `GET /v1/projects/{p}/generated`. Args: `project`; the times. Answers the server's `{
/// project_version, k, from, to, evidence, document }`, with `why_not`: null when there is a
/// document, else why there is none.
pub fn generated(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let project = a.str("project")?;
    let w = ops::window(c, a, project)?;
    let mut v = generated_answer(c, project, &w)?;
    let why = why_not(&v);
    if let Some(o) = v.as_object_mut() {
        o.insert("why_not".into(), json!(why));
    }
    Ok(v)
}

/// The evidence as a table, one row a thing seen, as `lab/runs/page-replay/generated.txt`
/// prints it.
pub fn evidence_rows(e: &Value) -> Vec<[String; 5]> {
    let mut rows = Vec::new();
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    for p in list(&e["parts"]) {
        let state = p["state"].as_str().map(|s| format!(", {s}")).unwrap_or_default();
        let part = format!("{} ({}{state})", p["id"].as_str().unwrap_or(""), p["is"].as_str().unwrap_or(""));
        let before = rows.len();
        let idle_below = infr_server::generate::evidence::IDLE_BELOW;
        let mark = |n: f64| if n < idle_below { "idle".to_string() } else { String::new() };
        for c in list(&p["counters"]) {
            let n = c["increase"].as_f64().unwrap_or(0.0);
            let health = list(&c["health_routes"]).iter().filter_map(|h| h.as_str().map(str::to_string)).collect::<Vec<_>>().join(" ");
            let seen = format!("{} requests; route {}, {}{}; status {}", number(n), c["route_key"].as_str().unwrap_or(""), count(list(&c["routes"]).len() as u64, "route", "routes"), if health.is_empty() { String::new() } else { format!(", health {health}") }, c["status_key"].as_str().unwrap_or(""));
            rows.push([part.clone(), "counter".into(), c["name"].as_str().unwrap_or("").into(), seen, mark(n)]);
        }
        for h in list(&p["histograms"]) {
            let n = h["count"].as_f64().unwrap_or(0.0);
            let p95 = h["p95"].as_f64().map(|x| format!("; p95 {} {}", number(x), h["unit"].as_str().unwrap_or(""))).unwrap_or_default();
            let keys = [("route", &h["route_key"]), ("status", &h["status_key"])].iter().filter_map(|(w, k)| k.as_str().map(|k| format!("; {w} {k}"))).collect::<String>();
            rows.push([part.clone(), "histogram".into(), h["name"].as_str().unwrap_or("").into(), format!("{} observations in {}{p95}{keys}", number(n), h["unit"].as_str().unwrap_or("")), mark(n)]);
        }
        if let Some(l) = p["logs"].as_object() {
            let n = l["lines"].as_u64().unwrap_or(0);
            let route = l["route_field"].as_str().map(|r| format!("; route {r}")).unwrap_or_default();
            let duration = l["duration_field"].as_object().map(|d| format!("; duration {} in {}", d["field"].as_str().unwrap_or(""), d["unit"].as_str().unwrap_or(""))).unwrap_or_default();
            let event = l["event_name"].as_str().map(|e| format!("; event {e}")).unwrap_or_default();
            rows.push([part.clone(), "lines".into(), "-".into(), format!("{n}{route}{duration}{event}"), mark(n as f64)]);
        }
        if let Some(s) = p["spans"].as_object() {
            let n = s["traces"].as_u64().unwrap_or(0);
            rows.push([part.clone(), "traces".into(), "-".into(), format!("{n}"), mark(n as f64)]);
        }
        if let Some(cl) = p["clients"].as_object() {
            let n = cl["distinct"].as_u64().unwrap_or(0);
            let places = cl["geo_field"].as_str().map(|g| format!("; places {g}")).unwrap_or_default();
            rows.push([part.clone(), "clients".into(), cl["field"].as_str().unwrap_or("").into(), format!("{n} distinct{places}"), if n == 0 { "idle".into() } else { String::new() }]);
        }
        for g in list(&p["gpu"]) {
            let max = g["max"].as_f64().unwrap_or(0.0);
            rows.push([part.clone(), "gpu".into(), g["name"].as_str().unwrap_or("").into(), format!("largest {}", number(max)), if max <= 0.0 { "idle".into() } else { String::new() }]);
        }
        if rows.len() == before {
            rows.push([part, "nothing".into(), "-".into(), "-".into(), "idle".into()]);
        }
    }
    rows
}

/// Rows in columns, each padded to its widest.
pub fn columns(rows: &[Vec<String>]) -> String {
    let n = rows.iter().map(Vec::len).max().unwrap_or(0);
    let wide: Vec<usize> = (0..n).map(|i| rows.iter().filter_map(|r| r.get(i)).map(|c| c.chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for r in rows {
        let line: Vec<String> = r.iter().enumerate().map(|(i, c)| format!("{c:w$}", w = wide[i])).collect();
        out.push_str(line.join("  ").trim_end());
        out.push('\n');
    }
    out
}

/// The panels a document holds, as `living-drawing, stat ×3, health`.
pub fn panel_types(doc: &Value) -> String {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for p in doc["panels"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let t = p["type"].as_str().unwrap_or("?").to_string();
        match seen.iter_mut().find(|(s, _)| *s == t) {
            Some((_, n)) => *n += 1,
            None => seen.push((t, 1)),
        }
    }
    seen.iter().map(|(t, n)| if *n == 1 { t.clone() } else { format!("{t} ×{n}") }).collect::<Vec<_>>().join(", ")
}

/// The evidence as a table, then what the generator would write, panel by panel, or why not.
pub fn generated_text(v: &Value) -> Text {
    let e = &v["evidence"];
    let whole = if e["complete"] == true { "complete".to_string() } else { "NOT WHOLE".to_string() };
    let mut out = format!("{} at project version {}, K {}, from {} to {}: {whole}\n", e["project"].as_str().unwrap_or(""), v["project_version"], v["k"], utc(v["from"].as_u64().unwrap_or(0)), utc(v["to"].as_u64().unwrap_or(0)));
    for s in e["said"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str) {
        out.push_str(&format!("  {s}\n"));
    }
    out.push('\n');
    let mut rows = vec![["PART", "WHAT", "NAME", "SEEN", "IDLE"].map(String::from).to_vec()];
    rows.extend(evidence_rows(e).into_iter().map(|r| r.to_vec()));
    out.push_str(&columns(&rows));
    for edge in e["edges"].as_array().map(Vec::as_slice).unwrap_or_default() {
        out.push_str(&format!("connections {} -> {}: {}\n", edge["from_part"].as_str().unwrap_or(""), edge["to_part"].as_str().unwrap_or(""), edge["connections"]));
    }
    out.push('\n');
    match v["why_not"].as_str() {
        Some(why) => out.push_str(&format!("the generator would write nothing: {why}\n")),
        None => {
            let doc = &v["document"];
            let panels = doc["panels"].as_array().cloned().unwrap_or_default();
            out.push_str(&format!("the generator would write \"{}\", {}: {}\n", doc["title"].as_str().unwrap_or(""), count(panels.len() as u64, "panel", "panels"), panel_types(doc)));
            let rows: Vec<Vec<String>> = panels.iter().map(|p| vec![format!("  {}", p["type"].as_str().unwrap_or("")), p["title"].as_str().unwrap_or("").to_string(), count(p["queries"].as_array().map_or(0, Vec::len) as u64, "query", "queries")]).collect();
            out.push_str(&columns(&rows));
            out.push_str("nothing is written: infr generate PROJECT writes it; --json gives the document whole\n");
        }
    }
    Text::out(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_in_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(1_795_797_190_000_000_000), "2026-11-27 16:33:10 UTC");
        assert_eq!(utc(951_782_400_000_000_000), "2000-02-29 00:00:00 UTC");
    }

    #[test]
    fn numbers_as_read() {
        assert_eq!(number(28798.0), "28798");
        assert_eq!(number(1.4430501316106115), "1.443");
        assert_eq!(number(0.021), "0.021");
        assert_eq!(number(1234.6), "1235");
    }

    #[test]
    fn every_type_is_built_in() {
        assert_eq!(example()["panels"].as_array().unwrap().len(), 12);
    }
}

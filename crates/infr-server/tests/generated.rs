//! The generator's documents: each case's evidence and project give its landing
//! byte for byte, and every landing passes the server's own check against its project.
//!
//! The cases live in `tests/generated/`: `CASE.evidence.json` and `CASE.project.json` are the
//! input, and `CASE.dashboard.json` is the expected output. `INFR_BLESS=1` regenerates it.
//! The UI renders the same dashboards in `ui/tests/landings.spec.ts`.
//!
//! "Measure" here is a panel's type, and each query's kind, its metric or field, and its `fn` or
//! aggregates: what a panel shows, whatever its words and its place.
//!
//! `orchard-hour.evidence.json` represents an hour of orchard telemetry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use infr_server::generate::evidence::{DurationHistogram, DurationUnit, EdgeSeen, Evidence, PartSeen};
use infr_server::generate::write::{landing, landing_and_words};
use infr_server::projects::Project;
use infr_server::schema::Schemas;
use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/generated")
}

fn read(name: &str) -> String {
    let path = dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn evidence(case: &str) -> Evidence {
    serde_json::from_str(&read(&format!("{case}.evidence.json"))).unwrap_or_else(|e| panic!("{case}.evidence.json: {e}"))
}

fn project(case: &str) -> Project {
    Schemas::embedded().check_project(&read(&format!("{case}.project.json"))).unwrap_or_else(|p| panic!("{case}.project.json: {p:?}"))
}

fn example(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// The text a landing is kept as: pretty, with a final newline, as the starter's is.
fn text(doc: &Value) -> String {
    serde_json::to_string_pretty(doc).unwrap() + "\n"
}

/// The cases that make a document, and the case whose document each is given as `kept`.
const MADE: [(&str, Option<&str>); 10] = [
    ("orchard-hour", None),
    ("standin", None),
    ("mixed", None),
    ("counter-only", None),
    ("histogram-only", None),
    ("logs-only", None),
    ("quiet-shared", None),
    ("gpu", None),
    ("union", Some("counter-only")),
    ("sources-left", Some("orchard-hour")),
];

fn made(case: &str) -> Value {
    let kept = MADE.iter().find(|(c, _)| *c == case).and_then(|(_, k)| *k).map(golden);
    landing(&evidence(case), &project(case), kept.as_ref()).unwrap_or_else(|| panic!("{case} makes no document"))
}

fn blessing() -> bool {
    std::env::var("INFR_BLESS").is_ok_and(|v| v == "1")
}

/// A case's kept document. While blessing, as it is made now: the files are being written.
fn golden(case: &str) -> Value {
    if blessing() {
        return made(case);
    }
    serde_json::from_str(&read(&format!("{case}.dashboard.json"))).unwrap_or_else(|e| panic!("{case}.dashboard.json: {e}"))
}

fn panel<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["panels"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("no panel {id} in {}", ids(doc).join(", ")))
}

fn ids(doc: &Value) -> Vec<String> {
    doc["panels"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

fn id_set(doc: &Value) -> BTreeSet<String> {
    ids(doc).into_iter().collect()
}

/// What a query measures: its kind, its metric or the fields it reads, and its fn or aggregates.
fn measure_of_query(q: &Value) -> String {
    let list = |key: &str| q[key].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")).unwrap_or_default();
    match q["kind"].as_str().unwrap() {
        "app-series" => format!("app-series {} {}{}{}", q["name"].as_str().unwrap(), q["fn"].as_str().unwrap_or("rate"), q["q"].as_f64().map(|v| format!(" {v}")).unwrap_or_default(), if list("by").is_empty() { String::new() } else { format!(" by {}", list("by")) }),
        "log-stats" => format!("log-stats {}{}", if list("agg").is_empty() { "count".into() } else { list("agg") }, if list("by").is_empty() { String::new() } else { format!(" by {}", list("by")) }),
        "traces" => format!("traces {}", q["order"].as_str().unwrap_or("newest")),
        other => other.to_string(),
    }
}

/// A panel's measure: its type and its queries' measures, each once, in order.
fn measure(p: &Value) -> (String, BTreeSet<String>) {
    let queries = p["queries"].as_array().map(Vec::as_slice).unwrap_or_default();
    (p["type"].as_str().unwrap().to_string(), queries.iter().map(measure_of_query).collect())
}

/// Every value under `key`, anywhere in the document, with the object it is in.
fn objects_with<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a serde_json::Map<String, Value>>) {
    match v {
        Value::Object(m) => {
            if m.contains_key(key) {
                out.push(m);
            }
            m.values().for_each(|v| objects_with(v, key, out));
        }
        Value::Array(a) => a.iter().for_each(|v| objects_with(v, key, out)),
        _ => {}
    }
}

#[test]
fn each_case_gives_its_document_byte_for_byte() {
    let bless = blessing();
    let mut differ = Vec::new();
    for (case, _) in MADE {
        let got = text(&made(case));
        let path = dir().join(format!("{case}.dashboard.json"));
        if bless {
            std::fs::write(&path, &got).unwrap();
        } else if std::fs::read_to_string(&path).ok().as_deref() != Some(got.as_str()) {
            differ.push(case);
        }
    }
    assert!(differ.is_empty(), "these cases no longer give their document: {differ:?}. INFR_BLESS=1 writes them again");
}

#[test]
fn every_document_passes_the_servers_check_against_its_project() {
    for (case, _) in MADE {
        let doc = made(case);
        if let Err(problems) = Schemas::embedded().check_dashboard(&text(&doc), Some(&project(case))) {
            panic!("{case}: {problems:#?}");
        }
    }
}

#[test]
fn the_same_evidence_gives_the_same_bytes() {
    for (case, _) in MADE {
        let once = text(&made(case));
        // Read again from the evidence's own text, as a reader's answer would be.
        let again: Evidence = serde_json::from_str(&serde_json::to_string(&evidence(case)).unwrap()).unwrap();
        let kept = MADE.iter().find(|(c, _)| *c == case).and_then(|(_, k)| *k).map(golden);
        assert_eq!(text(&landing(&again, &project(case), kept.as_ref()).unwrap()), once, "{case}");
    }
}

#[test]
fn nothing_and_incomplete_evidence_make_no_document() {
    assert_eq!(landing(&evidence("nothing"), &project("nothing"), None), None);
    assert_eq!(landing(&evidence("incomplete"), &project("incomplete"), None), None);
    // Incomplete evidence writes nothing, even over the generator's own document.
    let mut e = evidence("counter-only");
    e.complete = false;
    e.said = vec!["the series of api were cut".into()];
    assert_eq!(landing(&e, &project("counter-only"), Some(&golden("counter-only"))), None);
    // The same evidence, complete, makes one: incompleteness alone stopped it.
    let mut e = evidence("incomplete");
    e.complete = true;
    assert!(landing(&e, &project("incomplete"), None).is_some());
}

#[test]
fn the_kept_hour_gives_orchards_twelve_landing_panels_by_measure_and_slowest_requests() {
    let doc = made("orchard-hour");
    let hand = example("orchard.dashboard.json");
    let mut wanted = id_set(&hand);
    wanted.extend(["slowest-requests", "log-rates"].map(String::from));
    // Drawer panels show the request each row opens and the lines for each part.
    wanted.extend(["request", "backend-lines", "frontend-lines", "importer-lines"].map(String::from));
    assert_eq!(id_set(&doc), wanted);
    // The drawing and the tiles are compared by type: their parts' figures are the evidence's, and
    // the hand-made drawing adds what no evidence says (people's figure, its edges' rates).
    for p in hand["panels"].as_array().unwrap() {
        let id = p["id"].as_str().unwrap();
        let (ty, queries) = measure(p);
        let (got_ty, got_queries) = measure(panel(&doc, id));
        assert_eq!(got_ty, ty, "{id}");
        if !["flow", "parts"].contains(&id) {
            assert_eq!(got_queries, queries, "{id}");
        }
    }
    assert_eq!(measure(panel(&doc, "slowest-requests")), ("table".into(), BTreeSet::from(["traces duration".to_string()])));
    let table = panel(&doc, "slowest-requests");
    assert_eq!((table["queries"][0]["limit"].as_u64(), table["queries"][0]["part"].as_str(), &table["options"]["opens"]), (Some(20), Some("backend"), &serde_json::json!(["request"])), "{table}");
    // The drawing has every part, people with no figure: nothing was seen of it.
    let flow = panel(&doc, "flow");
    let parts: Vec<&str> = flow["options"]["parts"].as_array().unwrap().iter().map(|p| p["part"].as_str().unwrap()).collect();
    assert_eq!(parts, ["people", "backend", "frontend", "importer"], "the outside first");
    // Instruments go to the busiest HTTP part only.
    for id in ["requests", "latency", "failed", "answered", "failures", "slowest", "route-latency", "routes", "places"] {
        for q in panel(&doc, id)["queries"].as_array().unwrap() {
            assert_eq!(q["part"], "backend", "{id}: {q}");
        }
    }
    // The route variable, any, used by the instruments in a condition, as the hand-made one is.
    assert_eq!(doc["variables"][0]["name"], "route");
    assert_eq!(doc["variables"][0]["any"], true);
    assert_eq!(doc["variables"][0]["query"]["metric"], "orchard_http_server_requests_total");
    for id in ["requests", "latency", "failed", "answered", "failures"] {
        let p = panel(&doc, id);
        assert!(p["queries"].as_array().unwrap().iter().all(|q| q["where"].as_array().unwrap().contains(&Value::from("label.route=$route"))), "{id}");
    }
    // The health routes are left out of every request and duration the instruments count.
    for id in ["requests", "latency", "failed", "answered", "failures", "route-latency", "slowest", "routes"] {
        for q in panel(&doc, id)["queries"].as_array().unwrap() {
            let wh = q["where"].as_array().unwrap();
            assert!(wh.contains(&Value::from("label.route!~/healthz|/readyz")) || wh.contains(&Value::from("attr.route!~/healthz|/readyz")), "{id}: {q}");
        }
    }
}

/// Every log-stats query of a document, with the panel it is in.
fn log_queries(doc: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for p in doc["panels"].as_array().unwrap() {
        for q in p["queries"].as_array().map(Vec::as_slice).unwrap_or_default() {
            if q["kind"] == "log-stats" {
                out.push((format!("{}/{}", p["id"].as_str().unwrap(), q["id"].as_str().unwrap()), q.clone()));
            }
        }
    }
    out
}

fn wheres(q: &Value) -> Vec<&str> {
    q["where"].as_array().map(|w| w.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// The drawing's edges, as `(from, to, the query its rate reads)`.
fn edges_of(doc: &Value) -> Vec<(String, String, Option<Value>)> {
    let flow = panel(doc, "flow");
    let query = |id: &str| flow["queries"].as_array().unwrap().iter().find(|q| q["id"] == id).unwrap_or_else(|| panic!("no query {id}")).clone();
    flow["options"]["edges"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|e| (e["from_part"].as_str().unwrap().to_string(), e["to_part"].as_str().unwrap().to_string(), e["rate"]["value"]["query"].as_str().map(query))).collect()
}

#[test]
fn the_outside_reaches_only_a_part_whose_request_lines_name_a_client_address() {
    let doc = made("orchard-hour");
    let flow = panel(&doc, "flow");
    let parts = flow["options"]["parts"].as_array().unwrap();
    let people = parts.iter().find(|p| p["part"] == "people").unwrap();
    // People: the count of distinct client addresses, the query the people stat asks.
    let figure = &people["figures"][0];
    let query = |id: &str| flow["queries"].as_array().unwrap().iter().find(|q| q["id"] == id).unwrap_or_else(|| panic!("no query {id}")).clone();
    assert_eq!(query(figure["value"]["query"].as_str().unwrap())["agg"], serde_json::json!(["count_distinct:attr.client_ip"]), "{people}");
    assert_eq!((figure["tone"].as_str(), figure["label"].as_str()), (Some("traffic"), Some("client addresses in the range")));
    // Placed first: left of every other part.
    assert_eq!(people["x"], 0);
    assert!(parts.iter().filter(|p| p["part"] != "people").all(|p| p["x"].as_u64().unwrap() > 0), "{parts:?}");
    // Orchard's three parts each write client_ip on their request lines: an edge to each, at the
    // rate of those lines alone, and said to be that. None reads a part's whole rate.
    let edges = edges_of(&doc);
    assert_eq!(edges.iter().map(|(f, t, _)| (f.as_str(), t.as_str())).collect::<Vec<_>>(), [("people", "backend"), ("people", "frontend"), ("people", "importer")]);
    for (e, (_, to, q)) in flow["options"]["edges"].as_array().unwrap().iter().zip(&edges) {
        let q = q.as_ref().expect("a rate");
        assert_eq!((q["kind"].as_str(), q["part"].as_str(), q["agg"].clone()), (Some("log-stats"), Some(to.as_str()), serde_json::json!(["count"])), "{e}");
        assert_eq!(wheres(q), ["attr.route?", "attr.client_ip?"], "the request lines that name a client address: {q}");
        let rate = &e["rate"];
        assert_eq!((rate["unit"].as_str(), rate["tone"].as_str(), rate["per_second"].as_bool(), rate["value"]["field"].as_str()), (Some("req/s"), Some("traffic"), Some(true), Some("count")), "{e}");
        assert_eq!(rate["label"], "requests naming a client address, a second");
    }
    // A part's own request rate stays on the part.
    let backend = parts.iter().find(|p| p["part"] == "backend").unwrap();
    assert_eq!(backend["figures"][0]["value"]["query"], "backend-rate");

    // A backend known by a counter, whose lines name no client, behind a
    // frontend whose request lines do. One edge, to the frontend, at its rate of such lines.
    let mut e = evidence("orchard-hour");
    for p in &mut e.parts {
        match p.id.as_str() {
            "backend" => {
                p.logs = None;
                p.clients = None;
                p.spans = None;
            }
            "importer" => p.clients = None,
            _ => {}
        }
    }
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    let edges = edges_of(&doc);
    assert_eq!(edges.len(), 1, "{edges:?}");
    let (from, to, q) = &edges[0];
    assert_eq!((from.as_str(), to.as_str()), ("people", "frontend"));
    assert_eq!((q.as_ref().unwrap()["id"].as_str(), wheres(q.as_ref().unwrap())), (Some("frontend-addressed"), vec!["attr.route?", "attr.client_ip?"]));
    let flow = panel(&doc, "flow");
    let backend = flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "backend").unwrap();
    assert_eq!(backend["figures"][0]["value"]["query"], "backend-rate", "the backend's rate is on the backend, and on no edge");
    assert!(Schemas::embedded().check_dashboard(&text(&doc), Some(&project("orchard-hour"))).is_ok());
    // A part whose lines name client addresses but no route has no request lines: no edge.
    let mut e = evidence("orchard-hour");
    e.parts.iter_mut().filter(|p| p.id != "frontend").for_each(|p| p.clients = None);
    e.parts.iter_mut().for_each(|p| p.logs.iter_mut().for_each(|l| l.route_field = None));
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    assert!(edges_of(&doc).is_empty(), "{:?}", edges_of(&doc));
    // A project whose one part with no counterpart sees no client address anywhere: no figure, no edge.
    let doc = made("counter-only");
    let flow = panel(&doc, "flow");
    assert!(flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "db").unwrap().get("figures").is_none());
    assert!(flow["options"].get("edges").is_none(), "{flow}");
    // A kept edge with no rate is given the rate now known: an addition, nothing taken away.
    let mut kept = made("orchard-hour");
    let flow_at = kept["panels"].as_array().unwrap().iter().position(|p| p["id"] == "flow").unwrap();
    for e in kept["panels"][flow_at]["options"]["edges"].as_array_mut().unwrap() {
        e.as_object_mut().unwrap().remove("rate");
    }
    // Their queries had left with them, and come again: the same drawing, its queries in another order.
    let again = landing(&evidence("orchard-hour"), &project("orchard-hour"), Some(&kept)).unwrap();
    let whole = made("orchard-hour");
    assert_eq!(panel(&again, "flow")["options"], panel(&whole, "flow")["options"]);
    let queries = |d: &Value| panel(d, "flow")["queries"].as_array().unwrap().iter().map(Value::to_string).collect::<BTreeSet<_>>();
    assert_eq!(queries(&again), queries(&whole));
    // The outside has no health: no tile.
    assert!(panel(&made("orchard-hour"), "parts")["options"]["tiles"].as_array().unwrap().iter().all(|t| t["part"] != "people"));
    // No client seen, or no part serving: the outside is drawn as it was, with no figure and no edge.
    let mut e = evidence("orchard-hour");
    e.parts.iter_mut().for_each(|p| p.clients = None);
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    let flow = panel(&doc, "flow");
    assert!(flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "people").unwrap().get("figures").is_none());
    assert!(flow["options"].get("edges").is_none());
    let mut e = evidence("orchard-hour");
    for p in &mut e.parts {
        p.counters.clear();
        p.histograms.clear();
        p.logs.iter_mut().for_each(|l| l.route_field = None);
    }
    // Clients seen and no part serving: their count, and no edge.
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    let flow = panel(&doc, "flow");
    assert!(flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "people").unwrap().get("figures").is_some());
    assert!(flow["options"].get("edges").is_none());
    // A project of several parts with no counterpart has no one outside: the stand-in's stages
    // are drawn as they are, with no figure and no edge of clients.
    let doc = made("standin");
    let flow = panel(&doc, "flow");
    assert!(flow["options"]["parts"].as_array().unwrap().iter().filter(|p| ["landing", "curated", "output"].contains(&p["part"].as_str().unwrap())).all(|p| p.get("figures").is_none()));
    assert_eq!(flow["options"]["edges"].as_array().unwrap().len(), 1);
}

#[test]
fn a_quantile_of_lines_reads_only_the_lines_whose_field_is_a_number() {
    for (case, _) in MADE {
        for (at, q) in log_queries(&made(case)) {
            for agg in q["agg"].as_array().unwrap().iter().filter_map(Value::as_str) {
                let Some(field) = agg.strip_prefix("quantile:").and_then(|r| r.rsplit_once(':')).map(|(f, _)| f).or_else(|| agg.strip_prefix("avg:")) else { continue };
                assert!(wheres(&q).contains(&format!("{field}>=0").as_str()), "{case} {at}: {q}");
            }
        }
    }
}

#[test]
fn routes_are_ranked_from_the_lines_that_have_a_route() {
    let mut seen = 0;
    for (case, _) in MADE {
        for (at, q) in log_queries(&made(case)) {
            for by in q["by"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).filter(|b| b.contains("route")) {
                assert!(wheres(&q).contains(&format!("{by}?").as_str()), "{case} {at}: {q}");
                seen += 1;
            }
        }
    }
    assert!(seen >= 6, "{seen}");
}

#[test]
fn a_request_count_is_of_every_request_line_and_a_quantile_of_the_timed_ones() {
    // A count asks nothing of a line but its route: finding a duration field, or the event that
    // holds it, never changes which requests are counted. A quantile is a query of its own.
    let mut counts = 0;
    for (case, _) in MADE {
        for (at, q) in log_queries(&made(case)) {
            let aggs: Vec<&str> = q["agg"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            if aggs.contains(&"count") {
                assert!(aggs.iter().all(|a| !a.starts_with("quantile:")), "{case} {at}: a count and a quantile in one query: {q}");
                assert!(wheres(&q).iter().all(|w| !w.ends_with(">=0")) && q.get("or").is_none(), "{case} {at}: {q}");
                counts += 1;
            }
        }
    }
    assert!(counts >= 8, "{counts}");
    // The frontend's requests: every line that names a route; its p95: those of them timed.
    let doc = made("orchard-hour");
    let flow = panel(&doc, "flow");
    let query = |id: &str| flow["queries"].as_array().unwrap().iter().find(|q| q["id"] == id).unwrap().clone();
    assert_eq!(wheres(&query("frontend-requests")), ["attr.route?"]);
    assert_eq!(wheres(&query("frontend-durations")), ["attr.route?", "attr.request_time>=0"]);
    // With an event name, the quantile alone is of that event.
    let mut e = evidence("orchard-hour");
    e.parts[1].logs.as_mut().unwrap().event_name = Some("access".into());
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    let flow = panel(&doc, "flow");
    let query = |id: &str| flow["queries"].as_array().unwrap().iter().find(|q| q["id"] == id).unwrap().clone();
    assert_eq!((query("frontend-requests").get("or"), query("frontend-durations")["or"].clone()), (None, serde_json::json!(["event_name=access", "attr.event_name=access"])));
}

/// Every figure of a drawing or tiles, with the query it reads.
fn figures_with_queries(doc: &Value) -> Vec<(Value, Value)> {
    let mut out = Vec::new();
    for p in doc["panels"].as_array().unwrap().iter().filter(|p| ["living-drawing", "health"].contains(&p["type"].as_str().unwrap())) {
        let queries = p["queries"].as_array().unwrap();
        let entries = p["options"]["parts"].as_array().or(p["options"]["tiles"].as_array()).unwrap();
        for f in entries.iter().flat_map(|e| e["figures"].as_array().map(Vec::as_slice).unwrap_or_default()) {
            if let Some(id) = f["value"]["query"].as_str() {
                let q = queries.iter().find(|q| q["id"] == id).unwrap_or_else(|| panic!("{}: no query {id}", p["id"]));
                out.push((f.clone(), q.clone()));
            }
        }
    }
    out
}

#[test]
fn a_query_id_names_one_measure_for_good() {
    // The api's histogram was in seconds; the next run's busiest is another, in milliseconds.
    let kept = golden("union");
    let mut e = evidence("union");
    e.parts[0].histograms[0] = DurationHistogram { name: "http_server_request_duration_milliseconds".into(), unit: DurationUnit::Ms, route_key: None, status_key: None, count: 5400.0, p95: Some(310.0) };
    let doc = landing(&e, &project("union"), Some(&kept)).unwrap();
    // Each p95 figure reads its own instrument, in its own unit: the old query stays with its
    // figure, and the new one has a fresh id.
    let p95s: Vec<(String, String, String)> = figures_with_queries(&doc)
        .into_iter()
        .filter(|(_, q)| q["fn"] == "quantile")
        .map(|(f, q)| (q["id"].as_str().unwrap().to_string(), q["name"].as_str().unwrap().to_string(), f["unit"].as_str().unwrap().to_string()))
        .collect();
    assert!(!p95s.is_empty());
    for (id, name, unit) in &p95s {
        assert_eq!(unit, if name.ends_with("_seconds") { "s" } else { "ms" }, "{id} reads {name}: {p95s:?}");
    }
    let drawn: BTreeSet<(&str, &str)> = p95s.iter().map(|(id, _, unit)| (id.as_str(), unit.as_str())).collect();
    assert!(drawn.contains(&("api-p95", "s")) && drawn.contains(&("api-p95-2", "ms")), "{drawn:?}");
    assert!(Schemas::embedded().check_dashboard(&text(&doc), Some(&project("union"))).is_ok());
    // Kept's latency panel is kept as it was, with the instrument it read.
    assert_eq!(panel(&doc, "latency")["queries"], panel(&kept, "latency")["queries"]);
    // Read again, the same evidence adds nothing: the fresh id is found again.
    assert_eq!(text(&landing(&e, &project("union"), Some(&doc)).unwrap()), text(&doc));
    // A health route seen since is a condition, not a new measure: the kept query stays, and no
    // figure is added twice.
    let mut e = evidence("union");
    e.parts[0].counters[0].health_routes.push("/cart".into());
    let doc = landing(&e, &project("union"), Some(&kept)).unwrap();
    let rates = figures_with_queries(&doc).into_iter().filter(|(f, _)| f["label"] == "requests a second").count();
    assert_eq!(rates, 1, "the api's rate, once: {}", text(&doc));
    assert_eq!(panel(&doc, "flow")["queries"], panel(&kept, "flow")["queries"], "the kept queries, as they were");
}

/// A project of six source parts, `a` to `f`, and evidence of it in which the parts named are
/// busy: each with a counter and a histogram, three queries in the drawing.
fn six(busy: &[&str]) -> (Project, Evidence) {
    let ids = ["a", "b", "c", "d", "e", "f"];
    let parts: Vec<Value> = ids.iter().map(|id| serde_json::json!({ "id": id, "source": { "service.name": format!("svc-{id}") } })).collect();
    let project = Schemas::embedded().check_project(&serde_json::json!({ "schema": "infrensic.project/1", "name": "six", "title": "Six", "parts": parts, "landing": "overview" }).to_string()).unwrap();
    let mut e = evidence("union");
    let template = e.parts[0].clone();
    e.project = "six".into();
    e.parts = ids
        .iter()
        .map(|id| {
            let mut p = template.clone();
            p.id = id.to_string();
            p.logs = None;
            if !busy.contains(id) {
                p.counters.clear();
                p.histograms.clear();
            }
            p
        })
        .collect();
    (project, e)
}

#[test]
fn two_runs_that_each_fit_make_a_landing_that_fits() {
    // Nine queries of a, b and c, then nine of d, e and f: the union holds sixteen.
    let (project, first) = six(&["a", "b", "c"]);
    let kept = landing(&first, &project, None).unwrap();
    assert_eq!(panel(&kept, "flow")["queries"].as_array().unwrap().len(), 9);
    let (_, second) = six(&["d", "e", "f"]);
    assert_eq!(panel(&landing(&second, &project, None).unwrap(), "flow")["queries"].as_array().unwrap().len(), 9);
    let (doc, said) = landing_and_words(&second, &project, Some(&kept));
    let doc = doc.unwrap();
    if let Err(problems) = Schemas::embedded().check_dashboard(&text(&doc), Some(&project)) {
        panic!("{problems:#?}");
    }
    for id in ["flow", "parts"] {
        assert_eq!(panel(&doc, id)["queries"].as_array().unwrap().len(), 16, "{id}");
    }
    // f's rate fits; its p95 and its share failed do not, and are said. Every figure kept reads a
    // query its panel has.
    let f: Vec<&str> = panel(&doc, "flow")["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "f").unwrap()["figures"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(f, ["requests a second"]);
    assert_eq!(
        said,
        [
            "the drawing reads at most 16 queries: p95 of part f is left out",
            "the drawing reads at most 16 queries: failed with 5xx of part f is left out",
            "the panel of tiles reads at most 16 queries: p95 of part f is left out",
            "the panel of tiles reads at most 16 queries: failed with 5xx of part f is left out",
        ]
    );
    figures_with_queries(&doc);
    // One run of all six says the same of its own drawing.
    let (_, all) = six(&["a", "b", "c", "d", "e", "f"]);
    let (doc, said) = landing_and_words(&all, &project, None);
    assert!(Schemas::embedded().check_dashboard(&text(&doc.unwrap()), Some(&project)).is_ok());
    assert_eq!(said, ["the drawing reads at most 16 queries: p95 of part f is left out", "the drawing reads at most 16 queries: failed with 5xx of part f is left out"]);
}

/// A part whose id leaves no room for `-lines` is given a made one, and a made id is unique among
/// the ids made: here the first part's, `p0`, is another part's own id, and so are `p0-2`'s. Both
/// sent lines, so the drawing reads each one's queries and the drawer holds each one's lines.
#[test]
fn a_made_id_is_unique_among_the_ids_made() {
    let long = "a".repeat(60);
    let ids = [long.as_str(), "p0", "p0-2"];
    let parts: Vec<Value> = ids.iter().map(|id| serde_json::json!({ "id": id, "source": { "service.name": format!("svc-{}", id.len()) } })).collect();
    let project = Schemas::embedded().check_project(&serde_json::json!({ "schema": "infrensic.project/1", "name": "ids", "title": "Ids", "parts": parts, "landing": "overview" }).to_string()).unwrap();
    let mut e = evidence("orchard-hour");
    let backend = e.parts.iter().find(|p| p.id == "backend").unwrap().clone();
    e.project = "ids".into();
    e.edges.clear();
    e.parts = ids.iter().map(|id| PartSeen { id: id.to_string(), ..backend.clone() }).collect();
    let doc = landing(&e, &project, None).unwrap();
    if let Err(problems) = Schemas::embedded().check_dashboard(&text(&doc), Some(&project)) {
        panic!("{problems:#?}\n{}", text(&doc));
    }
    assert_eq!(drawer_ids(&doc), ["p0-2-lines", "p0-3-lines", "p0-lines", "request"].map(String::from).into());
    let flow = panel(&doc, "flow");
    let opens: Vec<&str> = flow["options"]["parts"].as_array().unwrap().iter().map(|p| p["opens"][0].as_str().unwrap()).collect();
    assert_eq!(opens, ["p0-3-lines", "p0-lines", "p0-2-lines"], "each part opens its own lines");
    // The drawing's queries, made by the same ids: one each.
    let queries: Vec<&str> = flow["queries"].as_array().unwrap().iter().map(|q| q["id"].as_str().unwrap()).collect();
    assert_eq!(queries.iter().collect::<BTreeSet<_>>().len(), queries.len(), "{queries:?}");
    assert!(queries.contains(&"p0-3-rate") && queries.contains(&"p0-rate"), "{queries:?}");
}

#[test]
fn regenerating_keeps_each_parts_lines_under_its_own_id() {
    let ids = ["a".repeat(60), "b".repeat(60), "p0".into()];
    let mut project = project("orchard-hour");
    let mut e = evidence("orchard-hour");
    let template = e.parts.iter().find(|p| p.id == "backend").unwrap().clone();
    project.parts = ids.iter().map(|id| infr_server::projects::Part { id: id.clone(), ..project.parts[0].clone() }).collect();
    e.parts = ids.iter().map(|id| PartSeen { id: id.clone(), ..template.clone() }).collect();
    e.edges.clear();
    let kept = landing(&e, &project, None).unwrap();
    let links = |doc: &Value| -> std::collections::BTreeMap<String, Vec<String>> {
        panel(doc, "flow")["options"]["parts"].as_array().unwrap().iter().map(|p| {
            let part = p["part"].as_str().unwrap();
            let logs: Vec<String> = p["opens"].as_array().into_iter().flatten().filter_map(|id| {
                let drawer = panel(doc, id.as_str().unwrap());
                if drawer["type"] != "logs" { return None }
                assert_eq!(drawer["queries"][0]["part"], part, "{part} opens {id}");
                Some(id.as_str().unwrap().to_string())
            }).collect();
            assert_eq!(logs.len(), 1, "one lines drawer for {part}");
            (part.to_string(), logs)
        }).collect()
    };
    let before = links(&kept);
    e.parts.swap(0, 1);
    project.parts.swap(0, 1);
    let next = landing(&e, &project, Some(&kept)).unwrap();
    assert_eq!(links(&next), before);
    assert_eq!(landing(&e, &project, Some(&next)), Some(next));
}

#[test]
fn the_final_landing_budgets_drawers_and_their_openers_together() {
    let mut project = project("orchard-hour");
    let mut e = evidence("orchard-hour");
    let template = e.parts.iter().find(|p| p.id == "backend").unwrap().clone();
    let logs = template.logs.unwrap();
    project.parts = (0..100).map(|i| infr_server::projects::Part { id: format!("part-{i}"), ..project.parts[0].clone() }).collect();
    e.edges.clear();
    e.parts = project.parts.iter().map(|part| PartSeen { id: part.id.clone(), logs: None, counters: vec![], histograms: vec![], clients: None, spans: None, gpu: vec![], ..e.parts[0].clone() }).collect();
    let mut kept = None;
    for half in [0..50, 50..100] {
        for (i, p) in e.parts.iter_mut().enumerate() { p.logs = half.contains(&i).then(|| logs.clone()); }
        let (next, said) = landing_and_words(&e, &project, kept.as_ref());
        let doc = next.as_ref().unwrap();
        assert!(Schemas::embedded().check_dashboard(&text(doc), Some(&project)).is_ok(), "the merged landing has {} panels", doc["panels"].as_array().unwrap().len());
        if let Some(old) = kept.as_ref() {
            assert!(drawer_ids(doc).is_superset(&drawer_ids(old)));
            assert!(said.iter().any(|s| s.contains("100 panels")), "{said:?}");
            assert_eq!(doc["panels"].as_array().unwrap().len(), 100);
            assert_eq!(landing(&e, &project, next.as_ref()), next);
        }
        kept = next;
    }
    for p in &mut e.parts { p.logs = Some(logs.clone()); }
    let (fresh, said) = landing_and_words(&e, &project, None);
    assert!(Schemas::embedded().check_dashboard(&text(&fresh.unwrap()), Some(&project)).is_ok());
    assert!(said.iter().any(|s| s.contains("100 panels")));
}

#[test]
fn the_slowest_requests_leave_the_health_routes_out() {
    let doc = made("orchard-hour");
    assert_eq!(wheres(&panel(&doc, "slowest-requests")["queries"][0]), ["name!~(/healthz|/readyz)$"]);
    let doc = made("standin");
    assert_eq!(wheres(&panel(&doc, "slowest-requests")["queries"][0]), ["name!~(/healthz)$"]);
}

/// The drawer's panels of a document, by id.
fn drawer_ids(doc: &Value) -> BTreeSet<String> {
    doc["panels"].as_array().unwrap().iter().filter(|p| p["drawer"] == true).map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

/// A dashboard without a drawer also omits drawer-only variables and links to drawer panels.
fn without_the_drawer(doc: &Value) -> Value {
    let gone = drawer_ids(doc);
    let mut doc = doc.clone();
    doc["panels"].as_array_mut().unwrap().retain(|p| p["drawer"] != true);
    let reads = doc["panels"].to_string();
    if let Some(vars) = doc["variables"].as_array_mut() {
        vars.retain(|v| reads.contains(&format!("${}", v["name"].as_str().unwrap())));
    }
    if doc["variables"].as_array().is_some_and(Vec::is_empty) {
        doc.as_object_mut().unwrap().remove("variables");
    }
    fn drop_opens(v: &mut Value, gone: &BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                if let Some(ids) = m.get_mut("opens").and_then(Value::as_array_mut) {
                    ids.retain(|id| !id.as_str().is_some_and(|id| gone.contains(id)));
                }
                if m.get("opens").and_then(Value::as_array).is_some_and(Vec::is_empty) {
                    m.remove("opens");
                }
                m.values_mut().for_each(|x| drop_opens(x, gone));
            }
            Value::Array(a) => a.iter_mut().for_each(|x| drop_opens(x, gone)),
            _ => {}
        }
    }
    drop_opens(&mut doc, &gone);
    for p in doc["panels"].as_array_mut().unwrap() {
        if p.get("options").and_then(Value::as_object).is_some_and(serde_json::Map::is_empty) {
            p.as_object_mut().unwrap().remove("options");
        }
    }
    doc
}

#[test]
fn the_drawer_holds_the_request_a_row_opens_and_each_drawn_parts_lines() {
    let doc = made("orchard-hour");
    assert_eq!(drawer_ids(&doc), ["backend-lines", "frontend-lines", "importer-lines", "request"].map(String::from).into());
    // The request: a trace of $trace, which a row of the slowest requests gives.
    let request = panel(&doc, "request");
    assert_eq!((request["type"].as_str(), &request["queries"]), (Some("trace"), &serde_json::json!([{ "id": "trace", "kind": "trace", "trace_id": "$trace" }])));
    let trace = doc["variables"].as_array().unwrap().iter().find(|v| v["name"] == "trace").expect("the variable trace");
    assert_eq!(trace["query"], serde_json::json!({ "kind": "log-values", "field": "trace_id", "part": "backend" }));
    assert!(trace.get("any").is_none() && trace.get("default").is_none(), "a trace is chosen by a row, never any: {trace}");
    assert_eq!(panel(&doc, "slowest-requests")["options"]["opens"], serde_json::json!(["request"]));
    // Each part with lines: its lines, newest first, with the fields its evidence names, opened by its part.
    let flow = panel(&doc, "flow");
    let entry = |part: &str| flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == part).unwrap().clone();
    for (part, fields) in [("backend", serde_json::json!(["attr.route", "attr.duration_ms"])), ("frontend", serde_json::json!(["attr.route", "attr.request_time"])), ("importer", serde_json::json!(["attr.route", "attr.duration_ms"]))] {
        let lines = panel(&doc, &format!("{part}-lines"));
        assert_eq!((lines["type"].as_str(), lines["queries"].clone()), (Some("logs"), serde_json::json!([{ "id": "lines", "kind": "app-logs", "part": part, "limit": 200 }])), "{lines}");
        assert_eq!(lines["options"]["fields"], fields, "{part}: {lines}");
        assert_eq!(entry(part)["opens"][0], format!("{part}-lines"), "{part}'s lines open first from its part");
    }
    // The busiest part opens its lines and then its instruments, as before.
    assert_eq!(entry("backend")["opens"], serde_json::json!(["backend-lines", "answered", "failures", "slowest"]));
    assert!(entry("people").get("opens").is_none(), "the outside sends no lines");
    // Lines whose evidence names no field are shown whole: no fields asked.
    let mut e = evidence("orchard-hour");
    let importer = e.parts.iter_mut().find(|p| p.id == "importer").unwrap().logs.as_mut().unwrap();
    (importer.route_field, importer.duration_field) = (None, None);
    assert!(panel(&landing(&e, &project("orchard-hour"), None).unwrap(), "importer-lines").get("options").is_none());

    // Nothing new on the grid: the grid's panels are those of before, each where it was.
    let before = without_the_drawer(&doc);
    let grid = |d: &Value| d["panels"].as_array().unwrap().iter().filter(|p| p["drawer"] != true).map(|p| (p["id"].as_str().unwrap().to_string(), p["grid"].clone())).collect::<Vec<_>>();
    assert_eq!(grid(&doc), grid(&before));
    // A landing without a drawer gains drawer panels and links while keeping its grid layout.
    let again = landing(&evidence("orchard-hour"), &project("orchard-hour"), Some(&before)).unwrap();
    assert_eq!(grid(&again), grid(&before));
    assert_eq!(drawer_ids(&again), drawer_ids(&doc));
    for id in drawer_ids(&doc) {
        assert_eq!(measure(panel(&again, &id)), measure(panel(&doc, &id)), "{id}");
    }
    assert_eq!(panel(&again, "slowest-requests")["options"]["opens"], serde_json::json!(["request"]), "a kept table gains the opens of the request");
    assert_eq!(panel(&again, "flow")["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "backend").unwrap()["opens"], serde_json::json!(["answered", "failures", "slowest", "backend-lines"]), "a kept part's opens, then its lines");
    if let Err(problems) = Schemas::embedded().check_dashboard(&text(&again), Some(&project("orchard-hour"))) {
        panic!("{problems:#?}");
    }
    // And once more, nothing new.
    assert_eq!(text(&landing(&evidence("orchard-hour"), &project("orchard-hour"), Some(&again)).unwrap()), text(&again));

    // No drawing, no part to open lines: one part with lines and no connection has no drawer.
    assert!(drawer_ids(&made("logs-only")).is_empty());
    // The stand-in: the web's lines and the request; the store sends spans only, and no lines.
    assert_eq!(drawer_ids(&made("standin")), ["request", "web-lines"].map(String::from).into());
    // A kept landing whose drawing is gone, by evidence gone quiet, keeps no lines nothing opens;
    // the request, which a row still opens, stays.
    let mut kept = golden("orchard-hour");
    kept["panels"].as_array_mut().unwrap().retain(|p| p["id"] != "flow");
    let mut quiet = evidence("orchard-hour");
    for p in &mut quiet.parts {
        p.counters.iter_mut().for_each(|c| c.increase = 0.0);
        p.histograms.iter_mut().for_each(|h| h.count = 0.0);
        p.logs = None;
        p.spans = None;
        p.clients = None;
    }
    let doc = landing(&quiet, &project("orchard-hour"), Some(&kept)).unwrap();
    assert_eq!(drawer_ids(&doc), ["request".to_string()].into());
    assert!(Schemas::embedded().check_dashboard(&text(&doc), Some(&project("orchard-hour"))).is_ok());
}

#[test]
fn the_replays_drawer_board_is_the_kept_hours_document() {
    // lab/tests/replay/drawer.dashboard.json is pictured as board-drawer, its backend opened
    // (drawer.clicks): it is this golden, byte for byte, so neither changes alone.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lab/tests/replay/drawer.dashboard.json");
    assert!(std::fs::read_to_string(&path).unwrap() == text(&golden("orchard-hour")), "drawer.dashboard.json is not orchard-hour.dashboard.json: copy it again");
}

#[test]
fn the_replays_expectation_is_the_kept_hours_document_by_measure() {
    // lab/tests/replay/generated.expect.json holds board-generated to the 13 measures: kept here
    // with the document they are of, so neither changes alone.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lab/tests/replay/generated.expect.json");
    let expect: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let doc = made("orchard-hour");
    assert_eq!(expect["panels"], serde_json::json!(ids(&doc)));
    for p in doc["panels"].as_array().unwrap() {
        let id = p["id"].as_str().unwrap();
        let (ty, queries) = measure(p);
        let held = &expect["measures"][id];
        assert_eq!(held["type"], ty.as_str(), "{id}");
        match held.get("queries") {
            Some(q) => assert_eq!(q, &serde_json::json!(queries), "{id}"),
            None => assert!(["flow", "parts"].contains(&id), "{id} is held to its type alone"),
        }
    }
}

#[test]
fn the_standin_gives_requests_by_route_latency_slowest_requests_people_and_geo() {
    let doc = made("standin");
    for id in ["requests", "latency", "routes", "slowest-requests", "people", "places"] {
        panel(&doc, id);
    }
    assert_eq!(panel(&doc, "places")["type"], "geo");
    // The web calls the store: it is drawn left of it.
    let flow = panel(&doc, "flow");
    let at = |part: &str| flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == part).map(|p| (p["x"].as_u64().unwrap(), p["y"].as_u64().unwrap())).unwrap();
    assert!(at("web").0 < at("store").0, "{flow}");
    assert_eq!(flow["options"]["edges"], serde_json::json!([{ "from_part": "web", "to_part": "store" }]), "an edge of the map is drawn with no rate");
    // The store sent spans only: drawn, with no figure, and no panel of its own.
    assert!(flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "store").unwrap().get("figures").is_none());
    assert!(doc["panels"].as_array().unwrap().iter().all(|p| p["queries"].as_array().is_none_or(|qs| qs.iter().all(|q| q["part"] != "store"))));
    // The pipeline's stages sent nothing: drawn, and nothing else.
    assert_eq!(flow["options"]["parts"].as_array().unwrap().len(), 5);
}

#[test]
fn a_counter_alone_gives_no_latency_panel_or_figure() {
    let doc = made("counter-only");
    assert_eq!(id_set(&doc), ["answered", "failed", "failures", "flow", "requests", "routes", "api-lines"].map(String::from).into());
    let mut found = Vec::new();
    objects_with(&doc, "slow_above", &mut found);
    assert!(found.is_empty(), "{found:?}");
    let mut queries = Vec::new();
    objects_with(&doc, "kind", &mut queries);
    for q in queries {
        assert_ne!(q.get("fn").and_then(Value::as_str), Some("quantile"), "{q:?}");
        assert!(!q.get("agg").is_some_and(|a| a.to_string().contains("quantile")), "{q:?}");
    }
    // A route label of three routes besides health gives the variable.
    assert_eq!(doc["variables"][0]["query"]["label"], "http.route");
    // The database sent nothing: drawn with no figure.
    assert!(panel(&doc, "flow")["options"]["parts"][1].get("figures").is_none());
}

#[test]
fn a_histogram_alone_gives_requests_from_count_rate_and_its_p95_in_milliseconds() {
    let doc = made("histogram-only");
    for id in ["requests", "failed", "answered", "failures"] {
        for q in panel(&doc, id)["queries"].as_array().unwrap() {
            assert_eq!((q["name"].as_str(), q["fn"].as_str()), (Some("http_server_request_duration_ms"), Some("count_rate")), "{id}");
        }
    }
    let latency = panel(&doc, "latency");
    assert_eq!((latency["options"]["figure"]["unit"].as_str(), latency["options"]["figure"]["slow_above"].as_f64()), (Some("ms"), Some(1000.0)), "{latency}");
    assert_eq!(panel(&doc, "slowest")["options"]["slow_above"].as_f64(), Some(1000.0));
    // No route values are known of a histogram: no variable.
    assert!(doc.get("variables").is_none());
}

#[test]
fn lines_alone_give_lines_and_the_p95_of_their_duration_field() {
    let doc = made("logs-only");
    assert_eq!(id_set(&doc), ["latency", "lines", "routes", "slowest"].map(String::from).into());
    let latency = panel(&doc, "latency");
    assert_eq!(measure(latency), ("stat".into(), BTreeSet::from(["log-stats quantile:attr.duration_ms:0.95,quantile:attr.duration_ms:0.5".to_string()])));
    assert_eq!((latency["options"]["figure"]["unit"].as_str(), latency["options"]["figure"]["slow_above"].as_f64()), (Some("ms"), Some(1000.0)));
    assert_eq!(measure(panel(&doc, "lines")), ("stat".into(), BTreeSet::from(["log-stats count".to_string()])));
    // One part, with no connection: no drawing.
    assert!(!id_set(&doc).contains("flow"));
}

#[test]
fn a_quiet_shared_part_is_drawn_with_no_figure_and_has_no_panel() {
    let doc = made("quiet-shared");
    let flow = panel(&doc, "flow");
    let shared = flow["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == "shared").expect("the quiet part is drawn");
    assert!(shared.get("figures").is_none(), "{shared}");
    let text = text(&doc);
    for name in ["cache_http_requests_total", "cache_request_duration_seconds", "attr.latency_ms", "attr.client.address"] {
        assert!(!text.contains(name), "{name} is idle, and in the document");
    }
    assert!(!id_set(&doc).contains("parts"), "one part has figures: no tiles");
    assert!(!id_set(&doc).contains("slowest-requests") && !id_set(&doc).contains("people"));
}

#[test]
fn a_gpu_metric_makes_gpu_and_an_idle_one_nothing() {
    let doc = made("gpu");
    assert_eq!(ids(&doc), ["gpu"]);
    let gpu = panel(&doc, "gpu");
    assert_eq!(measure(gpu), ("timeseries".into(), BTreeSet::from(["app-series gpu_utilization max by label.gpu".to_string()])));
    assert!(!text(&doc).contains("gpu_memory_used_bytes"));
    let mut e = evidence("gpu");
    e.parts[0].gpu[1].max = 0.0;
    assert_eq!(landing(&e, &project("gpu"), None), None, "a GPU at 0 all the window is idle");
}

#[test]
fn kept_plus_a_new_histogram_gives_the_same_panels_and_latency() {
    let kept = golden("counter-only");
    let doc = made("union");
    let mut wanted = id_set(&kept);
    wanted.insert("latency".into());
    assert_eq!(id_set(&doc), wanted);
    // Each kept panel is kept as it was, but for its place, and the drawing's new figure.
    for p in kept["panels"].as_array().unwrap() {
        let mut was = p.clone();
        let mut now = panel(&doc, p["id"].as_str().unwrap()).clone();
        was.as_object_mut().unwrap().remove("grid");
        now.as_object_mut().unwrap().remove("grid");
        if p["id"] == "flow" {
            let figures = |v: &Value| v["options"]["parts"][0]["figures"].as_array().unwrap().clone();
            let (before, after) = (figures(&was), figures(&now));
            assert_eq!(&after[..before.len()], &before[..], "the kept figures come first, as they were");
            assert_eq!(after.len(), before.len() + 1, "and the p95 is added");
            assert_eq!(after[before.len()]["slow_above"].as_f64(), Some(1.0));
        } else {
            assert_eq!(now, was);
        }
    }
    // The union of the union with the same evidence is itself: a second run writes nothing new.
    assert_eq!(landing(&evidence("union"), &project("union"), Some(&doc)), Some(doc.clone()));
}

#[test]
fn a_document_is_its_own_union_with_the_evidence_that_made_it() {
    for (case, kept) in MADE {
        if kept.is_some() {
            continue;
        }
        let doc = made(case);
        assert_eq!(text(&landing(&evidence(case), &project(case), Some(&doc)).unwrap()), text(&doc), "{case}");
    }
}

#[test]
fn nothing_the_generator_made_is_taken_away_when_its_evidence_goes_quiet() {
    let kept = golden("orchard-hour");
    let mut quiet = evidence("orchard-hour");
    for p in &mut quiet.parts {
        p.counters.iter_mut().for_each(|c| c.increase = 0.0);
        p.histograms.iter_mut().for_each(|h| h.count = 0.0);
        p.logs = None;
        p.spans = None;
        p.clients = None;
    }
    assert_eq!(landing(&quiet, &project("orchard-hour"), None), None, "quiet evidence makes nothing alone");
    let doc = landing(&quiet, &project("orchard-hour"), Some(&kept)).unwrap();
    assert_eq!(text(&doc), text(&kept));
}

#[test]
fn a_part_that_left_the_project_takes_its_panels_and_figures_with_it() {
    // sources-left: orchard's project without the importer and without people; its evidence is
    // the kept hour's, less those parts.
    let doc = made("sources-left");
    let flow = panel(&doc, "flow");
    let parts: Vec<&str> = flow["options"]["parts"].as_array().unwrap().iter().map(|p| p["part"].as_str().unwrap()).collect();
    assert_eq!(parts, ["backend", "frontend"]);
    assert!(!text(&doc).contains("\"importer\""), "no query or tile names the importer");
    let tiles: Vec<&str> = panel(&doc, "parts")["options"]["tiles"].as_array().unwrap().iter().map(|t| t["part"].as_str().unwrap()).collect();
    assert_eq!(tiles, ["backend", "frontend"]);
    let mut wanted = id_set(&golden("orchard-hour"));
    assert!(wanted.remove("flow") && wanted.remove("parts"));
    // The importer's lines went with it.
    assert!(wanted.remove("importer-lines") && !id_set(&doc).contains("importer-lines"));
    for id in &wanted {
        panel(&doc, id);
    }
    // When the busiest part leaves, every panel of it goes, and the drawing keeps the rest.
    let mut e = evidence("sources-left");
    e.parts.retain(|p| p.id == "frontend");
    let only_front: Project = Schemas::embedded()
        .check_project(&read("sources-left.project.json").replace("\"id\": \"backend\"", "\"id\": \"gone\""))
        .unwrap();
    let doc = landing(&e, &only_front, Some(&golden("orchard-hour"))).unwrap();
    assert!(!text(&doc).contains("\"backend\""), "{}", text(&doc));
    assert!(doc.get("variables").is_none(), "the route variable read the backend");
    assert!(Schemas::embedded().check_dashboard(&text(&doc), Some(&only_front)).is_ok());
    // The backend's panels went before the union: the frontend, the busiest part now, has its own.
    assert_eq!(panel(&doc, "latency")["queries"][0]["part"], "frontend");
    assert_eq!(panel(&doc, "latency")["options"]["figure"]["slow_above"].as_f64(), Some(1.0), "request_time is in seconds");
    assert_eq!(panel(&doc, "people")["queries"][0]["agg"][0], "count_distinct:attr.client_ip", "people read no part: they stay");
}

#[test]
fn a_threshold_is_written_in_its_own_unit() {
    let mut seen = BTreeMap::new();
    for (case, _) in MADE {
        let doc = made(case);
        let mut found = Vec::new();
        objects_with(&doc, "slow_above", &mut found);
        for o in found {
            let (unit, above) = (o["unit"].as_str().unwrap_or_default(), o["slow_above"].as_f64().unwrap());
            match unit {
                "s" => assert_eq!(above, 1.0, "{case}: {o:?}"),
                "ms" => assert_eq!(above, 1000.0, "{case}: {o:?}"),
                other => panic!("{case}: slow_above in {other}: {o:?}"),
            }
            seen.insert(unit.to_string(), above);
        }
        let mut failing = Vec::new();
        objects_with(&doc, "failing_above", &mut failing);
        assert!(failing.iter().all(|o| o["failing_above"].as_f64() == Some(0.05) && o["unit"] == "%"), "{case}");
    }
    assert_eq!(seen, BTreeMap::from([("ms".to_string(), 1000.0), ("s".to_string(), 1.0)]), "both units are tested");
    // The kept hour holds both: the backend's histogram in seconds and its lines' duration_ms.
    let doc = made("orchard-hour");
    assert_eq!(panel(&doc, "latency")["options"]["figure"]["slow_above"].as_f64(), Some(1.0));
    assert_eq!(panel(&doc, "slowest")["options"]["slow_above"].as_f64(), Some(1000.0));
    assert_eq!(panel(&doc, "slowest")["options"]["unit"], "ms");
}

#[test]
fn a_unit_is_read_from_the_evidence_never_from_the_name() {
    // A histogram named in seconds whose unit says milliseconds is read in milliseconds.
    let mut e = evidence("quiet-shared");
    e.parts[0].histograms[0] = DurationHistogram { name: "http_server_request_duration_seconds".into(), unit: DurationUnit::Ms, route_key: None, status_key: None, count: 5400.0, p95: Some(310.0) };
    let doc = landing(&e, &project("quiet-shared"), None).unwrap();
    assert_eq!(panel(&doc, "latency")["options"]["figure"]["slow_above"].as_f64(), Some(1000.0));
    assert_eq!(panel(&doc, "latency")["options"]["figure"]["unit"], "ms");
}

#[test]
fn never_a_heatmap_an_html_panel_a_trace_panel_on_the_grid_or_latency_from_a_counter() {
    for (case, _) in MADE {
        let doc = made(case);
        for p in doc["panels"].as_array().unwrap() {
            assert!(!["heatmap", "html"].contains(&p["type"].as_str().unwrap()), "{case}: {}", p["id"]);
            assert!(p["type"] != "trace" || p["drawer"] == true, "{case}: a trace panel waits for its trace: it is in the drawer, opened by a row: {}", p["id"]);
        }
        // Every quantile reads a duration: a histogram's or a duration field's.
        let mut queries = Vec::new();
        objects_with(&doc, "kind", &mut queries);
        for q in queries {
            if q.get("fn").and_then(Value::as_str) == Some("quantile") {
                let name = q["name"].as_str().unwrap();
                assert!(name.contains("duration") || name.contains("latency"), "{case}: {q:?}");
                assert!(!name.ends_with("_total"), "{case}: {q:?}");
            }
            assert_ne!(q.get("fn").and_then(Value::as_str), Some("bucket_rate"), "{case}");
        }
    }
}

#[test]
fn idle_evidence_makes_no_panel() {
    // The kept hour, with the backend's counter under 10 requests: no instrument reads it.
    let mut e = evidence("orchard-hour");
    e.parts[0].counters[0].increase = 9.0;
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    assert!(!text(&doc).contains("orchard_http_server_requests_total"));
    // The histogram is still busy: requests come from its count_rate.
    assert_eq!(panel(&doc, "requests")["queries"][0]["fn"], "count_rate");
    // Nine traces are idle.
    let mut e = evidence("orchard-hour");
    e.parts[0].spans.as_mut().unwrap().traces = 9;
    assert!(!id_set(&landing(&e, &project("orchard-hour"), None).unwrap()).contains("slowest-requests"));
    // No client address: no people and no places.
    let mut e = evidence("orchard-hour");
    e.parts.iter_mut().for_each(|p| p.clients.iter_mut().for_each(|c| c.distinct = 0));
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    assert!(!id_set(&doc).contains("people") && !id_set(&doc).contains("places"));
    // A route label of one route besides health: no variable of routes; the request's trace stays.
    let mut e = evidence("orchard-hour");
    e.parts[0].counters[0].routes = vec!["/api/orders".into(), "/healthz".into(), "/readyz".into()];
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    assert_eq!(doc["variables"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect::<Vec<_>>(), ["trace"]);
    assert!(!text(&doc).contains("$route"));
    // One part with a connection is drawn: its replicas call each other.
    let mut e = evidence("logs-only");
    e.edges = vec![EdgeSeen { from_part: "web".into(), to_part: "web".into(), connections: 12 }];
    let doc = landing(&e, &project("logs-only"), None).unwrap();
    assert_eq!(panel(&doc, "flow")["options"]["edges"], serde_json::json!([{ "from_part": "web", "to_part": "web" }]));
    assert!(Schemas::embedded().check_dashboard(&text(&doc), Some(&project("logs-only"))).is_ok());
    // An edge to a part the project does not have is not drawn.
    e.edges = vec![EdgeSeen { from_part: "web".into(), to_part: "elsewhere".into(), connections: 12 }];
    assert!(!id_set(&landing(&e, &project("logs-only"), None).unwrap()).contains("flow"));
    // An edge without a connection draws nothing.
    let mut e = evidence("standin");
    e.edges = vec![EdgeSeen { from_part: "web".into(), to_part: "store".into(), connections: 0 }];
    assert_eq!(panel(&landing(&e, &project("standin"), None).unwrap(), "flow")["options"].get("edges"), None);
}

#[test]
fn the_layout_fills_every_row() {
    for (case, _) in MADE {
        let doc = made(case);
        let mut rows: BTreeMap<u64, Vec<(u64, u64, u64)>> = BTreeMap::new();
        for p in doc["panels"].as_array().unwrap() {
            let g = &p["grid"];
            // The drawer's panels are not on the grid: their grid is their size there, at 0, 0.
            if p["drawer"] == true {
                assert_eq!((g["x"].as_u64(), g["y"].as_u64(), g["w"].as_u64()), (Some(0), Some(0), Some(12)), "{case}: {}", p["id"]);
                continue;
            }
            rows.entry(g["y"].as_u64().unwrap()).or_default().push((g["x"].as_u64().unwrap(), g["w"].as_u64().unwrap(), g["h"].as_u64().unwrap()));
        }
        let mut y = 0;
        for (top, row) in &rows {
            assert_eq!(*top, y, "{case}: a row starts where the one above ends");
            let h = row[0].2;
            assert!(row.iter().all(|r| r.2 == h), "{case}: the row at {top} shares its height: {row:?}");
            let mut x = 0;
            for (rx, w, _) in row {
                assert_eq!(*rx, x, "{case}: no hole in the row at {top}: {row:?}");
                x += w;
            }
            assert_eq!(x, 24, "{case}: the row at {top} ends at column 24: {row:?}");
            let (least, most) = (row.iter().map(|r| r.1).min().unwrap(), row.iter().map(|r| r.1).max().unwrap());
            assert!(most - least <= 1, "{case}: the row at {top} is split evenly: {row:?}");
            y += h;
        }
    }
    // The full landing shares the available height across its chart rows.
    let doc = made("orchard-hour");
    let h = |id: &str| panel(&doc, id)["grid"]["h"].as_u64().unwrap();
    assert_eq!([h("flow"), h("requests"), h("answered"), h("route-latency"), h("slowest"), h("places")], [10, 9, 9, 9, 9, 9], "the drawing's three serving parts stand one under another");
    assert_eq!(made("standin")["panels"][0]["grid"]["h"], 8, "five parts");
    let doc = made("counter-only");
    assert_eq!(panel(&doc, "answered")["grid"]["h"], 8, "no line named by its labels");
    // Bars of three routes are 4 high, and a row of them alone is too.
    let mut e = evidence("counter-only");
    e.parts[0].logs = None;
    let doc = landing(&e, &project("counter-only"), None).unwrap();
    assert_eq!((panel(&doc, "routes")["options"]["limit"].as_u64(), panel(&doc, "routes")["queries"][0]["fn"].as_str()), (Some(3), Some("rate")), "the counter's routes, less health");
    assert_eq!(panel(&doc, "routes")["grid"]["h"], 8, "beside time series, the row is theirs");
}

#[test]
fn the_drawing_is_placed_edge_to_edge_by_who_calls_whom() {
    for (case, _) in MADE {
        let doc = made(case);
        let Some(flow) = doc["panels"].as_array().unwrap().iter().find(|p| p["type"] == "living-drawing") else { continue };
        let parts = flow["options"]["parts"].as_array().unwrap();
        let xs: Vec<u64> = parts.iter().map(|p| p["x"].as_u64().unwrap()).collect();
        let ys: Vec<u64> = parts.iter().map(|p| p["y"].as_u64().unwrap()).collect();
        assert_eq!((xs.iter().min(), ys.iter().min()), (Some(&0), Some(&0)), "{case}: the drawing starts at the stage's corner");
        let places: BTreeSet<(u64, u64)> = xs.iter().copied().zip(ys.iter().copied()).collect();
        assert_eq!(places.len(), parts.len(), "{case}: no part over another");
        for e in flow["options"]["edges"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let x = |id: &Value| parts.iter().find(|p| &p["part"] == id).unwrap()["x"].as_u64().unwrap();
            assert!(x(&e["from_part"]) < x(&e["to_part"]), "{case}: {e}");
        }
    }
    // Orchard: the outside at the left, the three parts it calls in one column at the far side,
    // top to bottom.
    let doc = made("orchard-hour");
    let parts = panel(&doc, "flow")["options"]["parts"].as_array().unwrap().clone();
    let xs: Vec<u64> = parts.iter().map(|p| p["x"].as_u64().unwrap()).collect();
    let ys: Vec<u64> = parts.iter().map(|p| p["y"].as_u64().unwrap()).collect();
    assert_eq!(xs[0], 0);
    assert!(xs[1] > 900 && xs[1] == xs[2] && xs[2] == xs[3], "{xs:?}");
    assert!(ys[1] == 0 && ys[1] < ys[2] && ys[2] < ys[3], "{ys:?}");
    // Four parts that call no one stand in one row, spread across the stage.
    let mut e = evidence("orchard-hour");
    e.parts.iter_mut().for_each(|p| p.clients = None);
    let doc = landing(&e, &project("orchard-hour"), None).unwrap();
    let parts = panel(&doc, "flow")["options"]["parts"].as_array().unwrap().clone();
    let xs: Vec<u64> = parts.iter().map(|p| p["x"].as_u64().unwrap()).collect();
    assert!(xs.windows(2).all(|w| w[0] < w[1]), "{xs:?}");
    assert!(parts.iter().all(|p| p["y"].as_u64().unwrap() < 70), "one row, each card centred on it: {parts:?}");
    assert!(xs[3] > 900, "the last part is at the stage's far side: {xs:?}");
    // The stand-in's stages, which call no one, share a column top to bottom after the store.
    let doc = made("standin");
    let at = |part: &str| panel(&doc, "flow")["options"]["parts"].as_array().unwrap().iter().find(|p| p["part"] == part).map(|p| (p["x"].as_u64().unwrap(), p["y"].as_u64().unwrap())).unwrap();
    assert_eq!(at("landing").0, at("curated").0);
    assert!(at("landing").1 < at("curated").1 && at("store").0 < at("landing").0 && at("landing").0 < at("output").0);
}

#[test]
fn one_connection_is_drawn_and_route_rates_have_units() {
    let mut e = evidence("standin");
    e.edges = vec![EdgeSeen { from_part: "web".into(), to_part: "store".into(), connections: 1 }];
    let doc = landing(&e, &project("standin"), None).unwrap();
    assert!(edges_of(&doc).iter().any(|(a,b,_)| a == "web" && b == "store"));
    let mut e = evidence("counter-only");
    e.parts[0].logs = None;
    let doc = landing(&e, &project("counter-only"), None).unwrap();
    assert_eq!(panel(&doc, "routes")["options"]["unit"], "req/s");
}

#[test]
fn traffic_and_latency_each_fill_one_row() {
    let doc = made("orchard-hour");
    for ids in [["requests", "answered", "routes"], ["latency", "route-latency", "slowest"]] {
        assert!(ids.iter().all(|id| panel(&doc,id)["grid"]["y"] == panel(&doc,ids[0])["grid"]["y"]), "{ids:?}");
    }
}

#[test]
fn regenerating_a_drawing_uses_the_current_connections() {
    let mut e = evidence("standin");
    e.probing = true;
    let project = project("standin");
    let previous = landing(&e, &project, None).unwrap();
    assert!(edges_of(&previous).iter().any(|(a, b, _)| a == "web" && b == "store"));
    e.edges = vec![EdgeSeen { from_part: "store".into(), to_part: "web".into(), connections: 1 }];
    let now = landing(&e, &project, Some(&previous)).unwrap();
    assert!(edges_of(&now).iter().any(|(a, b, _)| a == "store" && b == "web"));
    assert!(!edges_of(&now).iter().any(|(a, b, _)| a == "web" && b == "store"));
}

#[test]
fn the_shortest_preset_reaches_the_first_sample_from_v() {
    let mut e = evidence("logs-only");
    for (minutes, range) in [(0,"15m"), (15,"15m"), (20,"1h"), (60,"1h"), (61,"6h"), (361,"24h")] {
        e.from_ns = e.to_ns - 86_400_000_000_000;
        e.first_ns = Some(e.to_ns - minutes * 60_000_000_000u64);
        assert_eq!(landing(&e, &project("logs-only"), None).unwrap()["time"]["default"], range);
    }
}

//! The published schemas, their bindings, and the checks: an invalid document is refused at
//! the exact pointer of each mistake, with words that say why; each query kind is bound to its
//! route field by field; and each kind's example answers its seeded question.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_server::schema::{Page, Problem, Schemas, request_of};
use infr_server::store::{Registry, Store};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

fn example(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json_of(name: &str) -> Value {
    serde_json::from_str(&example(name)).unwrap()
}

fn standin() -> infr_server::projects::Project {
    Schemas::embedded().check_project(&example("standin.project.json")).unwrap_or_else(|p| panic!("the stand-in's project is taken: {p:?}"))
}

/// The document with the value at `pointer` set, made where its parent has none, or pushed onto
/// an array one past its end.
fn set(doc: &Value, pointer: &str, value: Value) -> String {
    let mut doc = doc.clone();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    match doc.pointer_mut(parent).unwrap_or_else(|| panic!("no {parent}")) {
        Value::Object(map) => {
            map.insert(key.to_string(), value);
        }
        Value::Array(items) => {
            let i: usize = key.parse().unwrap();
            if i == items.len() { items.push(value) } else { items[i] = value }
        }
        other => panic!("{parent} is {other}"),
    }
    serde_json::to_string_pretty(&doc).unwrap()
}

fn without(doc: &Value, pointer: &str) -> String {
    let mut doc = doc.clone();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    doc.pointer_mut(parent).unwrap().as_object_mut().unwrap().remove(key);
    serde_json::to_string_pretty(&doc).unwrap()
}

fn has(problems: &[Problem], at: &str, words: &str) -> bool {
    problems.iter().any(|p| p.at == at && p.why.contains(words))
}

fn bounded(problems: &[Problem]) {
    for p in problems {
        assert!(p.why.len() <= 300, "a why of {} bytes: {}", p.why.len(), p.why);
    }
}

#[test]
fn each_mistake_is_said_where_it_is() {
    let schemas = Schemas::embedded();
    let project = standin();
    let doc = json_of("every-type.dashboard.json");
    let checked = schemas.check_dashboard(&example("every-type.dashboard.json"), Some(&project));
    assert!(checked.is_ok(), "the example is taken: {checked:?}");
    let cases = common::mistakes();
    // Another panel has a query `a`: a figure that names it names no query of its own panel.
    assert!(doc["panels"].as_array().unwrap().iter().skip(1).any(|p| p["queries"].as_array().is_some_and(|q| q.iter().any(|q| q["id"] == "a"))), "the example has a query a in another panel");
    for (pointer, value, at, words) in cases {
        let problems = schemas.check_dashboard(&set(&doc, pointer, value.clone()), Some(&project)).expect_err(pointer);
        assert!(has(&problems, at, words), "{pointer} = {value}: no problem at {at} saying {words:?}: {problems:?}");
        bounded(&problems);
    }
}

#[test]
fn text_that_is_not_a_document_is_said_so() {
    let schemas = Schemas::embedded();
    let project = standin();
    let text = example("every-type.dashboard.json");
    let doc: Value = serde_json::from_str(&text).unwrap();
    let check = |text: &str| schemas.check_dashboard(text, Some(&project));

    // A key twice, at the top and deep inside.
    let twice_at_top = text.replacen('{', "{\"title\": \"again\",", 1);
    assert!(has(&check(&twice_at_top).unwrap_err(), "/", "title"), "{:?}", check(&twice_at_top));
    let first_part = "\"part\": \"web\"";
    let at = text.find(first_part).unwrap();
    let twice_inside = format!("{}{first_part}, {}", &text[..at], &text[at..]);
    assert!(has(&check(&twice_inside).unwrap_err(), "/panels/0/options/parts/0", "part"), "{:?}", check(&twice_inside));

    // Not JSON, and too large.
    let not_json = check("{ \"schema\": ").unwrap_err();
    assert!(not_json[0].why.starts_with("not JSON"), "{not_json:?}");
    let large = format!("{text}{}", " ".repeat(1024 * 1024 + 1 - text.len()));
    assert_eq!(large.len(), 1024 * 1024 + 1);
    assert!(check(&large).unwrap_err()[0].why.contains("larger than 1 MiB"));

    // `$$` is a dollar.
    assert!(check(&set(&doc, "/panels/1/queries/0/where", json!(["label.price=$$5"]))).is_ok(), "{:?}", check(&set(&doc, "/panels/1/queries/0/where", json!(["label.price=$$5"]))));
    // The trace variable has no default, and stands for a trace ID of 32 digits.
    assert!(doc["variables"][1].get("default").is_none() && doc["panels"][8]["queries"][0]["trace_id"] == "$trace");
    // A default that makes a string longer than 4 KiB is refused at that string.
    let long = set(&serde_json::from_str(&set(&doc, "/variables/0/default", json!("a".repeat(1000)))).unwrap(), "/panels/1/queries/0/where", json!([format!("label.route={}", "$route".repeat(5))]));
    let problems = check(&long).unwrap_err();
    assert!(has(&problems, "/panels/1/queries/0/where/0", "4 KiB"), "{problems:?}");

    // Many problems at long keys, written ~0 and ~1 in their pointers: at most 50, the whole at
    // most 32 KiB, and the list says there were more.
    let mut project_doc = json_of("standin.project.json");
    let source: serde_json::Map<String, Value> = (0..60).map(|i| (format!("{i:03}~/{}", "k".repeat(995)), json!(5))).collect();
    project_doc["parts"][0]["source"] = Value::Object(source);
    let problems = schemas.check_project(&project_doc.to_string()).unwrap_err();
    let bytes = serde_json::to_vec(&problems).unwrap().len();
    assert!(problems.len() <= 50 && bytes <= 32 * 1024, "{} problems in {bytes} bytes", problems.len());
    assert!(problems.iter().any(|p| p.at.starts_with("/parts/0/source/000~0~1kkk")), "{problems:?}");
    assert!(problems.last().unwrap().why.contains("and more problems"), "{:?}", problems.last());
    bounded(&problems);
}

#[test]
fn a_figure_reads_what_its_query_answers() {
    let schemas = Schemas::embedded();
    let project = standin();
    let doc = json_of("every-type.dashboard.json");
    // The stat panel's queries: its rate, a count of lines, and a workload's charts.
    let queries = json!([
        doc["panels"][1]["queries"][0],
        { "id": "lines", "kind": "log-stats" },
        { "id": "w", "kind": "workload-metrics", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "shop", "name": "backend" } },
    ]);
    let with: Value = serde_json::from_str(&set(&doc, "/panels/1/queries", queries)).unwrap();
    let figure = |value: Value| schemas.check_dashboard(&set(&with, "/panels/1/options/figure/value", value), Some(&project));
    let at = "/panels/1/options/figure/value";
    for fine in [json!({ "query": "rate" }), json!({ "query": "lines", "field": "count" }), json!({ "query": "w", "field": "cpu_cores" }), json!({ "ratio": ["w.cpu_cores", "w.cpu_limit_cores"] }), json!({ "ratio": ["lines", "rate"] })] {
        assert!(figure(fine.clone()).is_ok(), "{fine}: {:?}", figure(fine.clone()));
    }
    let cases = [
        (json!({ "query": "lines", "field": "avg:attr.ms" }), format!("{at}/field"), "query lines asks no aggregate avg:attr.ms: its aggregates are count"),
        (json!({ "query": "w" }), format!("{at}/field"), "names the series it reads with field, such as cpu_cores"),
        (json!({ "query": "w", "field": "cpu" }), format!("{at}/field"), "a workload-metrics answer has no series cpu"),
        (json!({ "query": "rate", "field": "count" }), format!("{at}/field"), "an app-series answer is one value a series"),
        (json!({ "ratio": ["w.cpu_cores", "w"] }), format!("{at}/ratio/1"), "names the series it reads with field"),
        (json!({ "ratio": ["lines.cpu_cores", "lines"] }), format!("{at}/ratio/0"), "query lines asks no aggregate cpu_cores"),
        (json!({ "ratio": ["rate.count", "lines"] }), format!("{at}/ratio/0"), "an app-series answer is one value a series"),
    ];
    for (value, at, words) in cases {
        let problems = figure(value.clone()).expect_err(&value.to_string());
        assert!(has(&problems, &at, words), "{value}: no problem at {at} saying {words:?}: {problems:?}");
        bounded(&problems);
    }
}

/// `schema/examples/keys.cases.json`, which the page's reader passes too: a key given twice is
/// refused whatever its values, and a key given once in each of two objects is not.
#[test]
fn every_key_given_twice_is_refused_as_the_page_refuses_it() {
    let schemas = Schemas::embedded();
    let cases = json_of("keys.cases.json");
    let cases = cases.as_array().unwrap();
    assert!(cases.len() >= 5, "{}", cases.len());
    for case in cases {
        let (name, text) = (case["name"].as_str().unwrap(), case["text"].as_str().unwrap());
        let problems = schemas.check_dashboard(text, None).err().unwrap_or_default();
        let said = problems.iter().find(|p| p.why.contains("is given twice"));
        match case["twice"].as_str() {
            Some(key) => assert!(said.is_some_and(|p| p.why.contains(&format!("the key \"{key}\" is given twice"))), "{name}: {problems:?}"),
            None => assert!(said.is_none(), "{name}: {problems:?}"),
        }
    }
}

#[test]
fn looking_for_a_key_twice_takes_time_in_proportion_to_the_text() {
    // Under 1 MiB each: a 500 KB key above an array of 270,000 elements, and the same array
    // under a key of one letter.
    let array = format!("[{}0]", "0,".repeat(270_000 - 1));
    let long = format!("{{\"{}\": {array}}}", "k".repeat(500_000));
    let short = format!("{{\"k\": {array}{}}}", " ".repeat(long.len() - array.len() - 7));
    assert!(long.len() < 1024 * 1024 && short.len() == long.len(), "{} and {} bytes", long.len(), short.len());
    let took = |text: &str| {
        let began = std::time::Instant::now();
        let problems = Schemas::embedded().check_project(text).unwrap_err();
        assert_eq!(problems[0].at, "/schema", "read as JSON with each key once: {problems:?}");
        began.elapsed()
    };
    let (short, long) = (took(&short), took(&long));
    assert!(long < short * 3 + std::time::Duration::from_millis(150), "the long key took {long:?}, the short {short:?}");
    // A key given twice under the long key is still said where it is, its pointer cut.
    let twice = format!("{{\"{}\": [0, {{\"a\": 1, \"a\": 2}}]}}", "k".repeat(100_000));
    let problems = Schemas::embedded().check_project(&twice).unwrap_err();
    assert!(problems[0].at.starts_with("/kkkk") && problems[0].at.len() <= 2048 && problems[0].why.contains("\"a\" is given twice"), "{:?}", problems[0].why);
    let near = Schemas::embedded().check_project("{\"x\": [0, {\"b~/c\": [1, {\"a\": 1, \"a\": 2}]}]}").unwrap_err();
    assert_eq!(near[0].at, "/x/1/b~0~1c/1", "{near:?}");
}

#[test]
fn a_project_and_its_mistakes() {
    let schemas = Schemas::embedded();
    let standin = json_of("standin.project.json");
    let orchard = json_of("orchard.project.json");
    assert!(schemas.check_project(&orchard.to_string()).is_ok(), "{:?}", schemas.check_project(&orchard.to_string()));
    let project = |text: String, at: &str| {
        let problems = schemas.check_project(&text).expect_err(at);
        assert!(problems.iter().any(|p| p.at == at), "no problem at {at}: {problems:?}");
        bounded(&problems);
    };
    project(set(&standin, "/parts/1/id", json!("web")), "/parts/1/id");
    project(set(&standin, "/parts/0/workload", json!({ "authority": "host:0123456789abcdef0123456789abcdef", "kind": "Unit", "namespace": "-", "name": "web.service" })), "/parts/0");
    project(set(&orchard, "/parts/0/workload/kind", json!("Pod")), "/parts/0/workload/kind");
    project(set(&standin, "/parts/0/source", json!({})), "/parts/0/source");
    project(set(&standin, "/parts/2/from_any_sender", json!(true)), "/parts/2");
    project(set(&standin, "/enrichers/0/fields", json!(["attr.a", "attr.b", "attr.c", "attr.d", "attr.e"])), "/enrichers/0/fields");
    project(set(&standin, "/enrichers/0/fields/0", json!("body")), "/enrichers/0/fields/0");
    project(set(&standin, "/enrichers/1/kind", json!("geo")), "/enrichers/1/kind");
    project(set(&standin, "/name", json!("Stand In")), "/name");
    project(without(&standin, "/landing"), "/landing");
    project(set(&orchard, "/parts/0/workload/authority", json!("cluster:nowhere")), "/parts/0/workload/authority");
    let producer = orchard["clusters"][0]["producers"][0].clone();
    project(set(&orchard, "/clusters/1", json!({ "name": "other", "producers": [producer] })), "/clusters/1/producers/0");
}

/// A dashboard of one stat, in a version's own words.
fn small(version: &str, title_key: &str, name_key: &str) -> String {
    let mut query = json!({ "id": "q", "kind": "app-series", "fn": "rate" });
    query[name_key] = json!("http_requests_total");
    let mut doc = json!({
        "schema": version, "project": "p", "time": { "default": "1h" },
        "panels": [{ "id": "one", "type": "stat", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 }, "options": { "figure": { "value": { "query": "q" } } }, "queries": [query] }]
    });
    doc[title_key] = json!("Small");
    doc.to_string()
}

fn page(project: Option<&str>) -> Page {
    Page { from: 1_800_000_000_000_000_000, to: 1_800_003_600_000_000_000, v: 1_800_001_800_000_000_000, k: 7, step_s: Some(60.0), over_time: false, project: project.map(str::to_string), project_version: project.map(|_| 2) }
}

#[test]
fn each_version_is_read_by_its_own_files() {
    let schemas = Schemas::from_dir("tests/schemas").expect("the test set loads");
    assert_eq!(schemas.versions(), ["infrensic.dashboard/1", "infrensic.dashboard/2"]);
    let one = small("infrensic.dashboard/1", "title", "name");
    let checked = schemas.check_dashboard(&one, None).unwrap_or_else(|p| panic!("/1 is taken: {p:?}"));
    let bound = request_of(schemas.binding("infrensic.dashboard/1", "app-series").unwrap(), &checked["panels"][0]["queries"][0], &page(None)).unwrap();
    assert!(bound.starts_with("/v1/app/series?name=http_requests_total&fn=rate&"), "{bound}");

    let two = small("infrensic.dashboard/2", "heading", "metric");
    let checked = schemas.check_dashboard(&two, None).unwrap_or_else(|p| panic!("/2 is taken: {p:?}"));
    let bound = request_of(schemas.binding("infrensic.dashboard/2", "app-series").unwrap(), &checked["panels"][0]["queries"][0], &page(None)).unwrap();
    assert!(bound.starts_with("/v1/app/series?name=http_requests_total&fn=rate&"), "/2's metric is the route's name: {bound}");

    let marked = one.replace("infrensic.dashboard/1", "infrensic.dashboard/2");
    let problems = schemas.check_dashboard(&marked, None).unwrap_err();
    assert!(problems.iter().any(|p| p.at == "/") && problems.iter().any(|p| p.at == "/panels/0/queries/0"), "{problems:?}");

    let problems = schemas.check_dashboard(&one.replace("infrensic.dashboard/1", "infrensic.dashboard/3"), None).unwrap_err();
    assert!(has(&problems, "/schema", "infrensic.dashboard/1") && has(&problems, "/schema", "infrensic.dashboard/2"), "{problems:?}");
}

/// The page and server share request-building cases. Times and versions are strings,
/// so that both readers take them exactly.
fn request_cases() -> Value {
    json_of("requests.cases.json")
}

fn page_of(page: &Value, over_time: bool) -> Page {
    let number = |key: &str| page[key].as_str().unwrap_or_else(|| panic!("the page's {key} is a string")).parse::<u64>().unwrap_or_else(|e| panic!("the page's {key}: {e}"));
    Page { from: number("from"), to: number("to"), v: number("v"), k: number("k"), step_s: page["step_s"].as_f64(), over_time, project: page["project"].as_str().map(str::to_string), project_version: Some(number("project_version")) }
}

#[test]
fn every_kind_binds_to_its_route_exactly() {
    let schemas = Schemas::embedded();
    let version = "infrensic.dashboard/1";
    let file = request_cases();
    assert_eq!(page_of(&file["page"], false), page(Some("standin")), "the file's page is the one these cases were written for");
    let bound = |case: &Value, over_time: bool| {
        let kind = case["kind"].as_str().unwrap();
        let mut query = case["query"].clone();
        query["kind"] = json!(kind);
        let binding = schemas.binding(version, kind).unwrap_or_else(|| panic!("{kind} has a binding"));
        request_of(binding, &query, &page_of(&file["page"], over_time))
    };
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 14);
    // Every kind is there, each asked of its own route.
    let kinds: std::collections::BTreeSet<&str> = cases.iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds.len(), 11, "{kinds:?}");
    for case in cases {
        assert_eq!(bound(case, false).unwrap(), case["want"].as_str().unwrap(), "{}", case["kind"]);
    }
    // What a browser's URLSearchParams and this server's encoder both write: a space as +, and
    // ( ) ' ! ~ and é as bytes in hexadecimal, with * left as it is.
    assert!(cases.iter().any(|c| c["kind"] == "app-logs" && c["want"].as_str().unwrap().contains("where=attr.path%3D%2Fa+b%28%C3%A9%29*%27%21%7E")), "the twelfth case");
    // Host metrics carry no project, a trace no range, the map V as at, and workload metrics as members_at.
    let want = |kind: &str| cases.iter().find(|c| c["kind"] == kind).unwrap()["want"].as_str().unwrap();
    assert!(!want("host-metrics").contains("project"), "{}", want("host-metrics"));
    assert!(!want("trace").contains("from="), "{}", want("trace"));
    assert!(want("map").ends_with("&at=1800001800000000000"), "{}", want("map"));
    assert!(want("workload-metrics").ends_with("&members_at=1800001800000000000"), "{}", want("workload-metrics"));
    // Over time, log stats take the step too.
    let over_time = bound(&file["over_time"], true).unwrap();
    assert!(over_time.ends_with(file["over_time"]["ends_with"].as_str().unwrap()), "{over_time}");
    assert!(!bound(&file["over_time"], false).unwrap().contains("step_s"), "and only over time");
    // A variable left in a query is not sent.
    let refused = bound(&file["left"], false).unwrap_err();
    assert!(refused.contains(file["left"]["why"].as_str().unwrap()), "{refused}");
}

#[test]
fn stat_timeseries_and_bars_options_are_checked() {
    let schemas = Schemas::embedded();
    let project = standin();
    let doc = json_of("standin.dashboard.json");
    let check = |text: &str| schemas.check_dashboard(text, Some(&project));
    assert!(check(&example("standin.dashboard.json")).is_ok(), "the example is taken: {:?}", check(&example("standin.dashboard.json")));
    let types: Vec<&str> = doc["panels"].as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!((types[1], types[4], types[5]), ("stat", "timeseries", "bars"), "the panels these cases change");
    assert_eq!((doc["panels"][1]["queries"][0]["fn"].as_str(), doc["panels"][4]["queries"][0]["id"].as_str()), (Some("rate"), Some("by-status")));
    let figure = doc["panels"][1]["options"]["figure"].clone();
    let with = |extra: Value| {
        let mut f = figure.clone();
        f.as_object_mut().unwrap().remove("tone");
        for (k, v) in extra.as_object().unwrap() {
            f[k] = v.clone();
        }
        f
    };
    let small = json!({ "value": { "query": "rate" } });
    let cases: Vec<(&str, Value, &str, &str)> = vec![
        ("/panels/1/options/also", json!([{ "value": { "query": "nope" } }]), "/panels/1/options/also/0/value/query", "names no query of this panel"),
        ("/panels/1/options/also", json!([small, small, small, small]), "/panels/1/options/also", "3"),
        ("/panels/1/options/figure", with(json!({ "tone": "traffic", "slow_above": 1 })), "/panels/1/options/figure", "tone"),
        ("/panels/1/options/figure", with(json!({ "tone": "loud" })), "/panels/1/options/figure/tone", "loud"),
        ("/panels/1/options/figure/per_second", json!(true), "/panels/1/options/figure/value", "per_second divides a count of log lines by the seconds it was counted over: this figure reads a rate"),
        ("/panels/1/options/figure", json!({ "value": { "ratio": ["rate", "rate"] }, "per_second": true }), "/panels/1/options/figure/value", "per_second divides a count of log lines by the seconds it was counted over: this figure reads a ratio"),
        ("/panels/4/options/series", json!([{ "query": "nope" }]), "/panels/4/options/series/0/query", "names no query of this panel"),
        ("/panels/4/options/series", json!([{ "query": "by-status", "state": "purple" }]), "/panels/4/options/series/0/state", "purple"),
        ("/panels/4/options/series", json!([{ "query": "by-status", "field": "cpu_cores" }]), "/panels/4/options/series/0/field", "an app-series answer is one value a series"),
        ("/panels/4/options/series", json!([{ "query": "by-status", "label": "x".repeat(61) }]), "/panels/4/options/series/0/label", "60"),
        ("/panels/4/options/series", json!((0..17).map(|_| json!({ "query": "by-status" })).collect::<Vec<_>>()), "/panels/4/options/series", "16"),
        ("/panels/5/options/slow_above", json!("x"), "/panels/5/options/slow_above", "number"),
        ("/panels/5/options/tone", json!("loud"), "/panels/5/options/tone", "loud"),
        ("/panels/5/options", json!({ "tone": "traffic", "failing_above": 5 }), "/panels/5/options", "tone"),
    ];
    for (pointer, value, at, words) in cases {
        let problems = check(&set(&doc, pointer, value.clone())).expect_err(pointer);
        assert!(has(&problems, at, words), "{pointer} = {value}: no problem at {at} saying {words:?}: {problems:?}");
        bounded(&problems);
    }
    // What each of them is when it is right.
    for (pointer, value) in [
        ("/panels/1/options/also", json!([small, small, small])),
        ("/panels/1/options/figure", with(json!({ "tone": "traffic" }))),
        ("/panels/4/options/series", json!([{ "query": "by-status", "label": "answered", "state": "fine" }])),
        ("/panels/5/options", json!({ "slow_above": 1000, "failing_above": 5000, "limit": 6 })),
        ("/panels/5/options", json!({ "tone": "traffic" })),
    ] {
        let checked = check(&set(&doc, pointer, value.clone()));
        assert!(checked.is_ok(), "{pointer} = {value}: {checked:?}");
    }
    // A series entry reads a field its query answers: a workload's must be named, a log stat's is one asked.
    let workload = json!({ "authority": "host:0123456789abcdef0123456789abcdef", "kind": "Unit", "namespace": "-", "name": "web.service" });
    let with_queries: Value = serde_json::from_str(&set(&doc, "/panels/4/queries", json!([doc["panels"][4]["queries"][0], { "id": "w", "kind": "workload-metrics", "workload": workload }, { "id": "lines", "kind": "log-stats", "agg": ["count", "avg:attr.ms"] }]))).unwrap();
    let series = |entries: Value| check(&set(&with_queries, "/panels/4/options/series", entries));
    assert!(series(json!([{ "query": "w", "field": "cpu_cores" }, { "query": "lines", "field": "avg:attr.ms" }])).is_ok(), "{:?}", series(json!([{ "query": "w", "field": "cpu_cores" }, { "query": "lines", "field": "avg:attr.ms" }])));
    for (entry, words) in [(json!({ "query": "w" }), "names the series it reads with field, such as cpu_cores"), (json!({ "query": "w", "field": "cpu" }), "a workload-metrics answer has no series cpu"), (json!({ "query": "lines", "field": "max:attr.ms" }), "query lines asks no aggregate max:attr.ms")] {
        let problems = series(json!([entry])).expect_err(words);
        assert!(has(&problems, "/panels/4/options/series/0/field", words), "{entry}: {problems:?}");
    }

    // A variable that can be any leaves a condition out, so it is used only where a condition is.
    let any = json!([{ "name": "m", "any": true, "query": { "kind": "label-values", "metric": "standin_http_server_requests_total", "label": "route" } }]);
    let with_any: Value = serde_json::from_str(&set(&doc, "/variables", any)).unwrap();
    let problems = check(&set(&with_any, "/panels/1/queries/0/name", json!("$m"))).expect_err("a metric's name");
    assert!(has(&problems, "/panels/1/queries/0/name", "m can be any, which leaves a condition out: here one value is needed"), "{problems:?}");
    let problems = check(&set(&with_any, "/panels/1/queries/0/by", json!(["label.$m"]))).expect_err("a group's key");
    assert!(has(&problems, "/panels/1/queries/0/by/0", "m can be any, which leaves a condition out"), "{problems:?}");
    for field in ["where", "or"] {
        let used = check(&set(&with_any, &format!("/panels/1/queries/0/{field}"), json!(["label.route=$m"])));
        assert!(used.is_ok(), "any in {field}: {used:?}");
    }
    // Without any, the same variable is one value wherever it is.
    let one: Value = serde_json::from_str(&set(&with_any, "/variables/0/any", json!(false))).unwrap();
    assert!(check(&set(&one, "/panels/1/queries/0/name", json!("$m"))).is_ok());
    let problems = check(&set(&with_any, "/variables/0/any", json!("yes"))).expect_err("any is a flag");
    assert!(problems.iter().any(|p| p.at == "/variables/0/any"), "{problems:?}");
}

/// Each log line opens the panels named by `opens`, as a table row does.
#[test]
fn a_logs_panel_opens_panels_as_a_table_does() {
    let schemas = Schemas::embedded();
    let project = standin();
    let doc = json_of("every-type.dashboard.json");
    let check = |text: &str| schemas.check_dashboard(text, Some(&project));
    let at = doc["panels"].as_array().unwrap().iter().position(|p| p["type"] == "logs").expect("a logs panel");
    let (id, table) = (doc["panels"][at]["id"].as_str().unwrap(), doc["panels"].as_array().unwrap().iter().position(|p| p["type"] == "table").unwrap());
    let opens = format!("/panels/{at}/options/opens");
    for panel in [at, table] {
        let taken = check(&set(&doc, &format!("/panels/{panel}/options/opens"), json!(["request"])));
        assert!(taken.is_ok(), "panel {panel} opens request: {taken:?}");
    }
    for (value, where_, words) in [
        (json!(["nope"]), format!("{opens}/0"), "no panel nope in this dashboard".to_string()),
        (json!([id]), format!("{opens}/0"), "a panel cannot open itself".to_string()),
        (json!((0..17).map(|_| "request").collect::<Vec<_>>()), opens.clone(), "16".to_string()),
        (json!("request"), opens.clone(), "array".to_string()),
    ] {
        let problems = check(&set(&doc, &opens, value.clone())).expect_err(&opens);
        assert!(has(&problems, &where_, &words), "opens = {value}: no problem at {where_} saying {words:?}: {problems:?}");
        bounded(&problems);
    }
}

/// A panel with `"drawer": true` is never on the grid, and something on the grid
/// opens it, however many steps away. Each neighbour of the rule is said at its pointer.
#[test]
fn a_panel_in_the_drawer_is_opened_from_the_grid() {
    let schemas = Schemas::embedded();
    let project = standin();
    let doc = json_of("every-type.dashboard.json");
    let check = |doc: &Value| schemas.check_dashboard(&serde_json::to_string_pretty(doc).unwrap(), Some(&project));
    let index = |id: &str| doc["panels"].as_array().unwrap().iter().position(|p| p["id"] == id).unwrap_or_else(|| panic!("no panel {id}"));
    let (flow, requests, slowest, lines, request, places) = (index("flow"), index("requests"), index("slowest"), index("lines"), index("request"), index("places"));
    assert_eq!((doc["panels"][slowest]["type"].as_str(), doc["panels"][lines]["type"].as_str(), doc["panels"][request]["type"].as_str()), (Some("table"), Some("logs"), Some("trace")));
    let with = |sets: &[(String, Value)]| {
        let mut d = doc.clone();
        for (pointer, value) in sets {
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            d.pointer_mut(parent).unwrap_or_else(|| panic!("no {parent}")).as_object_mut().unwrap().insert(key.into(), value.clone());
        }
        d
    };
    let drawer = |i: usize| (format!("/panels/{i}/drawer"), json!(true));
    let opens = |i: usize, ids: Value| (format!("/panels/{i}/options/opens"), ids);
    let taken = |sets: &[(String, Value)], case: &str| {
        let checked = check(&with(sets));
        assert!(checked.is_ok(), "{case}: {checked:?}");
    };
    let refused = |sets: &[(String, Value)], at: &str, words: &str, case: &str| {
        let problems = check(&with(sets)).expect_err(case);
        assert!(has(&problems, at, words), "{case}: no problem at {at} saying {words:?}: {problems:?}");
        bounded(&problems);
        problems
    };

    // A table's row opens it, a part opens it, a logs panel's line opens it.
    taken(&[drawer(request)], "a trace opened by the slowest requests' rows");
    taken(&[drawer(requests)], "a stat opened by the drawing's part");
    taken(&[drawer(places), opens(lines, json!(["places"]))], "a geo panel opened by a logs panel's line");
    for opener in [slowest, lines] {
        let mut d = with(&[drawer(places), opens(opener, json!(["places"]))]);
        d["panels"][opener].as_object_mut().unwrap().remove("queries");
        let problems = check(&d).expect_err("a panel with no query can never offer a row to open the drawer");
        assert!(has(&problems, &format!("/panels/{places}/drawer"), "nothing opens it"), "{problems:?}");
        d["panels"][opener]["queries"] = json!([]);
        assert!(check(&d).is_err(), "an empty query list gives no row either");
    }
    // Its x and y are not read: written over another panel, or past the columns, it is taken.
    taken(&[drawer(request), (format!("/panels/{request}/grid"), json!({ "x": 0, "y": 0, "w": 12, "h": 6 }))], "a drawer panel written over the drawing");
    taken(&[drawer(request), (format!("/panels/{request}/grid"), json!({ "x": 20, "y": 0, "w": 12, "h": 6 }))], "a drawer panel written past the 24 columns");
    // A grid panel named in an opens stays allowed: it is drawn again beside the board.
    taken(&[opens(slowest, json!(["request", "lines"]))], "a grid panel in a table's opens");
    // false, as no drawer, is on the grid: its place is read.
    taken(&[(format!("/panels/{places}/drawer"), json!(false))], "drawer false");
    refused(&[(format!("/panels/{places}/drawer"), json!(false)), (format!("/panels/{places}/grid"), json!({ "x": 0, "y": 0, "w": 12, "h": 6 }))], &format!("/panels/{places}/grid"), "overlaps panel flow", "drawer false is placed on the grid");
    // A chain: the grid opens a drawer panel that opens another, two steps from the grid.
    taken(&[drawer(lines), drawer(places), opens(slowest, json!(["request", "lines"])), opens(lines, json!(["places"]))], "a drawer panel opened by a drawer panel the grid opens");

    // Nothing opens it.
    refused(&[drawer(places)], &format!("/panels/{places}/drawer"), "panel places is in the drawer and nothing opens it: name it in a part's, a table's or a logs panel's opens", "nothing opens it");
    // Only itself: said at its opens, and at its drawer.
    let own = refused(&[drawer(lines), opens(lines, json!(["lines"]))], &format!("/panels/{lines}/drawer"), "panel lines is in the drawer and nothing opens it", "only itself opens it");
    assert!(has(&own, &format!("/panels/{lines}/options/opens/0"), "a panel cannot open itself"), "{own:?}");
    // Only another drawer panel that nothing opens: both are said, each in its own words.
    let chain = refused(&[drawer(lines), drawer(places), opens(lines, json!(["places"]))], &format!("/panels/{places}/drawer"), "panel places is in the drawer and only panel lines opens it, which is in the drawer and opened from nothing on the grid", "a chain from nowhere");
    assert!(has(&chain, &format!("/panels/{lines}/drawer"), "panel lines is in the drawer and nothing opens it"), "{chain:?}");
    // A loop of two drawer panels, each opening the other, that nothing on the grid reaches.
    let looped = refused(&[drawer(lines), drawer(slowest), opens(lines, json!(["slowest"])), opens(slowest, json!(["request", "lines"]))], &format!("/panels/{lines}/drawer"), "only panel slowest opens it", "a loop");
    assert!(has(&looped, &format!("/panels/{slowest}/drawer"), "only panel lines opens it"), "{looped:?}");
    // A drawer panel named in an opens that is not there.
    refused(&[drawer(request), opens(slowest, json!(["request", "nope"]))], &format!("/panels/{slowest}/options/opens/1"), "no panel nope in this dashboard", "an opens naming no panel");
    // The drawing is the board's own.
    refused(&[drawer(flow)], &format!("/panels/{flow}/drawer"), "a living drawing is the board's own map of the project: it is on the grid, not in the drawer", "a drawing in the drawer");
    refused(&[(format!("/panels/{request}/drawer"), json!("yes"))], &format!("/panels/{request}/drawer"), "boolean", "drawer is true or false");
    // A document without drawer is checked as before: the examples are taken, unchanged.
    assert!(!example("every-type.dashboard.json").contains("\"drawer\""));
    taken(&[], "every-type as it is");
}

/// The ids of a dashboard's panels, in order, and the set of its types.
fn panels_of(doc: &Value) -> (Vec<&str>, std::collections::BTreeSet<&str>) {
    let panels = doc["panels"].as_array().unwrap();
    (panels.iter().map(|p| p["id"].as_str().unwrap()).collect(), panels.iter().map(|p| p["type"].as_str().unwrap()).collect())
}

#[test]
fn the_examples_check_against_their_projects() {
    let schemas = Schemas::embedded();
    let project = |name: &str| schemas.check_project(&example(name)).unwrap_or_else(|p| panic!("{name} is taken: {p:?}"));
    for (dashboard, of) in [("orchard.dashboard.json", "orchard.project.json"), ("standin.dashboard.json", "standin.project.json"), ("every-type.dashboard.json", "standin.project.json")] {
        let checked = schemas.check_dashboard(&example(dashboard), Some(&project(of)));
        assert!(checked.is_ok(), "{dashboard} against {of}: {checked:?}");
    }
    // Both example landings use only the seven types listed here.
    let seven: std::collections::BTreeSet<&str> = ["living-drawing", "stat", "timeseries", "ring", "bars", "health", "geo"].into();
    let orchard = json_of("orchard.dashboard.json");
    let (ids, types) = panels_of(&orchard);
    assert_eq!(ids, ["flow", "requests", "latency", "failed", "parts", "answered", "failures", "slowest", "places", "route-latency", "routes", "people"]);
    assert_eq!(types, seven);
    assert_eq!((orchard["variables"][0]["name"].as_str(), orchard["variables"][0]["any"].as_bool(), orchard["variables"][0].get("default")), (Some("route"), Some(true), None));
    // The five panels that read the route, and no other.
    let reads_route: Vec<&str> = orchard["panels"].as_array().unwrap().iter().filter(|p| p["queries"].to_string().contains("$route")).map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(reads_route, ["requests", "latency", "failed", "answered", "failures"]);
    let standin = json_of("standin.dashboard.json");
    let (ids, types) = panels_of(&standin);
    assert_eq!(ids, ["flow", "requests", "failed", "parts", "answered", "routes", "places"]);
    assert_eq!(types, seven);

    // The lab's project, as the page gate fills it in: its two k3s nodes for @K3S1@ and @K3S2@.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lab/targets/app/orchard.project.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(text.contains("\"@K3S1@\"") && text.contains("\"@K3S2@\""), "the gate's two places are there");
    assert!(schemas.check_project(&text).is_err(), "and not yet producers");
    let filled = text.replace("@K3S1@", "0123456789abcdef0123456789abcdef").replace("@K3S2@", "fedcba9876543210fedcba9876543210");
    let lab = schemas.check_project(&filled).unwrap_or_else(|p| panic!("the lab's project is taken: {p:?}"));
    assert_eq!(lab.parts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["backend", "frontend", "importer", "people"]);
    let checked = schemas.check_dashboard(&example("orchard.dashboard.json"), Some(&lab));
    assert!(checked.is_ok(), "the landing against the lab's project: {checked:?}");
}

/// Each kind's example with the seed's IDs, asked of the seeded store through its binding.
async fn every_kind_answers<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = common::seeded(&*store, tenant).await;
    let schemas = Schemas::embedded();
    let version = "infrensic.dashboard/1";
    let page = Page { from: seed.from, to: seed.to, v: seed.v, k: u64::MAX, step_s: Some(60.0), over_time: false, project: None, project_version: None };
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let answer = async |kind: &str| -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../schema/dashboard/1/queries/{kind}.schema.json"));
        let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut query = file["examples"][0].clone();
        // The seed's IDs for the example's.
        match kind {
            "trace" => query["trace_id"] = json!(seed.trace_id),
            "host-metrics" => query["host"] = json!(seed.host.to_string()),
            "workload-metrics" => query["workload"] = json!({ "authority": format!("host:{}", seed.host), "kind": "K8s", "namespace": "shop", "name": "backend" }),
            _ => {}
        }
        let uri = request_of(schemas.binding(version, kind).unwrap(), &query, &page).unwrap();
        let r = app.clone().oneshot(Request::get(&uri).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
        let status = r.status();
        let a: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
        assert_eq!(status, StatusCode::OK, "{kind}: {uri}: {a}");
        a
    };
    let a = answer("app-series").await;
    let rates: Vec<f64> = a["series"][0]["values"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
    assert!(!rates.is_empty() && rates.iter().all(|r| (r - 0.1).abs() < 1e-9), "6 a minute: {a}");
    assert_eq!(answer("app-logs").await["lines"].as_array().unwrap().len(), 7);
    let a = answer("log-stats").await;
    assert_eq!((a["groups"][0]["by"]["attr.route"].as_str(), a["groups"][0]["values"]["count"].as_u64()), (Some("/a"), Some(7)), "{a}");
    let a = answer("log-values").await;
    assert_eq!(a["values"], json!([{ "value": "/a", "count": 7 }]), "{a}");
    let a = answer("traces").await;
    assert_eq!((a["traces"].as_array().unwrap().len(), a["traces"][0]["spans"].as_u64()), (1, Some(2)), "{a}");
    assert_eq!(answer("trace").await["spans"].as_array().unwrap().len(), 2);
    let a = answer("workload-metrics").await;
    assert_eq!((a["workload"]["name"].as_str(), a["members_at"].as_u64()), (Some("backend"), Some(seed.v)), "{a}");
    assert_eq!(a["charts"].as_array().unwrap().iter().map(|c| c["label"].as_str().unwrap()).collect::<Vec<_>>(), [seed.first_pod_slice.as_str()], "backend-1 at V, not backend-2: {a}");
    let a = answer("host-metrics").await;
    assert!(a["series"]["cpu_busy_cores"].as_array().unwrap().iter().any(|p| p["value"].as_f64().is_some_and(|b| (b - 0.8).abs() < 1e-9)), "{a}");
    let a = answer("map").await;
    assert!(a["graph"]["workloads"].as_array().unwrap().iter().any(|w| w["key"]["name"] == "backend"), "{a}");
    let a = answer("sources").await;
    assert_eq!(a["sources"].as_array().unwrap().len(), 1, "{a}");
    assert_eq!(a["sources"][0]["tie"]["Tied"]["workload"]["name"], "backend", "{a}");
    let a = answer("label-values").await;
    assert_eq!(a["values"], json!([{ "value": "/a", "streams": 1 }]), "{a}");
}

#[tokio::test]
async fn every_kind_answers_its_seeded_question() {
    every_kind_answers(Arc::new(MemoryStore::default()), "t-seeded").await;
}

#[tokio::test]
async fn sql_every_kind_answers_its_seeded_question() {
    let Some(store) = common::sql_store().await else { return };
    every_kind_answers(Arc::new(store), &format!("t-seeded-{}", infr_server::store::query_id())).await;
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let r = app.clone().oneshot(request).await.unwrap();
    let status = r.status();
    (status, serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_route_refuses_what_its_reader_refuses() {
    let app = infr_server::api::router(Arc::new(MemoryStore::default()), "t-reader".into(), "t".into());
    let (status, a) = call(&app, Request::get("/v1/app/series?name=x&from=0&to=60000000000&step_s=60&where=attr.price%3D5").header("authorization", "Bearer t").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{a}");
    assert!(a["error"].as_str().unwrap().contains("on metric points, a condition reads label., resource."), "{a}");
}

#[tokio::test]
async fn the_schemas_are_published_and_checked() {
    let app = infr_server::api::router(Arc::new(MemoryStore::default()), "t-published".into(), "t".into());
    let get = |uri: &str| Request::get(uri).header("authorization", "Bearer t").body(Body::empty()).unwrap();
    let (status, versions) = call(&app, get("/v1/schema/versions")).await;
    assert_eq!((status, versions), (StatusCode::OK, json!(["infrensic.dashboard/1", "infrensic.project/1"])));
    let (_, panels) = call(&app, get("/v1/schema/panels")).await;
    assert_eq!(panels.as_object().unwrap().len(), 12, "{panels}");
    let (_, queries) = call(&app, get("/v1/schema/queries")).await;
    assert_eq!(queries.as_object().unwrap().len(), 11, "{queries}");
    assert!(queries.as_object().unwrap().values().all(|q| q["x-binding"]["route"].is_string()), "each kind with its binding");
    let (status, dashboard) = call(&app, get("/v1/schema/dashboard")).await;
    assert_eq!((status, dashboard["$schema"].as_str()), (StatusCode::OK, Some("https://json-schema.org/draft/2020-12/schema")));
    assert_eq!(call(&app, get("/v1/schema/project?version=infrensic.project/1")).await.0, StatusCode::OK);

    let post = |uri: &str, body: String, token: bool| {
        let r = Request::post(uri);
        let r = if token { r.header("authorization", "Bearer t") } else { r };
        r.body(Body::from(body)).unwrap()
    };
    let (status, a) = call(&app, post("/v1/check/dashboard", example("every-type.dashboard.json"), true)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{a}");
    assert!(a["problems"].as_array().unwrap().iter().any(|p| p["why"].as_str().unwrap().contains("it names parts, so check it with ?project=NAME")), "{a}");
    let (status, a) = call(&app, post("/v1/check/dashboard", small("infrensic.dashboard/1", "title", "name"), true)).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(call(&app, post("/v1/check/project", example("standin.project.json"), true)).await.0, StatusCode::OK);
    assert_eq!(call(&app, post("/v1/check/dashboard", small("infrensic.dashboard/1", "title", "name"), false)).await.0, StatusCode::UNAUTHORIZED);
}

/// The server is built with every family of schema, each with its first version: a build that
/// found no schema directory must fail, never give a server that refuses every document.
#[test]
fn the_embedded_schemas_hold_every_family() {
    let schemas = infr_server::schema::Schemas::embedded();
    for (family, first) in [("dashboard", "infrensic.dashboard/1"), ("project", "infrensic.project/1")] {
        let versions = schemas.versions();
        assert!(versions.iter().any(|v| v == first), "{family}: {versions:?}");
    }
}

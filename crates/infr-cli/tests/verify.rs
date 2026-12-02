//! `infr dashboard verify`: every case of `figures.cases.json` through its reader; a board
//! of the seeded server's data, every panel answered; a variable chosen by address, default, any
//! and none; and, on canned answers, a panel refused, cut, empty, waiting, stopped, partial and
//! not judged, each in words, with status 1.

mod common;

use std::collections::BTreeMap;

use common::*;
use infr_cli::verify::{self, Answered};
use infr_server::figures::{Reading, State};
use infr_server::otlp::Signal;
use serde_json::{Value, json};

// ---- The reader, case by case. ----

#[test]
fn every_figure_case_reads_through_verifys_reader() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples/figures.cases.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(cases.len() >= 32, "{}", cases.len());
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let answers: BTreeMap<String, Answered> = case["answers"].as_object().unwrap().iter().map(|(id, a)| (id.clone(), Answered::Answer { kind: a["kind"].as_str().unwrap().into(), func: a["fn"].as_str().map(str::to_string), json: a["json"].clone() })).collect();
        let v = case["v"].as_u64().unwrap();
        let got = match case["does"].as_str().unwrap() {
            "read" => verify::read_figure(&case["figure"], None, &answers, v),
            "share" => verify::read_figure(&case["figure"], Some(&case["of"]), &answers, v),
            "health" => {
                let readings: Vec<Reading> = serde_json::from_value(case["readings"].clone()).unwrap();
                Reading { value: None, state: verify::tile_health(&readings, case["workload"].as_str()), incomplete: false, why: None }
            }
            other => panic!("{name}: does {other}"),
        };
        let expect = &case["expect"];
        match expect["value"].as_f64() {
            Some(want) => assert!(got.value.is_some_and(|g| (g - want).abs() <= 1e-9), "{name}: {got:?}"),
            None => assert_eq!(got.value, None, "{name}: {got:?}"),
        }
        let state: State = serde_json::from_value(expect["state"].clone()).unwrap();
        assert_eq!((got.state, got.incomplete), (state, expect["incomplete"].as_bool().unwrap()), "{name}: {got:?}");
        match expect["why"].as_str() {
            Some(words) => assert!(got.why.as_deref().is_some_and(|w| w.contains(words)), "{name}: {:?} does not hold {words:?}", got.why),
            None => assert_eq!(got.why, None, "{name}"),
        }
    }
}

// A panel reports values only when the page draws them.
// `schema/examples/panels.cases.json` holds each case with what the page draws of it (its
// `data-values`), and `ui/tests/panelcases.spec.ts` holds the page to the same file.
#[test]
fn every_panel_case_is_judged_as_the_page_draws_it() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples/panels.cases.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(cases.len() >= 14, "{}", cases.len());
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let panel = &case["panel"];
        let answers: BTreeMap<String, Answered> = case["answers"].as_object().unwrap().iter().map(|(id, json)| {
            let q = panel["queries"].as_array().unwrap().iter().find(|q| q["id"] == id.as_str()).unwrap_or_else(|| panic!("{name}: no query {id}"));
            (id.clone(), Answered::Answer { kind: q["kind"].as_str().unwrap().into(), func: q["fn"].as_str().map(str::to_string), json: json.clone() })
        }).collect();
        let got = verify::judge_panel(panel, &answers, case["v"].as_u64().unwrap());
        assert_eq!(got["state"], case["verify"], "{name}: {got}");
        let words = case["words"].as_str().unwrap();
        assert!(got["words"].as_str().unwrap().contains(words), "{name}: {} does not hold {words:?}", got["words"]);
        // Answered only where the page draws a value; never where it draws none.
        let page = case["page"]["values"].as_u64().unwrap();
        assert!(got["state"] != "answered" || page > 0, "{name}: answered, and the page draws nothing");
        assert!(page > 0 || got["state"] != "answered", "{name}");
        assert_eq!(got["drawn"].as_u64().unwrap() > 0, page > 0, "{name}: drawn {} where the page draws {page}", got["drawn"]);
    }
}

#[test]
fn a_figure_whose_query_has_no_answer_says_that_requests_words() {
    let answers = BTreeMap::from([("a".to_string(), Answered::Refused("refused (400): no metric x".into())), ("b".to_string(), Answered::Waiting("choose a value for route: this panel reads $route".into()))]);
    let refused = verify::read_figure(&json!({ "value": { "query": "a" } }), None, &answers, 1);
    assert_eq!((refused.value, refused.incomplete, refused.why.as_deref()), (None, true, Some("refused (400): no metric x")));
    let waiting = verify::read_figure(&json!({ "value": { "ratio": ["x", "b"] } }), None, &answers, 1);
    assert_eq!((waiting.incomplete, waiting.why.as_deref()), (false, Some("choose a value for route: this panel reads $route")));
}

// ---- A board of the seeded server's data. ----

/// The server's seeds, with `p`'s web counter of route and status, as `tests/discover.rs` seeds it.
fn seeded() -> (Server, seed::ProjectsSeed) {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    let t = |secs: u64| seed.from + secs * 1_000_000_000;
    let web = [("service.name", "web"), ("k8s.namespace.name", "lab")];
    let rising = |per: f64| (0..=8).map(|i| (t(40 + i * 20), i as f64 * per)).collect::<Vec<_>>();
    s.run(async {
        for (route, status, per) in [("/a", "200", 10.0), ("/a", "500", 2.0), ("/healthz", "200", 5.0)] {
            seed::send(&*s.store, &seed.p_web, Signal::Metrics, seed::counter_request(&web, "http_server_requests_total", &[("route", route), ("status_code", status)], t(30), &rising(per))).await;
        }
    });
    (s, seed)
}

/// Writes a dashboard as a person does: `PUT` with `If-None-Match: *`.
fn put(s: &Server, project: &str, slug: &str, doc: &Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut answer = agent
        .put(&format!("{}/v1/projects/{project}/dashboards/{slug}", s.url))
        .header("authorization", &format!("Bearer {}", s.token()))
        .header("if-none-match", "*")
        .header("content-type", "application/json")
        .send(doc.to_string())
        .unwrap();
    let status = answer.status().as_u16();
    assert_eq!(status, 201, "{}", answer.body_mut().read_to_string().unwrap());
}

fn panel(id: &str, kind: &str, y: u64, options: Value, queries: Value) -> Value {
    let mut p = json!({ "id": id, "type": kind, "title": id, "grid": { "x": 0, "y": y * 4, "w": 24, "h": 4 }, "queries": queries });
    if !options.is_null() {
        p["options"] = options;
    }
    p
}

const RATE: &str = "http_server_requests_total";

fn rate(id: &str, more: &[&str]) -> Value {
    let mut wheres = vec!["label.route!~/healthz".to_string()];
    wheres.extend(more.iter().map(|m| m.to_string()));
    json!({ "id": id, "kind": "app-series", "name": RATE, "fn": "rate", "part": "web", "window_s": 60, "where": wheres })
}

fn board(seed: &seed::ProjectsSeed) -> Value {
    let figure = json!({ "value": { "query": "rate" }, "unit": "req/s" });
    json!({ "schema": "infrensic.dashboard/1", "title": "Board", "project": "p", "panels": [
        panel("requests", "stat", 0, json!({ "figure": figure, "area": { "query": "rate" } }), json!([rate("rate", &[])])),
        panel("failed", "ring", 1, json!({ "figure": { "value": { "ratio": ["failed", "rate"] }, "unit": "%", "failing_above": 0.5 }, "of": 1 }), json!([rate("failed", &["label.status_code=~5.."]), rate("rate", &[])])),
        panel("flow", "living-drawing", 2, json!({ "parts": [{ "part": "web", "x": 0, "y": 0, "figures": [figure] }, { "part": "stage", "x": 300, "y": 0 }], "edges": [{ "from_part": "stage", "to_part": "web", "rate": figure }] }), json!([rate("rate", &[])])),
        panel("parts", "health", 3, json!({ "tiles": [{ "part": "web", "figures": [figure] }] }), json!([rate("rate", &[])])),
        panel("answered", "timeseries", 4, json!({ "unit": "req/s" }), json!([{ "id": "by-status", "kind": "app-series", "name": RATE, "fn": "rate", "part": "web", "window_s": 60, "by": ["label.status_code"] }])),
        panel("routes", "bars", 5, json!({ "limit": 6 }), json!([{ "id": "by-route", "kind": "log-stats", "part": "web", "by": ["attr.route"], "agg": ["count"], "sort": "count:desc", "limit": 20 }])),
        panel("slowest", "table", 6, Value::Null, json!([{ "id": "slow", "kind": "traces", "part": "web", "order": "duration", "limit": 20 }])),
        panel("newest", "logs", 7, Value::Null, json!([{ "id": "lines", "kind": "app-logs", "part": "web", "limit": 50 }])),
        panel("one", "trace", 8, Value::Null, json!([{ "id": "spans", "kind": "trace", "trace_id": seed.web_trace }])),
    ] })
}

fn window(seed: &seed::ProjectsSeed) -> [String; 2] {
    [seed.from.to_string(), (seed.from + 190_000_000_000).to_string()]
}

#[test]
fn a_board_of_the_seeds_every_panel_answered() {
    let (s, seed) = seeded();
    put(&s, "p", "board", &board(&seed));
    let [from, to] = window(&seed);
    let ran = s.infr(&["dashboard", "verify", "p", "board", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    let text = ran.stdout;
    assert!(text.starts_with("board of p, version 1, at project version 1: from 2027-01-15 08:00:00 UTC to 2027-01-15 08:03:10 UTC, V 2027-01-15 08:03:10 UTC, K "), "{text}");
    for (id, kind, words) in [
        ("requests", "stat", "0.6 req/s"),
        ("failed", "ring", "16.67%, fine"),
        ("flow", "living-drawing", "web 0.6 req/s; stage>web 0.6 req/s"),
        ("parts", "health", "tiles: web fine; web 0.6 req/s"),
        ("answered", "timeseries", "2 lines; at V: label.status_code=200 0.75 req/s, label.status_code=500 0.1 req/s"),
        ("routes", "bars", "1 bar: attr.route=/a 7"),
        ("slowest", "table", "1 row of query slow"),
        ("newest", "logs", "7 lines, the newest at "),
        ("one", "trace", "2 spans of trace "),
    ] {
        let line = text.lines().find(|l| l.starts_with(&format!("{id} "))).unwrap_or_else(|| panic!("no line for {id}: {text}"));
        let cols: Vec<&str> = line.split("  ").filter(|c| !c.is_empty()).map(str::trim).collect();
        assert_eq!(&cols[1..3], &[kind, "answered"], "{line}");
        assert!(cols[3].starts_with(words), "{id}: {line}\n{text}");
    }
    assert!(text.ends_with("\n9 panels: 9 answered\n"), "{text}");
    // As JSON: each figure named as the page's readout names it, and each request.
    let v = s.infr(&["dashboard", "verify", "p", "board", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!(v["ok"], true);
    let panels = v["panels"].as_array().unwrap();
    let figures = |id: &str| panels.iter().find(|p| p["id"] == id).unwrap()["figures"].clone();
    assert!((figures("requests")["requests/figure"]["value"].as_f64().unwrap() - 0.6).abs() < 1e-9);
    assert_eq!(figures("failed")["failed/figure"]["state"], "fine");
    assert!(figures("flow").get("flow/web/0").is_some() && figures("flow").get("flow/stage>web/rate").is_some(), "{}", figures("flow"));
    assert_eq!(figures("parts")["parts/web"]["state"], "fine");
    let flow = panels.iter().find(|p| p["id"] == "flow").unwrap();
    assert_eq!(flow["queries"][0]["id"], "@map", "a living drawing asks the map at V first, as the page does");
    assert!(flow["queries"][0]["request"].as_str().unwrap().starts_with("/v1/graph?lookback_s=300&k="));
    // The stat draws an area, so it is asked over time: with the step; a ring is not.
    let request = |id: &str| panels.iter().find(|p| p["id"] == id).unwrap()["queries"][0]["request"].as_str().unwrap().to_string();
    assert!(request("requests").contains("&step_s=1"), "{}", request("requests"));
    assert!(request("routes").starts_with("/v1/app/logs/stats?") && !request("routes").contains("step_s"), "{}", request("routes"));
}

// ---- Variables. ----

fn with_route(variable: Value) -> Value {
    json!({ "schema": "infrensic.dashboard/1", "title": "Vars", "project": "p",
        "variables": [variable],
        "panels": [panel("requests", "stat", 0, json!({ "figure": { "value": { "query": "rate" }, "unit": "req/s" } }), json!([rate("rate", &["label.route=$route"])]))] })
}

fn route_var(more: Value) -> Value {
    let mut v = json!({ "name": "route", "query": { "kind": "label-values", "metric": RATE, "label": "route", "part": "web" } });
    for (k, x) in more.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

#[test]
fn a_variable_chosen_by_address_default_any_and_none() {
    let (s, seed) = seeded();
    put(&s, "p", "none", &with_route(route_var(json!({}))));
    put(&s, "p", "default", &with_route(route_var(json!({ "default": "/a", "any": true }))));
    let [from, to] = window(&seed);
    // None: the panel waits, as the page's does, and the first of the list is said.
    let ran = s.infr(&["dashboard", "verify", "p", "none", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("\nvariable route has no value, so the panels that read it wait, as the page's do: it has no default, and may not be any; the first of its list is /a: --var route=/a\n"), "{}", ran.stdout);
    assert!(ran.stdout.contains("requests  stat  waiting  query rate: choose a value for route: this panel reads $route\n"), "{}", ran.stdout);
    assert!(ran.stdout.ends_with("\n1 panel: 1 waiting\n"), "{}", ran.stdout);
    let given = s.infr(&["dashboard", "verify", "p", "none", "--from", &from, "--to", &to, "--var", "route=/a"]);
    assert_eq!(given.status, 0, "{}", given.stdout);
    assert!(given.stdout.contains("\nvariable route is /a: as --var gives it\n"), "{}", given.stdout);
    // By the address.
    let at = format!("?view=board&project=p&dash=none&pv=1&from={from}&to={to}&k=999999&var.route=%2Fa");
    let held = s.infr(&["dashboard", "verify", "p", "none", "--at", &at, "--json"]);
    assert_eq!(held.status, 0, "{}", held.stdout);
    let v = held.json();
    assert_eq!(v["variables"][0], json!({ "name": "route", "value": "/a", "any": false, "by": "as the address gives it", "first": null }));
    assert!(v["panels"][0]["queries"][0]["request"].as_str().unwrap().contains("where=label.route%3D%2Fa"), "{}", v["panels"][0]["queries"][0]["request"]);
    // The default.
    let d = s.infr(&["dashboard", "verify", "p", "default", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!((d["variables"][0]["value"].as_str(), d["variables"][0]["by"].as_str()), (Some("/a"), Some("its default")));
    // Any, as the address says: the condition that names it is left out of the question.
    let any = format!("?project=p&dash=default&pv=1&from={from}&to={to}&k=999999&any=route");
    let a = s.infr(&["dashboard", "verify", "p", "default", "--at", &any, "--json"]);
    assert_eq!(a.status, 0, "{}", a.stdout);
    let a = a.json();
    assert_eq!(a["variables"][0]["any"], true);
    let request = a["panels"][0]["queries"][0]["request"].as_str().unwrap();
    assert!(request.contains("where=label.route%21%7E%2Fhealthz") && !request.contains("label.route%3D"), "{request}");
    // A variable the dashboard does not have, and an address of another dashboard.
    let nope = s.infr(&["dashboard", "verify", "p", "none", "--var", "zone=a"]);
    assert_eq!((nope.status, nope.stderr.as_str()), (2, "infr: the dashboard none has no variable zone: its variables are route\n"));
    let other = s.infr(&["dashboard", "verify", "p", "default", "--at", &at]);
    assert_eq!((other.status, other.stderr.as_str()), (2, "infr: the address is of the dashboard none, not default: give its slug, or an address of default\n"));
}

// ---- The drawer. ----

#[test]
fn a_drawer_panel_waiting_for_what_opens_it_is_said_and_not_failed() {
    let (s, seed) = seeded();
    let trace = json!({ "name": "trace", "title": "Request", "query": { "kind": "log-values", "field": "trace_id", "part": "web" } });
    let mut table = panel("slowest", "table", 0, json!({ "opens": ["request"] }), json!([{ "id": "slow", "kind": "traces", "part": "web", "order": "duration", "limit": 20 }]));
    table["title"] = json!("Slowest requests");
    let mut request = panel("request", "trace", 0, Value::Null, json!([{ "id": "spans", "kind": "trace", "trace_id": "$trace" }]));
    request["drawer"] = json!(true);
    put(&s, "p", "drawer", &json!({ "schema": "infrensic.dashboard/1", "title": "Drawer", "project": "p", "variables": [trace], "panels": [table, request] }));
    let [from, to] = window(&seed);
    // The request waits for a row's trace, as the page's drawer does until a row opens it.
    let ran = s.infr(&["dashboard", "verify", "p", "drawer", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("request  trace  waiting   in the drawer, until what opens it gives the value: query spans: choose a value for trace: this panel reads $trace\n"), "{}", ran.stdout);
    assert!(ran.stdout.ends_with("\n2 panels: 1 answered, 1 waiting\n"), "{}", ran.stdout);
    let v = s.infr(&["dashboard", "verify", "p", "drawer", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!((v["ok"].as_bool(), v["panels"][1]["drawer"].as_bool(), v["panels"][0].get("drawer")), (Some(true), Some(true), None));
    // Given the row's value, it is asked and drawn as when a row opens it.
    let given = s.infr(&["dashboard", "verify", "p", "drawer", "--from", &from, "--to", &to, "--var", &format!("trace={}", seed.web_trace)]);
    assert_eq!(given.status, 0, "{}", given.stdout);
    assert!(given.stdout.contains("request  trace  answered  2 spans of trace "), "{}", given.stdout);
    // Anything else of a drawer panel fails as on the grid: lines that match nothing are empty.
    let mut lines = panel("lines", "logs", 0, Value::Null, json!([{ "id": "lines", "kind": "app-logs", "part": "web", "text": "no line holds these words", "limit": 50 }]));
    lines["drawer"] = json!(true);
    let mut table = panel("newest", "table", 0, json!({ "opens": ["lines"] }), json!([{ "id": "slow", "kind": "traces", "part": "web", "order": "duration", "limit": 20 }]));
    table["title"] = json!("Newest");
    put(&s, "p", "empty-drawer", &json!({ "schema": "infrensic.dashboard/1", "title": "Empty", "project": "p", "panels": [table, lines] }));
    let empty = s.infr(&["dashboard", "verify", "p", "empty-drawer", "--from", &from, "--to", &to]);
    assert_eq!(empty.status, 1, "{}", empty.stdout);
    assert!(empty.stdout.contains("lines   logs   empty     no line in the range\n"), "{}", empty.stdout);
}

// ---- Canned answers: each state but answered. ----

const FROM: u64 = 1_800_000_000_000_000_000;
const TO: u64 = FROM + 3_600_000_000_000;

fn series(values: Value, refused: Value) -> Value {
    json!({ "k": 7, "from": FROM, "to": TO, "step_s": 15.0, "steps": [TO - 15_000_000_000, TO], "series": values, "refused": refused, "ties": [] })
}

fn stat(id: &str, y: u64, name: &str, also: Option<&str>) -> Value {
    let mut options = json!({ "figure": { "value": { "query": "a" }, "unit": "req/s" } });
    let mut queries = vec![json!({ "id": "a", "kind": "app-series", "name": name, "fn": "rate" })];
    if let Some(other) = also {
        options["also"] = json!([{ "value": { "query": "b" } }]);
        queries.push(json!({ "id": "b", "kind": "app-series", "name": other, "fn": "rate" }));
    }
    panel(id, "stat", y, options, json!(queries))
}

fn states_board() -> Value {
    json!({ "schema": "infrensic.dashboard/1", "title": "States", "project": "x",
        "variables": [{ "name": "route", "query": { "kind": "label-values", "metric": "fine", "label": "route" } }],
        "panels": [
            stat("refused", 0, "refused", None),
            panel("cut", "timeseries", 1, json!({}), json!([{ "id": "a", "kind": "app-series", "name": "cut", "fn": "rate" }])),
            panel("empty", "timeseries", 2, json!({}), json!([{ "id": "a", "kind": "app-series", "name": "empty", "fn": "rate" }])),
            panel("waiting", "stat", 3, json!({ "figure": { "value": { "query": "a" } } }), json!([{ "id": "a", "kind": "app-series", "name": "fine", "where": ["label.route=$route"] }])),
            stat("checked", 4, "fine", None),
            panel("markup", "html", 5, json!({ "html": "<p>x</p>" }), json!([{ "id": "a", "kind": "app-series", "name": "fine" }])),
            stat("fine", 6, "fine", None),
            stat("partial", 7, "fine", Some("empty")),
            panel("wrong", "bars", 8, json!({}), json!([{ "id": "t", "kind": "trace", "trace_id": "0".repeat(32) }])),
            panel("pie", "pie", 9, json!({}), json!([])),
            panel("slow", "bars", 10, json!({ "unit": "ms" }), json!([{ "id": "s", "kind": "log-stats", "by": ["attr.route"], "agg": ["count", "quantile:attr.ms:0.95"], "sort": "quantile:attr.ms:0.95:desc", "limit": 20 }])),
        ] })
}

/// `/v1/now` of project x: the end of the server's log is K `end`.
fn now(end: u64) -> Canned {
    Canned::json("GET", "/v1/now", 200, json!({ "v": TO, "k": end, "project": { "name": "x", "version": 1 } }))
}

fn states_server() -> CannedServer {
    let queries = serde_json::to_value(infr_server::schema::Schemas::embedded().queries(Some("infrensic.dashboard/1")).unwrap()).unwrap();
    let mut dashboard = Canned::json("GET", "/v1/projects/x/dashboards/states", 200, states_board());
    dashboard.headers.push(("etag", "\"1\"".into()));
    canned(vec![
        dashboard,
        now(7),
        Canned::json("GET", "/v1/schema/queries", 200, queries),
        Canned::json("POST", "/v1/check/dashboard", 422, json!({ "error": "the dashboard is not taken: 1 problem, each said at its JSON pointer", "problems": [{ "at": "/panels/4/queries/0/fn", "why": "a figure cannot read fn rates" }] })),
        Canned::json("GET", "/v1/app/series?name=refused", 400, json!({ "error": "name is a metric's name, and this one has none" })),
        Canned::json("GET", "/v1/app/series?name=cut", 200, series(json!([{ "labels": {}, "values": [1.0, 2.0] }]), json!([{ "why": "more than 1,000 streams" }]))),
        Canned::json("GET", "/v1/app/series?name=empty", 200, series(json!([]), json!([]))),
        Canned::json("GET", "/v1/app/series?name=fine", 200, series(json!([{ "labels": {}, "values": [1.0, 2.0] }]), json!([]))),
        Canned::json("GET", "/v1/app/metrics/values", 200, json!({ "values": [{ "value": "/api/orders", "streams": 2 }], "truncated": false })),
        Canned::json("GET", "/v1/app/logs/stats", 200, json!({ "k": 7, "from": FROM, "to": TO, "step_s": null, "steps": [FROM], "aggs": ["count", "quantile:attr.ms:0.95"], "groups": [{ "by": { "attr.route": "/a" }, "values": { "count": 9, "quantile:attr.ms:0.95": 40.0 }, "left_out": { "quantile:attr.ms:0.95": 3 } }], "truncated": true, "ties": [] })),
    ])
}

#[test]
fn each_state_but_answered_is_said_in_words_with_status_1() {
    let server = states_server();
    let s = Server::start();
    let file = s.token_file.display().to_string();
    let at = format!("?project=x&dash=states&pv=1&dv=1&from={FROM}&to={TO}&k=7");
    let run = |json: bool| {
        let mut args = vec!["dashboard", "verify", "x", "states", "--at", &at];
        if json {
            args.push("--json");
        }
        s.infr_bare(&args, &[("INFR_URL", &server.url), ("INFR_TOKEN_FILE", &file)], None)
    };
    let ran = run(false);
    assert_eq!(ran.status, 1, "{}{}", ran.stdout, ran.stderr);
    let text = ran.stdout;
    let line = |id: &str| text.lines().find(|l| l.starts_with(&format!("{id} "))).unwrap_or_else(|| panic!("no line for {id}: {text}")).split("  ").filter(|c| !c.is_empty()).map(str::trim).collect::<Vec<_>>();
    assert_eq!(line("refused")[2..], ["refused", "query a: refused (400): name is a metric's name, and this one has none"]);
    assert_eq!(line("cut")[2..], ["cut", "1 line; at V: a no value (a stream of the answer was refused: more than 1,000 streams); query a: a stream of the answer was refused: more than 1,000 streams"]);
    assert_eq!(line("empty")[2..], ["empty", "no line: nothing its queries name came back in the range"]);
    assert_eq!(line("waiting")[2..], ["waiting", "query a: choose a value for route: this panel reads $route"]);
    assert_eq!(line("checked")[2..], ["refused", "query a: the check: a figure cannot read fn rates"]);
    assert_eq!(line("markup")[2..], ["unjudged", "an html panel draws its own markup from its answers, which infr does not judge: 1 query of its 1 answered"]);
    assert_eq!(line("fine")[2..], ["answered", "2 req/s"]);
    assert_eq!(line("partial")[2..], ["partial", "2 req/s; also no value (no series in the answer)"]);
    assert_eq!(line("wrong")[2..], ["refused", "query t: a bars panel draws app-series and log-stats queries; query t is a trace query"]);
    assert_eq!(line("pie")[2..], ["unjudged", "infr does not know how to judge a panel of type pie"]);
    assert!(text.contains("\nvariable route has no value, so the panels that read it wait, as the page's do: it has no default, and may not be any; the first of its list is /api/orders: --var route=/api/orders\n"), "{text}");
    // A list cut at its own limit, with lines left out of its aggregate, is drawn, and both said.
    assert_eq!(line("slow")[2..], ["answered", "1 bar: attr.route=/a 40 ms; query s: the first 20 groups, as the query asks: more were found; query s: 3 lines left out of quantile:attr.ms:0.95: their field was not a number, so it is of fewer lines"]);
    assert!(text.ends_with("\n11 panels: 2 answered, 1 partial, 1 cut, 1 empty, 1 waiting, 3 refused, 2 unjudged\n"), "{text}");
    // The same with --json, and the same status: the answer, not a refusal.
    let v = run(true);
    assert_eq!(v.status, 1);
    let v = v.json();
    assert_eq!(v["ok"], false);
    assert_eq!(v["count"]["refused"], 3);
    let refused = &v["panels"][0];
    assert_eq!(refused["figures"]["refused/figure"], json!({ "label": null, "unit": "req/s", "value": null, "state": "unknown", "incomplete": true, "why": "refused (400): name is a metric's name, and this one has none" }));
    assert_eq!(v["panels"][4]["queries"][0]["status"], "stopped", "a query the check stops is not asked");
    assert_eq!(v["panels"][4]["queries"][0]["request"], Value::Null);
    // The check's problem was the panel's: nothing is said against the document beyond the panels.
    assert_eq!(v["problems"], json!([]));
    // Nothing was asked of the stopped query, nor of the bars' trace.
    let seen = server.seen.lock().unwrap();
    assert!(!seen.iter().any(|r| r.path.starts_with("/v1/app/traces/")), "the bars' trace query was asked");
    assert_eq!(seen.iter().filter(|r| r.path.starts_with("/v1/app/series?name=fine&fn=rate")).count(), 2, "each request once a run, of two: {:?}", seen.iter().map(|r| r.path.clone()).collect::<Vec<_>>());
}

/// The lab landing's figures the kept hour's `want.json` holds, by the names
/// `lab/tests/board_expect.mjs` gives them, and its edges with `/rate`.
const WANTED: [&str; 10] = ["flow/people/0", "people/figure", "flow/frontend/0", "flow/frontend/1", "flow/backend/0", "failed/figure", "flow/backend/1", "flow/importer/0", "flow/people>frontend/rate", "flow/people>backend/rate"];

#[test]
fn the_lab_landing_is_judged_whole_and_its_figures_named_as_the_hours_want() {
    let s = Server::start();
    let app = infr_server::api::router(std::sync::Arc::clone(&s.store), TENANT.into(), "t".into());
    s.run(seed::make_project(&app, include_str!("../../../schema/examples/orchard.project.json")));
    let landing: Value = serde_json::from_str(include_str!("../../../schema/examples/orchard.dashboard.json")).unwrap();
    put(&s, "orchard", "lab", &landing);
    let ran = s.infr(&["dashboard", "verify", "orchard", "lab", "--from", &FROM.to_string(), "--to", &TO.to_string(), "--json"]);
    // Nothing was sent, so nothing is drawn: said, never a zero, and status 1.
    assert_eq!(ran.status, 1, "{}", ran.stdout);
    let v = ran.json();
    let panels = v["panels"].as_array().unwrap();
    assert_eq!(panels.iter().map(|p| p["id"].as_str().unwrap()).collect::<Vec<_>>(), ["flow", "requests", "latency", "failed", "parts", "answered", "failures", "slowest", "places", "route-latency", "routes", "people"]);
    let figures: serde_json::Map<String, Value> = panels.iter().flat_map(|p| p["figures"].as_object().unwrap().clone()).collect();
    for name in WANTED {
        assert!(figures.contains_key(name), "no figure {name}: {:?}", figures.keys().collect::<Vec<_>>());
        // A count of lines, or of distinct clients, of no line is 0, and true; a series of nothing
        // sent has no value, and says why.
        if ["flow/backend/0", "flow/backend/1", "failed/figure", "flow/people>backend/rate"].contains(&name) {
            assert_eq!(figures[name]["value"], Value::Null, "{name}");
            assert!(figures[name]["why"].is_string(), "{name}");
        }
    }
    // Route is any, with no default: its conditions are left out.
    assert_eq!(v["variables"][0]["any"], true);
    let text = s.infr(&["dashboard", "verify", "orchard", "lab", "--from", &FROM.to_string(), "--to", &TO.to_string()]).stdout;
    assert!(text.contains("\nvariable route is any: it may be any, and has no default\n"), "{text}");
    assert!(text.ends_with("\n12 panels: 1 answered, 2 partial, 9 empty\n"), "{text}");
}

#[test]
fn a_dashboard_or_project_not_there_is_the_servers_refusal() {
    let (s, _) = seeded();
    let ran = s.infr(&["dashboard", "verify", "p", "nothing"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no dashboard nothing in the project p\n"));
    let ran = s.infr(&["dashboard", "verify", "zz", "overview"]);
    assert_eq!(ran.status, 4, "{}", ran.stderr);
    let bad = s.infr(&["dashboard", "verify", "p", "overview", "--var", "route"]);
    assert_eq!((bad.status, bad.stderr.as_str()), (2, "infr: --var takes NAME=VALUE, such as --var route=/api/orders, not route\n"));
}

// ---- One frame. ----

/// A server of project x's dashboard `one`, at version 3: one stat of an app series.
fn one_server(end: u64, series_status: u16) -> CannedServer {
    let queries = serde_json::to_value(infr_server::schema::Schemas::embedded().queries(Some("infrensic.dashboard/1")).unwrap()).unwrap();
    let doc = json!({ "schema": "infrensic.dashboard/1", "title": "One", "project": "x", "panels": [stat("requests", 0, "fine", None)] });
    let mut dashboard = Canned::json("GET", "/v1/projects/x/dashboards/one", 200, doc);
    dashboard.headers.push(("etag", "\"3\"".into()));
    let answer = if series_status == 200 { series(json!([{ "labels": {}, "values": [1.0, 2.0] }]), json!([])) } else { json!({ "error": "the database is not answering" }) };
    canned(vec![
        dashboard,
        now(end),
        Canned::json("GET", "/v1/schema/queries", 200, queries),
        Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true })),
        Canned::json("GET", "/v1/app/series", series_status, answer),
    ])
}

fn verify_at(server: &CannedServer, args: &[&str]) -> Ran {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    let mut all = vec!["dashboard", "verify", "x", "one"];
    all.extend_from_slice(args);
    s.infr_bare(&all, &[("INFR_URL", &server.url), ("INFR_TOKEN_FILE", &file)], None)
}

#[test]
fn a_k_past_the_end_of_the_log_is_clamped_once_and_is_what_is_asked_and_said() {
    let at = format!("?project=x&dash=one&pv=1&dv=3&from={FROM}&to={TO}&k=9");
    // The log ends at K 5: every question is asked at 5, and the K the address asked is said.
    let server = one_server(5, 200);
    let ran = verify_at(&server, &["--at", &at, "--json"]);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    let v = ran.json();
    assert_eq!((v["window"]["k"].as_u64(), v["window"]["link_k"].as_u64(), v["version"].as_u64(), v["project_version"].as_u64()), (Some(5), Some(9), Some(3), Some(1)));
    let seen = server.seen.lock().unwrap();
    let questions: Vec<&String> = seen.iter().filter(|r| r.path.starts_with("/v1/app/")).map(|r| &r.path).collect();
    assert!(!questions.is_empty() && questions.iter().all(|p| p.contains("&k=5&") && p.contains("project_version=1")), "{questions:?}");
    assert_eq!(seen.iter().filter(|r| r.path.starts_with("/v1/now")).count(), 1, "the end is asked once");
    drop(seen);
    let text = verify_at(&server, &["--at", &at]).stdout;
    assert!(text.contains("\nnote: the address asks K 9, past the end of the server's log: every panel is asked at its end, K 5, as the page reads it\n"), "{text}");
    // A K within the log is the address's, and nothing is said of it.
    let within = one_server(50, 200);
    let v = verify_at(&within, &["--at", &at, "--json"]).json();
    assert_eq!((v["window"]["k"].as_u64(), v["window"]["link_k"].clone()), (Some(9), Value::Null));
}

#[test]
fn an_address_of_another_dashboard_or_version_is_refused_before_anything_is_asked() {
    let (s, seed) = seeded();
    put(&s, "p", "board", &board(&seed));
    let [from, to] = window(&seed);
    // dv with no dash is the landing's version: of overview, not of board.
    let landing = format!("?project=p&pv=1&dv=1&from={from}&to={to}&k=999999");
    let ran = s.infr(&["dashboard", "verify", "p", "board", "--at", &landing]);
    assert_eq!((ran.status, ran.stderr.as_str()), (2, "infr: the address holds version 1 of the landing overview, not of board: give its slug, or an address of board\n"));
    // The landing itself, at that version, is verified at it.
    let ran = s.infr(&["dashboard", "verify", "p", "overview", "--at", &landing, "--json"]);
    assert_eq!(ran.json()["version"], 1, "{}", ran.stdout);
    // A version given beside the address's other one.
    let held = format!("?project=p&dash=board&pv=1&dv=1&from={from}&to={to}&k=999999");
    let ran = s.infr(&["dashboard", "verify", "p", "board", "--at", &held, "--version", "2"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (2, "infr: the address holds version 1 of board, not version 2: give one of them\n"));
    // A version given alone is the one verified, and said.
    let ran = s.infr(&["dashboard", "verify", "p", "board", "--from", &from, "--to", &to, "--version", "1", "--json"]);
    assert_eq!((ran.status, ran.json()["version"].as_u64()), (0, Some(1)), "{}", ran.stdout);
}

#[test]
fn a_dashboard_of_no_panels_is_not_verified() {
    let (s, seed) = seeded();
    put(&s, "p", "bare", &json!({ "schema": "infrensic.dashboard/1", "title": "Bare", "project": "p", "panels": [] }));
    let [from, to] = window(&seed);
    let ran = s.infr(&["dashboard", "verify", "p", "bare", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("\nthe dashboard has no panels: nothing is verified\n") && ran.stdout.ends_with("\n0 panels: none\n"), "{}", ran.stdout);
    let v = s.infr(&["dashboard", "verify", "p", "bare", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!((v["ok"].clone(), v["said"].clone()), (json!(false), json!(["the dashboard has no panels"])));
}

// A failed upstream request returns status 5.
#[test]
fn a_question_the_server_did_not_answer_now_is_status_5_and_its_panel_says_so() {
    let at = format!("?project=x&dash=one&pv=1&dv=3&from={FROM}&to={TO}&k=7");
    let ran = verify_at(&one_server(7, 503), &["--at", &at]);
    assert_eq!(ran.status, 5, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("requests  stat  refused  query a: not now (503): the database is not answering\n"), "{}", ran.stdout);
    assert!(ran.stdout.contains("\nnot now: the server did not answer 1 question now: verify again later\n"), "{}", ran.stdout);
    let v = verify_at(&one_server(7, 503), &["--at", &at, "--json"]);
    assert_eq!((v.status, v.json()["not_now"].as_u64()), (5, Some(1)));
    // A refusal of the question is the panel's, and status 1.
    assert_eq!(verify_at(&one_server(7, 400), &["--at", &at]).status, 1);
}

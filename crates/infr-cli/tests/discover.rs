//! `infr discover`: on the seeded server (the projects `p` and `q` of the server's own
//! seeds, and a little more), and on canned answers for what the memory store does not give: an
//! orchard of the lab's shape, a server that does not generate yet, and a reading cut short.

mod common;

use common::*;
use infr_server::otlp::Signal;
use serde_json::{Value, json};

/// The server's own seeds, and more of `p`'s token: an HTTP counter of web with route and
/// status labels, web lines whose `took` is a number and that hold a client's address, and
/// store's (part `all`) whose `took` is text.
fn seeded() -> (Server, seed::ProjectsSeed) {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    let t = |secs: u64| seed.from + secs * 1_000_000_000;
    let web = [("service.name", "web"), ("k8s.namespace.name", "lab")];
    let store = [("service.name", "store"), ("k8s.namespace.name", "lab")];
    let web_lines: Vec<(u64, Vec<(&str, &str)>)> = (0..12).map(|i| (t(100 + i), vec![("route", "/a"), ("took", "12.5"), ("client_ip", "192.0.2.7")])).collect();
    let store_lines: Vec<(u64, Vec<(&str, &str)>)> = (0..12).map(|i| (t(100 + i), vec![("route", "/b"), ("took", "slow")])).collect();
    let rising = |per: f64| (0..=8).map(|i| (t(40 + i * 20), i as f64 * per)).collect::<Vec<_>>();
    s.run(async {
        seed::send(&*s.store, &seed.p_web, Signal::Logs, seed::lines_request(&web, &web_lines)).await;
        seed::send(&*s.store, &seed.p_web, Signal::Logs, seed::lines_request(&store, &store_lines)).await;
        for (route, status, per) in [("/a", "200", 10.0), ("/a", "500", 2.0), ("/healthz", "200", 5.0)] {
            seed::send(&*s.store, &seed.p_web, Signal::Metrics, seed::counter_request(&web, "http_server_requests_total", &[("route", route), ("status_code", status)], t(30), &rising(per))).await;
        }
    });
    (s, seed)
}

fn window(seed: &seed::ProjectsSeed) -> (String, String) {
    (seed.from.to_string(), seed.to.to_string())
}

fn part<'v>(v: &'v Value, id: &str) -> &'v Value {
    v["parts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("no part {id}"))
}

fn field<'v>(p: &'v Value, name: &str) -> &'v Value {
    p["logs"]["fields"].as_array().unwrap().iter().find(|f| f["field"] == name).unwrap_or_else(|| panic!("no field {name} in {}", p["logs"]))
}

fn metric<'v>(p: &'v Value, name: &str) -> &'v Value {
    p["metrics"]["names"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("no metric {name} in {}", p["metrics"]))
}

fn discover(s: &Server, project: &str, seed: &seed::ProjectsSeed, json: bool) -> Ran {
    let (from, to) = window(seed);
    let mut args = vec!["discover", project, "--from", &from, "--to", &to];
    if json {
        args.push("--json");
    }
    s.infr(&args)
}

#[test]
fn a_parts_metrics_with_their_labels() {
    let (s, seed) = seeded();
    let ran = discover(&s, "p", &seed, true);
    assert_eq!(ran.status, 0, "{}", ran.stdout);
    let v = ran.json();
    assert_eq!(v["complete"], true, "{}", v["said"]);
    let web = part(&v, "web");
    assert_eq!(web["is"], "source");
    let requests = metric(web, "requests_total");
    assert_eq!((requests["kind"].as_str(), requests["label_keys"].clone()), (Some("sum"), json!(["route"])));
    assert!(requests.get("http").is_none(), "no status label, so not an HTTP counter");
    let http = &metric(web, "http_server_requests_total")["http"];
    assert_eq!((http["route_key"].as_str(), http["status_key"].as_str()), (Some("route"), Some("status_code")));
    assert_eq!(http["routes"], json!(["/a", "/healthz"]));
    assert_eq!(http["health_routes"], json!(["/healthz"]));
    assert_eq!(http["statuses"], json!(["200", "500"]));
    assert_eq!(http["increase"], json!(136.0), "the evidence's increase: 80, 16 and 40");
    let duration = &metric(web, "duration_seconds")["duration"];
    // A non-HTTP histogram retains its unit and supplies neither a request count nor a request p95.
    assert_eq!((duration["unit"].as_str(), duration["count"].as_f64()), (Some("s"), None));
    assert!(duration["p95"].is_null(), "{duration}");
    // Where it was read from.
    assert_eq!(v["read_from"]["metrics"], "GET /v1/app/metrics?project&part");
    assert_eq!(web["sources"][0]["service"], "web");
    assert_eq!(web["sources"][0]["sender"], "p-web");

    let text = discover(&s, "p", &seed, false).stdout;
    let counter = text.lines().find(|l| l.contains("counter") && l.contains("http_server_requests_total")).unwrap();
    assert!(counter.contains("136 requests; route route: /a; health /healthz; status status_code: 200 500"), "{counter}");
    let histogram = text.lines().find(|l| l.trim_start().starts_with("histogram")).unwrap();
    // Listed with its unit, and with no count: it is not an HTTP server timer.
    assert_eq!(histogram.trim(), "histogram  duration_seconds in s", "{histogram}");
    assert!(text.lines().any(|l| l.trim_start().starts_with("metrics") && l.contains("requests_total (sum by route)")), "{text}");
}

#[test]
fn a_numeric_field_and_a_text_field_of_one_name_in_two_parts() {
    let (s, seed) = seeded();
    let v = discover(&s, "p", &seed, true).json();
    let (web, all) = (part(&v, "web"), part(&v, "all"));
    let (took_web, took_all) = (field(web, "attr.took"), field(all, "attr.took"));
    assert_eq!((took_web["numeric"].as_f64(), took_web["lines"].as_u64()), (Some(1.0), Some(12)));
    assert_eq!((took_web["min"].as_f64(), took_web["max"].as_f64()), (Some(12.5), Some(12.5)));
    assert_eq!(took_web["held"], json!(share(12, 19)));
    assert_eq!(took_all["numeric"], json!(0.0));
    assert_eq!(took_all["values"], json!([{ "value": "slow", "lines": 12 }]));
    assert_eq!(web["logs"]["lines"], 19);
    assert_eq!(web["logs"]["route_field"], "attr.route");
    // The most held first.
    let names: Vec<&str> = web["logs"]["fields"].as_array().unwrap().iter().map(|f| f["field"].as_str().unwrap()).collect();
    assert_eq!(&names[..2], &["attr.route", "severity"], "{names:?}");
    let text = discover(&s, "p", &seed, false).stdout;
    assert!(text.contains("attr.took 63% number"), "{text}");
    assert!(text.contains("attr.took 71% text"), "{text}");
}

fn share(n: u64, of: u64) -> f64 {
    (n as f64 / of as f64 * 1000.0).round() / 1000.0
}

#[test]
fn an_idle_part_and_a_part_that_sends_nothing_say_so() {
    let (s, seed) = seeded();
    let v = discover(&s, "p", &seed, true).json();
    let stage = part(&v, "stage");
    assert_eq!((stage["is"].as_str(), stage["sends_nothing"].as_bool(), stage["idle"].as_bool()), (Some("none"), Some(true), Some(true)));
    assert_eq!(stage["fits"], json!([]));
    // pg sent 2 lines: something, and idle.
    let pg = part(&v, "pg");
    assert_eq!((pg["sends_nothing"].as_bool(), pg["idle"].as_bool(), pg["logs"]["lines"].as_u64()), (Some(false), Some(true), Some(2)));
    assert_eq!(pg["fits"], json!([]), "no panel for what is idle");
    assert_eq!(part(&v, "web")["idle"], false);
    let text = discover(&s, "p", &seed, false).stdout;
    assert!(text.contains("\nstage  the outside: a part with no counterpart: sends nothing in this window\n"), "{text}");
    assert!(text.contains("\npg  a source: service.name=postgres, from any sender; idle: fewer than 10 of anything in this window, so no panel fits it\n"), "{text}");
    // Each idle thing of a busy part is marked so.
    assert!(text.contains("  traces     1, idle, 2 spans each; roots span 1 (1)\n"), "{text}");
    assert!(text.contains("  lines    2 lines in the window, idle; of them all: severity 100% text\n"), "{text}");
    // The project's token sent jobs, which no part claims; loose sent web, which part web's attributes match.
    assert_eq!(v["unclaimed"][0]["service"], "jobs");
    assert!(text.contains("unclaimed    jobs from p-web: sent with the project's token, and no part claims it (logs)"), "{text}");
    assert!(v["near"].as_array().unwrap().iter().any(|n| n["part"] == "web" && n["source"]["sender"] == "loose"), "{}", v["near"]);
}

#[test]
fn a_part_of_two_projects_is_read_in_each_ones_scope() {
    let (s, seed) = seeded();
    let p = discover(&s, "p", &seed, true).json();
    let q = discover(&s, "q", &seed, true).json();
    assert_eq!(q["parts"].as_array().unwrap().len(), 1, "q has its own part alone");
    let (pg_p, pg_q) = (part(&p, "pg"), part(&q, "pg"));
    assert_eq!(pg_q["logs"]["lines"], 2, "postgres, from any sender, in q as in p");
    assert_eq!(pg_p["logs"]["lines"], pg_q["logs"]["lines"]);
    assert_eq!(pg_q["sources"][0]["service"], "postgres");
    // q's token sent other, which no part of q claims; nothing of p's is q's.
    assert_eq!(q["unclaimed"].as_array().unwrap().iter().map(|s| s["service"].as_str().unwrap()).collect::<Vec<_>>(), vec!["other"]);
    let text = serde_json::to_string(&q).unwrap();
    assert!(!text.contains("\"store\"") && !text.contains("http_server_requests_total"), "p's telemetry in q's answer");
}

#[test]
fn the_generator_present_gives_its_evidence_and_what_it_would_write() {
    let (s, seed) = seeded();
    let v = discover(&s, "p", &seed, true).json();
    assert_eq!(v["generator"]["present"], true);
    assert_eq!(v["generator"]["would_write"]["title"], "P");
    assert!(v["generator"]["would_write"]["panels"].as_u64().unwrap() > 0);
    assert_eq!(v["edges"], json!([]));
    let text = discover(&s, "p", &seed, false).stdout;
    assert!(text.lines().any(|l| l.starts_with("generator ") && l.contains("would write \"P\", ") && l.ends_with("(infr generate p --dry shows it)")), "{text}");
    assert!(text.contains("connections  none between the parts on the map"), "{text}");
}

#[test]
fn the_dashboards_with_their_versions_and_authors() {
    let (s, seed) = seeded();
    let v = discover(&s, "p", &seed, true).json();
    let d = &v["dashboards"][0];
    assert_eq!((d["slug"].as_str(), d["landing"].as_bool(), d["version"].as_u64(), d["author"].as_str()), (Some("overview"), Some(true), Some(1), Some("infrensic")));
    assert_eq!(v["state"]["ready"], true);
    let text = discover(&s, "p", &seed, false).stdout;
    let line = text.lines().find(|l| l.starts_with("dashboards")).unwrap();
    assert!(line.contains("overview (landing, 0 panels)  version 1 by infrensic, ") && line.ends_with(": made with the project"), "{line}");
}

#[test]
fn every_fit_is_a_query_its_route_answers() {
    let (s, seed) = seeded();
    let v = discover(&s, "p", &seed, true).json();
    let queries = s.infr(&["schema", "queries", "--json"]).json()["queries"].clone();
    let page = infr_server::schema::Page { from: seed.from, to: seed.to, v: seed.to, k: v["window"]["k"].as_u64().unwrap(), step_s: Some(60.0), over_time: true, project: Some("p".into()), project_version: Some(1) };
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut asked = Vec::new();
    for p in v["parts"].as_array().unwrap() {
        for f in p["fits"].as_array().unwrap() {
            let q = &f["query"];
            let kind = q["kind"].as_str().unwrap();
            let binding: infr_server::schema::Binding = serde_json::from_value(queries[kind]["x-binding"].clone()).unwrap();
            let path = infr_server::schema::request_of(&binding, q, &page).unwrap_or_else(|e| panic!("{q}: {e}"));
            let mut answer = agent.get(&format!("{}{path}", s.url)).header("authorization", &format!("Bearer {}", s.token())).call().unwrap();
            let body = answer.body_mut().read_to_string().unwrap();
            assert_eq!(answer.status().as_u16(), 200, "{path}: {body}");
            let body: Value = serde_json::from_str(&body).unwrap();
            assert!(body["refused"].as_array().is_none_or(Vec::is_empty), "{path}: {body}");
            asked.push(format!("{} {}", f["panel"].as_str().unwrap(), kind));
        }
    }
    for want in ["timeseries app-series", "ring app-series", "bars app-series", "stat app-series", "heatmap app-series", "bars log-stats", "logs app-logs", "stat log-stats"] {
        assert!(asked.iter().any(|a| a == want), "no fit {want} in {asked:?}");
    }
    let text = discover(&s, "p", &seed, false).stdout;
    assert!(text.contains("  app-series name=http_server_requests_total fn=rate part=web 'where=label.route!~/healthz' window_s=60\n"), "{text}");
    assert!(text.contains("heatmap: how the durations spread: only when the owner asks for a heatmap"), "{text}");
}

#[test]
fn a_held_address_is_read_at_its_version() {
    let (s, seed) = seeded();
    let at = format!("?view=board&project=p&dash=overview&pv=1&from={}&to={}&k=999999", seed.from, seed.to);
    let ran = s.infr(&["discover", "p", "--at", &at, "--json"]);
    assert_eq!(ran.status, 0, "{}", ran.stdout);
    let v = ran.json();
    assert_eq!((v["version"].as_u64(), v["window"]["from"].as_u64(), v["window"]["link_k"].as_u64()), (Some(1), Some(seed.from), Some(999999)));
    // A K past the end of the server's log is its end, as the page reads it, and every question is asked at it.
    let end = s.infr(&["ask", "traces", "--project", "p", "--json"]).json()["window"]["k"].as_u64().unwrap();
    assert_eq!(v["window"]["k"].as_u64(), Some(end));
    // A version the project does not have is the server's refusal, before anything is read.
    let gone = format!("?project=p&pv=7&from={}&to={}&k=9", seed.from, seed.to);
    let ran = s.infr(&["discover", "p", "--at", &gone]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): the project p has no version 7\n"));
    let other = s.infr(&["discover", "q", "--at", &at]);
    assert_eq!((other.status, other.stderr.as_str()), (2, "infr: the address is project p's, not q's\n"));
}

#[test]
fn a_project_that_is_not_there_and_a_server_that_is_down() {
    let (s, _) = seeded();
    let ran = s.infr(&["discover", "zz"]);
    assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.as_str()), (4, "", "infr: refused (404): no project named zz\n"));
    let file = s.token_file.display().to_string();
    let url = format!("http://127.0.0.1:{}", closed_port());
    let down = s.infr_bare(&["discover", "p"], &[("INFR_URL", &url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(down.status, 5);
    assert!(down.stderr.starts_with("infr: not now: no answer from"), "{}", down.stderr);
}

// ---- Canned answers: an orchard of the lab's shape. ----

const PV: &str = "/v1/app/metrics?project=orchard&project_version=1&part=backend";

fn orchard_doc() -> Value {
    json!({ "schema": "infrensic.project/1", "name": "orchard", "title": "Orchard",
        "parts": [
            { "id": "backend", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "orchard", "name": "backend" } },
            { "id": "frontend", "source": { "service.name": "orchard-frontend" } },
            { "id": "people", "title": "People" } ],
        "landing": "overview", "enrichers": [{ "kind": "geo", "fields": ["attr.client_ip"] }] })
}

fn orchard_evidence(complete: bool) -> Value {
    json!({ "project": "orchard", "project_version": 1, "k": 72834, "from_ns": 1_795_793_590_000_000_000u64, "to_ns": 1_795_797_190_000_000_000u64,
        "parts": [
            { "id": "backend", "is": "workload", "state": "running",
              "counters": [{ "name": "orchard_http_server_requests_total", "route_key": "route", "status_key": "status_code", "routes": ["/api/orders", "/healthz"], "health_routes": ["/healthz"], "increase": 28798.0 }],
              "histograms": [{ "name": "orchard_http_server_request_duration_seconds", "unit": "s", "route_key": "route", "status_key": "status_code", "count": 28798.0, "p95": 1.4430501316106115 }],
              "logs": { "lines": 29414, "route_field": "attr.route", "duration_field": { "field": "attr.duration_ms", "unit": "ms" }, "event_name": null },
              "spans": { "traces": 10 }, "clients": { "field": "attr.client_ip", "distinct": 7, "geo_field": "attr.geo.country.iso_code" }, "gpu": [] },
            { "id": "frontend", "is": "source", "state": null, "counters": [], "histograms": [],
              "logs": { "lines": 10303, "route_field": "attr.route", "duration_field": { "field": "attr.request_time", "unit": "s" }, "event_name": null },
              "spans": null, "clients": null, "gpu": [] },
            { "id": "people", "is": "none", "state": null, "counters": [], "histograms": [], "logs": null, "spans": null, "clients": null, "gpu": [] } ],
        "edges": [{ "from_part": "frontend", "to_part": "backend", "connections": 12 }],
        "complete": complete, "said": if complete { json!([]) } else { json!(["asking for the newest lines of part frontend took longer than the reading's 10 s: nothing after it was asked"]) } })
}

fn orchard_lines(attrs: Value, n: usize) -> Value {
    let line = json!({ "attrs": attrs, "resource": { "service.name": "x" }, "event_name": "", "severity": "INFO", "trace_id": "" });
    json!({ "lines": vec![line; n], "cursor": "more" })
}

/// Canned answers for orchard, each prefix with the first that matches first.
fn orchard(generated: Option<Value>, logs_refused: bool) -> Vec<Canned> {
    let mut doc = Canned::json("GET", "/v1/projects/orchard", 200, orchard_doc());
    doc.headers.push(("etag", "\"1\"".into()));
    let mut out = vec![
        Canned::json("GET", "/v1/now", 200, json!({ "v": 1_795_797_190_000_000_000u64, "k": 72834, "project": { "name": "orchard", "version": 1 } })),
        Canned::json("GET", "/v1/projects/orchard/state", 200, json!({ "name": "orchard", "version": 1, "landing": "overview", "ready": true, "lacks": [], "tokens": 1, "dashboards": 2, "starter": null })),
        Canned::json("GET", "/v1/projects/orchard/dashboards", 200, json!({ "project": "orchard", "landing": "overview", "next": null, "dashboards": [
            { "slug": "table", "title": "Table", "version": 1, "author": "token:door-ai", "note": "", "at_ns": 1_795_790_000_000_000_000u64, "panels": 3 },
            { "slug": "overview", "title": "Orchard", "version": 3, "author": "owner", "note": "the hour's board", "at_ns": 1_795_790_000_000_000_000u64, "panels": 12 } ] })),
    ];
    out.push(match generated {
        Some(g) => Canned::json("GET", "/v1/projects/orchard/generated", 200, g),
        None => Canned { method: "GET", path: "/v1/projects/orchard/generated", status: 404, content_type: "text/plain", body: String::new(), headers: vec![] },
    });
    out.push(doc);
    out.push(Canned::json("GET", "/v1/app/sources", 200, json!({ "sources": [
        { "in_project": true, "part": "backend", "why": "tied", "source": { "service": "orchard-backend", "sender": "orchard", "signals": ["metrics", "logs", "traces"], "rows": 41915, "resource": {} } },
        { "in_project": true, "part": "frontend", "why": "matched", "source": { "service": "orchard-frontend", "sender": "orchard", "signals": ["logs"], "rows": 10303, "resource": { "service.name": "orchard-frontend" } } } ] })));
    out.push(Canned::json("GET", "/v1/app/metrics/values?project=orchard&project_version=1&part=backend&metric=orchard_http_server_requests_total&label=status_code", 200, json!({ "values": [{ "value": "200" }, { "value": "500" }], "truncated": false })));
    out.push(Canned::json("GET", "/v1/app/metrics/values?project=orchard&project_version=1&part=backend&metric=orchard_http_server_requests_total&label=route", 200, json!({ "values": [{ "value": "/api/orders" }, { "value": "/healthz" }], "truncated": false })));
    out.push(Canned::json("GET", "/v1/app/logs/stats?project=orchard&project_version=1&part=backend", 200, json!({ "groups": [{ "by": {}, "values": { "count": 29414 } }], "truncated": false })));
    out.push(Canned::json("GET", "/v1/app/logs/stats?project=orchard&project_version=1&part=frontend", 200, json!({ "groups": [{ "by": {}, "values": { "count": 10303 } }], "truncated": false })));
    out.push(Canned::json("GET", PV, 200, json!({ "metrics": [
        { "name": "orchard_http_server_request_duration_seconds", "kind": "histogram", "unit": "s", "label_keys": ["route", "status_code"], "streams": 12 },
        { "name": "orchard_http_server_requests_total", "kind": "sum", "unit": "", "label_keys": ["route", "status_code"], "streams": 12 },
        { "name": "process_cpu_seconds_total", "kind": "sum", "unit": "s", "label_keys": [], "streams": 1 } ], "truncated": false })));
    if logs_refused {
        out.push(Canned::json("GET", "/v1/app/logs?project=orchard&project_version=1&part=backend", 503, json!({ "error": "the database is not answering" })));
    }
    out.push(Canned::json("GET", "/v1/app/logs?project=orchard&project_version=1&part=backend", 200, orchard_lines(json!({ "route": "/api/orders", "duration_ms": "12", "client_ip": "192.0.2.7" }), 1000)));
    out.push(Canned::json("GET", "/v1/app/logs?project=orchard&project_version=1&part=frontend", 200, orchard_lines(json!({ "route": "/", "request_time": "0.004" }), 1000)));
    out.push(Canned::json("GET", "/v1/app/traces?project=orchard&project_version=1&part=backend", 200, json!({ "traces": vec![json!({ "root_name": "GET /api/orders", "spans": 1, "errors": 0 }); 10], "truncated": false })));
    out
}

fn generated(complete: bool) -> Value {
    let document = if complete { json!({ "schema": "infrensic.dashboard/1", "title": "Orchard", "project": "orchard", "panels": [{ "type": "living-drawing" }, { "type": "stat" }, { "type": "stat" }] }) } else { Value::Null };
    json!({ "project_version": 1, "k": 72834, "from": 1_795_793_590_000_000_000u64, "to": 1_795_797_190_000_000_000u64, "evidence": orchard_evidence(complete), "document": document })
}

fn against(server: &CannedServer, args: &[&str]) -> Ran {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    s.infr_bare(args, &[("INFR_URL", &server.url), ("INFR_TOKEN_FILE", &file)], None)
}

#[test]
fn orchard_as_a_person_reads_it() {
    let server = canned(orchard(Some(generated(true)), false));
    let ran = against(&server, &["discover", "orchard"]);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    let text = ran.stdout;
    assert!(text.starts_with("orchard  Orchard  project version 1, K 72834, from 2026-11-27 15:33:10 UTC to 2026-11-27 16:33:10 UTC\n"), "{text}");
    assert!(text.contains("\nready, 1 live token; landing overview; enrichers geo (attr.client_ip)\n"), "{text}");
    assert!(text.contains("\nbackend  a workload: K8s orchard/backend in cluster:lab, running\n"), "{text}");
    assert!(text.contains("  counter    orchard_http_server_requests_total: 28798 requests; route route: /api/orders; health /healthz; status status_code: 200 500\n"), "{text}");
    assert!(text.contains("  histogram  orchard_http_server_request_duration_seconds in s: 28798 observations, p95 1.443 s; route route, status status_code\n"), "{text}");
    assert!(text.contains("  metrics    process_cpu_seconds_total (sum)\n"), "{text}");
    assert!(text.contains("  lines      29414 lines in the window; of the newest 1000: attr.client_ip 100% text, attr.duration_ms 100% number, attr.route 100% text, severity 100% text\n"), "{text}");
    assert!(text.contains("             route attr.route; duration attr.duration_ms in ms; resource service.name\n"), "{text}");
    assert!(text.contains("  traces     10, 1 span each; roots GET /api/orders (10)\n"), "{text}");
    assert!(text.contains("  clients    attr.client_ip: 7 distinct; places attr.geo.country.iso_code\n"), "{text}");
    assert!(text.contains("attr.request_time 100% number"), "{text}");
    assert!(text.contains("\npeople  the outside: a part with no counterpart: sends nothing in this window\n"), "{text}");
    assert!(text.contains("\nconnections  frontend -> backend: 12 in the 5 minutes before the end\n"), "{text}");
    // The landing first, whatever the server's order.
    assert!(text.contains("\ndashboards   overview (landing, 12 panels)  version 3 by owner, 2026-11-27 14:33:20 UTC: the hour's board\n"), "{text}");
    assert!(text.contains("\n             table (3 panels)               version 1 by token:door-ai, 2026-11-27 14:33:20 UTC\n"), "{text}");
    assert!(text.contains("\ngenerator    would write \"Orchard\", 3 panels: living-drawing, stat ×2 (infr generate orchard --dry shows it)\n"), "{text}");
    assert!(text.contains("slowest routes, p95 in ms, from the lines"), "{text}");
    assert!(text.contains("geo: where people are, by country"), "{text}");
    assert!(text.contains("table: the slowest requests, each a trace to open\n               traces part=backend order=duration limit=20\n"), "{text}");
    assert!(text.ends_with("each fit is a query, as infr ask takes it: infr ask KIND FIELD=VALUE… --project orchard\n"), "{text}");
    // Each question was the project's, at its version, over the window, at K.
    let seen = server.seen.lock().unwrap();
    let logs = seen.iter().find(|r| r.path.starts_with("/v1/app/logs?") && r.path.contains("part=backend")).unwrap();
    assert_eq!(logs.path, "/v1/app/logs?project=orchard&project_version=1&part=backend&limit=1000&order=newest&from=1795793590000000000&to=1795797190000000000&k=72834");
    assert!(!seen.iter().any(|r| r.path.contains("part=people")), "people's sources sent nothing, and nothing was asked of it");
}

#[test]
fn the_generator_absent_is_said_and_the_rest_is_read() {
    let server = canned(orchard(None, false));
    let ran = against(&server, &["discover", "orchard", "--json"]);
    assert_eq!(ran.status, 0, "{}", ran.stdout);
    let v = ran.json();
    assert_eq!(v["complete"], true);
    assert_eq!(v["generator"], json!({ "present": false, "words": "this server does not generate yet: it has no GET /v1/projects/{name}/generated", "complete": null, "would_write": null, "why_not": null }));
    assert_eq!(v["edges"], Value::Null);
    let backend = part(&v, "backend");
    // Without the evidence: its own reading of the lines, and the routes asked.
    assert_eq!(backend["logs"]["duration_field"], json!({ "field": "attr.duration_ms", "unit": "ms" }));
    assert_eq!(backend["clients"]["field"], "attr.client_ip");
    let http = &metric(backend, "orchard_http_server_requests_total")["http"];
    assert_eq!(http["increase"], Value::Null, "no evidence, no count made up");
    assert_eq!(http["routes"], json!(["/api/orders", "/healthz"]));
    assert_eq!(backend["logs"]["lines"], 29414, "more than 1,000 lines, counted by log-stats");
    assert!(server.seen.lock().unwrap().iter().any(|r| r.path.contains("label=route")), "the routes, asked");
    let text = against(&server, &["discover", "orchard"]).stdout;
    assert!(text.contains("\ngenerator   this server does not generate yet: it has no GET /v1/projects/{name}/generated\n"), "{text}");
    assert!(!text.lines().any(|l| l.starts_with("connections")), "{text}");
    // A histogram leaves out the health checks of the counter with its route key.
    assert!(text.contains("  app-series name=orchard_http_server_request_duration_seconds fn=quantile q=0.95 part=backend 'where=label.route!~/healthz' window_s=60\n"), "{text}");
}

#[test]
fn a_question_refused_is_said_first_and_the_rest_still_shown() {
    // A 5xx of a question is "not now", 5.
    let server = canned(orchard(Some(generated(true)), true));
    let ran = against(&server, &["discover", "orchard"]);
    assert_eq!(ran.status, 5, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.starts_with("NOT WHOLE: what follows is only what was read, because\n  asking for the newest lines of part backend was refused (503): the database is not answering\n\norchard  Orchard"), "{}", ran.stdout);
    assert!(ran.stdout.contains("attr.request_time 100% number"), "frontend's lines, still read: {}", ran.stdout);
    let v = against(&server, &["discover", "orchard", "--json"]);
    assert_eq!(v.status, 5);
    let v = v.json();
    assert_eq!(v["complete"], false);
    assert_eq!(v["said"], json!(["asking for the newest lines of part backend was refused (503): the database is not answering"]));
    assert_eq!(part(&v, "backend")["logs"], Value::Null);
    // A refused question yields status 1. If no question succeeds, the part’s telemetry is unknown.
    let mut refused = orchard(Some(generated(true)), false);
    refused.insert(0, Canned::json("GET", "/v1/app/logs?project=orchard&project_version=1&part=frontend", 400, json!({ "error": "the logs are not read now" })));
    let server = canned(refused);
    let ran = against(&server, &["discover", "orchard", "--json"]);
    assert_eq!(ran.status, 1, "{}", ran.stdout);
    let frontend = part(&ran.json(), "frontend").clone();
    assert_eq!((frontend["sends_nothing"].clone(), frontend["logs"].clone()), (Value::Null, Value::Null), "{frontend}");
    let text = against(&server, &["discover", "orchard"]).stdout;
    assert!(text.contains("\nfrontend  a source: service.name=orchard-frontend: what it sends is not known, as a question of it was not answered\n"), "{text}");
}

// A held address uses the parts and landing of its project version.
#[test]
fn at_an_old_version_the_evidence_of_another_is_not_joined_and_the_dashboards_are_now_s() {
    let mut old = orchard(Some(json!({ "project_version": 2, "k": 72834, "from": 1, "to": 2, "evidence": { "project_version": 2, "parts": orchard_evidence(true)["parts"], "edges": [], "complete": true, "said": [] }, "document": null })), false);
    // Now: version 2, whose landing is home.
    old.insert(0, Canned::json("GET", "/v1/projects/orchard/state", 200, json!({ "name": "orchard", "version": 2, "landing": "home", "ready": true, "lacks": [], "tokens": 1, "dashboards": 2, "starter": null })));
    old.insert(0, Canned::json("GET", "/v1/projects/orchard/dashboards", 200, json!({ "project": "orchard", "landing": "home", "next": null, "dashboards": [{ "slug": "home", "title": "Home", "version": 1, "author": "owner", "note": "", "at_ns": 1_795_790_000_000_000_000u64, "panels": 2 }, { "slug": "overview", "title": "Orchard", "version": 3, "author": "owner", "note": "", "at_ns": 1_795_790_000_000_000_000u64, "panels": 12 }] })));
    let server = canned(old);
    let at = "?view=board&project=orchard&dash=overview&pv=1&from=1795793590000000000&to=1795797190000000000&k=72834";
    let ran = against(&server, &["discover", "orchard", "--at", at, "--json"]);
    assert_eq!(ran.status, 1, "{}", ran.stdout);
    let v = ran.json();
    assert_eq!(v["said"], json!(["the generator's evidence is of version 2 of the project, not version 1, the one read: it is not joined to its parts, and what the generator saw is not said"]));
    let backend = part(&v, "backend");
    assert_eq!((backend["state"].clone(), backend["clients"]["distinct"].clone()), (Value::Null, json!(1)), "the evidence's state and clients are not version 1's: {backend}");
    assert_eq!(metric(backend, "orchard_http_server_requests_total")["http"]["increase"], Value::Null);
    assert_eq!((v["landing"].clone(), v["landing_now"].clone(), v["current_version"].clone()), (json!("overview"), json!("home"), json!(2)));
    let landing: Vec<&str> = v["dashboards"].as_array().unwrap().iter().filter(|d| d["landing"] == true).map(|d| d["slug"].as_str().unwrap()).collect();
    assert_eq!(landing, ["home"], "the listing is now's, and marks now's landing");
    let text = against(&server, &["discover", "orchard", "--at", at]).stdout;
    assert!(text.contains("; landing overview;") && text.contains("\ndashboards now  home (landing, 2 panels)"), "{text}");
    // At the current version, the evidence is joined, and the reading is whole.
    let ran = against(&canned(orchard(Some(generated(true)), false)), &["discover", "orchard", "--at", at]);
    assert_eq!(ran.status, 0, "{}", ran.stdout);
    assert!(ran.stdout.contains("\ndashboards   overview (landing, 12 panels)"), "{}", ran.stdout);
}

#[test]
fn evidence_the_generator_did_not_read_whole_is_not_whole() {
    let server = canned(orchard(Some(generated(false)), false));
    let ran = against(&server, &["discover", "orchard", "--json"]);
    assert_eq!(ran.status, 1);
    let v = ran.json();
    assert_eq!(v["said"], json!(["the generator's evidence is not whole: asking for the newest lines of part frontend took longer than the reading's 10 s: nothing after it was asked"]));
    assert!(v["generator"]["why_not"].as_str().unwrap().starts_with("the generator writes nothing from evidence that is not whole"));
    let text = against(&server, &["discover", "orchard"]).stdout;
    assert!(text.starts_with("NOT WHOLE: "), "{text}");
    assert!(text.contains("\ngenerator    would write nothing: the generator writes nothing from evidence that is not whole: "), "{text}");
}

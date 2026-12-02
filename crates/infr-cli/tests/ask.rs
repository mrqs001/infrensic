//! `infr ask` runs against seeded projects and canned answers for incomplete reads:
//! a stream refused, lines left out, rows before retention, a list cut at the server's bound.

mod common;

use common::*;
use infr_server::otlp::Signal;
use serde_json::{Value, json};

/// The server's own seeds, and more of `p`'s token, as `tests/discover.rs` seeds them.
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

fn times(seed: &seed::ProjectsSeed) -> [String; 2] {
    [seed.from.to_string(), seed.to.to_string()]
}

/// A line as a shell reads it: words apart by spaces, `'…'` one word, `'\''` a quote in it.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in line.chars() {
        match c {
            '\'' => {
                quoted = !quoted;
                any = true;
            }
            ' ' if !quoted => {
                if any {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            '\\' if !quoted => {}
            c => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push(word);
    }
    words
}

#[test]
fn every_fit_discover_prints_runs_as_written() {
    let (s, seed) = seeded();
    let [from, to] = times(&seed);
    let mut ran = 0;
    for project in ["p", "q"] {
        let fits: usize = s.infr(&["discover", project, "--from", &from, "--to", &to, "--json"]).json()["parts"].as_array().unwrap().iter().map(|p| p["fits"].as_array().unwrap().len()).sum();
        let text = s.infr(&["discover", project, "--from", &from, "--to", &to]).stdout;
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("    ") && infr_cli::verify::ALL_KINDS.iter().any(|k| l.trim_start().starts_with(&format!("{k} ")))).collect();
        assert_eq!(lines.len(), fits, "{project}: every fit printed, as a query: {text}");
        for line in lines {
            let mut args: Vec<String> = vec!["ask".into()];
            args.extend(shell_words(line.trim()));
            args.extend(["--project", project, "--from", &from, "--to", &to].map(String::from));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let got = s.infr(&args);
            assert_eq!(got.status, 0, "{line}: {}{}", got.stdout, got.stderr);
            assert!(got.stdout.starts_with(&format!("{} of {project}", line.trim())), "{line}: the question as asked first: {}", got.stdout);
            ran += 1;
        }
    }
    assert!(ran >= 8, "the fits of p are asked: {ran}");
}

// ---- The request, as the check builds it. ----

/// A server that publishes the embedded schemas, takes every check, and answers every question
/// with `answer`, recording each.
fn every_question(answer: Value) -> CannedServer {
    let queries = serde_json::to_value(infr_server::schema::Schemas::embedded().queries(None).unwrap()).unwrap();
    canned(vec![
        Canned::json("GET", "/v1/schema/queries", 200, queries),
        Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true, "schema": "infrensic.dashboard/1" })),
        now(),
        Canned::json("GET", "/v1/", 200, answer),
    ])
}

/// `/v1/now`: the end of the server's log is past K 7, the K every canned question is asked at.
fn now() -> Canned {
    Canned::json("GET", "/v1/now", 200, json!({ "v": TO, "k": 7, "project": { "name": "p", "version": 1 } }))
}

fn against(server: &CannedServer, args: &[&str]) -> Ran {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    s.infr_bare(args, &[("INFR_URL", &server.url), ("INFR_TOKEN_FILE", &file)], None)
}

const FROM: u64 = 1_800_000_000_000_000_000;
const TO: u64 = FROM + 3_600_000_000_000;

/// The last question a canned server was asked: not a schema or a check.
fn last_question(server: &CannedServer) -> String {
    let seen = server.seen.lock().unwrap();
    seen.iter().rev().find(|r| r.method == "GET" && !r.path.starts_with("/v1/schema/")).map(|r| r.path.clone()).unwrap()
}

#[test]
fn ask_builds_the_request_the_check_builds_for_every_query_of_every_type() {
    let doc: Value = serde_json::from_str(include_str!("../../../schema/examples/every-type.dashboard.json")).unwrap();
    let schemas = infr_server::schema::Schemas::embedded();
    let page = infr_server::schema::Page { from: FROM, to: TO, v: TO, k: 7, step_s: Some(15.0), over_time: false, project: Some("standin".into()), project_version: None };
    let mut queries: Vec<Value> = doc["variables"].as_array().unwrap().iter().map(|v| v["query"].clone()).collect();
    for p in doc["panels"].as_array().unwrap() {
        queries.extend(p["queries"].as_array().unwrap().iter().cloned());
    }
    assert!(queries.len() >= 15, "{}", queries.len());
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (FROM.to_string(), TO.to_string());
    let mut kinds = std::collections::BTreeSet::new();
    for (i, q) in queries.iter().enumerate() {
        // Each variable given a value, as the page puts it in before the request.
        let q: Value = serde_json::from_str(&q.to_string().replace("$route", "/api/orders").replace("$trace", &"0".repeat(32))).unwrap();
        let kind = q["kind"].as_str().unwrap();
        kinds.insert(kind.to_string());
        let binding = schemas.binding("infrensic.dashboard/1", kind).unwrap();
        let want = infr_server::schema::request_of(binding, &q, &page).unwrap();
        let server = every_question(json!({}));
        // As a panel's queries entry, from a file.
        let file = dir.path().join(format!("{i}.json"));
        std::fs::write(&file, q.to_string()).unwrap();
        let ran = against(&server, &["ask", "--query", file.to_str().unwrap(), "--project", "standin", "--from", &from, "--to", &to, "--k", "7"]);
        assert_eq!(ran.status, 0, "{q}: {}{}", ran.stdout, ran.stderr);
        assert_eq!(last_question(&server), want, "{q}, from a file");
        // And as its words: the kind and each field.
        let words = infr_cli::discover::ask_words(&q);
        let mut args = vec!["ask".to_string()];
        args.extend(shell_words(&words).into_iter().filter(|w| !w.starts_with("id=")));
        args.extend(["--project", "standin", "--from", &from, "--to", &to, "--k", "7"].map(String::from));
        let ran = against(&server, &args.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(ran.status, 0, "{words}: {}{}", ran.stdout, ran.stderr);
        assert_eq!(last_question(&server), want, "{words}, as words");
        // The check was sent the query as a dashboard holds it, at the project.
        let seen = server.seen.lock().unwrap();
        let check = seen.iter().find(|r| r.method == "POST").unwrap();
        assert_eq!(check.path, "/v1/check/dashboard?project=standin");
        let held: Value = serde_json::from_slice(&check.body).unwrap();
        assert_eq!(held["panels"][0]["queries"][0]["kind"], kind);
    }
    assert!(kinds.len() >= 6, "{kinds:?}");
}

// ---- Answers, as a person reads them. ----

#[test]
fn a_series_at_v_with_its_least_and_greatest_and_what_its_steps_add_to() {
    let (s, seed) = seeded();
    // The counters' first and last points: every step between has a value.
    let [from, to] = [seed.from + 40_000_000_000, seed.from + 200_000_000_000].map(|t| t.to_string());
    let ran = s.infr(&["ask", "app-series", "name=http_server_requests_total", "fn=increase", "part=web", "by=label.status_code", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    let text = ran.stdout;
    assert!(text.starts_with("app-series name=http_server_requests_total fn=increase part=web by=label.status_code of p at version 1: from "), "{text}");
    assert!(text.contains(", a step of 1 s\n2 series, each at V, and its least and greatest over the range, and what its steps add to:\n"), "{text}");
    let line = text.lines().find(|l| l.trim_start().starts_with("label.status_code=500")).unwrap();
    assert!(line.contains("  at V ") && line.contains("  least ") && line.contains("  greatest ") && line.contains("  in all "), "{line}");
    assert!(text.contains("\nall 2 at V: "), "{text}");
    let v = s.infr(&["ask", "app-series", "name=http_server_requests_total", "fn=increase", "part=web", "by=label.status_code", "--project", "p", "--from", &from, "--to", &to, "--json"]).json();
    let total: f64 = v["read"]["series"].as_array().unwrap().iter().map(|s| s["in_all"].as_f64().unwrap()).sum();
    assert!((total - 136.0).abs() < 1.0, "the counters rose by 80, 16 and 40: {total}");
    // A step outside the counter’s active range has no value and makes the total incomplete.
    let [from, to] = times(&seed);
    let gaps = s.infr(&["ask", "app-series", "name=http_server_requests_total", "fn=increase", "part=web", "by=label.status_code", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(gaps.status, 1, "{}", gaps.stdout);
    assert!(gaps.stdout.starts_with("NOT WHOLE: what follows is only what was answered, because\n  label.status_code=200: no total: "), "{}", gaps.stdout);
    assert!(gaps.stdout.contains(" steps inside the range have no value, the first at ") && !gaps.stdout.contains("in all 1"), "{}", gaps.stdout);
}

#[test]
fn groups_lines_and_traces_as_rows() {
    let (s, seed) = seeded();
    let [from, to] = times(&seed);
    let groups = s.infr(&["ask", "log-stats", "part=web", "by=attr.route", "agg=count", "agg=avg:attr.took", "where=attr.took?", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(groups.status, 0, "{}{}", groups.stdout, groups.stderr);
    assert!(groups.stdout.contains("\n1 group over the range:\n  attr.route  count  avg:attr.took\n  /a          12     12.5\n"), "{}", groups.stdout);
    // An aggregate with lines left out is not printed as a value, and the answer is not whole.
    let store = s.infr(&["ask", "log-stats", "part=all", "by=attr.route", "agg=avg:attr.took", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(store.status, 1, "{}{}", store.stdout, store.stderr);
    assert!(store.stdout.starts_with("NOT WHOLE: what follows is only what was answered, because\n  17 lines left out of avg:attr.took: their field was not a number, so it is of fewer lines\n\n"), "{}", store.stdout);
    assert!(store.stdout.contains("  /b          no value: 17 lines left out: their field was not a number\n"), "{}", store.stdout);
    // Lines past the page read are not the whole answer: said first, status 1.
    let lines = s.infr(&["ask", "app-logs", "part=web", "limit=5", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(lines.status, 1, "{}", lines.stderr);
    assert!(lines.stdout.starts_with("NOT WHOLE: what follows is only what was answered, because\n  more lines than these 5: the next page is not read\n\n"), "{}", lines.stdout);
    assert!(lines.stdout.contains("\n5 lines:\n"), "{}", lines.stdout);
    assert!(lines.stdout.lines().any(|l| l.contains(" UTC  INFO") && l.contains("  web  ")), "{}", lines.stdout);
    let traces = s.infr(&["ask", "traces", "part=web", "order=duration", "limit=20", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(traces.status, 0, "{}", traces.stderr);
    assert!(traces.stdout.contains("\n1 trace:\n  TRACE  "), "{}", traces.stdout);
    assert!(traces.stdout.contains(&seed.web_trace), "{}", traces.stdout);
    let trace = s.infr(&["ask", "trace", &format!("trace_id={}", seed.web_trace), "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(trace.status, 0, "{}", trace.stderr);
    assert!(trace.stdout.contains(&format!("\n2 spans of trace {}, from ", seed.web_trace)), "{}", trace.stdout);
    let values = s.infr(&["ask", "label-values", "metric=http_server_requests_total", "label=route", "part=web", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(values.status, 0, "{}", values.stderr);
    assert!(values.stdout.contains("\n2 values:\n  /a        2 streams\n  /healthz  1 stream\n"), "{}", values.stdout);
    // A whole answer of nothing is an answer: status 0, empty, and said in the window and K asked.
    let none = s.infr(&["ask", "log-stats", "part=web", "by=attr.route", "where=attr.route=/nowhere", "--project", "p", "--from", &from, "--to", &to]);
    assert_eq!(none.status, 0, "{}", none.stdout);
    assert!(none.stdout.ends_with(" UTC at K 111\n") && none.stdout.contains("\nno group: no line matched from 2027-01-15 08:00:00 UTC to "), "{}", none.stdout);
    let v = s.infr(&["ask", "log-stats", "part=web", "by=attr.route", "where=attr.route=/nowhere", "--project", "p", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!((v["complete"].clone(), v["empty"].clone()), (json!(true), json!(true)));
}

#[test]
fn json_gives_the_answer_whole_with_the_request_and_v_the_request_alone() {
    let (s, seed) = seeded();
    let [from, to] = times(&seed);
    let ran = s.infr(&["ask", "log-stats", "part=web", "agg=count", "--project", "p", "--from", &from, "--to", &to, "--json"]);
    assert_eq!(ran.status, 0);
    let v = ran.json();
    let request = v["request"].as_str().unwrap();
    assert_eq!(request, format!("/v1/app/logs/stats?part=web&agg=count&from={from}&to={to}&k={}&project=p&project_version=1", v["window"]["k"]));
    assert_eq!(v["query"], json!({ "kind": "log-stats", "part": "web", "agg": ["count"] }));
    assert_eq!(v["answer"]["groups"][0]["values"]["count"], 19, "the server's answer, whole");
    assert_eq!((v["complete"].as_bool(), v["said"].clone()), (Some(true), json!([])));
    let verbose = s.infr(&["ask", "log-stats", "part=web", "agg=count", "--project", "p", "--from", &from, "--to", &to, "-v"]);
    assert_eq!(verbose.stderr, format!("GET {request}\n"), "the path alone, with no header");
    assert!(!verbose.stderr.to_lowercase().contains("authorization"));
}

// ---- Refusals. ----

#[test]
fn a_query_a_dashboard_cannot_hold_is_refused_at_its_pointer() {
    let (s, _) = seeded();
    let ran = s.infr(&["ask", "app-series", "name=http_server_requests_total", "fn=rates", "--project", "p"]);
    assert_eq!(ran.status, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stderr.starts_with("infr: not taken (422): the query is not one a dashboard can hold: "), "{}", ran.stderr);
    assert!(ran.stderr.contains("\n  /fn  \"rates\" is not one of \"rate\", \"increase\" or 7 other candidates\n"), "{}", ran.stderr);
    let part = s.infr(&["ask", "app-series", "name=x", "part=nope", "--project", "p"]);
    assert_eq!(part.status, 1);
    assert!(part.stderr.contains("\n  /part  no part nope in project p: its parts are web, all, pg, stage\n"), "{}", part.stderr);
    let json = s.infr(&["ask", "app-series", "name=x", "part=nope", "--project", "p", "--json"]);
    assert_eq!((json.status, json.json()["problems"][0]["at"].as_str()), (1, Some("/part")));
}

#[test]
fn a_kind_or_field_not_there_and_a_query_file_that_is_not_one() {
    let (s, _) = seeded();
    let kind = s.infr(&["ask", "pie", "--project", "p"]);
    assert_eq!(kind.status, 2);
    assert!(kind.stderr.starts_with("infr: no query kind is named pie: the kinds are app-logs, app-series, "), "{}", kind.stderr);
    let field = s.infr(&["ask", "traces", "speed=fast", "--project", "p"]);
    assert_eq!((field.status, field.stderr.as_str()), (2, "infr: traces has no field speed: its fields are limit, or, order, part, where, workload\n"));
    let number = s.infr(&["ask", "traces", "limit=many", "--project", "p"]);
    assert_eq!((number.status, number.stderr.as_str()), (2, "infr: limit takes a number, not many\n"));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("q.json");
    std::fs::write(&file, "{ not json").unwrap();
    let bad = s.infr(&["ask", "--query", file.to_str().unwrap(), "--project", "p"]);
    assert_eq!(bad.status, 2);
    assert!(bad.stderr.starts_with(&format!("infr: the query in {} is not JSON: ", file.display())), "{}", bad.stderr);
    std::fs::write(&file, "[1]").unwrap();
    let bad = s.infr(&["ask", "--query", file.to_str().unwrap(), "--project", "p"]);
    assert!(bad.stderr.contains("is a JSON object with its kind"), "{}", bad.stderr);
    let project = s.infr(&["ask", "traces", "--project", "zz"]);
    assert_eq!((project.status, project.stderr.as_str()), (4, "infr: refused (404): no project named zz\n"));
}

#[test]
fn the_servers_refusal_of_the_question_is_passed_on() {
    let queries = serde_json::to_value(infr_server::schema::Schemas::embedded().queries(None).unwrap()).unwrap();
    let server = canned(vec![
        Canned::json("GET", "/v1/schema/queries", 200, queries),
        Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true })),
        now(),
        Canned::json("GET", "/v1/app/series", 503, json!({ "error": "the database is not answering" })),
    ]);
    let (from, to) = (FROM.to_string(), TO.to_string());
    let ran = against(&server, &["ask", "app-series", "name=x", "--project", "p", "--from", &from, "--to", &to, "--k", "7"]);
    assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.as_str()), (5, "", "infr: not now (503): the database is not answering\n"));
}

// A query and inline fields are mutually exclusive. Explicit null values are invalid.
#[test]
fn a_query_and_fields_beside_it_or_a_null_are_refused_and_nothing_is_asked() {
    let server = every_question(json!({}));
    let s = Server::start();
    let c = infr_cli::client::Client::new(infr_cli::client::Sources { url: Some(server.url.clone()), token_file: Some(s.token_file.clone()), ..Default::default() });
    let refused = |args: Value| {
        let a = infr_cli::ops::Args::from_value(args)?;
        infr_cli::ops::ask(&c, &a)
    };
    let r = refused(json!({ "project": "p", "query": "{\"kind\": \"app-series\", \"name\": \"x\"}", "fields": ["where=label.route=/a"] })).unwrap_err();
    assert_eq!((r.exit.code(), r.error.as_str()), (2, "give a query whole (query), or its kind and its fields (kind and fields), not both: fields are never left out of a query"));
    let r = refused(json!({ "project": "p", "kind": "app-series", "fields": null })).unwrap_err();
    assert_eq!((r.exit.code(), r.error.as_str()), (2, "fields is null: give it a value of its type, or leave it out"));
    let r = refused(json!({ "project": "p", "kind": "app-series", "fields": "name=x" })).unwrap_err();
    assert_eq!((r.exit.code(), r.error.as_str()), (2, "fields takes a list of text"));
    assert!(server.seen.lock().unwrap().iter().all(|r| r.path.starts_with("/v1/schema/")), "a refused call asks no question: {:?}", server.seen.lock().unwrap().iter().map(|r| r.path.clone()).collect::<Vec<_>>());
    // The query alone is asked.
    assert!(refused(json!({ "project": "p", "query": "{\"kind\": \"app-series\", \"name\": \"x\"}", "from": FROM, "to": TO, "k": 7 })).is_ok());
}

// ---- What an answer says of itself, in words. ----

fn series_answer(refused: Value) -> Value {
    json!({ "k": 7, "from": FROM, "to": TO, "step_s": 15.0, "available_from": FROM, "steps": [TO - 15_000_000_000, TO], "series": [{ "labels": {}, "values": [1.5, 2.5] }], "refused": refused, "ties": [] })
}

#[test]
fn a_refused_stream_a_cut_answer_and_rows_before_retention_are_said_and_not_whole() {
    let (from, to) = (FROM.to_string(), TO.to_string());
    let args = |kind: &'static str| vec!["ask", kind, "--project", "p", "--from", from.as_str(), "--to", to.as_str(), "--k", "7"];
    let refused = every_question(series_answer(json!([{ "labels": { "route": "/a" }, "why": "more than 1,000 streams" }])));
    let mut a = args("app-series");
    a.insert(2, "name=x");
    let ran = against(&refused, &a);
    assert_eq!(ran.status, 1, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.starts_with("NOT WHOLE: what follows is only what was answered, because\n  a stream of the answer was refused: more than 1,000 streams\n\napp-series name=x of p: "), "{}", ran.stdout);
    assert!(ran.stdout.contains("  (one series)  at V no value: a stream of the answer was refused: more than 1,000 streams  least 1.5  greatest 2.5\n"), "never a value from part of the streams: {}", ran.stdout);
    // Whole, the same answer reads at V.
    let whole = against(&every_question(series_answer(json!([]))), &a);
    assert_eq!(whole.status, 0, "{}", whole.stdout);
    assert!(whole.stdout.contains("  (one series)  at V 2.5  least 1.5  greatest 2.5\n"), "{}", whole.stdout);
    // Rows before the server's retention.
    let mut gone = series_answer(json!([]));
    gone["available_from"] = json!(FROM + 60_000_000_000);
    let ran = against(&every_question(gone), &a);
    assert_eq!(ran.status, 1);
    assert!(ran.stdout.contains("  rows before 2027-01-15 08:01:00 UTC are past the server's retention: what the range held before then is gone\n"), "{}", ran.stdout);
    // Groups cut at the server's bound, with no limit asked: their total is not known.
    let cut = every_question(json!({ "k": 7, "from": FROM, "to": TO, "step_s": null, "steps": [FROM], "aggs": ["count"], "groups": [{ "by": { "attr.route": "/a" }, "values": { "count": 3 }, "left_out": {} }, { "by": { "attr.route": "/b" }, "values": { "count": 4 }, "left_out": {} }], "truncated": true, "ties": [] }));
    let mut a = args("log-stats");
    a.insert(2, "by=attr.route");
    let ran = against(&cut, &a);
    assert_eq!(ran.status, 1, "{}", ran.stdout);
    assert!(ran.stdout.contains("  the answer was cut at the server's bound: more groups were found than it gives\n"), "{}", ran.stdout);
    assert!(ran.stdout.contains("all 2: count no value: the answer was cut short: its total is not known\n"), "never a total of part of the groups: {}", ran.stdout);
    // The same, cut at the limit asked: the first of more, which is not the whole answer.
    a.insert(3, "limit=2");
    let ran = against(&cut, &a);
    assert_eq!(ran.status, 1, "{}", ran.stdout);
    assert!(ran.stdout.starts_with("NOT WHOLE: what follows is only what was answered, because\n  the first 2 groups, at the query's limit: more were found, and are not in this answer\n"), "{}", ran.stdout);
}

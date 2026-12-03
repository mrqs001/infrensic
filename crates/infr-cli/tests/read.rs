//! `infr schema`, `infr dashboard get`, `infr dashboard history` and
//! `infr generate --dry`, against the API on the memory store, and their refusals.

mod common;

use common::*;
use serde_json::{Value, json};

/// A request of the API as an owner's script makes it, with the owner's token: for writing what
/// a test then reads with infr.
fn api(s: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut request = ureq::http::Request::builder().method(method).uri(format!("{}{path}", s.url)).header("authorization", format!("Bearer {}", s.token()));
    for (k, v) in headers {
        request = request.header(*k, *v);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut answer = agent.run(request.body(body.as_bytes().to_vec()).unwrap()).unwrap();
    (answer.status().as_u16(), answer.body_mut().read_to_string().unwrap())
}

/// A dashboard of project `p` whose text has its own spacing, which no formatter would give.
fn odd_text(title: &str) -> String {
    format!("{{\"schema\":   \"infrensic.dashboard/1\",\n\t\"title\": \"{title}\" , \"project\":\"p\",\n  \"panels\": [] }}\n\n")
}

/// The project `p` with its starter overview at version 1, then versions 2 and 3 of odd text.
fn three_versions(s: &Server) -> (String, String) {
    s.with_projects();
    let (two, three) = (odd_text("Two"), odd_text("Three"));
    assert_eq!(api(s, "PUT", "/v1/projects/p/dashboards/overview?note=the%20second", &[("if-match", "\"1\"")], &two).0, 200);
    assert_eq!(api(s, "PUT", "/v1/projects/p/dashboards/overview?note=the%20third", &[("if-match", "\"2\"")], &three).0, 200);
    (two, three)
}

// ---- schema ----

#[test]
fn schema_gives_the_whole_bundle() {
    let s = Server::start();
    let ran = s.infr(&["schema", "--json"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let v = ran.json();
    assert_eq!(v["what"], Value::Null);
    assert_eq!(v["dashboard"]["x-version"], "infrensic.dashboard/1");
    assert_eq!(v["panels"].as_object().unwrap().len(), 12, "the twelve panel types");
    let queries = v["queries"].as_object().unwrap();
    assert!(queries.len() >= 11, "{:?}", queries.keys());
    assert_eq!(queries["app-series"]["x-binding"]["route"], "/v1/app/series");
    assert_eq!(v["example"]["panels"].as_array().unwrap().len(), 12, "every-type.dashboard.json, all twelve types");
    let text = s.infr(&["schema"]);
    assert_eq!(text.status, 0);
    assert!(text.stdout.contains("12 panel types:\n"), "{}", text.stdout);
    assert!(text.stdout.contains("  bars "), "{}", text.stdout);
    let series = text.stdout.lines().find(|l| l.trim_start().starts_with("app-series")).unwrap();
    assert!(series.contains("GET /v1/app/series") && series.contains("name fn q agg"), "{series}");
}

#[test]
fn schema_gives_one_part_or_one_name() {
    let s = Server::start();
    let panels = s.infr(&["schema", "panels", "--json"]).json();
    assert!(panels.get("queries").is_none() && panels.get("dashboard").is_none());
    assert_eq!(panels["panels"].as_object().unwrap().len(), 12);
    // A query kind alone: its schema whole, binding and all, as text and as JSON.
    let one = s.infr(&["schema", "app-series", "--json"]).json();
    assert_eq!(one["what"], "app-series");
    assert!(one.get("panels").is_none());
    assert_eq!(one["queries"]["app-series"]["x-binding"]["route"], "/v1/app/series");
    let text = s.infr(&["schema", "app-series"]);
    let parsed: Value = serde_json::from_str(&text.stdout).unwrap();
    assert_eq!(parsed, one["queries"]["app-series"]);
    // trace is a panel type and a query kind: both, unless one is named.
    let both = s.infr(&["schema", "trace", "--json"]).json();
    assert!(both["panels"]["trace"].is_object() && both["queries"]["trace"].is_object());
    let text = s.infr(&["schema", "trace"]).stdout;
    assert!(text.contains("the panel type trace:\n") && text.contains("the query kind trace:\n"), "{text}");
    let query = s.infr(&["schema", "query/trace", "--json"]).json();
    assert!(query.get("panels").is_none() && query["queries"]["trace"].is_object());
    let panel = s.infr(&["schema", "panel/trace", "--json"]).json();
    assert!(panel.get("queries").is_none() && panel["panels"]["trace"].is_object());
    let dashboard = s.infr(&["schema", "dashboard"]);
    assert_eq!(serde_json::from_str::<Value>(&dashboard.stdout).unwrap()["x-version"], "infrensic.dashboard/1");
    let example = s.infr(&["schema", "example"]);
    assert_eq!(example.stdout, format!("{}\n", serde_json::to_string_pretty(&serde_json::from_str::<Value>(infr_cli::read::EVERY_TYPE).unwrap()).unwrap()));
}

#[test]
fn schema_refuses_a_name_it_does_not_have() {
    let s = Server::start();
    let ran = s.infr(&["schema", "pie"]);
    assert_eq!(ran.status, 2, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: no panel type or query kind is named pie: the panel types are bars, "), "{}", ran.stderr);
    assert!(ran.stderr.contains("; the query kinds are app-logs, app-series, "), "{}", ran.stderr);
    let ran = s.infr(&["schema", "panel/app-series"]);
    assert_eq!(ran.status, 2);
    assert!(ran.stderr.starts_with("infr: no panel type is named app-series"), "{}", ran.stderr);
    let json = s.infr(&["schema", "pie", "--json"]).json();
    assert_eq!((json["exit"].clone(), json["status"].clone()), (json!(2), Value::Null));
}

#[test]
fn schema_with_no_server_is_not_now() {
    let s = Server::start();
    let url = format!("http://127.0.0.1:{}", closed_port());
    let file = s.token_file.display().to_string();
    let ran = s.infr_bare(&["schema"], &[("INFR_URL", &url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 5, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: not now: no answer from"), "{}", ran.stderr);
}

// ---- dashboard get ----

#[test]
fn get_prints_the_text_byte_for_byte_and_says_its_version() {
    let s = Server::start();
    let (_, three) = three_versions(&s);
    let ran = s.infr(&["dashboard", "get", "p", "overview"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, three, "the stored text, unchanged");
    assert_eq!(ran.stderr, "version 3 of overview in p\n");
    let json = s.infr(&["dashboard", "get", "p", "overview", "--json"]).json();
    assert_eq!(json, json!({ "project": "p", "slug": "overview", "version": 3, "bytes": three.len(), "text": three, "output": null }));
}

#[test]
fn get_reads_a_version_kept_before() {
    let s = Server::start();
    let (two, _) = three_versions(&s);
    let ran = s.infr(&["dashboard", "get", "p", "overview", "--version", "2"]);
    assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.as_str()), (0, two.as_str(), "version 2 of overview in p\n"));
}

#[test]
fn get_writes_the_text_to_a_file() {
    let s = Server::start();
    let (two, three) = three_versions(&s);
    let file = s.home.path().join("o.json");
    let path = file.display().to_string();
    let ran = s.infr(&["dashboard", "get", "p", "overview", "-o", &path]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(std::fs::read(&file).unwrap(), three.as_bytes());
    assert_eq!(ran.stdout, format!("version 3 of overview in p, {} bytes, written to {path}\n", three.len()));
    assert_eq!(ran.stderr, "");
    // Again over it, as a person runs it twice.
    let again = s.infr(&["dashboard", "get", "p", "overview", "--version", "2", "-o", &path]);
    assert_eq!(again.status, 0);
    assert_eq!(std::fs::read(&file).unwrap(), two.as_bytes());
    let nowhere = s.home.path().join("no/such/dir/o.json").display().to_string();
    let refused = s.infr(&["dashboard", "get", "p", "overview", "-o", &nowhere]);
    assert_eq!(refused.status, 2);
    assert!(refused.stderr.starts_with(&format!("infr: {nowhere} is not written: ")), "{}", refused.stderr);
}

#[test]
fn get_refuses_in_the_servers_words() {
    let s = Server::start();
    s.with_projects();
    for (args, words) in [
        (vec!["p", "nope"], "infr: refused (404): no dashboard nope in the project p\n"),
        (vec!["zz", "overview"], "infr: refused (404): no project named zz\n"),
        (vec!["p", "overview", "--version", "9"], "infr: refused (404): the dashboard overview has no version 9\n"),
    ] {
        let mut all = vec!["dashboard", "get"];
        all.extend(args);
        let ran = s.infr(&all);
        assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.as_str()), (4, "", words), "{all:?}");
    }
    let json = s.infr(&["dashboard", "get", "p", "nope", "--json"]).json();
    assert_eq!(json, json!({ "error": "no dashboard nope in the project p", "status": 404, "exit": 4 }));
}

#[test]
fn get_refuses_an_answer_that_is_not_json() {
    // A server with the page and not the route answers the page's own file.
    let page = canned(vec![Canned { method: "GET", path: "/v1/projects/p/dashboards/overview", status: 200, content_type: "text/html", body: "<!doctype html>".into(), headers: vec![("etag", "\"1\"".into())] }]);
    let s = Server::start();
    let file = s.token_file.display().to_string();
    let ran = s.infr_bare(&["dashboard", "get", "p", "overview"], &[("INFR_URL", &page.url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 4, "{}", ran.stderr);
    assert!(ran.stderr.contains("is not JSON (text/html)"), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
}

/// The words `dashboard get` refuses a text that holds a token with.
fn holds_a_token(version: u64, given: &str) -> String {
    format!("infr: the text of version {version} of overview in p holds a token this infr holds, so it is not {given}: a dashboard is no place for a token. Save a version without it, then read that one\n")
}

#[test]
fn get_refuses_a_text_that_holds_the_token_before_it_opens_the_file() {
    let s = Server::start();
    let (_, three) = three_versions(&s);
    // The token as it is, and with its eleventh character written as a JSON escape: the text's
    // bytes do not hold it then, and the title it decodes to does.
    let t = s.token();
    let escaped = format!("{}\\u{:04x}{}", &t[..10], t.as_bytes()[10], &t[11..]);
    for (base, title) in [(3, format!("Four {}", s.token())), (4, format!("Five {escaped}"))] {
        let text = odd_text(&title);
        assert_eq!(text.contains(s.token()), base == 3);
        assert_eq!(api(&s, "PUT", "/v1/projects/p/dashboards/overview?note=n", &[("if-match", &format!("\"{base}\""))], &text).0, 200);
        let version = base + 1;
        // To a file not there: refused with status 4, and the file is never made.
        let file = s.home.path().join(format!("new-{version}.json"));
        let path = file.display().to_string();
        let ran = s.infr(&["dashboard", "get", "p", "overview", "-o", &path]);
        assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.clone()), (4, "", holds_a_token(version, &format!("written to {path}"))), "{title}");
        assert!(!file.exists(), "{path} was made");
        // To a file that is there: it keeps what it held.
        let kept = s.home.path().join("kept.json");
        std::fs::write(&kept, &three).unwrap();
        let ran = s.infr(&["dashboard", "get", "p", "overview", "-o", &kept.display().to_string()]);
        assert_eq!(ran.status, 4, "{ran:?}");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), three);
        // On standard output, and as JSON, it is refused the same way: never given with a hole.
        let ran = s.infr(&["dashboard", "get", "p", "overview"]);
        assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.clone()), (4, "", holds_a_token(version, "given")));
        let ran = s.infr(&["dashboard", "get", "p", "overview", "--json"]);
        assert_eq!((ran.status, ran.json()["exit"].clone(), ran.json()["status"].clone()), (4, json!(4), Value::Null));
        // The version before, which holds none, is given as it is.
        let ran = s.infr(&["dashboard", "get", "p", "overview", "--version", "3"]);
        assert_eq!((ran.status, ran.stdout.as_str()), (0, three.as_str()));
    }
}

/// A server that answers each request with a dashboard at version 7, its body in HTTP/1.1's
/// chunked coding, each chunk written on its own after a pause.
fn chunked(parts: Vec<String>) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: \"7\"\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n");
            for p in &parts {
                _ = stream.write_all(format!("{:x}\r\n{p}\r\n", p.len()).as_bytes()).and_then(|()| stream.flush());
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ = stream.write_all(b"0\r\n\r\n");
        }
    });
    url
}

#[test]
fn get_refuses_a_token_that_came_in_two_chunks() {
    let s = Server::start();
    let text = odd_text(&format!("Split {}", s.token()));
    let at = text.find(s.token()).unwrap() + 30;
    let url = chunked(vec![text[..at].to_string(), text[at..].to_string()]);
    let file = s.home.path().join("o.json");
    let path = file.display().to_string();
    let token_file = s.token_file.display().to_string();
    let ran = s.infr_bare(&["dashboard", "get", "p", "overview", "-o", &path], &[("INFR_URL", &url), ("INFR_TOKEN_FILE", &token_file)], None);
    assert_eq!((ran.status, ran.stderr.clone()), (4, holds_a_token(7, &format!("written to {path}"))), "{ran:?}");
    assert!(!file.exists());
}

// ---- dashboard history ----

#[test]
fn history_lists_versions_newest_first_by_the_page() {
    let s = Server::start();
    three_versions(&s);
    let json = s.infr(&["dashboard", "history", "p", "overview", "--json"]).json();
    let versions = json["versions"].as_array().unwrap();
    assert_eq!(versions.iter().map(|v| v["version"].as_u64().unwrap()).collect::<Vec<_>>(), vec![3, 2, 1]);
    assert_eq!((versions[0]["author"].as_str(), versions[0]["note"].as_str()), (Some("owner"), Some("the third")));
    assert_eq!((versions[2]["author"].as_str(), versions[2]["note"].as_str()), (Some("infrensic"), Some("made with the project")));
    assert!(versions[0]["at_ns"].as_u64().unwrap() > 0);
    assert_eq!(json["next"], Value::Null);

    let page = s.infr(&["dashboard", "history", "p", "overview", "--limit", "2"]);
    assert_eq!(page.status, 0, "{}", page.stderr);
    let lines: Vec<&str> = page.stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{}", page.stdout);
    assert!(lines[0].starts_with("3  20") && lines[0].ends_with(" UTC  owner  the third"), "{}", lines[0]);
    assert!(lines[1].starts_with("2  ") && lines[1].ends_with("owner  the second"), "{}", lines[1]);
    assert_eq!(lines[2], "older versions: infr dashboard history p overview --before 2");
    let older = s.infr(&["dashboard", "history", "p", "overview", "--before", "2"]);
    let lines: Vec<&str> = older.stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{}", older.stdout);
    assert!(lines[0].starts_with("1  ") && lines[0].ends_with("infrensic  made with the project"), "{}", lines[0]);
}

#[test]
fn history_refuses_in_the_servers_words() {
    let s = Server::start();
    s.with_projects();
    let ran = s.infr(&["dashboard", "history", "p", "nope"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no dashboard nope in the project p\n"));
    let ran = s.infr(&["dashboard", "history", "p", "overview", "--limit", "999"]);
    assert_eq!(ran.status, 4);
    assert_eq!(ran.stderr, "infr: refused (400): limit takes a whole number from 1 to 200, not \"999\"\n");
}

// ---- generate --dry ----

#[test]
fn generate_dry_gives_the_evidence_and_the_document_and_writes_nothing() {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    // An HTTP server's request counter: the one kind of counter the generator makes request panels of.
    let t = |secs: u64| seed.from + secs * 1_000_000_000;
    let web = [("service.name", "web"), ("k8s.namespace.name", "lab")];
    let rising = |per: f64| (0..=8).map(|i| (t(40 + i * 20), i as f64 * per)).collect::<Vec<_>>();
    s.run(async {
        for (route, status, per) in [("/a", "200", 10.0), ("/a", "500", 2.0)] {
            seed::send(&*s.store, &seed.p_web, infr_server::otlp::Signal::Metrics, seed::counter_request(&web, "http_server_requests_total", &[("route", route), ("status_code", status)], t(30), &rising(per))).await;
        }
    });
    let (from, to) = (seed.from.to_string(), seed.to.to_string());
    let before = s.infr(&["dashboard", "history", "p", "overview", "--json"]).json();
    let json = s.infr(&["generate", "p", "--dry", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!(json["why_not"], Value::Null);
    assert_eq!(json["evidence"]["complete"], true, "{}", json["evidence"]);
    assert_eq!((json["from"].as_u64(), json["to"].as_u64()), (Some(seed.from), Some(seed.to)));
    assert_eq!(json["document"]["schema"], "infrensic.dashboard/1");
    let text = s.infr(&["generate", "p", "--dry", "--from", &from, "--to", &to]);
    assert_eq!(text.status, 0, "{}", text.stderr);
    assert!(text.stdout.starts_with("p at project version 1, K "), "{}", text.stdout);
    assert!(text.stdout.contains(": complete\n"), "{}", text.stdout);
    let head = text.stdout.lines().find(|l| l.starts_with("PART ")).unwrap();
    assert!(head.split_whitespace().eq(["PART", "WHAT", "NAME", "SEEN", "IDLE"]), "{head}");
    assert!(text.stdout.lines().any(|l| l.starts_with("web (source)") && l.contains("counter") && l.contains("http_server_requests_total")), "{}", text.stdout);
    assert!(text.stdout.lines().any(|l| l.starts_with("stage (none)") && l.contains("nothing") && l.ends_with("idle")), "{}", text.stdout);
    assert!(text.stdout.contains("the generator would write \"P\", "), "{}", text.stdout);
    assert!(text.stdout.contains("nothing is written: infr generate PROJECT writes it"), "{}", text.stdout);
    // Nothing was written.
    assert_eq!(s.infr(&["dashboard", "history", "p", "overview", "--json"]).json(), before);
}

#[test]
fn generate_dry_says_why_it_would_write_nothing() {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    // Two lines suffice for a log rate.
    let with_lines = s.infr(&["generate", "q", "--dry", "--from", &seed.from.to_string(), "--to", &seed.to.to_string(), "--json"]).json();
    assert_eq!(with_lines["document"]["panels"][0]["id"], "log-rates");
    // The following window contains no lines to measure.
    let (from, to) = (seed.to.to_string(), (seed.to + 300_000_000_000).to_string());
    let ran = s.infr(&["generate", "q", "--dry", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout.contains("the generator would write nothing: nothing the project sent in this window makes a panel"), "{}", ran.stdout);
    let json = s.infr(&["generate", "q", "--dry", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!(json["document"], Value::Null);
    assert!(json["why_not"].as_str().unwrap().starts_with("nothing the project sent"));
}

#[test]
fn generate_dry_on_a_server_that_does_not_generate_yet() {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    let now = Canned::json("GET", "/v1/now", 200, json!({ "v": 10_000_000_000_000u64, "k": 5, "project": { "name": "p", "version": 1 } }));
    // No route: a bare 404, as the API alone answers it; and the page's own file, as the API
    // with the page beside it does.
    let bare = Canned { method: "GET", path: "/v1/projects/p/generated", status: 404, content_type: "text/plain", body: String::new(), headers: vec![] };
    let page = Canned { status: 200, content_type: "text/html", body: "<!doctype html>".into(), ..bare.clone() };
    for answer in [bare, page] {
        let old = canned(vec![answer, now.clone()]);
        let ran = s.infr_bare(&["generate", "p", "--dry"], &[("INFR_URL", &old.url), ("INFR_TOKEN_FILE", &file)], None);
        assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: this server does not generate yet: it has no GET /v1/projects/{name}/generated\n"));
        let asked = old.seen.lock().unwrap().iter().map(|r| r.path.clone()).find(|p| p.contains("generated")).unwrap();
        assert_eq!(asked, "/v1/projects/p/generated?from=6400000000000&to=10000000000000&k=5", "the hour before V, at K");
    }
}

#[test]
fn generate_dry_passes_on_the_servers_refusals() {
    let s = Server::start();
    s.with_projects();
    let ran = s.infr(&["generate", "zz", "--dry"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no project named zz\n"));
    let file = s.token_file.display().to_string();
    let busy = canned(vec![Canned::json("GET", "/v1/projects/p/generated", 503, json!({ "error": "the database is not answering" })), Canned::json("GET", "/v1/now", 200, json!({ "v": 2_000_000_000_000u64, "k": 5 }))]);
    let ran = s.infr_bare(&["generate", "p", "--dry", "--json"], &[("INFR_URL", &busy.url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 5);
    assert_eq!(ran.json(), json!({ "error": "the database is not answering", "status": 503, "exit": 5 }));
}

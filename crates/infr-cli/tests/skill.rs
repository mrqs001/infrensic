//! `skills/infrensic/SKILL.md`: `infr skill` prints it byte for byte, `infr skill
//! install` writes it, and what it teaches holds on the test server.
//!
//! The skill is read as a script: each ```sh fence is run in order, one `infr` command a line, in
//! a directory of its own, against an orchard of the lab's shape seeded on the test server
//! (`orchard()`); a ```sh lab fence needs the lab's kept hour, and only parses; each ```json FILE
//! fence is written to FILE there first, and passes the server's dashboard check.

mod common;

use std::path::Path;

use common::*;
use infr_server::otlp::Signal;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint, Metric, ResourceMetrics, ScopeMetrics, metric::Data};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use serde_json::{Value, json};

const SKILL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills/infrensic/SKILL.md");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn skill() -> String {
    std::fs::read_to_string(SKILL).unwrap()
}

// ---- An orchard of the lab's shape, sent in the hour before now. ----

const ORCHARD: &str = r#"{ "schema": "infrensic.project/1", "name": "orchard", "title": "Orchard", "parts": [
  { "id": "backend", "source": { "service.name": "orchard-api" } },
  { "id": "frontend", "source": { "service.name": "orchard-frontend" } },
  { "id": "importer", "source": { "service.name": "orchard-importer" } },
  { "id": "people", "title": "People" } ], "landing": "overview" }"#;

const S: u64 = 1_000_000_000;
const ROUTES: [&str; 4] = ["/api/orders", "/api/customers/{id}", "/api/search", "/healthz"];

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::StringValue(v.into())) }), ..Default::default() }
}

/// A cumulative histogram of one source by its labels, which the seeds' has none of.
fn histogram(resource: &[(&str, &str)], name: &str, labels: &[(&str, &str)], bounds: &[f64], start: u64, points: &[(u64, Vec<u64>)]) -> Vec<u8> {
    let data_points = points.iter().map(|(t, counts)| HistogramDataPoint { attributes: labels.iter().map(|(k, v)| kv(k, v)).collect(), start_time_unix_nano: start, time_unix_nano: *t, count: counts.iter().sum(), explicit_bounds: bounds.to_vec(), bucket_counts: counts.clone(), ..Default::default() }).collect();
    let metric = Metric { name: name.into(), unit: "s".into(), data: Some(Data::Histogram(Histogram { data_points, aggregation_temporality: 2 })), ..Default::default() };
    let resource = Some(Resource { attributes: resource.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() });
    ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource, scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

/// The test server with orchard: backend sends a request counter and a duration histogram by
/// route and status, and request lines with a numeric `duration_ms` and a client's address;
/// frontend sends access lines with `request_time`; importer a few lines; people nothing. Its
/// landing, `overview`, is the lab's, `schema/examples/orchard.dashboard.json`.
fn orchard() -> Server {
    let s = Server::start();
    let now = infr_server::otlp_http::now_ns();
    // From 40 minutes to 1 minute before now, every 15 s.
    let first = now - 40 * 60 * S;
    let ticks: Vec<u64> = (0..=156).map(|i| first + i * 15 * S).collect();
    let api = [("service.name", "orchard-api")];
    let front = [("service.name", "orchard-frontend")];
    let importer = [("service.name", "orchard-importer")];
    let app = infr_server::api::router(std::sync::Arc::clone(&s.store), TENANT.into(), "t".into());
    s.run(async {
        seed::make_project(&app, ORCHARD).await;
        let sender = seed::sender_of(&*s.store, TENANT, "orchard-lab", 0x0c4a, "", Some("orchard")).await;
        for (route, status, per_s) in [(ROUTES[0], "200", 3.0), (ROUTES[0], "500", 0.2), (ROUTES[1], "200", 2.0), (ROUTES[1], "404", 0.3), (ROUTES[2], "200", 1.0), (ROUTES[3], "200", 1.0)] {
            let points: Vec<(u64, f64)> = ticks.iter().enumerate().map(|(i, t)| (*t, i as f64 * 15.0 * per_s)).collect();
            seed::send(&*s.store, &sender, Signal::Metrics, seed::counter_request(&api, "orchard_http_server_requests_total", &[("route", route), ("status_code", status)], first - 15 * S, &points)).await;
        }
        let bounds = [0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0];
        for (route, per_tick) in [(ROUTES[0], [0, 10, 20, 10, 3, 1, 1, 0]), (ROUTES[1], [5, 10, 10, 3, 1, 1, 0, 0]), (ROUTES[2], [0, 0, 2, 3, 5, 4, 1, 0])] {
            let points: Vec<(u64, Vec<u64>)> = ticks.iter().enumerate().map(|(i, t)| (*t, per_tick.iter().map(|c| c * i as u64).collect())).collect();
            seed::send(&*s.store, &sender, Signal::Metrics, histogram(&api, "orchard_http_server_request_duration_seconds", &[("route", route), ("status_code", "200")], &bounds, first - 15 * S, &points)).await;
        }
        let took = ["35", "120", "480", "1500"];
        let ips = ["192.0.2.7", "192.0.2.8", "198.51.100.4", "203.0.113.9"];
        let api_lines: Vec<(u64, Vec<(&str, &str)>)> = ticks.iter().enumerate().map(|(i, t)| (*t, vec![("event_name", "http_request_completed"), ("route", ROUTES[i % 3]), ("duration_ms", took[i % 4]), ("status_code", if i % 9 == 0 { "500" } else { "200" }), ("client_ip", ips[i % 4])])).collect();
        seed::send(&*s.store, &sender, Signal::Logs, seed::lines_request(&api, &api_lines)).await;
        let front_lines: Vec<(u64, Vec<(&str, &str)>)> = ticks.iter().enumerate().map(|(i, t)| (*t, vec![("event_name", "frontend_access"), ("route", "/"), ("request_time", ["0.01", "0.2", "1.4"][i % 3]), ("client_ip", ips[i % 4])])).collect();
        seed::send(&*s.store, &sender, Signal::Logs, seed::lines_request(&front, &front_lines)).await;
        let import_lines: Vec<(u64, Vec<(&str, &str)>)> = ticks.iter().step_by(4).map(|t| (*t, vec![("event_name", "import_batch")])).collect();
        seed::send(&*s.store, &sender, Signal::Logs, seed::lines_request(&importer, &import_lines)).await;
        for (n, t) in ticks.iter().step_by(10).enumerate() {
            let trace = format!("{:032x}", 0xb000 + n);
            seed::send(&*s.store, &sender, Signal::Traces, seed::spans_request(&api, &trace, &[(1, None, *t, (40 + 90 * (n as u64 % 5)) * 1_000_000)])).await;
        }
    });
    let landing = std::fs::read_to_string(format!("{ROOT}/schema/examples/orchard.dashboard.json")).unwrap();
    let made = http(&s, "PUT", "/v1/projects/orchard/dashboards/overview?note=the+lab%27s+landing", &[("if-match", "\"1\"")], &landing);
    assert_eq!(made.0, 200, "{}", made.1);
    s
}

/// A `PUT` or `POST` to the test server with the owner's token: its status and text.
fn http(s: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut r = ureq::http::Request::builder().method(method).uri(format!("{}{path}", s.url)).header("authorization", format!("Bearer {}", s.token())).header("content-type", "application/json");
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    let mut answer = agent.run(r.body(body.to_string()).unwrap()).unwrap();
    (answer.status().as_u16(), answer.body_mut().read_to_string().unwrap())
}

// ---- The skill read as a script. ----

/// One step of the skill: a fence's line, or a fence's file.
#[derive(Debug)]
enum Step {
    /// A line of a ```sh fence: run on the test server, and done (status 0).
    Run { line: String, args: Vec<String> },
    /// A line of a ```sh lab fence: it needs the lab's kept hour, so it only parses.
    Lab { line: String, args: Vec<String> },
    /// A ```json fence, written to its file (when it names one) and checked.
    File { name: Option<String>, text: String, at: usize },
}

/// The steps of the skill, in order; and each `infr …` of its text outside the fences, with its
/// line. Panics, naming the line, on a fence of a kind the skill does not use, or a command line
/// that is not one infr command a shell would run as written.
fn script(skill: &str) -> (Vec<Step>, Vec<(usize, Vec<String>)>) {
    let (mut steps, mut inline) = (Vec::new(), Vec::new());
    let mut fence: Option<(String, usize, String)> = None;
    for (n, line) in skill.lines().enumerate().map(|(i, l)| (i + 1, l)) {
        match (&mut fence, line.strip_prefix("```")) {
            (None, Some(info)) => fence = Some((info.trim().to_string(), n, String::new())),
            (Some((info, at, text)), Some("")) => {
                let (info, at, text) = (info.clone(), *at, std::mem::take(text));
                fence = None;
                let mut kind = info.split_whitespace();
                match (kind.next(), kind.next(), kind.next()) {
                    (Some("text"), None, None) => {}
                    (Some("json"), name, None) => steps.push(Step::File { name: name.map(str::to_string), text, at }),
                    (Some("sh"), lab, None) if lab.is_none() || lab == Some("lab") => {
                        for (i, l) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                            let args = words(l).filter(|w| w.first().map(String::as_str) == Some("infr")).unwrap_or_else(|| panic!("SKILL.md line {}: a command line is one infr command, as a shell runs it: {l}", at + 1 + i));
                            let args = args[1..].to_vec();
                            steps.push(if lab.is_some() { Step::Lab { line: l.into(), args } } else { Step::Run { line: l.into(), args } });
                        }
                    }
                    _ => panic!("SKILL.md line {at}: a fence is ```sh, ```sh lab, ```json [FILE] or ```text, not ```{info}"),
                }
            }
            (Some((_, _, text)), _) => {
                text.push_str(line);
                text.push('\n');
            }
            (None, None) => {
                for span in line.split('`').skip(1).step_by(2).filter(|s| s.starts_with("infr ") || *s == "infr") {
                    let args = words(span).unwrap_or_else(|| panic!("SKILL.md line {n}: `{span}` is not one infr command, as a shell runs it"));
                    inline.push((n, args[1..].to_vec()));
                }
            }
        }
    }
    assert!(fence.is_none(), "SKILL.md ends inside a fence");
    (steps, inline)
}

/// Asserts that infr parses `args`, its flags and their values, by asking for its help.
fn parses(s: &Server, dir: &Path, line: usize, args: &[String]) {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.push("--help");
    let ran = in_dir(s, dir, &args);
    assert_eq!(ran.status, 0, "SKILL.md line {line}: infr {} does not parse:\n{}", args.join(" "), ran.stderr);
}

/// The skill, run: each ```sh line on orchard, in order, done; each ```json document written
/// and checked, and taken; each ```sh lab line and each `infr …` of the text parsed.
#[test]
fn every_command_of_the_skill_runs_and_every_document_is_taken() {
    let s = orchard();
    let work = tempfile::tempdir().unwrap();
    let (steps, inline) = script(&skill());
    let (mut ran, mut documents, mut lab) = (0, 0, 0);
    for step in &steps {
        match step {
            Step::File { name, text, at } => {
                let (status, answer) = http(&s, "POST", "/v1/check/dashboard?project=orchard", &[], text);
                assert_eq!(status, 200, "SKILL.md line {at}: the document is not taken: {answer}");
                if let Some(name) = name {
                    std::fs::write(work.path().join(name), text).unwrap();
                }
                documents += 1;
            }
            Step::Run { line, args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let done = in_dir(&s, work.path(), &args);
                println!("$ {line}\n{}{}", done.stdout, done.stderr);
                assert_eq!(done.status, 0, "{line}\n{}{}", done.stdout, done.stderr);
                ran += 1;
            }
            Step::Lab { line, args } => {
                parses(&s, work.path(), 0, args);
                println!("$ {line}  (on the lab: parsed)");
                lab += 1;
            }
        }
    }
    for (line, args) in &inline {
        parses(&s, work.path(), *line, args);
    }
    assert!(ran >= 10 && documents >= 1 && lab >= 1 && inline.len() >= 10, "ran {ran}, documents {documents}, lab {lab}, inline {}", inline.len());
    // What the example made is kept: version 1 by the owner, with the note the skill gave it.
    let history = in_dir(&s, work.path(), &["dashboard", "history", "orchard", "backend", "--json"]).json();
    assert_eq!(history["versions"].as_array().unwrap().len(), 1, "{history}");
    assert_eq!(history["versions"][0]["note"], "backend at a glance: p95, 5xx share, answered and failed");
}

/// The script reader itself: a pipe, a variable, a fence of another kind and a command that is
/// not infr's are each refused, so the skill cannot hold a line the test does not run.
#[test]
fn the_script_reader_refuses_what_it_would_not_run() {
    for (text, why) in [
        ("```sh\ninfr skill | head\n```\n", "one infr command"),
        ("```sh\ninfr discover \"$P\"\n```\n", "one infr command"),
        ("```sh\ncurl http://127.0.0.1:7480/v1/projects\n```\n", "one infr command"),
        ("```bash\ninfr projects\n```\n", "a fence is"),
        ("```sh\ninfr projects\n", "ends inside a fence"),
        ("Run `infr discover $P` first.\n", "is not one infr command"),
    ] {
        let refused = std::panic::catch_unwind(|| script(text)).expect_err(text);
        let said = refused.downcast_ref::<String>().cloned().or_else(|| refused.downcast_ref::<&str>().map(|s| s.to_string())).unwrap();
        assert!(said.contains(why), "{text}: {said}");
    }
    let (steps, inline) = script("```sh\ninfr ask app-series 'where=label.route!~/healthz|/readyz' --project orchard\n```\n\nThen `infr dashboard verify orchard backend`.\n");
    let Step::Run { args, .. } = &steps[0] else { panic!("{steps:?}") };
    assert_eq!(args, &["ask", "app-series", "where=label.route!~/healthz|/readyz", "--project", "orchard"]);
    assert_eq!(inline, vec![(5, vec!["dashboard".to_string(), "verify".into(), "orchard".into(), "backend".into()])]);
}

// ---- infr skill, and infr skill install. ----

#[test]
fn infr_skill_prints_the_file_byte_for_byte() {
    let s = Server::start();
    let ran = s.infr(&["skill"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout == skill() && ran.stderr.is_empty(), "infr skill differs from {SKILL}");
    let v = s.infr(&["skill", "--json"]).json();
    assert_eq!(v["name"], "infrensic");
    assert_eq!(v["text"], skill());
    assert_eq!(v["lines"], skill().lines().count());
    // It asks no server: with none, it still prints.
    let none = format!("http://127.0.0.1:{}", closed_port());
    let ran = s.infr_bare(&["skill"], &[("INFR_URL", &none)], None);
    assert_eq!((ran.status, ran.stdout == skill()), (0, true), "{}", ran.stderr);
}

#[test]
fn install_writes_the_skill_and_keeps_a_file_that_differs() {
    let s = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display().to_string();
    let path = dir.path().join("infrensic/SKILL.md");
    let shown = path.display().to_string();
    let lines = skill().lines().count();
    // Made new, with its directory.
    let ran = s.infr(&["skill", "install", &d]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("wrote the skill to {shown}, {lines} lines\n"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), skill());
    // Again: the same text is left as it is.
    let ran = s.infr(&["skill", "install", &d]);
    assert_eq!((ran.status, ran.stdout.as_str()), (0, format!("{shown} holds this skill already: nothing written\n").as_str()));
    // Another text is kept, with status 3, and the words that say how to compare and replace it.
    std::fs::write(&path, "---\nname: infrensic\ndescription: an older skill\n---\n").unwrap();
    let ran = s.infr(&["skill", "install", &d]);
    assert_eq!(ran.status, 3, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stderr, format!("infr: {shown} holds other text than this infr's skill, and is kept: compare them with infr skill | diff {shown} -, and give --force to write over it\n"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "---\nname: infrensic\ndescription: an older skill\n---\n");
    let v = s.infr(&["skill", "install", &d, "--json"]).json();
    assert_eq!((v["status"].clone(), v["exit"].clone()), (Value::Null, json!(3)), "{v}");
    // With --force, it is written over.
    let ran = s.infr(&["skill", "install", &d, "--force"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("wrote the skill over {shown}, {lines} lines\n"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), skill());
    let v = s.infr(&["skill", "install", &d, "--json"]).json();
    assert_eq!(v, json!({ "path": shown, "written": false, "replaced": false, "bytes": skill().len(), "lines": lines }));
    // Nothing is left beside it.
    let left: Vec<String> = std::fs::read_dir(dir.path().join("infrensic")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, vec!["SKILL.md".to_string()]);
}

#[test]
fn install_with_no_directory_writes_where_an_agent_looks_and_refuses_what_is_not_a_file() {
    let s = Server::start();
    let ran = s.infr(&["skill", "install"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let path = s.home.path().join(".claude/skills/infrensic/SKILL.md");
    assert_eq!(ran.stdout, format!("wrote the skill to {}, {} lines\n", path.display(), skill().lines().count()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), skill());
    // With no HOME, it asks for the directory.
    let bare = std::process::Command::new(env!("CARGO_BIN_EXE_infr")).args(["skill", "install"]).env_clear().output().unwrap();
    assert_eq!(bare.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&bare.stderr), "infr: HOME is not set, so there is no ~/.claude/skills: give the directory, as infr skill install DIR\n");
    // A directory where the file goes is not written over, even with --force.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("infrensic/SKILL.md")).unwrap();
    let ran = s.infr(&["skill", "install", &dir.path().display().to_string(), "--force"]);
    assert_eq!(ran.status, 2, "{}", ran.stderr);
    assert_eq!(ran.stderr, format!("infr: {} is not a file: nothing is written\n", dir.path().join("infrensic/SKILL.md").display()));
    // A directory it cannot make is said.
    let file = dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let ran = s.infr(&["skill", "install", &file.display().to_string()]);
    assert_eq!(ran.status, 2, "{}", ran.stderr);
    assert!(ran.stderr.starts_with(&format!("infr: {}/infrensic/SKILL.md is not ", file.display())), "{}", ran.stderr);
}

// ---- The lab's step, away from the lab. ----

/// `lab/tests/front_door/70-skill.sh` on the test server's orchard, as `front_door.sh` runs it:
/// its environment, a held address of the seeded hour, and infr first on PATH. It needs bash,
/// curl and jq, as the lab does; where one is missing it says so and passes.
#[test]
fn the_lab_step_passes_on_the_test_servers_orchard() {
    let missing: Vec<&str> = ["bash", "curl", "jq", "awk", "cmp"].into_iter().filter(|t| std::process::Command::new("sh").args(["-c", &format!("command -v {t}")]).output().map(|o| !o.status.success()).unwrap_or(true)).collect();
    if !missing.is_empty() {
        eprintln!("70-skill.sh is not run here: {} not found", missing.join(", "));
        return;
    }
    let s = orchard();
    let now = in_dir(&s, s.home.path(), &["discover", "orchard", "--json"]).json();
    let (v, k) = (now["window"]["v"].as_u64().unwrap(), now["window"]["k"].as_u64().unwrap());
    let at = format!("?view=board&project=orchard&dash=overview&from={}&to={v}&k={k}", v - 3600 * S);
    let (out, secrets) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let tokens = secrets.path().join("tokens");
    std::fs::write(&tokens, format!("{}\n", s.token_file.display())).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_infr")).parent().unwrap().display().to_string();
    let done = std::process::Command::new("bash")
        .arg(format!("{ROOT}/lab/tests/front_door/70-skill.sh"))
        .current_dir(ROOT)
        .env_clear()
        .env("PATH", format!("{bin}:/usr/bin:/bin"))
        .env("HOME", s.home.path())
        .env("FD_ROOT", ROOT)
        .env("FD_AT", &at)
        .env("FD_OUT", out.path())
        .env("FD_SECRETS", secrets.path())
        .env("FD_TOKENS", &tokens)
        .env("INFR_URL", &s.url)
        .env("INFR_TOKEN_FILE", &s.token_file)
        .output()
        .unwrap();
    let ran = Ran { status: done.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&done.stdout).into_owned(), stderr: String::from_utf8_lossy(&done.stderr).into_owned() };
    s.check(&ran, &["70-skill.sh"]);
    println!("{}", ran.stdout);
    assert_eq!(ran.status, 0, "{}{}", ran.stdout, ran.stderr);
    assert!(!ran.stdout.contains("FAIL") && ran.stdout.matches("\nok ").count() >= 25, "{}", ran.stdout);
    // What it saved is removed at the end.
    let left = in_dir(&s, s.home.path(), &["discover", "orchard", "--json"]).json();
    assert!(left["dashboards"].as_array().unwrap().iter().all(|d| !d["slug"].as_str().unwrap().starts_with("door-skill-")), "{}", left["dashboards"]);
}

// ---- What the skill says, held to the schema, the page and the rules. ----

#[test]
fn the_skill_is_at_most_250_lines_with_its_front_matter() {
    let text = skill();
    assert!(text.lines().count() <= 250, "SKILL.md is {} lines: at most 250", text.lines().count());
    let front: Vec<&str> = text.lines().collect();
    assert_eq!(front[0], "---");
    let end = front.iter().skip(1).position(|l| *l == "---").expect("the front matter ends with ---") + 1;
    let fields: Vec<&str> = front[1..end].iter().map(|l| l.split_once(": ").map(|(k, _)| k).unwrap_or(l)).collect();
    assert_eq!(fields, vec!["name", "description"]);
    assert_eq!(front[1], "name: infrensic");
    let description = front[2].strip_prefix("description: ").unwrap();
    assert!(description.len() <= 1024 && !description.contains(['<', '>']), "{description}");
    assert!(text.ends_with('\n') && !text.contains('\r') && !text.contains('\t'));
}

/// The query kinds a page file says its type reads: its `reads: [...]`, read as text; every
/// kind when it reads them all, as `html` does.
fn reads_of(tsx: &str, all: &[String]) -> Vec<String> {
    let line = tsx.lines().find(|l| l.trim_start().starts_with("reads:")).expect("a reads line");
    if line.contains("Object.keys(") {
        return all.to_vec();
    }
    let mut kinds: Vec<String> = line.split('"').skip(1).step_by(2).map(str::to_string).collect();
    kinds.sort();
    kinds
}

#[test]
fn the_types_table_names_each_type_and_what_the_page_reads_for_it() {
    let names = |dir: &str, suffix: &str| -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(format!("{ROOT}/{dir}")).unwrap().filter_map(|e| e.unwrap().file_name().to_str()?.strip_suffix(suffix).map(str::to_string)).collect();
        n.sort();
        n
    };
    let (types, kinds) = (names("schema/dashboard/1/panels", ".schema.json"), names("schema/dashboard/1/queries", ".schema.json"));
    assert_eq!(types.len(), 12);
    let text = skill();
    let rows: Vec<Vec<&str>> = text.lines().filter(|l| l.starts_with("| `")).map(|l| l.trim_matches('|').split(" | ").map(str::trim).collect()).collect();
    let mut seen: Vec<String> = rows.iter().map(|r| r[0].trim_matches('`').to_string()).collect();
    seen.sort();
    assert_eq!(seen, types, "the table's types are the schema's");
    for row in &rows {
        let name = row[0].trim_matches('`');
        let tsx = std::fs::read_to_string(format!("{ROOT}/ui/src/paneltypes/{name}.tsx")).unwrap();
        let want = reads_of(&tsx, &kinds);
        let mut said: Vec<String> = if row[1] == "any kind" { kinds.clone() } else { row[1].split_whitespace().map(|k| k.trim_matches('`').to_string()).collect() };
        said.sort();
        assert_eq!(said, want, "{name}: the skill says it reads {}, and ui/src/paneltypes/{name}.tsx says {want:?}", row[1]);
        // Each name the row gives in backticks is one of the type's options, a figure's, or a
        // query's: a kind or a field.
        let schema = read_json(&format!("schema/dashboard/1/panels/{name}.schema.json"));
        let mut known = keys_in(&schema);
        known.extend(keys_in(&read_json("schema/dashboard/1/dashboard.schema.json")["$defs"]["figure"]));
        for kind in &kinds {
            known.extend(keys_in(&read_json(&format!("schema/dashboard/1/queries/{kind}.schema.json"))));
            known.insert(kind.clone());
        }
        for v in schema["properties"].as_object().unwrap().values().filter_map(|p| p["enum"].as_array()).flatten() {
            known.extend(v.as_str().map(str::to_string));
        }
        for named in row[2].split('`').skip(1).step_by(2).filter(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '_')) {
            assert!(known.contains(named), "{name}: `{named}` is not an option of {name}, a figure's or a query's");
        }
    }
}

fn read_json(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("{ROOT}/{path}")).unwrap()).unwrap()
}

/// Every key of every `properties` in a schema, however deep.
fn keys_in(v: &Value) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    match v {
        Value::Object(o) => {
            if let Some(Value::Object(p)) = o.get("properties") {
                out.extend(p.keys().cloned());
            }
            o.values().for_each(|x| out.extend(keys_in(x)));
        }
        Value::Array(a) => a.iter().for_each(|x| out.extend(keys_in(x))),
        _ => {}
    }
    out
}

#[test]
fn every_query_kind_and_panel_type_the_skill_names_is_the_schemas() {
    let text = skill();
    let kinds: Vec<String> = std::fs::read_dir(format!("{ROOT}/schema/dashboard/1/queries")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".schema.json").to_string()).collect();
    let types: Vec<String> = std::fs::read_dir(format!("{ROOT}/schema/dashboard/1/panels")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".schema.json").to_string()).collect();
    // Every `"kind": "…"` and `"type": "…"` of its documents.
    for (key, known) in [("\"kind\": \"", &kinds), ("\"type\": \"", &types)] {
        for found in text.split(key).skip(1).map(|r| r.split('"').next().unwrap()) {
            assert!(known.iter().any(|k| k == found), "{key}{found}\" is not the schema's");
        }
    }
    assert!(text.contains(&format!("{} panel types and {} query kinds", types.len(), kinds.len())));
}

/// What the assistant gives the owner is what it verified; the landing is the project's own;
/// a dry run's document is a candidate; projects and tokens are the shell's.
#[test]
fn the_skill_gives_the_owner_what_was_verified_and_says_what_is_the_shells() {
    let text = skill();
    // The address names the version and the frame verify read, each a field of its --json.
    assert!(text.contains("`?view=board&project=orchard&dash=SLUG&dv=VERSION&pv=PV&from=FROM&to=TO&k=K`"), "the owner's address");
    let s = orchard();
    let v = in_dir(&s, s.home.path(), &["dashboard", "verify", "orchard", "overview", "--json"]).json();
    for at in ["/version", "/project_version", "/window/from", "/window/to", "/window/k"] {
        assert!(v.pointer(at).is_some_and(Value::is_u64), "verify --json has no {at}: {v}");
    }
    let never = text.split("## Never").nth(1).unwrap().split("\n## ").next().unwrap();
    assert!(never.contains("the dashboard that discover names as the landing") && !never.contains("`overview`"), "{never}");
    assert!(text.contains("`infr generate orchard --dry --json` gives a candidate document") && text.contains("keeps a landing that someone edited"));
    assert!(text.contains("`infr project put` and `infr token make` have no MCP tool"));
    let tools: Vec<&str> = infr_cli::mcp::TOOLS.iter().map(|t| t.op).collect();
    assert!(!tools.contains(&"put_project") && !tools.contains(&"make_token"), "{tools:?}");
}

#[test]
#[ignore = "a tool for writing the skill: INFR_TRY holds commands, one a line; cp FROM TO copies a file in"]
fn try_commands() {
    let s = orchard();
    let work = tempfile::tempdir().unwrap();
    let tried = std::env::var("INFR_TRY").unwrap_or_default();
    for line in tried.lines().filter(|l| !l.trim().is_empty()) {
        if let Some(cp) = line.strip_prefix("cp ") {
            let (from, to) = cp.split_once(' ').unwrap();
            std::fs::copy(from, work.path().join(to)).unwrap();
            continue;
        }
        let args = words(line).unwrap();
        let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
        let ran = in_dir(&s, work.path(), &args);
        println!("$ {line}\n[{}]\n{}{}", ran.status, ran.stdout, ran.stderr);
    }
}

/// infr against `s`, as `Server::infr` runs it, in `dir`.
fn in_dir(s: &Server, dir: &Path, args: &[&str]) -> Ran {
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_infr"))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", s.home.path())
        .env("INFR_URL", &s.url)
        .env("INFR_TOKEN_FILE", &s.token_file)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let ran = Ran { status: done.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&done.stdout).into_owned(), stderr: String::from_utf8_lossy(&done.stderr).into_owned() };
    s.check(&ran, args);
    ran
}

/// A command line split as a shell splits it: words, with '…' and "…" quoting. None when it
/// holds anything a shell would do more with.
fn words(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                    if q == '$' || q == '`' || q == '\\' {
                        return None;
                    }
                    word.push(q);
                }
            }
            ' ' | '\t' => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '|' | '>' | '<' | ';' | '&' | '$' | '`' | '\\' | '*' | '?' | '(' | ')' => return None,
            _ => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    Some(out)
}


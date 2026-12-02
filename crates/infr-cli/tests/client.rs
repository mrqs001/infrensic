//! The client: where infr finds the server and the token, what it refuses before any
//! connection, how a refusal reads and what status it gives, and that no output holds the token.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use common::{Canned, Server, canned, closed_port, write_mode};
use infr_cli::client::{Client, Sources};
use infr_cli::ops::{self, Args};
use serde_json::json;

fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn projects_are_listed_one_a_line() {
    let s = Server::start();
    s.with_projects();
    let ran = s.infr(&["projects"]);
    assert_eq!(ran.status, 0, "{ran:?}");
    assert_eq!(ran.stdout, "p  P  version 1  4 parts  landing overview\nq  Q  version 1  1 part  landing overview\n");
    let ran = s.infr(&["projects", "--json"]);
    assert_eq!(ran.status, 0, "{ran:?}");
    let v = ran.json();
    assert_eq!(v["projects"].as_array().unwrap().len(), 2);
    assert_eq!((v["projects"][0]["name"].as_str(), v["projects"][0]["parts"].as_u64(), v["projects"][0]["landing"].as_str()), (Some("p"), Some(4), Some("overview")));
    // No project yet is said in words.
    let empty = Server::start();
    assert_eq!(empty.infr(&["projects"]).stdout, "no projects yet: make one with infr project put NAME FILE --new\n");
}

#[test]
fn a_config_file_others_can_read_is_refused() {
    let s = Server::start();
    let config = s.config_path();
    write_mode(&config, &format!("url = \"{}\"\ntoken = \"{}\"\n", s.url, s.token()), 0o644);
    let ran = s.infr_bare(&["projects"], &[], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(ran.stderr.contains(&format!("the config file {} can be read by other users than its owner (its mode is 644)", config.display())), "{}", ran.stderr);
    assert!(ran.stderr.contains(&format!("run chmod 600 {}", config.display())), "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    // Fixed as it says, the same file is read: its url and its token.
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let ran = s.infr_bare(&["projects"], &[], None);
    assert_eq!(ran.status, 0, "{ran:?}");
    // XDG_CONFIG_HOME, when it is absolute, is where the file is looked for instead.
    let elsewhere = s.home.path().join("xdg");
    write_mode(&elsewhere.join("infrensic/infr.toml"), &format!("url = \"{}\"\ntoken_file = \"../../data/api-token\"\n", s.url), 0o640);
    let xdg = elsewhere.display().to_string();
    let ran = s.infr_bare(&["projects"], &[("XDG_CONFIG_HOME", &xdg)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(ran.stderr.contains("xdg/infrensic/infr.toml can be read by other users than its owner (its mode is 640)"), "{}", ran.stderr);
    std::fs::set_permissions(elsewhere.join("infrensic/infr.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    // Its token_file is read from the config file's directory.
    assert_eq!(s.infr_bare(&["projects"], &[("XDG_CONFIG_HOME", &xdg)], None).status, 0);
}

/// Root may open any file, so its owner is what says whose it is. In a user namespace with a
/// second user this process is root and can give the file away; infr runs there.
#[test]
fn a_token_file_of_another_user_is_refused_even_to_root() {
    let probe = std::process::Command::new("unshare").args(["--map-root-user", "--map-auto", "true"]).output();
    if !probe.is_ok_and(|p| p.status.success()) {
        assert!(std::env::var("INFR_REQUIRE_USERNS").is_err(), "unshare --map-root-user --map-auto is not available");
        eprintln!("SKIPPED: no user namespace with a second user (unshare --map-root-user --map-auto)");
        return;
    }
    let s = Server::start();
    let theirs = s.home.path().join("their-token");
    write_mode(&theirs, s.token(), 0o600);
    let ran = std::process::Command::new("unshare")
        .args(["--map-root-user", "--map-auto", "sh", "-c", r#"chown 1 "$1" && "$0" projects --token-file "$1"; s=$?; chown 0 "$1"; exit $s"#])
        .arg(env!("CARGO_BIN_EXE_infr")).arg(&theirs).env_clear().env("HOME", s.home.path()).env("INFR_URL", &s.url).env("PATH", std::env::var("PATH").unwrap()).output().unwrap();
    let words = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(2), "{words}");
    assert!(words.contains("belongs to the user 1, not to this process's user or root"), "{words}");
    assert!(!words.contains(s.token()));
}

#[test]
fn a_token_file_its_group_can_read_is_refused() {
    let s = Server::start();
    let loose = s.home.path().join("loose-token");
    write_mode(&loose, s.token(), 0o640);
    let file = loose.display().to_string();
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &s.url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(ran.stderr.contains(&format!("the token file {file} can be read by other users than its owner (its mode is 640), and it holds the API's token: run chmod 600 {file}")), "{}", ran.stderr);
    // --token-file is checked the same way.
    let ran = s.infr_bare(&["projects", "--token-file", &file], &[("INFR_URL", &s.url)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(s.infr_bare(&["projects", "--token-file", &file], &[("INFR_URL", &s.url)], None).status, 0);
}

#[test]
fn the_first_token_found_wins() {
    let s = Server::start();
    let wrong = common::random_token();
    s.secret(&wrong);
    let wrong_file = s.home.path().join("wrong-token");
    write_mode(&wrong_file, &wrong, 0o600);
    let (right, wrong_path) = (s.token_file.display().to_string(), wrong_file.display().to_string());
    let projects = |args: &[&str], env: &[(&str, &str)]| {
        let mut all = vec![("INFR_URL", s.url.as_str())];
        all.extend_from_slice(env);
        s.infr_bare(args, &all, None).status
    };
    // INFR_TOKEN_FILE wins over INFR_TOKEN, both ways round.
    assert_eq!(projects(&["projects"], &[("INFR_TOKEN_FILE", &right), ("INFR_TOKEN", &wrong)]), 0);
    assert_eq!(projects(&["projects"], &[("INFR_TOKEN_FILE", &wrong_path), ("INFR_TOKEN", s.token())]), 4);
    // --token-file wins over INFR_TOKEN_FILE.
    assert_eq!(projects(&["projects", "--token-file", &right], &[("INFR_TOKEN_FILE", &wrong_path)]), 0);
    assert_eq!(projects(&["projects", "--token-file", &wrong_path], &[("INFR_TOKEN_FILE", &right)]), 4);
    // INFR_TOKEN wins over the config file, which comes last.
    write_mode(&s.config_path(), &format!("token = \"{wrong}\"\n"), 0o600);
    assert_eq!(projects(&["projects"], &[("INFR_TOKEN", s.token())]), 0);
    assert_eq!(projects(&["projects"], &[]), 4);
    // An empty variable is an unset one.
    assert_eq!(projects(&["projects"], &[("INFR_TOKEN_FILE", ""), ("INFR_TOKEN", s.token())]), 0);
    // The address: --url, then INFR_URL, then the config file's url.
    std::fs::remove_file(s.config_path()).unwrap();
    write_mode(&s.config_path(), &format!("url = \"http://127.0.0.1:{}\"\n", closed_port()), 0o600);
    assert_eq!(s.infr_bare(&["projects"], &[("INFR_TOKEN_FILE", &right)], None).status, 5);
    assert_eq!(s.infr_bare(&["projects"], &[("INFR_TOKEN_FILE", &right), ("INFR_URL", &s.url)], None).status, 0);
    assert_eq!(s.infr_bare(&["projects", "--url", &s.url], &[("INFR_TOKEN_FILE", &right), ("INFR_URL", "http://192.0.2.1:7480")], None).status, 0);
    // No token anywhere says where to put one.
    std::fs::remove_file(s.config_path()).unwrap();
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &s.url)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("infr: no token for the API: give --token-file PATH, or set INFR_TOKEN_FILE, or run infr login"), "{}", ran.stderr);
}

#[test]
fn plain_http_off_loopback_is_refused_before_any_connection() {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    // 192.0.2.1 is a documentation address: a connection to it would wait for its time-out.
    let began = Instant::now();
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", "http://192.0.2.1:7480"), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(began.elapsed() < Duration::from_secs(2), "it waited {:?}", began.elapsed());
    assert_eq!(ran.stderr, "infr: infr sends the token over plain HTTP to this machine's loopback alone, and 192.0.2.1 is not a loopback address: the API is served on loopback until it has TLS\n");
    // https, which this build cannot speak, and an address with a path are refused too, and no
    // request reaches a server that listens there.
    let c = canned(vec![]);
    let port = c.url.rsplit(':').next().unwrap().to_string();
    for url in [format!("https://127.0.0.1:{port}"), format!("https://localhost:{port}"), format!("https://[::1]:{port}"), format!("http://127.0.0.1:{port}/v1"), format!("http://user@127.0.0.1:{port}")] {
        let ran = s.infr_bare(&["projects", "--url", &url], &[("INFR_TOKEN_FILE", &file)], None);
        assert_eq!(ran.status, 2, "{url}: {ran:?}");
    }
    assert!(c.seen.lock().unwrap().is_empty());
    // localhost is taken where it is loopback alone.
    let ran = s.infr_bare(&["projects", "--url", &s.url.replace("127.0.0.1", "localhost")], &[("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 0, "{ran:?}");
}

#[test]
fn a_refused_address_never_repeats_the_token_a_login_link_holds() {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    // The page's login link holds another credential than the one infr was given: infr has no
    // copy of it to hide, so it must never repeat it.
    let other = common::random_token();
    s.secret(&other);
    let link = format!("http://127.0.0.1:7480/#token={other}");
    let words = "infr: the address has a fragment, after a #, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480\n";
    for env in [vec![("INFR_URL", link.as_str()), ("INFR_TOKEN_FILE", file.as_str())], vec![("INFR_TOKEN_FILE", file.as_str())]] {
        let flag = env.len() == 1;
        let args: Vec<&str> = if flag { vec!["projects", "--url", &link] } else { vec!["projects"] };
        let ran = s.infr_bare(&args, &env, None);
        assert_eq!((ran.status, ran.stdout.as_str(), ran.stderr.as_str()), (2, "", words));
        let mut json = args.clone();
        json.push("--json");
        let ran = s.infr_bare(&json, &env, None);
        assert_eq!((ran.status, ran.json()["exit"].as_u64()), (2, Some(2)));
    }
    // The config file's url, and infr login's --url.
    write_mode(&s.config_path(), &format!("url = \"{link}\"\n"), 0o600);
    assert_eq!(s.infr_bare(&["projects"], &[("INFR_TOKEN_FILE", &file)], None).stderr, words);
    std::fs::remove_file(s.config_path()).unwrap();
    // The address is refused before the token is read: none is given, as one written to a
    // standard input already closed would fail the test.
    let ran = s.infr_bare(&["login", "--url", &link], &[], None);
    assert_eq!((ran.status, ran.stderr.as_str()), (2, words));
    // infr mcp's first line on standard error, which says why each tool will refuse.
    let ran = s.infr_bare(&["mcp"], &[("INFR_URL", &link), ("INFR_TOKEN_FILE", &file)], Some(b""));
    assert_eq!(ran.status, 0, "{ran:?}");
    assert_eq!(ran.stderr, "infr mcp: the address has a fragment, after a #, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480; each tool will say so, until the configuration is fixed\n");
}

#[test]
fn an_argument_refused_under_json_is_a_refusal_in_json() {
    let s = Server::start();
    for (args, words) in [
        (vec!["projects", "--json", "--nope"], "unexpected argument '--nope' found"),
        (vec!["--json", "dashboard", "get", "p"], "the following required arguments were not provided:"),
        (vec!["dashboard", "history", "p", "overview", "--limit", "many", "--json"], "invalid value 'many' for '--limit <N>': invalid digit found in string"),
        (vec!["--json"], "'infr' requires a subcommand but one was not provided"),
    ] {
        let ran = s.infr(&args);
        assert_eq!((ran.status, ran.stderr.as_str()), (2, ""), "{args:?}");
        let v = ran.json();
        assert_eq!((v["status"].clone(), v["exit"].clone()), (serde_json::Value::Null, json!(2)), "{args:?}");
        assert!(v["error"].as_str().unwrap().starts_with(words), "{args:?}: {v}");
        assert_eq!(v.as_object().unwrap().len(), 3, "{v}");
    }
    // Without --json, clap's own words on standard error, with status 2.
    let ran = s.infr(&["projects", "--nope"]);
    assert_eq!((ran.status, ran.stdout.as_str()), (2, ""));
    assert!(ran.stderr.starts_with("error: unexpected argument '--nope' found"), "{}", ran.stderr);
    // Help and the version are answers, with status 0, with --json or not.
    for args in [vec!["--help"], vec!["--json", "--version"], vec!["projects", "--help", "--json"]] {
        let ran = s.infr(&args);
        assert_eq!(ran.status, 0, "{args:?}: {ran:?}");
        assert!(!ran.stdout.is_empty());
    }
}

/// infr with its standard output given as `stdout`.
fn infr_to(s: &Server, args: &[&str], stdout: std::process::Stdio) -> (i32, String) {
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_infr")).args(args).env_clear().env("HOME", s.home.path()).env("INFR_URL", &s.url).env("INFR_TOKEN_FILE", &s.token_file).stdin(std::process::Stdio::null()).stdout(stdout).stderr(std::process::Stdio::piped()).output().unwrap();
    (done.status.code().unwrap_or(-1), String::from_utf8_lossy(&done.stderr).into_owned())
}

#[test]
fn an_answer_not_written_whole_is_status_5_in_words() {
    let s = Server::start();
    let lost = |e: &str| format!("infr: not now: what infr had to say was not written whole ({e}): run it again where its standard output can be written\n");
    // A full disk.
    let full = std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    for args in [vec!["skill"], vec!["skill", "--json"]] {
        let (status, stderr) = infr_to(&s, &args, full.try_clone().unwrap().into());
        assert_eq!((status, stderr), (5, lost("No space left on device (os error 28)")), "{args:?}");
    }
    // A pipe whose reader has gone: no panic, status 5.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let (status, stderr) = infr_to(&s, &["skill"], writer.into());
    assert_eq!((status, stderr), (5, lost("Broken pipe (os error 32)")));
    // A refusal that cannot be written keeps its own status, and says so.
    let full = std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let (status, stderr) = infr_to(&s, &["dashboard", "get", "nope", "overview", "--json"], full.into());
    assert_eq!((status, stderr), (4, lost("No space left on device (os error 28)")));
}

#[test]
fn a_412_is_status_3_with_the_servers_words() {
    let s = Server::start();
    let words = "the dashboard ai-copy is at version 3, not 2: read it again, and make the change on version 3";
    let c = canned(vec![Canned::json("GET", "/v1/projects", 412, json!({ "error": words, "current": 3 }))]);
    let file = s.token_file.display().to_string();
    let env = [("INFR_URL", c.url.as_str()), ("INFR_TOKEN_FILE", file.as_str())];
    let ran = s.infr_bare(&["projects"], &env, None);
    assert_eq!(ran.status, 3, "{ran:?}");
    assert_eq!(ran.stderr, format!("infr: stale (412): {words}\n"));
    assert!(ran.stdout.is_empty());
    // With --json, the server's body with status and exit, on standard output.
    let ran = s.infr_bare(&["projects", "--json"], &env, None);
    assert_eq!(ran.status, 3, "{ran:?}");
    assert_eq!(ran.json(), json!({ "error": words, "current": 3, "status": 412, "exit": 3 }));
    // The token went in its header, and nowhere else.
    let seen = c.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    for r in &seen {
        assert_eq!(r.path, "/v1/projects?limit=500");
        assert_eq!(r.headers.iter().find(|(k, _)| k == "authorization").map(|(_, v)| v.as_str()), Some(format!("Bearer {}", s.token()).as_str()));
        assert!(!r.headers.iter().any(|(k, v)| k != "authorization" && v.contains(s.token())));
    }
}

#[test]
fn each_status_class_has_its_exit_status() {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    let problems = json!({ "error": "the dashboard is not taken: 1 problem, each said at its JSON pointer", "problems": [{ "at": "/panels/2/queries/0/fn", "why": "fn is rate, increase, last, avg, min, max, quantile, count_rate or bucket_rate, not rates" }] });
    let cases = [
        (422, problems.clone(), 1, "infr: not taken (422): the dashboard is not taken: 1 problem, each said at its JSON pointer\n  /panels/2/queries/0/fn  fn is rate, increase, last, avg, min, max, quantile, count_rate or bucket_rate, not rates\n"),
        (409, json!({ "error": "the project moved meanwhile" }), 3, "infr: conflict (409): the project moved meanwhile\n"),
        (400, json!({ "error": "limit takes a whole number, not x" }), 4, "infr: refused (400): limit takes a whole number, not x\n"),
        (401, json!({ "error": "the API answers only with its token" }), 4, "infr: refused (401): the API answers only with its token\n"),
        (403, json!({ "error": "this token, door-ai, may read" }), 4, "infr: refused (403): this token, door-ai, may read\n"),
        (404, json!({ "error": "no project named x" }), 4, "infr: refused (404): no project named x\n"),
        (503, json!({ "error": "the database could not answer this question now" }), 5, "infr: not now (503): the database could not answer this question now\n"),
        (500, json!({ "error": "version 2 of the project x is not read by this server" }), 5, "infr: not now (500): version 2 of the project x is not read by this server\n"),
    ];
    for (http, body, exit, said) in cases {
        let c = canned(vec![Canned::json("GET", "/v1/projects", http, body)]);
        let ran = s.infr_bare(&["projects"], &[("INFR_URL", &c.url), ("INFR_TOKEN_FILE", &file)], None);
        assert_eq!((ran.status, ran.stderr.as_str()), (exit, said), "{http}");
    }
    // An answer that is not JSON, such as the page's HTML from a server without the route.
    let html = Canned { method: "GET", path: "/v1/projects", status: 200, content_type: "text/html", body: "<!doctype html>".into(), headers: vec![] };
    let c = canned(vec![html]);
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &c.url), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 4, "{ran:?}");
    assert_eq!(ran.stderr, "infr: the server's answer to GET /v1/projects?limit=500 is not JSON (text/html): it may not have this route yet\n");
    // No server is not now.
    let down = format!("http://127.0.0.1:{}", closed_port());
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &down), ("INFR_TOKEN_FILE", &file)], None);
    assert_eq!(ran.status, 5, "{ran:?}");
    assert_eq!(ran.stderr, format!("infr: not now: no answer from {down}: nothing listens there (connection refused)\n"));
}

#[test]
fn no_output_holds_the_token() {
    let s = Server::start();
    let file = s.token_file.display().to_string();
    // A server that says the token back has it hidden: the last guard.
    let c = canned(vec![Canned::json("GET", "/v1/projects", 401, json!({ "error": format!("the token {} is not this server's", s.token()) }))]);
    for json in [false, true] {
        let args: &[&str] = if json { &["projects", "--json"] } else { &["projects"] };
        let ran = s.infr_bare(args, &[("INFR_URL", &c.url), ("INFR_TOKEN_FILE", &file)], None);
        assert_eq!(ran.status, 4, "{ran:?}");
        assert!(ran.stderr.contains("the token [token] is not this server's") || ran.stdout.contains("the token [token] is not this server's"), "{ran:?}");
    }
    // A config file the parser cannot read is not quoted: its token would be.
    write_mode(&s.config_path(), &format!("url = \"{}\"\ntoken = \"{}\n", s.url, s.token()), 0o600);
    let ran = s.infr_bare(&["projects"], &[], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert_eq!(ran.stderr, format!("infr: the config file {} is not one infr reads (line 2): it is TOML with url, and token or token_file, and nothing else\n", s.config_path().display()));
    // Nor is one with a token of the wrong type, or a key it does not know.
    write_mode(&s.config_path(), &format!("url = \"{}\"\ntokn = \"{}\"\n", s.url, s.token()), 0o600);
    assert_eq!(s.infr_bare(&["projects"], &[], None).status, 2);
    // A token file or variable that holds more than a token is refused without showing it.
    let two = s.home.path().join("two-lines");
    write_mode(&two, &format!("{}\n{}\n", s.token(), s.token()), 0o600);
    let two_path = two.display().to_string();
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &s.url), ("INFR_TOKEN_FILE", &two_path)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    assert_eq!(ran.stderr, format!("infr: the token file {two_path} holds more than a token: a token is one line of letters, digits and signs, with no space\n"));
    let spaced = format!("{} x", s.token());
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &s.url), ("INFR_TOKEN", &spaced)], None);
    assert_eq!(ran.status, 2, "{ran:?}");
    // A wrong token is the server's 401, in its words, which do not hold it.
    let wrong = common::random_token();
    s.secret(&wrong);
    let ran = s.infr_bare(&["projects"], &[("INFR_URL", &s.url), ("INFR_TOKEN", &wrong)], None);
    assert_eq!(ran.status, 4, "{ran:?}");
    assert!(ran.stderr.starts_with("infr: refused (401): "), "{}", ran.stderr);
}

#[test]
fn login_keeps_the_token_in_a_new_file_only_its_owner_reads() {
    let s = Server::start();
    let token = format!("{}\n", s.token());
    let ran = s.infr_bare(&["login", "--url", &s.url], &[], Some(token.as_bytes()));
    assert_eq!(ran.status, 0, "{ran:?}");
    let config = s.config_path();
    assert_eq!(ran.stdout, format!("the token is kept in {}, which only you can read\n", config.display()));
    assert_eq!(mode(&config), 0o600);
    assert_eq!(mode(config.parent().unwrap()), 0o700);
    // From then on infr finds the server and its token there.
    assert_eq!(s.infr_bare(&["projects"], &[], None).status, 0);
    // It writes a new file alone.
    let ran = s.infr_bare(&["login"], &[], Some(token.as_bytes()));
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(ran.stderr.contains("is there already"), "{}", ran.stderr);
    // An address off loopback is refused before anything is written.
    std::fs::remove_file(&config).unwrap();
    let ran = s.infr_bare(&["login", "--url", "http://192.0.2.1:7480"], &[], Some(token.as_bytes()));
    assert_eq!(ran.status, 2, "{ran:?}");
    assert!(!config.exists());
}

#[test]
fn a_window_is_the_hour_before_the_projects_newest_moment_unless_told() {
    let s = Server::start();
    s.with_projects();
    let c = Client::new(Sources { url: Some(s.url.clone()), token_file: Some(s.token_file.clone()), ..Sources::default() });
    let now = c.get_json("/v1/now?project=p").unwrap();
    let (v, k) = (now["v"].as_u64().unwrap(), now["k"].as_u64().unwrap());
    let w = ops::window(&c, &Args::default(), "p").unwrap();
    assert_eq!((w.to - w.from, w.k, w.project_version, w.project.as_deref()), (3_600_000_000_000, k, Some(1), Some("p")));
    // V is the server's, at the telemetry's settle when no host scans: it moves with the clock.
    assert!(w.v >= v && w.v == w.to, "{w:?}");
    let w = ops::window(&c, &Args::of(vec![("last", json!("30m"))]), "p").unwrap();
    assert_eq!(w.to - w.from, 1_800_000_000_000);
    let w = ops::window(&c, &Args::of(vec![("from", json!(10)), ("to", json!(20))]), "p").unwrap();
    assert_eq!((w.from, w.to, w.v, w.k), (10, 20, 20, k));
    // A held K within the server's log (a K past its end is clamped to it: tests/verify.rs).
    let at = &format!("?view=board&project=p&dash=overview&dv=1&pv=1&from=10&to=20&v=15&k={k}&var.route=%2Fa");
    let w = ops::window(&c, &Args::of(vec![("at", json!(at))]), "p").unwrap();
    assert_eq!((w.from, w.to, w.v, w.k, w.dashboard.as_deref(), w.dashboard_version), (10, 20, 15, k, Some("overview"), Some(1)));
    assert_eq!(ops::window(&c, &Args::of(vec![("at", json!(at))]), "q").unwrap_err().error, "the address is project p's, not q's");
    assert_eq!(ops::window(&c, &Args::of(vec![("at", json!(at)), ("last", json!("1h"))]), "p").unwrap_err().exit.code(), 2);
}

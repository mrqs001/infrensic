//! `infr dashboard check|put|diff|restore`, `infr generate`, `infr project put`
//! and `infr token make`, against the API on the memory store, with canned answers for what it
//! does not give, and their refusals.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use common::*;
use infr_server::api_tokens::{Scope, make};
use serde_json::{Value, json};

/// A dashboard of `p` as a person writes it: tabs, a key order of its own, and numbers spelled
/// as the author spells them (`0.0`, `1e0`, `9007199254740993`), which no formatter would keep.
fn odd(title: &str, f: &str) -> String {
    format!(
        "{{\n\t\"title\": \"{title}\",\n\t\"schema\":   \"infrensic.dashboard/1\", \"project\": \"p\",\n\t\"panels\": [\n\t\t{{ \"type\": \"stat\", \"id\": \"requests\", \"title\": \"Requests\",\n\t\t  \"grid\": {{ \"x\": 0, \"y\": 0, \"w\": 6, \"h\": 4 }},\n\t\t  \"options\": {{ \"figure\": {{ \"value\": {{ \"query\": \"rate\" }}, \"unit\": \"req/s\", \"slow_above\": 1e0, \"failing_above\": 9007199254740993 }} }},\n\t\t  \"queries\": [ {{ \"id\": \"rate\", \"kind\": \"app-series\", \"name\": \"requests_total\", \"fn\": \"{f}\", \"part\": \"web\" }} ] }},\n\t\t{{ \"id\": \"slow\", \"type\": \"stat\", \"title\": \"Slow\", \"grid\": {{ \"x\": 6, \"y\": 0, \"w\": 6, \"h\": 4 }},\n\t\t  \"options\": {{ \"figure\": {{ \"value\": {{ \"query\": \"n\" }}, \"slow_above\": 0.0 }} }},\n\t\t  \"queries\": [ {{ \"id\": \"n\", \"kind\": \"app-series\", \"name\": \"requests_total\", \"fn\": \"increase\" }} ] }}\n\t]\n}}\n"
    )
}

/// The file `name` in the server's home, holding `text`.
fn file(s: &Server, name: &str, text: &str) -> String {
    let path = s.home.path().join(name);
    std::fs::write(&path, text).unwrap();
    path.display().to_string()
}

/// The stored text of a dashboard at a version, and its versions newest first with their authors.
fn stored(s: &Server, slug: &str, version: u64) -> String {
    let ran = s.infr(&["dashboard", "get", "p", slug, "--version", &version.to_string()]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    ran.stdout
}

fn versions(s: &Server, slug: &str) -> Vec<(u64, String, String)> {
    let v = s.infr(&["dashboard", "history", "p", slug, "--json"]).json();
    v["versions"].as_array().unwrap().iter().map(|x| (x["version"].as_u64().unwrap(), x["author"].as_str().unwrap().to_string(), x["note"].as_str().unwrap().to_string())).collect()
}

/// A named API token of `scope`, its secret in a file of its own: (the file, its secret).
fn named(s: &Server, name: &str, scope: Scope) -> (String, String) {
    let to = s.home.path().join(format!("{name}.token"));
    make(&s.data, name, scope, &to).unwrap();
    let secret = std::fs::read_to_string(&to).unwrap();
    s.secret(&secret);
    (to.display().to_string(), secret)
}

fn infr_as(s: &Server, token_file: &str, args: &[&str]) -> Ran {
    s.infr_bare(args, &[("INFR_URL", &s.url), ("INFR_TOKEN_FILE", token_file)], None)
}

/// infr against a canned server, with the test server's token.
fn infr_at(s: &Server, url: &str, args: &[&str]) -> Ran {
    let token = s.token_file.display().to_string();
    s.infr_bare(args, &[("INFR_URL", url), ("INFR_TOKEN_FILE", &token)], None)
}

fn methods(seen: &[Seen]) -> Vec<String> {
    seen.iter().map(|r| format!("{} {}", r.method, r.path.split('?').next().unwrap())).collect()
}

// ---- dashboard check ----

#[test]
fn check_says_a_document_is_taken() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    let ran = s.infr(&["dashboard", "check", "p", &f]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("{f} is taken: checked against p at project version 1\n"));
    let json = s.infr(&["dashboard", "check", "p", &f, "--json"]).json();
    assert_eq!(json, json!({ "ok": true, "project": "p", "file": f, "project_version": 1, "schema": "infrensic.dashboard/1", "problems": [] }));
}

#[test]
fn check_says_each_problem_at_its_pointer_line_and_column() {
    let s = Server::start();
    s.with_projects();
    let text = odd("Copy", "rates");
    let f = file(&s, "bad.json", &text);
    let ran = s.infr(&["dashboard", "check", "p", &f]);
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    let lines: Vec<&str> = ran.stderr.lines().collect();
    // The enum's problem, and the schema's that the query is then not one it takes.
    assert_eq!(lines[0], "infr: not taken (422): the dashboard is not taken: 2 problems, each said at its JSON pointer");
    // Line 8, where `"rates"` begins: its column counts each tab as one character.
    let col = text.lines().nth(7).unwrap().find("\"rates\"").unwrap() + 1;
    assert!(lines[1].starts_with("  /panels/0/queries/0/fn  \"rates\" is not one of "), "{}", lines[1]);
    assert!(lines[1].ends_with(&format!(" (line 8, column {col})")), "{}", lines[1]);
    assert!(lines[2].starts_with("  /panels/0/queries/0  ") && lines[2].ends_with(" (line 8, column 18)"), "{}", lines[2]);
    assert_eq!(lines.len(), 3, "{}", ran.stderr);
    let json = s.infr(&["dashboard", "check", "p", &f, "--json"]);
    assert_eq!(json.status, 1);
    let v = json.json();
    assert_eq!((v["status"].clone(), v["exit"].clone(), v["ok"].clone()), (json!(422), json!(1), json!(false)));
    assert_eq!(v["problems"][0]["at"], "/panels/0/queries/0/fn");
    assert_eq!((v["problems"][0]["line"].as_u64(), v["problems"][0]["column"].as_u64()), (Some(8), Some(col as u64)));
}

#[test]
fn check_of_text_that_is_not_json_gives_the_servers_words() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "broken.json", "{\n  \"title\": \"x\",\n  oops\n}\n");
    let ran = s.infr(&["dashboard", "check", "p", &f]);
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: not taken (422): the dashboard is not taken: 1 problem"), "{}", ran.stderr);
    assert!(ran.stderr.contains("\n  /  not JSON: "), "{}", ran.stderr);
}

#[test]
fn check_refuses_a_project_that_is_not_there() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    let ran = s.infr(&["dashboard", "check", "zz", &f]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no project named zz\n"));
}

// ---- dashboard put ----

#[test]
fn put_makes_changes_and_restores_and_the_bytes_sent_are_the_bytes_given() {
    let s = Server::start();
    s.with_projects();
    let one = odd("Copy", "rate");
    let f = file(&s, "copy.json", &one);
    let made = s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]);
    assert_eq!(made.status, 0, "{}", made.stderr);
    assert_eq!(made.stdout, "version 1 of copy in p, made new: there is no version before it to restore\nnext: infr dashboard verify p copy --version 1, which asks every panel as the page does\n");
    assert_eq!(stored(&s, "copy", 1), one, "the file's text, byte for byte");

    let two = one.replace("\"Copy\"", "\"Copy, by route\"");
    let f2 = file(&s, "copy2.json", &two);
    let changed = s.infr(&["dashboard", "put", "p", "copy", &f2, "--base-version", "1", "--note", "by route", "--json"]);
    assert_eq!(changed.status, 0, "{}", changed.stderr);
    let v = changed.json();
    assert_eq!(v["version"], 2);
    assert_eq!(v["previous"], 1);
    assert_eq!(v["restore"], json!({ "command": "infr dashboard restore p copy 1 --base-version 2", "tool": "restore_dashboard", "arguments": { "project": "p", "slug": "copy", "version": 1, "base_version": 2 } }));
    // The follow-up verifies the version written, not whatever is current when it is run.
    assert_eq!(v["verify"], "infr dashboard verify p copy --version 2");
    assert_eq!(v["verify_call"], json!({ "tool": "verify_dashboard", "arguments": { "project": "p", "slug": "copy", "version": 2 } }));
    assert_eq!(stored(&s, "copy", 2), two);
    assert_eq!(versions(&s, "copy"), vec![(2, "owner".into(), "by route".into()), (1, "owner".into(), "a copy".into())]);

    // The undo, exactly as printed by the text form.
    let text = s.infr(&["dashboard", "put", "p", "copy", &f, "--base", "2", "--note", "back to one, by hand"]);
    assert_eq!(text.status, 0, "{}", text.stderr);
    assert_eq!(text.stdout.lines().next().unwrap(), "version 3 of copy in p (was 2); undo: infr dashboard restore p copy 2 --base-version 3");
    let undo: Vec<&str> = text.stdout.lines().next().unwrap().split("undo: infr ").nth(1).unwrap().split(' ').collect();
    let restored = s.infr(&undo);
    assert_eq!(restored.status, 0, "{}", restored.stderr);
    assert_eq!(restored.stdout, "version 4 of copy in p, restored from version 2 (was 3); undo: infr dashboard restore p copy 3 --base-version 4\n");
    assert_eq!(stored(&s, "copy", 4), two, "version 2's text, byte for byte");
    let restore1 = s.infr(&["dashboard", "restore", "p", "copy", "1", "--base-version", "4"]);
    assert_eq!(restore1.status, 0, "{}", restore1.stderr);
    assert_eq!(stored(&s, "copy", 5), one, "version 1's text, byte for byte");
    assert_eq!(versions(&s, "copy")[0], (5, "owner".into(), "restored from version 1".into()));
}

#[test]
fn put_of_a_document_with_a_problem_sends_nothing() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]).status, 0);
    let bad = odd("Copy", "rates");
    let fb = file(&s, "bad.json", &bad);
    let ran = s.infr(&["dashboard", "put", "p", "copy", &fb, "--base-version", "1", "--note", "rates"]);
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines[0], "infr: not taken (422): the dashboard is not taken: 2 problems, each said at its JSON pointer");
    assert!(lines[1].starts_with("  /panels/0/queries/0/fn  ") && lines[1].contains(" (line 8, column "), "{}", lines[1]);
    assert_eq!(lines[3], format!("nothing was written: fix each problem in {fb}, then put it again"));
    assert_eq!(versions(&s, "copy").len(), 1, "nothing was written");

    // On a canned server: the check refused it, and no PUT was sent at all.
    let check = Canned::json("POST", "/v1/check/dashboard", 422, json!({ "error": "the dashboard is not taken: 1 problem, each said at its JSON pointer", "problems": [{ "at": "/panels/0/queries/0/fn", "why": "not rates" }] }));
    let head = Canned { method: "GET", path: "/v1/projects/p/dashboards/copy", status: 200, content_type: "application/json", body: odd("Copy", "rate"), headers: vec![("etag", "\"1\"".into())] };
    let c = canned(vec![check, head]);
    let ran = infr_at(&s, &c.url, &["dashboard", "put", "p", "copy", &fb, "--base-version", "1", "--note", "rates", "--json"]);
    assert_eq!(ran.status, 1);
    assert_eq!(ran.json()["problems"][0]["line"], 8);
    let seen = c.seen.lock().unwrap();
    assert!(!seen.iter().any(|r| r.method == "PUT"), "{:?}", methods(&seen));
    let checked = seen.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(checked.path, "/v1/check/dashboard?project=p");
    assert_eq!(checked.body, bad.as_bytes(), "the check is sent the file's bytes");
}

#[test]
fn put_sends_the_files_bytes_with_its_precondition_and_note() {
    let s = Server::start();
    let text = odd("Copy", "rate");
    let f = file(&s, "copy.json", &text);
    let check = Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true, "schema": "infrensic.dashboard/1", "project_version": 1 }));
    let head = Canned { method: "GET", path: "/v1/projects/p/dashboards/copy", status: 200, content_type: "application/json", body: "{}".into(), headers: vec![("etag", "\"3\"".into())] };
    let put = Canned { headers: vec![("etag", "\"4\"".into())], ..Canned::json("PUT", "/v1/projects/p/dashboards/copy", 200, json!({ "version": 4 })) };
    let c = canned(vec![check, head, put]);
    let ran = infr_at(&s, &c.url, &["dashboard", "put", "p", "copy", &f, "--base-version", "3", "--note", "why: a & b"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let seen = c.seen.lock().unwrap();
    let sent = seen.iter().find(|r| r.method == "PUT").unwrap();
    assert_eq!(sent.body, text.as_bytes(), "tabs, key order, 1e0 and 9007199254740993 as written");
    assert_eq!(sent.path, "/v1/projects/p/dashboards/copy?note=why%3A%20a%20%26%20b");
    let header = |k: &str| sent.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(header("if-match").as_deref(), Some("\"3\""));
    assert_eq!(header("if-none-match"), None);
    assert_eq!(header("content-type").as_deref(), Some("application/json"));
    drop(seen);

    let c = canned(vec![Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true })), Canned { headers: vec![("etag", "\"1\"".into())], ..Canned::json("PUT", "/v1/projects/p/dashboards/copy", 201, json!({ "version": 1 })) }]);
    let ran = infr_at(&s, &c.url, &["dashboard", "put", "p", "copy", &f, "--new", "--note", "new"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let seen = c.seen.lock().unwrap();
    assert_eq!(methods(&seen), vec!["POST /v1/check/dashboard", "PUT /v1/projects/p/dashboards/copy"], "--new reads nothing first");
    let sent = seen.iter().find(|r| r.method == "PUT").unwrap();
    assert_eq!(sent.headers.iter().find(|(n, _)| n == "if-none-match").map(|(_, v)| v.as_str()), Some("*"));
    assert!(!sent.headers.iter().any(|(n, _)| n == "if-match"));
}

#[test]
fn put_of_the_stored_text_sends_nothing_and_says_so() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]).status, 0);
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f, "--base-version", "1", "--note", "again"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("nothing was written: {f} is version 1 of copy in p, byte for byte\n"));
    let json = s.infr(&["dashboard", "put", "p", "copy", &f, "--base-version", "1", "--note", "again", "--json"]).json();
    assert_eq!((json["unchanged"].clone(), json["version"].clone(), json["sent"].clone()), (json!(true), json!(1), json!(false)));
    assert_eq!(versions(&s, "copy").len(), 1);
}

#[test]
fn put_on_a_stale_base_says_who_wrote_the_current_version_and_stops() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]).status, 0);
    let (door, _) = named(&s, "door-ai", Scope::Dashboards);
    let f2 = file(&s, "copy2.json", &odd("Copy 2", "rate"));
    assert_eq!(infr_as(&s, &door, &["dashboard", "put", "p", "copy", &f2, "--base-version", "1", "--note", "group requests by route"]).status, 0);
    let f3 = file(&s, "copy3.json", &odd("Copy 3", "rate"));
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f3, "--base-version", "1", "--note", "mine"]);
    assert_eq!(ran.status, 3, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines[0], "infr: stale (412): the dashboard copy is at version 2, not 1: read it again, and make the change on version 2");
    assert!(lines[1].starts_with("  version 2 is by token:door-ai, 20") && lines[1].ends_with(" UTC: group requests by route"), "{}", lines[1]);
    assert_eq!(lines[2], format!("nothing was written: infr dashboard diff p copy {f3} shows what the file would change on version 2"));
    let v = s.infr(&["dashboard", "put", "p", "copy", &f3, "--base-version", "1", "--note", "mine", "--json"]).json();
    assert_eq!((v["status"].clone(), v["exit"].clone(), v["current"].clone()), (json!(412), json!(3), json!(2)));
    assert_eq!(v["current_version"]["author"], "token:door-ai");
    assert_eq!(v["current_version"]["note"], "group requests by route");
    assert_eq!(versions(&s, "copy").len(), 2, "nothing was written");

    // --new on one that is there: the same.
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f3, "--new", "--note", "mine"]);
    assert_eq!(ran.status, 3, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: stale (412): the dashboard copy is there already, at version 2: "), "{}", ran.stderr);
    assert!(ran.stderr.contains("\n  version 2 is by token:door-ai, "), "{}", ran.stderr);

    // It never tries again by itself: one PUT, on a canned server.
    let c = canned(vec![
        Canned::json("POST", "/v1/check/dashboard", 200, json!({ "ok": true })),
        Canned { headers: vec![("etag", "\"9\"".into())], ..Canned::json("GET", "/v1/projects/p/dashboards/copy/versions", 200, json!({ "project": "p", "dashboard": "copy", "versions": [{ "version": 9, "author": "owner", "note": "", "at_ns": 0, "bytes": 2, "removed": false }], "next": null })) },
        Canned { method: "GET", path: "/v1/projects/p/dashboards/copy", status: 200, content_type: "application/json", body: "{}".into(), headers: vec![("etag", "\"9\"".into())] },
        Canned::json("PUT", "/v1/projects/p/dashboards/copy", 412, json!({ "error": "the dashboard copy is at version 9, not 1: read it again, and make the change on version 9", "current": 9 })),
    ]);
    let ran = infr_at(&s, &c.url, &["dashboard", "put", "p", "copy", &f3, "--base-version", "1", "--note", "mine"]);
    assert_eq!(ran.status, 3);
    assert!(ran.stderr.contains("\n  version 9 is by owner, 1970-01-01 00:00:00 UTC\n"), "{}", ran.stderr);
    assert_eq!(c.seen.lock().unwrap().iter().filter(|r| r.method == "PUT").count(), 1);
}

#[test]
fn put_needs_a_base_and_a_note() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f, "--note", "a copy"]);
    assert_eq!(ran.status, 2, "clap: --base-version or --new");
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f, "--new"]);
    assert_eq!(ran.status, 2, "clap: --note");
    let ran = s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "  "]);
    assert_eq!((ran.status, ran.stderr.as_str()), (2, "infr: give a note that says why the change is made: it is kept with the version, for whoever reads the history\n"));
    // As an MCP tool would call it.
    let c = infr_cli::client::Client::new(infr_cli::client::Sources { url: Some(s.url.clone()), token_file: Some(s.token_file.clone()), ..Default::default() });
    let args = |v: Value| infr_cli::ops::Args::from_value(v).unwrap();
    let doc = odd("Copy", "rate");
    let both = infr_cli::write::put_dashboard(&c, &args(json!({ "project": "p", "slug": "copy", "document": doc, "note": "n", "new": true, "base_version": 1 }))).unwrap_err();
    assert_eq!((both.exit.code(), both.error.as_str()), (2, "give base_version or new, not both"));
    let neither = infr_cli::write::put_dashboard(&c, &args(json!({ "project": "p", "slug": "copy", "document": doc, "note": "n" }))).unwrap_err();
    assert_eq!((neither.exit.code(), neither.error.as_str()), (2, "give base_version, the version the change was made from as read, or new to make it: infr never guesses a version"));
    assert_eq!(s.infr(&["dashboard", "history", "p", "copy"]).status, 4, "nothing was written");
}

#[test]
fn put_by_a_named_token_is_by_that_token_and_a_read_token_is_refused() {
    let s = Server::start();
    s.with_projects();
    let (door, _) = named(&s, "door-ai", Scope::Dashboards);
    let (reader, _) = named(&s, "door-reader", Scope::Read);
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    let ran = infr_as(&s, &reader, &["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]);
    assert_eq!(ran.status, 4, "{}", ran.stderr);
    assert_eq!(ran.stderr, "infr: refused (403): this token, door-reader, may read; writing dashboards needs the scope dashboards\n");
    let ran = infr_as(&s, &door, &["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let restore = infr_as(&s, &door, &["dashboard", "restore", "p", "copy", "1", "--base-version", "1"]);
    assert_eq!(restore.status, 0, "{}", restore.stderr);
    assert_eq!(restore.stdout, "nothing was written: version 1 of copy in p is version 1's text already\n");
    assert_eq!(versions(&s, "copy"), vec![(1, "token:door-ai".into(), "a copy".into())]);
}

// ---- dashboard restore ----

#[test]
fn restore_refuses_a_stale_base_and_a_version_not_kept() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]).status, 0);
    let f2 = file(&s, "copy2.json", &odd("Copy 2", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f2, "--base-version", "1", "--note", "two"]).status, 0);
    let ran = s.infr(&["dashboard", "restore", "p", "copy", "1", "--base-version", "1"]);
    assert_eq!(ran.status, 3, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines[0], "infr: stale (412): the dashboard copy is at version 2, not 1: read it again, and make the change on version 2");
    assert!(lines[1].starts_with("  version 2 is by owner, ") && lines[1].ends_with(": two"), "{}", lines[1]);
    // A conflict requires reading the current version before offering a restore.
    assert_eq!(lines[2], "nothing was written: version 2 is current, made since version 1 was read: read it first (infr dashboard get p copy --version 2, or infr dashboard history p copy), and restore on it only if it should still be undone");
    assert!(!ran.stderr.contains("--base-version 2"), "{}", ran.stderr);
    let ran = s.infr(&["dashboard", "restore", "p", "copy", "9", "--base-version", "2"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): the dashboard copy has no version 9\n"));
    let ran = s.infr(&["dashboard", "restore", "p", "copy", "1"]);
    assert_eq!(ran.status, 2, "clap: --base-version");
    assert_eq!(versions(&s, "copy").len(), 2);
}

// ---- dashboard diff ----

/// A panel: `(id, type, x, y, w, h, title, fn)`.
type Panel<'a> = (&'a str, &'a str, u32, u32, u32, u32, &'a str, &'a str);

/// A dashboard of panels.
fn panels(title: &str, list: &[Panel]) -> String {
    let panels: Vec<Value> = list
        .iter()
        .map(|(id, ty, x, y, w, h, t, f)| {
            json!({ "id": id, "type": ty, "title": t, "grid": { "x": x, "y": y, "w": w, "h": h },
                "options": { "figure": { "value": { "query": "q" } } },
                "queries": [{ "id": "q", "kind": "app-series", "name": "requests_total", "fn": f }] })
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "schema": "infrensic.dashboard/1", "title": title, "project": "p", "panels": panels })).unwrap() + "\n"
}

#[test]
fn diff_says_each_panel_added_removed_moved_resized_and_changed() {
    let s = Server::start();
    s.with_projects();
    let kept = panels("Copy", &[("a", "stat", 0, 0, 6, 4, "A", "rate"), ("b", "stat", 6, 0, 6, 4, "B", "rate"), ("c", "stat", 12, 0, 6, 4, "C", "rate")]);
    let f = file(&s, "kept.json", &kept);
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "kept"]).status, 0);
    let now = panels("Copy 2", &[("a", "stat", 0, 4, 6, 4, "A", "rate"), ("b", "stat", 6, 0, 12, 4, "B, by route", "increase"), ("d", "stat", 18, 0, 6, 4, "D", "rate")]);
    let fn_ = file(&s, "now.json", &now);
    let ran = s.infr(&["dashboard", "diff", "p", "copy", &fn_]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let out = ran.stdout;
    let head = format!("{fn_} against version 1 of copy in p: 2 panels changed, 1 added, 1 removed, and 1 other field\n");
    assert!(out.starts_with(&head), "{out}");
    for line in [
        "+ panel d (stat) at x 18, y 0, 6 wide and 4 high\n",
        "- panel c (stat), which was at x 12, y 0\n",
        "~ panel a (stat) moved from x 0, y 0 to x 0, y 4\n",
        "~ panel b (stat) resized from 6 by 4 to 12 by 4\n",
        "~ panel b (stat): ~ /panels/1/title  \"B\" -> \"B, by route\"\n",
        "~ panel b (stat): ~ /panels/1/queries/0/fn  \"rate\" -> \"increase\"\n",
        "~ /title  \"Copy\" -> \"Copy 2\"\n",
    ] {
        assert!(out.contains(line), "no {line:?} in\n{out}");
    }
    assert!(out.contains("\nthe text, line by line: 16 lines differ\n@@ -"), "{out}");
    assert!(out.contains("\n-  \"title\": \"Copy\"\n+  \"title\": \"Copy 2\"\n"), "{out}");
    let v = s.infr(&["dashboard", "diff", "p", "copy", &fn_, "--json"]).json();
    assert_eq!((v["version"].clone(), v["same_bytes"].clone(), v["same"].clone()), (json!(1), json!(false), json!(false)));
    let changes = v["changes"].as_array().unwrap();
    assert!(changes.contains(&json!({ "op": "~", "what": "moved", "panel": "a", "type": "stat", "at": "/panels/0/grid", "was": { "x": 0, "y": 0 }, "now": { "x": 0, "y": 4 } })), "{changes:?}");
    assert!(changes.contains(&json!({ "op": "~", "what": "field", "panel": "b", "type": "stat", "at": "/panels/1/queries/0/fn", "was": "rate", "now": "increase" })), "{changes:?}");
    assert!(changes.contains(&json!({ "op": "-", "what": "removed", "panel": "c", "type": "stat", "at": "/panels/2", "was": { "x": 12, "y": 0, "w": 6, "h": 4 } })), "{changes:?}");
    assert_eq!(versions(&s, "copy").len(), 1, "a diff writes nothing");
}

#[test]
fn diff_of_a_moved_panel_alone() {
    let s = Server::start();
    s.with_projects();
    let kept = panels("Copy", &[("a", "stat", 0, 0, 6, 4, "A", "rate"), ("b", "stat", 6, 0, 6, 4, "B", "rate")]);
    let f = file(&s, "kept.json", &kept);
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "kept"]).status, 0);
    let now = panels("Copy", &[("a", "stat", 12, 8, 6, 4, "A", "rate"), ("b", "stat", 6, 0, 6, 4, "B", "rate")]);
    let fm = file(&s, "moved.json", &now);
    let ran = s.infr(&["dashboard", "diff", "p", "copy", &fm]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let structural: Vec<&str> = ran.stdout.lines().take_while(|l| !l.is_empty()).collect();
    assert_eq!(structural, vec![format!("{fm} against version 1 of copy in p: 1 panel changed").as_str(), "~ panel a (stat) moved from x 0, y 0 to x 12, y 8"]);
}

#[test]
fn diff_of_the_same_bytes_and_of_the_same_document_written_otherwise() {
    let s = Server::start();
    s.with_projects();
    let text = odd("Copy", "rate");
    let f = file(&s, "copy.json", &text);
    assert_eq!(s.infr(&["dashboard", "put", "p", "copy", &f, "--new", "--note", "a copy"]).status, 0);
    let ran = s.infr(&["dashboard", "diff", "p", "copy", &f]);
    assert_eq!((ran.status, ran.stdout.as_str()), (0, format!("{f} is version 1 of copy in p, byte for byte: putting it would write nothing\n").as_str()));
    // The same document as JSON reads it: pretty, keys sorted, and 1e0 as 1.0, 0.0 as 0.
    let same: Value = serde_json::from_str(&text).unwrap();
    let other = serde_json::to_string_pretty(&same).unwrap().replace("\"slow_above\": 1.0", "\"slow_above\": 1").replace("\"slow_above\": 0.0", "\"slow_above\": 0e5");
    assert!(other.contains("\"failing_above\": 9007199254740993"), "{other}");
    let fo = file(&s, "other.json", &other);
    let ran = s.infr(&["dashboard", "diff", "p", "copy", &fo]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout.starts_with(&format!("{fo} against version 1 of copy in p: the same document, written otherwise: its spacing, key order or number spelling differ\n")), "{}", ran.stdout);
    assert!(ran.stdout.contains("\nthe text, line by line: "), "{}", ran.stdout);
    let v = s.infr(&["dashboard", "diff", "p", "copy", &fo, "--json"]).json();
    assert_eq!((v["same_bytes"].clone(), v["same"].clone(), v["changes"].clone()), (json!(false), json!(true), json!([])));
    // 9007199254740993 and 9007199254740992 are two numbers, as written.
    let near = file(&s, "near.json", &text.replace("9007199254740993", "9007199254740992"));
    let ran = s.infr(&["dashboard", "diff", "p", "copy", &near]);
    assert!(ran.stdout.contains("~ panel requests (stat): ~ /panels/0/options/figure/failing_above  9007199254740993 -> 9007199254740992\n"), "{}", ran.stdout);
}

#[test]
fn diff_refuses_a_dashboard_not_there_and_text_that_is_not_json() {
    let s = Server::start();
    s.with_projects();
    let f = file(&s, "copy.json", &odd("Copy", "rate"));
    let ran = s.infr(&["dashboard", "diff", "p", "nope", &f]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no dashboard nope in the project p\n"));
    let fb = file(&s, "broken.json", "{\n  \"title\": \"x\",\n  oops\n}\n");
    let ran = s.infr(&["dashboard", "diff", "p", "overview", &fb]);
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    assert!(ran.stderr.starts_with(&format!("infr: {fb} is not JSON, so it is compared with nothing\n  /  ")), "{}", ran.stderr);
    assert!(ran.stderr.ends_with(" (line 3, column 3)\n"), "{}", ran.stderr);
}

// ---- generate ----

#[test]
fn generate_writes_the_landing_and_says_how_to_undo_it() {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    // An HTTP counter of web with route and status labels, as tests/discover.rs seeds it: the
    // seed's own data makes no panel.
    let t = |secs: u64| seed.from + secs * 1_000_000_000;
    let web = [("service.name", "web"), ("k8s.namespace.name", "lab")];
    let rising = |per: f64| (0..=8).map(|i| (t(40 + i * 20), i as f64 * per)).collect::<Vec<_>>();
    s.run(async {
        for (route, status, per) in [("/a", "200", 10.0), ("/a", "500", 2.0)] {
            seed::send(&*s.store, &seed.p_web, infr_server::otlp::Signal::Metrics, seed::counter_request(&web, "http_server_requests_total", &[("route", route), ("status_code", status)], t(30), &rising(per))).await;
        }
    });
    let (from, to) = (seed.from.to_string(), seed.to.to_string());
    let ran = s.infr(&["generate", "p", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let first = ran.stdout.lines().next().unwrap();
    assert!(first.starts_with("version 2 of the landing overview in p was written from what the project sent from ") && first.contains(" panels"), "{}", ran.stdout);
    assert!(ran.stdout.contains("\nundo: infr dashboard restore p overview 1 --base-version 2\n"), "{}", ran.stdout);
    assert_eq!(versions(&s, "overview")[0].1, "infrensic");
    // The owner's change makes the landing the owner's: the generator refuses, in its words.
    let mine = file(&s, "mine.json", &odd("Mine", "rate"));
    assert_eq!(s.infr(&["dashboard", "put", "p", "overview", &mine, "--base-version", "2", "--note", "mine"]).status, 0);
    let ran = s.infr(&["generate", "p", "--from", &from, "--to", &to]);
    assert_eq!(ran.status, 3, "{}", ran.stderr);
    assert_eq!(ran.stderr, "infr: conflict (409): the landing is the owner's since version 3: the generator does not change it\n");
    let v = s.infr(&["generate", "p", "--from", &from, "--to", &to, "--json"]).json();
    assert_eq!((v["status"].clone(), v["exit"].clone(), v["since"].clone(), v["landing"].clone()), (json!(409), json!(3), json!(3), json!("overview")));
}

#[test]
fn generate_says_when_it_wrote_nothing_and_why() {
    let s = Server::start();
    let seed = s.run(seed::projects_seed(&s.store, TENANT));
    let (from, to) = (seed.to.to_string(), (seed.to + 300_000_000_000).to_string());
    let ran = s.infr(&["generate", "q", "--from", &from, "--to", &to]);
    // Nothing written for want of evidence is not done: status 1, with the server's words.
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    assert_eq!(ran.stdout, "nothing was written: nothing the project sent in the window read makes a panel: the landing is kept as it is. The landing overview stays at version 1\n");
    assert_eq!(versions_of(&s, "q", "overview"), 1);
    let with_lines = s.infr(&["generate", "q", "--from", &seed.from.to_string(), "--to", &seed.to.to_string()]);
    assert_eq!(with_lines.status, 0, "{}", with_lines.stderr);
    assert_eq!(versions_of(&s, "q", "overview"), 2);
}

fn versions_of(s: &Server, project: &str, slug: &str) -> usize {
    s.infr(&["dashboard", "history", project, slug, "--json"]).json()["versions"].as_array().unwrap().len()
}

#[test]
fn generate_reports_what_the_server_answered_as_it_said_it() {
    let s = Server::start();
    let history = Canned::json(
        "GET",
        "/v1/projects/p/dashboards/overview/versions",
        200,
        json!({ "project": "p", "dashboard": "overview", "versions": [{ "version": 7, "author": "infrensic", "note": "", "at_ns": 0, "bytes": 2, "removed": false }, { "version": 6, "author": "infrensic", "note": "", "at_ns": 0, "bytes": 2, "removed": false }], "next": 6 }),
    );
    let written = Canned::json(
        "POST",
        "/v1/projects/p/generate",
        200,
        json!({ "landing": "overview", "k": 5, "from": 1_000_000_000_000u64, "to": 4_600_000_000_000u64, "version": 7, "panels": 9, "made": "from evidence", "left_out": ["the panel requests holds 16 queries, and 2 routes were left out: /a, /b"] }),
    );
    let now = Canned::json("GET", "/v1/now", 200, json!({ "v": 4_600_000_000_000u64, "k": 5, "project": { "name": "p", "version": 2 } }));
    let c = canned(vec![written, history.clone(), now]);
    let ran = infr_at(&s, &c.url, &["generate", "p", "--from", "1000000000000", "--to", "4600000000000", "--k", "5"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "version 7 of the landing overview in p was written from what the project sent from 1970-01-01 00:16:40 UTC to 1970-01-01 01:16:40 UTC, at K 5: 9 panels\nleft out: the panel requests holds 16 queries, and 2 routes were left out: /a, /b\nundo: infr dashboard restore p overview 6 --base-version 7\n"
    );
    let asked = c.seen.lock().unwrap().iter().find(|r| r.method == "POST").unwrap().path.clone();
    assert_eq!(asked, "/v1/projects/p/generate?from=1000000000000&to=4600000000000&k=5");

    // Asked no time: the server's own hour before V.
    let unchanged = Canned::json("POST", "/v1/projects/p/generate", 200, json!({ "landing": "overview", "k": 5, "from": 1, "to": 2, "version": 7, "unchanged": true, "left_out": ["a"] }));
    let c = canned(vec![unchanged]);
    let ran = infr_at(&s, &c.url, &["generate", "p"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "nothing was written: what the project sent makes no panel the landing lacks: the landing overview is kept as it is, at version 7\nleft out: a\n");
    assert_eq!(methods(&c.seen.lock().unwrap()), vec!["POST /v1/projects/p/generate"]);
    assert_eq!(c.seen.lock().unwrap()[0].path, "/v1/projects/p/generate");

    let raced = Canned::json("POST", "/v1/projects/p/generate", 412, json!({ "error": "the landing overview moved from version 7 to version 8 while the generator read what the project sent: an edit won the race, and the generator wrote nothing", "landing": "overview", "current": 8 }));
    let c = canned(vec![raced]);
    let ran = infr_at(&s, &c.url, &["generate", "p"]);
    assert_eq!((ran.status, ran.stderr.as_str()), (3, "infr: stale (412): the landing overview moved from version 7 to version 8 while the generator read what the project sent: an edit won the race, and the generator wrote nothing\n"));
}

// ---- project put ----

const PROJECT_R: &str = "{ \"schema\": \"infrensic.project/1\",\n  \"name\": \"r\", \"title\": \"R\",\n  \"parts\": [ { \"id\": \"web\", \"source\": { \"service.name\": \"web\" } } ],\n  \"landing\": \"overview\" }\n";

#[test]
fn project_put_makes_and_changes_a_project() {
    let s = Server::start();
    let f = file(&s, "r.json", PROJECT_R);
    let ran = s.infr(&["project", "put", "r", &f, "--new"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout.starts_with("version 1 of the project r, made new, with its landing overview\n"), "{}", ran.stdout);
    let two = PROJECT_R.replace("\"R\"", "\"R, retitled\"");
    let f2 = file(&s, "r2.json", &two);
    let ran = s.infr(&["project", "put", "r", &f2, "--base-version", "1", "--json"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!((ran.json()["version"].clone(), ran.json()["previous"].clone()), (json!(2), json!(1)));
    let text = s.infr(&["project", "put", "r", &f2, "--base-version", "1"]);
    assert_eq!(text.status, 3, "{}", text.stderr);
    assert!(text.stderr.starts_with("infr: stale (412): the project r is at version 2, not 1: "), "{}", text.stderr);
    // A problem, at its pointer, line and column; nothing sent.
    let bad = file(&s, "bad.json", &PROJECT_R.replace("\"name\": \"r\"", "\"name\": \"s\""));
    let ran = s.infr(&["project", "put", "r", &bad, "--base-version", "2"]);
    assert_eq!(ran.status, 1, "{}", ran.stderr);
    assert!(ran.stderr.contains("\n  /name  ") && ran.stderr.contains(" (line 2, column 11)\n"), "{}", ran.stderr);
}

#[test]
fn project_put_and_token_make_need_the_admin_scope_and_say_so() {
    let s = Server::start();
    s.with_projects();
    let (door, _) = named(&s, "door-ai", Scope::Dashboards);
    let f = file(&s, "r.json", PROJECT_R);
    let ran = infr_as(&s, &door, &["project", "put", "r", &f, "--new"]);
    assert_eq!(ran.status, 4, "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "infr: refused (403): this token, door-ai, may read and write dashboards; PUT /v1/projects/r needs the scope admin\n  a project needs a token of scope admin, and this one's is dashboards: the owner's token, or one made on the server's machine with infr-server api-token --name NAME --scope admin --to FILE\n"
    );
    let to = s.home.path().join("ingest.token");
    let ran = infr_as(&s, &door, &["token", "make", "p", "sender-a", "--to", &to.display().to_string()]);
    assert_eq!(ran.status, 4, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: refused (403): this token, door-ai, may read and write dashboards; POST /v1/projects/p/tokens needs the scope admin\n  an ingest token needs a token of scope admin, and this one's is dashboards: "), "{}", ran.stderr);
    assert!(!to.exists(), "no file is left behind");
    let v = infr_as(&s, &door, &["token", "make", "p", "sender-a", "--to", &to.display().to_string(), "--json"]).json();
    assert_eq!((v["status"].clone(), v["exit"].clone(), v["scope"].clone(), v["needs"].clone()), (json!(403), json!(4), json!("dashboards"), json!("admin")));
}

// ---- token make ----

#[test]
fn token_make_writes_the_token_to_a_new_owner_only_file_and_never_prints_it() {
    let s = Server::start();
    s.with_projects();
    let to: PathBuf = s.home.path().join("p-sender.token");
    let path = to.display().to_string();
    let args = ["token", "make", "p", "sender-a", "--to", path.as_str()];
    let ran = s.infr(&args);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    let secret = std::fs::read_to_string(&to).unwrap();
    s.secret(secret.trim());
    s.check(&ran, &args);
    assert!(secret.trim().len() >= 32 && secret.ends_with('\n'), "a token and a newline");
    assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o777, 0o600);
    let sender = ran.stdout.split("sender ").nth(1).unwrap().split(',').next().unwrap().to_string();
    assert_eq!(sender.len(), 32, "{}", ran.stdout);
    assert_eq!(ran.stdout, format!("made the ingest token sender-a of p, sender {sender}, written to {path}, which only you can read\n"));
    assert_eq!(ran.stderr, "");

    // Never over a file, and nothing asked of the server.
    let again = s.infr(&args);
    assert_eq!(again.status, 2, "{}", again.stderr);
    assert_eq!(again.stderr, format!("infr: {path} is there already: a token is written to a new file only, so nothing was made\n"));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), secret, "the file is as it was");
    let c = canned(vec![]);
    let ran = infr_at(&s, &c.url, &args);
    assert_eq!(ran.status, 2);
    assert!(c.seen.lock().unwrap().is_empty());

    let json = s.infr(&["token", "make", "p", "sender-b", "--to", &s.home.path().join("b.token").display().to_string(), "--json"]);
    assert_eq!(json.status, 0, "{}", json.stderr);
    let b = std::fs::read_to_string(s.home.path().join("b.token")).unwrap();
    s.secret(b.trim());
    s.check(&json, &["token", "make"]);
    let v = json.json();
    assert!(v.get("token").is_none(), "{v}");
    assert_eq!((v["name"].clone(), v["project"].clone()), (json!("sender-b"), json!("p")));
}

#[test]
fn token_make_refusals_leave_no_file() {
    let s = Server::start();
    s.with_projects();
    let to = s.home.path().join("a.token");
    let path = to.display().to_string();
    assert_eq!(s.infr(&["token", "make", "p", "sender-a", "--to", &path]).status, 0);
    s.secret(std::fs::read_to_string(&to).unwrap().trim());
    let other = s.home.path().join("again.token");
    let ran = s.infr(&["token", "make", "p", "sender-a", "--to", &other.display().to_string()]);
    assert_eq!(ran.status, 3, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("infr: conflict (409): "), "{}", ran.stderr);
    assert!(!other.exists());
    let ran = s.infr(&["token", "make", "zz", "sender-z", "--to", &other.display().to_string()]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, "infr: refused (404): no project named zz\n"));
    assert!(!other.exists());
    let nowhere = s.home.path().join("no/such/dir/t.token").display().to_string();
    let ran = s.infr(&["token", "make", "p", "sender-n", "--to", &nowhere]);
    assert_eq!(ran.status, 2, "{}", ran.stderr);
    assert!(ran.stderr.starts_with(&format!("infr: {nowhere} is not made: ")), "{}", ran.stderr);
}

/// The files of a directory, by name.
fn names_in(dir: &std::path::Path) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    all.sort();
    all
}

// The destination appears only with a complete token, and the issued secret is redacted from output.
#[test]
fn token_make_publishes_the_whole_token_alone_and_a_made_token_not_written_says_how_to_recover() {
    let s = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("t.token");
    let path = to.display().to_string();
    let token = random_token();
    s.secret(&token);
    // The server echoes the token where infr prints: it was registered first, so it is never shown.
    let echoes = canned(vec![Canned::json("POST", "/v1/projects/p/tokens", 201, json!({ "project": "p", "name": token, "sender": "s1", "scope": "ingest", "token": token }))]);
    let ran = infr_at(&s, &echoes.url, &["token", "make", "p", "a", "--to", &path]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("made the ingest token [token] of p, sender s1, written to {path}, which only you can read\n"));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), format!("{token}\n"));
    assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(names_in(dir.path()), vec!["t.token".to_string()], "the private file it was staged in is gone");
    // Made, and no token in the answer: nothing at the file, nothing staged, and how to recover.
    std::fs::remove_file(&to).unwrap();
    let tokenless = canned(vec![Canned::json("POST", "/v1/projects/p/tokens", 201, json!({ "project": "p", "name": "a", "sender": "s 1" }))]);
    let ran = infr_at(&s, &tokenless.url, &["token", "make", "p", "a", "--to", &path]);
    assert_eq!((ran.status, ran.stderr.as_str()), (4, format!("infr: the server made the ingest token a, and gave no token back: nothing is at {path}. Revoke it (DELETE /v1/projects/p/tokens/a?sender=s%201) and make it again\n").as_str()));
    assert!(names_in(dir.path()).is_empty(), "{:?}", names_in(dir.path()));
    // Refused: nothing made, nothing left.
    let refused = canned(vec![Canned::json("POST", "/v1/projects/p/tokens", 403, json!({ "error": "this token may read", "scope": "read", "needs": "admin" }))]);
    assert_eq!(infr_at(&s, &refused.url, &["token", "make", "p", "a", "--to", &path]).status, 4);
    assert!(names_in(dir.path()).is_empty(), "{:?}", names_in(dir.path()));
}

// Generation sends the versions in a held address so the server can reject stale writes.
#[test]
fn generate_at_a_held_address_sends_its_versions_and_a_mismatch_writes_nothing() {
    let s = Server::start();
    let now = Canned::json("GET", "/v1/now", 200, json!({ "v": 4_600_000_000_000u64, "k": 50, "project": { "name": "p", "version": 3 } }));
    let moved = Canned::json("POST", "/v1/projects/p/generate", 409, json!({ "error": "the project p is at version 3, not 2: the generator examines what is current and wrote nothing; read the project and its landing again, and ask with their versions", "project_version": 3, "landing": "overview", "current": 5 }));
    let c = canned(vec![now.clone(), moved]);
    let at = "?view=board&project=p&dash=overview&pv=2&dv=4&from=1000000000000&to=4600000000000&k=5";
    let ran = infr_at(&s, &c.url, &["generate", "p", "--at", at]);
    assert_eq!(ran.status, 3, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stderr, "infr: conflict (409): the project p is at version 3, not 2: the generator examines what is current and wrote nothing; read the project and its landing again, and ask with their versions\nnothing was written: read the project and its landing again (infr discover p, infr dashboard get p SLUG), and generate at an address of their versions\n");
    let asked = c.seen.lock().unwrap().iter().find(|r| r.method == "POST").unwrap().path.clone();
    assert_eq!(asked, "/v1/projects/p/generate?from=1000000000000&to=4600000000000&k=5&project_version=2&landing=overview&landing_version=4");
    // An address with no dash is the landing's: its version alone.
    let written = Canned::json("POST", "/v1/projects/p/generate", 200, json!({ "landing": "overview", "k": 5, "from": 1, "to": 2, "made_by_this_call": true, "version": 5, "panels": 3, "made": "from evidence" }));
    let c = canned(vec![now.clone(), written]);
    let ran = infr_at(&s, &c.url, &["generate", "p", "--at", "?project=p&pv=2&dv=4&from=1000000000000&to=4600000000000&k=5"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(c.seen.lock().unwrap().iter().find(|r| r.method == "POST").unwrap().path, "/v1/projects/p/generate?from=1000000000000&to=4600000000000&k=5&project_version=2&landing_version=4");
    // Times alone name no version: none is sent.
    let c = canned(vec![now, Canned::json("POST", "/v1/projects/p/generate", 200, json!({ "landing": "overview", "k": 5, "from": 1, "to": 2, "made_by_this_call": true, "version": 5, "panels": 3 }))]);
    assert_eq!(infr_at(&s, &c.url, &["generate", "p", "--from", "1000000000000", "--to", "4600000000000", "--k", "5"]).status, 0);
    assert_eq!(c.seen.lock().unwrap().iter().find(|r| r.method == "POST").unwrap().path, "/v1/projects/p/generate?from=1000000000000&to=4600000000000&k=5");
}

// Only the call that writes a version receives an undo command, derived from its response.
#[test]
fn a_generate_that_wrote_says_its_undo_from_its_answer_and_another_calls_write_has_none() {
    let s = Server::start();
    // The history is not readable: the undo is the answer's own, the version before the one written.
    let history = Canned::json("GET", "/v1/projects/p/dashboards/overview/versions", 503, json!({ "error": "the database is not answering" }));
    let written = Canned::json("POST", "/v1/projects/p/generate", 200, json!({ "landing": "overview", "k": 5, "from": 1, "to": 2, "made_by_this_call": true, "version": 7, "panels": 3, "made": "from evidence" }));
    let c = canned(vec![written, history.clone()]);
    let ran = infr_at(&s, &c.url, &["generate", "p"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout.ends_with("\nundo: infr dashboard restore p overview 6 --base-version 7\n"), "{}", ran.stdout);
    assert_eq!(methods(&c.seen.lock().unwrap()), vec!["POST /v1/projects/p/generate"], "no second request");
    let v = infr_at(&s, &c.url, &["generate", "p", "--json"]).json();
    assert_eq!(v["undo"]["arguments"], json!({ "project": "p", "slug": "overview", "version": 6, "base_version": 7 }));
    // Another call's write, given again: not this call's to undo.
    let theirs = Canned::json("POST", "/v1/projects/p/generate", 200, json!({ "landing": "overview", "k": 5, "from": 1, "to": 2, "made_by_this_call": false, "version": 7, "panels": 3, "made": "from evidence" }));
    let c = canned(vec![theirs, history]);
    let ran = infr_at(&s, &c.url, &["generate", "p"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert!(ran.stdout.starts_with("version 7 of the landing overview in p was written by another call of generate, from "), "{}", ran.stdout);
    assert!(ran.stdout.ends_with("\nno undo: another call of generate wrote this version, not this one: it is not this call's to undo; read the landing's history to see it\n"), "{}", ran.stdout);
    let v = infr_at(&s, &c.url, &["generate", "p", "--json"]).json();
    assert_eq!(v["undo"], Value::Null);
}

// A restore names its base version. Removing a restored dashboard undoes the restore.
#[test]
fn a_restore_always_sends_its_base_and_says_the_servers_undo() {
    let s = Server::start();
    let removed = Canned::json("POST", "/v1/projects/p/dashboards/copy/versions/1/restore", 200, json!({ "version": 4, "undo": { "method": "DELETE", "path": "/v1/projects/p/dashboards/copy", "if_match": 4 } }));
    let c = canned(vec![removed]);
    let ran = infr_at(&s, &c.url, &["dashboard", "restore", "p", "copy", "1", "--base-version", "3"]);
    assert_eq!(ran.status, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "version 4 of copy in p, restored from version 1 (was 3); undo: version 3 was its removal, so removing it again undoes this: DELETE /v1/projects/p/dashboards/copy with If-Match: \"4\", which no infr command sends\n");
    let seen = c.seen.lock().unwrap().clone();
    assert_eq!(seen[0].headers.iter().find(|(k, _)| k == "if-match").map(|(_, v)| v.as_str()), Some("\"3\""));
    let v = infr_at(&s, &c.url, &["dashboard", "restore", "p", "copy", "1", "--base-version", "3", "--json"]).json();
    assert_eq!((v["restore"].clone(), v["remove"]["method"].clone(), v["verify"].clone()), (Value::Null, json!("DELETE"), json!("infr dashboard verify p copy --version 4")));
    // No base, no request: by the command and by the operation an MCP call is.
    let none = canned(vec![]);
    assert_eq!(infr_at(&s, &none.url, &["dashboard", "restore", "p", "copy", "1"]).status, 2);
    let client = infr_cli::client::Client::new(infr_cli::client::Sources { url: Some(none.url.clone()), token_file: Some(s.token_file.clone()), ..Default::default() });
    let args = infr_cli::ops::Args::from_value(json!({ "project": "p", "slug": "copy", "version": 1 })).unwrap();
    let r = infr_cli::ops::restore_dashboard(&client, &args).unwrap_err();
    assert_eq!((r.exit.code(), r.error.as_str()), (2, "give base_version, the dashboard's current version as read: infr never guesses a version"));
    assert!(none.seen.lock().unwrap().is_empty(), "nothing asked");
}

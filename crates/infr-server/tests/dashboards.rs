//! Dashboards through their routes, in both stores: kept by version, checked against their
//! project's current version as they are saved, removed, restored, and given back as the file
//! that was sent.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask};
use infr_server::api::{Setup, router_with};
use infr_server::schema::Schemas;
use infr_server::store::{Registry, Store};
use infr_server::store_memory::MemoryStore;
use serde::Serialize;
use serde_json::{Value, json};

fn example(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json_of(name: &str) -> Value {
    serde_json::from_str(&example(name)).unwrap()
}

const NEW: (&str, &str) = ("if-none-match", "*");

fn at(version: u64) -> (&'static str, String) {
    ("if-match", format!("\"{version}\""))
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    router_with(Arc::clone(store), tenant.into(), "t".into(), Setup::default())
}

/// A dashboard of one stat, with no parts.
fn small(project: &str, title: &str) -> String {
    let doc = json!({
        "schema": "infrensic.dashboard/1", "title": title, "project": project, "time": { "default": "1h" },
        "panels": [{ "id": "one", "type": "stat", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 }, "options": { "figure": { "value": { "query": "q" } } }, "queries": [{ "id": "q", "kind": "app-series", "name": "http_requests_total", "fn": "rate" }] }]
    });
    serde_json::to_string_pretty(&doc).unwrap()
}

/// The document with the value at `pointer` set, made where its parent has none.
fn set(doc: &Value, pointer: &str, value: Value) -> String {
    let mut doc = doc.clone();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    match doc.pointer_mut(parent).unwrap_or_else(|| panic!("no {parent}")) {
        Value::Object(map) => {
            map.insert(key.to_string(), value);
        }
        Value::Array(items) => items[key.parse::<usize>().unwrap()] = value,
        other => panic!("{parent} is {other}"),
    }
    serde_json::to_string_pretty(&doc).unwrap()
}

async fn make_standin(app: &Router) {
    let made = ask(app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
}

async fn starter_replaced<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let listed = ask(&app, "GET", "/v1/projects/standin/dashboards", &[BEARER], "").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
    let listed = listed.json();
    assert_eq!((listed["project"].as_str(), listed["landing"].as_str()), (Some("standin"), Some("overview")), "{listed}");
    let overview = &listed["dashboards"][0];
    assert_eq!((overview["slug"].as_str(), overview["version"].as_u64(), overview["author"].as_str(), overview["note"].as_str(), overview["panels"].as_u64()), (Some("overview"), Some(1), Some("infrensic"), Some("made with the project"), Some(0)), "{listed}");
    let (k, v) = at(1);
    let owners = ask(&app, "PUT", "/v1/projects/standin/dashboards/overview", &[BEARER, (k, &v)], small("standin", "The owner's")).await;
    assert_eq!((owners.status, owners.json()), (StatusCode::OK, json!({ "version": 2 })), "{}", owners.text);
    // A generator's save, made on the starter it examined, after the owner's edit.
    let late = ask(&app, "PUT", "/v1/projects/standin/dashboards/overview", &[BEARER, (k, &v)], small("standin", "Generated")).await;
    assert_eq!((late.status, late.json()["current"].as_u64()), (StatusCode::PRECONDITION_FAILED, Some(2)), "{}", late.text);
    assert_eq!(ask(&app, "GET", "/v1/projects/standin/dashboards/overview", &[BEARER], "").await.text, small("standin", "The owner's"));
}

#[tokio::test]
async fn the_starter_is_listed_and_replaced_only_at_its_version() {
    starter_replaced(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_the_starter_is_listed_and_replaced_only_at_its_version() {
    let Some(store) = common::sql_store().await else { return };
    starter_replaced(Arc::new(store), &tenant("t-dash")).await;
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

async fn file_comes_back<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let mut doc = json_of("every-type.dashboard.json");
    let html = "<p>Où sont les gens ?</p>".repeat(19_000);
    assert_eq!((html.chars().count(), html.len()), (475_000, 494_000));
    doc["panels"][11]["options"]["html"] = json!(html);
    // Keys in serde_json's order, tabs, and no final newline.
    let mut text = Vec::new();
    doc.serialize(&mut serde_json::Serializer::with_formatter(&mut text, serde_json::ser::PrettyFormatter::with_indent(b"\t"))).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(!text.ends_with('\n') && text.contains("\n\t\"panels\""));
    let saved = ask(&app, "PUT", "/v1/projects/standin/dashboards/flow-check", &[BEARER, NEW], text.clone()).await;
    assert_eq!((saved.status, saved.json()), (StatusCode::CREATED, json!({ "version": 1 })), "{}", &saved.text[..saved.text.len().min(2000)]);
    let back = ask(&app, "GET", "/v1/projects/standin/dashboards/flow-check", &[BEARER], "").await;
    assert_eq!((back.status, back.etag.as_deref()), (StatusCode::OK, Some("\"1\"")));
    assert!(back.text == text, "the file comes back byte for byte");
    let (k, v) = at(1);
    let again = ask(&app, "PUT", "/v1/projects/standin/dashboards/flow-check", &[BEARER, (k, &v)], text).await;
    assert_eq!((again.status, again.json()), (StatusCode::OK, json!({ "version": 1, "unchanged": true })));
}

#[tokio::test]
async fn a_dashboard_file_comes_back_as_it_went() {
    file_comes_back(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_a_dashboard_file_comes_back_as_it_went() {
    let Some(store) = common::sql_store().await else { return };
    file_comes_back(Arc::new(store), &tenant("t-dash")).await;
}

async fn check_as_put<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let doc = json_of("every-type.dashboard.json");
    let mut texts: Vec<(String, String)> = common::mistakes().into_iter().map(|(pointer, value, _, _)| (pointer.to_string(), set(&doc, pointer, value))).collect();
    let pretty = serde_json::to_string_pretty(&doc).unwrap();
    let twice = pretty.replacen("\"title\": \"Every type\",", "\"title\": \"Every type\",\n  \"title\": \"Again\",", 1);
    assert_ne!(twice, pretty);
    texts.push(("a key twice".into(), twice));
    for (case, text) in texts {
        let checked = ask(&app, "POST", "/v1/check/dashboard?project=standin", &[BEARER], text.clone()).await;
        let put = ask(&app, "PUT", "/v1/projects/standin/dashboards/mistaken", &[BEARER, NEW], text).await;
        assert_eq!(checked.status, StatusCode::UNPROCESSABLE_ENTITY, "{case}: {}", checked.text);
        assert_eq!((put.status, &put.json()["problems"]), (checked.status, &checked.json()["problems"]), "{case}: the check answers as the PUT does");
        assert!(!checked.json()["problems"].as_array().unwrap().is_empty(), "{case}");
        assert_eq!(ask(&app, "GET", "/v1/projects/standin/dashboards/mistaken", &[BEARER], "").await.status, StatusCode::NOT_FOUND, "{case}: the PUT stored nothing");
    }
    let taken = ask(&app, "POST", "/v1/check/dashboard?project=standin", &[BEARER], example("every-type.dashboard.json")).await;
    assert_eq!((taken.status, taken.json()["ok"].as_bool(), taken.json()["project_version"].as_u64()), (StatusCode::OK, Some(true), Some(1)), "{}", taken.text);
    let nowhere = ask(&app, "POST", "/v1/check/dashboard?project=nope", &[BEARER], example("every-type.dashboard.json")).await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND, "{}", nowhere.text);
}

#[tokio::test]
async fn the_check_answers_as_the_put_does() {
    check_as_put(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_the_check_answers_as_the_put_does() {
    let Some(store) = common::sql_store().await else { return };
    check_as_put(Arc::new(store), &tenant("t-dash")).await;
}

async fn landing_named_check<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let mut project = json_of("standin.project.json");
    project["landing"] = json!("check");
    let made = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], serde_json::to_string_pretty(&project).unwrap()).await;
    assert_eq!((made.status, made.json()["starter"].as_str()), (StatusCode::CREATED, Some("check")), "{}", made.text);
    let opened = ask(&app, "GET", "/v1/projects/standin/dashboards/check", &[BEARER], "").await;
    assert_eq!((opened.status, opened.etag.as_deref()), (StatusCode::OK, Some("\"1\"")), "{}", opened.text);
    assert_eq!(opened.json()["panels"], json!([]), "the starter");
    let (k, v) = at(1);
    let changed = ask(&app, "PUT", "/v1/projects/standin/dashboards/check", &[BEARER, (k, &v)], small("standin", "Check")).await;
    assert_eq!((changed.status, changed.json()), (StatusCode::OK, json!({ "version": 2 })), "{}", changed.text);
    let listed = ask(&app, "GET", "/v1/projects/standin/dashboards", &[BEARER], "").await.json();
    assert_eq!((listed["landing"].as_str(), listed["dashboards"][0]["slug"].as_str(), listed["dashboards"][0]["version"].as_u64(), listed["dashboards"][0]["title"].as_str()), (Some("check"), Some("check"), Some(2), Some("Check")), "{listed}");
}

#[tokio::test]
async fn a_landing_named_check_is_an_ordinary_dashboard() {
    landing_named_check(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_a_landing_named_check_is_an_ordinary_dashboard() {
    let Some(store) = common::sql_store().await else { return };
    landing_named_check(Arc::new(store), &tenant("t-dash")).await;
}

async fn project_change_leaves_dashboards<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let text = example("every-type.dashboard.json");
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin/dashboards/flow-check", &[BEARER, NEW], text.clone()).await.status, StatusCode::CREATED);
    let renamed = set(&json_of("standin.project.json"), "/parts/0/id", json!("front"));
    let (k, v) = at(1);
    let moved = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], renamed).await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text);
    let kept = ask(&app, "GET", "/v1/projects/standin/dashboards/flow-check", &[BEARER], "").await;
    assert_eq!((kept.status, kept.text == text), (StatusCode::OK, true), "the dashboard is kept as it was");
    let reference = "/panels/0/options/parts/0/part";
    let checked = ask(&app, "POST", "/v1/check/dashboard?project=standin", &[BEARER], kept.text.clone()).await;
    assert_eq!(checked.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", checked.text);
    assert!(checked.json()["problems"].as_array().unwrap().iter().any(|p| p["at"] == reference && p["why"].as_str().unwrap().contains("no part web")), "{}", checked.text);
    let (k, v) = at(1);
    let restored = ask(&app, "POST", "/v1/projects/standin/dashboards/flow-check/versions/1/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!(restored.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", restored.text);
    assert!(restored.json()["problems"].as_array().unwrap().iter().any(|p| p["at"] == reference), "{}", restored.text);
}

async fn check_takes_version<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let text = example("every-type.dashboard.json");
    let check = async |query: &str| ask(&app, "POST", &format!("/v1/check/dashboard?{query}"), &[BEARER], text.clone()).await;
    let first = check("project=standin&project_version=1").await;
    assert_eq!((first.status, first.json()["ok"].as_bool(), first.json()["project_version"].as_u64()), (StatusCode::OK, Some(true), Some(1)), "{}", first.text);
    // The project renames web to front: version 2.
    let renamed = set(&json_of("standin.project.json"), "/parts/0/id", json!("front"));
    let (k, v) = at(1);
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], renamed).await.status, StatusCode::OK);
    let reference = "/panels/0/options/parts/0/part";
    for query in ["project=standin&project_version=2", "project=standin", "project_version=2&project=standin"] {
        let now = check(query).await;
        assert_eq!(now.status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {}", now.text);
        assert!(now.json()["problems"].as_array().unwrap().iter().any(|p| p["at"] == reference && p["why"].as_str().unwrap().contains("no part web in project standin")), "{query}: {}", now.text);
    }
    // The version the page shows is the one it is checked against, whatever the project is now.
    let then = check("project=standin&project_version=1").await;
    assert_eq!((then.status, then.json()["project_version"].as_u64()), (StatusCode::OK, Some(1)), "{}", then.text);
    let none = check("project=standin&project_version=9").await;
    assert_eq!((none.status, none.json()["error"].as_str()), (StatusCode::NOT_FOUND, Some("the project standin has no version 9")), "{}", none.text);
    let nowhere = check("project=nope&project_version=1").await;
    assert_eq!((nowhere.status, nowhere.json()["error"].as_str()), (StatusCode::NOT_FOUND, Some("no project named nope")), "{}", nowhere.text);
    // A malformed version is refused in the words the other routes use for theirs.
    let malformed = check("project=standin&project_version=x").await;
    let elsewhere = ask(&app, "GET", "/v1/projects/standin?version=x", &[BEARER], "").await;
    assert_eq!((malformed.status, elsewhere.status), (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST), "{} and {}", malformed.text, elsewhere.text);
    assert_eq!(malformed.json()["error"].as_str().unwrap(), elsewhere.json()["error"].as_str().unwrap().replace("version", "project_version"), "{}", malformed.text);
    let alone = check("project_version=1").await;
    assert_eq!((alone.status, alone.json()["error"].as_str()), (StatusCode::BAD_REQUEST, Some("project_version is of a project: give project too")), "{}", alone.text);
}

#[tokio::test]
async fn the_check_takes_the_project_version() {
    check_takes_version(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_the_check_takes_the_project_version() {
    let Some(store) = common::sql_store().await else { return };
    check_takes_version(Arc::new(store), &tenant("t-dash")).await;
}

#[tokio::test]
async fn a_project_change_leaves_its_dashboards_as_they_are() {
    project_change_leaves_dashboards(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_a_project_change_leaves_its_dashboards_as_they_are() {
    let Some(store) = common::sql_store().await else { return };
    project_change_leaves_dashboards(Arc::new(store), &tenant("t-dash")).await;
}

/// The 428 of a change, and of a restore, that names no version.
const CHANGE_NAMES_ITS_VERSION: &str = "a change names the version it was made from: send If-Match: \"N\", N the version it was read at (its ETag), or If-None-Match: * to make it";

async fn remove_and_restore<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let uri = "/v1/projects/standin/dashboards/x";
    assert_eq!(ask(&app, "PUT", uri, &[BEARER, NEW], small("standin", "One")).await.status, StatusCode::CREATED);
    let (k, v) = at(1);
    assert_eq!(ask(&app, "PUT", uri, &[BEARER, (k, &v)], small("standin", "Two")).await.status, StatusCode::OK);
    let removed = ask(&app, "DELETE", uri, &[BEARER, (k, &v)], "").await;
    assert_eq!(removed.status, StatusCode::PRECONDITION_FAILED, "a removal names its version too: {}", removed.text);
    assert_eq!(ask(&app, "DELETE", uri, &[BEARER], "").await.status, StatusCode::PRECONDITION_REQUIRED);
    let (k, v) = at(2);
    let removed = ask(&app, "DELETE", uri, &[BEARER, (k, &v)], "").await;
    assert_eq!((removed.status, removed.json()), (StatusCode::OK, json!({ "version": 3, "removed": true })), "{}", removed.text);
    let gone = ask(&app, "GET", uri, &[BEARER], "").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert!(gone.json()["error"].as_str().unwrap().contains("the dashboard x was removed at version 3"), "{}", gone.text);
    let two = ask(&app, "GET", &format!("{uri}?version=2"), &[BEARER], "").await;
    assert_eq!((two.status, two.text), (StatusCode::OK, small("standin", "Two")));
    let listed = ask(&app, "GET", "/v1/projects/standin/dashboards", &[BEARER], "").await.json();
    assert!(listed["dashboards"].as_array().unwrap().iter().all(|d| d["slug"] != "x"), "a removed dashboard is not listed: {listed}");

    // A restore names the version it was made from: with none, it is refused as a change is,
    // removed or not, and nothing is written.
    for n in [2, 1] {
        let blind = ask(&app, "POST", &format!("{uri}/versions/{n}/restore"), &[BEARER], "").await;
        assert_eq!((blind.status, blind.json()), (StatusCode::PRECONDITION_REQUIRED, json!({ "error": CHANGE_NAMES_ITS_VERSION })), "{}", blind.text);
    }
    assert_eq!(ask(&app, "GET", uri, &[BEARER], "").await.status, StatusCode::NOT_FOUND, "a restore with no version wrote");
    // Made on the removal, version 3: it comes back, and what undoes it is removing version 4,
    // not restoring the removal, which has no text.
    let (k, v) = at(3);
    let restored = ask(&app, "POST", &format!("{uri}/versions/2/restore"), &[BEARER, (k, &v)], "").await;
    assert_eq!((restored.status, restored.json()), (StatusCode::OK, json!({ "version": 4, "undo": { "method": "DELETE", "path": uri, "if_match": 4 } })), "{}", restored.text);
    let live = ask(&app, "GET", uri, &[BEARER], "").await;
    assert_eq!((live.status, live.etag.as_deref(), live.text), (StatusCode::OK, Some("\"4\""), small("standin", "Two")));
    let (k, v) = at(4);
    let again = ask(&app, "POST", &format!("{uri}/versions/4/restore"), &[BEARER, (k, &v)], "").await;
    assert_eq!(again.json(), json!({ "version": 4, "unchanged": true }), "{}", again.text);
    let history = ask(&app, "GET", &format!("{uri}/versions?limit=3"), &[BEARER], "").await.json();
    let versions: Vec<(u64, bool, String)> = history["versions"].as_array().unwrap().iter().map(|v| (v["version"].as_u64().unwrap(), v["removed"].as_bool().unwrap(), v["note"].as_str().unwrap().to_string())).collect();
    assert_eq!(versions, [(4, false, "restored from version 2".to_string()), (3, true, String::new()), (2, false, String::new())], "{history}");
    assert_eq!(history["next"].as_u64(), Some(2));

    // A restore made from version 4 after another editor saved 5 is refused with 5.
    let (k, v) = at(4);
    assert_eq!(ask(&app, "PUT", uri, &[BEARER, (k, &v)], small("standin", "Five")).await.status, StatusCode::OK);
    let stale = ask(&app, "POST", &format!("{uri}/versions/1/restore"), &[BEARER, (k, &v)], "").await;
    assert_eq!((stale.status, stale.json()["current"].as_u64()), (StatusCode::PRECONDITION_FAILED, Some(5)), "{}", stale.text);
    let kept = ask(&app, "GET", uri, &[BEARER], "").await;
    assert_eq!((kept.etag.as_deref(), kept.text), (Some("\"5\""), small("standin", "Five")), "the other editor's version stays");
    let (k, v) = at(5);
    let restored = ask(&app, "POST", &format!("{uri}/versions/1/restore"), &[BEARER, (k, &v)], "").await;
    // Made on a live version: what undoes it is restoring that one.
    assert_eq!((restored.status, restored.json()), (StatusCode::OK, json!({ "version": 6, "undo": { "method": "POST", "path": format!("{uri}/versions/5/restore"), "if_match": 6 } })), "{}", restored.text);
    // Each undo does undo: version 5's text comes back, by its own restore.
    let (k, v) = at(6);
    let undone = ask(&app, "POST", &format!("{uri}/versions/5/restore"), &[BEARER, (k, &v)], "").await;
    assert_eq!(undone.status, StatusCode::OK, "{}", undone.text);
    assert_eq!(ask(&app, "GET", uri, &[BEARER], "").await.text, small("standin", "Five"));
}

#[tokio::test]
async fn removing_and_restoring() {
    remove_and_restore(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_removing_and_restoring() {
    let Some(store) = common::sql_store().await else { return };
    remove_and_restore(Arc::new(store), &tenant("t-dash")).await;
}

/// A schema set in a directory of its own: the test set's dashboard versions named, and the
/// published project schema beside them.
fn schemas_of(versions: &[&str]) -> &'static Schemas {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    fn copy(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            if path.is_dir() { copy(&path, &target) } else { std::fs::copy(&path, &target).map(|_| ()).unwrap() }
        }
    }
    for v in versions {
        copy(&root.join("tests/schemas/dashboard").join(v), &dir.path().join("dashboard").join(v));
    }
    copy(&root.join("../../schema/project/1"), &dir.path().join("project/1"));
    let schemas = Schemas::from_dir(dir.path()).unwrap_or_else(|e| panic!("the schemas load: {e}"));
    Box::leak(Box::new(schemas))
}

async fn archived_survives<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let before = router_with(Arc::clone(&store), tenant.into(), "t".into(), Setup { schemas: schemas_of(&["1"]), ..Setup::default() });
    let project = serde_json::to_string_pretty(&json!({ "schema": "infrensic.project/1", "name": "p", "title": "P", "parts": [], "landing": "overview" })).unwrap();
    assert_eq!(ask(&before, "PUT", "/v1/projects/p", &[BEARER, NEW], project).await.status, StatusCode::CREATED);
    let one = json!({
        "schema": "infrensic.dashboard/1", "title": "Archived", "project": "p", "time": { "default": "1h" },
        "panels": [{ "id": "one", "type": "stat", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 }, "options": { "figure": { "value": { "query": "q" } } }, "queries": [{ "id": "q", "kind": "app-series", "name": "http_requests_total", "fn": "rate" }] }]
    })
    .to_string();
    let saved = ask(&before, "PUT", "/v1/projects/p/dashboards/archived", &[BEARER, NEW], one.clone()).await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.text);

    let after = router_with(Arc::clone(&store), tenant.into(), "t".into(), Setup { schemas: schemas_of(&["1", "2"]), ..Setup::default() });
    let versions = ask(&after, "GET", "/v1/schema/versions", &[BEARER], "").await.json();
    assert_eq!(versions, json!(["infrensic.dashboard/1", "infrensic.dashboard/2", "infrensic.project/1"]));
    let back = ask(&after, "GET", "/v1/projects/p/dashboards/archived", &[BEARER], "").await;
    assert_eq!((back.status, back.text == one), (StatusCode::OK, true), "read back byte for byte");
    let checked = ask(&after, "POST", "/v1/check/dashboard?project=p", &[BEARER], back.text).await;
    assert_eq!((checked.status, checked.json()["schema"].as_str()), (StatusCode::OK, Some("infrensic.dashboard/1")), "{}", checked.text);
}

#[tokio::test]
async fn an_archived_dashboard_survives_an_upgrade() {
    archived_survives(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_an_archived_dashboard_survives_an_upgrade() {
    let Some(store) = common::sql_store().await else { return };
    archived_survives(Arc::new(store), &tenant("t-dash")).await;
}

async fn landing_not_removed<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_standin(&app).await;
    let (k, v) = at(1);
    let refused = ask(&app, "DELETE", "/v1/projects/standin/dashboards/overview", &[BEARER, (k, &v)], "").await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.text);
    assert!(refused.json()["error"].as_str().unwrap().contains("landing"), "{}", refused.text);
    assert_eq!(ask(&app, "GET", "/v1/projects/standin/dashboards/overview", &[BEARER], "").await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_landing_dashboard_cannot_be_removed() {
    landing_not_removed(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_the_landing_dashboard_cannot_be_removed() {
    let Some(store) = common::sql_store().await else { return };
    landing_not_removed(Arc::new(store), &tenant("t-dash")).await;
}

async fn project_not_there<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let refused = ask(&app, "PUT", "/v1/projects/nope/dashboards/x", &[BEARER, NEW], small("nope", "X")).await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.text);
    assert!(refused.json()["error"].as_str().unwrap().contains("no project named nope"), "{}", refused.text);
    for uri in ["/v1/projects/nope/dashboards", "/v1/projects/nope/dashboards/x", "/v1/projects/nope/dashboards/x/versions"] {
        assert_eq!(ask(&app, "GET", uri, &[BEARER], "").await.status, StatusCode::NOT_FOUND, "{uri}");
    }
    make_standin(&app).await;
    let missing = ask(&app, "GET", "/v1/projects/standin/dashboards/x", &[BEARER], "").await;
    assert!(missing.json()["error"].as_str().unwrap().contains("no dashboard x in the project standin"), "{}", missing.text);
    let bad = ask(&app, "PUT", "/v1/projects/standin/dashboards/Not%20A%20Slug", &[BEARER, NEW], small("standin", "X")).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
}

#[tokio::test]
async fn a_dashboard_of_a_project_not_there_is_refused() {
    project_not_there(Arc::new(MemoryStore::default()), "t-dash").await;
}

#[tokio::test]
async fn sql_a_dashboard_of_a_project_not_there_is_refused() {
    let Some(store) = common::sql_store().await else { return };
    project_not_there(Arc::new(store), &tenant("t-dash")).await;
}

// ---- A list and a state, each read at one moment. ----

const LIST: &str = "/v1/projects/standin/dashboards";
const STATE: &str = "/v1/projects/standin/state";

/// The stand-in, with its starter overview as its landing, and a dashboard y beside it.
async fn before_the_move(app: &Router) {
    make_standin(app).await;
    assert_eq!(ask(app, "PUT", "/v1/projects/standin/dashboards/y", &[BEARER, NEW], small("standin", "Y")).await.status, StatusCode::CREATED);
}

/// The landing moves to y, then overview is removed.
async fn the_landing_moves(app: &Router) {
    let mut doc = json_of("standin.project.json");
    doc["landing"] = json!("y");
    let (k, v) = at(1);
    let moved = ask(app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], serde_json::to_string_pretty(&doc).unwrap()).await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text);
    let removed = ask(app, "DELETE", "/v1/projects/standin/dashboards/overview", &[BEARER, (k, &v)], "").await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.text);
}

/// A route read while the landing moves: held once it has read the project's head, until both
/// writes are done.
async fn read_while_the_landing_moves(app: &Router, route: &str, held: impl AsyncFnOnce(), go: impl FnOnce()) -> Value {
    let reading = {
        let (app, route) = (app.clone(), route.to_string());
        tokio::spawn(async move { ask(&app, "GET", &route, &[BEARER], "").await })
    };
    held().await;
    the_landing_moves(app).await;
    go();
    let read = reading.await.unwrap();
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    read.json()
}

/// What the route says is one moment's: before both writes, or after both.
fn said_at_one_moment(route: &str, read: &Value) {
    if route == LIST {
        let slugs: Vec<&str> = read["dashboards"].as_array().unwrap().iter().map(|d| d["slug"].as_str().unwrap()).collect();
        let moment = (read["landing"].as_str().unwrap(), slugs.as_slice());
        assert!(matches!(moment, ("overview", ["overview", "y"]) | ("y", ["y"])), "the list names its landing among the dashboards it lists: {read}");
    } else {
        let before = json!({ "name": "standin", "version": 1, "landing": "overview", "ready": false, "lacks": ["a live token"], "tokens": 0, "dashboards": 2, "starter": { "slug": "overview", "version": 1, "made": "with the project" } });
        let after = json!({ "name": "standin", "version": 2, "landing": "y", "ready": false, "lacks": ["a live token"], "tokens": 0, "dashboards": 1, "starter": null });
        assert!(*read == before || *read == after, "the state is one moment's: {read}");
    }
}

#[tokio::test]
async fn a_list_and_a_state_are_each_read_at_one_moment() {
    for route in [LIST, STATE] {
        let store = Arc::new(MemoryStore::default());
        let app = app(&store, "t-moment");
        before_the_move(&app).await;
        let held = store.hold_head_reads();
        let read = read_while_the_landing_moves(
            &app,
            route,
            async || {
                while held.now() == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            },
            || held.open(),
        )
        .await;
        said_at_one_moment(route, &read);
    }
}

#[tokio::test]
async fn sql_a_list_and_a_state_are_each_read_at_one_moment() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    for route in [LIST, STATE] {
        let app = app(&store, &tenant("t-moment"));
        before_the_move(&app).await;
        let pause = infr_server::store_sql::Pause::new();
        store.pause_head_reads(Some(pause.clone()));
        let read = read_while_the_landing_moves(&app, route, async || pause.reached().await, || pause.go()).await;
        store.pause_head_reads(None);
        said_at_one_moment(route, &read);
    }
}

// ---- What a head keeps is text the database takes. ----

async fn nul_refused<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let mut doc = json_of("standin.project.json");
    doc["title"] = json!("Stand\u{0}in");
    let text = serde_json::to_string_pretty(&doc).unwrap();
    assert!(text.contains("\\u0000"), "valid JSON, escaped: {text}");
    let refused = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], text).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", refused.text);
    assert_eq!(refused.json()["problems"][0]["at"], "/title", "{}", refused.text);
    make_standin(&app).await;
    let dashboard = set(&serde_json::from_str(&small("standin", "One")).unwrap(), "/title", json!("\u{0}"));
    let refused = ask(&app, "PUT", "/v1/projects/standin/dashboards/x", &[BEARER, NEW], dashboard).await;
    assert_eq!((refused.status, refused.json()["problems"][0]["at"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("/title")), "{}", refused.text);
    let refused = ask(&app, "PUT", "/v1/projects/standin/dashboards/x?note=a%00b", &[BEARER, NEW], small("standin", "One")).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.text);
    assert_eq!(ask(&app, "GET", "/v1/projects/standin/dashboards/x", &[BEARER], "").await.status, StatusCode::NOT_FOUND, "nothing was kept");
}

#[tokio::test]
async fn a_nul_in_what_a_head_keeps_is_refused_where_it_is() {
    nul_refused(Arc::new(MemoryStore::default()), "t-nul").await;
}

#[tokio::test]
async fn sql_a_nul_in_what_a_head_keeps_is_refused_where_it_is() {
    let Some(store) = common::sql_store().await else { return };
    nul_refused(Arc::new(store), &tenant("t-nul")).await;
}

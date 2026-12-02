//! The map's kept places, through their routes, in both stores: made, changed, a
//! stale `If-Match` refused with the current version, the same text `unchanged`, every version
//! kept with its author; each bound refused in words at its JSON pointer; a project's places
//! apart from Everything's; a removed project's places not served; the scope a named token needs;
//! and the published schema the document is checked by.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use common::{BEARER, ask};
use infr_server::api::{Setup, router_with};
use infr_server::api_tokens::{Scope, Tokens, guard, make, needs};
use infr_server::store::{Change, DocKey, Registry, Store};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

const NEW: (&str, &str) = ("if-none-match", "*");
const EVERYTHING: &str = "/v1/map-places";

fn at(version: u64) -> (&'static str, String) {
    ("if-match", format!("\"{version}\""))
}

fn places_of(project: &str) -> String {
    format!("/v1/projects/{project}/map-places")
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    router_with(Arc::clone(store), tenant.into(), "t".into(), Setup::default())
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

/// The stand-in's project, named `name`.
fn project(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples/standin.project.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    doc["name"] = json!(name);
    serde_json::to_string_pretty(&doc).unwrap()
}

async fn made_project(app: &Router, name: &str) {
    let made = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, NEW], project(name)).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
}

/// A document of places, as the page writes it.
fn places(placed: &[(&str, i64, i64)], folded: &[&str]) -> String {
    let places: serde_json::Map<String, Value> = placed.iter().map(|(id, x, y)| (id.to_string(), json!({ "x": x, "y": y }))).collect();
    serde_json::to_string(&json!({ "schema": "infrensic.map-places/1", "places": places, "folded": folded })).unwrap()
}

fn with<'a>(more: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    [&[BEARER][..], more].concat()
}

// ---- Made, changed, stale, unchanged, and every version kept. ----

async fn made_changed_stale_unchanged<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made_project(&app, "orchard").await;
    for (path, whose, none) in [(places_of("orchard"), "the project orchard", "the map of the project orchard has no kept places yet"), (EVERYTHING.to_string(), "Everything", "Everything's map has no kept places yet")] {
        // None yet: said, and made with If-None-Match.
        let read = ask(&app, "GET", &path, &[BEARER], "").await;
        assert_eq!(read.status, StatusCode::NOT_FOUND, "{path}: {}", read.text);
        assert_eq!(read.json()["error"], format!("{none}: make them with PUT and If-None-Match: *"));
        let (k, v) = at(1);
        let changed_first = ask(&app, "PUT", &path, &with(&[(k, &v)]), places(&[("a", 1, 2)], &[])).await;
        assert_eq!((changed_first.status, changed_first.json()["error"].as_str().unwrap_or_default().starts_with(none)), (StatusCode::NOT_FOUND, true), "{path}: {}", changed_first.text);
        let unsaid = ask(&app, "PUT", &path, &[BEARER], places(&[("a", 1, 2)], &[])).await;
        assert_eq!(unsaid.status, StatusCode::PRECONDITION_REQUIRED, "{path}: {}", unsaid.text);

        let first = places(&[("cluster:lab|ns:orchard", 0, 0), ("backend", -420, 64)], &["cluster:lab|systemd"]);
        let made = ask(&app, "PUT", &format!("{path}?note=dragged"), &with(&[NEW]), first.clone()).await;
        assert_eq!((made.status, made.etag.as_deref(), made.json()), (StatusCode::CREATED, Some("\"1\""), json!({ "version": 1 })), "{path}: {}", made.text);
        let read = ask(&app, "GET", &path, &[BEARER], "").await;
        assert_eq!((read.status, read.etag.as_deref(), read.text.as_str()), (StatusCode::OK, Some("\"1\""), first.as_str()), "{path}: the text as it was sent");

        // Made again: it is there.
        let again = ask(&app, "PUT", &path, &with(&[NEW]), first.clone()).await;
        assert_eq!(again.status, StatusCode::PRECONDITION_FAILED, "{path}: {}", again.text);
        assert_eq!(again.json(), json!({ "error": format!("the map-places document of {whose} is there already, at version 1: change it with If-Match: \"1\""), "current": 1 }));

        // Changed from version 1.
        let second = places(&[("backend", 16, 64)], &[]);
        let (k, v) = at(1);
        let changed = ask(&app, "PUT", &format!("{path}?note=moved"), &with(&[(k, &v)]), second.clone()).await;
        assert_eq!((changed.status, changed.etag.as_deref(), changed.json()), (StatusCode::OK, Some("\"2\""), json!({ "version": 2 })), "{path}: {}", changed.text);

        // A stale If-Match: 412, with the current version.
        let stale = ask(&app, "PUT", &path, &with(&[(k, &v)]), places(&[("backend", 32, 64)], &[])).await;
        assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED, "{path}: {}", stale.text);
        assert_eq!(stale.json(), json!({ "error": format!("the map-places document of {whose} is at version 2, not 1: read it again, and make the change on version 2"), "current": 2 }));

        // The same text: unchanged, and nothing kept.
        let (k, v) = at(2);
        let same = ask(&app, "PUT", &path, &with(&[(k, &v)]), second.clone()).await;
        assert_eq!((same.status, same.etag.as_deref(), same.json()), (StatusCode::OK, Some("\"2\""), json!({ "version": 2, "unchanged": true })), "{path}: {}", same.text);

        // Every version kept, read back by its number.
        let old = ask(&app, "GET", &format!("{path}?version=1"), &[BEARER], "").await;
        assert_eq!((old.status, old.etag.as_deref(), old.text.as_str()), (StatusCode::OK, Some("\"1\""), first.as_str()));
        let current = ask(&app, "GET", &path, &[BEARER], "").await;
        assert_eq!((current.etag.as_deref(), current.text.as_str()), (Some("\"2\""), second.as_str()));
        let none = ask(&app, "GET", &format!("{path}?version=3"), &[BEARER], "").await;
        assert_eq!((none.status, none.json()["error"].clone()), (StatusCode::NOT_FOUND, json!(format!("the map-places document of {whose} has no version 3"))));
        let bad = ask(&app, "GET", &format!("{path}?version=two"), &[BEARER], "").await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
    }
    // Each version with its author and note.
    for project in ["orchard", ""] {
        let versions = store.doc_versions(tenant, &DocKey::map_places(project), None, 10).await.unwrap();
        let kept: Vec<(u64, &str, &str)> = versions.iter().map(|m| (m.version, m.author.as_str(), m.note.as_str())).collect();
        assert_eq!(kept, vec![(2, "owner", "moved"), (1, "owner", "dragged")], "{project:?}");
    }
    // Without the token: the API's 401.
    for (method, path) in [("GET", EVERYTHING.to_string()), ("PUT", places_of("orchard")), ("GET", "/v1/schema/map-places".to_string())] {
        let refused = ask(&app, method, &path, &[("authorization", "Bearer wrong")], "").await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

#[tokio::test]
async fn made_changed_a_stale_if_match_is_412_and_the_same_text_is_unchanged() {
    made_changed_stale_unchanged(Arc::new(MemoryStore::default()), "t-places").await;
}

#[tokio::test]
async fn sql_made_changed_a_stale_if_match_is_412_and_the_same_text_is_unchanged() {
    let Some(store) = common::sql_store().await else { return };
    made_changed_stale_unchanged(Arc::new(store), &tenant("t-places")).await;
}

// ---- Each bound, refused in words at its pointer, and nothing kept. ----

async fn each_bound<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made_project(&app, "orchard").await;
    let doc = |placed: Value, folded: Value| serde_json::to_string(&json!({ "schema": "infrensic.map-places/1", "places": placed, "folded": folded })).unwrap();
    let raw = |placed: &str| format!(r#"{{"schema":"infrensic.map-places/1","places":{{{placed}}},"folded":[]}}"#);
    let many = |n: usize| (0..n).map(|i| (format!("n{i}"), json!({ "x": 0, "y": 0 }))).collect::<serde_json::Map<String, Value>>();
    let (long, wide) = ("a".repeat(301), "é".repeat(151));
    let cases: Vec<(&str, String, &str, &str)> = vec![
        ("a coordinate with a point", raw(r#""backend":{"x":1.0,"y":0}"#), "/places/backend/x", "written with no decimal point and no exponent"),
        ("a coordinate with an exponent", raw(r#""backend":{"x":0,"y":1e3}"#), "/places/backend/y", "written with no decimal point and no exponent"),
        ("a coordinate past the bound", raw(r#""backend":{"x":100001,"y":0}"#), "/places/backend/x", "100001 is greater than the maximum of 100000"),
        ("a coordinate past the bound below", raw(r#""backend":{"x":0,"y":-100001}"#), "/places/backend/y", "-100001 is less than the minimum of -100000"),
        ("a coordinate that is no number", raw(r#""backend":{"x":"1","y":0}"#), "/places/backend/x", "is not of type \"integer\""),
        ("a place without y", raw(r#""backend":{"x":1}"#), "/places/backend/y", "\"y\" is required here"),
        ("a place with more", raw(r#""backend":{"x":1,"y":2,"z":3}"#), "/places/backend", "Additional properties are not allowed ('z' was unexpected)"),
        ("an ID of more than 300 characters", doc(json!({ long.clone(): { "x": 0, "y": 0 } }), json!([])), "long", "an ID is at most 300 bytes, and this one is 301"),
        ("an ID of more than 300 bytes", doc(json!({ wide.clone(): { "x": 0, "y": 0 } }), json!([])), "", "an ID is at most 300 bytes, and this one is 302"),
        ("an empty ID", doc(json!({ "": { "x": 0, "y": 0 } }), json!([])), "/places/", "an ID is 1 to 300 bytes, and this one is empty"),
        ("a folded ID of more than 300 characters", doc(json!({}), json!([long.clone()])), "/folded/0", "is longer than 300 characters"),
        ("an empty folded ID", doc(json!({}), json!([""])), "/folded/0", "is shorter than 1 character"),
        ("2,001 places", doc(Value::Object(many(2001)), json!([])), "/places", "has more than 2000 properties"),
        ("a folded ID of more than 300 bytes", doc(json!({}), json!([wide.clone()])), "/folded/0", "an ID is at most 300 bytes, and this one is 302"),
        ("a group folded twice", doc(json!({}), json!(["a", "a"])), "/folded", "has non-unique elements"),
        ("2,001 folded groups", doc(json!({}), json!((0..2001).map(|i| format!("g{i}")).collect::<Vec<_>>())), "/folded", "has more than 2000 items"),
        ("another schema", r#"{"schema":"infrensic.map-places/2","places":{},"folded":[]}"#.to_string(), "/schema", "\"infrensic.map-places/1\" was expected"),
        ("no folded", r#"{"schema":"infrensic.map-places/1","places":{}}"#.to_string(), "/folded", "\"folded\" is required here"),
        ("a key given twice", r#"{"schema":"infrensic.map-places/1","places":{"a":{"x":1,"y":2,"x":3}},"folded":[]}"#.to_string(), "/places/a", "the key \"x\" is given twice here"),
        ("not JSON", "{\"schema\":".to_string(), "/", "not JSON"),
        ("more than 256 KiB", format!("{}{}", raw(r#""backend":{"x":1,"y":1}"#), " ".repeat(256 * 1024)), "/", "the document is larger than 256 KiB"),
    ];
    for (what, body, pointer, words) in cases {
        let pointer = match pointer {
            "" => format!("/places/{wide}"),
            "long" => format!("/places/{long}"),
            p => p.to_string(),
        };
        for path in [places_of("orchard"), EVERYTHING.to_string()] {
            let refused = ask(&app, "PUT", &path, &with(&[NEW]), body.clone()).await;
            assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{what} on {path}: {}", refused.text);
            let said = refused.json();
            assert!(said["error"].as_str().unwrap().starts_with("the map-places document is not taken: "), "{what}: {said}");
            let problems = said["problems"].as_array().unwrap();
            assert!(problems.iter().any(|p| p["at"] == pointer.as_str() && p["why"].as_str().unwrap().contains(words)), "{what}: wanted {words:?} at {pointer}, and was said {}", refused.text.chars().take(600).collect::<String>());
            assert!(problems.len() <= 50, "{what}");
        }
    }
    // The bounds themselves are taken: 2,000 places, 300-byte IDs, the corners.
    let mut edge = many(1998);
    edge.insert("a".repeat(300), json!({ "x": -100000, "y": 100000 }));
    edge.insert("é".repeat(150), json!({ "x": 100000, "y": -100000 }));
    let taken = ask(&app, "PUT", EVERYTHING, &with(&[NEW]), doc(Value::Object(edge), json!(["a".repeat(300)]))).await;
    assert_eq!(taken.status, StatusCode::CREATED, "{}", taken.text.chars().take(600).collect::<String>());
    // Nothing refused was kept.
    let read = ask(&app, "GET", &places_of("orchard"), &[BEARER], "").await;
    assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.text);
}

#[tokio::test]
async fn each_bound_is_refused_in_words_at_its_pointer() {
    each_bound(Arc::new(MemoryStore::default()), "t-bounds").await;
}

#[tokio::test]
async fn sql_each_bound_is_refused_in_words_at_its_pointer() {
    let Some(store) = common::sql_store().await else { return };
    each_bound(Arc::new(store), &tenant("t-bounds")).await;
}

// ---- A project's places, apart from Everything's and from another project's. ----

async fn apart<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made_project(&app, "orchard").await;
    made_project(&app, "lab-stack").await;
    let docs = [(places_of("orchard"), places(&[("backend", 1, 1)], &[])), (places_of("lab-stack"), places(&[("otel-collector", 2, 2)], &["lab"])), (EVERYTHING.to_string(), places(&[("backend", 3, 3)], &[]))];
    for (path, body) in &docs {
        let made = ask(&app, "PUT", path, &with(&[NEW]), body.clone()).await;
        assert_eq!(made.status, StatusCode::CREATED, "{path}: {}", made.text);
    }
    for (path, original) in &docs {
        for key in ["project=orchard", "project_version=1", "unclaimed=yes", "part=api", "cluster=c", "producers=none", "workload=host:one,Unit,-,api"] {
            let uri = format!("{path}?{key}");
            let read = ask(&app, "GET", &uri, &[BEARER], "").await;
            let changed = ask(&app, "PUT", &uri, &with(&[("if-match", "\"1\"")]), places(&[("wrong", 8, 8)], &[])).await;
            assert_eq!((read.status, changed.status), (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST), "{uri}");
            assert!(read.json()["error"].as_str().unwrap().contains(key.split_once('=').unwrap().0));
            assert_eq!(read.json(), changed.json());
            let kept = ask(&app, "GET", path, &[BEARER], "").await;
            assert_eq!((kept.text.as_str(), kept.etag.as_deref()), (original.as_str(), Some("\"1\"")));
        }
    }
    // A change to one is not to the others.
    let (k, v) = at(1);
    let moved = ask(&app, "PUT", &places_of("orchard"), &with(&[(k, &v)]), places(&[("backend", 9, 9)], &[])).await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text);
    for (path, body) in &docs[1..] {
        let read = ask(&app, "GET", path, &[BEARER], "").await;
        assert_eq!((read.etag.as_deref(), read.text.as_str()), (Some("\"1\""), body.as_str()), "{path}");
    }
    assert_eq!(ask(&app, "GET", &places_of("orchard"), &[BEARER], "").await.text, places(&[("backend", 9, 9)], &[]));
    // A project's places are not a dashboard: no dashboard list names them.
    let listed = ask(&app, "GET", "/v1/projects/orchard/dashboards", &[BEARER], "").await.json();
    assert!(listed["dashboards"].as_array().unwrap().iter().all(|d| d["slug"] != ""), "{listed}");
    let state = ask(&app, "GET", "/v1/projects/orchard/state", &[BEARER], "").await.json();
    assert_eq!(state["dashboards"], 1, "{state}");
}

#[tokio::test]
async fn a_project_s_places_are_apart_from_everything_s() {
    apart(Arc::new(MemoryStore::default()), "t-apart").await;
}

#[tokio::test]
async fn sql_a_project_s_places_are_apart_from_everything_s() {
    let Some(store) = common::sql_store().await else { return };
    apart(Arc::new(store), &tenant("t-apart")).await;
}

// ---- No project, or a removed one: its places are not served. ----

async fn removed<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    for method in ["GET", "PUT"] {
        let none = ask(&app, method, &places_of("nowhere"), &with(&[NEW]), places(&[], &[])).await;
        assert_eq!((none.status, none.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("no project named nowhere")), "{method}");
    }
    made_project(&app, "orchard").await;
    let made = ask(&app, "PUT", &places_of("orchard"), &with(&[NEW]), places(&[("backend", 1, 1)], &[])).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
    let change = Change { author: "owner".into(), note: "gone".into(), at_ns: 1 };
    let gone = store.doc_remove(tenant, &DocKey::project("orchard"), 1, &change).await.unwrap();
    assert!(matches!(gone, infr_server::store::Put::Stored(_)), "{gone:?}");
    let words = json!("the project orchard was removed at version 2: its map's places are not served");
    let read = ask(&app, "GET", &places_of("orchard"), &[BEARER], "").await;
    assert_eq!((read.status, read.json()["error"].clone()), (StatusCode::NOT_FOUND, words.clone()), "{}", read.text);
    let old = ask(&app, "GET", &format!("{}?version=1", places_of("orchard")), &[BEARER], "").await;
    assert_eq!((old.status, old.json()["error"].clone()), (StatusCode::NOT_FOUND, words.clone()), "{}", old.text);
    let (k, v) = at(1);
    let write = ask(&app, "PUT", &places_of("orchard"), &with(&[(k, &v)]), places(&[("backend", 2, 2)], &[])).await;
    assert_eq!((write.status, write.json()["error"].clone()), (StatusCode::NOT_FOUND, words), "{}", write.text);
    // Nothing was kept by the refused write.
    assert_eq!(store.doc_versions(tenant, &DocKey::map_places("orchard"), None, 10).await.unwrap().len(), 1);
    // An empty name is no project, and never Everything's.
    let empty = ask(&app, "PUT", "/v1/projects//map-places", &with(&[NEW]), places(&[], &[])).await;
    assert_ne!(empty.status, StatusCode::CREATED, "{}", empty.text);
    assert_eq!(ask(&app, "GET", EVERYTHING, &[BEARER], "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_removed_project_s_places_are_not_served() {
    removed(Arc::new(MemoryStore::default()), "t-removed").await;
}

#[tokio::test]
async fn sql_a_removed_project_s_places_are_not_served() {
    let Some(store) = common::sql_store().await else { return };
    removed(Arc::new(store), &tenant("t-removed")).await;
}

// ---- Two first writes at once: one is made, the other told it is there. ----

async fn first_writes_at_once<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made_project(&app, "orchard").await;
    for path in [EVERYTHING.to_string(), places_of("orchard")] {
        let writes = (0..4).map(|i| {
            let (app, path) = (app.clone(), path.clone());
            tokio::spawn(async move { ask(&app, "PUT", &path, &with(&[NEW]), places(&[("backend", i, i)], &[])).await.status })
        });
        let mut statuses = Vec::new();
        for w in writes {
            statuses.push(w.await.unwrap());
        }
        statuses.sort();
        assert_eq!(statuses, vec![StatusCode::CREATED, StatusCode::PRECONDITION_FAILED, StatusCode::PRECONDITION_FAILED, StatusCode::PRECONDITION_FAILED], "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_first_writes_at_once_make_one_version() {
    first_writes_at_once(Arc::new(MemoryStore::default()), "t-once").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sql_two_first_writes_at_once_make_one_version() {
    let Some(store) = common::sql_store().await else { return };
    first_writes_at_once(Arc::new(store), &tenant("t-once")).await;
}

// ---- The scope a named token needs: read to read, admin to write. ----

#[test]
fn reading_places_needs_read_and_writing_them_needs_admin() {
    let cases: &[(Method, &str, Scope)] = &[
        (Method::GET, "/v1/map-places", Scope::Read),
        (Method::GET, "/v1/projects/orchard/map-places", Scope::Read),
        (Method::GET, "/v1/schema/map-places", Scope::Read),
        // Configuration, not a dashboard: dashboards writes dashboards and nothing else.
        (Method::PUT, "/v1/map-places", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard/map-places", Scope::Admin),
        // Nothing beside them.
        (Method::POST, "/v1/map-places", Scope::Admin),
        (Method::DELETE, "/v1/map-places", Scope::Admin),
        (Method::DELETE, "/v1/projects/orchard/map-places", Scope::Admin),
        (Method::PUT, "/v1/map-places/more", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard/map-places/more", Scope::Admin),
        (Method::PUT, "/v1/projects//map-places", Scope::Admin),
        (Method::PUT, "//v1/map-places", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard%2Fmap-places", Scope::Admin),
    ];
    for (method, path, want) in cases {
        assert_eq!(needs(method, path), *want, "{method} {path}");
    }
}

fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn secret(data: &Path, name: &str, scope: Scope) -> String {
    let to = data.join(format!("{name}.token"));
    make(data, name, scope, &to).unwrap();
    format!("Bearer {}", std::fs::read_to_string(&to).unwrap().trim())
}

async fn each_scope<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let dir = data();
    let (read, dashboards, admin) = (secret(dir.path(), "reader", Scope::Read), secret(dir.path(), "door-ai", Scope::Dashboards), secret(dir.path(), "keeper", Scope::Admin));
    let app = guard(app(&store, tenant), Tokens::load(dir.path()).unwrap().with_owner("t").unwrap());
    made_project(&app, "orchard").await;
    for path in [places_of("orchard"), EVERYTHING.to_string()] {
        // Writing with read or dashboards: refused, saying the scope it needs, and nothing written.
        for (who, name, scope) in [(&read, "reader", "read"), (&dashboards, "door-ai", "dashboards")] {
            let may = if scope == "read" { "may read" } else { "may read and write dashboards" };
            let refused = ask(&app, "PUT", &path, &[("authorization", who), NEW], places(&[("backend", 1, 1)], &[])).await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{path}: {}", refused.text);
            assert_eq!(refused.json(), json!({ "error": format!("this token, {name}, {may}; writing the map's places needs the scope admin"), "scope": scope, "needs": "admin" }));
            let none = ask(&app, "GET", &path, &[BEARER], "").await;
            assert_eq!(none.status, StatusCode::NOT_FOUND, "{path}: {scope} made them: {}", none.text);
        }
        // With admin: written, by its token; then a change by dashboards is refused, and the version stays.
        let made = ask(&app, "PUT", &format!("{path}?note=arranged"), &[("authorization", &admin), NEW], places(&[("backend", 1, 1)], &[])).await;
        assert_eq!(made.status, StatusCode::CREATED, "{path}: {}", made.text);
        let (k, v) = at(1);
        let refused = ask(&app, "PUT", &path, &[("authorization", &dashboards), (k, &v)], places(&[("backend", 3, 3)], &[])).await;
        assert_eq!((refused.status, refused.json()["needs"].clone()), (StatusCode::FORBIDDEN, json!("admin")), "{path}: {}", refused.text);
        let kept = ask(&app, "GET", &path, &[BEARER], "").await;
        assert_eq!(kept.etag.as_deref(), Some("\"1\""), "{path}: {}", kept.text);
        let changed = ask(&app, "PUT", &path, &[BEARER, (k, &v)], places(&[("backend", 2, 2)], &[])).await;
        assert_eq!(changed.status, StatusCode::OK, "{path}: {}", changed.text);
        // Reading: every token.
        for who in [&read, &dashboards, &admin, &"Bearer t".to_string()] {
            let got = ask(&app, "GET", &path, &[("authorization", who)], "").await;
            assert_eq!((got.status, got.etag.as_deref()), (StatusCode::OK, Some("\"2\"")), "{path}: {}", got.text);
        }
        let schema = ask(&app, "GET", "/v1/schema/map-places", &[("authorization", &read)], "").await;
        assert_eq!(schema.status, StatusCode::OK, "{}", schema.text);
    }
    for project in ["orchard", ""] {
        let versions = store.doc_versions(tenant, &DocKey::map_places(project), None, 10).await.unwrap();
        let kept: Vec<(&str, &str)> = versions.iter().map(|m| (m.author.as_str(), m.note.as_str())).collect();
        assert_eq!(kept, vec![("owner", ""), ("token:keeper", "arranged")], "{project:?}");
    }
}

#[tokio::test]
async fn each_scope_on_the_places_and_the_author_is_the_token() {
    each_scope(Arc::new(MemoryStore::default()), "t-place-scopes").await;
}

#[tokio::test]
async fn sql_each_scope_on_the_places_and_the_author_is_the_token() {
    let Some(store) = common::sql_store().await else { return };
    each_scope(Arc::new(store), &tenant("t-place-scopes")).await;
}

// ---- The published schema, served, and what is read back is of it. ----

#[tokio::test]
async fn the_schema_is_served_as_published_and_the_places_read_back_follow_it() {
    let store = Arc::new(MemoryStore::default());
    let app = app(&store, "t-schema");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/map-places/1/map-places.schema.json")).unwrap()).unwrap();
    for uri in ["/v1/schema/map-places", "/v1/schema/map-places?version=infrensic.map-places/1"] {
        let served = ask(&app, "GET", uri, &[BEARER], "").await;
        assert_eq!((served.status, served.json()), (StatusCode::OK, file.clone()), "{uri}");
    }
    let other = ask(&app, "GET", "/v1/schema/map-places?version=infrensic.map-places/2", &[BEARER], "").await;
    assert_eq!((other.status, other.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("no version infrensic.map-places/2: this server reads infrensic.map-places/1")));
    let validator = jsonschema::draft202012::new(&file).unwrap();
    for example in file["examples"].as_array().unwrap() {
        let made = ask(&app, "PUT", EVERYTHING, &with(&[NEW]), example.to_string()).await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
        let read = ask(&app, "GET", EVERYTHING, &[BEARER], "").await.json();
        assert!(validator.is_valid(&read), "{read}");
    }
}

//! Projects through their routes: made with their first `PUT`, changed only from the version
//! they were read at, read back byte for byte at any version, and restored.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::{BEARER, ask};
use infr_server::api::{Setup, router_with};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

fn example(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn app() -> axum::Router {
    router_with(Arc::new(MemoryStore::default()), "t-projects".into(), "t".into(), Setup::default())
}

const NEW: (&str, &str) = ("if-none-match", "*");

fn at(version: &str) -> (&'static str, String) {
    ("if-match", format!("\"{version}\""))
}

/// The stand-in's project with one more value set.
fn standin_with(pointer: &str, value: Value) -> String {
    let mut doc: Value = serde_json::from_str(&example("standin.project.json")).unwrap();
    *doc.pointer_mut(pointer).unwrap_or_else(|| panic!("no {pointer}")) = value;
    serde_json::to_string_pretty(&doc).unwrap()
}

#[tokio::test]
async fn a_project_lives_from_its_first_put() {
    let app = app();
    for (name, file) in [("standin", "standin.project.json"), ("orchard", "orchard.project.json")] {
        let text = example(file);
        let made = ask(&app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, NEW], text.clone()).await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
        // With nothing sent, the generator writes nothing at creation, and says why.
        assert_eq!(made.json(), json!({ "version": 1, "starter": "overview", "generated": { "none": "nothing the project sent in the window read makes a panel: the landing is kept as it is" } }));
        assert_eq!(made.etag.as_deref(), Some("\"1\""));
        let read = ask(&app, "GET", &format!("/v1/projects/{name}"), &[BEARER], "").await;
        assert_eq!((read.status, read.etag.as_deref()), (StatusCode::OK, Some("\"1\"")));
        assert_eq!(read.text, text, "the text back, byte for byte");
    }
    let listed = ask(&app, "GET", "/v1/projects", &[BEARER], "").await.json();
    let names: Vec<&str> = listed["projects"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["orchard", "standin"], "{listed}");
    assert_eq!((listed["projects"][1]["title"].as_str(), listed["projects"][1]["version"].as_u64(), listed["projects"][1]["parts"].as_u64(), listed["projects"][1]["landing"].as_str()), (Some("Stand-in"), Some(1), Some(5), Some("overview")));
    let first = ask(&app, "GET", "/v1/projects?limit=1", &[BEARER], "").await.json();
    assert_eq!((first["projects"].as_array().unwrap().len(), first["next"].as_str()), (1, Some("orchard")), "{first}");
    let rest = ask(&app, "GET", "/v1/projects?limit=1&after=orchard", &[BEARER], "").await.json();
    assert_eq!((rest["projects"][0]["name"].as_str(), &rest["next"]), (Some("standin"), &Value::Null), "{rest}");
}

#[tokio::test]
async fn a_project_is_changed_and_restored() {
    let app = app();
    let first = example("standin.project.json");
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], first.clone()).await.status, StatusCode::CREATED);
    let second = standin_with("/title", json!("Stand-in, renamed"));
    let (k, v) = at("1");
    let changed = ask(&app, "PUT", "/v1/projects/standin?note=renamed", &[BEARER, (k, &v)], second.clone()).await;
    assert_eq!((changed.status, changed.json()), (StatusCode::OK, json!({ "version": 2 })), "{}", changed.text);
    assert_eq!(changed.etag.as_deref(), Some("\"2\""));
    let old = ask(&app, "GET", "/v1/projects/standin?version=1", &[BEARER], "").await;
    assert_eq!((old.status, old.etag.as_deref(), old.text.as_str()), (StatusCode::OK, Some("\"1\""), first.as_str()));

    let (k, v) = at("2");
    let restored = ask(&app, "POST", "/v1/projects/standin/versions/1/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!((restored.status, restored.json()), (StatusCode::OK, json!({ "version": 3 })), "{}", restored.text);
    assert_eq!(ask(&app, "GET", "/v1/projects/standin", &[BEARER], "").await.text, first);
    let (k, v) = at("3");
    let again = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], first.clone()).await;
    assert_eq!((again.status, again.json()), (StatusCode::OK, json!({ "version": 3, "unchanged": true })), "{}", again.text);
    let (k, v) = at("3");
    let restored = ask(&app, "POST", "/v1/projects/standin/versions/3/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!(restored.json(), json!({ "version": 3, "unchanged": true }), "restoring the current text is unchanged");

    let page = ask(&app, "GET", "/v1/projects/standin/versions?limit=2", &[BEARER], "").await.json();
    let versions = page["versions"].as_array().unwrap();
    assert_eq!(versions.iter().map(|v| v["version"].as_u64().unwrap()).collect::<Vec<_>>(), [3, 2], "{page}");
    assert_eq!((versions[0]["note"].as_str(), versions[0]["author"].as_str(), versions[1]["note"].as_str()), (Some("restored from version 1"), Some("owner"), Some("renamed")));
    assert_eq!(versions[0]["bytes"].as_u64(), Some(first.len() as u64));
    assert_eq!(page["next"].as_u64(), Some(2), "{page}");
    let rest = ask(&app, "GET", "/v1/projects/standin/versions?limit=2&before=2", &[BEARER], "").await.json();
    assert_eq!(rest["versions"].as_array().unwrap().iter().map(|v| v["version"].as_u64().unwrap()).collect::<Vec<_>>(), [1], "{rest}");
    assert_eq!(rest["next"], Value::Null);
}

#[tokio::test]
async fn a_restore_from_an_old_version_is_refused_with_the_current_one() {
    let app = app();
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await.status, StatusCode::CREATED);
    let (k, v) = at("1");
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], standin_with("/title", json!("Two"))).await.status, StatusCode::OK);
    // An editor read version 2; another saves version 3; the first restores version 1 from 2.
    let (k, v) = at("2");
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], standin_with("/title", json!("Three"))).await.status, StatusCode::OK);
    let stale = ask(&app, "POST", "/v1/projects/standin/versions/1/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!((stale.status, stale.json()["current"].as_u64()), (StatusCode::PRECONDITION_FAILED, Some(3)), "{}", stale.text);
    assert!(stale.json()["error"].as_str().unwrap().contains("at version 3, not 2"), "{}", stale.text);
    let kept = ask(&app, "GET", "/v1/projects/standin", &[BEARER], "").await;
    assert_eq!((kept.etag.as_deref(), kept.text), (Some("\"3\""), standin_with("/title", json!("Three"))), "the other editor's version stays");
    let (k, v) = at("3");
    let restored = ask(&app, "POST", "/v1/projects/standin/versions/1/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!((restored.status, restored.json()), (StatusCode::OK, json!({ "version": 4 })), "{}", restored.text);
    let refused = ask(&app, "POST", "/v1/projects/standin/versions/1/restore", &[BEARER, NEW], "").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "a restore makes no new document: {}", refused.text);
}

#[tokio::test]
async fn a_change_from_an_old_version_is_refused_with_the_current_one() {
    let app = app();
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await.status, StatusCode::CREATED);
    let (k, v) = at("1");
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], standin_with("/title", json!("Two"))).await.status, StatusCode::OK);
    let stale = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, (k, &v)], standin_with("/title", json!("Three"))).await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED, "{}", stale.text);
    assert!(stale.json()["error"].as_str().unwrap().contains("at version 2, not 1"), "{}", stale.text);
    assert_eq!(stale.json()["current"], json!(2));
    let made_again = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await;
    assert_eq!((made_again.status, made_again.json()["current"].as_u64()), (StatusCode::PRECONDITION_FAILED, Some(2)), "{}", made_again.text);
    let neither = ask(&app, "PUT", "/v1/projects/standin", &[BEARER], standin_with("/title", json!("Four"))).await;
    assert_eq!(neither.status, StatusCode::PRECONDITION_REQUIRED, "{}", neither.text);
    assert!(neither.json()["error"].as_str().unwrap().contains("If-Match"), "{}", neither.text);
    let nowhere = ask(&app, "PUT", "/v1/projects/nope", &[BEARER, (k, &v)], standin_with("/name", json!("nope"))).await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND, "{}", nowhere.text);
}

#[tokio::test]
async fn a_project_that_does_not_follow_its_schema_is_not_kept() {
    let app = app();
    let refused = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], standin_with("/parts/1/id", json!("web"))).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", refused.text);
    let problems = refused.json()["problems"].clone();
    assert!(problems.as_array().unwrap().iter().any(|p| p["at"] == "/parts/1/id"), "{problems}");
    assert_eq!(ask(&app, "GET", "/v1/projects/standin", &[BEARER], "").await.status, StatusCode::NOT_FOUND, "nothing was kept");
    let not_json = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], "{").await;
    assert_eq!(not_json.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn the_name_in_the_address_is_the_documents() {
    let app = app();
    let refused = ask(&app, "PUT", "/v1/projects/other", &[BEARER, NEW], example("standin.project.json")).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", refused.text);
    let problems = refused.json()["problems"].clone();
    assert!(problems.as_array().unwrap().iter().any(|p| p["at"] == "/name" && p["why"].as_str().unwrap().contains("other")), "{problems}");
}

#[tokio::test]
async fn heads_are_missing_or_live() {
    let app = app();
    let missing = ask(&app, "GET", "/v1/projects/nope", &[BEARER], "").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert!(missing.json()["error"].as_str().unwrap().contains("no project named nope"), "{}", missing.text);
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await.status, StatusCode::CREATED);
    let unknown = ask(&app, "GET", "/v1/projects/standin?version=9", &[BEARER], "").await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert!(unknown.json()["error"].as_str().unwrap().contains("the project standin has no version 9"), "{}", unknown.text);
    assert_eq!(ask(&app, "POST", "/v1/projects/standin/versions/9/restore", &[BEARER], "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(ask(&app, "GET", "/v1/projects/nope/versions", &[BEARER], "").await.status, StatusCode::NOT_FOUND);
    let bad = ask(&app, "GET", "/v1/projects/standin?version=x", &[BEARER], "").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
}

#[tokio::test]
async fn without_the_token_nothing_is_read_or_changed() {
    let app = app();
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await.status, StatusCode::CREATED);
    let (k, v) = at("1");
    for (method, uri) in [("GET", "/v1/projects"), ("GET", "/v1/projects/standin"), ("PUT", "/v1/projects/standin"), ("GET", "/v1/projects/standin/versions"), ("POST", "/v1/projects/standin/versions/1/restore")] {
        let refused = ask(&app, method, uri, &[(k, &v)], standin_with("/title", json!("Changed"))).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
    assert_eq!(ask(&app, "GET", "/v1/projects/standin", &[BEARER], "").await.etag.as_deref(), Some("\"1\""), "nothing changed");
}

#[tokio::test]
async fn a_refusal_is_at_most_32_kib_whole() {
    let app = app();
    // Problems at keys of about a kilobyte: at each length the list fills its budget differently.
    for length in 940..1000 {
        let mut doc: Value = serde_json::from_str(&example("standin.project.json")).unwrap();
        let source: serde_json::Map<String, Value> = (0..60).map(|i| (format!("{i:03}~/{}", "k".repeat(length)), json!(5))).collect();
        doc["parts"][0]["source"] = Value::Object(source);
        let refused = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], doc.to_string()).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{length}");
        assert!(refused.text.len() <= 32 * 1024, "keys of {length}: a refusal of {} bytes", refused.text.len());
        assert!(refused.json()["problems"].as_array().unwrap().last().unwrap()["why"].as_str().unwrap().contains("and more problems"), "{length}");
    }
    // A name in the address, and a token body's unknown key, are quoted short however long.
    let long = "n".repeat(40_000);
    let refused = ask(&app, "PUT", &format!("/v1/projects/{long}"), &[BEARER, NEW], example("standin.project.json")).await;
    assert_eq!((refused.status, refused.json()["problems"][0]["at"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("/name")), "{}", &refused.text[..200.min(refused.text.len())]);
    assert!(refused.text.len() <= 1024, "a refusal of {} bytes", refused.text.len());
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], example("standin.project.json")).await.status, StatusCode::CREATED);
    let body = format!("{{ \"name\": \"web\", \"{}\": 1 }}", "z".repeat(40_000));
    let refused = ask(&app, "POST", "/v1/projects/standin/tokens", &[BEARER], body).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", &refused.text[..200.min(refused.text.len())]);
    assert!(refused.text.len() <= 1024 && refused.text.contains("unknown field"), "a refusal of {} bytes: {}", refused.text.len(), &refused.text[..200.min(refused.text.len())]);
}

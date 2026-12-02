//! Named API tokens and their scopes, in both stores: each scope on a route of
//! each class, a writing route nobody classified held to `admin`, a revoke taken on the next
//! request, a file others can read refused at start, the author of each change, and no secret
//! or fingerprint in any answer, error or log line.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use axum::routing::{post, put};
use common::{BEARER, ask};
use infr_server::api::{Setup, router_with};
use infr_server::api_tokens::{Scope, Tokens, guard, make, needs, revoke};
use infr_server::store::{Registry, Store};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

/// The 401's words, as the API has said them since it had a token.
const NO_TOKEN: &str = "the API answers only with its token, in a header `Authorization: Bearer TOKEN`";
const NEW: (&str, &str) = ("if-none-match", "*");

fn example(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A dashboard of one stat, with no parts.
fn small(project: &str, title: &str) -> String {
    let doc = json!({
        "schema": "infrensic.dashboard/1", "title": title, "project": project, "time": { "default": "1h" },
        "panels": [{ "id": "one", "type": "stat", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 }, "options": { "figure": { "value": { "query": "q" } } }, "queries": [{ "id": "q", "kind": "app-series", "name": "http_requests_total", "fn": "rate" }] }]
    });
    serde_json::to_string_pretty(&doc).unwrap()
}

/// The stand-in's project, named `name`, with its title.
fn project(name: &str, title: &str) -> String {
    let mut doc: Value = serde_json::from_str(&example("standin.project.json")).unwrap();
    doc["name"] = json!(name);
    doc["title"] = json!(title);
    serde_json::to_string_pretty(&doc).unwrap()
}

fn at(version: u64) -> (&'static str, String) {
    ("if-match", format!("\"{version}\""))
}

fn bearer(secret: &str) -> String {
    format!("Bearer {secret}")
}

/// A data directory, of mode 700 as the server's is.
fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A token made as `infr-server api-token` makes it, and its secret, read from the file it was written to.
fn made(data: &Path, name: &str, scope: Scope) -> String {
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let to = data.join(format!("{name}-{}.token", MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    make(data, name, scope, &to).unwrap_or_else(|e| panic!("make {name}: {e}"));
    std::fs::read_to_string(&to).unwrap().trim().to_string()
}

fn fingerprint(secret: &str) -> String {
    infr_server::pki::fingerprint(secret.as_bytes())
}

/// The API as `infr-server serve` wraps it: the guard over every route, with the owner's token `t`.
fn served<S: Store + Registry>(store: &Arc<S>, tenant: &str, data: &Path) -> Router {
    guard(router_with(Arc::clone(store), tenant.into(), "t".into(), Setup::default()), Tokens::load(data).unwrap().with_owner("t").unwrap())
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

// ---- The scope each request needs, by method and path. ----

#[test]
fn each_method_and_path_needs_its_scope() {
    let cases: &[(Method, &str, Scope)] = &[
        (Method::GET, "/v1/projects", Scope::Read),
        (Method::GET, "/v1/projects/orchard/tokens", Scope::Read),
        // A workload's page is a read: it writes nothing, and Keep in P is the dashboards' own PUT.
        (Method::GET, "/v1/service", Scope::Read),
        (Method::HEAD, "/v1/projects/orchard/dashboards/overview", Scope::Read),
        (Method::POST, "/v1/check/dashboard", Scope::Read),
        (Method::POST, "/v1/check/project", Scope::Read),
        (Method::PUT, "/v1/projects/orchard/dashboards/ai-copy", Scope::Dashboards),
        (Method::DELETE, "/v1/projects/orchard/dashboards/ai-copy", Scope::Dashboards),
        (Method::POST, "/v1/projects/orchard/dashboards/ai-copy/versions/1/restore", Scope::Dashboards),
        (Method::POST, "/v1/projects/orchard/generate", Scope::Dashboards),
        // Every other write is the owner's.
        (Method::PUT, "/v1/projects/orchard", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/versions/1/restore", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/tokens", Scope::Admin),
        (Method::DELETE, "/v1/projects/orchard/tokens/door", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/tokens/door/rotate", Scope::Admin),
        (Method::PATCH, "/v1/projects/orchard/dashboards/ai-copy", Scope::Admin),
        (Method::OPTIONS, "/v1/projects", Scope::Admin),
        (Method::POST, "/v1/check", Scope::Admin),
        (Method::POST, "/v1/check/", Scope::Admin),
        (Method::POST, "/v1/check/dashboard/more", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard/dashboards", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard/dashboards/", Scope::Admin),
        (Method::PUT, "/v1/projects//dashboards/x", Scope::Admin),
        (Method::PUT, "//v1/projects/orchard/dashboards/x", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard%2Fdashboards/x", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/generate/more", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/generated", Scope::Admin),
        // Changing map placement requires administrative access.
        (Method::PUT, "/v1/projects/orchard/map-places", Scope::Admin),
        (Method::PUT, "/v1/map-places", Scope::Admin),
        // Exact routes: a new check, or a new write under a dashboard, inherits no lower scope.
        (Method::POST, "/v1/check/everything", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/dashboards/ai-copy", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/dashboards/ai-copy/share", Scope::Admin),
        (Method::PUT, "/v1/projects/orchard/dashboards/ai-copy/versions/1/restore", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/dashboards/ai-copy/versions/1/restore/more", Scope::Admin),
        (Method::POST, "/v1/projects/orchard/dashboards/ai-copy/versions//restore", Scope::Admin),
        (Method::DELETE, "/v1/projects/orchard/dashboards/ai-copy/versions", Scope::Admin),
    ];
    for (method, path, want) in cases {
        assert_eq!(needs(method, path), *want, "{method} {path}");
    }
}

async fn each_scope_on_each_class<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let dir = data();
    let (read, dashboards, admin) = (made(dir.path(), "reader", Scope::Read), made(dir.path(), "door-ai", Scope::Dashboards), made(dir.path(), "keeper", Scope::Admin));
    let app = served(&store, tenant, dir.path());
    let (read, dashboards, admin) = (bearer(&read), bearer(&dashboards), bearer(&admin));
    let created = ask(&app, "PUT", "/v1/projects/standin", &[("authorization", &admin), NEW], project("standin", "Stand-in")).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);

    // Reading: every token.
    for who in [&read, &dashboards, &admin, &"Bearer t".to_string()] {
        let listed = ask(&app, "GET", "/v1/projects", &[("authorization", who)], "").await;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
        let checked = ask(&app, "POST", "/v1/check/dashboard?project=standin", &[("authorization", who)], small("standin", "Checked")).await;
        assert_ne!(checked.status, StatusCode::FORBIDDEN, "{}", checked.text);
        assert_ne!(checked.status, StatusCode::UNAUTHORIZED, "{}", checked.text);
        // A workload's page: read with every token.
        let page = ask(&app, "GET", "/v1/service?workload=host:00000000000000000000000000000001,Unit,-,web.service&from=1800000000000000000&to=1800003600000000000", &[("authorization", who)], "").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
    }

    // Writing a dashboard: not with read.
    let refused = ask(&app, "PUT", "/v1/projects/standin/dashboards/ai", &[("authorization", &read), NEW], small("standin", "AI")).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
    assert_eq!(refused.json(), json!({ "error": "this token, reader, may read; writing dashboards needs the scope dashboards", "scope": "read", "needs": "dashboards" }));
    let refused = ask(&app, "POST", "/v1/projects/standin/generate", &[("authorization", &read)], "").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
    let written = ask(&app, "PUT", "/v1/projects/standin/dashboards/ai", &[("authorization", &dashboards), NEW], small("standin", "AI")).await;
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.text);
    let (k, v) = at(1);
    let written = ask(&app, "PUT", "/v1/projects/standin/dashboards/ai", &[("authorization", &admin), (k, &v)], small("standin", "AI, again")).await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.text);
    let generated = ask(&app, "POST", "/v1/projects/standin/generate", &[("authorization", &dashboards)], "").await;
    assert!(![StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED].contains(&generated.status), "{} {}", generated.status, generated.text);

    // Anything else: admin alone.
    let (k, v) = at(1);
    for who in [&read, &dashboards] {
        let refused = ask(&app, "PUT", "/v1/projects/standin", &[("authorization", who), (k, &v)], project("standin", "Taken")).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
        let refused = ask(&app, "POST", "/v1/projects/standin/tokens", &[("authorization", who)], r#"{"name":"app"}"#).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
    }
    let refused = ask(&app, "PUT", "/v1/projects/standin", &[("authorization", &dashboards), (k, &v)], project("standin", "Taken")).await;
    assert_eq!(refused.json(), json!({ "error": "this token, door-ai, may read and write dashboards; PUT /v1/projects/standin needs the scope admin", "scope": "dashboards", "needs": "admin" }));
    let changed = ask(&app, "PUT", "/v1/projects/standin", &[("authorization", &admin), (k, &v)], project("standin", "Kept")).await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text);

    // A token the file does not hold, and none: the 401 as before.
    for headers in [vec![("authorization", "Bearer 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")], vec![("authorization", "Bearer ")], vec![]] {
        for (method, path) in [("GET", "/v1/projects"), ("PUT", "/v1/projects/standin/dashboards/ai"), ("PUT", "/v1/projects/standin")] {
            let refused = ask(&app, method, path, &headers, "").await;
            assert_eq!((refused.status, refused.json()), (StatusCode::UNAUTHORIZED, json!({ "error": NO_TOKEN })), "{method} {path} with {headers:?}");
        }
    }
}

#[tokio::test]
async fn each_scope_on_a_route_of_each_class() {
    each_scope_on_each_class(Arc::new(MemoryStore::default()), "t-scopes").await;
}

#[tokio::test]
async fn sql_each_scope_on_a_route_of_each_class() {
    let Some(store) = common::sql_store().await else { return };
    each_scope_on_each_class(Arc::new(store), &tenant("t-scopes")).await;
}

#[tokio::test]
async fn a_writing_route_nobody_classified_needs_admin() {
    let dir = data();
    let (read, dashboards, admin) = (made(dir.path(), "reader", Scope::Read), made(dir.path(), "door-ai", Scope::Dashboards), made(dir.path(), "keeper", Scope::Admin));
    // Unclassified routes pass through the same token guard as the rest of the API.
    let api = router_with(Arc::new(MemoryStore::default()), "t-new".into(), "t".into(), Setup::default())
        .merge(Router::new().route("/v1/projects/{name}/archive", post(|| async { "archived" })).route("/v1/settings", put(|| async { "set" }).get(|| async { "settings" })).route("/v1/projects/{name}/dashboards/{slug}/share", post(|| async { "shared" })).route("/v1/check/everything", post(|| async { "checked" })));
    let app = guard(api, Tokens::load(dir.path()).unwrap().with_owner("t").unwrap());
    for (who, name, scope) in [(&read, "reader", "read"), (&dashboards, "door-ai", "dashboards")] {
        for (method, path) in [("POST", "/v1/projects/orchard/archive"), ("PUT", "/v1/settings")] {
            let refused = ask(&app, method, path, &[("authorization", &bearer(who))], "").await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{name} {method} {path}: {}", refused.text);
            assert_eq!(refused.json()["needs"], "admin", "{}", refused.text);
            assert_eq!(refused.json()["scope"], scope, "{}", refused.text);
            assert!(refused.json()["error"].as_str().unwrap().ends_with(&format!("{method} {path} needs the scope admin")), "{}", refused.text);
        }
        let read = ask(&app, "GET", "/v1/settings", &[("authorization", &bearer(who))], "").await;
        assert_eq!((read.status, read.text.as_str()), (StatusCode::OK, "settings"));
    }
    // Under a dashboard, and under the checks: a new route is not the old ones', and needs admin.
    for (method, path) in [("POST", "/v1/projects/orchard/dashboards/overview/share"), ("POST", "/v1/check/everything")] {
        for (who, scope) in [(&read, "read"), (&dashboards, "dashboards")] {
            let refused = ask(&app, method, path, &[("authorization", &bearer(who))], "").await;
            assert_eq!((refused.status, refused.json()["needs"].clone(), refused.json()["scope"].clone()), (StatusCode::FORBIDDEN, json!("admin"), json!(scope)), "{scope} {method} {path}: {}", refused.text);
        }
    }
    for (method, path) in [("POST", "/v1/projects/orchard/archive"), ("PUT", "/v1/settings"), ("POST", "/v1/projects/orchard/dashboards/overview/share"), ("POST", "/v1/check/everything")] {
        let done = ask(&app, method, path, &[("authorization", &bearer(&admin))], "").await;
        assert_eq!(done.status, StatusCode::OK, "{method} {path}: {}", done.text);
    }
}

/// Routes that check no token themselves, as a new one might be written: the guard alone stands
/// before them. Each counts the requests that reached it.
fn unchecked(reached: &Arc<std::sync::atomic::AtomicUsize>) -> Router {
    let hit = |r: &Arc<std::sync::atomic::AtomicUsize>, said: &'static str| {
        let r = Arc::clone(r);
        move || async move {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            said
        }
    };
    Router::new()
        .route("/v1/settings", put(hit(reached, "set")).get(hit(reached, "settings")))
        .route("/v1/check/everything", post(hit(reached, "checked")))
        .route("/v1/projects/{name}/dashboards/{slug}/share", post(hit(reached, "shared")))
}

#[tokio::test]
async fn no_request_reaches_a_route_without_a_credential_the_guard_took() {
    let dir = data();
    let (read, dashboards) = (made(dir.path(), "reader", Scope::Read), made(dir.path(), "door-ai", Scope::Dashboards));
    let gone = made(dir.path(), "gone", Scope::Admin);
    revoke(dir.path(), "gone").unwrap();
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let api = router_with(Arc::new(MemoryStore::default()), "t-unchecked".into(), "t".into(), Setup::default()).merge(unchecked(&reached));
    let app = guard(api, Tokens::load(dir.path()).unwrap().with_owner("t").unwrap());
    let routes = [("GET", "/v1/settings"), ("PUT", "/v1/settings"), ("POST", "/v1/check/everything"), ("POST", "/v1/projects/orchard/dashboards/overview/share")];
    // No credential, one the server never made, a revoked one, an empty one, and one in another scheme.
    let (gone, unknown) = (bearer(&gone), bearer(&"0".repeat(64)));
    let refused_headers: [Vec<(&str, &str)>; 5] = [vec![], vec![("authorization", &unknown)], vec![("authorization", &gone)], vec![("authorization", "Bearer ")], vec![("authorization", "Basic dDp0")]];
    for headers in &refused_headers {
        for (method, path) in routes {
            let refused = ask(&app, method, path, headers, "").await;
            assert_eq!((refused.status, refused.json()), (StatusCode::UNAUTHORIZED, json!({ "error": NO_TOKEN })), "{method} {path} with {headers:?}");
        }
    }
    assert_eq!(reached.load(std::sync::atomic::Ordering::SeqCst), 0, "a request with no credential the guard took reached a route");
    // read and dashboards read it, and write none of it: a route nobody classified is admin's.
    for (who, scope) in [(&read, "read"), (&dashboards, "dashboards")] {
        let got = ask(&app, "GET", "/v1/settings", &[("authorization", &bearer(who))], "").await;
        assert_eq!((got.status, got.text.as_str()), (StatusCode::OK, "settings"), "{scope}");
        for (method, path) in &routes[1..] {
            let refused = ask(&app, method, path, &[("authorization", &bearer(who))], "").await;
            assert_eq!((refused.status, refused.json()["needs"].clone()), (StatusCode::FORBIDDEN, json!("admin")), "{scope} {method} {path}: {}", refused.text);
        }
    }
    assert_eq!(reached.load(std::sync::atomic::Ordering::SeqCst), 2);
    for (method, path) in routes {
        assert_eq!(ask(&app, method, path, &[BEARER], "").await.status, StatusCode::OK, "{method} {path}");
    }
}

#[tokio::test]
async fn the_page_its_files_the_frame_and_the_document_need_no_token_as_serve_wires_them() {
    let dir = data();
    let page = tempfile::tempdir().unwrap();
    std::fs::write(page.path().join("index.html"), "<!doctype html><title>the page</title>").unwrap();
    std::fs::create_dir(page.path().join("assets")).unwrap();
    std::fs::write(page.path().join("assets/page.js"), "console.log(1)").unwrap();
    let api = router_with(Arc::new(MemoryStore::default()), "t-page".into(), "t".into(), Setup::default());
    let app = infr_server::page::with_page(infr_server::api_doc::with_doc(guard(api, Tokens::load(dir.path()).unwrap().with_owner("t").unwrap())), page.path()).unwrap();
    // What answers with no token: the page, its files, any path that is not the API's, the html
    // panel's shell, and the API's document.
    for (method, path) in [("GET", "/"), ("GET", "/assets/page.js"), ("GET", "/explore/orchard"), ("GET", "/frame/html"), ("HEAD", "/frame/html"), ("GET", "/v1/openapi.json"), ("HEAD", "/v1/openapi.json")] {
        let open = ask(&app, method, path, &[], "").await;
        assert_eq!(open.status, StatusCode::OK, "{method} {path}: {}", open.text);
    }
    // And nothing of the API.
    for (method, path) in [("GET", "/v1/projects"), ("GET", "/v1/now"), ("POST", "/v1/check/dashboard"), ("POST", "/v1/openapi.json")] {
        let refused = ask(&app, method, path, &[], "").await;
        assert!([StatusCode::UNAUTHORIZED, StatusCode::METHOD_NOT_ALLOWED].contains(&refused.status), "{method} {path}: {} {}", refused.status, refused.text);
    }
}

#[tokio::test]
async fn a_route_outside_the_guard_takes_no_named_token() {
    let dir = data();
    let admin = made(dir.path(), "keeper", Scope::Admin);
    // Without the named-token guard, the API accepts only the owner token.
    let app = router_with(Arc::new(MemoryStore::default()), "t-bare".into(), "t".into(), Setup::default());
    let _tokens = Tokens::load(dir.path()).unwrap();
    let refused = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&admin))], "").await;
    assert_eq!((refused.status, refused.json()), (StatusCode::UNAUTHORIZED, json!({ "error": NO_TOKEN })));
    let listed = ask(&app, "GET", "/v1/projects", &[BEARER], "").await;
    assert_eq!(listed.status, StatusCode::OK);
}

// ---- The file, read again on each request. ----

#[tokio::test]
async fn a_revoked_token_is_refused_on_the_next_request() {
    let dir = data();
    let app = served(&Arc::new(MemoryStore::default()), "t-revoke", dir.path());
    // Made after the server started: taken on the next request.
    let secret = made(dir.path(), "door-ai", Scope::Dashboards);
    let listed = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&secret))], "").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
    let other = made(dir.path(), "other", Scope::Read);
    let said = revoke(dir.path(), "door-ai").unwrap();
    assert_eq!(said, "revoked the API token door-ai: the server refuses it from its next request");
    let refused = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&secret))], "").await;
    assert_eq!((refused.status, refused.json()), (StatusCode::UNAUTHORIZED, json!({ "error": NO_TOKEN })));
    // The others stay.
    let listed = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&other))], "").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
    assert_eq!(revoke(dir.path(), "door-ai").unwrap_err(), "there is no API token named door-ai");
    // The name is free again, with a new secret.
    let again = made(dir.path(), "door-ai", Scope::Read);
    assert_ne!(again, secret);
    let listed = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&again))], "").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
}

#[tokio::test]
async fn a_file_others_can_read_is_refused_at_start_and_takes_no_token_while_served() {
    let dir = data();
    let secret = made(dir.path(), "door-ai", Scope::Admin);
    let file = dir.path().join("api-tokens");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let app = served(&Arc::new(MemoryStore::default()), "t-mode", dir.path());
    for mode in [0o644, 0o640, 0o604, 0o660] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        let refused = Tokens::load(dir.path()).unwrap_err();
        assert_eq!(refused, format!("{} can be read by others than its owner: chmod 600 {}", file.display(), file.display()), "mode {mode:o}");
        // While serving: no named token is taken until it is fixed, and the owner's still is.
        let said = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&secret))], "").await;
        assert_eq!(said.status, StatusCode::UNAUTHORIZED, "mode {mode:o}");
        let listed = ask(&app, "GET", "/v1/projects", &[BEARER], "").await;
        assert_eq!(listed.status, StatusCode::OK);
        // And the command that makes tokens refuses it too.
        assert_eq!(make(dir.path(), "more", Scope::Read, &dir.path().join("more.token")).unwrap_err(), refused);
        assert!(!dir.path().join("more.token").exists());
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listed = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&secret))], "").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text);
    // No file is no named token.
    let empty = data();
    assert!(Tokens::load(empty.path()).is_ok());
}

#[test]
fn a_file_that_does_not_read_is_refused_at_start_by_line_and_quotes_nothing() {
    let dir = data();
    let file = dir.path().join("api-tokens");
    let secret = "5f0c2a9d4e7b1c3a8f6d2e9b0a4c7e1f3b5d8a0c2e4f6a8b0d2c4e6f8a0b2c4d";
    let print = fingerprint(secret);
    let cases = [
        (format!("door-ai dashboards {print}\ndoor-ai read {print}\n"), "line 2: the name of line 1 again"),
        (format!("door-ai dashboards {print}\nother read {print}\n"), "line 2: the fingerprint of line 1 again"),
        (format!("door-ai {secret} {print}\n"), "line 1: a scope is read, dashboards or admin"),
        (format!("door-ai dashboards {secret}x\n"), "line 1: a fingerprint is the SHA-256 of the secret, 64 hexadecimal digits"),
        (format!("{secret} dashboards {print}\n"), "line 1: a name is 1 to 40 lowercase letters, digits and hyphens, the first a letter"),
        (format!("infrensic admin {print}\n"), "line 1: the name could be taken for an author the server writes itself (owner, infrensic): a token's name is not owner, infr or infrensic, nor starts with owner-, infr- or infrensic"),
        (format!("owner admin {print}\n"), "line 1: the name could be taken for an author the server writes itself (owner, infrensic): a token's name is not owner, infr or infrensic, nor starts with owner-, infr- or infrensic"),
        (format!("door-ai dashboards {print} {secret}\n"), "line 1: a line is a token's name, its scope and the SHA-256 of its secret, three words"),
        (secret.to_string(), "line 1: a line is a token's name, its scope and the SHA-256 of its secret, three words"),
    ];
    for (text, why) in cases {
        std::fs::write(&file, &text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let refused = Tokens::load(dir.path()).unwrap_err();
        assert_eq!(refused, format!("{}, {why}", file.display()), "{text}");
        assert!(!refused.contains(secret) && !refused.contains(&print), "{refused}");
    }
    // Comments and blank lines are not tokens; a fingerprint in capitals is the same one.
    std::fs::write(&file, format!("# a comment\n\n  door-ai   dashboards   {}  \n", print.to_uppercase())).unwrap();
    let tokens = Tokens::load(dir.path()).unwrap();
    assert_eq!(format!("{tokens:?}"), format!("Tokens {{ file: {:?}, names: [\"door-ai (dashboards)\"] }}", file.display().to_string()));
    // A link is not followed.
    std::fs::remove_file(&file).unwrap();
    let elsewhere = data();
    std::fs::write(elsewhere.path().join("t"), format!("door-ai dashboards {print}\n")).unwrap();
    std::fs::set_permissions(elsewhere.path().join("t"), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("t"), &file).unwrap();
    let refused = Tokens::load(dir.path()).unwrap_err();
    assert!(refused.starts_with(&format!("{}: ", file.display())), "{refused}");
}

// ---- Names, and the author of each change. ----

#[test]
fn no_token_is_named_as_an_author_the_server_writes() {
    let dir = data();
    let reserved = "could be taken for an author the server writes itself (owner, infrensic): a token's name is not owner, infr or infrensic, nor starts with owner-, infr- or infrensic";
    let shape = "is not a token's: a name is 1 to 40 lowercase letters, digits and hyphens, the first a letter";
    let long = "a".repeat(41);
    for (name, why) in [
        ("owner", reserved),
        ("infrensic", reserved),
        ("infr", reserved),
        ("infr-server", reserved),
        ("infrensic-generator", reserved),
        ("owner-laptop", reserved),
        ("OWNER", shape),
        ("Infrensic", shape),
        ("", shape),
        ("door ai", shape),
        ("token:door", shape),
        ("-door", shape),
        ("9door", shape),
        ("door_ai", shape),
        ("dóor", shape),
        (long.as_str(), shape),
    ] {
        let to = dir.path().join("refused.token");
        let refused = make(dir.path(), name, Scope::Admin, &to).unwrap_err();
        assert_eq!(refused, format!("the name {name:?} {why}"), "{name}");
        assert!(!to.exists(), "{name}");
        assert!(!dir.path().join("api-tokens").exists(), "{name}");
    }
    made(dir.path(), &"a".repeat(40), Scope::Read);
    // Names that only begin with the same letters are a token's.
    for name in ["reader", "infra-bot", "owners", "infrastructure", "the-owner"] {
        made(dir.path(), name, Scope::Read);
    }
}

async fn the_author_is_the_token<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let dir = data();
    let (dashboards, admin) = (bearer(&made(dir.path(), "door-ai", Scope::Dashboards)), bearer(&made(dir.path(), "keeper", Scope::Admin)));
    let app = served(&store, tenant, dir.path());
    let created = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], project("standin", "Stand-in")).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let path = "/v1/projects/standin/dashboards/ai";
    // Each step: its method and address, whose token, its precondition, and its body.
    type Step = (&'static str, String, &'static str, Vec<(&'static str, String)>, String);
    let steps: [Step; 5] = [
        ("PUT", format!("{path}?note=made"), "dashboards", vec![(NEW.0, NEW.1.to_string())], small("standin", "AI")),
        ("PUT", format!("{path}?note=changed"), "dashboards", vec![at(1)], small("standin", "AI, changed")),
        ("POST", format!("{path}/versions/1/restore"), "dashboards", vec![at(2)], String::new()),
        ("PUT", format!("{path}?note=the+owner%27s"), "owner", vec![at(3)], small("standin", "The owner's")),
        ("DELETE", format!("{path}?note=gone"), "admin", vec![at(4)], String::new()),
    ];
    for (method, uri, who, more, body) in steps {
        let auth = match who {
            "dashboards" => dashboards.clone(),
            "admin" => admin.clone(),
            _ => "Bearer t".to_string(),
        };
        let mut headers = vec![("authorization", auth.as_str())];
        headers.extend(more.iter().map(|(k, v)| (*k, v.as_str())));
        let done = ask(&app, method, &uri, &headers, body).await;
        assert!(done.status.is_success(), "{method} {uri}: {} {}", done.status, done.text);
    }
    let history = ask(&app, "GET", &format!("{path}/versions"), &[BEARER], "").await.json();
    let authors: Vec<(u64, &str, &str)> = history["versions"].as_array().unwrap().iter().map(|v| (v["version"].as_u64().unwrap(), v["author"].as_str().unwrap(), v["note"].as_str().unwrap())).collect();
    assert_eq!(authors, vec![(5, "token:keeper", "gone"), (4, "owner", "the owner's"), (3, "token:door-ai", "restored from version 1"), (2, "token:door-ai", "changed"), (1, "token:door-ai", "made")], "{history}");

    // A project's change and restore by a named token are its too; the owner's stay the owner's.
    let (k, v) = at(1);
    let changed = ask(&app, "PUT", "/v1/projects/standin?note=retitled", &[("authorization", &admin), (k, &v)], project("standin", "Kept")).await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text);
    let (k, v) = at(2);
    let restored = ask(&app, "POST", "/v1/projects/standin/versions/1/restore", &[BEARER, (k, &v)], "").await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.text);
    let history = ask(&app, "GET", "/v1/projects/standin/versions", &[BEARER], "").await.json();
    let authors: Vec<&str> = history["versions"].as_array().unwrap().iter().map(|v| v["author"].as_str().unwrap()).collect();
    assert_eq!(authors, vec!["owner", "token:keeper", "owner"], "{history}");
}

#[tokio::test]
async fn the_author_is_the_token_s_name_in_a_dashboard_s_history() {
    the_author_is_the_token(Arc::new(MemoryStore::default()), "t-author").await;
}

#[tokio::test]
async fn sql_the_author_is_the_token_s_name_in_a_dashboard_s_history() {
    let Some(store) = common::sql_store().await else { return };
    the_author_is_the_token(Arc::new(store), &tenant("t-author")).await;
}

#[tokio::test]
async fn the_generator_at_a_named_token_s_creation_is_asked_as_the_owner_s() {
    let dir = data();
    let admin = bearer(&made(dir.path(), "keeper", Scope::Admin));
    let app = served(&Arc::new(MemoryStore::default()), "t-creation", dir.path());
    let by_owner = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], project("standin", "Stand-in")).await;
    assert_eq!(by_owner.status, StatusCode::CREATED, "{}", by_owner.text);
    let by_token = ask(&app, "PUT", "/v1/projects/other", &[("authorization", &admin), NEW], project("other", "Other")).await;
    assert_eq!(by_token.status, StatusCode::CREATED, "{}", by_token.text);
    // The generator runs on a task of its own: it is asked with the token too.
    let said = |a: &common::Answered, name: &str| a.json()["generated"].to_string().replace(name, "NAME");
    assert_eq!(said(&by_token, "other"), said(&by_owner, "standin"), "{}", by_token.text);
    assert!(!by_token.text.contains("Authorization"), "{}", by_token.text);
}

// ---- No secret, and no fingerprint, anywhere it could be shown. ----

#[tokio::test]
async fn no_answer_or_error_holds_a_secret_or_a_fingerprint() {
    let dir = data();
    let secrets = [made(dir.path(), "reader", Scope::Read), made(dir.path(), "door-ai", Scope::Dashboards), made(dir.path(), "keeper", Scope::Admin)];
    let revoked = made(dir.path(), "gone", Scope::Admin);
    revoke(dir.path(), "gone").unwrap();
    let mut said = Vec::new();
    let app = served(&Arc::new(MemoryStore::default()), "t-secret", dir.path());
    for secret in secrets.iter().chain([&revoked]) {
        for (method, path) in [("GET", "/v1/projects"), ("PUT", "/v1/projects/standin/dashboards/ai"), ("PUT", "/v1/projects/standin"), ("POST", "/v1/projects/standin/tokens"), ("DELETE", "/v1/projects/standin/tokens/x"), ("POST", "/v1/projects/standin/generate"), ("PATCH", "/v1/x")] {
            let a = ask(&app, method, path, &[("authorization", &bearer(secret))], "").await;
            said.push(a.text);
        }
    }
    said.push(make(dir.path(), "door-ai", Scope::Read, &dir.path().join("x")).unwrap_err());
    std::fs::write(dir.path().join("there"), "").unwrap();
    said.push(make(dir.path(), "x", Scope::Read, &dir.path().join("there")).unwrap_err());
    said.push(make(dir.path(), "infrensic", Scope::Read, &dir.path().join("y")).unwrap_err());
    said.push(revoke(dir.path(), "nobody").unwrap_err());
    said.push(format!("{:?}", Tokens::load(dir.path()).unwrap()));
    let file = dir.path().join("api-tokens");
    let kept = std::fs::read_to_string(&file).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    said.push(Tokens::load(dir.path()).unwrap_err());
    std::fs::write(&file, kept.replace(" read ", &format!(" {} ", secrets[0]))).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    said.push(Tokens::load(dir.path()).unwrap_err());
    let all = said.join("\n");
    for secret in secrets.iter().chain([&revoked]) {
        assert!(!all.contains(secret.as_str()), "a secret in: {all}");
        assert!(!all.contains(&fingerprint(secret)), "a fingerprint in: {all}");
    }
    assert!(all.contains("may read"), "{all}");
}

// ---- `infr-server api-token`, the command. ----

fn command(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_infr-server")).arg("api-token").args(args).stdin(std::process::Stdio::null()).output().unwrap()
}

#[test]
fn the_command_writes_a_secret_to_a_new_file_and_never_to_the_screen() {
    let dir = data();
    let d = dir.path().to_str().unwrap();
    let to = dir.path().join("door-ai.token");
    let ran = command(&["--data", d, "--name", "door-ai", "--scope", "dashboards", "--to", to.to_str().unwrap()]);
    let (out, err) = (String::from_utf8_lossy(&ran.stdout).to_string(), String::from_utf8_lossy(&ran.stderr).to_string());
    assert!(ran.status.success(), "{out}{err}");
    assert_eq!(out, format!("made the API token door-ai, of scope dashboards: its secret is in {}, readable by you alone. The server takes it from its next request, and its changes are by token:door-ai\n", to.display()));
    let secret = std::fs::read_to_string(&to).unwrap();
    assert!(secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit()), "{} characters", secret.len());
    assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o777, 0o600);
    let file = std::fs::read_to_string(dir.path().join("api-tokens")).unwrap();
    assert!(file.contains(&format!("door-ai dashboards {}\n", fingerprint(&secret))), "{file}");
    assert!(!file.contains(&secret));
    assert_eq!(std::fs::metadata(dir.path().join("api-tokens")).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!out.contains(&secret) && !err.contains(&secret) && !out.contains(&fingerprint(&secret)));

    // A file that is there is never written over; the name is not made twice.
    let other = dir.path().join("other.token");
    std::fs::write(&other, "kept").unwrap();
    let ran = command(&["--data", d, "--name", "other", "--scope", "read", "--to", other.to_str().unwrap()]);
    assert!(!ran.status.success());
    assert_eq!(String::from_utf8_lossy(&ran.stderr), format!("infr-server: {} is there already: a token's secret is written to a new file only\n", other.display()));
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "kept");
    let ran = command(&["--data", d, "--name", "door-ai", "--scope", "read", "--to", dir.path().join("again.token").to_str().unwrap()]);
    assert_eq!(String::from_utf8_lossy(&ran.stderr), "infr-server: there is an API token named door-ai already: revoke it first, with --revoke door-ai\n");
    assert!(!dir.path().join("again.token").exists());
    let ran = command(&["--data", d, "--name", "infrensic", "--scope", "admin", "--to", dir.path().join("i.token").to_str().unwrap()]);
    assert!(!ran.status.success() && String::from_utf8_lossy(&ran.stderr).contains("could be taken for an author the server writes itself"));
    let ran = command(&["--data", d, "--name", "x", "--scope", "write", "--to", dir.path().join("x.token").to_str().unwrap()]);
    assert!(!ran.status.success() && String::from_utf8_lossy(&ran.stderr).contains("read, dashboards or admin"), "{}", String::from_utf8_lossy(&ran.stderr));
    assert_eq!(std::fs::read_to_string(dir.path().join("api-tokens")).unwrap(), file);

    let ran = command(&["--data", d, "--revoke", "door-ai"]);
    assert!(ran.status.success());
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "revoked the API token door-ai: the server refuses it from its next request\n");
    assert!(!std::fs::read_to_string(dir.path().join("api-tokens")).unwrap().contains("door-ai"));
    let ran = command(&["--data", d, "--revoke", "door-ai"]);
    assert_eq!((ran.status.success(), String::from_utf8_lossy(&ran.stderr).to_string()), (false, "infr-server: there is no API token named door-ai\n".to_string()));
    // Nothing left behind but the list and the secrets.
    let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    left.sort();
    assert_eq!(left, ["api-tokens", "door-ai.token", "other.token"]);
}

#[test]
fn serve_refuses_a_file_of_tokens_others_can_read_before_it_starts() {
    let dir = data();
    made(dir.path(), "door-ai", Scope::Read);
    let file = dir.path().join("api-tokens");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_infr-server"))
        .args(["serve", "--data", dir.path().to_str().unwrap(), "--name", "127.0.0.1", "--listen", "127.0.0.1:0", "--api", "127.0.0.1:0"])
        .env_remove("INFR_CLICKHOUSE_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!ran.status.success());
    assert_eq!(String::from_utf8_lossy(&ran.stderr), format!("infr-server: {} can be read by others than its owner: chmod 600 {}\n", file.display(), file.display()));
}

/// The server itself, on the databases, with the guard as `serve` wires it: every refusal, and
/// then its log, which holds no secret and no fingerprint. Needs the lab server stopped, as it
/// claims the gateway.
#[tokio::test]
async fn sql_serve_guards_its_api_and_its_log_holds_no_secret() {
    let Some(_) = common::sql_env() else { return };
    let dir = data();
    let (read, dashboards) = (made(dir.path(), "reader", Scope::Read), made(dir.path(), "door-ai", Scope::Dashboards));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let log = dir.path().join("log");
    let mut server = std::process::Command::new(env!("CARGO_BIN_EXE_infr-server"))
        .args(["serve", "--data", dir.path().to_str().unwrap(), "--name", "127.0.0.1", "--listen", "127.0.0.1:0", "--api", &format!("127.0.0.1:{port}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::File::create(dir.path().join("log.err")).unwrap())
        .spawn()
        .unwrap();
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}");
    let mut up = false;
    for _ in 0..200 {
        if client.get(format!("{url}/v1/projects")).bearer_auth(&read).send().await.is_ok_and(|r| r.status() == 200) {
            up = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let mut statuses = Vec::new();
    if up {
        for (method, path, secret) in [("PUT", "/v1/projects/standin/dashboards/ai", &read), ("PUT", "/v1/projects/standin", &dashboards), ("POST", "/v1/projects/standin/tokens", &dashboards), ("GET", "/v1/projects", &"0".repeat(64))] {
            let r = client.request(method.parse().unwrap(), format!("{url}{path}")).bearer_auth(secret).send().await.unwrap();
            statuses.push(r.status().as_u16());
        }
        revoke(dir.path(), "reader").unwrap();
        let r = client.get(format!("{url}/v1/projects")).bearer_auth(&read).send().await.unwrap();
        statuses.push(r.status().as_u16());
    }
    let _ = server.kill();
    let _ = server.wait();
    let said = std::fs::read_to_string(&log).unwrap() + &std::fs::read_to_string(dir.path().join("log.err")).unwrap();
    assert!(up, "the server did not answer: {said}");
    assert_eq!(statuses, [403, 403, 403, 401, 401], "{said}");
    for secret in [&read, &dashboards] {
        assert!(!said.contains(secret.as_str()) && !said.contains(&fingerprint(secret)), "{said}");
    }
}

#[test]
fn the_owner_s_token_file_is_not_a_named_token() {
    // `<data>/api-token`, the owner's, is not read as a list: a server with it alone has no named token.
    let dir = data();
    std::fs::write(dir.path().join("api-token"), "f".repeat(64)).unwrap();
    std::fs::set_permissions(dir.path().join("api-token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(format!("{:?}", Tokens::load(dir.path()).unwrap()), format!("Tokens {{ file: {:?}, names: [] }}", dir.path().join("api-tokens").display().to_string()));
}

// ---- A named token is never the owner's. ----

/// The files of a directory, sorted.
fn listed(dir: &Path) -> Vec<String> {
    let mut left: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    left.sort();
    left
}

const OWNERS: &str = "the owner's token, which the server reads as the owner's";

fn not_theirs(to: &Path, what: &str, data: &Path) -> String {
    format!("{} is {what} in {}: a named token's secret is written to a file of its own, outside them", to.display(), data.display())
}

#[test]
fn a_named_secret_is_never_written_to_the_owners_file_the_list_or_its_draft() {
    let dir = data();
    let d = dir.path();
    made(d, "first", Scope::Read);
    let list = std::fs::read_to_string(d.join("api-tokens")).unwrap();
    let alias = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(d, alias.path().join("data")).unwrap();
    std::fs::create_dir(d.join("sub")).unwrap();
    let before = listed(d);
    // The owner token path is reserved even before first start, including paths that alias it.
    let cases: Vec<(PathBuf, &str)> = vec![
        (d.join("api-token"), OWNERS),
        (alias.path().join("data/api-token"), OWNERS),
        (d.join("sub/../api-token"), OWNERS),
        (d.join("./api-token"), OWNERS),
        (d.join("api-tokens"), "the list of named tokens"),
        (d.join("api-tokens.new"), "the draft of the list of named tokens"),
        (alias.path().join("data/api-tokens.new"), "the draft of the list of named tokens"),
    ];
    for (to, what) in &cases {
        let refused = make(d, "door-ai", Scope::Dashboards, to).unwrap_err();
        assert_eq!(refused, not_theirs(to, what, d), "{}", to.display());
        assert_eq!(std::fs::read_to_string(d.join("api-tokens")).unwrap(), list, "{}", to.display());
        assert_eq!(listed(d), before, "{}", to.display());
    }
    // Once the owner's file is there, the same file by any other name: a hard link, a link.
    std::fs::write(d.join("api-token"), "f".repeat(64)).unwrap();
    std::fs::set_permissions(d.join("api-token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let elsewhere = data();
    std::fs::hard_link(d.join("api-token"), elsewhere.path().join("hard")).unwrap();
    std::os::unix::fs::symlink(d.join("api-token"), elsewhere.path().join("soft")).unwrap();
    for to in [elsewhere.path().join("hard"), elsewhere.path().join("soft"), d.join("api-token")] {
        let refused = make(d, "door-ai", Scope::Dashboards, &to).unwrap_err();
        assert_eq!(refused, not_theirs(&to, OWNERS, d));
        assert_eq!(std::fs::read_to_string(d.join("api-token")).unwrap(), "f".repeat(64));
    }
    // A file of its own beside them is taken, and names that only begin as theirs.
    for (name, file) in [("door-ai", "door-ai.token"), ("second", "api-token.second"), ("third", "api-tokens.old")] {
        make(d, name, Scope::Read, &d.join(file)).unwrap();
    }
}

#[test]
fn a_list_holding_the_owners_token_stops_the_server_at_start_saying_how_to_mend_it() {
    let dir = data();
    let owner = "5f0c2a9d4e7b1c3a8f6d2e9b0a4c7e1f3b5d8a0c2e4f6a8b0d2c4e6f8a0b2c4d";
    std::fs::write(dir.path().join("api-token"), owner).unwrap();
    std::fs::set_permissions(dir.path().join("api-token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    made(dir.path(), "reader", Scope::Read);
    // As a named token written to the owner's file before the first start would leave it.
    let file = dir.path().join("api-tokens");
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str(&format!("door-ai dashboards {}\n", fingerprint(owner)));
    std::fs::write(&file, &text).unwrap();
    let words = format!(
        "{} holds the owner's token, under the name door-ai: a named token is never the owner's. Revoke it with infr-server api-token --data {} --revoke door-ai, and remove {}: the server makes the owner a new token at its next start",
        file.display(),
        dir.path().display(),
        dir.path().join("api-token").display()
    );
    assert_eq!(Tokens::load(dir.path()).unwrap_err(), words);
    assert!(!words.contains(owner) && !words.contains(&fingerprint(owner)));
    // A token given as the owner's is held to the same.
    let other = data();
    std::fs::write(other.path().join("api-tokens"), &text).unwrap();
    std::fs::set_permissions(other.path().join("api-tokens"), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Tokens::load(other.path()).unwrap().with_owner(owner).unwrap_err().contains("holds the owner's token, under the name door-ai"));
    // And `serve`, before it reaches for a database.
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_infr-server"))
        .args(["serve", "--data", dir.path().to_str().unwrap(), "--name", "127.0.0.1", "--listen", "127.0.0.1:0", "--api", "127.0.0.1:0"])
        .env_remove("INFR_CLICKHOUSE_URL")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!ran.status.success());
    assert_eq!(String::from_utf8_lossy(&ran.stderr), format!("infr-server: {words}\n"));
    // The mend it says: revoked, and the owner's file removed, which the server makes again.
    revoke(dir.path(), "door-ai").unwrap();
    std::fs::remove_file(dir.path().join("api-token")).unwrap();
    assert!(Tokens::load(dir.path()).is_ok());
}

#[tokio::test]
async fn a_list_given_the_owners_token_while_serving_takes_no_named_token_and_the_owner_stays() {
    let dir = data();
    let reader = made(dir.path(), "reader", Scope::Read);
    let app = served(&Arc::new(MemoryStore::default()), "t-owner-in-list", dir.path());
    assert_eq!(ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&reader))], "").await.status, StatusCode::OK);
    let file = dir.path().join("api-tokens");
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str(&format!("door-ai read {}\n", fingerprint("t")));
    std::fs::write(&file, &text).unwrap();
    // The owner's token is the owner's, never the named one's scope; and no named token is taken.
    let owner = ask(&app, "PUT", "/v1/projects/standin", &[BEARER, NEW], project("standin", "Stand-in")).await;
    assert_eq!(owner.status, StatusCode::CREATED, "{}", owner.text);
    let refused = ask(&app, "GET", "/v1/projects", &[("authorization", &bearer(&reader))], "").await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.text);
}

#[test]
fn an_owners_token_file_that_is_empty_or_others_can_read_is_refused() {
    let dir = data();
    let owner = dir.path().join("api-token");
    std::fs::write(&owner, "\n").unwrap();
    std::fs::set_permissions(&owner, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(Tokens::load(dir.path()).unwrap_err(), format!("{} is empty: remove it, and the server makes a new token at its next start", owner.display()));
    std::fs::write(&owner, "f".repeat(64)).unwrap();
    std::fs::set_permissions(&owner, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(Tokens::load(dir.path()).unwrap_err(), format!("{} can be read by others than its owner", owner.display()));
}

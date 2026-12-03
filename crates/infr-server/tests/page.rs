//! The page and the `html` panel's frame, as `page::with_page` serves them over the API: the shell
//! at `/frame/html` carries the frame's policy and nothing of the page's, and every other path,
//! the API's included, carries the page's policy and none of the frame's.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use infr_server::store_memory::MemoryStore;
use tower::ServiceExt;

/// Content security policy for the page.
const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
/// Content security policy for the HTML panel frame.
const FRAME_POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";
/// The shell, as the server must send it: byte for byte.
const SHELL: &str = include_str!("../src/frame.html");
const TOKEN: &str = "a-token";

/// The API of an empty memory store with a page beside it, in a directory of its own.
fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html><title>the page</title>").unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/page.js"), "console.log(1)").unwrap();
    let api = infr_server::api::router(Arc::new(MemoryStore::default()), "t".to_string(), TOKEN.to_string());
    let app = infr_server::page::with_page(api, dir.path()).unwrap();
    (dir, app)
}

async fn ask(app: &Router, method: Method, uri: &str, token: bool) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(uri);
    if token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    }
    let answer = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = answer.status();
    let headers = answer.headers().clone();
    let body = answer.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

/// Every value of a header, as text.
fn all(headers: &HeaderMap, name: header::HeaderName) -> Vec<String> {
    headers.get_all(name).iter().map(|v| v.to_str().unwrap().to_string()).collect()
}

/// The headers every answer keeps, the shell's included.
fn kept(uri: &str, headers: &HeaderMap) {
    assert_eq!(all(headers, header::X_CONTENT_TYPE_OPTIONS), ["nosniff"], "{uri}");
    assert_eq!(all(headers, header::CACHE_CONTROL), ["no-store"], "{uri}");
    assert_eq!(all(headers, header::REFERRER_POLICY), ["no-referrer"], "{uri}");
}

#[test]
fn page_and_frame_policies_match_their_expected_directives() {
    let source = include_str!("../src/page.rs");
    assert!(source.contains(&format!("const POLICY: &str = \"{POLICY}\";\n")), "page.rs's POLICY differs from its expected directives");
    assert!(source.contains(&format!("const FRAME_POLICY: &str = \"{FRAME_POLICY}\";\n")), "page.rs's FRAME_POLICY differs from its expected directives");
}

#[tokio::test]
async fn the_shell_carries_the_frames_policy_and_none_of_the_pages() {
    let (_dir, app) = app();
    for uri in ["/frame/html", "/frame/html?x=1"] {
        let (status, headers, body) = ask(&app, Method::GET, uri, false).await;
        assert_eq!(status, StatusCode::OK, "{uri}: it needs no token");
        assert_eq!(all(&headers, header::CONTENT_SECURITY_POLICY), [FRAME_POLICY], "{uri}");
        assert_eq!(all(&headers, header::CONTENT_TYPE), ["text/html; charset=utf-8"], "{uri}");
        kept(uri, &headers);
        assert_eq!(body, SHELL.as_bytes(), "{uri}: the shell is frame.html byte for byte");
    }
    // A HEAD is the GET's headers, and a write is refused under the frame's policy: never the page's, never none.
    let (status, headers, _) = ask(&app, Method::HEAD, "/frame/html", false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all(&headers, header::CONTENT_SECURITY_POLICY), [FRAME_POLICY]);
    let (status, headers, _) = ask(&app, Method::POST, "/frame/html", false).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(all(&headers, header::CONTENT_SECURITY_POLICY), [FRAME_POLICY]);
    kept("POST /frame/html", &headers);
}

#[tokio::test]
async fn every_other_path_carries_the_pages_policy_and_no_frame_policy() {
    let (_dir, app) = app();
    let index = b"<!doctype html><title>the page</title>".to_vec();
    for (uri, token, status, body) in [
        ("/", false, StatusCode::OK, Some(index.clone())),
        ("/anything", false, StatusCode::OK, Some(index.clone())),
        ("/assets/page.js", false, StatusCode::OK, Some(b"console.log(1)".to_vec())),
        ("/frame/html/x", false, StatusCode::OK, Some(index.clone())),
        ("/frame/html/", false, StatusCode::OK, Some(index.clone())),
        ("/frame/HTML", false, StatusCode::OK, Some(index.clone())),
        ("/frame/%68tml", false, StatusCode::OK, Some(index.clone())),
        ("/frame", false, StatusCode::OK, Some(index.clone())),
        ("/x/frame/html", false, StatusCode::OK, Some(index.clone())),
        ("/v1/now", true, StatusCode::OK, None),
        ("/v1/now", false, StatusCode::UNAUTHORIZED, None),
        ("/v1/projects", true, StatusCode::OK, None),
        ("/v1/projects", false, StatusCode::UNAUTHORIZED, None),
        ("/v1/no-such-question", true, StatusCode::OK, Some(index.clone())),
    ] {
        let (got, headers, sent) = ask(&app, Method::GET, uri, token).await;
        assert_eq!(got, status, "{uri}");
        assert_eq!(all(&headers, header::CONTENT_SECURITY_POLICY), [POLICY], "{uri}");
        kept(uri, &headers);
        if let Some(body) = body {
            assert_eq!(sent, body, "{uri}");
        }
        assert_ne!(sent, SHELL.as_bytes(), "{uri}: only /frame/html is the shell");
    }
}

/// The shell itself holds one inline script, loads nothing and names no address. What it does
/// with messages is proved in the browser (ui/tests/html.spec.ts).
#[test]
fn the_shell_holds_one_script_and_no_address() {
    assert_eq!(SHELL.matches("<script").count(), 1, "one inline script");
    assert!(!SHELL.contains(" src=") && !SHELL.contains(" href="), "the shell loads nothing");
    assert!(!SHELL.contains("http://") && !SHELL.contains("https://"), "the shell names no address");
}

/// The replay's html board, as the lab puts it: taken against the lab's project, with no problem.
#[test]
fn the_replays_html_board_is_taken() {
    use infr_server::schema::Schemas;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let project = std::fs::read_to_string(root.join("lab/targets/app/orchard.project.json")).unwrap();
    let project = project.replace("@K3S1@", "0123456789abcdef0123456789abcdef").replace("@K3S2@", "fedcba9876543210fedcba9876543210");
    let schemas = Schemas::embedded();
    let project = schemas.check_project(&project).unwrap_or_else(|p| panic!("the lab's project is taken: {p:?}"));
    let board = std::fs::read_to_string(root.join("lab/tests/replay/html.dashboard.json")).unwrap();
    let checked = schemas.check_dashboard(&board, Some(&project));
    assert!(checked.is_ok(), "lab/tests/replay/html.dashboard.json: {checked:?}");
}

/// What a panel's code can do (frame.html's comment): navigate its frame to this origin, at a
/// URL of its choosing, which the server receives with no token and no cookie. The server does
/// nothing with it but refuse it: its log holds nothing of the URL, neither the path nor the
/// query. The log is the process's own stderr and stdout, so the questions are asked in a child
/// run of this test binary, and its output read whole.
#[test]
fn a_question_with_no_token_is_refused_and_its_url_is_not_logged() {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "questions_with_no_token_for_the_log_check", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
    assert!(child.status.success(), "the child run failed:\n{said}");
    assert!(said.contains(ASKED), "the child run asked nothing:\n{said}");
    assert!(!said.contains(SECRET), "the server's log holds a URL a panel chose:\n{said}");
}

const CHILD: &str = "INFR_PAGE_LOG_CHILD";
const SECRET: &str = "answerdata7c1f";
const ASKED: &str = "questions with no token, each refused or the page";

/// The child's part: every route of the API, asked by GET as a frame's navigation asks it, with
/// the secret in its path and its query, and no token. Does nothing unless run as the child.
#[tokio::test]
async fn questions_with_no_token_for_the_log_check() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let (_dir, app) = app();
    let routes = [
        "/v1/now", "/v1/graph", "/v1/producers", "/v1/records", "/v1/diff", "/v1/diff/at", "/v1/listeners", "/v1/listeners/diff", "/v1/logs", "/v1/metrics", "/v1/metrics/host",
        "/v1/metrics/overview", "/v1/traces", "/v1/workload", "/v1/service", "/v1/map-places", "/v1/enrichers", "/v1/app/logs", "/v1/app/logs/stats", "/v1/app/logs/values",
        "/v1/app/metrics", "/v1/app/metrics/values", "/v1/app/series", "/v1/app/sources", "/v1/app/traces", "/v1/app/traces/S", "/v1/projects", "/v1/projects/S",
        "/v1/projects/S/dashboards", "/v1/projects/S/dashboards/S", "/v1/projects/S/dashboards/S/versions", "/v1/projects/S/versions", "/v1/projects/S/generated",
        "/v1/projects/S/state", "/v1/projects/S/map-places", "/v1/projects/S/tokens", "/v1/schema/versions", "/v1/check/dashboard", "/v1/S", "/S",
    ];
    let mut asked = 0;
    for route in routes {
        let uri = format!("{}?project={SECRET}&from={SECRET}&k=1&where=attr.x%3D{SECRET}&{SECRET}", route.replace('S', SECRET));
        let (status, _, body) = ask(&app, Method::GET, &uri, false).await;
        let body = String::from_utf8_lossy(&body);
        // A question is refused, for its token or its method; a path that is none is the page, which holds nothing of the URL.
        assert!([StatusCode::UNAUTHORIZED, StatusCode::METHOD_NOT_ALLOWED, StatusCode::OK].contains(&status), "{uri}: {status} {body}");
        if status == StatusCode::OK {
            assert!(!route.starts_with("/v1/projects") && !route.starts_with("/v1/app/"), "{uri}: answered with no token: {body}");
        }
        assert!(!body.contains(SECRET), "{uri}: the answer holds the URL: {body}");
        asked += 1;
    }
    println!("{asked} {ASKED}");
}

#[tokio::test]
async fn hashed_vite_assets_are_cached_and_large_responses_gzip() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html><title>the page</title>").unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    let payload = "console.log('hello infrensic');\n".repeat(200);
    std::fs::write(dir.path().join("assets/index-DmvXu_IE.js"), &payload).unwrap();
    let api = infr_server::api::router(Arc::new(MemoryStore::default()), "t".to_string(), TOKEN.to_string());
    let app = infr_server::page::with_page(api, dir.path()).unwrap();

    let req = Request::builder()
        .method(Method::GET)
        .uri("/assets/index-DmvXu_IE.js")
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(all(res.headers(), header::CACHE_CONTROL), ["public, max-age=31536000, immutable"]);
    assert_eq!(all(res.headers(), header::CONTENT_ENCODING), ["gzip"]);
    let compressed = res.into_body().collect().await.unwrap().to_bytes();
    assert!(compressed.len() < payload.len() / 5, "gzipped {} vs raw {}", compressed.len(), payload.len());
    let mut dec = flate2::read::GzDecoder::new(&compressed[..]);
    let mut out = String::new();
    dec.read_to_string(&mut out).unwrap();
    assert_eq!(out, payload);
}

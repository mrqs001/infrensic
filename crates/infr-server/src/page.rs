//! The page: the built files of `ui/`, served from the API's own address.
//!
//! Everything the page loads comes from here, and it may load nothing from anywhere else. It
//! sends no referrer, and the page itself is never cached, so a new version is the one seen.
//!
//! One path is not the page's: `/frame/html`, the shell an `html` panel's own HTML runs in. It
//! carries the frame's policy, a sandbox with scripts and no origin, no network and no frame but
//! the page around it, and none of the page's. It is mounted after the page's layers, so they
//! never set the page's policy on it; every other answer, the API's included, carries the page's,
//! whose `frame-ancestors 'none'` keeps the frame from showing any of them.

use std::convert::Infallible;
use std::io::Write;
use std::path::Path;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderName, HeaderValue, Request, header};
use axum::middleware::{self, Next};
use axum::response::{Html, Response};
use axum::routing::{MethodRouter, get};
use flate2::{Compression, write::GzEncoder};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
const FRAME_POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";

/// The `html` panel's shell: it needs no token and holds no data.
const SHELL: &str = include_str!("frame.html");

/// Whether a path is a content-hashed Vite asset under `/assets/` (e.g. `/assets/index-DmvXu_IE.js`).
fn is_hashed_asset(path: &str) -> bool {
    let Some(file) = path.strip_prefix("/assets/") else { return false };
    let Some((stem, ext)) = file.rsplit_once('.') else { return false };
    if !matches!(ext, "js" | "css" | "woff2" | "woff" | "svg" | "png") {
        return false;
    }
    stem.rsplit_once('-').is_some_and(|(base, hash)| !base.is_empty() && hash.len() >= 8 && hash.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

fn is_compressible(ct: &str) -> bool {
    ct.starts_with("application/json")
        || ct.starts_with("text/")
        || ct.starts_with("application/javascript")
        || ct.starts_with("image/svg+xml")
}

/// Gzip-compresses eligible responses when the client advertises `gzip` and sets long-lived
/// immutable caching on content-hashed Vite asset bundles while keeping `no-store` everywhere else.
async fn compress_and_cache(req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let wants_gzip = req.headers().get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("gzip"));
    let mut res = next.run(req).await;
    if res.status().is_success() && is_hashed_asset(&path) {
        res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    }
    if !wants_gzip || !res.status().is_success() || res.headers().contains_key(header::CONTENT_ENCODING) {
        return res;
    }
    let compressible = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(is_compressible);
    if !compressible {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(raw) = to_bytes(body, 64 * 1024 * 1024).await else {
        return Response::from_parts(parts, Body::empty());
    };
    if raw.len() < 1024 {
        return Response::from_parts(parts, Body::from(raw));
    }
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 4), Compression::fast());
    if enc.write_all(&raw).is_ok()
        && let Ok(compressed) = enc.finish()
        && compressed.len() < raw.len()
    {
        parts.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        parts.headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if let Ok(len) = HeaderValue::from_str(&compressed.len().to_string()) {
            parts.headers.insert(header::CONTENT_LENGTH, len);
        }
        return Response::from_parts(parts, Body::from(compressed));
    }
    Response::from_parts(parts, Body::from(raw))
}

/// The API with the page beside it: any path that is not the API's is a file of the page, or the page itself.
pub fn with_page(api: Router, dir: &Path) -> std::io::Result<Router> {
    let index = dir.join("index.html");
    if !index.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no index.html: build it with pnpm run build in ui/"));
    }
    let files = ServeDir::new(dir).fallback(ServeFile::new(index));
    let set = |name: HeaderName, value: &'static str| SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value));
    let page = api
        .fallback_service(files)
        .layer(set(header::CONTENT_SECURITY_POLICY, POLICY))
        .layer(set(header::REFERRER_POLICY, "no-referrer"))
        .layer(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(set(header::CACHE_CONTROL, "no-store"))
        .layer(middleware::from_fn(compress_and_cache));
    // After the page's layers, on this exact path alone: its own headers, on every method's answer.
    let shell: MethodRouter = get(|| async { Html(SHELL) })
        .layer::<_, Infallible>(set(header::CONTENT_SECURITY_POLICY, FRAME_POLICY))
        .layer::<_, Infallible>(set(header::REFERRER_POLICY, "no-referrer"))
        .layer::<_, Infallible>(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer::<_, Infallible>(set(header::CACHE_CONTROL, "no-store"));
    Ok(page.route("/frame/html", shell))
}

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
use std::path::Path;

use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::Html;
use axum::routing::{MethodRouter, get};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
const FRAME_POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";

/// The `html` panel's shell: it needs no token and holds no data.
const SHELL: &str = include_str!("frame.html");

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
        .layer(set(header::CACHE_CONTROL, "no-store"));
    // After the page's layers, on this exact path alone: its own headers, on every method's answer.
    let shell: MethodRouter = get(|| async { Html(SHELL) })
        .layer::<_, Infallible>(set(header::CONTENT_SECURITY_POLICY, FRAME_POLICY))
        .layer::<_, Infallible>(set(header::REFERRER_POLICY, "no-referrer"))
        .layer::<_, Infallible>(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer::<_, Infallible>(set(header::CACHE_CONTROL, "no-store"));
    Ok(page.route("/frame/html", shell))
}

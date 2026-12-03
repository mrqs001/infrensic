//! What the generator would make of a project, read only: `GET /v1/projects/{name}/generated`.
//!
//! `GET /v1/projects/{name}/generated?from&to&k` answers `{ project_version, k, from, to,
//! evidence, document }`: the evidence `generate::read::evidence` reads over the window, and the
//! document `generate::write::landing` makes of it, or `null`. It writes nothing.
//!
//! **The window** is `from` and `to` when both are given: so a held hour is read as it was. With
//! neither, it is the hour before `/v1/now?project=`'s V. K is the one given, else the one
//! `/v1/now` gives; either way never past the end of the published log. A K is given only with
//! `from` and `to`: alone it would be read with today's V, a window it was never held with.
//!
//! The document is made with no kept landing: what the generator would write for this project
//! first. Whose landing it is, and the union with the generator's own, are `POST …/generate`'s
//! (`api_projects.rs`).

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};

use crate::api::{Api, NO_TOKEN, allowed, refuse};
use crate::store::{Registry, Store};

/// The window read when none is given: the hour before V.
pub const HOUR_NS: u64 = 3_600 * 1_000_000_000;

pub(crate) fn routes<S: Store + Registry>() -> Router<Arc<Api<S>>> {
    Router::new().route("/v1/projects/{name}/generated", get(generated::<S>))
}

async fn generated<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    if !allowed(&headers, &api) {
        return refuse(StatusCode::UNAUTHORIZED, NO_TOKEN);
    }
    let asked = match asked(&raw) {
        Ok(a) => a,
        Err(r) => return r,
    };
    // The project as it is now: one that is not there is said so, and nothing is read.
    let (version, project) = match crate::api_projects::project_at(&api, &name, None).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let (from, to, k) = match window(&api, &name, &headers, asked).await {
        Ok(w) => w,
        Err(r) => return r,
    };
    let evidence = crate::generate::read::evidence(&api, &headers, None, &name, from, to, k).await;
    // The document is of the version the evidence was read by.
    let project = if evidence.project_version == version || evidence.project_version == 0 {
        project
    } else {
        match crate::api_projects::project_at(&api, &name, Some(evidence.project_version)).await {
            Ok((_, p)) => p,
            Err(r) => return *r,
        }
    };
    let document = crate::generate::write::landing(&evidence, &project, None);
    Json(json!({ "project_version": evidence.project_version, "k": evidence.k, "from": from, "to": to, "evidence": evidence, "document": document })).into_response()
}

/// The window a generator's route is asked for, as given: `from` and `to` together or neither,
/// and `k`. Checked before anything is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) from: Option<u64>,
    pub(crate) to: Option<u64>,
    pub(crate) k: Option<u64>,
}

/// The window a query asks for, or the answer that refuses it: these routes take `from`, `to`
/// and `k` and nothing else.
pub(crate) fn asked(raw: &Option<String>) -> Result<Asked, Response> {
    asked_with(raw, &[])
}

/// The same, on a route that takes `more` keys besides, which its handler reads.
pub(crate) fn asked_with(raw: &Option<String>, more: &[&str]) -> Result<Asked, Response> {
    let q = crate::api::pairs(raw);
    let number = |key: &str| crate::api_projects::number_of(&q, key);
    let (from, to, k) = match (number("from"), number("to"), number("k")) {
        (Ok(from), Ok(to), Ok(k)) => (from, to, k),
        (Err(r), ..) | (_, Err(r), _) | (.., Err(r)) => return Err(r),
    };
    if let Some(key) = q.iter().map(|(k, _)| k.as_str()).find(|k| !["from", "to", "k"].contains(k) && !more.contains(k)) {
        let taken: Vec<&str> = ["from", "to", "k"].into_iter().chain(more.iter().copied()).collect();
        let (last, rest) = taken.split_last().unwrap_or((&"k", &[]));
        return Err(refuse(StatusCode::BAD_REQUEST, &format!("this route takes {} and {last}, not {key}", rest.join(", "))));
    }
    match (from, to) {
        (Some(from), Some(to)) if to < from => Err(refuse(StatusCode::BAD_REQUEST, "to is not before from: give a window, in nanoseconds since 1970")),
        (Some(from), Some(to)) if to - from < 1_000_000_000 => Err(refuse(StatusCode::BAD_REQUEST, "the window is at least a second long")),
        // A K held alone would be read with today's V: a held reading names its window too.
        (None, None) if k.is_some() => Err(refuse(StatusCode::BAD_REQUEST, "give from and to with k: a held K is read over the window it was held with, and today's V is not that")),
        (Some(_), Some(_)) | (None, None) => Ok(Asked { from, to, k }),
        _ => Err(refuse(StatusCode::BAD_REQUEST, "give from and to together, or neither for the hour before V")),
    }
}

/// The window and K a reading is made over: as asked, with what is not asked taken from
/// `/v1/now?project=`'s V and K, by the project's hosts or by telemetry's clock, as a following
/// page has them.
pub(crate) async fn window<S: Store + Registry>(api: &Arc<Api<S>>, name: &str, headers: &HeaderMap, asked: Asked) -> Result<(u64, u64, u64), Response> {
    let clock = || async {
        let response = crate::api::now::<S>(State(api.clone()), headers.clone(), RawQuery(Some(format!("project={}", encoded(name))))).await;
        if response.status() != StatusCode::OK {
            return Err(response);
        }
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap_or_default();
        let now: Value = serde_json::from_slice(&body).unwrap_or_default();
        match (now["v"].as_u64(), now["k"].as_u64()) {
            (Some(v), Some(k)) => Ok((v, k)),
            _ => Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "the clock gave no V or K")),
        }
    };
    match (asked.from, asked.to, asked.k) {
        (Some(from), Some(to), Some(k)) => Ok((from, to, k)),
        (Some(from), Some(to), None) => clock().await.map(|(_, k)| (from, to, k)),
        (None, None, None) => clock().await.map(|(v, k)| (v.saturating_sub(HOUR_NS), v, k)),
        _ => Err(refuse(StatusCode::BAD_REQUEST, "give from and to together, or neither for the hour before V")),
    }
}

fn encoded(name: &str) -> String {
    form_urlencoded::byte_serialize(name.as_bytes()).collect()
}

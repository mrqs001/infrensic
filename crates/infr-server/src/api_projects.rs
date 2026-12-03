//! Projects and their dashboards, kept by version: `/v1/projects`.
//!
//! A project is made with `PUT` and `If-None-Match: *`, with its starter dashboard when its
//! landing names none. It is changed with `PUT` and `If-Match: "N"`, N the version it was read
//! at; a change from another version is refused with the current one. Each version is the text
//! sent, read back byte for byte, and any version can be restored as a new one: made from the
//! version its `If-Match` names, as a change is, and refused with a change's 428 when it names
//! none. A dashboard's restore answers what undoes it: restoring the version it was made on, or,
//! when that was its removal, removing the new one. A document is checked by the schema version
//! it names before anything is kept, and the name in the address is the document's.
//!
//! A dashboard is checked against its project's current version, and stored only while the
//! project is still at it: when the project moved meanwhile, it is checked again, three times at
//! most. A dashboard saved before its project changed is kept as it is, and the check route says
//! which of its references no longer resolve. Removing is a version marked removed; the landing
//! is never removed.
//!
//! A project's ingest tokens are made, rotated and revoked here, each step bound to its sender:
//! a token is shown once, when it is made, and never listed. A project is ready once it has a
//! live token.
//!
//! **The generator's landing**. A project's landing is the generator's while its
//! current version's author is `infrensic`: the starter made with the project, and every version
//! the generator wrote. A version by anyone else, a restore included, makes it the owner's for
//! good: the generator writes only on a version of its own, so once the head is another's it never
//! is the generator's again. Every write it makes names the version it examined in `If-Match`,
//! so an edit that lands meanwhile wins, and the generator writes nothing.
//! - **At creation,** once the project and its starter are stored, the generator reads the hour
//!   before V at the K of creation and writes on the starter, within `AT_CREATION` of its start
//!   whatever becomes of the request: the 201 answer says what it came to, and a `POST` asked no
//!   window soon after is given the same. Nothing it does fails the creation.
//! - **`POST /v1/projects/{name}/generate[?from&to&k]`** runs it again, with no timer: the
//!   evidence read over the window, and the union of the landing with what it makes possible.
//!   One run for each project at a time; a run asked the same within `RUN_AGAIN_AFTER` of the
//!   last, while the project and its landing are where that one left them, gives its answer,
//!   with `made_by_this_call: false`: the write is the other call's. Given `project_version`,
//!   `landing` or `landing_version`, a held address's, it writes only when they are what it
//!   examines, and else is the 409 with what is current.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde_json::{Value, json};

use crate::api::{Api, Early, check, early, not_now, not_now_early, not_taken, number, one, pairs, refuse, text_of};
use crate::projects::Project;
use crate::schema::Problem;
use crate::store::{Base, Change, DocKey, DocKind, Guard, Head, HeadInfo, Put, Registry, Store, VersionMeta};

/// Who a change through the API's token is by.
pub const AUTHOR_OWNER: &str = "owner";
/// Who what the server makes itself is by.
pub const AUTHOR_SERVER: &str = crate::store::STARTER_AUTHOR;

/// Lists are paged, 100 by default and 500 at most; histories 50 by default and 200 at most.
const LIST_LIMIT: (usize, usize) = (100, 500);
const HISTORY_LIMIT: (usize, usize) = (50, 200);

pub(crate) fn routes<S: Store + Registry>() -> Router<Arc<Api<S>>> {
    Router::new()
        .route("/v1/projects", get(list::<S>))
        .route("/v1/projects/{name}", get(read::<S>).put(change::<S>))
        .route("/v1/projects/{name}/versions", get(versions::<S>))
        .route("/v1/projects/{name}/versions/{n}/restore", post(restore::<S>))
        .route("/v1/projects/{name}/dashboards", get(dashboards::<S>))
        .route("/v1/projects/{name}/dashboards/{slug}", get(dashboard::<S>).put(save::<S>).delete(remove::<S>))
        .route("/v1/projects/{name}/dashboards/{slug}/versions", get(dashboard_versions::<S>))
        .route("/v1/projects/{name}/dashboards/{slug}/versions/{n}/restore", post(dashboard_restore::<S>))
        .route("/v1/projects/{name}/state", get(state::<S>))
        .route("/v1/projects/{name}/generate", post(generate::<S>))
        .route("/v1/projects/{name}/tokens", get(tokens::<S>).post(make_token::<S>))
        .route("/v1/projects/{name}/tokens/{token}", delete(revoke_token::<S>))
        .route("/v1/projects/{name}/tokens/{token}/rotate", post(rotate_token::<S>))
}

fn now_ns() -> u64 {
    crate::otlp_http::now_ns()
}

/// The version a change names: `If-None-Match: *` to make a document, `If-Match: "N"` to change
/// version N.
pub(crate) fn base_of(headers: &HeaderMap) -> Result<Base, Response> {
    let text = |name: header::HeaderName| headers.get(name).map(|v| v.to_str().unwrap_or("").trim().to_string());
    match (text(header::IF_MATCH), text(header::IF_NONE_MATCH)) {
        (Some(_), Some(_)) => Err(refuse(StatusCode::BAD_REQUEST, "give If-Match or If-None-Match, not both")),
        (None, Some(star)) if star == "*" => Ok(Base::New),
        (None, Some(other)) => Err(refuse(StatusCode::BAD_REQUEST, &format!("If-None-Match takes *, to make a document that is not there, not {}", quoted(&other)))),
        (Some(tag), None) => match tag.strip_prefix('"').and_then(|t| t.strip_suffix('"')).and_then(|n| n.parse::<u64>().ok()) {
            Some(n) => Ok(Base::At(n)),
            None => Err(refuse(StatusCode::BAD_REQUEST, &format!("If-Match takes the version a change was made from, in quotes, such as \"3\", not {}", quoted(&tag)))),
        },
        (None, None) => Err(refuse(StatusCode::PRECONDITION_REQUIRED, "a change names the version it was made from: send If-Match: \"N\", N the version it was read at (its ETag), or If-None-Match: * to make it")),
    }
}

/// A header's value as a refusal quotes it: at most 60 characters.
fn quoted(text: &str) -> String {
    let cut: String = text.chars().take(60).collect();
    if cut.len() < text.len() { format!("{cut:?}…") } else { format!("{cut:?}") }
}

/// Text a refusal repeats, as it is when it is short and cut to 60 characters when it is not.
fn short(text: &str) -> String {
    if text.chars().count() <= crate::schema::MAX_QUOTE { text.to_string() } else { format!("{}…", text.chars().take(crate::schema::MAX_QUOTE - 1).collect::<String>()) }
}

/// A version's text as it was sent, with its version as the `ETag`.
pub(crate) fn document(version: u64, text: String) -> Response {
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json".to_string()), (header::ETAG, format!("\"{version}\""))], text).into_response()
}

fn with_etag(status: StatusCode, version: u64, body: Value) -> Response {
    (status, [(header::ETAG, format!("\"{version}\""))], Json(body)).into_response()
}

fn refuse_with(status: StatusCode, why: &str, more: Value) -> Response {
    let mut body = json!({ "error": why });
    if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
        body.extend(more.clone());
    }
    (status, Json(body)).into_response()
}

/// What a document is called in a refusal: `the project standin`, `the dashboard overview`.
pub(crate) struct Named<'a> {
    pub what: &'a str,
    pub name: &'a str,
    /// What is said when it is not there.
    pub missing: String,
}

/// The answer to a write, as each route gives it. A refused dashboard's `ProjectMoved` is the
/// route's to try again, and is answered here only as a conflict.
pub(crate) fn put_answer(put: Put, base: Base, named: &Named, made: Value) -> Response {
    let Named { what, name, .. } = named;
    match put {
        Put::Stored(meta) if base == Base::New => {
            let mut body = json!({ "version": meta.version });
            if let (Some(body), Some(made)) = (body.as_object_mut(), made.as_object()) {
                body.extend(made.clone());
            }
            with_etag(StatusCode::CREATED, meta.version, body)
        }
        Put::Stored(meta) if meta.removed => with_etag(StatusCode::OK, meta.version, json!({ "version": meta.version, "removed": true })),
        Put::Stored(meta) => with_etag(StatusCode::OK, meta.version, json!({ "version": meta.version })),
        Put::Unchanged(meta) => with_etag(StatusCode::OK, meta.version, json!({ "version": meta.version, "unchanged": true })),
        Put::Stale { current } => {
            let from = match base {
                Base::At(n) => n,
                Base::New => 0,
            };
            refuse_with(StatusCode::PRECONDITION_FAILED, &format!("the {what} {name} is at version {current}, not {from}: read it again, and make the change on version {current}"), json!({ "current": current }))
        }
        Put::Exists { current } => refuse_with(StatusCode::PRECONDITION_FAILED, &format!("the {what} {name} is there already, at version {current}: change it with If-Match: \"{current}\""), json!({ "current": current })),
        Put::Missing => refuse(StatusCode::NOT_FOUND, &named.missing),
        Put::Removed { at } => refuse(StatusCode::NOT_FOUND, &format!("the {what} {name} was removed at version {at}")),
        Put::ProjectMoved { current } => refuse_with(StatusCode::CONFLICT, "the project kept changing: send it again", json!({ "project_version": current })),
        Put::NoLanding { slug } => refuse(StatusCode::CONFLICT, &format!("the landing {slug} is no live dashboard of the project {name}: make it first, or name another")),
        Put::IsLanding => refuse(StatusCode::CONFLICT, &format!("the {what} {name} is the project's landing, which is never removed: name another landing first")),
        Put::Busy => (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "5")], Json(json!({ "error": "too many changes at once: send it again" }))).into_response(),
    }
}

/// `limit`, within its bounds, and its default.
pub(crate) fn limit_of(pairs: &[(String, String)], (default, most): (usize, usize)) -> Result<usize, Response> {
    match one(pairs, "limit") {
        None => Ok(default),
        Some(text) => text.parse::<usize>().ok().filter(|n| (1..=most).contains(n)).ok_or_else(|| refuse(StatusCode::BAD_REQUEST, &format!("limit takes a whole number from 1 to {most}, not {}", quoted(text)))),
    }
}

/// A whole number of a query, or the answer that refuses it.
pub(crate) fn number_of(pairs: &[(String, String)], key: &str) -> Result<Option<u64>, Response> {
    number(&one(pairs, key).map(str::to_string), key).map_err(|e| *e)
}

/// A version's meta as lists and histories give it.
pub(crate) fn meta_json(meta: &VersionMeta) -> Value {
    json!({ "version": meta.version, "author": meta.author, "note": meta.note, "at_ns": meta.at_ns, "bytes": meta.bytes, "removed": meta.removed })
}

fn missing_project(name: &str) -> String {
    format!("no project named {name}")
}

/// The project a text is, as a `PUT` of `/v1/projects/{name}` would keep it.
fn checked<S>(api: &Api<S>, name: &str, text: &str) -> Result<Project, Response> {
    match api.schemas.check_project(text) {
        Err(problems) => Err(not_taken("project", problems)),
        Ok(p) if p.name != name => Err(not_taken("project", vec![Problem { at: "/name".into(), why: format!("the address names the project {}, and the document names it {}: they are the same", short(name), p.name) }])),
        Ok(p) => title_kept("project", &p.title).map(|()| p),
    }
}

/// A title as its head keeps it, in a column of text: JSON can say a NUL character, as
/// `\u0000`, and the database keeps none. Refused at its pointer, rather than failing the write.
fn title_kept(what: &str, title: &str) -> Result<(), Response> {
    if title.contains('\0') {
        return Err(not_taken(what, vec![Problem { at: "/title".into(), why: "a title holds no NUL character (\\u0000)".into() }]));
    }
    Ok(())
}

/// The note a change is kept with: none, or text with no NUL character, which the database keeps none of.
pub(crate) fn note_of(raw: &Option<String>) -> Result<String, Response> {
    let note = one(&pairs(raw), "note").unwrap_or_default().to_string();
    if note.contains('\0') {
        return Err(refuse(StatusCode::BAD_REQUEST, "a note holds no NUL character (%00)"));
    }
    Ok(note)
}

fn head_info(project: &Project) -> HeadInfo {
    HeadInfo { title: project.title.clone(), landing: Some(project.landing.clone()), count: project.parts.len() as u32 }
}

/// A project at a version, or at its current one: the version, and what its document says.
pub(crate) async fn project_at<S: Store + Registry>(api: &Api<S>, name: &str, version: Option<u64>) -> Result<(u64, Project), Early> {
    let key = DocKey::project(name);
    let version = match version {
        Some(v) => v,
        None => match api.store.doc_head(&api.tenant, &key).await.map_err(not_now_early)? {
            Head::Live(meta, _) | Head::Removed(meta) => meta.version,
            Head::Missing => return Err(early(refuse(StatusCode::NOT_FOUND, &missing_project(name)))),
        },
    };
    let Some(kept) = api.store.doc_get(&api.tenant, &key, version).await.map_err(not_now_early)? else {
        let head = api.store.doc_head(&api.tenant, &key).await.map_err(not_now_early)?;
        let why = if head == Head::Missing { missing_project(name) } else { format!("the project {name} has no version {version}") };
        return Err(early(refuse(StatusCode::NOT_FOUND, &why)));
    };
    // It was checked when it was kept, by the version it names, which this server still reads.
    match api.schemas.check_project(&kept.text) {
        Ok(project) => Ok((version, project)),
        Err(problems) => {
            eprintln!("infr-server: version {version} of the project {name} is not read: {problems:?}");
            Err(early(refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("version {version} of the project {name} is not read by this server"))))
        }
    }
}

async fn list<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = crate::api::of_no_project(&raw) {
        return r;
    }
    let q = pairs(&raw);
    let limit = match limit_of(&q, LIST_LIMIT) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let mut heads = match api.store.doc_list(&api.tenant, DocKind::Project, None, one(&q, "after"), limit + 1).await {
        Ok(h) => h,
        Err(e) => return not_now(e),
    };
    let more = heads.len() > limit;
    heads.truncate(limit);
    let next = if more { heads.last().map(|(k, _, _)| Value::String(k.project.clone())) } else { None };
    let projects: Vec<Value> = heads.iter().map(|(k, meta, info)| json!({ "name": k.project, "title": info.title, "version": meta.version, "author": meta.author, "note": meta.note, "at_ns": meta.at_ns, "parts": info.count, "landing": info.landing })).collect();
    Json(json!({ "projects": projects, "next": next })).into_response()
}

async fn read<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let version = match number_of(&pairs(&raw), "version") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let key = DocKey::project(&name);
    let version = match version {
        Some(v) => v,
        None => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Live(meta, _) | Head::Removed(meta)) => meta.version,
            Ok(Head::Missing) => return refuse(StatusCode::NOT_FOUND, &missing_project(&name)),
            Err(e) => return not_now(e),
        },
    };
    match api.store.doc_get(&api.tenant, &key, version).await {
        Ok(Some(kept)) => document(version, kept.text),
        Ok(None) => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Missing) => refuse(StatusCode::NOT_FOUND, &missing_project(&name)),
            Ok(_) => refuse(StatusCode::NOT_FOUND, &format!("the project {name} has no version {version}")),
            Err(e) => not_now(e),
        },
        Err(e) => not_now(e),
    }
}

async fn change<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    check!(api, headers);
    let base = match base_of(&headers) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = match text_of(&body) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let project = match checked(&api, &name, text) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let note = match note_of(&raw) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note, at_ns: now_ns() };
    let named = Named { what: "project", name: &name, missing: missing_project(&name) };
    let info = head_info(&project);
    match base {
        // Made with its starter, the landing's, in the same step: a project always has its landing.
        Base::New => {
            let starter = HeadInfo { title: project.title.clone(), landing: None, count: 0 };
            match api.store.doc_make_project(&api.tenant, &name, text, &info, Some((&project.landing, &starter)), &change).await {
                // Then the generator, on the starter: what it came to is said, and never fails the creation.
                Ok(put @ Put::Stored(_)) => {
                    let generated = at_creation(&api, &name, &headers).await;
                    put_answer(put, base, &named, json!({ "starter": project.landing, "generated": generated }))
                }
                Ok(put) => put_answer(put, base, &named, json!({ "starter": project.landing })),
                Err(e) => not_now(e),
            }
        }
        Base::At(_) => put_project(&api, &name, base, text, &project, &change, &named).await,
    }
}

/// A project's change, while its landing is a live dashboard.
async fn put_project<S: Store + Registry>(api: &Api<S>, name: &str, base: Base, text: &str, project: &Project, change: &Change, named: &Named<'_>) -> Response {
    let guard = Guard { project_version: None, landing: Some(project.landing.clone()) };
    match api.store.doc_put(&api.tenant, &DocKey::project(name), base, text, &head_info(project), &guard, change).await {
        Ok(put) => put_answer(put, base, named, Value::Null),
        Err(e) => not_now(e),
    }
}

/// `before` and `limit` of a history, and the page of it they give.
pub(crate) async fn history<S: Store + Registry>(api: &Api<S>, key: &DocKey, raw: &Option<String>, missing: &str) -> Response {
    let q = pairs(raw);
    let (before, limit) = match (number_of(&q, "before"), limit_of(&q, HISTORY_LIMIT)) {
        (Ok(b), Ok(l)) => (b, l),
        (Err(r), _) | (_, Err(r)) => return r,
    };
    match api.store.doc_head(&api.tenant, key).await {
        Ok(Head::Missing) => return refuse(StatusCode::NOT_FOUND, missing),
        Ok(_) => {}
        Err(e) => return not_now(e),
    }
    let mut versions = match api.store.doc_versions(&api.tenant, key, before, limit + 1).await {
        Ok(v) => v,
        Err(e) => return not_now(e),
    };
    let more = versions.len() > limit;
    versions.truncate(limit);
    let next = if more { versions.last().map(|m| json!(m.version)) } else { None };
    let mut answer = json!({ "project": key.project, "versions": versions.iter().map(meta_json).collect::<Vec<_>>(), "next": next });
    if key.kind == DocKind::Dashboard {
        answer["dashboard"] = json!(key.slug);
    }
    Json(answer).into_response()
}

async fn versions<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    history(&api, &DocKey::project(&name), &raw, &missing_project(&name)).await
}

/// The version a restore names, as a whole number.
pub(crate) fn version_in_path(text: &str) -> Result<u64, Response> {
    text.parse::<u64>().map_err(|_| refuse(StatusCode::BAD_REQUEST, &format!("a version is a whole number, not {}", quoted(text))))
}

/// The version a restore is made from: the caller's `If-Match`, which the write is stored only
/// while it holds. A restore is a change: with no precondition it is the 428 a change gets, and
/// it never takes the current version for the caller's.
fn restore_base(headers: &HeaderMap) -> Result<u64, Response> {
    match base_of(headers)? {
        Base::At(n) => Ok(n),
        Base::New => Err(refuse(StatusCode::BAD_REQUEST, "a restore makes a new version of a document that is there: send If-Match: \"N\", N the version it was read at")),
    }
}

async fn restore<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, n)): Path<(String, String)>, headers: HeaderMap) -> Response {
    check!(api, headers);
    let n = match version_in_path(&n) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let key = DocKey::project(&name);
    match api.store.doc_head(&api.tenant, &key).await {
        Ok(Head::Live(..) | Head::Removed(..)) => {}
        Ok(Head::Missing) => return refuse(StatusCode::NOT_FOUND, &missing_project(&name)),
        Err(e) => return not_now(e),
    }
    let kept = match api.store.doc_get(&api.tenant, &key, n).await {
        Ok(Some(kept)) => kept,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, &format!("the project {name} has no version {n}")),
        Err(e) => return not_now(e),
    };
    let base = match restore_base(&headers) {
        Ok(b) => Base::At(b),
        Err(r) => return r,
    };
    // Checked as a `PUT` is: what the server reads now.
    let project = match checked(&api, &name, &kept.text) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note: format!("restored from version {n}"), at_ns: now_ns() };
    put_project(&api, &name, base, &kept.text, &project, &change, &Named { what: "project", name: &name, missing: missing_project(&name) }).await
}

// ---- Dashboards: `/v1/projects/{name}/dashboards`. ----

/// How many times a dashboard is checked again when its project moved while it was checked.
const TRIES: usize = 3;

/// A slug, as names and ids are.
fn slug_ok(slug: &str) -> bool {
    let b = slug.as_bytes();
    (1..=63).contains(&b.len()) && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// What is said of a dashboard that is not there: its project may not be either.
async fn dashboard_missing<S: Store + Registry>(api: &Api<S>, name: &str, slug: &str) -> Response {
    match api.store.doc_head(&api.tenant, &DocKey::project(name)).await {
        Ok(Head::Missing) => refuse(StatusCode::NOT_FOUND, &missing_project(name)),
        Ok(_) => refuse(StatusCode::NOT_FOUND, &format!("no dashboard {slug} in the project {name}")),
        Err(e) => not_now(e),
    }
}

async fn dashboards<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let limit = match limit_of(&q, LIST_LIMIT) {
        Ok(n) => n,
        Err(r) => return r,
    };
    // The landing and the list read at one moment: the landing a list names is among them.
    let (landing, mut heads) = match api.store.doc_dashboards(&api.tenant, &name, one(&q, "after"), limit + 1).await {
        Ok(Some(page)) => (page.info.landing, page.dashboards),
        Ok(None) => return refuse(StatusCode::NOT_FOUND, &missing_project(&name)),
        Err(e) => return not_now(e),
    };
    let more = heads.len() > limit;
    heads.truncate(limit);
    let next = if more { heads.last().map(|(k, _, _)| Value::String(k.slug.clone())) } else { None };
    let listed: Vec<Value> = heads.iter().map(|(k, meta, info)| json!({ "slug": k.slug, "title": info.title, "version": meta.version, "author": meta.author, "note": meta.note, "at_ns": meta.at_ns, "panels": info.count })).collect();
    Json(json!({ "project": name, "landing": landing, "dashboards": listed, "next": next })).into_response()
}

async fn dashboard<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, slug)): Path<(String, String)>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let version = match number_of(&pairs(&raw), "version") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let key = DocKey::dashboard(&name, &slug);
    let version = match version {
        Some(v) => v,
        None => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Live(meta, _)) => meta.version,
            Ok(Head::Removed(meta)) => return refuse(StatusCode::NOT_FOUND, &format!("the dashboard {slug} was removed at version {}", meta.version)),
            Ok(Head::Missing) => return dashboard_missing(&api, &name, &slug).await,
            Err(e) => return not_now(e),
        },
    };
    match api.store.doc_get(&api.tenant, &key, version).await {
        Ok(Some(kept)) if kept.meta.removed => refuse(StatusCode::NOT_FOUND, &format!("the dashboard {slug} was removed at version {version}")),
        Ok(Some(kept)) => document(version, kept.text),
        Ok(None) => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Missing) => dashboard_missing(&api, &name, &slug).await,
            Ok(_) => refuse(StatusCode::NOT_FOUND, &format!("the dashboard {slug} has no version {version}")),
            Err(e) => not_now(e),
        },
        Err(e) => not_now(e),
    }
}

/// A dashboard's head values, from its checked document.
fn dashboard_info(doc: &Value) -> HeadInfo {
    HeadInfo { title: doc["title"].as_str().unwrap_or_default().to_string(), landing: None, count: doc["panels"].as_array().map_or(0, Vec::len) as u32 }
}

/// Checks a dashboard against its project's current version, and stores it while the project is
/// still at that version: checked again when it moved, `TRIES` times at most.
async fn save_checked<S: Store + Registry>(api: &Api<S>, name: &str, slug: &str, base: Base, text: &str, change: &Change) -> Response {
    match save_put(api, name, slug, base, text, change).await {
        Ok(put) => put_answer(put, base, &dashboard_named(name, slug), Value::Null),
        Err(r) => r,
    }
}

fn dashboard_named<'a>(name: &str, slug: &'a str) -> Named<'a> {
    Named { what: "dashboard", name: slug, missing: format!("no dashboard {slug} in the project {name}") }
}

/// What the store did with a dashboard checked and saved as `save_checked` does, or the answer
/// that refused it before.
async fn save_put<S: Store + Registry>(api: &Api<S>, name: &str, slug: &str, base: Base, text: &str, change: &Change) -> Result<Put, Response> {
    let key = DocKey::dashboard(name, slug);
    for _ in 0..TRIES {
        let (version, project) = project_at(api, name, None).await.map_err(|r| *r)?;
        let doc = api.schemas.check_dashboard(text, Some(&project)).map_err(|problems| not_taken("dashboard", problems))?;
        title_kept("dashboard", &dashboard_info(&doc).title)?;
        let guard = Guard { project_version: Some(version), landing: None };
        match api.store.doc_put(&api.tenant, &key, base, text, &dashboard_info(&doc), &guard, change).await {
            Ok(Put::ProjectMoved { .. }) => continue,
            Ok(put) => return Ok(put),
            Err(e) => return Err(not_now(e)),
        }
    }
    Err(refuse(StatusCode::CONFLICT, "the project kept changing: send it again"))
}

async fn save<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, slug)): Path<(String, String)>, headers: HeaderMap, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    check!(api, headers);
    if !slug_ok(&slug) {
        return refuse(StatusCode::BAD_REQUEST, &format!("a dashboard's slug is 1 to 63 lowercase letters, digits and hyphens, the first a letter or a digit, not {}", quoted(&slug)));
    }
    let base = match base_of(&headers) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = match text_of(&body) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let note = match note_of(&raw) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note, at_ns: now_ns() };
    save_checked(&api, &name, &slug, base, text, &change).await
}

async fn remove<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, slug)): Path<(String, String)>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let base = match base_of(&headers) {
        Ok(Base::At(n)) => n,
        Ok(Base::New) => return refuse(StatusCode::BAD_REQUEST, "a removal names the version it was made from, with If-Match: \"N\""),
        Err(r) => return r,
    };
    let note = match note_of(&raw) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note, at_ns: now_ns() };
    match api.store.doc_remove(&api.tenant, &DocKey::dashboard(&name, &slug), base, &change).await {
        Ok(Put::Missing) => dashboard_missing(&api, &name, &slug).await,
        Ok(put) => put_answer(put, Base::At(base), &Named { what: "dashboard", name: &slug, missing: String::new() }, Value::Null),
        Err(e) => not_now(e),
    }
}

async fn dashboard_versions<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, slug)): Path<(String, String)>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let key = DocKey::dashboard(&name, &slug);
    match api.store.doc_head(&api.tenant, &key).await {
        Ok(Head::Missing) => dashboard_missing(&api, &name, &slug).await,
        Ok(_) => history(&api, &key, &raw, "").await,
        Err(e) => not_now(e),
    }
}

async fn dashboard_restore<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, slug, n)): Path<(String, String, String)>, headers: HeaderMap) -> Response {
    check!(api, headers);
    let n = match version_in_path(&n) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let key = DocKey::dashboard(&name, &slug);
    // A removed dashboard is restored too: it comes back live.
    let head = match api.store.doc_head(&api.tenant, &key).await {
        Ok(Head::Live(meta, _) | Head::Removed(meta)) => meta,
        Ok(Head::Missing) => return dashboard_missing(&api, &name, &slug).await,
        Err(e) => return not_now(e),
    };
    let kept = match api.store.doc_get(&api.tenant, &key, n).await {
        Ok(Some(kept)) if kept.meta.removed => return refuse(StatusCode::CONFLICT, &format!("version {n} of the dashboard {slug} is its removal, which has no text: restore a version before it")),
        Ok(Some(kept)) => kept,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, &format!("the dashboard {slug} has no version {n}")),
        Err(e) => return not_now(e),
    };
    let base = match restore_base(&headers) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note: format!("restored from version {n}"), at_ns: now_ns() };
    match save_put(&api, &name, &slug, Base::At(base), &kept.text, &change).await {
        // Stored only on `base`, the version before it. When that is a removal (a version never
        // changes, so the head read at `base` says), removing the new one undoes it: a removal has
        // no text to restore.
        Ok(Put::Stored(meta)) => {
            let path = format!("/v1/projects/{name}/dashboards/{slug}");
            let removed_before = match head.version == base {
                true => head.removed,
                false => matches!(api.store.doc_get(&api.tenant, &key, base).await, Ok(Some(k)) if k.meta.removed),
            };
            let undo = match removed_before {
                true => json!({ "method": "DELETE", "path": path, "if_match": meta.version }),
                false => json!({ "method": "POST", "path": format!("{path}/versions/{base}/restore"), "if_match": meta.version }),
            };
            with_etag(StatusCode::OK, meta.version, json!({ "version": meta.version, "undo": undo }))
        }
        Ok(put) => put_answer(put, Base::At(base), &dashboard_named(&name, &slug), Value::Null),
        Err(r) => r,
    }
}

// ---- A project's tokens, and whether it is ready: `/v1/projects/{name}/tokens`, `/state`. ----

/// The project's head, live, or the answer that it is not there.
async fn live_project<S: Store + Registry>(api: &Api<S>, name: &str) -> Result<(VersionMeta, HeadInfo), Response> {
    match api.store.doc_head(&api.tenant, &DocKey::project(name)).await {
        Ok(Head::Live(meta, info)) => Ok((meta, info)),
        Ok(_) => Err(refuse(StatusCode::NOT_FOUND, &missing_project(name))),
        Err(e) => Err(not_now(e)),
    }
}

/// A body of JSON, or the answer that refuses it, saying its shape.
fn body_of<T: serde::de::DeserializeOwned>(body: &Bytes, shape: &str) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|e| refuse(StatusCode::BAD_REQUEST, &format!("the body is {shape}: {}", read_words(&e))))
}

/// What the JSON reader says of a body, with each part of the body it quotes, between
/// backticks, cut to 60 characters, and the whole cut to 300.
fn read_words(e: &serde_json::Error) -> String {
    let said = e.to_string();
    let quoted: Vec<String> = said.split('`').enumerate().map(|(i, part)| if i % 2 == 1 { short(part) } else { part.to_string() }).collect();
    let words = quoted.join("`");
    if words.chars().count() <= crate::schema::MAX_WHY { words } else { format!("{}…", words.chars().take(crate::schema::MAX_WHY - 1).collect::<String>()) }
}

fn sender_id(text: &str) -> Result<infr_model::v2::Id128, Response> {
    match u128::from_str_radix(text, 16) {
        Ok(n) if text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(infr_model::v2::Id128(n)),
        _ => Err(refuse(StatusCode::BAD_REQUEST, &format!("a sender is its ID, 32 hexadecimal digits, not {}", quoted(text)))),
    }
}

fn scope_json(scope: &str) -> Value {
    if scope.is_empty() { Value::Null } else { json!(scope) }
}

async fn make_token<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    check!(api, headers);
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Asked {
        name: String,
        scope: Option<String>,
    }
    if let Err(r) = live_project(&api, &name).await {
        return r;
    }
    let asked: Asked = match body_of(&body, "{ \"name\": NAME, \"scope\": SCOPE }, the scope left out for none") {
        Ok(a) => a,
        Err(r) => return r,
    };
    let made = crate::store::Scope::parse(asked.scope.as_deref().unwrap_or_default()).and_then(|scope| crate::store::new_sender(&api.tenant, &asked.name, scope, Some(&name)));
    let (sender, token) = match made {
        Ok(m) => m,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, &why),
    };
    match api.store.ingest_token_make(&sender, &crate::pki::fingerprint(token.as_bytes())).await {
        Ok(crate::store::Made::Made) => (StatusCode::CREATED, Json(json!({ "token": token, "name": sender.name, "sender": sender.id.to_string(), "project": name, "scope": scope_json(&sender.scope) }))).into_response(),
        Ok(crate::store::Made::NameTaken { project }) => refuse(StatusCode::CONFLICT, &crate::store::name_taken(&sender.name, project.as_deref())),
        Err(e) => not_now(e),
    }
}

async fn rotate_token<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, token_name)): Path<(String, String)>, headers: HeaderMap, body: Bytes) -> Response {
    check!(api, headers);
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Asked {
        sender: String,
    }
    let asked: Asked = match body_of(&body, "{ \"sender\": ID }, the ID of the sender whose token it is") {
        Ok(a) => a,
        Err(r) => return r,
    };
    let sender = match sender_id(&asked.sender) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let token = match crate::store::new_token() {
        Ok(t) => t,
        Err(why) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("no token could be made: {why}")),
    };
    match api.store.ingest_token_rotate(&api.tenant, Some(&name), &token_name, sender, &crate::pki::fingerprint(token.as_bytes())).await {
        Ok(crate::store::Rotate::Rotated) => Json(json!({ "token": token, "name": token_name, "sender": sender.to_string(), "project": name })).into_response(),
        Ok(crate::store::Rotate::Missing) => refuse(StatusCode::NOT_FOUND, &format!("no live token named {token_name} in the project {name}")),
        Ok(crate::store::Rotate::OtherSender) => refuse(StatusCode::CONFLICT, &format!("the name {token_name} now belongs to another sender")),
        Err(e) => not_now(e),
    }
}

async fn revoke_token<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path((name, token_name)): Path<(String, String)>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let sender = match one(&q, "sender") {
        Some(text) => match sender_id(text) {
            Ok(s) => s,
            Err(r) => return r,
        },
        None => return refuse(StatusCode::BAD_REQUEST, "a revocation names the sender whose token it is: sender=ID"),
    };
    let last = match one(&q, "last") {
        None => false,
        Some("yes") => true,
        Some(other) => return refuse(StatusCode::BAD_REQUEST, &format!("last takes yes, not {}", quoted(other))),
    };
    match api.store.ingest_token_revoke(&api.tenant, Some(&name), &token_name, sender, last).await {
        Ok(crate::store::Revoke::Revoked) => Json(json!({ "revoked": true, "name": token_name, "sender": sender.to_string() })).into_response(),
        Ok(crate::store::Revoke::Missing) => refuse(StatusCode::NOT_FOUND, &format!("no live token named {token_name} in the project {name}")),
        Ok(crate::store::Revoke::OtherSender) => refuse(StatusCode::CONFLICT, &format!("the name {token_name} now belongs to another sender")),
        Ok(crate::store::Revoke::LastLive) => refuse(StatusCode::CONFLICT, &format!("the last live token of {name}: rotate it, or say last=yes")),
        Err(e) => not_now(e),
    }
}

/// A page of the project's senders that have, or had, a token, never a capture's: by name, the
/// live one first, after the sender `after`, `limit` at a time.
async fn tokens<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let limit = match limit_of(&q, LIST_LIMIT) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let after = match one(&q, "after").map(sender_id).transpose() {
        Ok(a) => a,
        Err(r) => return r,
    };
    if let Err(r) = live_project(&api, &name).await {
        return r;
    }
    let mut rows = match api.store.project_tokens(&api.tenant, &name, after, limit + 1).await {
        Ok(r) => r,
        Err(e) => return not_now(e),
    };
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(|r| Value::String(r.sender.id.to_string())) } else { None };
    let listed: Vec<Value> = rows.iter().map(|r| json!({ "name": r.sender.name, "sender": r.sender.id.to_string(), "scope": scope_json(&r.sender.scope), "live": !r.revoked })).collect();
    Json(json!({ "project": name, "tokens": listed, "next": next })).into_response()
}

async fn state<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    check!(api, headers);
    // The head, the counts and the landing's head, read at one moment.
    let read = match api.store.project_state(&api.tenant, &name).await {
        Ok(Some(read)) => read,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, &missing_project(&name)),
        Err(e) => return not_now(e),
    };
    // The starter, while the landing is the generator's: its current version is the one made
    // with the project, or one the generator wrote from evidence.
    let starter = match (&read.landing, &read.info.landing) {
        (Head::Live(m, _), Some(slug)) if generators(m) => json!({ "slug": slug, "version": m.version, "made": if m.note == crate::store::STARTER_NOTE { "with the project" } else { "from evidence" } }),
        _ => Value::Null,
    };
    let lacks: Vec<&str> = if read.live_tokens == 0 { vec!["a live token"] } else { Vec::new() };
    Json(json!({ "name": name, "version": read.meta.version, "landing": read.info.landing, "ready": lacks.is_empty(), "lacks": lacks, "tokens": read.live_tokens, "dashboards": read.dashboards, "starter": starter })).into_response()
}

// ---- The generator's landing: whose it is, at creation, and `POST …/generate`. ----

/// A run asked the same within this long of the last gives the last one's answer.
pub const RUN_AGAIN_AFTER: Duration = Duration::from_secs(60);
/// The longest a project's creation waits for the generator.
pub const AT_CREATION: Duration = Duration::from_secs(10);

/// Whether a version of a landing is the generator's own: the starter, or one it wrote. Any
/// other author's, a restore by the owner included, makes the landing the owner's.
fn generators(meta: &VersionMeta) -> bool {
    meta.author == AUTHOR_SERVER
}

/// The generator's runs, by project: one at a time for each, with the last one's answer.
#[derive(Default)]
pub(crate) struct Runs(std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Last>>>>>);

impl Runs {
    /// The project's turn, which a run holds from its first read to its answer.
    fn of(&self, project: &str) -> Arc<tokio::sync::Mutex<Option<Last>>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(project.to_string()).or_default().clone()
    }
}

/// A run's answer and where it left the project, given again to a run asked the same within
/// `RUN_AGAIN_AFTER` while the project and its landing are still there.
pub(crate) struct Last {
    asked: crate::api_generate::Asked,
    at: Instant,
    left: Left,
    ran: Ran,
}

/// The project's version, its landing, and the landing's version.
#[derive(Clone, Debug, PartialEq)]
struct Left {
    project_version: u64,
    slug: String,
    version: u64,
}

/// The window a run read, and the landing it was of.
#[derive(Clone, Debug)]
struct Window {
    slug: String,
    from: u64,
    to: u64,
    k: u64,
}

/// What a run of the generator came to.
#[derive(Clone, Debug)]
enum Ran {
    /// A new version of the landing, with this many panels, and what it left out, in words.
    Written { at: Window, version: u64, panels: usize, left_out: Vec<String> },
    /// What it would write is the landing as it is: nothing was written. What it left out, in words.
    Unchanged { at: Window, version: u64, left_out: Vec<String> },
    /// Nothing was written: the evidence was incomplete, or makes no panel.
    Nothing { at: Window, version: u64, why: String },
    /// The landing is the owner's, since this version.
    Owners { slug: String, since: u64, version: u64 },
    /// Another version was stored after the one examined: it wrote nothing.
    Raced { slug: String, examined: u64, current: u64 },
    /// The project changed while its evidence was read: it wrote nothing.
    Moved { current: u64 },
    /// No write permit in time.
    Busy,
    /// Refused before it could write, with the refusal's status and body.
    Refused { status: StatusCode, body: Value },
}

impl Ran {
    /// What it came to, in a sentence.
    fn words(&self, name: &str) -> String {
        match self {
            Ran::Written { version, .. } => format!("version {version} of the landing was written from what the project sent"),
            Ran::Unchanged { .. } => "what the project sent makes no panel the landing lacks: the landing is kept as it is".into(),
            Ran::Nothing { why, .. } => why.clone(),
            Ran::Owners { since, .. } => format!("the landing is the owner's since version {since}: the generator does not change it"),
            Ran::Raced { slug, examined, current } => format!("the landing {slug} moved from version {examined} to version {current} while the generator read what the project sent: an edit won the race, and the generator wrote nothing"),
            Ran::Moved { current } => format!("the project {name} changed to version {current} while its evidence was read: the generator wrote nothing, so send it again"),
            Ran::Busy => "too many changes at once: send it again".into(),
            Ran::Refused { status, body } => body["error"].as_str().map_or_else(|| format!("the server answered {status}"), str::to_string),
        }
    }

    /// `POST …/generate`'s answer. `ran_here`: whether this request's own run came to it, or it
    /// is another call's run given again; `made_by_this_call` is true only for a version this
    /// request's run wrote, so only that one is the caller's to undo.
    fn answer(&self, name: &str, ran_here: bool) -> Response {
        let made_here = ran_here && matches!(self, Ran::Written { .. });
        let window = |at: &Window| json!({ "landing": at.slug, "k": at.k, "from": at.from, "to": at.to, "made_by_this_call": made_here });
        let with = |mut body: Value, more: Value| {
            if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
                body.extend(more.clone());
            }
            body
        };
        // What a panel's 16 queries did not hold, said when there is any.
        let left = |body: Value, left_out: &[String]| if left_out.is_empty() { body } else { with(body, json!({ "left_out": left_out })) };
        match self {
            Ran::Written { at, version, panels, left_out } => with_etag(StatusCode::OK, *version, left(with(window(at), json!({ "version": version, "panels": panels, "made": "from evidence" })), left_out)),
            Ran::Unchanged { at, version, left_out } => with_etag(StatusCode::OK, *version, left(with(window(at), json!({ "version": version, "unchanged": true })), left_out)),
            Ran::Nothing { at, version, why } => with_etag(StatusCode::OK, *version, with(window(at), json!({ "version": version, "unchanged": true, "none": why }))),
            Ran::Owners { slug, since, version } => refuse_with(StatusCode::CONFLICT, &self.words(name), json!({ "landing": slug, "since": since, "current": version })),
            Ran::Raced { slug, current, .. } => refuse_with(StatusCode::PRECONDITION_FAILED, &self.words(name), json!({ "landing": slug, "current": current })),
            Ran::Moved { current } => refuse_with(StatusCode::CONFLICT, &self.words(name), json!({ "project_version": current })),
            Ran::Busy => (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "5")], Json(json!({ "error": self.words(name) }))).into_response(),
            Ran::Refused { status, body } => (*status, Json(body.clone())).into_response(),
        }
    }
}

/// A refusal as a run keeps it: its status and its body.
async fn refused(response: Response) -> Ran {
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_else(|| json!({ "error": format!("the server answered {status}") }));
    Ran::Refused { status, body }
}

/// The version since which a landing is the owner's: the first of those after the generator's
/// last, read back from the head. A landing the generator never wrote is the owner's since 1.
async fn owners_since<S: Store + Registry>(api: &Api<S>, key: &DocKey, head: &VersionMeta) -> Result<u64, Response> {
    let mut since = head.version;
    let mut before = head.version;
    loop {
        let page = api.store.doc_versions(&api.tenant, key, Some(before), HISTORY_LIMIT.1).await.map_err(not_now)?;
        for meta in &page {
            if generators(meta) {
                return Ok(since);
            }
            since = meta.version;
        }
        match page.last() {
            Some(meta) if page.len() == HISTORY_LIMIT.1 => before = meta.version,
            _ => return Ok(since),
        }
    }
}

/// What creation's run is of, read when the project was made: the starter's version, which it
/// writes on or not at all, and the window and K of that moment.
#[derive(Clone, Copy, Debug)]
struct AtCreation {
    starter: u64,
    from: u64,
    to: u64,
    k: u64,
}

/// One run: the landing's head examined, the evidence read over the window asked, and the union
/// written on the version examined, `If-Match` on it. With where it left the project, when its
/// answer may be given again. `made`: creation's run, whose head and window were read at creation.
async fn run_once<S: Store + Registry>(api: &Arc<Api<S>>, name: &str, headers: &HeaderMap, asked: crate::api_generate::Asked, made: Option<AtCreation>, expected: &Expected) -> (Ran, Option<Left>) {
    let (project_version, project) = match project_at(api, name, None).await {
        Ok(found) => found,
        Err(r) => return (refused(*r).await, None),
    };
    let slug = project.landing.clone();
    let key = DocKey::dashboard(name, &slug);
    let head = match api.store.doc_head(&api.tenant, &key).await {
        Ok(Head::Live(meta, _)) => meta,
        Ok(_) => return (refused(refuse(StatusCode::CONFLICT, &format!("the landing {slug} is no live dashboard of the project {name}"))).await, None),
        Err(e) => return (refused(not_now(e)).await, None),
    };
    // What a held address names is what is examined, or nothing is read: the write below is made
    // on this project version and this landing version alone, so they hold through its commit.
    if let Some(ran) = expected.refused(name, project_version, &slug, head.version) {
        return (ran, None);
    }
    let left = |version: u64| Some(Left { project_version, slug: slug.clone(), version });
    // The owner's: nothing is read.
    if !generators(&head) {
        return match owners_since(api, &key, &head).await {
            Ok(since) => (Ran::Owners { slug: slug.clone(), since, version: head.version }, left(head.version)),
            Err(r) => (refused(r).await, None),
        };
    }
    // Creation's run writes on the starter it was made with, or not at all.
    if let Some(m) = made.filter(|m| m.starter != head.version) {
        return (Ran::Raced { slug: slug.clone(), examined: m.starter, current: head.version }, None);
    }
    let kept = match api.store.doc_get(&api.tenant, &key, head.version).await {
        Ok(Some(kept)) => kept,
        Ok(None) => return (refused(refuse(StatusCode::NOT_FOUND, &format!("the dashboard {slug} has no version {}", head.version))).await, None),
        Err(e) => return (refused(not_now(e)).await, None),
    };
    let Ok(kept_doc) = serde_json::from_str::<Value>(&kept.text) else {
        return (refused(refuse(StatusCode::INTERNAL_SERVER_ERROR, &format!("version {} of the landing {slug} is not read by this server", head.version))).await, None);
    };
    let (from, to, k) = match made {
        Some(m) => (m.from, m.to, m.k),
        None => match crate::api_generate::window(api, name, headers, asked).await {
            Ok(w) => w,
            Err(r) => return (refused(r).await, None),
        },
    };
    let evidence = crate::generate::read::evidence(api, headers, Some(&kept_doc), name, from, to, k).await;
    let at = Window { slug: slug.clone(), from, to, k: evidence.k };
    if !evidence.complete {
        let why = format!("what the project sent could not all be read, and nothing is written from part of it: {}", evidence.said.join("; "));
        return (Ran::Nothing { at, version: head.version, why }, left(head.version));
    }
    if evidence.project_version != project_version {
        return (Ran::Moved { current: evidence.project_version }, None);
    }
    let (doc, left_out) = crate::generate::write::landing_and_words(&evidence, &project, Some(&kept_doc));
    let Some(doc) = doc else {
        let why = if evidence.unchecked.is_empty() {
            "nothing the project sent in the window read makes a panel: the landing is kept as it is".to_string()
        } else {
            format!("no checked panel has data to write: {}", evidence.unchecked_words().collect::<Vec<_>>().join("; "))
        };
        return (Ran::Nothing { at, version: head.version, why }, left(head.version));
    };
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n";
    if text == kept.text {
        return (Ran::Unchanged { at, version: head.version, left_out }, left(head.version));
    }
    // Checked as an owner's save is, against the version the evidence was read by.
    let checked = match api.schemas.check_dashboard(&text, Some(&project)) {
        Ok(checked) => checked,
        Err(problems) => {
            eprintln!("infr-server: the generator made a landing for {name} that the schema does not take: {problems:?}");
            return (refused(refuse(StatusCode::INTERNAL_SERVER_ERROR, "the generator made a landing the schema does not take: nothing is written")).await, None);
        }
    };
    let panels = checked["panels"].as_array().map_or(0, Vec::len);
    let range = doc["time"]["default"].as_str().unwrap_or("1h");
    let first = evidence.first_ns.unwrap_or(from).max(from);
    let range_note = if to.saturating_sub(first) > 86_400_000_000_000 {
        "The first data predates the longest preset, so the default shows the last 24h.".to_string()
    } else {
        format!("The default {range} is the shortest preset reaching the first data from the window end.")
    };
    let mut note = format!("{}. {range_note}", crate::store::generated_note(evidence.k));
    if let Some(why) = left_out.iter().find(|why| why.starts_with("No HTTP error panel")) {
        note.push(' ');
        note.push_str(why);
    }
    let change = Change { author: AUTHOR_SERVER.into(), note, at_ns: now_ns() };
    let guard = Guard { project_version: Some(project_version), landing: None };
    match api.store.doc_put(&api.tenant, &key, Base::At(head.version), &text, &dashboard_info(&checked), &guard, &change).await {
        Ok(Put::Stored(meta)) => (Ran::Written { at, version: meta.version, panels, left_out }, left(meta.version)),
        Ok(Put::Unchanged(meta)) => (Ran::Unchanged { at, version: meta.version, left_out }, left(meta.version)),
        Ok(Put::Stale { current }) => (Ran::Raced { slug, examined: head.version, current }, None),
        Ok(Put::ProjectMoved { current }) => (Ran::Moved { current }, None),
        Ok(Put::Busy) => (Ran::Busy, None),
        Ok(other) => (refused(put_answer(other, Base::At(head.version), &Named { what: "dashboard", name: &slug, missing: format!("no dashboard {slug} in the project {name}") }, Value::Null)).await, None),
        Err(e) => (refused(not_now(e)).await, None),
    }
}

/// Where the project and its landing are now, to compare with where the last run left them.
async fn left_now<S: Store + Registry>(api: &Api<S>, name: &str) -> Option<Left> {
    let (project_version, project) = project_at(api, name, None).await.ok()?;
    match api.store.doc_head(&api.tenant, &DocKey::dashboard(name, &project.landing)).await.ok()? {
        Head::Live(meta, _) => Some(Left { project_version, slug: project.landing, version: meta.version }),
        _ => None,
    }
}

/// What creation's run is of, read at once: the starter's version, and the hour before V at the
/// K of now. Or what stopped it, as a run's answer.
async fn creation_of<S: Store + Registry>(api: &Arc<Api<S>>, name: &str, headers: &HeaderMap) -> Result<AtCreation, Ran> {
    let (_, project) = match project_at(api, name, None).await {
        Ok(found) => found,
        Err(r) => return Err(refused(*r).await),
    };
    let starter = match api.store.doc_head(&api.tenant, &DocKey::dashboard(name, &project.landing)).await {
        Ok(Head::Live(meta, _)) => meta.version,
        Ok(_) => return Err(refused(refuse(StatusCode::CONFLICT, &format!("the landing {} is no live dashboard of the project {name}", project.landing))).await),
        Err(e) => return Err(refused(not_now(e)).await),
    };
    match crate::api_generate::window(api, name, headers, NO_WINDOW).await {
        Ok((from, to, k)) => Ok(AtCreation { starter, from, to, k }),
        Err(r) => Err(refused(r).await),
    }
}

/// A run asked no window: the hour before V, as the page asks it.
const NO_WINDOW: crate::api_generate::Asked = crate::api_generate::Asked { from: None, to: None, k: None };

/// The generator at a project's creation, on its starter, over the hour before V at the K of
/// creation: `{ version, panels }` when it wrote, else `{ none: why }`. It runs as a task of its
/// own, which reads the starter's version and the window at once, then waits for the project's
/// turn and runs, all within `AT_CREATION` of its start, however the request that made it ends.
/// Its answer is kept as a `POST …/generate` asked no window keeps its own, so the new board's
/// first call is given it. Nothing it does fails the creation.
async fn at_creation<S: Store + Registry>(api: &Arc<Api<S>>, name: &str, headers: &HeaderMap) -> Value {
    let (api, owned, headers) = (api.clone(), name.to_string(), headers.clone());
    // The generator asks the clock with the request's own headers: a named token is carried into its task.
    let task = tokio::spawn(crate::api_tokens::carried(async move {
        let run = async {
            let made = match creation_of(&api, &owned, &headers).await {
                Ok(made) => made,
                Err(ran) => return ran,
            };
            let turn = api.runs.of(&owned);
            let mut last = turn.lock().await;
            let (ran, left) = run_once(&api, &owned, &headers, NO_WINDOW, Some(made), &Expected::default()).await;
            *last = left.map(|left| Last { asked: NO_WINDOW, at: Instant::now(), left, ran: ran.clone() });
            ran
        };
        tokio::time::timeout(AT_CREATION, run).await
    }));
    match task.await {
        Ok(Ok(Ran::Written { version, panels, left_out, .. })) if left_out.is_empty() => json!({ "version": version, "panels": panels }),
        Ok(Ok(Ran::Written { version, panels, left_out, .. })) => json!({ "version": version, "panels": panels, "left_out": left_out }),
        Ok(Ok(other)) => json!({ "none": other.words(name) }),
        Ok(Err(_)) => json!({ "none": format!("the generator did not finish within {} s, and was stopped: POST /v1/projects/{name}/generate writes the landing later", AT_CREATION.as_secs()) }),
        Err(_) => json!({ "none": format!("the generator stopped before it wrote: POST /v1/projects/{name}/generate writes the landing later") }),
    }
}

/// `POST /v1/projects/{name}/generate[?from&to&k][&project_version&landing&landing_version]`: the
/// generator run on the landing, while it is the generator's, and, given a held address's
/// versions, only on them. One run for each project at a time: a second waits for the first, and
/// a run asked the same within `RUN_AGAIN_AFTER` of the last, while the project and its landing
/// are where that one left them, gives its answer and reads nothing, as another call's write.
async fn generate<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let asked = match crate::api_generate::asked_with(&raw, &Expected::KEYS) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let expected = match Expected::of(&raw) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let turn = api.runs.of(&name);
    let mut last = turn.lock().await;
    if let Some(l) = last.as_ref()
        && l.asked == asked
        && l.at.elapsed() < RUN_AGAIN_AFTER
        && expected.holds(&l.left)
        && left_now(&api, &name).await.as_ref() == Some(&l.left)
    {
        // Another call's run: what it wrote is that call's, and this one has nothing to undo.
        return l.ran.answer(&name, false);
    }
    let (ran, left) = run_once(&api, &name, &headers, asked, None, &expected).await;
    *last = left.map(|left| Last { asked, at: Instant::now(), left, ran: ran.clone() });
    ran.answer(&name, true)
}

/// What a held address names of the project, which a run writes on or not at all: the project's
/// version, its landing, and the landing's version. Each is optional, and checked when given.
#[derive(Clone, Debug, Default)]
struct Expected {
    project_version: Option<u64>,
    landing: Option<String>,
    landing_version: Option<u64>,
}

impl Expected {
    const KEYS: [&'static str; 3] = ["project_version", "landing", "landing_version"];

    fn of(raw: &Option<String>) -> Result<Expected, Response> {
        let q = pairs(raw);
        Ok(Expected { project_version: number_of(&q, "project_version")?, landing: one(&q, "landing").map(str::to_string), landing_version: number_of(&q, "landing_version")? })
    }

    /// Whether the project and its landing are where this names them.
    fn holds(&self, left: &Left) -> bool {
        self.differs("", left.project_version, &left.slug, left.version).is_none()
    }

    /// What differs from what the run examines, in words, or None.
    fn differs(&self, name: &str, project_version: u64, slug: &str, version: u64) -> Option<String> {
        let mut said = Vec::new();
        if let Some(asked) = self.project_version.filter(|v| *v != project_version) {
            said.push(format!("the project {name} is at version {project_version}, not {asked}"));
        }
        if let Some(asked) = self.landing.as_deref().filter(|s| *s != slug) {
            said.push(format!("the project {name}'s landing is {slug}, not {}", short(asked)));
        }
        if let Some(asked) = self.landing_version.filter(|v| *v != version) {
            said.push(format!("the landing {slug} is at version {version}, not {asked}"));
        }
        (!said.is_empty()).then(|| said.join("; "))
    }

    /// The 409 of a run whose held versions are not what it examines: what is current, and nothing written.
    fn refused(&self, name: &str, project_version: u64, slug: &str, version: u64) -> Option<Ran> {
        let said = self.differs(name, project_version, slug, version)?;
        let words = format!("{said}: the generator examines what is current and wrote nothing; read the project and its landing again, and ask with their versions");
        Some(Ran::Refused { status: StatusCode::CONFLICT, body: json!({ "error": words, "project_version": project_version, "landing": slug, "current": version }) })
    }
}

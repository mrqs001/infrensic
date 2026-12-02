//! The map's kept places: where a person dragged the map's nodes and groups, and
//! which groups they folded, kept as the third kind of kept document.
//!
//! **The routes:**
//! - `GET` and `PUT` `/v1/projects/{name}/map-places`, a project's places, keyed
//!   `(map-places, NAME, "")`. They are served only while the project is live;
//! - `GET` and `PUT` `/v1/map-places`, Everything's, keyed `(map-places, "", "")`, which
//!   Everything else uses too;
//! - `GET /v1/schema/map-places`, the document's published schema,
//!   `schema/map-places/1/map-places.schema.json`.
//!
//! **Written as projects and dashboards are** (`api_projects`): `If-None-Match: *` to make the
//! places, `If-Match: "N"` to change version N; a write from another version is 412 with the
//! current one; the same text is `unchanged`; every version is kept, the text byte for byte, read
//! back with `?version=N`; and the author is the request's, `owner` or `token:NAME`. Writing needs
//! a named token's scope `admin`, as configuration does, reading `read` (`api_tokens::needs`).
//!
//! **The document:** `{ "schema": "infrensic.map-places/1", "places": { ID: { "x": n, "y": n } },
//! "folded": [ID] }`, checked as a dashboard is, each problem at its JSON pointer: at most 256 KiB;
//! JSON with each key once; the schema; then what a schema cannot say. A coordinate is a whole
//! number from -100,000 to 100,000 as it is written, so `1.0` and `1e3` are refused, and an ID is
//! at most 300 bytes, not characters.
//!
//! **Configuration, not evidence:** a held page draws the current places, since a layout is not a
//! figure. So nothing here is read by a time or a K.

use std::sync::{Arc, OnceLock};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::Value;

use crate::api::{Api, check, not_now, not_taken, one, pairs, refuse, text_of};
use crate::api_projects::{Named, base_of, document, note_of, number_of, put_answer};
use crate::schema::Problem;
use crate::store::{Change, DocKey, Guard, Head, HeadInfo, Put, Registry, Store};

/// The schema's version, as a document names it.
pub const VERSION: &str = "infrensic.map-places/1";
/// The published schema, as the repository has it.
pub const SCHEMA: &str = include_str!("../../../schema/map-places/1/map-places.schema.json");
/// The largest document taken, in bytes.
pub const MAX_TEXT: usize = 256 * 1024;
/// The longest ID, in bytes.
pub const MAX_ID: usize = 300;
/// The most places, and the most folded groups.
pub const MAX_PLACES: usize = 2000;
/// A coordinate's bound, either way.
pub const MAX_COORDINATE: i64 = 100_000;

pub(crate) fn routes<S: Store + Registry>() -> Router<Arc<Api<S>>> {
    Router::new()
        .route("/v1/projects/{name}/map-places", get(project_places::<S>).put(put_project_places::<S>))
        .route("/v1/map-places", get(everything_places::<S>).put(put_everything_places::<S>))
        .route("/v1/schema/map-places", get(schema::<S>))
}

/// Whose map the places are of.
#[derive(Clone, Copy)]
enum Whose<'a> {
    Project(&'a str),
    Everything,
}

impl<'a> Whose<'a> {
    fn key(self) -> DocKey {
        match self {
            Whose::Project(name) => DocKey::map_places(name),
            Whose::Everything => DocKey::map_places(""),
        }
    }

    /// What a refusal calls the document.
    fn named(self) -> Named<'a> {
        match self {
            Whose::Project(name) => Named { what: "map-places document of the project", name, missing: String::new() },
            Whose::Everything => Named { what: "map-places document of", name: "Everything", missing: String::new() },
        }
    }

    /// What is said when there are no places yet.
    fn none_yet(self) -> String {
        let map = match self {
            Whose::Project(name) => format!("the map of the project {name}"),
            Whose::Everything => "Everything's map".to_string(),
        };
        format!("{map} has no kept places yet: make them with PUT and If-None-Match: *")
    }
}

fn now_ns() -> u64 {
    crate::otlp_http::now_ns()
}

/// Why a project's places are not served, if they are not: they are while the project is live.
async fn not_served<S: Store + Registry>(api: &Api<S>, name: &str) -> Option<Response> {
    match api.store.doc_head(&api.tenant, &DocKey::project(name)).await {
        Ok(Head::Live(..)) if !name.is_empty() => None,
        Ok(Head::Removed(meta)) => Some(refuse(StatusCode::NOT_FOUND, &format!("the project {name} was removed at version {}: its map's places are not served", meta.version))),
        Ok(_) => Some(refuse(StatusCode::NOT_FOUND, &format!("no project named {name}"))),
        Err(e) => Some(not_now(e)),
    }
}

async fn project_places<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    read(&api, Whose::Project(&name), &raw).await
}

async fn everything_places<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    read(&api, Whose::Everything, &raw).await
}

/// The path selects the places document. A query cannot select a different map.
fn places_query(raw: &Option<String>) -> Result<Vec<(String, String)>, Response> {
    let q = pairs(raw);
    for key in crate::api::SCOPE_KEYS.into_iter().chain(["cluster", "producers", "workload"]) {
        if one(&q, key).is_some() {
            return Err(refuse(StatusCode::BAD_REQUEST, &format!("the path names the map whose places are kept: ask it without {key}")));
        }
    }
    Ok(q)
}

/// The places at a version, or at the current one, as they were sent, the version as the ETag.
async fn read<S: Store + Registry>(api: &Api<S>, whose: Whose<'_>, raw: &Option<String>) -> Response {
    let q = match places_query(raw) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let version = match number_of(&q, "version") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Whose::Project(name) = whose
        && let Some(r) = not_served(api, name).await
    {
        return r;
    }
    let key = whose.key();
    let version = match version {
        Some(v) => v,
        None => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Live(meta, _)) => meta.version,
            Ok(_) => return refuse(StatusCode::NOT_FOUND, &whose.none_yet()),
            Err(e) => return not_now(e),
        },
    };
    match api.store.doc_get(&api.tenant, &key, version).await {
        Ok(Some(kept)) if !kept.meta.removed => document(version, kept.text),
        Ok(_) => match api.store.doc_head(&api.tenant, &key).await {
            Ok(Head::Missing) => refuse(StatusCode::NOT_FOUND, &whose.none_yet()),
            Ok(_) => refuse(StatusCode::NOT_FOUND, &format!("the {} {} has no version {version}", whose.named().what, whose.named().name)),
            Err(e) => not_now(e),
        },
        Err(e) => not_now(e),
    }
}

async fn put_project_places<S: Store + Registry>(State(api): State<Arc<Api<S>>>, Path(name): Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    check!(api, headers);
    write(&api, Whose::Project(&name), &headers, &raw, &body).await
}

async fn put_everything_places<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    check!(api, headers);
    write(&api, Whose::Everything, &headers, &raw, &body).await
}

/// A write, as a dashboard's is: the version it was made from, the document checked, then kept
/// while the project, if it is a project's, is live.
async fn write<S: Store + Registry>(api: &Api<S>, whose: Whose<'_>, headers: &HeaderMap, raw: &Option<String>, body: &Bytes) -> Response {
    if let Err(r) = places_query(raw) {
        return r;
    }
    if let Whose::Project("") = whose {
        return refuse(StatusCode::NOT_FOUND, "no project named \"\"");
    }
    let base = match base_of(headers) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = match text_of(body) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let doc = match checked(text) {
        Ok(doc) => doc,
        Err(problems) => return not_taken("map-places document", problems),
    };
    let note = match note_of(raw) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let change = Change { author: crate::api_tokens::author(), note, at_ns: now_ns() };
    let info = HeadInfo { title: String::new(), landing: None, count: doc["places"].as_object().map_or(0, |p| p.len()) as u32 };
    match api.store.doc_put(&api.tenant, &whose.key(), base, text, &info, &Guard::default(), &change).await {
        // Its project is not live, or, made from a version, the places are not there.
        Ok(Put::Missing) => match whose {
            Whose::Project(name) => not_served(api, name).await.unwrap_or_else(|| refuse(StatusCode::NOT_FOUND, &whose.none_yet())),
            Whose::Everything => refuse(StatusCode::NOT_FOUND, &whose.none_yet()),
        },
        Ok(put) => put_answer(put, base, &whose.named(), Value::Null),
        Err(e) => not_now(e),
    }
}

// ---- The document's check. ----

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let root: Value = serde_json::from_str(SCHEMA).expect("schema/map-places/1/map-places.schema.json is JSON");
        jsonschema::options().with_draft(jsonschema::Draft::Draft202012).build(&root).expect("schema/map-places/1/map-places.schema.json is a schema")
    })
}

/// The places a text is, checked as they would be kept: each check runs only when the ones
/// before it found nothing. At most 50 problems, as a dashboard's check gives them.
pub fn checked(text: &str) -> Result<Value, Vec<Problem>> {
    if text.len() > MAX_TEXT {
        return Err(vec![Problem { at: "/".into(), why: format!("the document is larger than 256 KiB: it is {} bytes", text.len()) }]);
    }
    let doc = crate::schema::parse(text).map_err(|p| vec![p])?;
    // An ID is said at its own pointer, by its bytes: the schema's words for a property's name
    // are said at the object, quoting the whole name.
    let mut problems: Vec<Problem> = validator().iter_errors(&doc).filter(|e| !e.schema_path().to_string().contains("/propertyNames")).map(|e| crate::schema::problem_of(&e)).collect();
    problems.extend(ids(&doc));
    if !problems.is_empty() {
        return Err(crate::schema::bounded(problems));
    }
    let problems = written(&doc);
    if !problems.is_empty() {
        return Err(crate::schema::bounded(problems));
    }
    Ok(doc)
}

/// Each place's ID: 1 to 300 bytes, not characters. A folded ID too long is the schema's, by
/// characters, and then by bytes here.
fn ids(doc: &Value) -> Vec<Problem> {
    let said = |id: &str| if id.is_empty() { format!("an ID is 1 to {MAX_ID} bytes, and this one is empty") } else { format!("an ID is at most {MAX_ID} bytes, and this one is {}", id.len()) };
    let bad = |id: &str| id.is_empty() || id.len() > MAX_ID;
    let mut out = Vec::new();
    for id in doc["places"].as_object().into_iter().flat_map(|p| p.keys()).filter(|id| bad(id)) {
        out.push(Problem { at: format!("/places/{}", crate::schema::escape(id)), why: said(id) });
    }
    for (i, id) in doc["folded"].as_array().into_iter().flatten().enumerate() {
        if let Some(id) = id.as_str().filter(|id| id.chars().count() <= MAX_ID && id.len() > MAX_ID) {
            out.push(Problem { at: format!("/folded/{i}"), why: said(id) });
        }
    }
    out
}

/// A coordinate as it is written: within the bounds, by the schema, a number read as a float was
/// written with a decimal point or an exponent.
fn written(doc: &Value) -> Vec<Problem> {
    let mut out = Vec::new();
    for (id, place) in doc["places"].as_object().into_iter().flatten() {
        for axis in ["x", "y"] {
            if !place[axis].is_i64() {
                out.push(Problem { at: format!("/places/{}/{axis}", crate::schema::escape(id)), why: format!("{axis} is a whole number of pixels from -{MAX_COORDINATE} to {MAX_COORDINATE}, written with no decimal point and no exponent") });
            }
        }
    }
    out
}

/// `GET /v1/schema/map-places[?version]`: the published schema.
async fn schema<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = crate::api::of_no_project(&raw) {
        return r;
    }
    match one(&pairs(&raw), "version") {
        None | Some(VERSION) => Json(serde_json::from_str::<Value>(SCHEMA).unwrap_or_default()).into_response(),
        Some(other) => {
            let other: String = other.chars().take(60).collect();
            refuse(StatusCode::NOT_FOUND, &format!("no version {other}: this server reads {VERSION}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problems(text: &str) -> Vec<(String, String)> {
        checked(text).err().unwrap_or_default().into_iter().map(|p| (p.at, p.why)).collect()
    }

    #[test]
    fn the_schema_s_example_is_taken() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(schema["x-version"], VERSION);
        for example in schema["examples"].as_array().unwrap() {
            assert!(checked(&example.to_string()).is_ok(), "{example}");
        }
    }

    #[test]
    fn a_coordinate_is_whole_as_it_is_written() {
        let doc = |x: &str| format!(r#"{{"schema":"infrensic.map-places/1","places":{{"a/b":{{"x":{x},"y":0}}}},"folded":[]}}"#);
        assert!(checked(&doc("-100000")).is_ok());
        assert!(checked(&doc("100000")).is_ok());
        // -0 is read as a float, and refused with them: JSON.stringify writes it 0.
        for written in ["1.0", "1e3", "1E3", "-2.0e1", "0.5", "-0"] {
            let said = problems(&doc(written));
            assert_eq!(said.len(), 1, "{written}: {said:?}");
            assert_eq!(said[0].0, "/places/a~1b/x", "{written}");
            assert!(said[0].1.contains("whole number") || said[0].1.contains("integer"), "{written}: {said:?}");
        }
        for past in ["100001", "-100001", "1e6", "18446744073709551616"] {
            let said = problems(&doc(past));
            assert_eq!(said.len(), 1, "{past}: {said:?}");
            assert_eq!(said[0].0, "/places/a~1b/x", "{past}");
        }
    }
}

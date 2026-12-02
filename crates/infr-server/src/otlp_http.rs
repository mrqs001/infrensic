//! Where applications send their own telemetry: OTLP over HTTP, with protobuf bodies.
//!
//! A request is answered only once its rows are stored and counted. Each is one line of an app
//! stream, from the sender its token names, and goes through the same journal, positions and
//! publication as an agent's batches. A request sent again, the same bytes within a day, gets
//! the answer the first got and is not stored twice.
//!
//! The log lines and spans of a project's sender are enriched by the project's current
//! settings, before they are stored: see `enrich`. Metric points never are.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::{ExportTracePartialSuccess, ExportTraceServiceResponse};
use prost::Message;

use crate::enrich::Enrichers;
use crate::otlp::{self, Decoded, Refused, Signal};
use crate::projects::EnricherSetting;
use crate::store::{DocKey, Head, Intent, Registry, Sender, Store, StoreError, Stream, WRITER, query_id};

/// What a request came to: points not kept, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Ingested {
    pub rejected: u64,
    pub why: String,
}

/// Each project's enrichers as last read, by tenant and project, with the version they were read
/// from and when that version was made.
type SettingsKept = BTreeMap<(String, String), ((u64, u64), Arc<Vec<EnricherSetting>>)>;

/// The listener's store, its enrichers, and the settings it has read.
struct Otlp<S> {
    store: Arc<S>,
    enrichers: Arc<Enrichers>,
    settings: Mutex<SettingsKept>,
}

/// At most this many projects' settings are kept between requests.
const SETTINGS_KEPT: usize = 1_000;

/// A listener with user agents named and no geo database.
pub fn router<S: Store + Registry>(store: Arc<S>) -> Router {
    router_with(store, Arc::new(Enrichers::new(None)))
}

pub fn router_with<S: Store + Registry>(store: Arc<S>, enrichers: Arc<Enrichers>) -> Router {
    Router::new()
        .route("/v1/metrics", post(handle::<S>))
        .route("/v1/logs", post(handle::<S>))
        .route("/v1/traces", post(handle::<S>))
        .layer(DefaultBodyLimit::max(otlp::MAX_BODY_BYTES as usize))
        .with_state(Arc::new(Otlp { store, enrichers, settings: Mutex::default() }))
}

fn refuse(status: StatusCode, why: &str) -> Response {
    // OTLP's own error body is a `google.rpc.Status`; its message is what a sender logs. Plain text says the same to a person.
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], why.to_string()).into_response()
}

/// The sender a request's token names, or why there is none.
pub async fn sender<S: Registry>(store: &S, headers: &HeaderMap) -> Result<Sender, Response> {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let Some(token) = token else { return Err(refuse(StatusCode::UNAUTHORIZED, "send the ingest token in a header `Authorization: Bearer TOKEN`")) };
    match store.ingest_sender(&crate::pki::fingerprint(token.as_bytes())).await {
        Ok(Some(sender)) => Ok(sender),
        Ok(None) => Err(refuse(StatusCode::UNAUTHORIZED, "the ingest token is not one this server made, or it was revoked")),
        Err(StoreError::Unavailable(why)) => Err(unavailable(&why)),
    }
}

/// A request not stored now. The sender is told in plain words; the reason, often the
/// database's own, is for the server's log.
fn unavailable(why: &str) -> Response {
    eprintln!("infr-server: an OTLP request was not stored: {why}");
    (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "5"), (header::CONTENT_TYPE, "text/plain; charset=utf-8")], "not stored now, send it again").into_response()
}

/// The body of a request, checked and decompressed, or the answer that refuses it.
pub fn body(headers: &HeaderMap, body: &[u8]) -> Result<Vec<u8>, Response> {
    let kind = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !kind.split(';').next().is_some_and(|k| k.trim().eq_ignore_ascii_case("application/x-protobuf")) {
        return Err(refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "send OTLP as application/x-protobuf: JSON bodies are not taken"));
    }
    let encoding = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok());
    otlp::unpack(body, encoding).map_err(refused)
}

fn refused(r: Refused) -> Response {
    match r {
        Refused::Malformed(why) => refuse(StatusCode::BAD_REQUEST, &why),
        Refused::TooLarge(why) => refuse(StatusCode::PAYLOAD_TOO_LARGE, &why),
    }
}

/// The answer OTLP expects for a signal, with what was not kept.
pub fn answer(signal: Signal, ingested: &Ingested) -> Response {
    let bytes = match signal {
        Signal::Metrics => ExportMetricsServiceResponse { partial_success: (ingested.rejected > 0).then(|| ExportMetricsPartialSuccess { rejected_data_points: ingested.rejected as i64, error_message: ingested.why.clone() }) }.encode_to_vec(),
        Signal::Logs => ExportLogsServiceResponse { partial_success: (ingested.rejected > 0).then(|| ExportLogsPartialSuccess { rejected_log_records: ingested.rejected as i64, error_message: ingested.why.clone() }) }.encode_to_vec(),
        Signal::Traces => ExportTraceServiceResponse { partial_success: (ingested.rejected > 0).then(|| ExportTracePartialSuccess { rejected_spans: ingested.rejected as i64, error_message: ingested.why.clone() }) }.encode_to_vec(),
    };
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/x-protobuf")], bytes).into_response()
}

/// At most two requests are decompressed, decoded and stored at once. A request's rows can be
/// many times its body, and each waiting for the one writer would hold its rows the while.
pub static DECODING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// A project's current enrichers, read from its current version: read again only when the
/// version changes. A project that is not kept, or that this server cannot read, has none.
async fn settings_of<S: Store + Registry>(otlp: &Otlp<S>, tenant: &str, project: &str) -> Result<Arc<Vec<EnricherSetting>>, StoreError> {
    let key = DocKey::project(project);
    let Head::Live(meta, _) = otlp.store.doc_head(tenant, &key).await? else { return Ok(Arc::default()) };
    let cache_key = (tenant.to_string(), project.to_string());
    // A version and when it was made: a project wiped and made again starts again at 1.
    let made = (meta.version, meta.at_ns);
    if let Some((was, settings)) = otlp.settings.lock().unwrap().get(&cache_key)
        && *was == made
    {
        return Ok(settings.clone());
    }
    let settings = match otlp.store.doc_get(tenant, &key, meta.version).await? {
        Some(kept) => match crate::schema::Schemas::embedded().check_project(&kept.text) {
            Ok(p) => Arc::new(p.enrichers),
            Err(problems) => {
                eprintln!("infr-server: version {} of the project {project} is not read, and its telemetry is not enriched: {problems:?}", meta.version);
                Arc::default()
            }
        },
        None => Arc::default(),
    };
    keep(&mut otlp.settings.lock().unwrap(), cache_key, (made, settings.clone()));
    Ok(settings)
}

/// A project's settings kept, at most `SETTINGS_KEPT` of them: a project kept already is read
/// again in its place, and one other is let go only to keep a new one. The one let go is read
/// again at its next request.
fn keep(kept: &mut SettingsKept, key: (String, String), value: ((u64, u64), Arc<Vec<EnricherSetting>>)) {
    if !kept.contains_key(&key) && kept.len() >= SETTINGS_KEPT {
        kept.pop_first();
    }
    kept.insert(key, value);
}

async fn handle<S: Store + Registry>(State(otlp): State<Arc<Otlp<S>>>, uri: Uri, headers: HeaderMap, raw: Bytes) -> Response {
    let store = &otlp.store;
    let Some(signal) = Signal::from_path(uri.path()) else { return refuse(StatusCode::NOT_FOUND, "OTLP is taken at /v1/metrics, /v1/logs and /v1/traces") };
    let sender = match sender(&**store, &headers).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    // Taken before decoding and held until the rows are stored or refused.
    let Ok(_turn) = DECODING.acquire().await else { return unavailable("the server is stopping") };
    let body = match body(&headers, &raw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let decoded = match otlp::decode(signal, &body) {
        Ok(d) => d,
        Err(r) => return refused(r),
    };
    // Only a project's log lines and spans are enriched, so only for them are its settings read.
    let settings = match (&sender.project, signal) {
        (Some(project), Signal::Logs | Signal::Traces) => match settings_of(&otlp, &sender.tenant, project).await {
            Ok(s) => s,
            Err(StoreError::Unavailable(why)) => return unavailable(&why),
        },
        _ => Arc::default(),
    };
    let enrich = (!settings.is_empty()).then(|| (&*otlp.enrichers, settings.as_slice()));
    match ingest_with(&**store, &sender, signal, &body, decoded, now_ns(), enrich).await {
        Ok(ingested) => answer(signal, &ingested),
        Err(StoreError::Unavailable(why)) => unavailable(&why),
    }
}

pub fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// Stores one request of a sender, once, and gives what of it was not kept.
pub async fn ingest<S: Store>(store: &S, sender: &Sender, signal: Signal, body: &[u8], decoded: Decoded, received_ns: u64) -> Result<Ingested, StoreError> {
    ingest_with(store, sender, signal, body, decoded, received_ns, None).await
}

/// The same, with its rows enriched by these settings first. The request is known by its
/// decompressed body, as sent, before any enrichment.
pub async fn ingest_with<S: Store>(store: &S, sender: &Sender, signal: Signal, body: &[u8], decoded: Decoded, received_ns: u64, enrich: Option<(&Enrichers, &[EnricherSetting])>) -> Result<Ingested, StoreError> {
    store_request(store, sender, signal, &otlp::digest(signal, body), decoded, received_ns, enrich).await
}

/// The same, for a request known by the digest given: a load that plays a capture more than once
/// gives each playing its own.
pub async fn ingest_as<S: Store>(store: &S, sender: &Sender, signal: Signal, digest: &str, decoded: Decoded, received_ns: u64) -> Result<Ingested, StoreError> {
    store_request(store, sender, signal, digest, decoded, received_ns, None).await
}

async fn store_request<S: Store>(store: &S, sender: &Sender, signal: Signal, digest: &str, decoded: Decoded, received_ns: u64, enrich: Option<(&Enrichers, &[EnricherSetting])>) -> Result<Ingested, StoreError> {
    let mut decoded = decoded;
    let stream = Stream::of_signal(signal);
    // A row past retention would be invisible the moment it was stored, and one that expires
    // within a day could be removed by a merge before a crash is recovered, voiding the whole
    // request with it. Neither is kept, and the sender is told.
    let retention = store.read_app_retention().await?;
    let expired = otlp::drop_before(&mut decoded.rows, retention.storable_from_ns(stream, received_ns));
    if expired > 0 {
        decoded.rejected_points += expired;
        let said = format!("{expired} rows are older than this server keeps them ({} days), or expire within a day", retention.days(stream));
        decoded.rejected_why = Some(match decoded.rejected_why.take() {
            Some(before) => format!("{before}; {said}"),
            None => said,
        });
    }
    let why = decoded.rejected_why.clone().unwrap_or_default();
    let nothing = Ingested { rejected: decoded.rejected_points, why: why.clone() };
    if decoded.rows.is_empty() && decoded.rejected_points == 0 {
        // Nothing to store and nothing refused: a request of no rows, numbered by none.
        return Ok(nothing);
    }
    // The sender is part of every source and stream it sends.
    otlp::of_sender(&mut decoded.rows, sender.id.0);
    // Enriched before the writer is taken, and only what is newly stored is counted: a request
    // stored before keeps the rows it was stored with, and its outcomes were counted then.
    let pending = enrich.map(|(enrichers, settings)| enrichers.apply(settings, &mut decoded.rows)).unwrap_or_default();
    let tenant = &sender.tenant;
    let _writer = WRITER.lock().await;
    // An insert whose outcome was not known is made final first, as for an agent's batch.
    store.settle(tenant).await?;
    // Receipts are kept and pruned by the server's clock: a capture played ahead of it must not prune a live sender's.
    let clockless = matches!(&decoded.rows, otlp::AppRows::Logs(rows) if rows.iter().any(|r| otlp::log_time(r) == 0));
    let receipt = store.app_receipt(tenant, sender.id, stream, digest, decoded.rejected_points, &why, now_ns(), decoded.rows.len() as u64, clockless.then_some(received_ns)).await?;
    let answered = Ingested { rejected: receipt.rejected, why: receipt.why.clone() };
    if receipt.terminal {
        return Ok(answered);
    }
    let intent = Intent { query_id: query_id(), stream, producer: sender.id, epoch: sender.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: decoded.rows.len() as u64 };
    let k = store.reserve_app(tenant, &intent, &pending).await?;
    store.insert_app(tenant, &intent.query_id, sender, receipt.seq, k, receipt.first_received_ns.unwrap_or(received_ns), &decoded.rows).await?;
    crate::gateway::crash_if_told();
    store.acknowledge(tenant, stream, sender.id, sender.id, &[(receipt.seq, receipt.seq)], k, Some(&intent.query_id)).await?;
    Ok(answered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(project: &str) -> (String, String) {
        ("t".to_string(), project.to_string())
    }

    #[test]
    fn at_the_bound_one_project_is_let_go_and_only_for_a_new_one() {
        let mut kept = SettingsKept::new();
        for i in 0..SETTINGS_KEPT {
            keep(&mut kept, key(&format!("p{i:04}")), ((1, 0), Arc::default()));
        }
        // A project kept already, at a new version: read again in its place, and every other kept.
        keep(&mut kept, key("p0500"), ((2, 7), Arc::default()));
        assert_eq!(kept.len(), SETTINGS_KEPT, "refreshing one project lets none go");
        assert_eq!(kept[&key("p0500")].0, (2, 7));
        // A project not kept: one other is let go for it, and the rest are kept.
        keep(&mut kept, key("q"), ((1, 0), Arc::default()));
        assert_eq!(kept.len(), SETTINGS_KEPT);
        assert!(kept.contains_key(&key("q")) && kept.contains_key(&key("p0500")));
        assert_eq!((0..SETTINGS_KEPT).filter(|i| !kept.contains_key(&key(&format!("p{i:04}")))).count(), 1, "one project let go");
    }
}

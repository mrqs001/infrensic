//! The gateway: where agents send their records.
//!
//! One batch is one segment of an agent's spool: the records of one epoch, in order, as
//! compressed JSON lines, with what it holds said in headers. The gateway checks that the
//! body is what the headers say and that every record is from the producer the connection
//! was authenticated as. It stores the batch and only then answers with the sequence number
//! the epoch is acknowledged through. Anything else, and the agent keeps the segment.
//!
//! A batch is of one of the agent's two streams, said in `x-infr-stream`: `records`, which is
//! also a batch that does not say, or `samples`. Each stream has its own sequence numbers, and
//! a line of one is refused in a batch of the other.

use std::io::Read;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use infr_model::v2::{Id128, Record};
use infr_resolve::Stored;
use serde_json::json;

use crate::store::{Intent, Row, Store, StoreError, Stream, query_id, runs};

/// Who a connection was authenticated as. Put on each request by whatever accepted the
/// connection. A record's own word for its producer is checked against this, never trusted.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub tenant: String,
    pub producer: Id128,
}

/// Batches left to store before the process dies between storing one and acknowledging it.
/// Zero is never: this is for the lab's test of a crash, and nothing else sets it.
static CRASH_AFTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn crash_after_inserts(n: u64) {
    CRASH_AFTER.store(n, std::sync::atomic::Ordering::SeqCst);
}

/// Between storing and acknowledging: dies here when the lab told it to, after so many inserts.
pub fn crash_if_told() {
    if CRASH_AFTER.load(std::sync::atomic::Ordering::SeqCst) > 0 && CRASH_AFTER.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
        eprintln!("infr-server: dying between storing a batch and acknowledging it, as told");
        std::process::abort();
    }
}

/// A batch as sent, and a batch unpacked, may be this large.
const MAX_BATCH_BYTES: usize = 16 << 20;
const MAX_UNPACKED_BYTES: u64 = 256 << 20;

/// One batch at a time, and one OTLP request, under `store::WRITER`: positions in the log are
/// then in the order they arrived, and two sendings of one batch cannot both find it new.
pub struct Gateway<S> {
    store: Arc<S>,
}

pub fn router<S: Store>(store: Arc<S>) -> Router {
    let gateway = Arc::new(Gateway { store });
    Router::new().route("/v1/batches", post(batches::<S>)).layer(DefaultBodyLimit::max(MAX_BATCH_BYTES)).with_state(gateway)
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

fn header<T: std::str::FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

fn id(headers: &HeaderMap, name: &str) -> Option<Id128> {
    u128::from_str_radix(headers.get(name)?.to_str().ok()?, 16).ok().map(Id128)
}

async fn batches<S: Store>(State(gateway): State<Arc<Gateway<S>>>, parts: Parts, body: Bytes) -> Response {
    let Some(identity) = parts.extensions.get::<Identity>().cloned() else { return refuse(StatusCode::UNAUTHORIZED, "the connection is not an enrolled agent's") };
    let headers = &parts.headers;
    let (Some(producer), Some(epoch), Some(first_seq), Some(last_seq), Some(count)) =
        (id(headers, "x-infr-producer"), id(headers, "x-infr-epoch"), header::<u64>(headers, "x-infr-first-seq"), header::<u64>(headers, "x-infr-last-seq"), header::<u64>(headers, "x-infr-count"))
    else {
        return refuse(StatusCode::BAD_REQUEST, "the batch does not say what it holds");
    };
    if producer != identity.producer {
        return refuse(StatusCode::FORBIDDEN, "the batch is another producer's");
    }
    let stream = match headers.get("x-infr-stream").map(|v| v.to_str().ok().and_then(Stream::of_agent)) {
        None => Stream::Records,
        Some(Some(stream)) => stream,
        Some(None) => return refuse(StatusCode::BAD_REQUEST, "the batch names a stream there is not"),
    };

    // Unpacked with a bound: a small body must not become a large one in memory.
    let mut text = String::new();
    let unpacked = zstd::Decoder::new(&body[..]).map(|decoder| decoder.take(MAX_UNPACKED_BYTES + 1).read_to_string(&mut text));
    if !matches!(unpacked, Ok(Ok(n)) if n as u64 <= MAX_UNPACKED_BYTES) {
        return refuse(StatusCode::BAD_REQUEST, "the batch is not compressed text of a size this takes");
    }
    let mut records: Vec<(Record, &str)> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let Ok(record) = Record::parse(line) else { return refuse(StatusCode::BAD_REQUEST, "a line of the batch is not a record") };
        if record.producer != identity.producer {
            return refuse(StatusCode::FORBIDDEN, "a record in the batch is another producer's");
        }
        // One epoch, in the order written, with nothing twice.
        if record.epoch != epoch || records.last().is_some_and(|(before, _)| before.seq >= record.seq) {
            return refuse(StatusCode::BAD_REQUEST, "the batch is not one epoch's records in order");
        }
        if !stream.holds(&record.body) {
            return refuse(StatusCode::BAD_REQUEST, "a line of the batch belongs to the other stream");
        }
        records.push((record, line));
    }
    if records.len() as u64 != count || records.first().map(|(r, _)| r.seq) != Some(first_seq) || records.last().map(|(r, _)| r.seq) != Some(last_seq) {
        return refuse(StatusCode::BAD_REQUEST, "the batch does not hold what it says");
    }

    match store(&*gateway.store, &identity.tenant, stream, producer, epoch, records, last_seq).await {
        Ok(acked_through) => Json(json!({ "acked_through": acked_through })).into_response(),
        Err(BatchError::Sequence) => refuse(StatusCode::BAD_REQUEST, SEQUENCE_LIMIT),
        Err(BatchError::Store(StoreError::Unavailable(why))) => {
            eprintln!("infr-server: an agent batch was not acknowledged: {why}");
            refuse(StatusCode::SERVICE_UNAVAILABLE, "not stored now, send it again")
        }
    }
}

const SEQUENCE_LIMIT: &str = "the largest sequence this server stores is 9223372036854775807";

#[derive(Debug)]
pub enum BatchError {
    Sequence,
    Store(StoreError),
}

impl From<StoreError> for BatchError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BatchError> for StoreError {
    fn from(error: BatchError) -> Self {
        match error {
            BatchError::Sequence => Self::Unavailable(SEQUENCE_LIMIT.into()),
            BatchError::Store(why) => why,
        }
    }
}

/// Stores what of the batch is not stored already, and returns the batch's last sequence number.
pub async fn store<S: Store>(store: &S, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, records: Vec<(Record, &str)>, last_seq: u64) -> Result<u64, BatchError> {
    // The batch is in sequence order. Its last number must fit every journal and range endpoint.
    if last_seq > i64::MAX as u64 {
        return Err(BatchError::Sequence);
    }
    let first_seq = records.first().map_or(last_seq, |(r, _)| r.seq);
    // One writer: settling below stops any insert left in the journal, so no other may be under way.
    let _writer = crate::store::WRITER.lock().await;
    // An earlier insert whose outcome was not known is made final first: nothing is published past it before then.
    store.settle(tenant).await?;
    // Sent before and noted: the agent did not hear the answer. Only what is in a noted run is passed over.
    let noted = store.stored_runs(tenant, stream, producer, epoch, first_seq, last_seq).await?;
    let fresh: Vec<(Record, &str)> = records.into_iter().filter(|(r, _)| !noted.iter().any(|&(a, b)| (a..=b).contains(&r.seq))).collect();
    let (Some(lo), Some(hi)) = (fresh.first().map(|(r, _)| r.seq), fresh.last().map(|(r, _)| r.seq)) else { return Ok(last_seq) };
    // Records stored by a gateway from before the journal, and never noted, keep the positions
    // they were stored at. Every insert since is in the journal, which `settle` has made final.
    let present = match stream {
        Stream::Records => store.present(tenant, producer, epoch, lo, hi).await?,
        _ => Default::default(),
    };
    let arrived = runs(fresh.iter().map(|(r, _)| r.seq));
    let new: Vec<(Record, &str)> = fresh.into_iter().filter(|(r, _)| !present.contains_key(&r.seq)).collect();
    let mut through = present.values().copied().max().unwrap_or(0);
    let mut written = None;
    if new.is_empty() {
        store.enlist(tenant, producer, epoch, present.values().copied().min().unwrap_or(0)).await?;
    } else {
        let intent = Intent { query_id: query_id(), stream, producer, epoch, first_seq: new[0].0.seq, last_seq: new[new.len() - 1].0.seq, rows: 0 };
        let first_k = store.reserve(tenant, new.len() as u64, &intent).await?;
        if stream == Stream::Records {
            // On the roster before anything of it is stored. A run of samples alone is never on it.
            store.enlist(tenant, producer, epoch, present.values().copied().min().unwrap_or(first_k).min(first_k)).await?;
        }
        let rows: Vec<Row> = new.into_iter().enumerate().map(|(i, (record, line))| Row { stored: Stored { k: first_k + i as u64, record }, line: line.to_string() }).collect();
        through = through.max(first_k + rows.len() as u64 - 1);
        match stream {
            Stream::Records => store.insert(tenant, &intent.query_id, &rows).await?,
            _ => store.insert_samples(tenant, &intent.query_id, &rows).await?,
        }
        crash_if_told();
        written = Some(intent.query_id);
    }
    store.acknowledge(tenant, stream, producer, epoch, &arrived, through, written.as_deref()).await?;
    Ok(last_seq)
}

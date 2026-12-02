//! `infr-server load`: one host's records, played as many hosts and many times, stored directly
//! through the gateway's own storing, in batches of a stretch of the records' time each.
//!
//! What it stores is what `infr-replay` sends for the same file and the same playing, under
//! other producer IDs: the copies are made by `infr_model::v2::replay` for both. It skips the
//! agent's spool, sender and TLS, and the replay's clock, so an hour of thirty hosts is stored in
//! seconds, not minutes. The batches arrive in time order across hosts, as agents' would.

use infr_model::v2::replay::{Playing, as_host, named_objects, played};
use infr_model::v2::{Id128, Record};

use crate::gateway;
use crate::store::{Registry, Store, StoreError};

pub struct Load {
    pub hosts: usize,
    pub playing: Playing,
    /// How much of the records' own time one batch of one host holds.
    pub batch_ns: u64,
}

#[derive(Debug, Default)]
pub struct Loaded {
    pub records: u64,
    pub batches: u64,
}

/// Host `i`'s producer: the same on every load, so two loads of one file are the same hosts.
pub fn producer(i: usize) -> Id128 {
    Id128(0x1f0a_d000_0000_0000_0000_0000_0000_0000 | (i as u128 + 1))
}

/// Host `i`'s run in playing `n`: one run for every playing, or a run of its own each time.
pub fn epoch(i: usize, n: u64, restart: bool) -> Id128 {
    let first = Id128(producer(i).0.rotate_left(64) ^ 0xe0);
    if restart { Id128(first.0 ^ u128::from(n)) } else { first }
}

pub async fn load<S: Store + Registry>(store: &S, tenant: &str, records: &[Record], how: &Load) -> Result<Loaded, StoreError> {
    for i in 0..how.hosts {
        store.producer_bind(tenant, producer(i), &format!("loaded:{}", producer(i)), 0).await?;
    }
    let named = named_objects(records);
    let all = played(records, how.playing);
    let mut loaded = Loaded::default();
    let mut start = 0;
    while start < all.len() {
        // One stretch of time, within one playing: a run that restarts is never in a batch with the one before.
        let (n, from) = (all[start].0, all[start].1.wall_ns);
        let end = all[start..].iter().position(|(m, r)| *m != n || r.wall_ns.saturating_sub(from) >= how.batch_ns.max(1)).map_or(all.len(), |p| start + p);
        for i in 0..how.hosts {
            let (p, e) = (producer(i), epoch(i, n, how.playing.restart));
            let mine: Vec<Record> = all[start..end].iter().map(|(_, r)| as_host(r, p, e, &named)).collect();
            let lines: Vec<String> = mine.iter().map(|r| serde_json::to_string(r).expect("a record is JSON")).collect();
            let last_seq = mine.last().map_or(0, |r| r.seq);
            let batch: Vec<(Record, &str)> = mine.into_iter().zip(lines.iter().map(String::as_str)).collect();
            loaded.records += batch.len() as u64;
            loaded.batches += 1;
            gateway::store(store, tenant, crate::store::Stream::Records, p, e, batch, last_seq).await?;
        }
        start = end;
    }
    Ok(loaded)
}

/// Stores recorded lines as they are, with their own producers, runs, sequence numbers and
/// clocks: an agent's files, imported into one stream. Each run's lines go in order, `batch` at
/// a time, through the gateway's own storing. Producers are enrolled as they are found.
pub async fn import<S: Store + Registry>(store: &S, tenant: &str, lines: &[Record], stream: crate::store::Stream, batch: usize) -> Result<Loaded, StoreError> {
    let mut runs: std::collections::BTreeMap<(Id128, Id128), Vec<&Record>> = std::collections::BTreeMap::new();
    for r in lines {
        runs.entry((r.producer, r.epoch)).or_default().push(r);
    }
    let mut loaded = Loaded::default();
    for ((producer, epoch), mut run) in runs {
        store.producer_bind(tenant, producer, &format!("imported:{producer}"), 0).await?;
        run.sort_by_key(|r| r.seq);
        for chunk in run.chunks(batch.max(1)) {
            let text: Vec<String> = chunk.iter().map(|r| serde_json::to_string(r).expect("a record is JSON")).collect();
            let rows: Vec<(Record, &str)> = chunk.iter().map(|r| (*r).clone()).zip(text.iter().map(String::as_str)).collect();
            let last_seq = chunk[chunk.len() - 1].seq;
            loaded.records += rows.len() as u64;
            loaded.batches += 1;
            gateway::store(store, tenant, stream, producer, epoch, rows, last_seq).await?;
        }
    }
    Ok(loaded)
}

/// What loading a capture came to.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct CaptureLoaded {
    pub requests: u64,
    pub rows: u64,
    /// Requests the server would have refused, with the first reason.
    pub refused: u64,
    pub first_refusal: Option<String>,
    pub rejected_points: u64,
    /// The frames read, and the segments whose end was cut short.
    pub frames: u64,
    pub torn_segments: u64,
}

/// The sender a capture's frames of one sender name are stored as: the same on every load of a
/// capture of that name, so a load repeated stores nothing twice.
pub fn capture_sender(tenant: &str, name: &str, scope: &str) -> crate::store::Sender {
    let id = u128::from_str_radix(&crate::pki::fingerprint(format!("capture:{name}").as_bytes())[..32], 16).unwrap_or(1);
    crate::store::Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: scope.into(), project: None }
}

/// How far each playing is moved: the capture's length, and a second.
fn span_of(first_ns: u64, last_ns: u64) -> u64 {
    last_ns.saturating_sub(first_ns.min(last_ns)) + 1_000_000_000
}

/// Stores a capture's requests as they would have been stored when they came, `plays` times,
/// each playing later than the last by the capture's length, with its own trace IDs. Each frame
/// is stored under its own tenant and sender, and each sender is kept with `scope`, in the one form
/// a token's scope is kept in (a host's ID in lowercase): a sender kept before with another scope
/// refuses the load, before anything of it is stored.
pub async fn load_capture<S: Store + Registry>(store: &S, scope: &str, frames: &[crate::capture::Frame], plays: u64) -> Result<CaptureLoaded, String> {
    let scope = &crate::store::Scope::parse(scope)?.to_string();
    let (first, last) = (frames.iter().map(|f| f.received_ns).min().unwrap_or(0), frames.iter().map(|f| f.received_ns).max().unwrap_or(0));
    let span = span_of(first, last);
    let mut out = CaptureLoaded { frames: frames.len() as u64, ..CaptureLoaded::default() };
    keep_senders(store, scope, frames.iter().map(|f| (f.tenant.clone(), f.sender.clone())).collect()).await?;
    for play in 0..plays.max(1) {
        load_frames(store, scope, frames, span, play, &mut out).await.map_err(|e| format!("{e:?}"))?;
    }
    Ok(out)
}

/// Keeps every sender of a capture with `scope`, in one step, or refuses the load, keeping none,
/// when one was kept before with another: the rows it stored then are tied in the scope they
/// were loaded in.
async fn keep_senders<S: Store + Registry>(store: &S, scope: &str, senders: std::collections::BTreeSet<(String, String)>) -> Result<(), String> {
    let senders: Vec<crate::store::Sender> = senders.iter().map(|(tenant, name)| capture_sender(tenant, name, scope)).collect();
    match store.ingest_senders_keep(&senders).await.map_err(|e| format!("{e:?}"))? {
        None => Ok(()),
        Some((sender, kept)) => Err(format!("the capture's sender {} was loaded before with the scope {kept}: load it with that scope, not {scope}, or its rows would be tied in two scopes", sender.name)),
    }
}

/// The same from a capture's directory, holding one segment in memory at a time: once to find
/// the capture's length, then once a playing.
pub async fn load_capture_dir<S: Store + Registry>(store: &S, scope: &str, dir: &std::path::Path, plays: u64) -> Result<CaptureLoaded, String> {
    let scope = &crate::store::Scope::parse(scope)?.to_string();
    let segments = crate::capture::segments(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let read = |path: &std::path::Path| crate::capture::read_segment(path).map_err(|e| format!("{}: {e}", path.display()));
    let mut out = CaptureLoaded::default();
    let (mut first, mut last) = (u64::MAX, 0);
    let mut senders = std::collections::BTreeSet::new();
    for path in &segments {
        let (frames, cut) = read(path)?;
        for f in &frames {
            (first, last) = (first.min(f.received_ns), last.max(f.received_ns));
            senders.insert((f.tenant.clone(), f.sender.clone()));
        }
        out.frames += frames.len() as u64;
        out.torn_segments += u64::from(cut);
    }
    let span = span_of(first, last);
    keep_senders(store, scope, senders).await?;
    for play in 0..plays.max(1) {
        for path in &segments {
            let (frames, _) = read(path)?;
            load_frames(store, scope, &frames, span, play, &mut out).await.map_err(|e| format!("{e:?}"))?;
        }
    }
    Ok(out)
}

/// One playing of some frames, each moved by `span` times the play. Their senders are kept.
async fn load_frames<S: Store + Registry>(store: &S, scope: &str, frames: &[crate::capture::Frame], span: u64, play: u64, out: &mut CaptureLoaded) -> Result<(), StoreError> {
    use crate::otlp::{self, Signal};
    for frame in frames {
        let Some(signal) = Signal::from_path(&frame.path) else { continue };
        let sender = capture_sender(&frame.tenant, &frame.sender, scope);
        let decoded = otlp::unpack(&frame.body, Some(frame.encoding.as_str())).and_then(|body| otlp::decode(signal, &body).map(|d| (body, d)));
        let (body, mut decoded) = match decoded {
            Ok(d) => d,
            Err(e) => {
                out.refused += 1;
                out.first_refusal.get_or_insert(format!("{e:?}"));
                continue;
            }
        };
        otlp::shift(&mut decoded.rows, span * play, play);
        out.rows += decoded.rows.len() as u64;
        let digest = format!("{}:{play}", otlp::digest(signal, &body));
        let ingested = crate::otlp_http::ingest_as(store, &sender, signal, &digest, decoded, frame.received_ns + span * play).await?;
        out.rejected_points += ingested.rejected;
        out.requests += 1;
    }
    Ok(())
}

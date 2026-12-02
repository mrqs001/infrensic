//! A store in memory, for tests of everything above the store. It can be told to fail.

use std::collections::BTreeMap;
use std::sync::Mutex;

use infr_model::v2::Id128;

use infr_resolve::window::{Marks, Range};
use infr_resolve::{Rules, Stored};

use crate::otlp::AppRows;
use crate::store::{Base, Bound, Change, DashboardPage, DocKey, DocKind, Documents, Found, Guard, Head, HeadInfo, HeadRow, Intent, KeptDoc, Made, ProjectState, Put, Receipt, Registry, Revoke, Rotate, SenderRow, Row, SampleQuery, SampleRow, Sender, Store, StoreError, Stream, VersionMeta, earliest, put_outcome, remove_outcome, sample_rows};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    Insert,
    /// The records are stored and the acknowledgement is not: a server that stopped in between.
    Acknowledge,
    /// An app request's insert stores the first half of its rows, and fails.
    AppPartial,
    /// A read of the records of some runs' ranges fails.
    ReadRanges,
}

/// One app request as stored: its tenant, stream, position, sender, sequence number, when it came, and its rows.
struct AppRequest {
    tenant: String,
    stream: Stream,
    k: u64,
    sender: Sender,
    seq: u64,
    received_ns: u64,
    expired_before: u64,
    rows: AppRows,
}

#[derive(Default)]
struct State {
    next_k: BTreeMap<String, u64>,
    rows: Vec<(String, Row)>,
    samples: Vec<(String, SampleRow)>,
    /// The sequence numbers stored, by stream and epoch.
    stored: BTreeMap<(String, Stream, Id128, Id128), StoredRuns>,
    /// Inserts sent and not yet made final: tenant, what they are, and their positions.
    journal: BTreeMap<String, (String, Intent, u64, u64)>,
    /// What an open app insert's enrichers came to, by its query: counted when it is final as stored.
    pending: BTreeMap<String, crate::enrich::Tally>,
    /// What the enrichers came to, by tenant, for every insert final as stored.
    enriched: BTreeMap<String, crate::enrich::Tally>,
    /// How many heads of kept documents were read.
    docs_read: usize,
    /// The end of each tenant's published log, and the end of what has been acknowledged.
    published: BTreeMap<String, u64>,
    acked: BTreeMap<String, u64>,
    fail: Option<Fault>,
    /// A token's hash, with its tenant and the last second it is good for.
    tokens: BTreeMap<String, (String, u64)>,
    /// A producer's key and the end of its latest certificate.
    producers: BTreeMap<(String, Id128), (String, u64)>,
    app: Vec<AppRequest>,
    /// Positions whose insert stored less than it was given: never read.
    void: Vec<(String, u64, u64)>,
    /// A request's digest, with its sequence number, its answer and when it was first seen.
    receipts: BTreeMap<(String, Id128, Stream, String), (Receipt, u64)>,
    next_seq: BTreeMap<(String, Id128, Stream), u64>,
    /// An ingest token's hash, with its sender and whether it was revoked.
    ingest: BTreeMap<String, (Sender, bool)>,
    retention: crate::store::Retention,
    /// How many reads of runs' ranges were made, each a map's.
    ranges_read: usize,
    /// How many reads of a window's sources were made.
    sources_read: usize,
    /// How many reads of every sender of a tenant were made.
    senders_read: usize,
    /// Reads of samples wait here, when told to, until let through.
    held: Option<std::sync::Arc<Held>>,
    /// Reads of a project's head wait here once they have read, when told to, until let through.
    heads_held: Option<std::sync::Arc<Held>>,
    /// Reads of runs' ranges wait here, when told to, until let through.
    ranges_held: Option<std::sync::Arc<Held>>,
    /// Kept documents, by tenant and key: each head and its versions, the first at index 0.
    docs: BTreeMap<(String, DocKey), Kept>,
}

/// One kept document: whether its head is removed, what the head holds, and every version.
struct Kept {
    removed: bool,
    info: HeadInfo,
    versions: Vec<KeptDoc>,
}

impl Kept {
    fn row(&self) -> HeadRow {
        HeadRow { version: self.versions.len() as u64, removed: self.removed, landing: self.info.landing.clone() }
    }

    fn current(&self) -> Option<&KeptDoc> {
        self.versions.last()
    }
}

/// Reads of samples held until they are let through: how many wait now, and the most that did at once.
pub struct Held {
    gate: tokio::sync::Semaphore,
    now: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

impl Held {
    /// The reads waiting now.
    pub fn now(&self) -> usize {
        self.now.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The most that waited at once.
    pub fn most(&self) -> usize {
        self.most.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Lets every read through, those waiting and those to come.
    pub fn open(&self) {
        self.gate.close();
    }

    async fn wait(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.now.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(now, SeqCst);
        // Refused once the gate is open: then every read goes on.
        let _ = self.gate.acquire().await;
        self.now.fetch_sub(1, SeqCst);
    }
}

/// How many rows an app request's rows are, cut to the first `n`.
fn first_rows(rows: &AppRows, n: usize) -> AppRows {
    match rows {
        AppRows::Points(r) => AppRows::Points(r.iter().take(n).cloned().collect()),
        AppRows::Logs(r) => AppRows::Logs(r.iter().take(n).cloned().collect()),
        AppRows::Spans(r) => AppRows::Spans(r.iter().take(n).cloned().collect()),
    }
}

/// A line's time as every read takes it: its own, else when it was observed, else when its
/// request came, as ClickHouse's `event_ns` and `LogLine::of` take it.
fn line_time(row: &crate::otlp::LogRow, received_ns: u64) -> u64 {
    match crate::otlp::log_time(row) {
        0 => received_ns,
        t => t,
    }
}

/// The rows of an app request, which came at `received_ns`, whose time is between two times.
fn rows_between(rows: &AppRows, received_ns: u64, from_ns: u64, to_ns: u64) -> AppRows {
    let within = |t: u64| (from_ns..=to_ns).contains(&t);
    match rows {
        AppRows::Points(r) => AppRows::Points(r.iter().filter(|x| within(x.time_ns)).cloned().collect()),
        AppRows::Logs(r) => AppRows::Logs(r.iter().filter(|x| within(line_time(x, received_ns))).cloned().collect()),
        AppRows::Spans(r) => AppRows::Spans(r.iter().filter(|x| within(x.start_ns)).cloned().collect()),
    }
}

#[derive(Default)]
pub struct MemoryStore(Mutex<State>);

impl MemoryStore {
    /// The requests of an app stream stored up to K, none void, each once at its first K: as
    /// `read_app` takes them, with each one's K, when it came and its sender.
    fn requests_of(&self, tenant: &str, stream: Stream, k: u64) -> Vec<(u64, u64, Sender, AppRows, u64)> {
        let state = self.0.lock().unwrap();
        state.requests_in(tenant, stream, k, |_| true).into_iter().map(|r| (r.k, r.received_ns, r.sender.clone(), r.rows.clone(), r.expired_before)).collect()
    }

    /// Log lines up to K between two times, none past retention, each with its sender.
    fn log_lines(&self, tenant: &str, k: u64, from_ns: u64, to_ns: u64) -> Vec<crate::app_logs::LogLine> {
        let from_ns = from_ns.max(self.app_retention().horizon_ns(Stream::AppLogs, crate::otlp_http::now_ns()));
        let mut out = Vec::new();
        for (at, received, sender, rows, expired_before) in self.requests_of(tenant, Stream::AppLogs, k) {
            let from_ns = from_ns.max(expired_before);
            if let AppRows::Logs(rows) = rows {
                out.extend(rows.iter().enumerate().map(|(i, r)| crate::app_logs::LogLine { sender: Some(sender.id), ..crate::app_logs::LogLine::of(r, at, i as u32, received) }).filter(|l| (from_ns..=to_ns).contains(&l.time_ns)));
            }
        }
        out
    }

    /// Metric points up to K between two times, none past retention, of these sources when
    /// given: each by its own request's sender and its source ID.
    fn points_of(&self, tenant: &str, k: u64, from_ns: u64, to_ns: u64, sources: Option<&[crate::store::SourceKey]>) -> Vec<(Id128, crate::otlp::PointRow)> {
        let from_ns = from_ns.max(self.app_retention().horizon_ns(Stream::AppPoints, crate::otlp_http::now_ns()));
        let mut out = Vec::new();
        for (_, received, sender, rows, expired_before) in self.requests_of(tenant, Stream::AppPoints, k) {
            let from_ns = from_ns.max(expired_before);
            if let AppRows::Points(rows) = rows_between(&rows, received, from_ns, to_ns) {
                out.extend(rows.into_iter().filter(|r| crate::store::among(sources, Some(sender.id), r.origin.source_id)).map(|r| (sender.id, r)));
            }
        }
        out
    }

    /// Spans up to K between two times, none past retention, each with its sender.
    fn span_lines(&self, tenant: &str, k: u64, from_ns: u64, to_ns: u64) -> Vec<crate::app_logs::SpanLine> {
        let from_ns = from_ns.max(self.app_retention().horizon_ns(Stream::AppSpans, crate::otlp_http::now_ns()));
        let mut out = Vec::new();
        for (at, _, sender, rows, expired_before) in self.requests_of(tenant, Stream::AppSpans, k) {
            let from_ns = from_ns.max(expired_before);
            if let AppRows::Spans(rows) = rows {
                out.extend(rows.iter().enumerate().filter(|(_, r)| (from_ns..=to_ns).contains(&r.start_ns)).map(|(i, r)| crate::app_logs::SpanLine { sender: Some(sender.id), ..crate::app_logs::SpanLine::of(r, at, i as u32) }));
            }
        }
        out
    }
}

/// Whether a sample read asks for this subject: any it names exactly or by a prefix, or every one when it names none.
fn wanted(q: &SampleQuery, subject: &str) -> bool {
    match (&q.subjects, &q.subject_prefixes) {
        (None, None) => true,
        (exact, prefixes) => exact.as_ref().is_some_and(|e| e.iter().any(|x| x == subject)) || prefixes.as_ref().is_some_and(|p| p.iter().any(|p| subject.starts_with(p.as_str()))),
    }
}

impl State {
    /// The requests of an app stream stored up to K, none void, each once at its first K, of the
    /// senders `wanted` takes: where they are kept, copied by none.
    fn requests_in(&self, tenant: &str, stream: Stream, k: u64, wanted: impl Fn(&Sender) -> bool) -> Vec<&AppRequest> {
        Self::first_requests(self.visible_requests(tenant, stream, k).filter(|r| wanted(&r.sender)).collect())
    }

    fn visible_requests(&self, tenant: &str, stream: Stream, k: u64) -> impl Iterator<Item = &AppRequest> {
        self.app.iter().filter(move |r| r.tenant == tenant && r.stream == stream && r.k <= k &&
            !self.void.iter().any(|(t, a, b)| t == tenant && (*a..=*b).contains(&r.k)))
    }

    fn first_requests(mut found: Vec<&AppRequest>) -> Vec<&AppRequest> {
        // Both sorts are in place, including the first-copy proof for a byte-limited read.
        found.sort_unstable_by_key(|r| (r.sender.id, r.seq, r.k));
        found.dedup_by_key(|r| (r.sender.id, r.seq));
        found.sort_unstable_by_key(|r| r.k);
        found
    }

    /// One row for each sender of a tenant whose ID `wanted` takes: its live token's name and
    /// scope, when it has one.
    fn sender_rows(&self, tenant: &str, wanted: impl Fn(Id128) -> bool) -> Vec<SenderRow> {
        let mut by: BTreeMap<Id128, SenderRow> = BTreeMap::new();
        for (hash, (s, revoked)) in self.ingest.iter().filter(|(_, (s, _))| s.tenant == tenant && wanted(s.id)) {
            let kept = hash.starts_with("kept:");
            let row = by.entry(s.id).or_insert_with(|| SenderRow { sender: s.clone(), revoked: true, capture_only: true });
            if !revoked {
                row.sender = s.clone();
            }
            row.revoked &= *revoked;
            row.capture_only &= kept;
        }
        by.into_values().collect()
    }

    /// Publishes what has been acknowledged, up to the first open insert.
    fn republish(&mut self, tenant: &str, acked_through: u64) {
        let acked = self.acked.entry(tenant.to_string()).or_insert(0);
        *acked = (*acked).max(acked_through);
        let acked = *acked;
        let lowest_open = self.journal.values().filter(|(t, ..)| t == tenant).map(|(_, _, f, _)| *f).min();
        let end = self.published.entry(tenant.to_string()).or_insert(0);
        *end = (*end).max(lowest_open.map_or(acked, |f| acked.min(f - 1)));
    }
}

impl MemoryStore {
    pub fn set_app_retention(&self, retention: crate::store::Retention) {
        let mut state = self.0.lock().unwrap();
        let before = state.retention;
        let now = crate::otlp_http::now_ns();
        for r in &mut state.app {
            r.expired_before = r.expired_before.max(before.horizon_ns(r.stream, now));
        }
        state.retention = retention;
    }

    /// The next call of that kind fails, once.
    pub fn fail_next(&self, fault: Fault) {
        self.0.lock().unwrap().fail = Some(fault);
    }

    /// Every read of samples from now on waits until the answer is opened: for tests of how many
    /// run at once.
    pub fn hold_sample_reads(&self) -> std::sync::Arc<Held> {
        let held = std::sync::Arc::new(Held { gate: tokio::sync::Semaphore::new(0), now: Default::default(), most: Default::default() });
        self.0.lock().unwrap().held = Some(held.clone());
        held
    }

    /// Every read of a project's head from now on, once it has read, waits until the answer is
    /// opened: for tests of writes made between a read and the next.
    pub fn hold_head_reads(&self) -> std::sync::Arc<Held> {
        let held = std::sync::Arc::new(Held { gate: tokio::sync::Semaphore::new(0), now: Default::default(), most: Default::default() });
        self.0.lock().unwrap().heads_held = Some(held.clone());
        held
    }

    /// Every read of runs' ranges from now on, each a map's, waits until the answer is opened: for
    /// tests of how many maps are read at once.
    pub fn hold_range_reads(&self) -> std::sync::Arc<Held> {
        let held = std::sync::Arc::new(Held { gate: tokio::sync::Semaphore::new(0), now: Default::default(), most: Default::default() });
        self.0.lock().unwrap().ranges_held = Some(held.clone());
        held
    }

    async fn head_read(&self) {
        let held = self.0.lock().unwrap().heads_held.clone();
        if let Some(held) = held {
            held.wait().await;
        }
    }

    /// Every row written, counting a record once for each time it was stored.
    pub async fn rows(&self) -> usize {
        self.0.lock().unwrap().rows.len()
    }

    /// How many reads of runs' ranges have been made: one for each map an answer was made from.
    pub fn ranges_read(&self) -> usize {
        self.0.lock().unwrap().ranges_read
    }

    /// How many reads of a window's sources have been made: one for each placement or tie.
    pub fn sources_read(&self) -> usize {
        self.0.lock().unwrap().sources_read
    }

    /// How many reads of every sender of a tenant have been made: `ingest_senders`, and not a
    /// read of some of them.
    pub fn senders_read(&self) -> usize {
        self.0.lock().unwrap().senders_read
    }

    /// How many heads of kept documents have been read: a project's, for its enrichers, among them.
    pub fn docs_read(&self) -> usize {
        self.0.lock().unwrap().docs_read
    }

    fn failing(&self, fault: Fault) -> Result<(), StoreError> {
        let mut state = self.0.lock().unwrap();
        if state.fail == Some(fault) {
            state.fail = None;
            return Err(StoreError::Unavailable(format!("told to fail on {fault:?}")));
        }
        Ok(())
    }
}

#[derive(Default)]
struct StoredRuns(Vec<(u64, u64)>);

impl StoredRuns {
    fn note(&mut self, mut first: u64, mut last: u64) {
        if first > last { return }
        let begin = self.0.partition_point(|&(_, end)| end.saturating_add(1) < first);
        let end = self.0.partition_point(|&(start, _)| start <= last.saturating_add(1));
        if begin < end {
            first = first.min(self.0[begin].0);
            last = last.max(self.0[end - 1].1);
        }
        self.0.splice(begin..end, [(first, last)]);
    }
}

impl Store for MemoryStore {
    async fn stored_runs(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<Vec<(u64, u64)>, StoreError> {
        let state = self.0.lock().unwrap();
        let key = (tenant.to_string(), stream, producer, epoch);
        Ok(state.stored.get(&key).map(|runs| runs.0.iter().copied()
            .filter(|&(lo, hi)| lo <= last && hi >= first).collect()).unwrap_or_default())
    }

    async fn reserve(&self, tenant: &str, n: u64, intent: &Intent) -> Result<u64, StoreError> {
        let mut state = self.0.lock().unwrap();
        let next = state.next_k.entry(tenant.to_string()).or_insert(1);
        let first = *next;
        *next += n;
        state.journal.insert(intent.query_id.clone(), (tenant.to_string(), intent.clone(), first, first + n.max(1) - 1));
        Ok(first)
    }

    async fn reserve_app(&self, tenant: &str, intent: &Intent, pending: &crate::enrich::Tally) -> Result<u64, StoreError> {
        let first = self.reserve(tenant, 1, intent).await?;
        self.0.lock().unwrap().pending.insert(intent.query_id.clone(), pending.clone());
        Ok(first)
    }

    async fn enrich_counts(&self, tenant: &str) -> Result<crate::enrich::Tally, StoreError> {
        Ok(self.0.lock().unwrap().enriched.get(tenant).cloned().unwrap_or_default())
    }

    async fn insert(&self, tenant: &str, _query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
        self.failing(Fault::Insert)?;
        self.0.lock().unwrap().rows.extend(rows.iter().map(|row| (tenant.to_string(), row.clone())));
        Ok(())
    }

    async fn insert_samples(&self, tenant: &str, _query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
        self.failing(Fault::Insert)?;
        self.0.lock().unwrap().samples.extend(sample_rows(rows).into_iter().map(|row| (tenant.to_string(), row)));
        Ok(())
    }

    async fn app_receipt(&self, tenant: &str, sender: Id128, stream: Stream, digest: &str, rejected: u64, why: &str, now_ns: u64, accepted: u64, log_received_ns: Option<u64>) -> Result<Receipt, StoreError> {
        let mut state = self.0.lock().unwrap();
        state.receipts.retain(|_, (.., at)| now_ns.saturating_sub(*at) < crate::store::RECEIPT_NS);
        let key = (tenant.to_string(), sender, stream, digest.to_string());
        let scope = (tenant.to_string(), stream, sender, sender);
        let (seq, at, first_received_ns, new) = if let Some((previous, at)) = state.receipts.get(&key) {
            let seq = previous.seq;
            let first_received_ns = previous.first_received_ns.or(log_received_ns.map(|_| *at));
            let stored = state.stored.get(&scope).is_some_and(|runs| runs.0.iter().any(|&(a, b)| (a..=b).contains(&seq)));
            if previous.terminal || stored {
                return Ok(Receipt { first_received_ns, new: false, terminal: true, ..previous.clone() });
            }
            (seq, *at, first_received_ns, false)
        } else {
            let next = state.next_seq.entry((tenant.to_string(), sender, stream)).or_insert(0);
            let seq = *next;
            *next += 1;
            (seq, now_ns, log_received_ns, true)
        };
        let receipt = Receipt { seq, first_received_ns, rejected, why: why.into(), new, terminal: accepted == 0 };
        state.receipts.insert(key, (receipt.clone(), at));
        Ok(receipt)
    }

    async fn insert_app(&self, tenant: &str, _query_id: &str, sender: &Sender, seq: u64, k: u64, received_ns: u64, rows: &AppRows) -> Result<(), StoreError> {
        let partial = self.failing(Fault::AppPartial).is_err();
        self.failing(Fault::Insert)?;
        let stream = match rows {
            AppRows::Points(_) => Stream::AppPoints,
            AppRows::Logs(_) => Stream::AppLogs,
            AppRows::Spans(_) => Stream::AppSpans,
        };
        let kept = if partial { first_rows(rows, rows.len() / 2) } else { rows.clone() };
        self.0.lock().unwrap().app.push(AppRequest { tenant: tenant.to_string(), stream, k, sender: sender.clone(), seq, received_ns, expired_before: 0, rows: kept });
        if partial {
            return Err(StoreError::Unavailable("the insert stored half of its rows, as told".into()));
        }
        Ok(())
    }

    fn app_retention(&self) -> crate::store::Retention {
        self.0.lock().unwrap().retention
    }

    async fn app_sources(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64) -> Result<Result<Vec<crate::store::SourceSeen>, String>, StoreError> {
        self.0.lock().unwrap().sources_read += 1;
        let mut seen = Vec::new();
        for stream in [Stream::AppPoints, Stream::AppLogs, Stream::AppSpans] {
            let from_ns = from_ns.max(self.app_retention().horizon_ns(stream, crate::otlp_http::now_ns()));
            // Each source is named by the sender of its own request.
            for (_, received, sender, rows, expired_before) in self.requests_of(tenant, stream, k) {
                let from_ns = from_ns.max(expired_before);
                let one = |o: &crate::otlp::Origin, signal: &str, t: u64, path: Option<String>| crate::store::SourceSeen { source_id: o.source_id, sender_id: sender.id, sender: sender.name.clone(), service: o.service.clone(), resource: o.resource.clone(), log_path: path, signals: vec![signal.into()], rows: 1, first_ns: t, last_ns: t };
                match rows_between(&rows, received, from_ns, to_ns) {
                    AppRows::Points(r) => seen.extend(r.iter().map(|x| one(&x.origin, "metrics", x.time_ns, None))),
                    AppRows::Logs(r) => seen.extend(r.iter().map(|x| one(&x.origin, "logs", line_time(x, received), x.attrs.get("log.file.path").cloned()))),
                    AppRows::Spans(r) => seen.extend(r.iter().map(|x| one(&x.origin, "traces", x.start_ns, None))),
                }
            }
        }
        Ok(Ok(crate::store::merge_sources(seen)))
    }

    async fn app_sources_for(&self, tenant: &str, q: &crate::store::SourcesRead) -> Result<Result<crate::store::SourcesFound, String>, StoreError> {
        use std::collections::btree_map::Entry;
        // Read where the rows are kept, under the lock, as ClickHouse reads its parts: nothing is
        // copied but each source found, once, so the rows counted are the work done.
        let mut state = self.0.lock().unwrap();
        state.sources_read += 1;
        let state = &*state;
        let now = crate::otlp_http::now_ns();
        let senders: std::collections::BTreeSet<Id128> = q.senders.iter().copied().collect();
        let matches = |r: &BTreeMap<String, String>, o: &crate::otlp::Origin| r.iter().all(|(k, v)| o.resource.get(k) == Some(v));
        let (mut found, mut examined) = (Vec::new(), 0u64);
        for stream in [Stream::AppPoints, Stream::AppLogs, Stream::AppSpans] {
            let from_ns = q.from_ns.max(state.retention.horizon_ns(stream, now));
            // As ClickHouse reads: a sender's rows by its index, so another sender's request is
            // passed over unread unless a part takes a resource from any sender; and a
            // resource's in the rows of its service, which logs and spans are ordered by; every
            // metric point otherwise.
            let any = !q.resources.is_empty();
            let keyed = stream != Stream::AppPoints;
            let looked = |r: &BTreeMap<String, String>, o: &crate::otlp::Origin| !keyed || r.get("service.name").is_none_or(|s| o.service == *s || o.service.is_empty());
            // Each source once in a stream, grouped as its rows are read.
            let mut table: BTreeMap<(u64, Id128), crate::store::SourceSeen> = BTreeMap::new();
            for r in state.requests_in(tenant, stream, q.k, |s| any || senders.contains(&s.id)) {
                let from_ns = from_ns.max(r.expired_before);
                let mine = senders.contains(&r.sender.id);
                let mut row = |o: &crate::otlp::Origin, signal: &str, t: u64, path: Option<&String>| -> Result<(), String> {
                    if !(from_ns..=q.to_ns).contains(&t) || (!mine && !q.resources.iter().any(|r| looked(r, o))) {
                        return Ok(());
                    }
                    examined += 1;
                    if examined > q.max_rows {
                        return Err(crate::store::too_many_rows(q.max_rows));
                    }
                    if mine || q.resources.iter().any(|r| matches(r, o)) {
                        match table.entry((o.source_id, r.sender.id)) {
                            Entry::Occupied(mut e) => {
                                let s = e.get_mut();
                                (s.rows, s.first_ns, s.last_ns) = (s.rows + 1, s.first_ns.min(t), s.last_ns.max(t));
                            }
                            Entry::Vacant(e) => {
                                e.insert(crate::store::SourceSeen { source_id: o.source_id, sender_id: r.sender.id, sender: r.sender.name.clone(), service: o.service.clone(), resource: o.resource.clone(), log_path: path.cloned(), signals: vec![signal.into()], rows: 1, first_ns: t, last_ns: t });
                            }
                        }
                        if table.len() > q.max_sources {
                            return Err(crate::store::too_many_sources(q.max_sources));
                        }
                    }
                    Ok(())
                };
                let read = match &r.rows {
                    AppRows::Points(rows) => rows.iter().try_for_each(|x| row(&x.origin, "metrics", x.time_ns, None)),
                    AppRows::Logs(rows) => rows.iter().try_for_each(|x| row(&x.origin, "logs", line_time(x, r.received_ns), x.attrs.get("log.file.path"))),
                    AppRows::Spans(rows) => rows.iter().try_for_each(|x| row(&x.origin, "traces", x.start_ns, None)),
                };
                if let Err(why) = read {
                    return Ok(Err(why));
                }
            }
            found.extend(table.into_values());
        }
        let sources = crate::store::merge_sources(found);
        if sources.len() > q.max_sources {
            return Ok(Err(crate::store::too_many_sources(q.max_sources)));
        }
        Ok(Ok(crate::store::SourcesFound { sources, examined_rows: examined }))
    }

    async fn app_label_values(&self, tenant: &str, q: &crate::store::LabelValuesRead) -> Result<Result<crate::store::LabelValues, String>, StoreError> {
        let rows = self.points_of(tenant, q.k, q.from_ns, q.to_ns, q.sources.as_deref());
        let mut by: BTreeMap<String, std::collections::BTreeSet<(Id128, u64)>> = BTreeMap::new();
        for (sender, r) in rows.iter().filter(|(_, r)| q.names.iter().any(|f| f.matches(r))) {
            if let Some(v) = r.labels.get(&q.label) {
                by.entry(v.clone()).or_default().insert((*sender, r.stream_id));
            }
        }
        let mut values: Vec<crate::store::LabelValue> = by.into_iter().map(|(value, streams)| crate::store::LabelValue { value, streams: streams.len() as u64 }).collect();
        let truncated = values.len() > q.limit;
        values.truncate(q.limit);
        Ok(Ok(crate::store::LabelValues { values, truncated }))
    }

    async fn app_metric_names(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64, sources: Option<&[crate::store::SourceKey]>) -> Result<Result<Vec<crate::store::MetricName>, String>, StoreError> {
        let rows = self.points_of(tenant, k, from_ns, to_ns, sources);
        let mut by: BTreeMap<String, (String, String, std::collections::BTreeSet<String>, std::collections::BTreeSet<(Id128, u64)>, std::collections::BTreeSet<String>)> = BTreeMap::new();
        for (sender, r) in rows {
            let e = by.entry(r.name.clone()).or_insert_with(|| (format!("{:?}", r.kind).to_lowercase(), r.unit.clone(), Default::default(), Default::default(), Default::default()));
            e.2.extend(r.labels.keys().cloned());
            e.3.insert((sender, r.stream_id));
            e.4.insert(r.unit.clone());
        }
        Ok(Ok(by.into_iter().take(crate::store::MAX_NAMES + 1).map(|(name, (kind, unit, keys, streams, units))| crate::store::MetricName { name, kind, unit, units: units.into_iter().collect(), label_keys: keys.into_iter().collect(), streams: streams.len() as u64 }).collect()))
    }

    async fn read_points(&self, tenant: &str, q: &crate::store::PointsRead) -> Result<Result<Vec<crate::app_metrics::Stream>, String>, StoreError> {
        let state = self.0.lock().unwrap();
        let from = q.from_ns.max(state.retention.horizon_ns(Stream::AppPoints, crate::otlp_http::now_ns()));
        let mut requests = Vec::new();
        for r in state.visible_requests(tenant, Stream::AppPoints, q.k) {
            if crate::store::next_bytes(&requests) > q.byte_limit() {
                return Ok(Err(crate::store::DECODED_LIMIT.into()));
            }
            requests.push(r);
        }
        let mut heap = requests.capacity() * std::mem::size_of::<&AppRequest>();
        let requests = State::first_requests(requests);
        let empty = BTreeMap::new();
        let pattern = q.name_pattern.as_ref().and_then(|p| regex_lite::Regex::new(&format!("^(?:{p})$")).ok());
        let mut heads = BTreeMap::new();
        let mut cores = Vec::new();
        for request in requests {
            let AppRows::Points(rows) = &request.rows else { continue };
            let sender = request.sender.id;
            let from = from.max(request.expired_before);
            for r in rows.iter().filter(|r| (from..=q.to_ns).contains(&r.time_ns) && crate::store::among(q.sources.as_deref(), Some(sender), r.origin.source_id))
                .filter(|r| q.names.iter().any(|f| f.matches(r)) || pattern.as_ref().is_some_and(|p| p.is_match(&r.name)))
                .filter(|r| {
                let own = |f: &str| match f {
                    "service" => r.origin.service.clone(),
                    "__name__" => r.name.clone(),
                    _ => String::new(),
                };
                q.wheres.iter().all(|c| c.holds(&own, &r.labels, &empty, &r.origin.resource, true)) && (q.ors.is_empty() || q.ors.iter().any(|c| c.holds(&own, &r.labels, &empty, &r.origin.resource, true)))
            }) {
                let key = (sender, r.stream_id);
                heap += 8 * (r.bounds.len() + r.counts.len()) + 16 * (usize::from(!r.bounds.is_empty()) + usize::from(!r.counts.is_empty()));
                if heap + crate::store::next_bytes(&cores) > q.byte_limit() {
                    return Ok(Err(crate::store::DECODED_LIMIT.into()));
                }
                heads.entry(key).or_insert(r);
                if heads.len() > crate::store::MAX_STREAMS {
                    return Ok(Err(format!("the question matches more than {} series: narrow it", crate::store::MAX_STREAMS)));
                }
                let max_points = q.max_points.unwrap_or(crate::store::MAX_POINTS);
                if cores.len() == max_points {
                    return Ok(Err(crate::store::too_many_points(max_points)));
                }
                cores.push(crate::store::Core::of(sender, r));
            }
        }
        cores.sort_by_key(|p| (p.stream.1, p.stream.0, p.time_ns));
        Ok(crate::store::read_streams(cores.into_iter(), &heads, q.byte_limit()))
    }

    async fn read_logs(&self, tenant: &str, q: &crate::app_logs::LogsRead) -> Result<Result<Vec<crate::app_logs::LogLine>, String>, StoreError> {
        Ok(Ok(crate::app_logs::page(self.log_lines(tenant, q.filter.k, q.filter.from_ns, q.filter.to_ns), q)))
    }

    async fn log_stats(&self, tenant: &str, q: &crate::app_logs::StatsRead) -> Result<Result<crate::app_logs::Stats, String>, StoreError> {
        Ok(crate::app_logs::stats(&self.log_lines(tenant, q.filter.k, q.filter.from_ns, q.filter.to_ns), q))
    }

    async fn log_values(&self, tenant: &str, q: &crate::app_logs::ValuesRead) -> Result<Result<crate::app_logs::Values, String>, StoreError> {
        Ok(Ok(crate::app_logs::values(&self.log_lines(tenant, q.filter.k, q.filter.from_ns, q.filter.to_ns), q)))
    }

    async fn read_traces(&self, tenant: &str, q: &crate::app_logs::TracesRead) -> Result<Result<crate::app_logs::Traces, String>, StoreError> {
        let from = q.filter.from_ns.max(self.app_retention().horizon_ns(Stream::AppSpans, crate::otlp_http::now_ns()));
        let spans = self.span_lines(tenant, q.filter.k, q.filter.from_ns.saturating_sub(crate::app_logs::TRACE_MARGIN_NS), q.filter.to_ns.saturating_add(crate::app_logs::TRACE_MARGIN_NS));
        Ok(Ok(crate::app_logs::traces(&spans, q, from)))
    }

    async fn read_trace(&self, tenant: &str, q: &crate::app_logs::TraceRead) -> Result<Result<Vec<crate::app_logs::SpanLine>, String>, StoreError> {
        Ok(Ok(crate::app_logs::trace(self.span_lines(tenant, q.filter.k, q.filter.from_ns, q.filter.to_ns), q)))
    }

    async fn read_app(&self, tenant: &str, stream: Stream, k: u64, from_ns: u64, to_ns: u64) -> Result<AppRows, StoreError> {
        let from_ns = from_ns.max(self.app_retention().horizon_ns(stream, crate::otlp_http::now_ns()));
        let mut out = match stream {
            Stream::AppLogs => AppRows::Logs(Vec::new()),
            Stream::AppSpans => AppRows::Spans(Vec::new()),
            _ => AppRows::Points(Vec::new()),
        };
        for (_, received, _, rows, expired_before) in self.requests_of(tenant, stream, k) {
            let from_ns = from_ns.max(expired_before);
            match (&mut out, rows_between(&rows, received, from_ns, to_ns)) {
                (AppRows::Points(o), AppRows::Points(x)) => o.extend(x),
                (AppRows::Logs(o), AppRows::Logs(x)) => o.extend(x),
                (AppRows::Spans(o), AppRows::Spans(x)) => o.extend(x),
                _ => {}
            }
        }
        Ok(out)
    }

    async fn read_samples(&self, tenant: &str, q: &SampleQuery) -> Result<Vec<SampleRow>, StoreError> {
        let held = self.0.lock().unwrap().held.clone();
        if let Some(held) = held {
            held.wait().await;
        }
        let state = self.0.lock().unwrap();
        let mut rows: Vec<SampleRow> = state
            .samples
            .iter()
            .filter(|(t, r)| t == tenant && r.k <= q.k && q.producer.is_none_or(|p| r.producer == p) && wanted(q, &r.subject) && (q.from_wall_ns..=q.to_wall_ns).contains(&r.wall_ns))
            .map(|(_, r)| r.clone())
            .collect();
        rows.sort_by_key(|r| r.k);
        let mut seen = std::collections::BTreeSet::new();
        rows.retain(|r| seen.insert((r.producer, r.epoch, r.seq, r.metric.clone())));
        rows.sort_by(|a, b| (&a.subject, &a.metric, a.wall_ns).cmp(&(&b.subject, &b.metric, b.wall_ns)));
        if let Some(limit) = q.limit {
            rows.truncate(limit);
        }
        Ok(rows)
    }

    async fn present(&self, tenant: &str, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<BTreeMap<u64, u64>, StoreError> {
        let state = self.0.lock().unwrap();
        let mut out: BTreeMap<u64, u64> = BTreeMap::new();
        for (_, row) in state.rows.iter().filter(|(t, row)| t == tenant && row.stored.record.producer == producer && row.stored.record.epoch == epoch && (first..=last).contains(&row.stored.record.seq)) {
            let k = out.entry(row.stored.record.seq).or_insert(row.stored.k);
            *k = (*k).min(row.stored.k);
        }
        Ok(out)
    }

    async fn enlist(&self, _tenant: &str, _producer: Id128, _epoch: Id128, _first_k: u64) -> Result<(), StoreError> {
        // Every row is at hand: the roster is the rows.
        Ok(())
    }

    async fn settle(&self, tenant: &str) -> Result<(), StoreError> {
        // An insert here has finished, whether or not it stored anything: what it stored is noted.
        let mut state = self.0.lock().unwrap();
        let open: Vec<(String, Intent, u64, u64)> = state.journal.iter().filter(|(_, (t, ..))| t == tenant).map(|(id, (_, intent, first, last))| (id.clone(), intent.clone(), *first, *last)).collect();
        for (id, intent, first, last) in open {
            if intent.stream.is_app() {
                // Counted by its rows: one sequence number, all of them or it is void.
                let stored: usize = state.app.iter().filter(|r| r.tenant == tenant && r.stream == intent.stream && (first..=last).contains(&r.k)).map(|r| r.rows.len()).sum();
                let pending = state.pending.remove(&id).unwrap_or_default();
                if stored as u64 == intent.rows {
                    state.stored.entry((tenant.to_string(), intent.stream, intent.producer, intent.epoch)).or_default().note(intent.first_seq, intent.first_seq);
                    state.enriched.entry(tenant.to_string()).or_default().extend(&pending);
                } else {
                    state.void.push((tenant.to_string(), first, last));
                }
                state.journal.remove(&id);
                state.republish(tenant, last);
                continue;
            }
            let seqs: std::collections::BTreeSet<u64> = match intent.stream {
                Stream::Records => state.rows.iter().filter(|(t, r)| t == tenant && (first..=last).contains(&r.stored.k)).map(|(_, r)| r.stored.record.seq).collect(),
                _ => state.samples.iter().filter(|(t, r)| t == tenant && (first..=last).contains(&r.k)).map(|(_, r)| r.seq).collect(),
            };
            // All of it, or it is as if nothing was stored: in memory an insert is never cut short.
            if seqs.len() as u64 == last - first + 1 {
                let noted = state.stored.entry((tenant.to_string(), intent.stream, intent.producer, intent.epoch)).or_default();
                for (lo, hi) in crate::store::runs(seqs) { noted.note(lo, hi); }
            }
            state.journal.remove(&id);
            state.republish(tenant, last);
        }
        Ok(())
    }

    async fn published(&self, tenant: &str) -> Result<u64, StoreError> {
        Ok(self.0.lock().unwrap().published.get(tenant).copied().unwrap_or(0))
    }

    async fn marks(&self, tenant: &str, k: u64, _v: u64, _rules: &Rules) -> Result<Marks, StoreError> {
        let stored: Vec<Stored> = self.read(tenant, Some(k)).await?;
        Ok(Marks::from_records(&stored, k))
    }

    async fn latest_scans(&self, tenant: &str, k: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
        Ok(infr_resolve::latest_scans(&self.read(tenant, Some(k)).await?))
    }

    async fn latest_host_samples(&self, tenant: &str, k: u64, from_ns: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
        let host = serde_json::to_string(&infr_model::v2::Subject::Host).unwrap_or_default();
        let mut latest: BTreeMap<Id128, u64> = BTreeMap::new();
        for (_, r) in self.0.lock().unwrap().samples.iter().filter(|(t, r)| t == tenant && r.k <= k && r.wall_ns >= from_ns && r.subject == host) {
            let slot = latest.entry(r.producer).or_default();
            *slot = (*slot).max(r.wall_ns);
        }
        Ok(latest)
    }

    async fn read_ranges(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> Result<Vec<Stored>, StoreError> {
        self.failing(Fault::ReadRanges)?;
        let held = {
            let mut state = self.0.lock().unwrap();
            state.ranges_read += 1;
            state.ranges_held.clone()
        };
        if let Some(held) = held {
            held.wait().await;
        }
        let stored: Vec<Stored> = self.read(tenant, Some(k)).await?;
        Ok(stored.into_iter().filter(|s| ranges.get(&(s.record.producer, s.record.epoch)).is_some_and(|r| r.keeps(s.record.seq))).collect())
    }

    async fn acknowledge(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, runs: &[(u64, u64)], through_k: u64, query_id: Option<&str>) -> Result<(), StoreError> {
        self.failing(Fault::Acknowledge)?;
        let mut state = self.0.lock().unwrap();
        if let Some(id) = query_id {
            state.journal.remove(id);
            if let Some(pending) = state.pending.remove(id) {
                state.enriched.entry(tenant.to_string()).or_default().extend(&pending);
            }
        }
        // Never past an insert that may still store something.
        state.republish(tenant, through_k);
        let set = state.stored.entry((tenant.to_string(), stream, producer, epoch)).or_default();
        for &(first, last) in runs {
            set.note(first, last);
        }
        Ok(())
    }

    async fn read_lines(&self, tenant: &str, up_to_k: Option<u64>) -> Result<Vec<Row>, StoreError> {
        let rows = self.0.lock().unwrap().rows.iter().filter(|(t, row)| t == tenant && up_to_k.is_none_or(|k| row.stored.k <= k)).map(|(_, row)| row.clone()).collect();
        Ok(earliest(rows))
    }
}

impl Registry for MemoryStore {
    async fn token_add(&self, tenant: &str, hash: &str, expires_s: u64) -> Result<(), StoreError> {
        self.0.lock().unwrap().tokens.insert(hash.to_string(), (tenant.to_string(), expires_s));
        Ok(())
    }

    async fn token_take(&self, hash: &str, now_s: u64) -> Result<Option<String>, StoreError> {
        let mut state = self.0.lock().unwrap();
        Ok(state.tokens.remove(hash).filter(|(_, expires_s)| *expires_s > now_s).map(|(tenant, _)| tenant))
    }

    async fn producer_bind(&self, tenant: &str, producer: Id128, key_hash: &str, cert_ends_s: u64) -> Result<Bound, StoreError> {
        let mut state = self.0.lock().unwrap();
        let entry = state.producers.entry((tenant.to_string(), producer)).or_insert_with(|| (key_hash.to_string(), cert_ends_s));
        if entry.0 != key_hash {
            return Ok(Bound::OtherKey);
        }
        entry.1 = cert_ends_s;
        Ok(Bound::Enrolled)
    }

    async fn producers(&self, tenant: &str) -> Result<Vec<Id128>, StoreError> {
        Ok(self.0.lock().unwrap().producers.keys().filter(|(t, _)| t == tenant).map(|(_, p)| *p).collect())
    }

    async fn ingest_token_make(&self, sender: &Sender, hash: &str) -> Result<Made, StoreError> {
        let mut state = self.0.lock().unwrap();
        if let Some((live, _)) = state.ingest.values().find(|(s, revoked)| !revoked && s.tenant == sender.tenant && s.name == sender.name) {
            return Ok(Made::NameTaken { project: live.project.clone() });
        }
        state.ingest.insert(hash.to_string(), (sender.clone(), false));
        Ok(Made::Made)
    }

    async fn ingest_token_rotate(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, hash: &str) -> Result<Rotate, StoreError> {
        let mut state = self.0.lock().unwrap();
        let Some((old, (live, _))) = state.ingest.iter().find(|(_, (s, revoked))| !revoked && s.tenant == tenant && s.name == name && s.project.as_deref() == project) else { return Ok(Rotate::Missing) };
        if live.id != sender {
            return Ok(Rotate::OtherSender);
        }
        let (old, live) = (old.clone(), live.clone());
        if let Some(entry) = state.ingest.get_mut(&old) {
            entry.1 = true;
        }
        state.ingest.insert(hash.to_string(), (live, false));
        Ok(Rotate::Rotated)
    }

    async fn ingest_token_revoke(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, last: bool) -> Result<Revoke, StoreError> {
        let mut state = self.0.lock().unwrap();
        let live = |s: &Sender, revoked: bool| !revoked && s.tenant == tenant && s.project.as_deref() == project;
        let Some((hash, (found, _))) = state.ingest.iter().find(|(_, (s, revoked))| live(s, *revoked) && s.name == name) else { return Ok(Revoke::Missing) };
        if found.id != sender {
            return Ok(Revoke::OtherSender);
        }
        let hash = hash.clone();
        if project.is_some() && !last && state.ingest.values().filter(|(s, revoked)| live(s, *revoked)).count() == 1 {
            return Ok(Revoke::LastLive);
        }
        if let Some(entry) = state.ingest.get_mut(&hash) {
            entry.1 = true;
        }
        Ok(Revoke::Revoked)
    }

    async fn ingest_sender(&self, hash: &str) -> Result<Option<Sender>, StoreError> {
        Ok(self.0.lock().unwrap().ingest.get(hash).filter(|(_, revoked)| !revoked).map(|(s, _)| s.clone()))
    }

    async fn ingest_senders(&self, tenant: &str) -> Result<Vec<SenderRow>, StoreError> {
        let mut state = self.0.lock().unwrap();
        state.senders_read += 1;
        Ok(state.sender_rows(tenant, |_| true))
    }

    async fn project_tokens(&self, tenant: &str, project: &str, after: Option<Id128>, limit: usize) -> Result<Vec<SenderRow>, StoreError> {
        let mut rows: Vec<SenderRow> = self.0.lock().unwrap().senders(tenant).into_values().filter(|r| r.sender.project.as_deref() == Some(project) && !r.capture_only).collect();
        let order = |r: &SenderRow| (r.sender.name.clone(), r.revoked, r.sender.id);
        rows.sort_by_key(order);
        // After the sender named, where it is now; after one not of the project, nothing.
        let from = match after {
            None => 0,
            Some(id) => rows.iter().position(|r| r.sender.id == id).map_or(rows.len(), |at| at + 1),
        };
        Ok(rows.into_iter().skip(from).take(limit).collect())
    }

    async fn project_state(&self, tenant: &str, project: &str) -> Result<Option<ProjectState>, StoreError> {
        // Under one lock: every count is of one moment.
        let found = {
            let mut state = self.0.lock().unwrap();
            state.docs_read += 1;
            match state.head(tenant, &DocKey::project(project)) {
                Head::Live(meta, info) => {
                    let live_tokens = state.senders(tenant).values().filter(|r| r.sender.project.as_deref() == Some(project) && !r.revoked).count() as u64;
                    let dashboards = state.docs.iter().filter(|((t, k), kept)| t == tenant && k.kind == DocKind::Dashboard && k.project == project && !kept.removed && kept.current().is_some()).count() as u64;
                    let landing = state.head(tenant, &DocKey::dashboard(project, info.landing.as_deref().unwrap_or_default()));
                    Some(ProjectState { meta, info, live_tokens, dashboards, landing })
                }
                _ => None,
            }
        };
        self.head_read().await;
        Ok(found)
    }

    async fn ingest_senders_for(&self, tenant: &str, project: &str, scopes: &[String]) -> Result<Vec<SenderRow>, StoreError> {
        Ok(self.0.lock().unwrap().sender_rows(tenant, |_| true).into_iter().filter(|r| r.sender.project.as_deref() == Some(project) || scopes.contains(&r.sender.scope)).collect())
    }

    async fn ingest_senders_by_id(&self, tenant: &str, ids: &[Id128]) -> Result<Vec<SenderRow>, StoreError> {
        Ok(self.0.lock().unwrap().sender_rows(tenant, |id| ids.contains(&id)))
    }

    async fn ingest_senders_keep(&self, senders: &[Sender]) -> Result<Option<(Sender, String)>, StoreError> {
        // Revoked from the start: no token's hash is this. Kept again, it keeps its first scope.
        let mut state = self.0.lock().unwrap();
        let hash = |s: &Sender| format!("kept:{}:{}", s.tenant, s.id);
        let other = |kept: &Sender, s: &Sender| crate::store::canonical_scope(&kept.scope) != crate::store::canonical_scope(&s.scope);
        if let Some((sender, (kept, _))) = senders.iter().find_map(|s| state.ingest.get(&hash(s)).filter(|(kept, _)| other(kept, s)).map(|k| (s, k))) {
            return Ok(Some((sender.clone(), kept.scope.clone())));
        }
        for sender in senders {
            state.ingest.entry(hash(sender)).or_insert_with(|| (sender.clone(), true));
        }
        Ok(None)
    }

    async fn producer_key(&self, tenant: &str, producer: Id128) -> Result<Option<String>, StoreError> {
        Ok(self.0.lock().unwrap().producers.get(&(tenant.to_string(), producer)).map(|(key, _)| key.clone()))
    }
}

impl State {
    /// What a write finds: its project's head, its own, and the landing's.
    fn found(&self, tenant: &str, key: &DocKey, text: &str, guard: &Guard) -> Found {
        let head = |k: &DocKey| self.docs.get(&(tenant.to_string(), k.clone()));
        Found {
            project: head(&key.of_project()).map(Kept::row),
            doc: head(key).map(Kept::row),
            same_text: head(key).and_then(Kept::current).is_some_and(|d| d.text == text),
            landing_live: guard.landing.as_deref().is_none_or(|slug| head(&DocKey::dashboard(&key.project, slug)).is_some_and(|d| !d.removed)),
        }
    }

    /// Stores version `version` of a document, live or removed, and gives what is known of it.
    fn keep(&mut self, tenant: &str, key: &DocKey, version: u64, text: &str, info: Option<&HeadInfo>, change: &Change) -> VersionMeta {
        let removed = info.is_none();
        let meta = VersionMeta { version, author: change.author.clone(), note: change.note.clone(), at_ns: change.at_ns, bytes: text.len() as u64, removed };
        let kept = self.docs.entry((tenant.to_string(), key.clone())).or_insert_with(|| Kept { removed, info: HeadInfo::default(), versions: Vec::new() });
        kept.removed = removed;
        if let Some(info) = info {
            kept.info = info.clone();
        }
        kept.versions.push(KeptDoc { meta: meta.clone(), text: text.to_string() });
        meta
    }
}

impl Documents for MemoryStore {
    async fn doc_put(&self, tenant: &str, key: &DocKey, base: Base, text: &str, info: &HeadInfo, guard: &Guard, change: &Change) -> Result<Put, StoreError> {
        let mut state = self.0.lock().unwrap();
        let found = state.found(tenant, key, text, guard);
        let current = || state.docs.get(&(tenant.to_string(), key.clone())).and_then(Kept::current).map(|d| d.meta.clone());
        match put_outcome(key, base, guard, &found, current) {
            Err(put) => Ok(put),
            Ok(version) => Ok(Put::Stored(state.keep(tenant, key, version, text, Some(info), change))),
        }
    }

    async fn doc_make_project(&self, tenant: &str, name: &str, text: &str, info: &HeadInfo, starter: Option<(&str, &HeadInfo)>, change: &Change) -> Result<Put, StoreError> {
        let mut state = self.0.lock().unwrap();
        let key = DocKey::project(name);
        let guard = Guard { project_version: None, landing: if starter.is_none() { info.landing.clone() } else { None } };
        let found = state.found(tenant, &key, text, &guard);
        if let Err(put) = put_outcome(&key, Base::New, &guard, &found, || None) {
            return Ok(put);
        }
        let meta = state.keep(tenant, &key, 1, text, Some(info), change);
        if let Some((slug, head)) = starter {
            let made = Change { author: crate::store::STARTER_AUTHOR.into(), note: crate::store::STARTER_NOTE.into(), at_ns: change.at_ns };
            state.keep(tenant, &DocKey::dashboard(name, slug), 1, &crate::store::starter_text(name, &head.title), Some(head), &made);
        }
        Ok(Put::Stored(meta))
    }

    async fn doc_remove(&self, tenant: &str, key: &DocKey, base: u64, change: &Change) -> Result<Put, StoreError> {
        let mut state = self.0.lock().unwrap();
        let found = state.found(tenant, key, "", &Guard::default());
        match remove_outcome(key, base, &found) {
            Err(put) => Ok(put),
            Ok(version) => Ok(Put::Stored(state.keep(tenant, key, version, "", None, change))),
        }
    }

    async fn doc_head(&self, tenant: &str, key: &DocKey) -> Result<Head, StoreError> {
        let head = {
            let mut state = self.0.lock().unwrap();
            state.docs_read += 1;
            state.head(tenant, key)
        };
        if key.kind == DocKind::Project {
            self.head_read().await;
        }
        Ok(head)
    }

    async fn doc_get(&self, tenant: &str, key: &DocKey, version: u64) -> Result<Option<KeptDoc>, StoreError> {
        let state = self.0.lock().unwrap();
        Ok(state.docs.get(&(tenant.to_string(), key.clone())).and_then(|k| k.versions.iter().find(|d| d.meta.version == version)).cloned())
    }

    async fn doc_versions(&self, tenant: &str, key: &DocKey, before: Option<u64>, limit: usize) -> Result<Vec<VersionMeta>, StoreError> {
        let state = self.0.lock().unwrap();
        let Some(kept) = state.docs.get(&(tenant.to_string(), key.clone())) else { return Ok(Vec::new()) };
        Ok(kept.versions.iter().rev().filter(|d| before.is_none_or(|b| d.meta.version < b)).take(limit).map(|d| d.meta.clone()).collect())
    }

    async fn doc_list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<(DocKey, VersionMeta, HeadInfo)>, StoreError> {
        Ok(self.0.lock().unwrap().list(tenant, kind, project, after, limit))
    }

    async fn doc_dashboards(&self, tenant: &str, project: &str, after: Option<&str>, limit: usize) -> Result<Option<DashboardPage>, StoreError> {
        // Under one lock: the head and the page are of one moment.
        let page = {
            let mut state = self.0.lock().unwrap();
            state.docs_read += 1;
            match state.head(tenant, &DocKey::project(project)) {
                Head::Live(meta, info) => Some(DashboardPage { meta, info, dashboards: state.list(tenant, DocKind::Dashboard, Some(project), after, limit) }),
                _ => None,
            }
        };
        self.head_read().await;
        Ok(page)
    }
}

impl State {
    fn head(&self, tenant: &str, key: &DocKey) -> Head {
        match self.docs.get(&(tenant.to_string(), key.clone())) {
            None => Head::Missing,
            Some(kept) => match kept.current() {
                None => Head::Missing,
                Some(d) if kept.removed => Head::Removed(d.meta.clone()),
                Some(d) => Head::Live(d.meta.clone(), kept.info.clone()),
            },
        }
    }

    fn list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> Vec<(DocKey, VersionMeta, HeadInfo)> {
        let by = |k: &DocKey| if kind == DocKind::Project { k.project.clone() } else { k.slug.clone() };
        let mut out: Vec<(DocKey, VersionMeta, HeadInfo)> = self
            .docs
            .iter()
            .filter(|((t, k), kept)| t == tenant && k.kind == kind && !kept.removed && project.is_none_or(|p| k.project == p) && after.is_none_or(|a| by(k).as_str() > a))
            .filter_map(|((_, k), kept)| Some((k.clone(), kept.current()?.meta.clone(), kept.info.clone())))
            .collect();
        out.sort_by(|a, b| (a.0.project.as_str(), by(&a.0)).cmp(&(b.0.project.as_str(), by(&b.0))));
        out.truncate(limit);
        out
    }

    /// Every sender of a tenant, one row each, by its ID: its live token's sender, when it has one.
    fn senders(&self, tenant: &str) -> BTreeMap<Id128, SenderRow> {
        let mut by: BTreeMap<Id128, SenderRow> = BTreeMap::new();
        for (hash, (s, revoked)) in self.ingest.iter().filter(|(_, (s, _))| s.tenant == tenant) {
            let kept = hash.starts_with("kept:");
            let row = by.entry(s.id).or_insert_with(|| SenderRow { sender: s.clone(), revoked: true, capture_only: true });
            if !revoked {
                row.sender = s.clone();
            }
            row.revoked &= *revoked;
            row.capture_only &= kept;
        }
        by
    }
}

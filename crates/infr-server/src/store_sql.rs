//! The real store: records in ClickHouse, positions in PostgreSQL.
//!
//! ClickHouse keeps every record as the line it arrived as, with its place in the log. It is
//! spoken to over its HTTP interface. PostgreSQL keeps the two things that have to change in
//! a transaction: the next free position of each tenant's log, and how far each epoch is
//! acknowledged.

use std::time::Duration;

use infr_model::v2::{Id128, Record};
use infr_resolve::Stored;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio_postgres::NoTls;

use std::collections::{BTreeMap, BTreeSet};

use infr_resolve::Rules;
use infr_resolve::window::{Marks, Range, RunMarks, ScanMark};

use crate::store::{Base, Bound, Change, DashboardPage, DocKey, DocKind, Documents, Found, Guard, Head, HeadInfo, HeadRow, Intent, KeptDoc, Made, ProjectState, Put, Registry, Revoke, Rotate, SenderRow, Row, SampleQuery, SampleRow, Store, StoreError, Stream, VersionMeta, earliest, put_outcome, remove_outcome};

pub struct SqlStore {
    http: reqwest::Client,
    clickhouse: String,
    clickhouse_password: String,
    postgres_url: String,
    /// One connection, made again when it is found closed.
    postgres: Mutex<Option<tokio_postgres::Client>>,
    /// This store is a gateway's, and holds the database's one gateway claim on its connection.
    gateway: std::sync::atomic::AtomicBool,
    retention: std::sync::RwLock<Option<crate::store::Retention>>,
    /// Document writes take one of these before they open a connection of their own.
    doc_permits: tokio::sync::Semaphore,
    /// Connections open for document writes now, and the most at once.
    doc_open: std::sync::atomic::AtomicUsize,
    doc_peak: std::sync::atomic::AtomicUsize,
    /// Where a test holds writes once they have their locks.
    pause: std::sync::Mutex<Option<std::sync::Arc<Pause>>>,
    /// Where a test holds an acknowledgment, inside its transaction, once the journal's row is deleted.
    ack_pause: std::sync::Mutex<Option<std::sync::Arc<Pause>>>,
    /// Where a test holds a read once it has read a project's head.
    head_pause: std::sync::Mutex<Option<std::sync::Arc<Pause>>>,
    /// How many reads of a window's sources were made.
    sources_read: std::sync::atomic::AtomicUsize,
    /// How many rows the reads that count them examined, as ClickHouse said.
    rows_read: std::sync::atomic::AtomicU64,
    /// Every ClickHouse request takes one of these while it is in flight; with how many are in
    /// flight now, and the most at once.
    requests: tokio::sync::Semaphore,
    requests_open: std::sync::atomic::AtomicUsize,
    requests_peak: std::sync::atomic::AtomicUsize,
    /// Each run's first record and last boot time at a K, as `marks` reads them, by when made.
    run_ends: std::sync::Mutex<Vec<(String, std::time::Instant, RunEnds)>>,
    /// Whether the 5-minute rollup tables (`app_points_5m`, `metric_samples_5m`) exist in ClickHouse.
    has_points_5m: std::sync::atomic::AtomicBool,
    has_samples_5m: std::sync::atomic::AtomicBool,
    /// Sliding cache of parsed `infrensic_records` per active `(tenant, producer, epoch)` run so
    /// 30s live refreshes fetch only `seq > max_seq` deltas instead of re-reading 75k rows.
    record_runs: std::sync::Mutex<BTreeMap<(String, Id128, Id128), CachedRun>>,
    /// Incremental in-memory index of `kind IN ('scan', 'coverage')` records per `(tenant, producer, epoch)`
    /// run so `marks()` and `latest_scans()` resolve in < 1ms instead of scanning 1.2M records in ClickHouse.
    scan_index: std::sync::Mutex<BTreeMap<(String, String, String), RunScanIndex>>,
    /// Serializes cold/delta fills of `scan_index` so concurrent dashboard queries coalesce into one read.
    scan_index_sync: Mutex<()>,
    /// Per `(tenant, table)` cache proving whether PostgreSQL's current `void_range` snapshot has
    /// zero committed rows in ClickHouse so 5m rollups and `RunScanIndex` stay enabled after restarts.
    void_clean: std::sync::Mutex<BTreeMap<(String, &'static str), (String, bool)>>,
}

/// Incremental scan/coverage index for one `(tenant, producer, epoch)` run.
#[derive(Default)]
struct RunScanIndex {
    first: Option<(Record, u64)>,
    max_seq: u64,
    max_k: u64,
    last_boot_ns: u64,
    checked_k: u64,
    synced_at: Option<std::time::Instant>,
    /// `seq -> (scan_first_seq, scan_started_boot_ns, min_k)`
    scans: BTreeMap<u64, (u64, u64, u64)>,
    /// `seq -> min_k`
    coverages: BTreeMap<u64, u64>,
}

const MAX_SCAN_INDEX_RUNS: usize = 32;

/// Sliding in-memory window of parsed records for one active `(tenant, producer, epoch)` run.
#[derive(Default)]
struct CachedRun {
    void_snapshot: String,
    first: Option<Stored>,
    coverage: BTreeMap<u64, Stored>,
    window: BTreeMap<u64, Stored>,
    window_from_seq: u64,
    window_max_seq: u64,
    window_max_k: u64,
}

const MAX_CACHED_RUNS: usize = 8;
const MAX_CACHED_RECORDS_PER_RUN: usize = 200_000;

/// At most this many ClickHouse requests of one store are in flight at once; the rest wait their
/// turn. A question's maps are read at up to 12 moments, each over every run that covers it, and
/// questions arrive together: unbounded, a page's first refresh over 50 runs would send hundreds
/// at once, past what ClickHouse takes. Each read holds some MiB of ClickHouse's memory while it
/// runs: on the lab's ClickHouse, in 2 GiB, a placement's maps over 50 runs went past its memory
/// at 32 at once, and were answered at 16.
pub const CLICKHOUSE_REQUESTS: usize = 16;
const CLICKHOUSE_TIMEOUT: Duration = Duration::from_secs(30);

/// A run's first record and the boot time of its last, as they stood at a K: none when it had
/// none then. The same for every moment a question builds a map at, so read once for all of them.
type RunEnds = std::sync::Arc<tokio::sync::OnceCell<Option<(Record, u64)>>>;
/// At most this many runs' ends are kept, each for as long as a map built from them is.
const RUN_ENDS: usize = 1024;
const RUN_ENDS_FOR: Duration = Duration::from_secs(60);

/// Writes held after their locks, until let go: for tests of writes that wait for each other.
pub struct Pause {
    arrived: tokio::sync::Semaphore,
    gate: tokio::sync::Semaphore,
}

impl Pause {
    pub fn new() -> std::sync::Arc<Pause> {
        std::sync::Arc::new(Pause { arrived: tokio::sync::Semaphore::new(0), gate: tokio::sync::Semaphore::new(0) })
    }

    /// Waits until a write has taken its locks and stopped.
    pub async fn reached(&self) {
        if let Ok(arrived) = self.arrived.acquire().await {
            arrived.forget();
        }
    }

    /// Lets every write go on, those held and those to come.
    pub fn go(&self) {
        self.gate.close();
    }

    async fn hold(&self) {
        self.arrived.add_permits(1);
        let _ = self.gate.acquire().await;
    }
}

/// A connection counted open for as long as this lives.
struct Open<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> Open<'a> {
    fn new(now: &'a std::sync::atomic::AtomicUsize, peak: &std::sync::atomic::AtomicUsize) -> Open<'a> {
        let n = now.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        peak.fetch_max(n, std::sync::atomic::Ordering::SeqCst);
        Open(now)
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The claim one gateway holds on a database for as long as its connection lives.
const GATEWAY_LOCK: i64 = 4_703_102;

/// The class of the locks token steps take in turn, each on its project, or its name for a token
/// of no project: `pg_advisory_xact_lock(TOKEN_LOCKS, hashtext(key))`.
const TOKEN_LOCKS: i32 = 4_703_103;

/// The class of the locks a write of a document of no project takes first, in place of its
/// project's head: Everything's map places. Two first writes of one then take turns, and the
/// second finds the first's: `pg_advisory_xact_lock(DOC_LOCKS, hashtext(tenant, kind, slug))`.
const DOC_LOCKS: i32 = 4_703_104;

const CLICKHOUSE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS infrensic_records (
    tenant LowCardinality(String),
    k UInt64,
    producer String,
    epoch String,
    seq UInt64,
    boot_ns UInt64,
    wall_ns UInt64,
    kind LowCardinality(String),
    -- For a scan record: when it began and its first record. They place an answer's range.
    scan_started_boot_ns UInt64,
    scan_first_seq UInt64,
    line String CODEC(ZSTD(3))
,
    -- So that a run's marks are found without reading the run: granules with no record of a
    -- kind, and granules of scans that all began before a time, are passed over.
    INDEX kinds kind TYPE set(32) GRANULARITY 1,
    INDEX scan_starts scan_started_boot_ns TYPE minmax GRANULARITY 1
) ENGINE = MergeTree ORDER BY (tenant, producer, epoch, seq, k)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1";

/// Samples: one row per value, each carrying its line's run, sequence number and position, so
/// which lines of a batch are stored is the distinct sequence numbers, as for records. Ordered
/// for reading one subject's series. Not partitioned: a batch is then one part, stored whole or
/// not at all, even when it spans midnight.
const CLICKHOUSE_SAMPLES: &str = "CREATE TABLE IF NOT EXISTS metric_samples (
    tenant LowCardinality(String),
    producer String,
    epoch String,
    seq UInt64 CODEC(Delta, ZSTD(1)),
    k UInt64 CODEC(Delta, ZSTD(1)),
    boot_id LowCardinality(String),
    boot_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    wall_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    subject String,
    metric LowCardinality(String),
    value Float64 CODEC(Gorilla, ZSTD(1)),
    note String CODEC(ZSTD(3)),
    -- An insert whose outcome is unknown is found by its positions.
    INDEX ks k TYPE minmax GRANULARITY 1
) ENGINE = MergeTree ORDER BY (tenant, producer, subject, metric, wall_ns)";

/// 5-minute AggregatingMergeTree rollup for `metric_samples` so multi-day and multi-week host/pod
/// CPU & memory charts execute in tens of milliseconds.
const CLICKHOUSE_SAMPLES_5M: &str = "CREATE TABLE IF NOT EXISTS metric_samples_5m (
    tenant LowCardinality(String),
    producer String,
    subject String,
    metric LowCardinality(String),
    bucket_ns UInt64 CODEC(DoubleDelta, ZSTD(1)),
    first_wall AggregateFunction(min, UInt64),
    last_wall AggregateFunction(max, UInt64),
    first_val AggregateFunction(argMin, Float64, UInt64),
    last_val AggregateFunction(argMax, Float64, UInt64),
    first_boot AggregateFunction(argMin, UInt64, UInt64),
    last_boot AggregateFunction(argMax, UInt64, UInt64),
    boot_id AggregateFunction(any, String),
    epoch AggregateFunction(any, String),
    max_k AggregateFunction(max, UInt64)
) ENGINE = AggregatingMergeTree
PARTITION BY toYYYYMMDD(toDateTime(intDiv(bucket_ns, 1000000000)))
ORDER BY (tenant, producer, subject, metric, bucket_ns)
TTL toDateTime(intDiv(bucket_ns, 1000000000)) + toIntervalDay(35)";

const CLICKHOUSE_SAMPLES_5M_MV: &str = "CREATE MATERIALIZED VIEW IF NOT EXISTS metric_samples_5m_mv TO metric_samples_5m AS
SELECT
    tenant,
    producer,
    subject,
    metric,
    intDiv(wall_ns, 300000000000) * 300000000000 AS bucket_ns,
    minState(wall_ns) AS first_wall,
    maxState(wall_ns) AS last_wall,
    argMinState(value, wall_ns) AS first_val,
    argMaxState(value, wall_ns) AS last_val,
    argMinState(boot_ns, wall_ns) AS first_boot,
    argMaxState(boot_ns, wall_ns) AS last_boot,
    anyState(boot_id) AS boot_id,
    anyState(epoch) AS epoch,
    maxState(k) AS max_k
FROM metric_samples
WHERE note = ''
GROUP BY tenant, producer, subject, metric, bucket_ns";

/// Notes that the log is acknowledged through `$2` and publishes it as far as no insert still in
/// the journal is below. In an UPDATE, `acked_k` on the right is the value before.
const REPUBLISH: &str = "UPDATE log_position SET acked_k = GREATEST(acked_k, $2::bigint), published_k = GREATEST(published_k, LEAST(GREATEST(acked_k, $2::bigint), (SELECT min(first_k) - 1 FROM insert_journal WHERE tenant = $1))) WHERE tenant = $1";

/// A run's range is one read in this order.
const SORTING_KEY: &str = "tenant, producer, epoch, seq, k";

const ROSTER_RUN: &str = "tenant = {tenant:String} AND producer = {producer:String} AND epoch = {epoch:String}";

/// How a read of samples runs: a granule at a time, and each block written out before the next
/// is formatted. Formatted in parallel, several blocks of the answer are held at once.
const SAMPLES_READ: &str = "max_block_size = 8192, output_format_parallel_formatting = 0";

/// What one question of samples may take of ClickHouse's memory: 128 MiB, so that no question
/// takes the whole server, whatever else runs. Past 32 MiB a sort or a group goes on disk, by
/// this threshold and not by how much memory the server has free: a read of every producer's
/// samples is sorted whole. Past 128 MiB the question is refused.
const SAMPLES_LIMITS: &str = "max_memory_usage = 134217728, max_bytes_before_external_sort = 33554432, max_bytes_ratio_before_external_sort = 0, max_bytes_before_external_group_by = 33554432, max_bytes_ratio_before_external_group_by = 0";

/// ClickHouse reads a String parameter as one escaped TSV field. Quotes are ordinary bytes.
fn string_param(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains(['\\', '\t', '\n']) {
        value.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").into()
    } else {
        value.into()
    }
}

// A table made before the settings were: an insert is on disk, and its part's directory too, before ClickHouse answers.
const CLICKHOUSE_DURABLE: &str = "ALTER TABLE infrensic_records MODIFY SETTING fsync_after_insert = 1, fsync_part_directory = 1";
const CLICKHOUSE_INDEXES: [&str; 2] = [
    "ALTER TABLE infrensic_records ADD INDEX IF NOT EXISTS kinds kind TYPE set(32) GRANULARITY 1",
    "ALTER TABLE infrensic_records ADD INDEX IF NOT EXISTS scan_starts scan_started_boot_ns TYPE minmax GRANULARITY 1",
];

// Two servers starting together must not both make the tables: the lock makes them take turns.
// It is held to the end of the transaction these statements are, so the second sees what the
// first made. A lock given back before that would let it in while the tables are still unseen.
const POSTGRES_SCHEMA: &str = concat!("
    BEGIN;
    SELECT pg_advisory_xact_lock(4703101);
    CREATE TABLE IF NOT EXISTS log_position (tenant text PRIMARY KEY, next_k bigint NOT NULL);
    -- Every insert, written before it is sent and taken out when its outcome is final.
    CREATE TABLE IF NOT EXISTS insert_journal (tenant text NOT NULL, query_id text PRIMARY KEY, stream text NOT NULL, producer text NOT NULL, epoch text NOT NULL, first_seq bigint NOT NULL, last_seq bigint NOT NULL, first_k bigint NOT NULL, last_k bigint NOT NULL);
    -- Positions given to an insert that did not store all it was given. Whatever is found under
    -- them, now or later, is never read: a request that reaches ClickHouse after the insert was
    -- made final cannot change an answer already given. Its lines are sent again.
    CREATE TABLE IF NOT EXISTS void_range (tenant text NOT NULL, first_k bigint NOT NULL, last_k bigint NOT NULL, PRIMARY KEY (tenant, first_k));
    -- Replaced by the journal. Only the lab ever had rows in it.
    DROP TABLE IF EXISTS uncertain_insert;
    CREATE TABLE IF NOT EXISTS run_roster (tenant text NOT NULL, producer text NOT NULL, epoch text NOT NULL, first_k bigint NOT NULL, PRIMARY KEY (tenant, producer, epoch));
    ALTER TABLE log_position ADD COLUMN IF NOT EXISTS published_k bigint NOT NULL DEFAULT 0;
    -- The end of what has been acknowledged. Published is that, as far as no open insert is below.
    ALTER TABLE log_position ADD COLUMN IF NOT EXISTS acked_k bigint NOT NULL DEFAULT 0;
    UPDATE log_position SET acked_k = published_k WHERE acked_k < published_k;
    -- The sequence numbers stored, as runs, per stream: record 0 and sample 0 of a run are two.
    CREATE TABLE IF NOT EXISTS stored_range (tenant text NOT NULL, producer text NOT NULL, epoch text NOT NULL, stream text NOT NULL, first_seq bigint NOT NULL, last_seq bigint NOT NULL, PRIMARY KEY (tenant, producer, epoch, stream, first_seq));
    DO $$ BEGIN
      IF to_regclass('epoch_run') IS NOT NULL THEN
        INSERT INTO stored_range SELECT tenant, producer, epoch, 'records', first_seq, last_seq FROM epoch_run ON CONFLICT DO NOTHING;
        DROP TABLE epoch_run;
      END IF;
    END $$;
    CREATE TABLE IF NOT EXISTS join_token (hash text PRIMARY KEY, tenant text NOT NULL, expires_s bigint NOT NULL, spent boolean NOT NULL DEFAULT false);
    CREATE TABLE IF NOT EXISTS producer (tenant text NOT NULL, producer text NOT NULL, key_hash text NOT NULL, enrolled_s bigint NOT NULL, cert_ends_s bigint NOT NULL, PRIMARY KEY (tenant, producer));
    -- An app request's insert is counted by its rows, not by its one sequence number. Added only
    -- when missing: an ALTER locks the table even when it changes nothing, and a gateway taking
    -- the journal and then the log's position would deadlock with this transaction.
    DO $$ BEGIN
      IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'insert_journal' AND column_name = 'expected_rows') THEN
        ALTER TABLE insert_journal ADD COLUMN expected_rows bigint NOT NULL DEFAULT 0;
      END IF;
    END $$;
    -- A request's digest, its sequence number and the answer it got: a retry within a day gets the same.
    CREATE TABLE IF NOT EXISTS app_receipt (tenant text NOT NULL, sender text NOT NULL, stream text NOT NULL, digest text NOT NULL, seq bigint NOT NULL, rejected bigint NOT NULL, why text NOT NULL, at_ns bigint NOT NULL, PRIMARY KEY (tenant, sender, stream, digest));
    CREATE INDEX IF NOT EXISTS app_receipt_at ON app_receipt (at_ns);
    CREATE TABLE IF NOT EXISTS app_seq (tenant text NOT NULL, sender text NOT NULL, stream text NOT NULL, next_seq bigint NOT NULL, PRIMARY KEY (tenant, sender, stream));
    CREATE TABLE IF NOT EXISTS ingest_token (hash text PRIMARY KEY, tenant text NOT NULL, name text NOT NULL, sender text NOT NULL, scope text NOT NULL, revoked boolean NOT NULL DEFAULT false);
    -- The project a token sends for, empty for none. Added only when missing, in this schema: a
    -- schema of the same database made before it may have it already.
    DO $$ BEGIN
      IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'ingest_token' AND column_name = 'project') THEN
        ALTER TABLE ingest_token ADD COLUMN project text NOT NULL DEFAULT '';
      END IF;
    END $$;
    -- One live token to a name. Tokens made before this may share one: the server does not start
    -- until one of them is revoked, and says how.
    DO $$ DECLARE dup record; BEGIN
      SELECT tenant, name, string_agg(DISTINCT sender, ' and ') AS senders INTO dup FROM ingest_token WHERE NOT revoked GROUP BY tenant, name HAVING count(*) > 1 ORDER BY tenant, name LIMIT 1;
      IF FOUND THEN
        RAISE EXCEPTION 'the tenant % has two live tokens named %, of the senders %: one live token to a name is kept from now on. Revoke one sender''s with: infr-server ingest-token-repair --revoke-sender ID --tenant %', dup.tenant, dup.name, dup.senders, dup.tenant;
      END IF;
    END $$;
    CREATE UNIQUE INDEX IF NOT EXISTS ingest_token_live_name ON ingest_token (tenant, name) WHERE NOT revoked;
    -- A project's tokens are listed and counted by the project, not the tenant.
    CREATE INDEX IF NOT EXISTS ingest_token_project ON ingest_token (tenant, project, sender);
    CREATE INDEX IF NOT EXISTS ingest_token_sender ON ingest_token (tenant, sender);
    -- A host's ID in a scope is kept in lowercase, as the server reads a scope and compares it:
    -- one written before in capitals, by a capture or an older collector, is written again.
    UPDATE ingest_token SET scope = lower(scope) WHERE scope ~ '^host:[0-9A-Fa-f]{32}$' AND scope <> lower(scope);
    -- Kept documents: a head for each, and each version's text as it was sent. A project's slug is empty.
    CREATE TABLE IF NOT EXISTS kept_doc (tenant text NOT NULL, kind text NOT NULL, project text NOT NULL, slug text NOT NULL, version bigint NOT NULL, removed boolean NOT NULL DEFAULT false, title text NOT NULL, landing text, count integer NOT NULL, PRIMARY KEY (tenant, kind, project, slug));
    CREATE TABLE IF NOT EXISTS kept_version (tenant text NOT NULL, kind text NOT NULL, project text NOT NULL, slug text NOT NULL, version bigint NOT NULL, document text NOT NULL, author text NOT NULL, note text NOT NULL, at_ns bigint NOT NULL, removed boolean NOT NULL DEFAULT false, PRIMARY KEY (tenant, kind, project, slug, version));
    -- What an open app insert's enrichers came to, written with its journal row; and what they
    -- came to for every insert made final as stored, moved there in the step that makes it so.
    CREATE TABLE IF NOT EXISTS enrich_pending (tenant text NOT NULL, query_id text NOT NULL, kind text NOT NULL, outcome text NOT NULL, n bigint NOT NULL, PRIMARY KEY (query_id, kind, outcome));
    CREATE TABLE IF NOT EXISTS enrich_count (tenant text NOT NULL, kind text NOT NULL, outcome text NOT NULL, n bigint NOT NULL, PRIMARY KEY (tenant, kind, outcome));
    COMMIT;
    -- Build the journal index after releasing log_position: an acknowledgment writes the
    -- journal before it publishes, and must be able to finish while this index waits.
    BEGIN;
    SELECT pg_advisory_xact_lock(4703101);
    CREATE INDEX IF NOT EXISTS insert_journal_tenant_first_k ON insert_journal (tenant, first_k);
    ", include_str!("store_control.sql"), "
    COMMIT;");

/// Moves an insert's pending outcomes into the counts, in the step that makes it final as stored.
const ENRICH_COUNTED: &str = "WITH moved AS (DELETE FROM enrich_pending WHERE query_id = $1 RETURNING tenant, kind, outcome, n) INSERT INTO enrich_count (tenant, kind, outcome, n) SELECT tenant, kind, outcome, sum(n)::bigint FROM moved GROUP BY tenant, kind, outcome ON CONFLICT (tenant, kind, outcome) DO UPDATE SET n = enrich_count.n + EXCLUDED.n";

/// A count a ClickHouse summary gives, which it writes as text.
fn summary_count(summary: &Option<serde_json::Value>, key: &str) -> Option<u64> {
    summary.as_ref()?.get(key).and_then(|w| w.as_str().and_then(|s| s.parse().ok()).or_else(|| w.as_u64()))
}

/// A table's sources among the rows `rows` picks, one row a source and sender, its rows counted
/// as every question reads them: each request once, at the first K it was stored at, and a copy
/// stored again under a later K left out whole. The copies are told apart by grouping, in the
/// one read of the rows, not by a second read of them. Its columns are named `{prefix}NAME`,
/// and its own names are none of the table's: an alias named as a column would stand for the
/// aggregate in WHERE.
fn sources_sql(table: &str, time: &str, path: &str, rows: &str, prefix: &str, minute: bool) -> String {
    let (m, mg) = if minute { (format!(", intDiv({time}, {MINUTE_NS}) AS c_m"), ", c_m") } else { (String::new(), "") };
    let copies = format!("SELECT source_id, producer, epoch, seq, k{m}, count() AS c_n, min({time}) AS c_f, max({time}) AS c_l, any(sender) AS c_s, any(service) AS c_v, any(resource) AS c_r, any({path}) AS c_p FROM {table} WHERE {rows} GROUP BY source_id, producer, epoch, seq, k{mg}");
    firsts_sql(&copies, prefix, minute)
}

/// A minute, in nanoseconds: the finest level of the rollup, and what its last read is by.
const MINUTE_NS: u64 = 60_000_000_000;

/// How far back from a window's end a stream's metadata is looked for first.
const META_RECENT_NS: u64 = 15 * MINUTE_NS;

/// Where the window's last minutes begin, in which streams' metadata is read first.
fn to_recent(from: u64, to: u64) -> u64 {
    to.saturating_sub(META_RECENT_NS).max(from)
}

/// The rows one app question may read: `app_logs::LIMITS`'s `max_rows_to_read`.
const APP_ROWS_READ: u64 = 100_000_000;

/// A table's sources among the rows `rows` picks in the window `from` to `to` (both in), as
/// `sources_sql` reads them, in one read: by the table's summary when it keeps one and `rows`
/// picks by what the summary keeps (`summarised`: the tenant, K and the senders, not a resource).
/// The summary holds each request's rows of each source in each bucket of time: a bucket wholly
/// in the window is counted from it. In a bucket the window cuts, a request's rows of a source are
/// placed by their first and last times when they lie wholly in it or wholly out; when they lie
/// on both sides of an end, those rows alone are read themselves. The two are joined before each
/// request's first copy is taken, so a source's rows are counted as the read of every row counts
/// them, and that read is never made beside the summary's.
fn sources_plan(stream: Stream, rows: &str, from: u64, to: u64, prefix: &str, summarised: bool, minute: bool) -> String {
    let (table, time) = (stream.table(), crate::store_app::time_column(stream));
    let path = crate::store_app::path_column(stream);
    let every_row = sources_sql(table, time, path.unwrap_or("''"), &format!("{rows} AND {time} BETWEEN {from} AND {to}"), prefix, minute);
    let Some(summary) = crate::store_app::summary(stream).filter(|_| summarised && from <= to) else { return every_row };
    let size = u128::from(summary.bucket_ns);
    let bucket = format!("intDiv({time}, {size})");
    let p = path.map(|p| format!("any({p})")).unwrap_or_else(|| "''".into());
    let (from_w, to_w) = (u128::from(from), u128::from(to));
    let (first, last) = (from_w / size, to_w / size);
    // The minute each bucket is in, when asked by minute: a bucket is never across two.
    let (bm, um, raw_m, um_g) = if minute { (format!(", intDiv({bucket}, {}) AS b_m", u128::from(MINUTE_NS) / size), ", b_m AS u_m", format!(", intDiv({time}, {MINUTE_NS}) AS u_m"), ", u_m") } else { (String::new(), "", String::new(), "") };
    // Each request's rows of a source in each bucket `which` picks: named apart from the table's columns.
    let buckets = |which: &str| format!("SELECT source_id, producer, epoch, seq, k, {bucket} AS b_b{bm}, count() AS b_n, min({time}) AS b_f, max({time}) AS b_l, any(sender) AS b_s, any(service) AS b_v, any(resource) AS b_r, {p} AS b_p FROM {table} WHERE {rows} AND {which} GROUP BY source_id, producer, epoch, seq, k, {bucket}");
    let inside = format!("b_f >= {from} AND b_l <= {to}");
    let across = format!("b_f <= {to} AND b_l >= {from} AND NOT ({inside})");
    let placed = format!("SELECT source_id, producer, epoch, seq, k{um}, b_n AS u_n, b_f AS u_f, b_l AS u_l, b_s AS u_s, b_v AS u_v, b_r AS u_r, b_p AS u_p FROM ({}) WHERE {inside}", buckets(&format!("{bucket} BETWEEN {first} AND {last}")));
    // The buckets the window cuts: its first unless it begins at the bucket's start, its last
    // unless it ends at the bucket's end.
    let cut: std::collections::BTreeSet<u128> = [(first, from_w % size != 0), (last, (to_w + 1) % size != 0)].into_iter().filter(|(_, cut)| *cut).map(|(b, _)| b).collect();
    let joined = if cut.is_empty() {
        placed
    } else {
        let cut = cut.iter().map(u128::to_string).collect::<Vec<_>>().join(",");
        // The requests whose rows of a source in a cut bucket lie on both sides of an end: their
        // rows of that bucket in the window, read themselves. None, mostly: then ClickHouse reads
        // no row of the table for them.
        let straddling = format!("SELECT producer, epoch, seq, k, source_id, b_b FROM ({}) WHERE {across}", buckets(&format!("{bucket} IN ({cut})")));
        let raw = format!("SELECT source_id, producer, epoch, seq, k{raw_m}, count() AS u_n, min({time}) AS u_f, max({time}) AS u_l, any(sender) AS u_s, any(service) AS u_v, any(resource) AS u_r, {p} AS u_p FROM {table} WHERE {rows} AND {time} BETWEEN {from} AND {to} AND {bucket} IN ({cut}) AND (producer, epoch, seq, k, source_id, {bucket}) IN ({straddling}) GROUP BY source_id, producer, epoch, seq, k{um_g}");
        format!("{placed} UNION ALL {raw}")
    };
    let cm = if minute { ", u_m AS c_m" } else { "" };
    let copies = format!("SELECT source_id, producer, epoch, seq, k{cm}, sum(u_n) AS c_n, min(u_f) AS c_f, max(u_l) AS c_l, any(u_s) AS c_s, any(u_v) AS c_v, any(u_r) AS c_r, any(u_p) AS c_p FROM ({joined}) GROUP BY source_id, producer, epoch, seq, k{}", if minute { ", c_m" } else { "" });
    firsts_sql(&copies, prefix, minute)
}

/// Each source's first copies of its requests, of these copies, as `sources_sql` takes them: and
/// of each minute apart, when asked by minute. A request's copies hold the same rows, so its first
/// copy in each minute is its first copy.
fn firsts_sql(copies: &str, prefix: &str, minute: bool) -> String {
    let m = if minute { ", c_m" } else { "" };
    let first = format!("SELECT source_id, producer{m}, argMin(c_n, k) AS r_n, argMin(c_f, k) AS r_f, argMin(c_l, k) AS r_l, any(c_s) AS r_s, any(c_v) AS r_v, any(c_r) AS r_r, any(c_p) AS r_p FROM ({copies}) GROUP BY source_id, producer, epoch, seq{m}");
    let said = if minute { format!(", c_m AS {prefix}minute") } else { String::new() };
    format!("SELECT source_id AS {prefix}source_id, producer AS {prefix}sender_id{said}, any(r_s) AS {prefix}sender, any(r_v) AS {prefix}service, any(r_r) AS {prefix}resource, any(r_p) AS {prefix}log_path, sum(r_n) AS {prefix}rows, min(r_f) AS {prefix}first_ns, max(r_l) AS {prefix}last_ns FROM ({first}) GROUP BY source_id, producer{m}")
}

/// Each form of a metric's name as a condition, with the kind it must be under that form.
fn forms_sql(names: &[crate::store::NameForm], params: &mut Vec<(String, String)>) -> String {
    let mut forms: Vec<String> = Vec::new();
    for (i, f) in names.iter().enumerate() {
        params.push((format!("n{i}"), f.name.clone()));
        forms.push(match f.only {
            None => format!("name = {{n{i}:String}}"),
            Some(crate::store::FormKind::MonotonicSum) => format!("(name = {{n{i}:String}} AND kind = 'sum' AND monotonic)"),
            Some(crate::store::FormKind::Histogram) => format!("(name = {{n{i}:String}} AND kind = 'histogram')"),
        });
    }
    if forms.is_empty() { "0".to_string() } else { format!("({})", forms.join(" OR ")) }
}

/// Every distinct selector in the parts, including those before or after a read's window.
fn stream_selectors(which: &str) -> String {
    let keys = crate::store_app::STREAM_KEYS;
    format!("SELECT {keys} FROM app_points WHERE tenant = {{tenant:String}} AND {which} GROUP BY {keys}")
}

/// Only these sources, when some are given: each its sender and its ID.
fn sources_in(sources: &Option<Vec<crate::store::SourceKey>>) -> String {
    crate::store::sources_sql(sources.as_deref())
}

fn unavailable(what: &str, e: impl std::fmt::Display) -> StoreError {
    StoreError::Unavailable(format!("{what}: {e}"))
}

/// An app question ClickHouse refused for one of its own limits, said in plain words. ClickHouse's
/// own words are for the server's log.
fn app_refusal(why: &str) -> Option<String> {
    let refused = crate::app_logs::over_limit(why)?;
    eprintln!("infr-server: an app question was refused: {why}");
    Some(refused)
}

/// Which sources a read of them takes: every source of these senders, and every source whose
/// resource has all of one of these attribute sets (an empty set matches every source).
struct Pick {
    senders: Vec<Id128>,
    resources: Vec<BTreeMap<String, String>>,
}

impl Pick {
    /// The condition on rows it reads by: the senders, by the index on them, when it takes no
    /// resource; else every row, and the resources are matched by each source's own.
    fn senders_sql(&self) -> String {
        if !self.resources.is_empty() {
            return String::new();
        }
        if self.senders.is_empty() {
            return " AND 0".into();
        }
        format!(" AND producer IN ({})", self.senders.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(","))
    }

    /// Whether it takes a source of this sender and resource. A key it asks must be held, as the
    /// memory store matches it: a missing key is no match for `env=""`.
    fn takes(&self, sender: Id128, resource: &BTreeMap<String, String>) -> bool {
        self.senders.contains(&sender) || self.resources.iter().any(|r| r.iter().all(|(key, value)| resource.get(key) == Some(value)))
    }
}

/// `RowBinary` bytes, read from `at`: each value `None` when the bytes end before it does.
pub(crate) struct Bin<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Bin<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let b = self.bytes.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(b)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take::<8>().map(u64::from_le_bytes)
    }

    fn f64(&mut self) -> Option<f64> {
        self.take::<8>().map(f64::from_le_bytes)
    }

    fn bool(&mut self) -> Option<bool> {
        self.take::<1>().map(|b| b[0] != 0)
    }

    /// An array's length, as LEB128.
    fn len(&mut self) -> Option<usize> {
        let (mut n, mut shift) = (0u64, 0);
        loop {
            let b = self.take::<1>()?[0];
            n |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return usize::try_from(n).ok();
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }

    fn array(&mut self) -> Option<&'a [[u8; 8]]> {
        let size = self.len()?.checked_mul(8)?;
        let end = self.at.checked_add(size)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(bytes.as_chunks::<8>().0)
    }

    fn str(&mut self) -> Option<&'a str> {
        let len = self.len()?;
        let end = self.at.checked_add(len)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        std::str::from_utf8(bytes).ok()
    }
}

/// A source's rows of one bucket of a level of the rollup, as `rolled_sources` reads them.
#[derive(Deserialize)]
struct Group {
    g_producer: String,
    g_source: u64,
    g_b: u64,
    g_n: u64,
    g_f: u64,
    g_l: u64,
    g_k0: u64,
    g_k1: u64,
    g_requests: u64,
    g_copies: u64,
    #[serde(default)]
    g_sender: String,
    #[serde(default)]
    g_service: String,
    #[serde(default)]
    g_resource: BTreeMap<String, String>,
    #[serde(default)]
    g_path: String,
}

#[derive(Deserialize)]
struct Clocks {
    wall_ns: u64,
    boot_ns: u64,
}

#[derive(Deserialize)]
struct Stray {
    producer: String,
    epoch: String,
    first_k: u64,
    last_k: u64,
    seqs: Vec<u64>,
}

#[derive(Deserialize)]
struct SeqK {
    seq: u64,
    first_k: u64,
}

#[derive(Deserialize)]
struct LineOnly {
    line: String,
}

#[derive(Deserialize)]
struct ScanRow {
    seq: u64,
    scan_first_seq: u64,
    scan_started_boot_ns: u64,
}

fn scan_marks(text: &str) -> Result<Vec<ScanMark>, StoreError> {
    text.lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str::<ScanRow>(l).map(|r| ScanMark { first_seq: r.scan_first_seq, seq: r.seq, started_boot_ns: r.scan_started_boot_ns }).map_err(|e| unavailable("reading a stored row", e))).collect()
}

#[derive(Deserialize)]
struct StoredLine {
    k: u64,
    line: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Schema {
    Empty,
    /// Made by an older release, or by a preparation that stopped before its marker: this table
    /// is not there yet.
    Unfinished(&'static str),
    Previous,
    Current,
}

fn missing(database: &str, object: &str, name: &str) -> StoreError {
    StoreError::Unavailable(format!("{database} is missing {object} {name}: restore a matched cold backup"))
}

const PG_COLUMNS: &[(&str, &str)] = &[
    ("log_position", "tenant next_k published_k acked_k"),
    ("insert_journal", "tenant query_id stream producer epoch first_seq last_seq first_k last_k expected_rows"),
    ("void_range", "tenant first_k last_k"),
    ("run_roster", "tenant producer epoch first_k"),
    ("stored_range", "tenant producer epoch stream first_seq last_seq"),
    ("join_token", "hash tenant expires_s spent"),
    ("producer", "tenant producer key_hash enrolled_s cert_ends_s"),
    ("app_receipt", "receipt_scope seq at_ns rejected digest why empty_reply first_received_ns"),
    ("app_seq", "tenant sender stream next_seq receipt_scope"),
    ("ingest_token", "hash tenant name sender scope revoked project"),
    ("kept_doc", "tenant kind project slug version removed title landing count"),
    ("kept_version", "tenant kind project slug version document author note at_ns removed"),
    ("enrich_pending", "tenant query_id kind outcome n"),
    ("enrich_count", "tenant kind outcome n"),
];

const PG_OBJECTS: [(&str, &str); 2] = [
    ("index", "app_receipt_at ingest_token_live_name ingest_token_project ingest_token_sender insert_journal_tenant_first_k"),
    ("function", "infr_receipt_key infr_note_range infr_claim_receipt"),
];

const CH_COLUMNS: &[(Stream, &str, &str)] = &[
    (Stream::Records, "tenant k producer epoch seq boot_ns wall_ns kind scan_started_boot_ns scan_first_seq line", "kinds scan_starts"),
    (Stream::Samples, "tenant producer epoch seq k boot_id boot_ns wall_ns subject metric value note", "ks"),
    (Stream::AppPoints, "name unit kind temporality monotonic scope scope_version stream_id time_ns start_ns no_value value bounds counts count sum labels", "ks senders source_tenants"),
    (Stream::AppLogs, "time_ns observed_ns event_ns severity_number severity_text event_name body attrs trace_id span_id", "ks senders source_tenants receipt_clock_time"),
    (Stream::AppSpans, "trace_id span_id parent_span_id name kind start_ns duration_ns status_code status_message attrs event_times event_names event_attrs", "ks senders traces source_tenants"),
];

/// The declarations, read in one catalog request and without reading parts or stored facts.
struct ClickHouseCatalog {
    tables: BTreeMap<String, String>,
    objects: BTreeSet<(String, String, String)>,
}

impl ClickHouseCatalog {
    fn check(&self, kind: &str, table: &str, name: &str) -> Result<(), StoreError> {
        if self.objects.contains(&(kind.into(), table.into(), name.into())) {
            Ok(())
        } else {
            Err(missing("ClickHouse", kind, &format!("{table}.{name}")))
        }
    }

    fn complete(&self) -> Result<(), StoreError> {
        for &(stream, columns, indexes) in CH_COLUMNS {
            let table = stream.table();
            let common = if stream.is_app() { "tenant sender producer epoch seq k ordinal received_ns service resource source_id" } else { "" };
            for column in common.split_whitespace().chain(columns.split_whitespace()) {
                self.check("column", table, column)?;
            }
            if stream == Stream::AppLogs {
                for &(_, name) in crate::store_app::LOG_FIELDS {
                    self.check("column", table, name)?;
                }
            }
            if stream.is_app() {
                for (name, _) in crate::store_app::projections(stream) {
                    self.check("projection", table, name)?;
                }
            }
            for index in indexes.split_whitespace() {
                self.check("index", table, index)?;
            }
        }
        Ok(())
    }

    fn schema(&self) -> Result<Schema, StoreError> {
        if self.tables.is_empty() {
            return Ok(Schema::Empty);
        }
        // Preparation makes the records table first, and it carries the marker: without it the
        // other tables are what is left of a store, never the start of one.
        let Some(marker) = self.tables.get("infrensic_records") else { return Err(missing("ClickHouse", "table", "infrensic_records")) };
        let unfinished = CH_COLUMNS.iter().map(|&(stream, ..)| stream.table()).find(|table| !self.tables.contains_key(*table));
        match marker.as_str() {
            "infrensic store schema 6" => {
                if let Some(table) = unfinished {
                    return Err(missing("ClickHouse", "table", table));
                }
                self.complete()?;
                Ok(Schema::Current)
            }
            "" | "infrensic store schema 2" | "infrensic store schema 3" | "infrensic store schema 4" |
            "infrensic store schema 4 tenant marks" | "infrensic store schema 4 receipt timestamp and tenant marks" |
            "infrensic store schema 5" => Ok(unfinished.map_or(Schema::Previous, Schema::Unfinished)),
            _ => Err(StoreError::Unavailable("unrecognised ClickHouse store schema: use its matching release or restore a cold backup".into())),
        }
    }
}

impl SqlStore {
    /// Opens a prepared pair without claiming the gateway or changing either schema.
    pub async fn connect(clickhouse_url: &str, clickhouse_password: &str, postgres_url: &str) -> Result<SqlStore, StoreError> {
        Self::open(clickhouse_url, clickhouse_password, postgres_url, false).await
    }

    /// The serving process takes its lifetime writer claim on its control connection,
    /// before either schema can be prepared.
    pub async fn open(clickhouse_url: &str, clickhouse_password: &str, postgres_url: &str, gateway: bool) -> Result<SqlStore, StoreError> {
        let http = reqwest::Client::builder().connect_timeout(CLICKHOUSE_TIMEOUT).build().map_err(|e| unavailable("http client", e))?;
        let store = SqlStore { http, clickhouse: clickhouse_url.trim_end_matches('/').to_string(), clickhouse_password: clickhouse_password.to_string(), postgres_url: postgres_url.to_string(), postgres: Mutex::new(None), gateway: std::sync::atomic::AtomicBool::new(false), retention: Default::default(), doc_permits: tokio::sync::Semaphore::new(crate::store::DOC_WRITES), doc_open: Default::default(), doc_peak: Default::default(), pause: Default::default(), ack_pause: Default::default(), head_pause: Default::default(), sources_read: Default::default(), rows_read: Default::default(), requests: tokio::sync::Semaphore::new(CLICKHOUSE_REQUESTS), requests_open: Default::default(), requests_peak: Default::default(), run_ends: Default::default(), has_points_5m: std::sync::atomic::AtomicBool::new(false), has_samples_5m: std::sync::atomic::AtomicBool::new(false), record_runs: Default::default(), scan_index: Default::default(), scan_index_sync: Mutex::new(()), void_clean: Default::default() };
        if gateway {
            store.claim_gateway().await?;
        }
        // Check the pair before changing either half. PostgreSQL is prepared first, so ClickHouse
        // without it is damage. A ClickHouse table is made only while the journal has given out
        // no position: then no acknowledged fact can have been in it.
        let pg = store.postgres_schema().await?;
        let ch_cat = store.clickhouse_catalog().await?;
        let has_p5 = ch_cat.tables.contains_key("app_points_5m");
        let has_s5 = ch_cat.tables.contains_key("metric_samples_5m");
        let ch = ch_cat.schema()?;
        if pg == Schema::Empty && ch != Schema::Empty {
            return Err(missing("PostgreSQL", "table", "log_position"));
        }
        let absent = match ch {
            Schema::Empty if pg != Schema::Empty => Some("infrensic_records"),
            Schema::Unfinished(table) => Some(table),
            _ => None,
        };
        if let Some(table) = absent
            && !store.journal_unused().await?
        {
            return Err(missing("ClickHouse", "table", table));
        }
        if !gateway && (pg != Schema::Current || ch != Schema::Current) {
            return Err(StoreError::Unavailable("the stores need preparation: start infr-server serve before running this command".into()));
        }
        if pg != Schema::Current {
            eprintln!("infr-server: storage upgrade: preparing the journal and duplicate checks");
            store.with_postgres(async |pg| pg.batch_execute(POSTGRES_SCHEMA).await).await?;
            eprintln!("infr-server: storage upgrade complete: journal prepared");
        }
        if ch != Schema::Current {
            store.prepare_clickhouse().await?;
        }
        store.has_points_5m.store(has_p5, std::sync::atomic::Ordering::Relaxed);
        store.has_samples_5m.store(has_s5, std::sync::atomic::Ordering::Relaxed);
        if gateway && (!has_p5 || !has_s5) {
            store.ensure_rollups_5m().await;
        }
        Ok(store)
    }

    async fn postgres_schema(&self) -> Result<Schema, StoreError> {
        let marker = self.with_postgres(async |pg| pg.query_opt(
            "SELECT coalesce(obj_description(p.oid,'pg_proc'), 'unmarked function '||p.pronargs),
                    CASE WHEN oidvectortypes(p.proargtypes) = 'text, text, text, text, bigint, text, bigint, bigint'
                        || repeat(', bigint', greatest(p.pronargs-8, 0)) THEN p.pronargs::int ELSE 0 END
             FROM pg_proc p
             WHERE p.pronamespace=current_schema()::regnamespace AND p.proname='infr_claim_receipt'", &[]).await).await?;
        let rows = self.with_postgres(async |pg| pg.query(
            "SELECT c.relname::text, ARRAY(SELECT a.attname::text FROM pg_attribute a
                WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum)
             FROM pg_class c WHERE c.relnamespace=current_schema()::regnamespace AND c.relkind='r'", &[]).await).await?;
        let tables: BTreeMap<String, Vec<String>> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        let layout = match marker.as_ref().map(|r| (r.get::<_, &str>(0), r.get::<_, i32>(1))) {
            None if tables.is_empty() => return Ok(Schema::Empty),
            None if tables.get("app_receipt").is_some_and(|cols| cols.iter().map(String::as_str).eq(["tenant", "sender", "stream", "digest", "seq", "rejected", "why", "at_ns"])) => "original",
            None => return Err(missing("PostgreSQL", "receipt layout marker", "infr_claim_receipt")),
            Some(("unmarked function 8" | "infrensic receipt layout 2", 8)) => "compact",
            Some(("infrensic receipt layout 2 with log time", 8)) => "log time",
            Some(("infrensic receipt layout 3", 9)) => "empty reply",
            Some(("infrensic receipt layout 4", 10)) => "current",
            _ => return Err(StoreError::Unavailable("unrecognised PostgreSQL receipt layout: use its matching release or restore a cold backup".into())),
        };
        // A missing unique index or function fails no statement until it is needed.
        let rows = self.with_postgres(async |pg| pg.query(
            "SELECT 'index', relname::text FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relkind='i'
             UNION ALL SELECT 'function', proname::text FROM pg_proc WHERE pronamespace=current_schema()::regnamespace", &[]).await).await?;
        let objects: BTreeSet<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        // Before functions carried a marker, each addition proves that the earlier ones were made.
        // Paired tables and indexes were made together: either surviving half promises the other.
        let has_index = |name: &str| objects.contains(&("index".into(), name.into()));
        let registry_indexes = layout != "original" || has_index("ingest_token_sender") || has_index("insert_journal_tenant_first_k");
        let project_index = registry_indexes || has_index("ingest_token_project");
        let enrichment = project_index || tables.contains_key("enrich_pending") || tables.contains_key("enrich_count");
        let token_projects = enrichment || has_index("ingest_token_live_name")
            || tables.get("ingest_token").is_some_and(|cols| cols.iter().any(|c| c == "project"));
        let documents = token_projects || tables.contains_key("kept_doc") || tables.contains_key("kept_version");
        for &(table, columns) in PG_COLUMNS {
            let columns = match (table, layout) {
                ("kept_doc" | "kept_version", _) if !documents => continue,
                ("enrich_pending" | "enrich_count", _) if !enrichment => continue,
                ("ingest_token", _) if !token_projects => "hash tenant name sender scope revoked",
                ("app_seq", "original") => "tenant sender stream next_seq",
                ("app_receipt", "original") => "tenant sender stream digest seq rejected why at_ns",
                ("app_receipt", "compact") => "receipt_scope seq at_ns rejected digest why",
                ("app_receipt", "log time") => "receipt_scope seq at_ns rejected digest why first_received_ns",
                ("app_receipt", "empty reply") => "receipt_scope seq at_ns rejected digest why empty_reply",
                _ => columns,
            };
            let present = tables.get(table).ok_or_else(|| missing("PostgreSQL", "table", table))?;
            for column in columns.split_whitespace() {
                if !present.iter().any(|c| c == column) {
                    return Err(missing("PostgreSQL", "column", &format!("{table}.{column}")));
                }
            }
        }
        for (kind, names) in PG_OBJECTS {
            if kind == "function" && layout == "original" {
                continue;
            }
            for name in names.split_whitespace() {
                let promised = match name {
                    "ingest_token_sender" | "insert_journal_tenant_first_k" => registry_indexes,
                    "ingest_token_project" => project_index,
                    "ingest_token_live_name" => token_projects,
                    _ => true,
                };
                if promised && !objects.contains(&(kind.to_string(), name.to_string())) {
                    return Err(missing("PostgreSQL", kind, name));
                }
            }
        }
        Ok(if layout == "current" { Schema::Current } else { Schema::Previous })
    }

    /// Every fact is given its position by `log_position` before it is stored.
    async fn journal_unused(&self) -> Result<bool, StoreError> {
        self.with_postgres(async |pg| Ok(pg.query_one("SELECT NOT EXISTS (SELECT 1 FROM log_position)", &[]).await?.get(0))).await
    }

    async fn clickhouse_catalog(&self) -> Result<ClickHouseCatalog, StoreError> {
        let catalog = self.catalog("SELECT 'table', name, comment FROM system.tables WHERE database=currentDatabase()
            UNION ALL SELECT 'column', table, name FROM system.columns WHERE database=currentDatabase()
            UNION ALL SELECT 'projection', table, name FROM system.projections WHERE database=currentDatabase()
            UNION ALL SELECT 'index', table, name FROM system.data_skipping_indices WHERE database=currentDatabase()
            SETTINGS max_threads=1 FORMAT TSV").await?;
        let mut tables = BTreeMap::new();
        let mut objects = BTreeSet::new();
        for row in catalog.lines() {
            let mut fields = row.splitn(3, '\t');
            match (fields.next(), fields.next(), fields.next()) {
                (Some("table"), Some(table), Some(comment)) => { tables.insert(table.into(), comment.into()); }
                (Some(kind @ ("column" | "projection" | "index")), Some(table), Some(name)) => { objects.insert((kind.into(), table.into(), name.into())); }
                _ => return Err(StoreError::Unavailable("ClickHouse returned an unreadable catalog: inspect the store before starting".into())),
            }
        }
        Ok(ClickHouseCatalog { tables, objects })
    }

    async fn catalog(&self, query: &str) -> Result<String, StoreError> {
        Ok(self.send_clickhouse(query, None, &[], None, Some(CLICKHOUSE_TIMEOUT)).await?.0)
    }

    async fn prepare_clickhouse(&self) -> Result<(), StoreError> {
        eprintln!("infr-server: storage upgrade: preparing tables and source projections");
        self.catalog(CLICKHOUSE_SCHEMA).await?;
        let key = self.catalog("SELECT sorting_key FROM system.tables WHERE database = currentDatabase() AND name = 'infrensic_records'").await?;
        if key.trim() != SORTING_KEY {
            return Err(StoreError::Unavailable(format!("the records table is ordered by ({}), an older layout than ({SORTING_KEY}). Its records have to be moved, or, in the lab, wiped with lab/server/up.sh --wipe", key.trim())));
        }
        self.catalog(CLICKHOUSE_DURABLE).await?;
        for index in CLICKHOUSE_INDEXES {
            self.catalog(index).await?;
        }
        self.catalog(CLICKHOUSE_SAMPLES).await?;
        for table in crate::store_app::schemas() {
            self.catalog(&table).await?;
        }
        // Remove per-batch fsync overhead from high-frequency telemetry tables on existing installs.
        for table in ["metric_samples", "app_points", "app_logs", "app_spans"] {
            let _ = self.catalog(&format!("ALTER TABLE {table} RESET SETTING fsync_after_insert, fsync_part_directory")).await;
        }
        let present = self.catalog("SELECT name FROM system.columns WHERE database = currentDatabase() AND table = 'app_logs' FORMAT TSV").await?;
        let missing: Vec<_> = crate::store_app::LOG_FIELDS.iter().filter(|(_, name)| !present.lines().any(|c| c == *name)).collect();
        if !missing.is_empty() {
            // Make all missing lookups in one pass through the old log parts.
            let add = missing.iter().map(|(key, name)| format!("ADD COLUMN {name} LowCardinality(String) MATERIALIZED attrs['{key}']"));
            let fill = missing.iter().map(|(_, name)| format!("MATERIALIZE COLUMN {name}"));
            let changes = add.chain(fill).collect::<Vec<_>>().join(", ");
            self.catalog(&format!("ALTER TABLE app_logs {changes} SETTINGS mutations_sync=1")).await?;
        }
        for (_, name) in crate::store_app::LOG_FIELDS {
            let missing = format!("SELECT 1 FROM system.parts_columns WHERE database=currentDatabase() AND table='app_logs' AND active AND rows>0 GROUP BY name HAVING countIf(column='{name}')=0 LIMIT 1");
            self.finish_backfill("app_logs", &format!("MATERIALIZE COLUMN {name}"), &missing).await?;
        }
        for index in crate::store_app::indexes() {
            self.catalog(&index).await?;
        }
        for stream in [Stream::AppPoints, Stream::AppLogs, Stream::AppSpans] {
            self.summarized(stream).await?;
        }
        // A primary-key boundary can include a granule containing only other tenants.
        // Exclude such granules before charging the shared source-discovery allowance.
        // An installation backfill can take longer than the deadline for one read.
        for table in ["app_points", "app_logs", "app_spans"] {
            self.send_clickhouse(&format!("ALTER TABLE {table} ADD INDEX IF NOT EXISTS source_tenants tenant TYPE set(0) GRANULARITY 1, MATERIALIZE INDEX source_tenants SETTINGS mutations_sync=1"), None, &[], None, None).await?;
        }
        self.send_clickhouse("ALTER TABLE app_logs ADD INDEX IF NOT EXISTS receipt_clock_time greatest(time_ns, observed_ns) TYPE minmax GRANULARITY 1, MATERIALIZE INDEX receipt_clock_time SETTINGS mutations_sync=1", None, &[], None, None).await?;
        self.clickhouse_catalog().await?.complete()?;
        self.catalog("ALTER TABLE infrensic_records MODIFY COMMENT 'infrensic store schema 6'").await?;
        self.ensure_rollups_5m().await;
        eprintln!("infr-server: storage upgrade complete: tables prepared");
        Ok(())
    }

    /// Best-effort creation of the 5-minute rollup tables + materialized views used to serve
    /// multi-hour and multi-week metric ranges in tens of milliseconds.
    async fn ensure_rollups_5m(&self) {
        let mut p5_ok = true;
        for ddl in crate::store_app::rollup_schemas() {
            if let Err(e) = self.catalog(ddl).await {
                eprintln!("infr-server: could not create app_points_5m rollup: {e:?}");
                p5_ok = false;
                break;
            }
        }
        if p5_ok {
            self.has_points_5m.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let s5_ok = self.catalog(CLICKHOUSE_SAMPLES_5M).await.is_ok() && self.catalog(CLICKHOUSE_SAMPLES_5M_MV).await.is_ok();
        if s5_ok {
            self.has_samples_5m.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Retries check their own expiry exactly. Reclaim the other expired receipts even
    /// when no collector sends anything. Each transaction releases its locks after one batch.
    pub async fn expire_receipts(&self, now_ns: u64) -> Result<(), StoreError> {
        let horizon = (now_ns as i64).saturating_sub(crate::store::RECEIPT_NS as i64);
        loop {
            let removed = self.with_postgres(async |pg| pg.execute("DELETE FROM app_receipt WHERE ctid IN
                (SELECT r.ctid FROM app_receipt r JOIN app_seq s USING (receipt_scope)
                 WHERE r.at_ns<=$1 ORDER BY r.at_ns LIMIT 4096 FOR UPDATE OF s SKIP LOCKED)", &[&horizon]).await).await?;
            if removed < 4096 { return Ok(()) }
        }
    }

    /// A run's first record and the boot time of its last, of the records `run` picks, which
    /// name a K: read once for the maps of one question, and kept as long as they are.
    async fn run_ends(&self, tenant: &str, producer: &str, epoch: &str, run: &str) -> Result<Option<(Record, u64)>, StoreError> {
        let key = format!("{tenant}\0{producer}\0{epoch}\0{run}");
        let cell = {
            let mut kept = self.run_ends.lock().unwrap();
            kept.retain(|(_, made, _)| made.elapsed() < RUN_ENDS_FOR);
            match kept.iter().find(|(k2, ..)| *k2 == key) {
                Some((_, _, cell)) => cell.clone(),
                None => {
                    let cell = RunEnds::default();
                    kept.push((key, std::time::Instant::now(), cell.clone()));
                    let excess = kept.len().saturating_sub(RUN_ENDS);
                    kept.drain(..excess);
                    cell
                }
            }
        };
        // A read that fails is kept by none: the next asks again.
        let ends = cell
            .get_or_try_init(|| async {
                let (first, last) = (format!("SELECT line FROM infrensic_records WHERE {run} ORDER BY seq LIMIT 1 FORMAT JSONEachRow"), format!("SELECT boot_ns FROM infrensic_records WHERE {run} ORDER BY seq DESC LIMIT 1"));
                let params = [("tenant", tenant), ("producer", producer), ("epoch", epoch)];
                let (first, last) = tokio::join!(self.clickhouse_with(&first, None, &params), self.clickhouse_with(&last, None, &params));
                let first = first?;
                let Some(first) = first.lines().next().filter(|l| !l.is_empty()) else { return Ok(None) };
                let first: LineOnly = serde_json::from_str(first).map_err(|e| unavailable("reading a stored row", e))?;
                let first = Record::parse(&first.line).map_err(|e| unavailable("reading a stored record", e))?;
                let last_boot_ns: u64 = last?.trim().parse().map_err(|e| unavailable("reading a stored row", e))?;
                Ok::<_, StoreError>(Some((first, last_boot_ns)))
            })
            .await?;
        Ok(ends.clone())
    }

    /// Incrementally synchronizes the in-memory `scan` / `coverage` index for `(tenant, producer, epoch)`
    /// up to at least `k`. Cold fill reads `kind IN ('scan', 'coverage')` once; subsequent calls fetch
    /// only `seq > max_seq` deltas via `RowBinary` (~1–2ms), eliminating 1.2M-row backward scans.
    async fn sync_scan_index(&self, tenant: &str, producer: &str, epoch: &str, k: u64) -> Result<(), StoreError> {
        let key = (tenant.to_string(), producer.to_string(), epoch.to_string());
        let is_fresh = |map: &BTreeMap<(String, String, String), RunScanIndex>| {
            map.get(&key).is_some_and(|idx| {
                idx.first.is_some()
                    && (k <= idx.max_k || (k == idx.checked_k && idx.synced_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2))))
            })
        };
        if is_fresh(&self.scan_index.lock().unwrap()) {
            return Ok(());
        }
        let _sync_guard = self.scan_index_sync.lock().await;
        let (need_first, prev_max_seq) = {
            let map = self.scan_index.lock().unwrap();
            if is_fresh(&map) {
                return Ok(());
            }
            match map.get(&key) {
                Some(idx) => (idx.first.is_none(), idx.max_seq),
                None => (true, 0),
            }
        };
        let params = [("tenant", tenant), ("producer", producer), ("epoch", epoch)];
        let tail_sql = format!(
            "SELECT seq, k, boot_ns FROM infrensic_records WHERE {ROSTER_RUN} AND seq > {prev_max_seq} ORDER BY seq DESC LIMIT 1 FORMAT RowBinary"
        );
        let first_fut = async {
            if !need_first {
                return Ok::<Option<(Record, u64)>, StoreError>(None);
            }
            let bytes = self.clickhouse_binary(&format!("SELECT k, line FROM infrensic_records WHERE {ROSTER_RUN} ORDER BY seq LIMIT 1 FORMAT RowBinary"), &params).await?;
            if bytes.is_empty() {
                return Ok(None);
            }
            let mut bin = Bin { bytes: &bytes, at: 0 };
            let (Some(fk), Some(line)) = (bin.u64(), bin.str()) else {
                return Err(unavailable("reading a stored row", "first record RowBinary truncated"));
            };
            let rec = Record::parse(line).map_err(|e| unavailable("reading a stored record", e))?;
            Ok(Some((rec, fk)))
        };
        let (first_res, tail_bytes) = tokio::join!(first_fut, self.clickhouse_binary(&tail_sql, &params));
        let first_got = first_res?;
        let tail_bytes = tail_bytes?;
        let tail = if tail_bytes.is_empty() {
            None
        } else {
            let mut bin = Bin { bytes: &tail_bytes, at: 0 };
            let (Some(s), Some(tk), Some(tb)) = (bin.u64(), bin.u64(), bin.u64()) else {
                return Err(unavailable("reading a stored row", "tail RowBinary truncated"));
            };
            Some((s, tk, tb))
        };
        let new_marks = if let Some((tail_seq, _, _)) = tail.filter(|(s, _, _)| *s > prev_max_seq) {
            let marks_sql = format!(
                "SELECT seq, k, kind, scan_first_seq, scan_started_boot_ns FROM infrensic_records \
                 WHERE {ROSTER_RUN} AND seq > {prev_max_seq} AND seq <= {tail_seq} AND kind IN ('scan', 'coverage') \
                 ORDER BY seq FORMAT RowBinary"
            );
            let bytes = self.clickhouse_binary(&marks_sql, &params).await?;
            let mut bin = Bin { bytes: &bytes, at: 0 };
            let mut parsed = Vec::new();
            while bin.at < bytes.len() {
                let (Some(seq), Some(rk), Some(kind), Some(first_seq), Some(started)) = (bin.u64(), bin.u64(), bin.str(), bin.u64(), bin.u64()) else {
                    return Err(unavailable("reading scan index", "RowBinary truncated"));
                };
                parsed.push((seq, rk, kind == "scan", first_seq, started));
            }
            parsed
        } else {
            Vec::new()
        };
        let mut map = self.scan_index.lock().unwrap();
        if !map.contains_key(&key) && map.len() >= MAX_SCAN_INDEX_RUNS {
            if let Some(oldest) = map.keys().next().cloned() {
                map.remove(&oldest);
            }
        }
        let idx = map.entry(key).or_default();
        if idx.first.is_none() {
            idx.first = first_got;
        }
        for (seq, rk, is_scan, first_seq, started) in new_marks {
            if is_scan {
                idx.scans.entry(seq).and_modify(|e| e.2 = e.2.min(rk)).or_insert((first_seq, started, rk));
            } else {
                idx.coverages.entry(seq).and_modify(|e| *e = (*e).min(rk)).or_insert(rk);
            }
        }
        if let Some((tail_seq, tail_k, tail_boot)) = tail {
            if tail_seq >= idx.max_seq {
                idx.max_seq = tail_seq;
                idx.last_boot_ns = tail_boot;
            }
            idx.max_k = idx.max_k.max(tail_k);
        }
        idx.checked_k = k;
        idx.synced_at = Some(std::time::Instant::now());
        Ok(())
    }

    /// Reconcile the active parts as well as the declarations. A previous gateway could
    /// stop after ADD, or lose the answer while ClickHouse continued materializing.
    async fn summarized(&self, stream: Stream) -> Result<(), StoreError> {
        let table = stream.table();
        let kept = self.catalog(&format!("SELECT name FROM system.projections WHERE database = currentDatabase() AND table = '{table}' FORMAT TSV")).await?;
        let kept: Vec<&str> = kept.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let wanted = crate::store_app::projections(stream);
        if kept.contains(&"sources") && !wanted.iter().any(|(name, _)| *name == "sources") {
            self.catalog(&format!("ALTER TABLE {table} DROP PROJECTION IF EXISTS sources")).await?;
        }
        for (name, projection) in wanted {
            if !kept.contains(&name) {
                self.catalog(&format!("ALTER TABLE {table} ADD {}", projection.replacen("PROJECTION", "PROJECTION IF NOT EXISTS", 1))).await?;
            }
            let missing = format!("SELECT 1 FROM system.parts WHERE database=currentDatabase() AND table='{table}' AND active AND rows>0 AND NOT has(projections,'{name}') LIMIT 1");
            self.finish_backfill(table, &format!("MATERIALIZE PROJECTION {name}"), &missing).await?;
        }
        Ok(())
    }

    async fn finish_backfill(&self, table: &str, command: &str, missing: &str) -> Result<(), StoreError> {
        if self.catalog(missing).await?.trim().is_empty() {
            return Ok(());
        }
        let commands = "splitByString(', ', translate(command, '()`', ''))";
        let pending = format!("database=currentDatabase() AND table='{table}' AND NOT is_done AND has({commands}, '{command}')");
        loop {
            let state = self.catalog(&format!("SELECT count(),countIf(latest_fail_reason!='') FROM system.mutations WHERE {pending} FORMAT TSV")).await?;
            match state.trim().split_once('\t') {
                Some(("0", "0")) => break,
                Some((_, "0")) => tokio::time::sleep(Duration::from_millis(250)).await,
                Some(_) => {
                    // A failed mutation holds up the next one. Remove the failed work before
                    // submitting its replacement; parts already finished keep their data.
                    let owned = if command.starts_with("MATERIALIZE COLUMN ") {
                        // A stored mutation can materialize several log lookup columns together.
                        let lookups = crate::store_app::LOG_FIELDS.iter().map(|(_, n)| format!("'MATERIALIZE COLUMN {n}'")).collect::<Vec<_>>().join(",");
                        format!("arrayAll(c -> c IN ({lookups}), {commands})")
                    } else {
                        format!("{commands} = ['{command}']")
                    };
                    let failed = format!("{pending} AND latest_fail_reason!=''");
                    if !self.catalog(&format!("SELECT 1 FROM system.mutations WHERE {failed} AND NOT ({owned}) LIMIT 1")).await?.trim().is_empty() {
                        return Err(unavailable("finishing a schema backfill", "inspect the failed ClickHouse mutation that also contains other changes"));
                    }
                    self.catalog(&format!("KILL MUTATION WHERE {failed} AND {owned}")).await?;
                }
                None => return Err(unavailable("checking a schema backfill", "missing mutation counts")),
            }
        }
        if !self.catalog(missing).await?.trim().is_empty() {
            eprintln!("infr-server: storage upgrade: {table} {command}");
            self.send_clickhouse(&format!("ALTER TABLE {table} {command} SETTINGS mutations_sync=1"), None, &[], None, None).await?;
            if !self.catalog(missing).await?.trim().is_empty() {
                return Err(StoreError::Unavailable(format!("the {table} backfill {command} left unfinished parts")));
            }
        }
        Ok(())
    }

    /// Makes this the database's one gateway, for as long as this store's connection lives. A
    /// second server on the same database would publish positions of the log out of order.
    pub async fn claim_gateway(&self) -> Result<(), StoreError> {
        self.gateway.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut slot = self.postgres.lock().await;
        // The claim belongs to a connection. One made before this asked holds none yet.
        *slot = None;
        self.connected(&mut slot).await.map(|_| ())
    }

    /// The connection, made now if there is none. A gateway's new connection must take the claim first.
    async fn connected<'a>(&self, slot: &'a mut Option<tokio_postgres::Client>) -> Result<&'a tokio_postgres::Client, StoreError> {
        if slot.as_ref().is_none_or(|client| client.is_closed()) {
            let (client, connection) = tokio_postgres::connect(&self.postgres_url, NoTls).await.map_err(|e| unavailable("PostgreSQL", e))?;
            tokio::spawn(connection);
            if self.gateway.load(std::sync::atomic::Ordering::SeqCst) {
                Self::take_claim(&client).await?;
            }
            *slot = Some(client);
        }
        slot.as_ref().ok_or_else(|| StoreError::Unavailable("PostgreSQL: no connection".into()))
    }

    async fn take_claim(client: &tokio_postgres::Client) -> Result<(), StoreError> {
        let claimed: bool = client.query_one("SELECT pg_try_advisory_lock($1)", &[&GATEWAY_LOCK]).await.map_err(|e| unavailable("PostgreSQL", e))?.get(0);
        if !claimed {
            return Err(StoreError::Unavailable("another infr-server is the gateway of this database".into()));
        }
        Ok(())
    }

    /// Stops an insert, if it is still running, and gives the sequence numbers it stored. After
    /// this it can store nothing more.
    #[allow(clippy::too_many_arguments)]
    async fn finish_insert(&self, tenant: &str, query_id: &str, stream: Stream, producer: Id128, epoch: Id128, first_k: u64, last_k: u64) -> Result<Vec<u64>, StoreError> {
        self.clickhouse_with("KILL QUERY WHERE query_id = {qid:String} SYNC", None, &[("qid", query_id)]).await?;
        let table = stream.table();
        if stream.is_app() {
            // One sequence number and many rows: stored when every row is, and not otherwise.
            let qid = query_id.to_string();
            let open = self.with_postgres(async |pg| pg.query_opt("SELECT first_seq, expected_rows FROM insert_journal WHERE query_id = $1", &[&qid]).await).await?;
            let Some(open) = open else { return Ok(Vec::new()) };
            let (seq, expected): (i64, i64) = (open.get(0), open.get(1));
            let text = self.clickhouse_with(&format!("SELECT count() FROM {table} WHERE tenant = {{tenant:String}} AND producer = '{producer}' AND epoch = '{epoch}' AND k BETWEEN {first_k} AND {last_k} SETTINGS apply_mutations_on_fly=0"), None, &[("tenant", tenant)]).await?;
            let counted: i64 = text.trim().parse().map_err(|e| unavailable("counting an app insert", e))?;
            return Ok(if counted == expected && expected > 0 { vec![seq as u64] } else { Vec::new() });
        }
        let text = self.clickhouse_with(&format!("SELECT DISTINCT seq FROM {table} WHERE tenant = {{tenant:String}} AND producer = '{producer}' AND epoch = '{epoch}' AND k BETWEEN {first_k} AND {last_k} ORDER BY seq FORMAT TSV"), None, &[("tenant", tenant)]).await?;
        text.lines().filter(|l| !l.is_empty()).map(|l| l.trim().parse::<u64>().map_err(|e| unavailable("reading a stored row", e))).collect()
    }

    /// An insert whose answer was an error, or not the one expected. Whether it stored anything is
    /// not known, and it could still: it is stopped and what it stored is found. All of it stored
    /// is a success; none is a failure made final. Anything else, or no way to tell, leaves it in
    /// the journal, and nothing is published past it until it has been made final.
    #[allow(clippy::too_many_arguments)]
    async fn failed_insert(&self, tenant: &str, query_id: &str, stream: Stream, rows: &[Row], first_k: u64, last_k: u64, e: StoreError) -> Result<(), StoreError> {
        let (producer, epoch) = (rows[0].stored.record.producer, rows[0].stored.record.epoch);
        match self.finish_insert(tenant, query_id, stream, producer, epoch, first_k, last_k).await {
            Ok(stored) if stored.len() == rows.len() => Ok(()),
            // Stopped, with less than all of it stored: final, and void.
            Ok(stored) => {
                self.close_insert(tenant, query_id, stream, producer, epoch, &stored, first_k, last_k).await?;
                Err(e)
            }
            Err(_) => Err(e),
        }
    }

    /// Takes an insert out of the journal once its outcome is final. All it was given stored:
    /// noted and published as far as no other open insert is below. Anything less: its
    /// positions are void, nothing is noted, and the agent sends the lines again.
    #[allow(clippy::too_many_arguments)]
    async fn close_insert(&self, tenant: &str, query_id: &str, stream: Stream, producer: Id128, epoch: Id128, stored: &[u64], first_k: u64, last_k: u64) -> Result<(), StoreError> {
        if stored.len() as u64 == last_k - first_k + 1 {
            if stream == Stream::Records {
                self.enlist(tenant, producer, epoch, first_k).await?;
            }
            return self.acknowledge(tenant, stream, producer, epoch, &crate::store::runs(stored.iter().copied()), last_k, Some(query_id)).await;
        }
        let (first, last) = (first_k as i64, last_k as i64);
        self.in_transaction(async |pg| {
            pg.execute("INSERT INTO void_range (tenant, first_k, last_k) VALUES ($1, $2::bigint, $3::bigint) ON CONFLICT DO NOTHING", &[&tenant, &first, &last]).await?;
            pg.execute("DELETE FROM insert_journal WHERE query_id = $1", &[&query_id]).await?;
            // A void insert's enrichers count nothing.
            if stream.is_app() {
                pg.execute("DELETE FROM enrich_pending WHERE query_id = $1", &[&query_id]).await?;
            }
            pg.execute(REPUBLISH, &[&tenant, &last]).await.map(|_| ())
        })
        .await
    }

    /// The condition that leaves out every void position of a tenant, to add to a read.
    /// Proves whether `table` has zero committed rows inside `tenant`'s current `void_range` set,
    /// cached per `(tenant, table, void_sql)`. Failed inserts during a ClickHouse restart leave
    /// zero-row entries in `void_range`; proving the table is clean keeps 5m rollups and
    /// `RunScanIndex` enabled without compromising void exclusion.
    async fn void_table_clean(&self, tenant: &str, table: &'static str, void: &str) -> bool {
        if void.is_empty() {
            return true;
        }
        let key = (tenant.to_string(), table);
        if let Some((snap, clean)) = self.void_clean.lock().unwrap().get(&key) {
            if snap == void {
                return *clean;
            }
        }
        let Ok((_, ranges)) = self.voids(tenant).await else { return false };
        if ranges.is_empty() {
            return true;
        }
        let cond = ranges
            .iter()
            .map(|(a, b)| if a == b { format!("k = {a}") } else { format!("k BETWEEN {a} AND {b}") })
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!("SELECT 1 FROM {table} WHERE tenant = {{tenant:String}} AND ({cond}) LIMIT 1 FORMAT TSV");
        let clean = match self.clickhouse_with(&sql, None, &[("tenant", tenant)]).await {
            Ok(text) => text.trim().is_empty(),
            Err(_) => false,
        };
        self.void_clean.lock().unwrap().insert(key, (void.to_string(), clean));
        clean
    }

    async fn not_void(&self, tenant: &str) -> Result<String, StoreError> {
        Ok(self.voids(tenant).await?.0)
    }

    /// The same condition, and the void positions it leaves out, as ranges of K.
    async fn voids(&self, tenant: &str) -> Result<(String, Vec<(u64, u64)>), StoreError> {
        let rows = self.with_postgres(async |pg| pg.query("SELECT first_k, last_k FROM void_range WHERE tenant = $1 ORDER BY first_k", &[&tenant]).await).await?;
        let ranges: Vec<(u64, u64)> = rows.iter().map(|r| (r.get::<_, i64>(0) as u64, r.get::<_, i64>(1) as u64)).collect();
        if ranges.is_empty() {
            return Ok((String::new(), ranges));
        }
        let sql: Vec<String> = ranges.iter().map(|(a, b)| format!("k BETWEEN {a} AND {b}")).collect();
        Ok((format!(" AND NOT ({})", sql.join(" OR ")), ranges))
    }

    /// Before cutting by event time, exclude later nonvoid copies of requests with receipt-timed
    /// logs. Those copies can fall in different hours. The index skips granules with no such logs.
    async fn log_copies(&self, tenant: &str, k: u64, voids: &(String, Vec<(u64, u64)>), senders: &str, budget: u64) -> Result<((String, Vec<(u64, u64)>), u64), StoreError> {
        let limits = crate::app_logs::LIMITS.replace("max_rows_to_read = 100000000", &format!("max_rows_to_read = {budget}"));
        let sql = format!("SELECT DISTINCT k FROM (SELECT k, min(k) OVER (PARTITION BY producer, epoch, seq) AS first_k FROM app_logs WHERE tenant = {{tenant:String}}{} AND k <= {k}{senders} AND greatest(time_ns, observed_ns)=0 GROUP BY producer, epoch, seq, k) WHERE k != first_k SETTINGS {limits}, max_result_rows=10000, result_overflow_mode='throw' FORMAT TSV", voids.0);
        let (text, read) = self.clickhouse_read(&sql, &[("tenant", tenant)]).await?;
        let mut hidden = voids.clone();
        let later: Vec<u64> = text.lines().map(str::parse).collect::<Result<_, _>>().map_err(|e| unavailable("reading log copies", e))?;
        if !later.is_empty() {
            hidden.0.push_str(&format!(" AND k NOT IN ({})", later.iter().map(u64::to_string).collect::<Vec<_>>().join(",")));
            hidden.1.extend(later.into_iter().map(|k| (k, k)));
        }
        Ok((hidden, read))
    }

    async fn log_visibility(&self, tenant: &str, k: u64) -> Result<Result<String, String>, StoreError> {
        match self.log_copies(tenant, k, &self.voids(tenant).await?, "", APP_ROWS_READ).await {
            Ok(((sql, _), _)) => Ok(Ok(sql)),
            Err(StoreError::Unavailable(why)) => app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
        }
    }

    /// A table's sources among the rows `pick` names, in the window `from` to `to` (both in) up
    /// to K, counted as every question reads them, examining at most `budget` rows: or `None`,
    /// when it would examine more. Read by the rollup's levels, coarsest first, so that what it
    /// costs is the sources and the window's buckets, not the rows they sent: a bucket a level
    /// counts is one wholly in the window whose copies are each visible at K, none void, and
    /// one to a request; the rest are read at the next level, and at the last by `sources_plan`,
    /// minute by minute, which reads the rows themselves (or the points' summary) as every
    /// question does. A source is named by the coarsest level, and is one of `pick`'s there.
    #[allow(clippy::too_many_arguments)]
    async fn rolled_sources(&self, tenant: &str, stream: Stream, signal: &str, pick: &Pick, from: u64, to: u64, k: u64, voids: &(String, Vec<(u64, u64)>), budget: u64) -> Result<Result<Option<(Vec<crate::store::SourceSeen>, u64)>, String>, StoreError> {
        use crate::store_app::ROLLUPS;
        let mut examined = 0u64;
        if from > to {
            return Ok(Ok(Some((Vec::new(), 0))));
        }
        let log_visibility;
        let voids = if stream == Stream::AppLogs {
            if budget == 0 { return Ok(Ok(None)) }
            match self.log_copies(tenant, k, voids, &pick.senders_sql(), budget).await {
                Ok((hidden, rows)) if rows <= budget => { log_visibility = hidden; examined = rows; &log_visibility }
                Ok(_) => return Ok(Ok(None)),
                Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS)") => return Ok(Ok(None)),
                Err(StoreError::Unavailable(why)) => return app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
            }
        } else { voids };
        let (table, time) = (stream.table(), crate::store_app::time_column(stream));
        let params = [("tenant", tenant)];
        // What the coarsest level names of each source, and what each counts of it.
        let mut named: BTreeMap<(String, u64), crate::store::SourceSeen> = BTreeMap::new();
        let mut counted: BTreeMap<(String, u64), (u64, u64, u64)> = BTreeMap::new();
        let count = |counted: &mut BTreeMap<(String, u64), (u64, u64, u64)>, key: (String, u64), n: u64, f: u64, l: u64| {
            let e = counted.entry(key).or_insert((0, u64::MAX, 0));
            e.0 += n;
            e.1 = e.1.min(f);
            e.2 = e.2.max(l);
        };
        let void_meets = |k0: u64, k1: u64| voids.1.iter().any(|(a, b)| *a <= k1 && *b >= k0);
        // What is left to read at the next level: each source's buckets of this level.
        let mut left: BTreeMap<(String, u64), BTreeSet<u64>> = BTreeMap::new();
        let mut positions: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
        let mut raw_size = MINUTE_NS;
        for (i, level) in ROLLUPS.iter().enumerate() {
            let size = level.bucket_ns;
            let bucket = format!("intDiv({time}, {size})");
            let (lo, hi) = (from / size, to / size);
            let range = if i == 0 {
                format!("{bucket} BETWEEN {lo} AND {hi}")
            } else {
                if left.is_empty() {
                    break;
                }
                // The buckets of the level before, in this level's: a function of its own key.
                let parent = ROLLUPS[i - 1].bucket_ns / size;
                let parents: BTreeSet<u64> = left.values().flatten().copied().collect();
                format!("{bucket} BETWEEN {lo} AND {hi} AND intDiv({bucket}, {parent}) IN ({})", parents.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
            };
            let spare = budget.saturating_sub(examined);
            if spare == 0 {
                return Ok(Ok(None));
            }
            let limits = crate::app_logs::LIMITS.replace("max_rows_to_read = 100000000", &format!("max_rows_to_read = {spare}"));
            let sql = format!("SELECT producer AS g_producer, source_id AS g_source, {bucket} AS g_b, {} FROM {table} WHERE tenant = {{tenant:String}}{} AND {range} GROUP BY producer, source_id, g_b SETTINGS preferred_optimize_projection_name = '{}', {limits} FORMAT JSONEachRow", crate::store_app::rollup_columns(stream, level), pick.senders_sql(), level.name);
            let text = match self.clickhouse_read(&sql, &params).await {
                Ok((text, read)) => {
                    examined += read;
                    text
                }
                Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS)") => return Ok(Ok(None)),
                Err(StoreError::Unavailable(why)) => return app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
            };
            if examined > budget {
                return Ok(Ok(None));
            }
            let parent = (i > 0).then(|| ROLLUPS[i - 1].bucket_ns / size);
            let mut next: BTreeMap<(String, u64), BTreeSet<u64>> = BTreeMap::new();
            let mut raw_rows = 0u64;
            positions.clear();
            for line in text.lines().filter(|l| !l.is_empty()) {
                let g: Group = serde_json::from_str(line).map_err(|e| unavailable("reading app sources", e))?;
                let key = (g.g_producer.clone(), g.g_source);
                match parent {
                    // A finer level is read for the buckets left of its sources alone.
                    Some(parent) if !left.get(&key).is_some_and(|b| b.contains(&(g.g_b / parent))) => continue,
                    Some(_) => {}
                    None => {
                        let Ok(sender_id) = u128::from_str_radix(&g.g_producer, 16) else { continue };
                        if !pick.takes(Id128(sender_id), &g.g_resource) {
                            continue;
                        }
                        named.entry(key.clone()).or_insert_with(|| crate::store::SourceSeen { source_id: g.g_source, sender_id: Id128(sender_id), sender: g.g_sender.clone(), service: g.g_service.clone(), resource: g.g_resource.clone(), log_path: Some(g.g_path.clone()).filter(|p| !p.is_empty()), signals: vec![signal.into()], rows: 0, first_ns: 0, last_ns: 0 });
                    }
                }
                // Every copy past K: none of its rows is read. Every row outside the window: none is asked.
                if g.g_k0 > k || g.g_l < from || g.g_f > to {
                    continue;
                }
                let whole = g.g_k1 <= k && !void_meets(g.g_k0, g.g_k1) && g.g_requests == g.g_copies;
                if whole && g.g_f >= from && g.g_l <= to {
                    count(&mut counted, key, g.g_n, g.g_f, g.g_l);
                } else {
                    next.entry(key).or_default().insert(g.g_b);
                    raw_rows = raw_rows.saturating_add(g.g_n);
                    if positions.len() <= 2 {
                        let range = positions.entry(g.g_b).or_insert((g.g_k0, g.g_k1));
                        range.0 = range.0.min(g.g_k0);
                        range.1 = range.1.max(g.g_k1);
                    }
                }
            }
            left = next;
            // One sparse source at the edges fits in a raw granule. Reading its rows
            // directly avoids another full granule from every overlapping minute projection.
            if size > MINUTE_NS && crate::store_app::summary(stream).is_none() && left.len() == 1 && positions.len() <= 2 && raw_rows <= 4096 {
                raw_size = size;
                break;
            }
        }
        if !left.is_empty() {
            // Read the remaining buckets by minute, keeping each source only in its unresolved buckets.
            let buckets: BTreeSet<u64> = left.values().flatten().copied().collect();
            let minute = match crate::store_app::summary(stream) {
                Some(s) => format!("intDiv(intDiv({time}, {}), {})", s.bucket_ns, MINUTE_NS / s.bucket_ns),
                None => format!("intDiv({time}, {MINUTE_NS})"),
            };
            let per_bucket = raw_size / MINUTE_NS;
            let bucket = if per_bucket == 1 { minute } else { format!("intDiv({minute}, {per_bucket})") };
            let ids: BTreeSet<u64> = left.keys().map(|(_, id)| *id).collect();
            // At the two time edges the summary already gives bounds on every possible K.
            // The part's K index can skip older and newer granules before reading their rows.
            let edges = if positions.len() <= 2 {
                format!(" AND ({})", positions.values().map(|(lo, hi)| format!("k BETWEEN {lo} AND {hi}")).collect::<Vec<_>>().join(" OR "))
            } else { String::new() };
            let rows = format!("tenant = {{tenant:String}}{} AND k <= {k}{} AND source_id IN ({}) AND {bucket} IN ({}){edges}", voids.0, pick.senders_sql(), ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","), buckets.iter().map(u64::to_string).collect::<Vec<_>>().join(","));
            let spare = budget.saturating_sub(examined);
            if spare == 0 {
                return Ok(Ok(None));
            }
            let limits = crate::app_logs::LIMITS.replace("max_rows_to_read = 100000000", &format!("max_rows_to_read = {spare}"));
            if let Some(summary) = crate::store_app::summary(stream) {
                // Two-phase edge resolution: query the 1s `sources` projection first (tiny, ~15ms),
                // and ONLY touch raw table rows if a 1s bucket actually straddles `from` or `to`.
                // This avoids ClickHouse scanning millions of raw rows on an empty `UNION ALL` branch.
                let size = summary.bucket_ns;
                let (first_b, last_b) = (from / size, to / size);
                let per_min = MINUTE_NS / size;
                let proj_sql = format!(
                    "SELECT source_id, producer, epoch, seq, k, intDiv({time}, {size}) AS b_b, count() AS b_n, min({time}) AS b_f, max({time}) AS b_l \
                     FROM {table} WHERE {rows} AND intDiv({time}, {size}) BETWEEN {first_b} AND {last_b} \
                     GROUP BY source_id, producer, epoch, seq, k, b_b \
                     SETTINGS preferred_optimize_projection_name = 'sources', {limits} FORMAT JSONEachRow"
                );
                let text = match self.clickhouse_read(&proj_sql, &params).await {
                    Ok((text, read)) => {
                        examined += read;
                        text
                    }
                    Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS)") => return Ok(Ok(None)),
                    Err(StoreError::Unavailable(why)) => return app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
                };
                if examined > budget {
                    return Ok(Ok(None));
                }
                // Key: (source_id, producer, epoch, seq, k, minute) -> (rows, min_f, max_l)
                let mut copies: BTreeMap<(u64, String, String, u64, u64, u64), (u64, u64, u64)> = BTreeMap::new();
                let mut straddling: Vec<(String, String, u64, u64, u64, u64)> = Vec::new();
                for line in text.lines().filter(|l| !l.is_empty()) {
                    let v: serde_json::Value = serde_json::from_str(line).map_err(|e| unavailable("reading app sources", e))?;
                    let source_id = v["source_id"].as_u64().unwrap_or_default();
                    let producer = v["producer"].as_str().unwrap_or_default().to_string();
                    let epoch = v["epoch"].as_str().unwrap_or_default().to_string();
                    let seq = v["seq"].as_u64().unwrap_or_default();
                    let rk = v["k"].as_u64().unwrap_or_default();
                    let b_b = v["b_b"].as_u64().unwrap_or_default();
                    let b_n = v["b_n"].as_u64().unwrap_or_default();
                    let b_f = v["b_f"].as_u64().unwrap_or_default();
                    let b_l = v["b_l"].as_u64().unwrap_or_default();
                    if b_f >= from && b_l <= to {
                        let m = b_b / per_min;
                        let e = copies.entry((source_id, producer, epoch, seq, rk, m)).or_insert((0, u64::MAX, 0));
                        e.0 += b_n;
                        e.1 = e.1.min(b_f);
                        e.2 = e.2.max(b_l);
                    } else if b_f <= to && b_l >= from {
                        straddling.push((producer, epoch, seq, rk, source_id, b_b));
                    }
                }
                if !straddling.is_empty() {
                    let spare2 = budget.saturating_sub(examined);
                    if spare2 == 0 {
                        return Ok(Ok(None));
                    }
                    let limits2 = crate::app_logs::LIMITS.replace("max_rows_to_read = 100000000", &format!("max_rows_to_read = {spare2}"));
                    let tuples = straddling
                        .iter()
                        .map(|(p, e, sq, rk, sid, bb)| format!("('{p}','{e}',{sq},{rk},{sid},{bb})"))
                        .collect::<Vec<_>>()
                        .join(",");
                    let ks: BTreeSet<u64> = straddling.iter().map(|t| t.3).collect();
                    let k_in = ks.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
                    let bucket_times = straddling
                        .iter()
                        .map(|(_, _, _, _, _, bb)| {
                            let lo = bb.saturating_mul(size).max(from);
                            let hi = bb.saturating_add(1).saturating_mul(size).saturating_sub(1).min(to);
                            format!("{time} BETWEEN {lo} AND {hi}")
                        })
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let raw_sql = format!(
                        "SELECT source_id, producer, epoch, seq, k, intDiv({time}, {MINUTE_NS}) AS u_m, count() AS u_n, min({time}) AS u_f, max({time}) AS u_l \
                         FROM {table} WHERE tenant = {{tenant:String}} AND k IN ({k_in}) AND ({bucket_times}) \
                         AND (producer, epoch, seq, k, source_id, intDiv({time}, {size})) IN ({tuples}) \
                         GROUP BY source_id, producer, epoch, seq, k, u_m SETTINGS {limits2} FORMAT JSONEachRow"
                    );
                    let raw_text = match self.clickhouse_read(&raw_sql, &params).await {
                        Ok((text, read)) => {
                            examined += read;
                            text
                        }
                        Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS)") => return Ok(Ok(None)),
                        Err(StoreError::Unavailable(why)) => return app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
                    };
                    if examined > budget {
                        return Ok(Ok(None));
                    }
                    for line in raw_text.lines().filter(|l| !l.is_empty()) {
                        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| unavailable("reading app sources", e))?;
                        let source_id = v["source_id"].as_u64().unwrap_or_default();
                        let producer = v["producer"].as_str().unwrap_or_default().to_string();
                        let epoch = v["epoch"].as_str().unwrap_or_default().to_string();
                        let seq = v["seq"].as_u64().unwrap_or_default();
                        let rk = v["k"].as_u64().unwrap_or_default();
                        let m = v["u_m"].as_u64().unwrap_or_default();
                        let u_n = v["u_n"].as_u64().unwrap_or_default();
                        let u_f = v["u_f"].as_u64().unwrap_or_default();
                        let u_l = v["u_l"].as_u64().unwrap_or_default();
                        let e = copies.entry((source_id, producer, epoch, seq, rk, m)).or_insert((0, u64::MAX, 0));
                        e.0 += u_n;
                        e.1 = e.1.min(u_f);
                        e.2 = e.2.max(u_l);
                    }
                }
                // Keep earliest K per (source_id, producer, epoch, seq, minute), matching `firsts_sql`.
                let mut firsts: BTreeMap<(u64, String, String, u64, u64), (u64, u64, u64, u64)> = BTreeMap::new();
                for ((source_id, producer, epoch, seq, rk, m), (n, f, l)) in copies {
                    let slot = firsts.entry((source_id, producer, epoch, seq, m)).or_insert((u64::MAX, 0, u64::MAX, 0));
                    if rk < slot.0 {
                        *slot = (rk, n, f, l);
                    }
                }
                for ((source_id, producer, _, _, m), (_, n, f, l)) in firsts {
                    let key = (producer, source_id);
                    if left.get(&key).is_some_and(|bm| bm.contains(&(m / per_bucket))) {
                        count(&mut counted, key, n, f, l);
                    }
                }
            } else {
                // The coarse summary has already named each source and kept its attributes.
                let plan = sources_plan(stream, &rows, from, to, "m_", true, true);
                let sql = format!("SELECT m_source_id, m_sender_id, m_minute, m_rows, m_first_ns, m_last_ns FROM ({plan}) SETTINGS {limits} FORMAT JSONEachRow");
                let text = match self.clickhouse_read(&sql, &params).await {
                    Ok((text, read)) => {
                        examined += read;
                        text
                    }
                    Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS)") => return Ok(Ok(None)),
                    Err(StoreError::Unavailable(why)) => return app_refusal(&why).map(|r| Ok(Err(r))).unwrap_or(Err(StoreError::Unavailable(why))),
                };
                if examined > budget {
                    return Ok(Ok(None));
                }
                for line in text.lines().filter(|l| !l.is_empty()) {
                    let v: serde_json::Value = serde_json::from_str(line).map_err(|e| unavailable("reading app sources", e))?;
                    let num = |f: &str| v[format!("m_{f}").as_str()].as_u64().unwrap_or_default();
                    let key = (v["m_sender_id"].as_str().unwrap_or_default().to_string(), num("source_id"));
                    if left.get(&key).is_some_and(|m| m.contains(&(num("minute") / per_bucket))) {
                        count(&mut counted, key, num("rows"), num("first_ns"), num("last_ns"));
                    }
                }
            }
        }
        // A source is one that has a row in the window, at K.
        let found = counted.into_iter().filter(|(_, (n, ..))| *n > 0).filter_map(|(key, (n, f, l))| named.remove(&key).map(|s| crate::store::SourceSeen { rows: n, first_ns: f, last_ns: l, ..s })).collect();
        Ok(Ok(Some((found, examined))))
    }

    /// After a gateway stopped between storing a batch and noting it: puts the runs of what it
    /// stored on the roster and publishes the log through it. Run when a gateway starts.
    pub async fn recover(&self, tenant: &str) -> Result<(), StoreError> {
        let published = self.published(tenant).await?;
        // First, every insert in the journal is made final, so that what is found is all there will be.
        self.settle(tenant).await?;
        let void = self.not_void(tenant).await?;
        let text = self.clickhouse_with(&format!("SELECT producer, epoch, min(k) AS first_k, max(k) AS last_k, arraySort(groupArray(seq)) AS seqs FROM infrensic_records WHERE tenant = {{tenant:String}} AND k > {published}{void} GROUP BY producer, epoch FORMAT JSONEachRow"), None, &[("tenant", tenant)]).await?;
        let mut through = published;
        for line in text.lines().filter(|l| !l.is_empty()) {
            let row: Stray = serde_json::from_str(line).map_err(|e| unavailable("reading a stored row", e))?;
            let (Ok(p), Ok(e)) = (u128::from_str_radix(&row.producer, 16), u128::from_str_radix(&row.epoch, 16)) else { continue };
            self.enlist(tenant, Id128(p), Id128(e), row.first_k).await?;
            // And noted, as the batch that stored them would have noted them.
            self.acknowledge(tenant, Stream::Records, Id128(p), Id128(e), &crate::store::runs(row.seqs.iter().copied()), row.last_k, None).await?;
            through = through.max(row.last_k);
        }
        let through = through as i64;
        self.with_postgres(async |pg| pg.execute("INSERT INTO log_position (tenant, next_k, published_k, acked_k) VALUES ($1, $2::bigint + 1, $2::bigint, $2::bigint) ON CONFLICT (tenant) DO UPDATE SET acked_k = GREATEST(log_position.acked_k, EXCLUDED.acked_k), published_k = GREATEST(log_position.published_k, EXCLUDED.published_k)", &[&tenant, &through]).await).await.map(|_| ())
    }

    /// How many reads of a window's sources this store has made: one for each placement or tie.
    pub fn sources_read(&self) -> usize {
        self.sources_read.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many rows the reads that count what they examine have examined: a placement's. For tests.
    pub fn rows_read(&self) -> u64 {
        self.rows_read.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Every row stored for a tenant, a record once for each time it was stored. For tests.
    pub async fn stored_rows(&self, tenant: &str) -> Result<u64, StoreError> {
        let text = self.clickhouse_with("SELECT count() FROM infrensic_records WHERE tenant = {tenant:String}", None, &[("tenant", tenant)]).await?;
        text.trim().parse().map_err(|e| unavailable("counting rows", e))
    }

    /// Every row of an app table stored for a tenant, a request's rows once for each time they
    /// were stored, void or not. For tests: reads take each request's rows once.
    pub async fn app_rows_stored(&self, tenant: &str, stream: Stream) -> Result<u64, StoreError> {
        let text = self.clickhouse_with(&format!("SELECT count() FROM {} WHERE tenant = {{tenant:String}} SETTINGS apply_mutations_on_fly=0", stream.table()), None, &[("tenant", tenant)]).await?;
        text.trim().parse().map_err(|e| unavailable("counting rows", e))
    }

    /// Days in each app table's persisted TTL. A table newly created without a TTL uses
    /// the default read horizon until the gateway installs its configured rule.
    async fn table_ttls(&self) -> Result<BTreeMap<Stream, u64>, StoreError> {
        let sql = "SELECT name, extract(create_table_query,'toIntervalDay[(]([0-9]+)[)]') FROM system.tables
            WHERE database=currentDatabase() AND name IN ('app_points','app_logs','app_spans') FORMAT TSV";
        let mut ttls = BTreeMap::new();
        for row in self.clickhouse(sql, None).await?.lines() {
            if let Some((table, days)) = row.split_once('\t') && !days.is_empty() && let Some(stream) = Stream::parse(table) {
                ttls.insert(stream, days.parse().map_err(|e| unavailable("reading the previous retention", e))?);
            }
        }
        Ok(ttls)
    }

    /// Publish the read horizon once ClickHouse accepts each table's TTL metadata. Existing
    /// parts keep their recorded expiry times until a TTL merge applies the current rule.
    pub async fn set_app_retention(&self, retention: crate::store::Retention) -> Result<(), StoreError> {
        let _writer = crate::store::WRITER.lock().await;
        let ttls = Box::pin(self.table_ttls()).await?;
        for stream in [Stream::AppPoints, Stream::AppLogs, Stream::AppSpans] {
            let days = retention.days(stream);
            if ttls.get(&stream) == Some(&days) {
                continue;
            }
            let table = stream.table();
            let time = crate::store_app::time_column(stream);
            let previous = ttls.get(&stream).copied().unwrap_or_else(|| crate::store::Retention::default().days(stream));
            // The delete belongs to the parts inserted before this ALTER. Reads apply it
            // immediately, including after a restart. Later backdated inserts are independent.
            let expired = if days > previous {
                let cutoff = crate::otlp_http::now_ns().saturating_sub(previous.saturating_mul(crate::store::STORABLE_LIFE_NS));
                format!("DELETE WHERE {time} < {cutoff}, ")
            } else {
                String::new()
            };
            let rule = format!("toDateTime(intDiv({time}, 1000000000)) + toIntervalDay({days})");
            let alter = format!("ALTER TABLE {table} {expired}MODIFY TTL {rule} SETTINGS materialize_ttl_after_modify=0, mutations_sync=0");
            self.clickhouse_answer(&alter, None, &[], None, None).await?;
        }
        *self.retention.write().unwrap() = Some(retention);
        Ok(())
    }

    /// Merges the app tables now. Parts due for TTL processing use the current rule. For tests.
    pub async fn merge_app_tables(&self) -> Result<(), StoreError> {
        for stream in [Stream::AppPoints, Stream::AppLogs, Stream::AppSpans] {
            self.clickhouse(&format!("OPTIMIZE TABLE {} FINAL", stream.table()), None).await?;
        }
        Ok(())
    }

    /// The same store with ClickHouse at another address. For tests of what happens when it does not answer.
    pub fn with_clickhouse(mut self, url: &str) -> SqlStore {
        self.clickhouse = url.trim_end_matches('/').to_string();
        self.run_ends.lock().unwrap().clear();
        self
    }

    /// Runs one statement on ClickHouse. `data` is the rows of an insert.
    async fn clickhouse(&self, query: &str, data: Option<String>) -> Result<String, StoreError> {
        self.clickhouse_with(query, data, &[]).await
    }

    /// The same, under a query ID of ours, so that it can be stopped by it.
    async fn clickhouse_as(&self, query_id: &str, query: &str, data: Option<String>) -> Result<String, StoreError> {
        self.clickhouse_request(query, data, &[], Some(query_id)).await
    }

    /// The same, with values for the statement's `{name:Type}` places. A value is never pasted into a statement.
    async fn clickhouse_with(&self, query: &str, data: Option<String>, params: &[(&str, &str)]) -> Result<String, StoreError> {
        self.clickhouse_request(query, data, params, None).await
    }

    async fn clickhouse_request(&self, query: &str, data: Option<String>, params: &[(&str, &str)], query_id: Option<&str>) -> Result<String, StoreError> {
        self.clickhouse_summary(query, data, params, query_id).await.map(|(text, _)| text)
    }

    /// The same, with the number of rows ClickHouse says the statement wrote.
    async fn clickhouse_summary(&self, query: &str, data: Option<String>, params: &[(&str, &str)], query_id: Option<&str>) -> Result<(String, Option<u64>), StoreError> {
        let (text, summary) = self.clickhouse_answer(query, data, params, query_id, Some(CLICKHOUSE_TIMEOUT)).await?;
        Ok((text, summary_count(&summary, "written_rows")))
    }

    /// A read, with the number of rows ClickHouse says it examined. A read it gives no count of
    /// is not answered: what it examined cannot be told, and a bound spent by it would be spent
    /// by nothing.
    async fn clickhouse_read(&self, query: &str, params: &[(&str, &str)]) -> Result<(String, u64), StoreError> {
        let (text, summary) = self.clickhouse_answer(query, None, params, None, Some(CLICKHOUSE_TIMEOUT)).await?;
        let read = summary_count(&summary, "read_rows").ok_or_else(|| unavailable("ClickHouse", "its answer did not say how many rows it read"))?;
        self.rows_read.fetch_add(read, std::sync::atomic::Ordering::SeqCst);
        Ok((text, read))
    }

    /// The most ClickHouse requests this store has had in flight at once. For tests.
    pub fn clickhouse_requests_peak(&self) -> usize {
        self.requests_peak.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The statement's answer, and its summary as ClickHouse gives it once the statement ended:
    /// sent when one of `CLICKHOUSE_REQUESTS` is free, which it holds until its answer is read.
    /// Every ClickHouse request of this store goes through here, and none waits for another while
    /// it holds one.
    async fn clickhouse_answer(&self, query: &str, data: Option<String>, params: &[(&str, &str)], query_id: Option<&str>, timeout: Option<Duration>) -> Result<(String, Option<serde_json::Value>), StoreError> {
        self.send_clickhouse(query, data, params, query_id, timeout).await
    }

    async fn send_clickhouse(&self, query: &str, data: Option<String>, params: &[(&str, &str)], query_id: Option<&str>, timeout: Option<Duration>) -> Result<(String, Option<serde_json::Value>), StoreError> {
        let _turn = self.requests.acquire().await.map_err(|e| unavailable("ClickHouse", e))?;
        let _open = Open::new(&self.requests_open, &self.requests_peak);
        // A statement without rows goes in the body, so that every request has one.
        // The answer waits for the end of the statement, so that an error part way is an error status, not a success with the error after it.
        let request = self.http.post(&self.clickhouse).query(&[("output_format_json_quote_64bit_integers", "0"), ("wait_end_of_query", "1"), ("apply_mutations_on_fly", "1")]);
        let request = match timeout {
            Some(t) => request.timeout(t),
            None => request,
        };
        let request = match query_id {
            Some(id) => request.query(&[("query_id", id)]),
            None => request,
        };
        let params: Vec<_> = params.iter().map(|(name, value)| (format!("param_{name}"), string_param(value))).collect();
        let request = request.query(&params);
        let request = match data {
            Some(rows) => request.query(&[("query", query)]).body(rows),
            None => request.body(query.to_string()),
        };
        let response = request.header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &self.clickhouse_password).send().await.map_err(|e| unavailable("ClickHouse", e))?;
        let status = response.status();
        let summary = response.headers().get("x-clickhouse-summary").and_then(|v| v.to_str().ok()).and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok());
        let text = response.text().await.map_err(|e| unavailable("ClickHouse", e))?;
        if !status.is_success() {
            return Err(unavailable("ClickHouse", format!("{status}: {}", text.lines().next().unwrap_or(""))));
        }
        Ok((text, summary))
    }

    /// Decode points as their bytes arrive. Bound both an incomplete row and the accumulated
    /// row buffers before extending either allocation.
    async fn clickhouse_rows(&self, query: &str, params: &[(&str, &str)], limit: usize, senders: Option<&BTreeMap<u64, Id128>>, skip_buckets: bool) -> Result<Vec<((u64, u32), crate::store::Core)>, StoreError> {
        let _turn = self.requests.acquire().await.map_err(|e| unavailable("ClickHouse", e))?;
        let _open = Open::new(&self.requests_open, &self.requests_peak);
        // Each value through the one binder, and the request within the store's time, as every other.
        let params: Vec<_> = params.iter().map(|(name, value)| (format!("param_{name}"), string_param(value))).collect();
        let request = self.http.post(&self.clickhouse).timeout(CLICKHOUSE_TIMEOUT).query(&[("wait_end_of_query", "1"), ("apply_mutations_on_fly", "1")]).query(&params).body(query.to_string());
        let mut response = request.header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &self.clickhouse_password).send().await.map_err(|e| unavailable("ClickHouse", e))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.map_err(|e| unavailable("ClickHouse", e))?;
            return Err(unavailable("ClickHouse", format!("{status}: {}", text.lines().next().unwrap_or(""))));
        }
        let (mut out, mut held) = (Vec::new(), Vec::new());
        let mut arrays = 0usize;
        let mut previous_sender = None;
        let mut last_bounds: std::sync::Arc<[f64]> = Default::default();
        let over = || StoreError::Unavailable(crate::store::DECODED_LIMIT.into());
        while let Some(chunk) = response.chunk().await.map_err(|e| unavailable("ClickHouse", e))? {
            if held.len().saturating_add(chunk.len()) > limit.saturating_sub(arrays + out.capacity() * std::mem::size_of::<((u64, u32), crate::store::Core)>()) {
                return Err(over());
            }
            held.reserve_exact(chunk.len());
            held.extend_from_slice(&chunk);
            let mut at = 0;
            loop {
                let mut bin = Bin { bytes: &held, at };
                let Some((sender, stream_id, time_ns, start_ns, k, ordinal, no_value, value, bounds, counts, count)) = (|| {
                    let producer = if senders.is_none() { Some(Id128(u128::from_be_bytes(bin.take()?))) } else { None };
                    let (stream_id, time_ns, start_ns, k, ordinal, no_value, value) = (bin.u64()?, bin.u64()?, bin.u64()?, bin.u64()?, u32::from_le_bytes(bin.take()?), bin.bool()?, bin.f64()?);
                    let (bounds, counts): (&[[u8; 8]], &[[u8; 8]]) = if skip_buckets { (&[], &[]) } else { (bin.array()?, bin.array()?) };
                    Some((producer, stream_id, time_ns, start_ns, k, ordinal, no_value, value, bounds, counts, bin.u64()?))
                })() else { break };
                let sender = match (sender, previous_sender) {
                    (Some(sender), _) => sender,
                    (None, Some((id, sender))) if id == stream_id => sender,
                    (None, _) => {
                        let sender = senders.and_then(|m| m.get(&stream_id)).copied().ok_or_else(|| unavailable("reading a metric sender", "stream missing from its selection"))?;
                        previous_sender = Some((stream_id, sender));
                        sender
                    }
                };
                // Each nonempty bucket buffer also has an allocator header.
                let same = bounds.len() == last_bounds.len() && bounds.iter().zip(last_bounds.iter()).all(|(a, b)| *a == b.to_le_bytes());
                arrays += counts.len() * 8 + 16 * usize::from(!counts.is_empty());
                if !same { arrays += bounds.len() * 8 + 32 }

                if arrays + crate::store::next_bytes(&out) + held.capacity() > limit {
                    return Err(over());
                }
                if !same {
                    last_bounds = bounds.iter().copied().map(f64::from_le_bytes).collect();
                }
                out.push(((k, ordinal), crate::store::Core { stream: (sender, stream_id), time_ns, start_ns, no_value, value, count,
                    bounds: last_bounds.clone(), counts: counts.iter().copied().map(u64::from_le_bytes).collect() }));
                at = bin.at;
            }
            held.drain(..at);
        }
        if !held.is_empty() {
            return Err(unavailable("ClickHouse", format!("its answer ended {} bytes into a row", held.len())));
        }
        Ok(out)
    }

    /// Raw `RowBinary` response bytes from ClickHouse (for fast binary decoding without JSON text overhead).
    async fn clickhouse_binary(&self, query: &str, params: &[(&str, &str)]) -> Result<Vec<u8>, StoreError> {
        let _turn = self.requests.acquire().await.map_err(|e| unavailable("ClickHouse", e))?;
        let _open = Open::new(&self.requests_open, &self.requests_peak);
        let params: Vec<_> = params.iter().map(|(name, value)| (format!("param_{name}"), string_param(value))).collect();
        let request = self.http.post(&self.clickhouse).timeout(CLICKHOUSE_TIMEOUT).query(&[("wait_end_of_query", "1"), ("apply_mutations_on_fly", "1")]).query(&params).body(query.to_string());
        let response = request.header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &self.clickhouse_password).send().await.map_err(|e| unavailable("ClickHouse", e))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.map_err(|e| unavailable("ClickHouse", e))?;
            return Err(unavailable("ClickHouse", format!("{status}: {}", text.lines().next().unwrap_or(""))));
        }
        let bytes = response.bytes().await.map_err(|e| unavailable("ClickHouse", e))?;
        Ok(bytes.to_vec())
    }

    /// SQL-downsampled points per `(stream_id, step)` bucket: emits at most 2 boundary points
    /// (`first` and `last`) per bucket from `app_points_5m` (for steps >= 5m or spans >= 4h) or
    /// raw `app_points` (for steps >= 1m), decoded via `RowBinary`. Skips histogram array columns
    /// (`bounds`, `first_counts`, `last_counts`) when `skip_buckets` is true (~6x faster for sums/gauges).
    #[allow(clippy::too_many_arguments)]
    async fn bare_points_stepped(
        &self,
        tenant: &str,
        from: u64,
        to: u64,
        k: u64,
        void: &str,
        scope: &str,
        which: &str,
        pick: &str,
        senders: Option<&BTreeMap<u64, Id128>>,
        step_ns: u64,
        skip_buckets: bool,
        params: &[(String, String)],
    ) -> Result<Result<Vec<((u64, u32), crate::store::Core)>, String>, StoreError> {
        let r5 = crate::store_app::ROLLUP_5M_NS;
        let use_5m = (step_ns >= r5 || to.saturating_sub(from) >= 4 * 3_600 * 1_000_000_000)
            && self.has_points_5m.load(std::sync::atomic::Ordering::Relaxed)
            && (senders.is_some() || pick.is_empty())
            && self.void_table_clean(tenant, "app_points", void).await
            && self.published(tenant).await.is_ok_and(|pub_k| k >= pub_k.saturating_sub(5_000));
        let producer_sel = |raw: bool| match (senders.is_some(), raw) {
            (true, _) => "",
            (false, true) => "toFixedString(unhex(any(producer)), 16), ",
            (false, false) => "toFixedString(unhex(anyMerge(producer)), 16), ",
        };
        let bucket_5m = if skip_buckets { "" } else { ", argMinMerge(first_counts), argMaxMerge(last_counts)" };
        let bucket_raw = if skip_buckets { "" } else { ", argMax(bounds, (time_ns, k)), argMin(counts, (time_ns, k)), argMax(counts, (time_ns, k))" };
        let refs: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mut bounds_by_stream: BTreeMap<u64, std::sync::Arc<[f64]>> = BTreeMap::new();
        let mut from_5m = false;
        let bytes = if use_5m {
            let from_b = (from / r5) * r5;
            let to_b = (to / r5) * r5;
            let bucket_step = step_ns.max(r5);
            let sql = format!(
                "SELECT {}stream_id, minMerge(first_t), maxMerge(last_t), argMinMerge(first_start), argMaxMerge(last_start), argMinMerge(first_val), argMaxMerge(last_val), argMinMerge(first_count), argMaxMerge(last_count){bucket_5m} \
                 FROM app_points_5m WHERE tenant = {{tenant:String}} AND bucket_ns BETWEEN {from_b} AND {to_b} AND {which}{pick} \
                 GROUP BY stream_id, intDiv(bucket_ns, {bucket_step}) SETTINGS {} FORMAT RowBinary",
                producer_sel(false),
                crate::app_logs::LIMITS
            );
            let bounds_fut = async {
                if skip_buckets {
                    return Ok::<Vec<u8>, StoreError>(Vec::new());
                }
                let bsql = format!(
                    "SELECT stream_id, argMaxMerge(bounds) FROM app_points_5m \
                     WHERE tenant = {{tenant:String}} AND bucket_ns BETWEEN {from_b} AND {to_b} AND {which}{pick} \
                     GROUP BY stream_id SETTINGS {} FORMAT RowBinary",
                    crate::app_logs::LIMITS
                );
                self.clickhouse_binary(&bsql, &refs).await
            };
            let (main_res, bounds_res) = tokio::join!(self.clickhouse_binary(&sql, &refs), bounds_fut);
            match main_res {
                Ok(b) if !b.is_empty() => {
                    from_5m = true;
                    if !skip_buckets {
                        let bbytes = match bounds_res {
                            Ok(bb) => bb,
                            Err(StoreError::Unavailable(why)) => return match app_refusal(&why) { Some(r) => Ok(Err(r)), None => Err(StoreError::Unavailable(why)) },
                        };
                        let mut bbin = Bin { bytes: &bbytes, at: 0 };
                        let mut prev_b: std::sync::Arc<[f64]> = Default::default();
                        while bbin.at < bbytes.len() {
                            let Some((sid, raw_b)) = (|| Some((bbin.u64()?, bbin.array()?)))() else {
                                return Err(unavailable("ClickHouse", "stream bounds RowBinary truncated"));
                            };
                            let same = raw_b.len() == prev_b.len() && raw_b.iter().zip(prev_b.iter()).all(|(a, b)| *a == b.to_le_bytes());
                            if !same {
                                prev_b = raw_b.iter().copied().map(f64::from_le_bytes).collect();
                            }
                            bounds_by_stream.insert(sid, prev_b.clone());
                        }
                    }
                    b
                }
                // If the 5m rollup table is empty (not backfilled yet), fall back cleanly to SQL-bucketed raw `app_points`.
                Ok(_) => {
                    let sql = format!(
                        "SELECT {}stream_id, min(time_ns), max(time_ns), argMin(start_ns, (time_ns, k)), argMax(start_ns, (time_ns, k)), argMin(value, (time_ns, k)), argMax(value, (time_ns, k)), argMin(count, (time_ns, k)), argMax(count, (time_ns, k)){bucket_raw} \
                         FROM app_points WHERE {scope} AND {which}{pick} AND NOT no_value \
                         GROUP BY stream_id, intDiv(time_ns, {step_ns}) SETTINGS {} FORMAT RowBinary",
                        producer_sel(true),
                        crate::app_logs::LIMITS
                    );
                    match self.clickhouse_binary(&sql, &refs).await {
                        Ok(b) => b,
                        Err(StoreError::Unavailable(why)) => return match app_refusal(&why) { Some(r) => Ok(Err(r)), None => Err(StoreError::Unavailable(why)) },
                    }
                }
                Err(StoreError::Unavailable(why)) => return match app_refusal(&why) { Some(r) => Ok(Err(r)), None => Err(StoreError::Unavailable(why)) },
            }
        } else {
            let sql = format!(
                "SELECT {}stream_id, min(time_ns), max(time_ns), argMin(start_ns, (time_ns, k)), argMax(start_ns, (time_ns, k)), argMin(value, (time_ns, k)), argMax(value, (time_ns, k)), argMin(count, (time_ns, k)), argMax(count, (time_ns, k)){bucket_raw} \
                 FROM app_points WHERE {scope} AND {which}{pick} AND NOT no_value \
                 GROUP BY stream_id, intDiv(time_ns, {step_ns}) SETTINGS {} FORMAT RowBinary",
                producer_sel(true),
                crate::app_logs::LIMITS
            );
            match self.clickhouse_binary(&sql, &refs).await {
                Ok(b) => b,
                Err(StoreError::Unavailable(why)) => return match app_refusal(&why) { Some(r) => Ok(Err(r)), None => Err(StoreError::Unavailable(why)) },
            }
        };
        let mut bin = Bin { bytes: &bytes, at: 0 };
        let mut out = Vec::new();
        let mut last_bounds: std::sync::Arc<[f64]> = Default::default();
        while bin.at < bytes.len() {
            let Some((sender, stream_id, t0, t1, s0, s1, v0, v1, n0, n1, bounds, c0, c1)) = (|| {
                let producer = if senders.is_none() { Some(Id128(u128::from_be_bytes(bin.take()?))) } else { None };
                let (stream_id, t0, t1, s0, s1, v0, v1, n0, n1) = (bin.u64()?, bin.u64()?, bin.u64()?, bin.u64()?, bin.u64()?, bin.f64()?, bin.f64()?, bin.u64()?, bin.u64()?);
                let (bounds, c0, c1): (&[[u8; 8]], &[[u8; 8]], &[[u8; 8]]) = if skip_buckets {
                    (&[], &[], &[])
                } else if from_5m {
                    (&[], bin.array()?, bin.array()?)
                } else {
                    (bin.array()?, bin.array()?, bin.array()?)
                };
                Some((producer, stream_id, t0, t1, s0, s1, v0, v1, n0, n1, bounds, c0, c1))
            })() else {
                return Err(unavailable("ClickHouse", "stepped points RowBinary truncated"));
            };
            let sender = match sender {
                Some(s) => s,
                None => senders.and_then(|m| m.get(&stream_id)).copied().ok_or_else(|| unavailable("reading a metric sender", "stream missing from its selection"))?,
            };
            let b_ref = if skip_buckets {
                std::sync::Arc::default()
            } else if from_5m {
                bounds_by_stream.get(&stream_id).cloned().unwrap_or_default()
            } else {
                let same = bounds.len() == last_bounds.len() && bounds.iter().zip(last_bounds.iter()).all(|(a, b)| *a == b.to_le_bytes());
                if !same {
                    last_bounds = bounds.iter().copied().map(f64::from_le_bytes).collect();
                }
                last_bounds.clone()
            };
            out.push(((k, 0), crate::store::Core {
                stream: (sender, stream_id), time_ns: t0, start_ns: s0, no_value: false, value: v0, count: n0,
                bounds: b_ref.clone(), counts: if skip_buckets { Vec::new() } else { c0.iter().copied().map(u64::from_le_bytes).collect() },
            }));
            if t1 > t0 {
                out.push(((k, 1), crate::store::Core {
                    stream: (sender, stream_id), time_ns: t1, start_ns: s1, no_value: false, value: v1, count: n1,
                    bounds: b_ref, counts: if skip_buckets { Vec::new() } else { c1.iter().copied().map(u64::from_le_bytes).collect() },
                }));
            }
        }
        Ok(Ok(out))
    }

    /// An app question, under ClickHouse's limits for one: one that goes past them is refused,
    /// saying which.
    async fn app_question(&self, query: &str, params: &[(String, String)]) -> Result<Result<String, String>, StoreError> {
        let refs: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        match self.clickhouse_with(query, None, &refs).await {
            Ok(text) => Ok(Ok(text)),
            Err(StoreError::Unavailable(why)) => match app_refusal(&why) {
                Some(refused) => Ok(Err(refused)),
                None => Err(StoreError::Unavailable(why)),
            },
        }
    }

    async fn with_postgres<T>(&self, run: impl AsyncFnOnce(&tokio_postgres::Client) -> Result<T, tokio_postgres::Error>) -> Result<T, StoreError> {
        let mut slot = self.postgres.lock().await;
        let client = self.connected(&mut slot).await?;
        // The database's own message, where there is one: the driver's says only "db error".
        run(client).await.map_err(pg_error)
    }

    /// One transaction on the shared connection, committed when the work succeeds and rolled
    /// back otherwise: when it fails, and when its future is dropped part way. The connection
    /// sends the rollback before anything the next holder of the lock sends, so no later
    /// statement runs inside a transaction left open, and none commits half of one.
    async fn in_transaction<T>(&self, work: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<T, tokio_postgres::Error>) -> Result<T, StoreError> {
        self.shared_transaction(false, work).await
    }

    /// Reads on the shared connection that all see one moment: a read-only transaction whose
    /// snapshot is taken at its first statement, rolled back as `in_transaction`'s is.
    async fn in_snapshot<T>(&self, read: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<T, tokio_postgres::Error>) -> Result<T, StoreError> {
        self.shared_transaction(true, read).await
    }

    async fn shared_transaction<T>(&self, snapshot: bool, work: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<T, tokio_postgres::Error>) -> Result<T, StoreError> {
        let mut slot = self.postgres.lock().await;
        self.connected(&mut slot).await?;
        let client = slot.as_mut().ok_or_else(|| StoreError::Unavailable("PostgreSQL: no connection".into()))?;
        let mut begin = client.build_transaction();
        if snapshot {
            begin = begin.isolation_level(tokio_postgres::IsolationLevel::RepeatableRead).read_only(true);
        }
        let tx = begin.start().await.map_err(pg_error)?;
        let out = work(&tx).await.map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(out)
    }
}

impl SqlStore {
    /// Which log rows to count. The hourly source projection can prove a simpler predicate
    /// on its rows. K, voids, retention and the requested conditions still apply to each row.
    async fn log_stats_scope(&self, filter: &crate::app_logs::Filter, void: &str, from: u64, params: &mut Vec<(String, String)>) -> Result<Result<String, String>, StoreError> {
        let mut sources = sources_in(&filter.sources);
        let mut unique = false;
        let hour = crate::store_app::ROLLUPS[0];
        if filter.to_ns.saturating_sub(from) >= hour.bucket_ns {
            let (lo, hi) = (from / hour.bucket_ns, filter.to_ns / hour.bucket_ns);
            let rows = format!("FROM app_logs WHERE tenant = {{tenant:String}} AND intDiv(event_ns, {}) BETWEEN {lo} AND {hi}", hour.bucket_ns);
            // One K belongs to one request. Equal cardinalities across all the touching
            // hours prove no request was copied. Reuse of seq across epochs is conservative.
            let copies = format!("SELECT producer {rows} GROUP BY producer HAVING groupBitmap(seq) != groupBitmap(k) LIMIT 1");
            let ids = filter.sources.as_ref().filter(|s| !s.is_empty()).map(|s| {
                let ids: BTreeSet<u64> = s.iter().map(|s| s.source_id).collect();
                format!("source_id IN ({})", ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
            });
            // Test the exact (sender, ID) predicate on every source in the hours. Reading
            // by ID alone is equivalent only if no unselected sender shares a selected ID.
            let proof = match &ids {
                Some(ids) => format!("SELECT NOT EXISTS({copies}), max({ids} AND NOT (1{sources})), max(NOT (1{sources})) FROM (SELECT producer, source_id {rows} GROUP BY producer, source_id HAVING count() > 0)"),
                None => format!("SELECT NOT EXISTS({copies}), 0, 1"),
            };
            let sql = format!("{proof} SETTINGS preferred_optimize_projection_name='{}', {} FORMAT TSV", hour.name, crate::app_logs::LIMITS);
            let flags = match self.app_question(&sql, params).await? {
                Ok(answer) => answer,
                Err(why) => return Ok(Err(why)),
            };
            let [once, mixed, outside] = flags.trim().split('\t').collect::<Vec<_>>()[..] else { return Err(unavailable("reading the log scope", "missing source or copy counts")) };
            unique = once == "1";
            if outside == "0" {
                sources.clear();
            } else if mixed == "0" && let Some(ids) = ids {
                sources = format!(" AND {ids}");
            }
        }
        Ok(Ok(crate::app_logs::selected_logs_where(filter, void, from, unique, &sources, params)))
    }

    /// Substitute IDs for expensive per-point predicates only when *every* selector of
    /// each chosen ID matches. A legacy ID may belong to two senders. A mixed ID or too
    /// many historical candidates means the original window and predicates decide.
    async fn matching_ids(&self, which: &str, pick: &str, params: &[(String, String)]) -> Result<Option<(String, BTreeMap<u64, Id128>)>, StoreError> {
        let limit = crate::store::MAX_STREAMS + 1;
        let selectors = stream_selectors(which);
        let sql = format!("SELECT stream_id, min(1{pick}), min(producer), max(producer) FROM ({selectors}) GROUP BY stream_id HAVING max(1{pick}) LIMIT {limit} SETTINGS preferred_optimize_projection_name='stream_match', {} FORMAT TSV", crate::app_logs::LIMITS);
        // This proof spans older parts than the asked window. If it runs out of its own
        // budget, the ordinary read still has to establish the answer or refuse it.
        let Ok(rows) = self.app_question(&sql, params).await? else { return Ok(None) };
        let mut senders = BTreeMap::new();
        for row in rows.lines() {
            let mut columns = row.split('\t');
            let (Some(id), Some(all), Some(first), Some(last)) = (columns.next(), columns.next(), columns.next(), columns.next()) else {
                return Err(unavailable("reading the metric stream selectors", "missing selection"));
            };
            if all != "1" || first != last || senders.len() == crate::store::MAX_STREAMS {
                return Ok(None);
            }
            let id = id.parse::<u64>().map_err(|e| unavailable("reading a metric stream ID", e))?;
            let sender = u128::from_str_radix(first, 16).map_err(|e| unavailable("reading a metric sender", e))?;
            senders.insert(id, Id128(sender));
        }
        let ids = senders.keys().map(u64::to_string).collect::<Vec<_>>();
        let pick = if ids.is_empty() { " AND 0".into() } else { format!(" AND stream_id IN ({})", ids.join(",")) };
        Ok(Some((pick, senders)))
    }

    /// The name, labels, resource and kind of each stream `pick` names, by its ID, from its
    /// points in the window `a` to `b`: what its every point shares, which its ID is made of, so
    /// that any of its points tells them. At most `limit` and one more, when given.
    #[allow(clippy::too_many_arguments)]
    async fn streams_meta(&self, base: &str, which: &str, pick: &str, (a, b): (u64, u64), limit: Option<usize>, params: &[(String, String)]) -> Result<Result<BTreeMap<(Id128, u64), crate::otlp::PointRow>, String>, StoreError> {
        let mut streams: BTreeMap<(Id128, u64), crate::otlp::PointRow> = BTreeMap::new();
        let limit = limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default();
        let sql = format!(
            // Aliases of their own: an alias named as a column would stand for the aggregate in WHERE.
            "SELECT producer, stream_id, any(service) AS m_service, any(resource) AS m_resource, any(source_id) AS m_source_id, any(name) AS m_name, any(unit) AS m_unit, toString(any(kind)) AS m_kind, toString(any(temporality)) AS m_temporality, any(monotonic) AS m_monotonic, any(scope) AS m_scope, any(scope_version) AS m_scope_version, any(labels) AS m_labels FROM app_points WHERE {base} AND time_ns BETWEEN {a} AND {b} AND {which}{pick} GROUP BY producer, stream_id{limit} SETTINGS {}, max_result_bytes = 16777216, result_overflow_mode = 'throw' FORMAT JSONEachRow",
            crate::app_logs::LIMITS
        );
        let meta = match self.app_question(&sql, params).await? {
            Ok(text) => text,
            Err(refused) => return Ok(Err(refused)),
        };
        for line in meta.lines().filter(|l| !l.is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line).map_err(|e| unavailable("reading app streams", e))?;
            let text = |k: &str| v[format!("m_{k}").as_str()].as_str().unwrap_or_default().to_string();
            let map = |k: &str| v[format!("m_{k}").as_str()].as_object().map(|o| o.iter().map(|(a, b)| (a.clone(), b.as_str().unwrap_or_default().to_string())).collect()).unwrap_or_default();
            let origin = std::sync::Arc::new(crate::otlp::Origin { service: text("service"), resource: map("resource"), source_id: v["m_source_id"].as_u64().unwrap_or_default() });
            let kind = match text("kind").as_str() {
                "sum" => crate::otlp::PointKind::Sum,
                "histogram" => crate::otlp::PointKind::Histogram,
                _ => crate::otlp::PointKind::Gauge,
            };
            let temporality = match text("temporality").as_str() {
                "cumulative" => crate::otlp::Temporality::Cumulative,
                "delta" => crate::otlp::Temporality::Delta,
                _ => crate::otlp::Temporality::None,
            };
            let id = v["stream_id"].as_u64().unwrap_or_default();
            let sender = u128::from_str_radix(v["producer"].as_str().unwrap_or_default(), 16).map_err(|e| unavailable("reading a metric sender", e))?;
            streams.insert((Id128(sender), id), crate::otlp::PointRow { origin, name: text("name"), unit: text("unit"), kind, temporality, monotonic: v["m_monotonic"].as_bool().unwrap_or_default(), scope: text("scope"), scope_version: text("scope_version"), stream_id: id, time_ns: 0, start_ns: 0, no_value: false, value: f64::NAN, bounds: Vec::new(), counts: Vec::new(), count: 0, sum: f64::NAN, labels: map("labels") });
        }
        Ok(Ok(streams))
    }

    /// The points of the streams `pick` names, bare, each with the K it was stored at, in no order: as ClickHouse
    /// reads them, in `RowBinary`, decoded as they arrive, so nothing is sorted or held as text
    /// on either side. Refused past twice `max_points`, before they are sent: two copies of a
    /// point are one, which the reader decides.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    async fn bare_points(&self, scope: &str, which: &str, pick: &str, senders: Option<&BTreeMap<u64, Id128>>, max_points: usize, max_bytes: usize, skip_buckets: bool, params: &[(String, String)]) -> Result<Result<Vec<((u64, u32), crate::store::Core)>, String>, StoreError> {
        let most = max_points.saturating_mul(2);
        // A proven single producer per selected ID can be decoded from the selector once.
        let producer = if senders.is_some() { "" } else { "toFixedString(unhex(producer), 16), " };
        let bucket_cols = if skip_buckets { "" } else { "bounds, counts, " };
        let sql = format!("SELECT {producer}stream_id, time_ns, start_ns, k, ordinal, no_value, value, {bucket_cols}count FROM app_points WHERE {scope} AND {which}{pick} LIMIT {} SETTINGS {}, max_result_rows = {most}, result_overflow_mode = 'throw' FORMAT RowBinary", most + 1, crate::app_logs::LIMITS);
        let refs: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        match self.clickhouse_rows(&sql, &refs, max_bytes, senders, skip_buckets).await {
            Err(StoreError::Unavailable(why)) if why == crate::store::DECODED_LIMIT => Ok(Err(why)),
            Ok(cores) => Ok(Ok(cores)),
            Err(StoreError::Unavailable(why)) if why.contains("(TOO_MANY_ROWS_OR_BYTES)") => Ok(Err(crate::store::too_many_points(max_points))),
            Err(StoreError::Unavailable(why)) => match app_refusal(&why) {
                Some(refused) => Ok(Err(refused)),
                None => Err(StoreError::Unavailable(why)),
            },
        }
    }

    /// Positions and the journal's row, and an app insert's pending outcomes, in one transaction.
    async fn reserve_with(&self, tenant: &str, n: u64, intent: &Intent, pending: &crate::enrich::Tally) -> Result<u64, StoreError> {
        let n = n.max(1) as i64;
        let (stream, producer, epoch, first_seq, last_seq) = (intent.stream.name(), intent.producer.to_string(), intent.epoch.to_string(), intent.first_seq as i64, intent.last_seq as i64);
        let expected_rows = intent.rows as i64;
        // The positions and the journal's row together: an insert is never sent with no row to say so.
        let first = self
            .in_transaction(async |pg| {
                // One statement, so two reservations cannot be given the same positions.
                let row = pg.query_one("INSERT INTO log_position (tenant, next_k) VALUES ($1, 1 + $2::bigint) ON CONFLICT (tenant) DO UPDATE SET next_k = log_position.next_k + $2::bigint RETURNING next_k - $2::bigint", &[&tenant, &n]).await?;
                let first: i64 = row.get(0);
                pg.execute(
                    "INSERT INTO insert_journal (tenant, query_id, stream, producer, epoch, first_seq, last_seq, first_k, last_k, expected_rows) VALUES ($1, $2, $3, $4, $5, $6::bigint, $7::bigint, $8::bigint, $8::bigint + $9::bigint - 1, $10::bigint)",
                    &[&tenant, &intent.query_id, &stream, &producer, &epoch, &first_seq, &last_seq, &first, &n, &expected_rows],
                )
                .await?;
                for (&(kind, outcome), &count) in &pending.0 {
                    pg.execute("INSERT INTO enrich_pending (tenant, query_id, kind, outcome, n) VALUES ($1, $2, $3, $4, $5::bigint)", &[&tenant, &intent.query_id, &crate::enrich::kind_name(kind), &outcome.name(), &(count as i64)]).await?;
                }
                Ok(first)
            })
            .await?;
        Ok(first as u64)
    }
}

impl Store for SqlStore {
    async fn stored_runs(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<Vec<(u64, u64)>, StoreError> {
        let (producer, epoch, first, last, stream) = (producer.to_string(), epoch.to_string(), first as i64, last as i64, stream.name());
        let rows = self
            .with_postgres(async |pg| {
                pg.query("SELECT first_seq, last_seq FROM stored_range WHERE tenant = $1 AND producer = $2 AND epoch = $3 AND stream = $6 AND first_seq <= $5::bigint AND last_seq >= $4::bigint ORDER BY first_seq", &[&tenant, &producer, &epoch, &first, &last, &stream]).await
            })
            .await?;
        Ok(rows.iter().map(|r| (r.get::<_, i64>(0) as u64, r.get::<_, i64>(1) as u64)).collect())
    }

    async fn reserve(&self, tenant: &str, n: u64, intent: &Intent) -> Result<u64, StoreError> {
        self.reserve_with(tenant, n, intent, &crate::enrich::Tally::default()).await
    }

    async fn reserve_app(&self, tenant: &str, intent: &Intent, pending: &crate::enrich::Tally) -> Result<u64, StoreError> {
        self.reserve_with(tenant, 1, intent, pending).await
    }

    async fn enrich_counts(&self, tenant: &str) -> Result<crate::enrich::Tally, StoreError> {
        let rows = self.with_postgres(async |pg| pg.query("SELECT kind, outcome, n FROM enrich_count WHERE tenant = $1", &[&tenant]).await).await?;
        let mut tally = crate::enrich::Tally::default();
        for r in rows {
            // A kind or outcome this server does not know is a later server's: not this one's to say.
            if let (Some(kind), Some(outcome)) = (crate::enrich::kind_parse(r.get(0)), crate::enrich::Outcome::parse(r.get(1))) {
                tally.add(kind, outcome, r.get::<_, i64>(2) as u64);
            }
        }
        Ok(tally)
    }

    async fn insert(&self, tenant: &str, query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
        let (Some(first), Some(last)) = (rows.first().map(|r| r.stored.k), rows.last().map(|r| r.stored.k)) else { return Ok(()) };
        let mut body = String::new();
        for row in rows {
            let r = &row.stored.record;
            let kind = serde_json::to_value(&r.body).ok().and_then(|v| v.get("kind").and_then(|k| k.as_str().map(str::to_string))).unwrap_or_default();
            let (started, first_seq) = match &r.body {
                infr_model::v2::Body::Scan(scan) => (scan.started_boot_ns, scan.first_seq),
                _ => (0, 0),
            };
            // The line as it arrived, not the record written out again.
            let out = serde_json::json!({ "tenant": tenant, "k": row.stored.k, "producer": r.producer.to_string(), "epoch": r.epoch.to_string(), "seq": r.seq, "boot_ns": r.boot_ns, "wall_ns": r.wall_ns, "kind": kind, "scan_started_boot_ns": started, "scan_first_seq": first_seq, "line": row.line });
            body.push_str(&out.to_string());
            body.push('\n');
        }
        if let Err(e) = self.clickhouse_as(query_id, "INSERT INTO infrensic_records SETTINGS async_insert = 0 FORMAT JSONEachRow", Some(body)).await {
            return self.failed_insert(tenant, query_id, Stream::Records, rows, first, last, e).await;
        }
        // And the rows are counted. Their positions were given to this insert alone, so the count
        // is of this insert. A batch is one run's: the count reads that run's sequence numbers.
        let one_run = rows.iter().all(|r| r.stored.record.producer == rows[0].stored.record.producer && r.stored.record.epoch == rows[0].stored.record.epoch);
        let (lo, hi) = (rows.iter().map(|r| r.stored.record.seq).min().unwrap_or(0), rows.iter().map(|r| r.stored.record.seq).max().unwrap_or(0));
        let run = if one_run { format!(" AND producer = '{}' AND epoch = '{}' AND seq BETWEEN {lo} AND {hi}", rows[0].stored.record.producer, rows[0].stored.record.epoch) } else { String::new() };
        let counted = self.clickhouse_with(&format!("SELECT count() FROM infrensic_records WHERE tenant = {{tenant:String}}{run} AND k BETWEEN {first} AND {last}"), None, &[("tenant", tenant)]).await?;
        match counted.trim().parse::<usize>() {
            Ok(n) if n == rows.len() => Ok(()),
            _ => Err(unavailable("ClickHouse", format!("an insert of {} rows left {} of them stored", rows.len(), counted.trim()))),
        }
    }

    async fn insert_samples(&self, tenant: &str, query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
        let (Some(first), Some(last)) = (rows.first().map(|r| r.stored.k), rows.last().map(|r| r.stored.k)) else { return Ok(()) };
        let values = crate::store::sample_rows(rows);
        let mut body = String::new();
        for v in &values {
            let out = serde_json::json!({ "tenant": tenant, "producer": v.producer.to_string(), "epoch": v.epoch.to_string(), "seq": v.seq, "k": v.k, "boot_id": v.boot_id, "boot_ns": v.boot_ns, "wall_ns": v.wall_ns, "subject": v.subject, "metric": v.metric, "value": v.value, "note": v.note });
            body.push_str(&out.to_string());
            body.push('\n');
        }
        // One block, so one part: the batch is stored whole or not at all.
        let query = "INSERT INTO metric_samples SETTINGS async_insert = 0, max_insert_block_size = 100000000, min_insert_block_size_rows = 0, min_insert_block_size_bytes = 0 FORMAT JSONEachRow";
        let has_s5 = self.has_samples_5m.load(std::sync::atomic::Ordering::Relaxed);
        match self.clickhouse_summary(query, Some(body), &[], Some(query_id)).await {
            Ok((_, Some(written))) if written == values.len() as u64 || (has_s5 && written >= values.len() as u64) => Ok(()),
            // ClickHouse answered and did not say how much it wrote, or said another number: it is counted.
            Ok((_, written)) => self.failed_insert(tenant, query_id, Stream::Samples, rows, first, last, unavailable("ClickHouse", format!("an insert of {} rows says it wrote {written:?}", values.len()))).await,
            Err(e) => self.failed_insert(tenant, query_id, Stream::Samples, rows, first, last, e).await,
        }
    }

    async fn app_receipt(&self, tenant: &str, sender: Id128, stream: Stream, digest: &str, rejected: u64, why: &str, now_ns: u64, accepted: u64, log_received_ns: Option<u64>) -> Result<crate::store::Receipt, StoreError> {
        let (sender, stream, now, horizon, rejected) = (sender.to_string(), stream.name(), now_ns as i64, (now_ns as i64).saturating_sub(crate::store::RECEIPT_NS as i64), rejected as i64);
        let row = self.with_postgres(async |pg| pg.query_one(
            "SELECT sequence_number,refused,reason,fresh,terminal,log_time FROM infr_claim_receipt($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &[&tenant, &sender, &stream, &digest, &rejected, &why, &now, &horizon, &(accepted as i64), &log_received_ns.map(|at| at as i64)]).await).await?;
        Ok(crate::store::Receipt { seq: row.get::<_, i64>(0) as u64, rejected: row.get::<_, i64>(1) as u64, why: row.get(2), new: row.get(3), terminal: row.get(4), first_received_ns: row.get::<_, Option<i64>>(5).map(|at| at as u64) })
    }

    async fn insert_app(&self, tenant: &str, query_id: &str, sender: &crate::store::Sender, seq: u64, k: u64, received_ns: u64, rows: &crate::otlp::AppRows) -> Result<(), StoreError> {
        let stream = match rows {
            crate::otlp::AppRows::Points(_) => Stream::AppPoints,
            crate::otlp::AppRows::Logs(_) => Stream::AppLogs,
            crate::otlp::AppRows::Spans(_) => Stream::AppSpans,
        };
        let body = crate::store_app::body(tenant, sender, seq, k, received_ns, rows);
        // One block, so one part: the request is stored whole or not at all.
        let query = format!("INSERT INTO {} SETTINGS async_insert = 0, max_insert_block_size = 100000000, min_insert_block_size_rows = 0, min_insert_block_size_bytes = 0 FORMAT JSONEachRow", stream.table());
        let has_p5 = stream == Stream::AppPoints && self.has_points_5m.load(std::sync::atomic::Ordering::Relaxed);
        let outcome = self.clickhouse_summary(&query, Some(body), &[], Some(query_id)).await;
        if matches!(outcome, Ok((_, Some(written))) if written == rows.len() as u64 || (has_p5 && written >= rows.len() as u64)) {
            return Ok(());
        }
        // Not known to be whole: stopped, and counted.
        let why = match outcome {
            Ok((_, written)) => unavailable("ClickHouse", format!("an insert of {} rows says it wrote {written:?}", rows.len())),
            Err(e) => e,
        };
        match self.finish_insert(tenant, query_id, stream, sender.id, sender.id, k, k).await {
            Ok(stored) if stored == vec![seq] => Ok(()),
            Ok(stored) => {
                self.close_insert(tenant, query_id, stream, sender.id, sender.id, &stored, k, k).await?;
                Err(why)
            }
            Err(_) => Err(why),
        }
    }

    fn app_retention(&self) -> crate::store::Retention {
        self.retention.read().unwrap().unwrap_or_default()
    }

    async fn read_app_retention(&self) -> Result<crate::store::Retention, StoreError> {
        if let Some(retention) = *self.retention.read().unwrap() {
            return Ok(retention);
        }
        let ttls = Box::pin(self.table_ttls()).await?;
        let days = |s| ttls.get(&s).copied().unwrap_or_else(|| crate::store::Retention::default().days(s));
        let retention = crate::store::Retention { metrics_days: days(Stream::AppPoints), logs_days: days(Stream::AppLogs), spans_days: days(Stream::AppSpans) };
        Ok(*self.retention.write().unwrap().get_or_insert(retention))
    }

    async fn app_sources(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64) -> Result<Result<Vec<crate::store::SourceSeen>, String>, StoreError> {
        self.sources_read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let voids = self.voids(tenant).await?;
        let retention = self.read_app_retention().await?;
        let now = crate::otlp_http::now_ns();
        // Every source: by the sender's ID as well, so rows stored before the sender was part of the source are still told apart.
        let every = Pick { senders: Vec::new(), resources: vec![BTreeMap::new()] };
        let mut seen = Vec::new();
        for (stream, signal) in [(Stream::AppPoints, "metrics"), (Stream::AppLogs, "logs"), (Stream::AppSpans, "traces")] {
            let from = from_ns.max(retention.horizon_ns(stream, now));
            match self.rolled_sources(tenant, stream, signal, &every, from, to_ns, k, &voids, APP_ROWS_READ).await? {
                Ok(Some((sources, _))) => seen.extend(sources),
                Ok(None) => return Ok(Err(crate::app_logs::over_limit("(TOO_MANY_ROWS)").unwrap_or_default())),
                Err(why) => return Ok(Err(why)),
            }
        }
        Ok(Ok(crate::store::merge_sources(seen)))
    }

    async fn app_sources_for(&self, tenant: &str, q: &crate::store::SourcesRead) -> Result<Result<crate::store::SourcesFound, String>, StoreError> {
        self.sources_read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let voids = self.voids(tenant).await?;
        let retention = self.read_app_retention().await?;
        let now = crate::otlp_http::now_ns();
        let pick = Pick { senders: q.senders.clone(), resources: q.resources.clone() };
        let mut found = Vec::new();
        let mut examined = 0;
        if !q.senders.is_empty() || !q.resources.is_empty() {
            for (stream, signal) in [(Stream::AppPoints, "metrics"), (Stream::AppLogs, "logs"), (Stream::AppSpans, "traces")] {
                let from = q.from_ns.max(retention.horizon_ns(stream, now));
                // Each table spends what remains. No completed level is read a second time.
                let read = self.rolled_sources(tenant, stream, signal, &pick, from, q.to_ns, q.k, &voids, q.max_rows - examined);
                match Box::pin(read).await? {
                    Ok(Some((sources, _))) if sources.len() > q.max_sources => return Ok(Err(crate::store::too_many_sources(q.max_sources))),
                    Ok(Some((sources, rows))) => {
                        found.extend(sources);
                        examined += rows;
                    }
                    Ok(None) => return Ok(Err(crate::store::too_many_rows(q.max_rows))),
                    Err(why) => return Ok(Err(why)),
                }
            }
        }
        let sources = crate::store::merge_sources(found);
        if sources.len() > q.max_sources {
            return Ok(Err(crate::store::too_many_sources(q.max_sources)));
        }
        Ok(Ok(crate::store::SourcesFound { sources, examined_rows: examined }))
    }

    async fn app_label_values(&self, tenant: &str, q: &crate::store::LabelValuesRead) -> Result<Result<crate::store::LabelValues, String>, StoreError> {
        let void = self.not_void(tenant).await?;
        let from = q.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppPoints, crate::otlp_http::now_ns()));
        let mut params: Vec<(String, String)> = vec![("tenant".into(), tenant.to_string()), ("label".into(), q.label.clone())];
        let which = forms_sql(&q.names, &mut params);
        let scope = format!("tenant = {{tenant:String}}{void} AND k <= {} AND time_ns BETWEEN {from} AND {} AND {which}", q.k, q.to_ns);
        let sources = sources_in(&q.sources);
        if q.sources.as_ref().is_some_and(|s| !s.is_empty()) && q.to_ns.saturating_sub(from) >= crate::store_app::ROLLUPS[0].bucket_ns {
            // Only IDs visible in this window at K. Every selector of a selected ID must
            // agree on the sender, scope and label, including whether the label is absent.
            let r5 = crate::store_app::ROLLUP_5M_NS;
            let use_5m = self.has_points_5m.load(std::sync::atomic::Ordering::Relaxed)
                && self.void_table_clean(tenant, "app_points", &void).await
                && self.published(tenant).await.is_ok_and(|pub_k| q.k >= pub_k.saturating_sub(5_000));
            let live = if use_5m {
                let (from_b, to_b) = ((from / r5) * r5, (q.to_ns / r5) * r5);
                format!("SELECT DISTINCT stream_id FROM app_points_5m WHERE tenant = {{tenant:String}} AND bucket_ns BETWEEN {from_b} AND {to_b} AND {which}")
            } else {
                format!("SELECT stream_id FROM app_points WHERE {scope} GROUP BY stream_id")
            };
            let selectors = stream_selectors(&which);
            let label = "tuple(mapContains(labels, {label:String}), labels[{label:String}])";
            let proof = format!("SELECT min({label}).2 AS value, toUInt8(min({label}).1) AS present, toUInt8(min(1{sources}) AND min(producer)=max(producer) AND min({label})=max({label})) AS proved FROM ({selectors}) WHERE stream_id IN ({live}) GROUP BY stream_id HAVING max(1{sources}) LIMIT {} SETTINGS preferred_optimize_projection_name='stream_match', {}, max_result_bytes=16777216, result_overflow_mode='throw' FORMAT JSONEachRow", crate::store::MAX_STREAMS + 1, crate::app_logs::LIMITS);
            if let Ok(rows) = self.app_question(&proof, &params).await? && rows.lines().count() <= crate::store::MAX_STREAMS {
                #[derive(Deserialize)]
                struct Label { value: String, present: u8, proved: u8 }
                let mut counts = BTreeMap::new();
                let mut whole = true;
                for line in rows.lines() {
                    let label: Label = serde_json::from_str(line).map_err(|e| unavailable("reading a stream label", e))?;
                    if label.proved == 0 { whole = false; break }
                    if label.present != 0 { *counts.entry(label.value).or_insert(0) += 1; }
                }
                if whole {
                    let truncated = counts.len() > q.limit;
                    let values = counts.into_iter().take(q.limit).map(|(value, streams)| crate::store::LabelValue { value, streams }).collect();
                    return Ok(Ok(crate::store::LabelValues { values, truncated }));
                }
            }
        }
        let sql = format!("SELECT labels[{{label:String}}] AS value, uniqExact(producer, stream_id) AS streams FROM app_points WHERE {scope}{sources} AND mapContains(labels, {{label:String}}) GROUP BY value ORDER BY value LIMIT {} SETTINGS {} FORMAT JSONEachRow", q.limit + 1, crate::app_logs::LIMITS);
        let text = match self.app_question(&sql, &params).await? {
            Ok(text) => text,
            Err(why) => return Ok(Err(why)),
        };
        let mut values: Vec<crate::store::LabelValue> = text.lines().filter(|l| !l.is_empty()).map(serde_json::from_str).collect::<Result<_, _>>().map_err(|e| unavailable("reading label values", e))?;
        let truncated = values.len() > q.limit;
        values.truncate(q.limit);
        Ok(Ok(crate::store::LabelValues { values, truncated }))
    }

    async fn app_metric_names(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64, sources: Option<&[crate::store::SourceKey]>) -> Result<Result<Vec<crate::store::MetricName>, String>, StoreError> {
        let void = self.not_void(tenant).await?;
        let from = from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppPoints, crate::otlp_http::now_ns()));
        let sources = crate::store::sources_sql(sources);
        // `one_unit`: an alias named as the column would stand for the aggregate in `units`.
        let sql = format!("SELECT name, toString(any(kind)) AS kind, any(unit) AS one_unit, arraySort(groupUniqArray(unit)) AS units, arraySort(groupUniqArrayArray(mapKeys(labels))) AS label_keys, uniqExact(producer, stream_id) AS streams FROM app_points WHERE tenant = {{tenant:String}}{void} AND k <= {k} AND time_ns BETWEEN {from} AND {to_ns}{sources} GROUP BY name ORDER BY name LIMIT {} SETTINGS {} FORMAT JSONEachRow", crate::store::MAX_NAMES + 1, crate::app_logs::LIMITS);
        let text = match self.app_question(&sql, &[("tenant".into(), tenant.into())]).await? {
            Ok(text) => text,
            Err(why) => return Ok(Err(why)),
        };
        text.lines().filter(|l| !l.is_empty()).map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).map_err(|e| unavailable("reading metric names", e))?;
            Ok(crate::store::MetricName { name: v["name"].as_str().unwrap_or_default().into(), kind: v["kind"].as_str().unwrap_or_default().into(), unit: v["one_unit"].as_str().unwrap_or_default().into(), units: v["units"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(), label_keys: v["label_keys"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(), streams: v["streams"].as_u64().unwrap_or_default() })
        }).collect::<Result<Vec<_>, StoreError>>().map(Ok)
    }

    async fn read_points(&self, tenant: &str, q: &crate::store::PointsRead) -> Result<Result<Vec<crate::app_metrics::Stream>, String>, StoreError> {
        let from = q.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppPoints, crate::otlp_http::now_ns()));
        let void = self.not_void(tenant).await?;
        let mut params: Vec<(String, String)> = vec![("tenant".into(), tenant.to_string())];
        // Each form of the name, and the kind it must be under that form.
        let mut which = forms_sql(&q.names, &mut params);
        if let Some(p) = &q.name_pattern {
            params.push(("pattern".into(), format!("^(?:{p})$")));
            which = format!("({which} OR match(name, {{pattern:String}}))");
        }
        let sources = sources_in(&q.sources);
        let conditions = crate::app_query::sql_of("app_points", &q.wheres, &q.ors, true, &mut params);
        let base = format!("tenant = {{tenant:String}}{void} AND k <= {}", q.k);
        let scope = format!("{base} AND time_ns BETWEEN {from} AND {}", q.to_ns);
        let max_points = q.max_points.unwrap_or(crate::store::MAX_POINTS);
        let too_many = || format!("the question matches more than {} series: narrow it", crate::store::MAX_STREAMS);
        // The points of the streams that match, bare, and the streams' labels and resource from
        // their points of the window's last minutes, read at once: a point does not carry the
        // maps it shares with every other point of its stream, and the conditions, of labels, a
        // resource and names, are the same on every point of a stream, so the points they pick
        // are the streams' they pick. The name condition is on both, so ClickHouse reads by its
        // sorting key, which begins with the name; and the sources, since a stream's ID alone
        // does not tell two senders of one legacy source apart.
        let mut pick = format!("{sources}{conditions}");
        let mut senders = None;
        if !pick.is_empty() && q.to_ns.saturating_sub(from) >= crate::store_app::ROLLUPS[0].bucket_ns
            && let Some((ids, proven)) = self.matching_ids(&which, &pick, &params).await?
        {
            pick = ids;
            senders = Some(proven);
        }
        let (recent, bare) = tokio::join!(
            self.streams_meta(&base, &which, &pick, (to_recent(from, q.to_ns), q.to_ns), Some(crate::store::MAX_STREAMS + 1), &params),
            async {
                if let Some(step_ns) = q.step_ns.filter(|&s| s >= 60_000_000_000) {
                    self.bare_points_stepped(tenant, from, q.to_ns, q.k, &void, &scope, &which, &pick, senders.as_ref(), step_ns, q.skip_buckets, &params).await
                } else {
                    self.bare_points(&scope, &which, &pick, senders.as_ref(), max_points, q.byte_limit(), q.skip_buckets, &params).await
                }
            }
        );
        let mut streams = match recent? {
            Ok(streams) if streams.len() > crate::store::MAX_STREAMS => return Ok(Err(too_many())),
            Ok(streams) => streams,
            Err(refused) => return Ok(Err(refused)),
        };
        let mut cores = match bare? {
            Ok(cores) => cores,
            // Too many points, or too many series, as the streams that match say.
            Err(refused) if refused == crate::store::too_many_points(max_points) => {
                let ids = match self.app_question(&format!("SELECT DISTINCT producer, stream_id FROM app_points WHERE {scope} AND {which}{sources}{conditions} LIMIT {} SETTINGS {} FORMAT TSV", crate::store::MAX_STREAMS + 1, crate::app_logs::LIMITS), &params).await? {
                    Ok(text) => text,
                    Err(why) => return Ok(Err(why)),
                };
                return Ok(Err(if ids.lines().filter(|l| !l.is_empty()).count() > crate::store::MAX_STREAMS { too_many() } else { refused }));
            }
            Err(refused) => return Ok(Err(refused)),
        };
        let mut ids = BTreeSet::new();
        let mut previous = None;
        for stream in cores.iter().map(|(_, c)| c.stream) {
            if previous != Some(stream) {
                previous = Some(stream);
                ids.insert(stream);
                if ids.len() > crate::store::MAX_STREAMS {
                    return Ok(Err(too_many()));
                }
            }
        }
        // What the window's last minutes did not hold, from the whole window.
        let missing: Vec<String> = ids.iter().filter(|id| !streams.contains_key(id)).map(|(sender, id)| format!("('{sender}',{id})")).collect();
        if !missing.is_empty() {
            match self.streams_meta(&base, &which, &format!(" AND (producer, stream_id) IN ({}){sources}", missing.join(",")), (from, q.to_ns), None, &params).await? {
                Ok(more) => streams.extend(more),
                Err(refused) => return Ok(Err(refused)),
            }
        }
        // In the order the engine reads them: by stream and time, and of two points of one stream
        // at one nanosecond, the first stored first, as it keeps the first.
        if senders.is_some() {
            cores.sort_unstable_by_key(|(position, c)| (c.stream.1, c.time_ns, *position));
        } else {
            cores.sort_unstable_by_key(|(position, c)| (c.stream.1, c.stream.0, c.time_ns, *position));
        }
        cores.dedup_by_key(|(_, c)| (c.stream, c.time_ns));
        if cores.len() > max_points {
            return Ok(Err(crate::store::too_many_points(max_points)));
        }
        Ok(crate::store::read_streams(cores.into_iter().map(|(_, c)| c), &streams, q.byte_limit()))
    }

    async fn read_logs(&self, tenant: &str, q: &crate::app_logs::LogsRead) -> Result<Result<Vec<crate::app_logs::LogLine>, String>, StoreError> {
        let from = q.filter.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppLogs, crate::otlp_http::now_ns()));
        let void = match self.log_visibility(tenant, q.filter.k).await? {
            Ok(sql) => sql,
            Err(why) => return Ok(Err(why)),
        };
        let mut params = vec![("tenant".to_string(), tenant.to_string())];
        let scope = crate::app_logs::logs_where(&q.filter, &void, from, &mut params);
        let sql = crate::app_logs::logs_sql(q, &scope, &mut params);
        let text = match self.app_question(&sql, &params).await? {
            Ok(text) => text,
            Err(why) => return Ok(Err(why)),
        };
        let lines = text.lines().filter(|l| !l.is_empty()).map(serde_json::from_str).collect::<Result<Vec<_>, _>>().map_err(|e| unavailable("reading app logs", e))?;
        Ok(Ok(lines))
    }

    async fn log_stats(&self, tenant: &str, q: &crate::app_logs::StatsRead) -> Result<Result<crate::app_logs::Stats, String>, StoreError> {
        let from = q.filter.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppLogs, crate::otlp_http::now_ns()));
        let void = match self.log_visibility(tenant, q.filter.k).await? {
            Ok(sql) => sql,
            Err(why) => return Ok(Err(why)),
        };
        let mut params = vec![("tenant".to_string(), tenant.to_string())];
        let scope = match self.log_stats_scope(&q.filter, &void, from, &mut params).await? {
            Ok(scope) => scope,
            Err(why) => return Ok(Err(why)),
        };
        let (groups_sql, buckets_pair) = crate::app_logs::stats_sql_pair(q, &scope, &mut params);
        let rows = |text: &str| text.lines().filter(|l| !l.is_empty()).map(serde_json::from_str::<serde_json::Value>).collect::<Result<Vec<_>, _>>().map_err(|e| unavailable("reading app log stats", e));
        let groups = match self.app_question(&groups_sql, &params).await? {
            Ok(text) => rows(&text)?,
            Err(why) => return Ok(Err(why)),
        };
        // The answer's size is known from its groups, before any bucket is read.
        if let Err(why) = q.check_cells(groups.len().min(q.limit)) {
            return Ok(Err(why));
        }
        let buckets = match buckets_pair {
            Some((filtered, unfiltered)) if !groups.is_empty() => {
                // When all groups fit within `q.limit`, skip the redundant `WHERE (...) IN (SELECT ...)` double scan.
                let sql = if groups.len() <= q.limit { unfiltered } else { filtered };
                match self.app_question(&sql, &params).await? {
                    Ok(text) => rows(&text)?,
                    Err(why) => return Ok(Err(why)),
                }
            }
            _ => Vec::new(),
        };
        Ok(Ok(crate::app_logs::stats_of(q, &groups, &buckets)))
    }

    async fn log_values(&self, tenant: &str, q: &crate::app_logs::ValuesRead) -> Result<Result<crate::app_logs::Values, String>, StoreError> {
        let from = q.filter.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppLogs, crate::otlp_http::now_ns()));
        let void = match self.log_visibility(tenant, q.filter.k).await? {
            Ok(sql) => sql,
            Err(why) => return Ok(Err(why)),
        };
        let mut params = vec![("tenant".to_string(), tenant.to_string())];
        let scope = crate::app_logs::logs_where(&q.filter, &void, from, &mut params);
        let sql = crate::app_logs::values_sql(q, &scope, &mut params);
        let text = match self.app_question(&sql, &params).await? {
            Ok(text) => text,
            Err(why) => return Ok(Err(why)),
        };
        let mut values: Vec<crate::app_logs::Counted> = text.lines().filter(|l| !l.is_empty()).map(serde_json::from_str).collect::<Result<_, _>>().map_err(|e| unavailable("reading app log values", e))?;
        let truncated = values.len() > q.limit;
        values.truncate(q.limit);
        Ok(Ok(crate::app_logs::Values { values, truncated }))
    }

    async fn read_traces(&self, tenant: &str, q: &crate::app_logs::TracesRead) -> Result<Result<crate::app_logs::Traces, String>, StoreError> {
        let horizon = self.read_app_retention().await?.horizon_ns(Stream::AppSpans, crate::otlp_http::now_ns());
        let from = q.filter.from_ns.max(horizon);
        let wide = (q.filter.from_ns.saturating_sub(crate::app_logs::TRACE_MARGIN_NS).max(horizon), q.filter.to_ns.saturating_add(crate::app_logs::TRACE_MARGIN_NS));
        let void = self.not_void(tenant).await?;
        let mut params = vec![("tenant".to_string(), tenant.to_string())];
        let sql = crate::app_logs::traces_sql(q, &void, from, wide, &mut params);
        match self.app_question(&sql, &params).await? {
            Ok(text) => crate::app_logs::traces_parse(q, &text).map(Ok).map_err(|e| unavailable("reading app traces", e)),
            Err(why) => Ok(Err(why)),
        }
    }

    async fn read_trace(&self, tenant: &str, q: &crate::app_logs::TraceRead) -> Result<Result<Vec<crate::app_logs::SpanLine>, String>, StoreError> {
        let from = q.filter.from_ns.max(self.read_app_retention().await?.horizon_ns(Stream::AppSpans, crate::otlp_http::now_ns()));
        let void = self.not_void(tenant).await?;
        let mut params = vec![("tenant".to_string(), tenant.to_string())];
        let sql = crate::app_logs::trace_sql(q, &void, from, &mut params);
        match self.app_question(&sql, &params).await? {
            Ok(text) => crate::app_logs::spans_parse(&text).map(Ok).map_err(|e| unavailable("reading a trace", e)),
            Err(why) => Ok(Err(why)),
        }
    }

    async fn read_app(&self, tenant: &str, stream: Stream, k: u64, from_ns: u64, to_ns: u64) -> Result<crate::otlp::AppRows, StoreError> {
        // Past retention is gone to every question, whether or not a merge has removed it yet.
        let from_ns = from_ns.max(self.read_app_retention().await?.horizon_ns(stream, crate::otlp_http::now_ns()));
        let void = if stream == Stream::AppLogs {
            self.log_visibility(tenant, k).await?.map_err(StoreError::Unavailable)?
        } else { self.not_void(tenant).await? };
        let time = crate::store_app::time_column(stream);
        // Each request's rows once, at the first position they were stored at.
        let text = self
            .clickhouse_with(
                &format!("SELECT {} FROM {} WHERE tenant = {{tenant:String}}{void} AND k <= {k} AND {time} BETWEEN {from_ns} AND {to_ns} ORDER BY k, ordinal LIMIT 1 BY producer, epoch, seq, ordinal FORMAT JSONEachRow", crate::store_app::columns(stream), stream.table()),
                None,
                &[("tenant", tenant)],
            )
            .await?;
        crate::store_app::parse(stream, &text).map_err(|e| unavailable("reading an app row", e))
    }

    async fn read_samples(&self, tenant: &str, q: &SampleQuery) -> Result<Vec<SampleRow>, StoreError> {
        let void = self.not_void(tenant).await?;
        let mut params: Vec<(String, String)> = vec![("tenant".into(), tenant.into())];
        let mut which: Vec<String> = Vec::new();
        if let Some(list) = &q.subjects {
            // One bound string even for a long list. ClickHouse folds the JSON into a constant set.
            params.push(("subjects".into(), serde_json::to_string(list).map_err(|e| unavailable("encoding sample subjects", e))?));
            which.push("subject IN JSONExtract({subjects:String}, 'Array(String)')".into());
        }
        if let Some(list) = &q.subject_prefixes {
            // A condition of its own for each prefix: the table's order finds where each begins.
            // A lambda over all of them would copy every row's subject once for each prefix.
            let each: Vec<String> = list
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    params.push((format!("p{i}"), p.clone()));
                    format!("startsWith(subject, {{p{i}:String}})")
                })
                .collect();
            which.push(if each.is_empty() { "0".into() } else { each.join(" OR ") });
        }
        let subjects = if which.is_empty() { String::new() } else { format!(" AND ({})", which.join(" OR ")) };
        // One producer's rows are in the table's order, (tenant, producer, subject, metric,
        // wall_ns): read in that order they are never sorted whole, and the producer is not read back.
        let (producer, column) = match q.producer {
            Some(p) => (format!(" AND producer = '{p}'"), ""),
            None => (String::new(), "producer, "),
        };
        let scope = format!("tenant = {{tenant:String}}{producer}{subjects}{void} AND k <= {} AND wall_ns BETWEEN {} AND {}", q.k, q.from_wall_ns, q.to_wall_ns);
        // Each line's value once, at the first position it was stored at. A line stored twice is
        // one line, of one subject at one time: in this order its copies come together, the
        // first stored first, and the first is kept as they come. Nothing is held to find them.
        // Where copies left a limit's rows short, the rows after the last one read are read too.
        let mut out: Vec<SampleRow> = Vec::new();
        let mut together: Vec<(Id128, Id128, u64)> = Vec::new();
        let mut after: Option<(String, String, u64, u64)> = None;
        loop {
            let wanted = q.limit.map(|n| n.saturating_sub(out.len()));
            let mut asked = params.clone();
            let past = match &after {
                Some((subject, metric, wall_ns, k)) => {
                    asked.push(("after_subject".into(), subject.clone()));
                    asked.push(("after_metric".into(), metric.clone()));
                    format!(" AND (subject, metric, wall_ns, k) > ({{after_subject:String}}, {{after_metric:String}}, {wall_ns}, {k})")
                }
                None => String::new(),
            };
            let limit = wanted.map(|n| format!(" LIMIT {n}")).unwrap_or_default();
            let sql = format!("SELECT {column}epoch, seq, k, boot_id, boot_ns, wall_ns, subject, metric, value, note FROM metric_samples WHERE {scope}{past} ORDER BY subject, metric, wall_ns, k{limit} SETTINGS {SAMPLES_READ}, {SAMPLES_LIMITS} FORMAT RowBinary");
            let refs: Vec<(&str, &str)> = asked.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let bytes = self.clickhouse_binary(&sql, &refs).await?;
            let mut bin = Bin { bytes: &bytes, at: 0 };
            let mut read = 0usize;
            let mut last_seen: Option<(String, String, u64, u64)> = None;
            while bin.at < bytes.len() {
                let Some((prod_s, epoch_s, seq, k, boot_id_s, boot_ns, wall_ns, subject_s, metric_s, value, note_s)) = (|| {
                    let p = if q.producer.is_none() { Some(bin.str()?) } else { None };
                    Some((p, bin.str()?, bin.u64()?, bin.u64()?, bin.str()?, bin.u64()?, bin.u64()?, bin.str()?, bin.str()?, bin.f64()?, bin.str()?))
                })() else {
                    return Err(unavailable("reading a sample", "RowBinary truncated"));
                };
                read += 1;
                last_seen = Some((subject_s.to_string(), metric_s.to_string(), wall_ns, k));
                let producer = match (q.producer, prod_s.map(|p| u128::from_str_radix(p, 16))) {
                    (Some(p), _) => p,
                    (None, Some(Ok(p))) => Id128(p),
                    _ => continue,
                };
                let Ok(epoch) = u128::from_str_radix(epoch_s, 16) else { continue };
                let row = SampleRow { k, producer, epoch: Id128(epoch), seq, boot_id: boot_id_s.to_string(), boot_ns, wall_ns, subject: subject_s.to_string(), metric: metric_s.to_string(), value, note: note_s.to_string() };
                if out.last().is_none_or(|l| (l.wall_ns, &l.metric, &l.subject) != (row.wall_ns, &row.metric, &row.subject)) {
                    together.clear();
                }
                let line = (row.producer, row.epoch, row.seq);
                if !together.contains(&line) {
                    together.push(line);
                    out.push(row);
                }
            }
            // All that was asked came, and copies among it left the limit short.
            let short = wanted.is_some_and(|n| n > 0 && read == n) && q.limit.is_some_and(|n| out.len() < n);
            if !short {
                break;
            }
            if let Some(last) = last_seen {
                after = Some(last);
            } else {
                break;
            }
        }
        Ok(out)
    }

    async fn read_samples_stepped(&self, tenant: &str, q: &SampleQuery, step_ns: Option<u64>, metrics: Option<&[&str]>) -> Result<Vec<SampleRow>, StoreError> {
        let Some(step_ns) = step_ns.filter(|&s| s >= 60_000_000_000) else {
            return self.read_samples(tenant, q).await;
        };
        let void = self.not_void(tenant).await?;
        let mut params: Vec<(String, String)> = vec![("tenant".into(), tenant.into())];
        let mut which: Vec<String> = Vec::new();
        if let Some(list) = &q.subjects {
            params.push(("subjects".into(), serde_json::to_string(list).map_err(|e| unavailable("encoding sample subjects", e))?));
            which.push("subject IN JSONExtract({subjects:String}, 'Array(String)')".into());
        }
        if let Some(list) = &q.subject_prefixes {
            let each: Vec<String> = list
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    params.push((format!("p{i}"), p.clone()));
                    format!("startsWith(subject, {{p{i}:String}})")
                })
                .collect();
            which.push(if each.is_empty() { "0".into() } else { each.join(" OR ") });
        }
        let subjects = if which.is_empty() { String::new() } else { format!(" AND ({})", which.join(" OR ")) };
        let metric_cond = match metrics {
            Some(list) if !list.is_empty() => {
                let quoted = list.iter().map(|m| format!("'{}'", m.replace('\'', "''"))).collect::<Vec<_>>().join(",");
                format!(" AND metric IN ({quoted})")
            }
            _ => String::new(),
        };
        let (producer_cond, prod_col, prod_group) = match q.producer {
            Some(p) => (format!(" AND producer = '{p}'"), "", ""),
            None => (String::new(), "producer, ", "producer, "),
        };
        let r5 = crate::store_app::ROLLUP_5M_NS;
        let use_5m = step_ns >= 120_000_000_000
            && self.has_samples_5m.load(std::sync::atomic::Ordering::Relaxed)
            && self.void_table_clean(tenant, "metric_samples", &void).await
            && self.published(tenant).await.is_ok_and(|pub_k| q.k >= pub_k.saturating_sub(5_000));
        let refs: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let raw_sql = || {
            format!(
                "SELECT {prod_col}subject, metric, any(epoch), any(boot_id), max(k), \
                 min(wall_ns), max(wall_ns), argMin(boot_ns, wall_ns), argMax(boot_ns, wall_ns), argMin(value, wall_ns), argMax(value, wall_ns) \
                 FROM metric_samples WHERE tenant = {{tenant:String}}{producer_cond}{subjects}{metric_cond}{void} AND k <= {} AND wall_ns BETWEEN {} AND {} AND note = '' \
                 GROUP BY {prod_group}subject, metric, intDiv(wall_ns, {step_ns}) \
                 ORDER BY subject, metric, min(wall_ns) SETTINGS {SAMPLES_LIMITS} FORMAT RowBinary",
                q.k, q.from_wall_ns, q.to_wall_ns
            )
        };
        let bytes = if use_5m {
            let from_b = (q.from_wall_ns / r5) * r5;
            let to_b = (q.to_wall_ns / r5) * r5;
            let bucket_step = step_ns.max(r5);
            let sql = format!(
                "SELECT {prod_col}subject, metric, anyMerge(epoch), anyMerge(boot_id), maxMerge(max_k), \
                 minMerge(first_wall), maxMerge(last_wall), argMinMerge(first_boot), argMaxMerge(last_boot), argMinMerge(first_val), argMaxMerge(last_val) \
                 FROM metric_samples_5m WHERE tenant = {{tenant:String}}{producer_cond}{subjects}{metric_cond} AND bucket_ns BETWEEN {from_b} AND {to_b} \
                 GROUP BY {prod_group}subject, metric, intDiv(bucket_ns, {bucket_step}) \
                 ORDER BY subject, metric, minMerge(first_wall) SETTINGS {SAMPLES_LIMITS} FORMAT RowBinary"
            );
            let b = self.clickhouse_binary(&sql, &refs).await?;
            if b.is_empty() { self.clickhouse_binary(&raw_sql(), &refs).await? } else { b }
        } else {
            self.clickhouse_binary(&raw_sql(), &refs).await?
        };
        let mut bin = Bin { bytes: &bytes, at: 0 };
        let mut out = Vec::new();
        while bin.at < bytes.len() {
            let Some((prod_s, subject_s, metric_s, epoch_s, boot_id_s, k, w0, w1, b0, b1, v0, v1)) = (|| {
                let p = if q.producer.is_none() { Some(bin.str()?) } else { None };
                Some((p, bin.str()?, bin.str()?, bin.str()?, bin.str()?, bin.u64()?, bin.u64()?, bin.u64()?, bin.u64()?, bin.u64()?, bin.f64()?, bin.f64()?))
            })() else {
                return Err(unavailable("reading stepped samples", "RowBinary truncated"));
            };
            let producer = match (q.producer, prod_s.map(|p| u128::from_str_radix(p, 16))) {
                (Some(p), _) => p,
                (None, Some(Ok(p))) => Id128(p),
                _ => continue,
            };
            let epoch = u128::from_str_radix(epoch_s, 16).map(Id128).unwrap_or(Id128(0));
            out.push(SampleRow { k, producer, epoch, seq: w0, boot_id: boot_id_s.to_string(), boot_ns: b0, wall_ns: w0, subject: subject_s.to_string(), metric: metric_s.to_string(), value: v0, note: String::new() });
            if w1 > w0 {
                // When a 5m rollup bucket is wider than `step_ns` (e.g. 6h@120s or 24h@240s), emit
                // evenly spaced interior samples so every chart bucket has a sample and counter
                // rates remain exact without false gaps.
                if use_5m && w1 - w0 > step_ns && b1 > b0 {
                    let segs = ((w1 - w0) / step_ns) + 1;
                    let is_limit = crate::rates::kind(metric_s) == crate::rates::Kind::Limit;
                    for i in 1..segs {
                        let wi = w0 + ((w1 - w0) as u128 * i as u128 / segs as u128) as u64;
                        let bi = b0 + ((b1 - b0) as u128 * i as u128 / segs as u128) as u64;
                        let vi = if is_limit { v0 } else { v0 + (v1 - v0) * (i as f64 / segs as f64) };
                        out.push(SampleRow { k, producer, epoch, seq: wi, boot_id: boot_id_s.to_string(), boot_ns: bi, wall_ns: wi, subject: subject_s.to_string(), metric: metric_s.to_string(), value: vi, note: String::new() });
                    }
                }
                out.push(SampleRow { k, producer, epoch, seq: w1, boot_id: boot_id_s.to_string(), boot_ns: b1, wall_ns: w1, subject: subject_s.to_string(), metric: metric_s.to_string(), value: v1, note: String::new() });
            }
        }
        Ok(out)
    }

    async fn present(&self, tenant: &str, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<BTreeMap<u64, u64>, StoreError> {
        let void = self.not_void(tenant).await?;
        let text = self.clickhouse_with(&format!("SELECT seq, min(k) AS first_k FROM infrensic_records WHERE tenant = {{tenant:String}} AND producer = '{producer}' AND epoch = '{epoch}' AND seq BETWEEN {first} AND {last}{void} GROUP BY seq FORMAT JSONEachRow"), None, &[("tenant", tenant)]).await?;
        let mut out = BTreeMap::new();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let row: SeqK = serde_json::from_str(line).map_err(|e| unavailable("reading a stored row", e))?;
            out.insert(row.seq, row.first_k);
        }
        Ok(out)
    }

    async fn enlist(&self, tenant: &str, producer: Id128, epoch: Id128, first_k: u64) -> Result<(), StoreError> {
        let (producer, epoch, first_k) = (producer.to_string(), epoch.to_string(), first_k as i64);
        self.with_postgres(async |pg| {
            pg.execute("INSERT INTO run_roster (tenant, producer, epoch, first_k) VALUES ($1, $2, $3, $4::bigint) ON CONFLICT (tenant, producer, epoch) DO UPDATE SET first_k = LEAST(run_roster.first_k, EXCLUDED.first_k)", &[&tenant, &producer, &epoch, &first_k]).await
        })
        .await
        .map(|_| ())
    }

    async fn acknowledge(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, runs: &[(u64, u64)], through_k: u64, query_id: Option<&str>) -> Result<(), StoreError> {
        let app = stream.is_app();
        let (producer, epoch, through, stream) = (producer.to_string(), epoch.to_string(), through_k as i64, stream.name());
        let firsts: Vec<i64> = runs.iter().map(|r| r.0 as i64).collect();
        let lasts: Vec<i64> = runs.iter().map(|r| r.1 as i64).collect();
        let query_id = query_id.unwrap_or("");
        // The runs, the journal and the end of the published log together: a reader never sees one without the others.
        self.in_transaction(async |pg| {
            pg.query("SELECT infr_note_range($1,$2,$3,$6,f,l) FROM unnest($4::bigint[],$5::bigint[]) AS runs(f,l)",
                &[&tenant, &producer, &epoch, &firsts, &lasts, &stream]).await?;
            pg.execute("DELETE FROM insert_journal WHERE query_id = $1", &[&query_id]).await?;
            self.held_acknowledging().await;
            // Final as stored: what its enrichers came to is counted, once.
            if app && !query_id.is_empty() {
                pg.execute(ENRICH_COUNTED, &[&query_id]).await?;
            }
            // Never past an insert that may still store something.
            pg.execute(REPUBLISH, &[&tenant, &through]).await.map(|_| ())
        })
        .await
    }

    async fn settle(&self, tenant: &str) -> Result<(), StoreError> {
        let open = self.with_postgres(async |pg| pg.query("SELECT query_id, stream, producer, epoch, first_k, last_k FROM insert_journal WHERE tenant = $1 ORDER BY first_k", &[&tenant]).await).await?;
        for row in open {
            let (query_id, stream, producer, epoch, first, last): (String, String, String, String, i64, i64) = (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4), row.get(5));
            let (Some(stream), Ok(p), Ok(e)) = (Stream::parse(&stream), u128::from_str_radix(&producer, 16), u128::from_str_radix(&epoch, 16)) else { continue };
            let stored = self.finish_insert(tenant, &query_id, stream, Id128(p), Id128(e), first as u64, last as u64).await?;
            self.close_insert(tenant, &query_id, stream, Id128(p), Id128(e), &stored, first as u64, last as u64).await?;
        }
        Ok(())
    }

    async fn published(&self, tenant: &str) -> Result<u64, StoreError> {
        let row = self.with_postgres(async |pg| pg.query_opt("SELECT published_k FROM log_position WHERE tenant = $1", &[&tenant]).await).await?;
        Ok(row.map_or(0, |r| r.get::<_, i64>(0) as u64))
    }

    async fn marks(&self, tenant: &str, k: u64, v: u64, rules: &Rules) -> Result<Marks, StoreError> {
        let void = self.not_void(tenant).await?;
        let k_sql = k.min(i64::MAX as u64) as i64;
        let roster = self.with_postgres(async |pg| pg.query("SELECT producer, epoch FROM run_roster WHERE tenant = $1 AND first_k <= $2::bigint ORDER BY producer, epoch", &[&tenant, &k_sql]).await).await?;
        let start = v.saturating_sub(rules.lookback_ns).saturating_sub(rules.pair_skew_ns).saturating_sub(rules.reach_ns);
        let end = v.saturating_add(rules.reach_ns);
        // Each run's marks at once: each is its own reads, and a map waits for the last. They are
        // kept in the roster's order, and the first run's failure in it is the one said.
        let void = &void;
        let records_clean = self.void_table_clean(tenant, "infrensic_records", void).await;
        let marked = futures_util::future::join_all(roster.iter().map(|row| async move {
            let (producer, epoch): (String, String) = (row.get(0), row.get(1));
            let (Ok(p), Ok(e)) = (u128::from_str_radix(&producer, 16), u128::from_str_radix(&epoch, 16)) else { return Ok(None) };
            let run = format!("{ROSTER_RUN} AND k <= {k}{void}");
            let params = [("tenant", tenant), ("producer", &producer), ("epoch", &epoch)];
            if records_clean {
                self.sync_scan_index(tenant, &producer, &epoch, k).await?;
                let key = (tenant.to_string(), producer.clone(), epoch.clone());
                let cached = {
                    let map = self.scan_index.lock().unwrap();
                    map.get(&key).and_then(|idx| {
                        let (first, first_k) = idx.first.as_ref()?;
                        if *first_k > k {
                            return None;
                        }
                        let exact_last = (k >= idx.max_k).then_some(idx.last_boot_ns);
                        Some((first.clone(), exact_last))
                    })
                };
                let Some((first, exact_last)) = cached else { return Ok(None) };
                let last_boot_ns = match exact_last {
                    Some(b) => b,
                    None => match self.run_ends(tenant, &producer, &epoch, &run).await? {
                        Some((_, b)) => b,
                        None => return Ok(None),
                    },
                };
                let offset = i128::from(first.wall_ns) - i128::from(first.boot_ns);
                let (start_boot, end_boot) = (i128::from(start) - offset, i128::from(end) - offset);
                let covers = i128::from(first.boot_ns) <= end_boot && i128::from(last_boot_ns) >= start_boot;
                let mut marks = RunMarks { producer: Id128(p), epoch: Id128(e), first, scans: Vec::new(), coverage: Vec::new(), last_boot_ns };
                if covers {
                    let map = self.scan_index.lock().unwrap();
                    if let Some(idx) = map.get(&key) {
                        if start_boot >= 0 {
                            let sb = start_boot as u64;
                            if let Some((&seq, &(first_seq, started_boot_ns, _))) = idx.scans.iter().rev().find(|&(_, &(_, s, rk))| rk <= k && s <= sb) {
                                marks.scans.push(ScanMark { first_seq, seq, started_boot_ns });
                            }
                        }
                        let from = marks.scans.first().map_or(0, |s| s.first_seq);
                        let eb = end_boot.max(0) as u64;
                        if let Some((&seq, &(first_seq, started_boot_ns, _))) = idx.scans.range(from..).find(|&(_, &(_, s, rk))| rk <= k && s >= eb) {
                            marks.scans.push(ScanMark { first_seq, seq, started_boot_ns });
                        }
                        if from > 0 {
                            if let Some((&seq, _)) = idx.coverages.range(..from).rev().find(|&(_, &rk)| rk <= k) {
                                marks.coverage.push(seq);
                            }
                        }
                    }
                }
                return Ok::<_, StoreError>(Some(marks));
            }
            // Fallback with voids: exact SQL lookup.
            let Some((first, last_boot_ns)) = self.run_ends(tenant, &producer, &epoch, &run).await? else { return Ok(None) };
            // On this run's boot clock, as the resolver maps it.
            let offset = i128::from(first.wall_ns) - i128::from(first.boot_ns);
            let (start_boot, end_boot) = (i128::from(start) - offset, i128::from(end) - offset);
            let covers = i128::from(first.boot_ns) <= end_boot && i128::from(last_boot_ns) >= start_boot;
            let mut marks = RunMarks { producer: Id128(p), epoch: Id128(e), first, scans: Vec::new(), coverage: Vec::new(), last_boot_ns };
            if covers {
                // The scan before the range and the scan after it: all that places its ends.
                if start_boot >= 0 {
                    let before = self.clickhouse_with(&format!("SELECT seq, scan_first_seq, scan_started_boot_ns FROM infrensic_records WHERE {run} AND kind = 'scan' AND scan_started_boot_ns <= {start_boot} ORDER BY seq DESC LIMIT 1 FORMAT JSONEachRow"), None, &params).await?;
                    marks.scans.extend(scan_marks(&before)?);
                }
                let from = marks.scans.first().map_or(0, |s| s.first_seq);
                // From the range's start on, not from the run's: what comes before cannot be after the range.
                let after = self.clickhouse_with(&format!("SELECT seq, scan_first_seq, scan_started_boot_ns FROM infrensic_records WHERE {run} AND seq >= {from} AND kind = 'scan' AND scan_started_boot_ns >= {} ORDER BY seq LIMIT 1 FORMAT JSONEachRow", end_boot.max(0)), None, &params).await?;
                marks.scans.extend(scan_marks(&after)?);
                if from > 0 {
                    let coverage = self.clickhouse_with(&format!("SELECT seq FROM infrensic_records WHERE {run} AND kind = 'coverage' AND seq < {from} ORDER BY seq DESC LIMIT 1"), None, &params).await?;
                    marks.coverage.extend(coverage.trim().parse::<u64>().ok());
                }
            }
            Ok::<_, StoreError>(Some(marks))
        }))
        .await;
        let mut runs = Vec::new();
        for marks in marked {
            runs.extend(marks?);
        }
        Ok(Marks { runs })
    }

    async fn ready_marks(&self, tenant: &str, k: u64) {
        let Ok(void) = self.not_void(tenant).await else { return };
        let k_sql = k.min(i64::MAX as u64) as i64;
        let Ok(roster) = self.with_postgres(async |pg| pg.query("SELECT producer, epoch FROM run_roster WHERE tenant = $1 AND first_k <= $2::bigint ORDER BY producer, epoch", &[&tenant, &k_sql]).await).await else { return };
        let void = &void;
        futures_util::future::join_all(roster.iter().map(|row| async move {
            let (producer, epoch): (String, String) = (row.get(0), row.get(1));
            let _ = self.run_ends(tenant, &producer, &epoch, &format!("{ROSTER_RUN} AND k <= {k}{void}")).await;
        }))
        .await;
    }

    async fn latest_scans(&self, tenant: &str, k: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
        let void = self.not_void(tenant).await?;
        let k_sql = k.min(i64::MAX as u64) as i64;
        let roster = self.with_postgres(async |pg| pg.query("SELECT producer, epoch FROM run_roster WHERE tenant = $1 AND first_k <= $2::bigint", &[&tenant, &k_sql]).await).await?;
        // Each run's at once, in the roster's order, its first failure the one said.
        let void = &void;
        let records_clean = self.void_table_clean(tenant, "infrensic_records", void).await;
        let scanned = futures_util::future::join_all(roster.iter().map(|row| async move {
            let (producer, epoch): (String, String) = (row.get(0), row.get(1));
            if records_clean {
                self.sync_scan_index(tenant, &producer, &epoch, k).await?;
                let key = (tenant.to_string(), producer.clone(), epoch.clone());
                let map = self.scan_index.lock().unwrap();
                let Some(idx) = map.get(&key) else { return Ok(None) };
                let Some((first, first_k)) = idx.first.as_ref() else { return Ok(None) };
                if *first_k > k {
                    return Ok(None);
                }
                let Some((_, &(_, started, _))) = idx.scans.iter().rev().find(|&(_, &(_, _, rk))| rk <= k) else {
                    return Ok(None);
                };
                let at = (i128::from(started) + i128::from(first.wall_ns) - i128::from(first.boot_ns)).max(0) as u64;
                let Ok(id) = u128::from_str_radix(&producer, 16) else { return Ok(None) };
                return Ok::<_, StoreError>(Some((Id128(id), at)));
            }
            let run = format!("{ROSTER_RUN} AND k <= {k}{void}");
            let (first, scan) = (format!("SELECT wall_ns, boot_ns FROM infrensic_records WHERE {run} ORDER BY seq LIMIT 1 FORMAT JSONEachRow"), format!("SELECT scan_started_boot_ns FROM infrensic_records WHERE {run} AND kind = 'scan' ORDER BY seq DESC LIMIT 1"));
            let params = [("tenant", tenant), ("producer", &producer), ("epoch", &epoch)];
            let (first, scan) = tokio::join!(self.clickhouse_with(&first, None, &params), self.clickhouse_with(&scan, None, &params));
            let first = first?;
            let Some(first) = first.lines().next().filter(|l| !l.is_empty()) else { return Ok(None) };
            let clocks: Clocks = serde_json::from_str(first).map_err(|e| unavailable("reading a stored row", e))?;
            let Ok(started) = scan?.trim().parse::<u64>() else { return Ok(None) };
            // On the wall clock as the run's first record maps it, as the resolver does.
            let at = (i128::from(started) + i128::from(clocks.wall_ns) - i128::from(clocks.boot_ns)).max(0) as u64;
            let Ok(id) = u128::from_str_radix(&producer, 16) else { return Ok(None) };
            Ok::<_, StoreError>(Some((Id128(id), at)))
        }))
        .await;
        let mut latest: BTreeMap<Id128, u64> = BTreeMap::new();
        for scanned in scanned {
            if let Some((id, at)) = scanned? {
                let slot = latest.entry(id).or_default();
                *slot = (*slot).max(at);
            }
        }
        Ok(latest)
    }

    async fn latest_host_samples(&self, tenant: &str, k: u64, from_ns: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
        let void = self.not_void(tenant).await?;
        let host = serde_json::to_string(&infr_model::v2::Subject::Host).unwrap_or_default();
        // By the table's order, (tenant, producer, subject, metric, wall_ns): each producer's host
        // samples alone are read, and of each metric only the granules since `from_ns`.
        let text = self.clickhouse_with(&format!("SELECT producer, max(wall_ns) FROM metric_samples WHERE tenant = {{tenant:String}} AND subject = {{host:String}} AND wall_ns >= {from_ns}{void} AND k <= {k} GROUP BY producer SETTINGS {SAMPLES_LIMITS} FORMAT TSV"), None, &[("tenant", tenant), ("host", &host)]).await?;
        let mut latest = BTreeMap::new();
        for line in text.lines() {
            let Some((producer, at)) = line.split_once('\t') else { continue };
            if let (Ok(id), Ok(at)) = (u128::from_str_radix(producer, 16), at.parse::<u64>()) {
                latest.insert(Id128(id), at);
            }
        }
        Ok(latest)
    }

    async fn read_ranges(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> Result<Vec<Stored>, StoreError> {
        self.read_ranges_inner(tenant, ranges, k, false).await
    }

    async fn read_ranges_topology(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> Result<Vec<Stored>, StoreError> {
        self.read_ranges_inner(tenant, ranges, k, true).await
    }

    async fn read(&self, tenant: &str, up_to_k: Option<u64>) -> Result<Vec<Stored>, StoreError> {
        let void = self.not_void(tenant).await?;
        // The same as the lines, without keeping each line beside its record: a graph needs only the records.
        let bound = up_to_k.map_or(String::new(), |k| format!(" AND k <= {k}"));
        let text = self.clickhouse_with(&format!("SELECT k, line FROM infrensic_records WHERE tenant = {{tenant:String}}{bound}{void} ORDER BY k FORMAT JSONEachRow"), None, &[("tenant", tenant)]).await?;
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let stored: StoredLine = serde_json::from_str(line).map_err(|e| unavailable("reading a stored row", e))?;
            let record = Record::parse(&stored.line).map_err(|e| unavailable("reading a stored record", e))?;
            rows.push(Stored { k: stored.k, record });
        }
        drop(text);
        // Each record once, at its earliest position.
        rows.sort_by_key(|s| s.k);
        let mut seen = std::collections::BTreeSet::new();
        rows.retain(|s| seen.insert((s.record.producer, s.record.epoch, s.record.seq)));
        Ok(rows)
    }

    async fn read_lines(&self, tenant: &str, up_to_k: Option<u64>) -> Result<Vec<Row>, StoreError> {
        let void = self.not_void(tenant).await?;
        let bound = up_to_k.map_or(String::new(), |k| format!(" AND k <= {k}"));
        let text = self.clickhouse_with(&format!("SELECT k, line FROM infrensic_records WHERE tenant = {{tenant:String}}{bound}{void} ORDER BY k FORMAT JSONEachRow"), None, &[("tenant", tenant)]).await?;
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let stored: StoredLine = serde_json::from_str(line).map_err(|e| unavailable("reading a stored row", e))?;
            let record = Record::parse(&stored.line).map_err(|e| unavailable("reading a stored record", e))?;
            rows.push(Row { stored: Stored { k: stored.k, record }, line: stored.line });
        }
        Ok(earliest(rows))
    }

    async fn storage_stats(&self, tenant: &str) -> Result<crate::store::StorageStats, StoreError> {
        #[derive(serde::Deserialize)]
        struct PartRow {
            table: String,
            rows: String,
            disk: String,
            raw: String,
            parts: String,
        }
        #[derive(serde::Deserialize)]
        struct MemRow {
            mem: Option<String>,
            lim: Option<String>,
        }
        let parts_sql = "SELECT table, toString(sum(rows)) AS rows, toString(sum(bytes_on_disk)) AS disk, toString(sum(data_uncompressed_bytes)) AS raw, toString(count()) AS parts FROM system.parts WHERE active AND database = currentDatabase() GROUP BY table ORDER BY sum(bytes_on_disk) DESC FORMAT JSONEachRow";
        let mem_sql = "SELECT toString((SELECT value FROM system.metrics WHERE metric = 'MemoryTracking' LIMIT 1)) AS mem, (SELECT value FROM system.server_settings WHERE name = 'max_server_memory_usage' LIMIT 1) AS lim FORMAT JSONEachRow";
        let (pub_res, parts_res, mem_res) = tokio::join!(
            self.published(tenant),
            self.clickhouse_with(parts_sql, None, &[]),
            self.clickhouse_with(mem_sql, None, &[]),
        );
        let published_k = pub_res?;
        let mut tables = Vec::new();
        if let Ok(text) = parts_res {
            for line in text.lines().filter(|l| !l.is_empty()) {
                if let Ok(r) = serde_json::from_str::<PartRow>(line) {
                    let role = match r.table.as_str() {
                        "app_points" => "Raw OTLP metrics",
                        "app_points_5m" => "5m metrics rollup",
                        "metric_samples" => "Raw host & cgroup samples",
                        "metric_samples_5m" => "5m samples rollup",
                        "app_logs" => "Application logs",
                        "app_spans" => "Distributed traces",
                        "infrensic_records" => "Topology & scan records",
                        _ => "Storage table",
                    };
                    tables.push(crate::store::StorageTableStat {
                        name: r.table,
                        role: role.into(),
                        rows: r.rows.parse().unwrap_or(0),
                        bytes_on_disk: r.disk.parse().unwrap_or(0),
                        bytes_uncompressed: r.raw.parse().unwrap_or(0),
                        parts: r.parts.parse().unwrap_or(0),
                    });
                }
            }
        }
        let (mut memory_bytes, mut memory_limit_bytes) = (None, None);
        if let Ok(text) = mem_res
            && let Some(line) = text.lines().find(|l| !l.is_empty())
            && let Ok(m) = serde_json::from_str::<MemRow>(line)
        {
            memory_bytes = m.mem.and_then(|s| s.parse::<u64>().ok()).filter(|&v| v > 0);
            memory_limit_bytes = m.lim.and_then(|s| s.parse::<u64>().ok()).filter(|&v| v > 0);
        }
        let rollups_active = self.has_points_5m.load(std::sync::atomic::Ordering::Relaxed)
            && self.has_samples_5m.load(std::sync::atomic::Ordering::Relaxed);
        Ok(crate::store::StorageStats {
            engine: "clickhouse".into(),
            published_k,
            memory_bytes,
            memory_limit_bytes,
            tables,
            rollups_active,
        })
    }
}

impl SqlStore {
    async fn read_ranges_inner(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64, skip_conns: bool) -> Result<Vec<Stored>, StoreError> {
        let void = self.not_void(tenant).await?;
        if ranges.is_empty() {
            return Ok(Vec::new());
        }
        let decode_bin = |bytes: &[u8]| -> Result<Vec<Stored>, StoreError> {
            let mut bin = Bin { bytes, at: 0 };
            let mut parsed = Vec::new();
            while bin.at < bytes.len() {
                let Some(rk) = bin.u64() else { return Err(unavailable("reading a stored row", "RowBinary truncated")) };
                let Some(line) = bin.str() else { return Err(unavailable("reading a stored row", "RowBinary truncated")) };
                let record = Record::parse(line).map_err(|e| unavailable("reading a stored record", e))?;
                parsed.push(Stored { k: rk, record });
            }
            Ok(parsed)
        };
        if skip_conns {
            // Topology-only read: read full JSON `line` ONLY for non-`conn` records (~7% of rows)
            // and read lightweight integer headers `(producer, epoch, seq, k, boot_ns, wall_ns)`
            // for `kind = 'conn'` (~93% of rows) in parallel so `infr-resolve`'s contiguous `seq`
            // continuity check stays 100% exact while avoiding 1.06 GiB of unused conn JSON payloads.
            let mut wanted: Vec<String> = Vec::with_capacity(ranges.len());
            for (&(p, e), r) in ranges {
                let mut seqs = vec![format!("seq = {}", r.first_seq)];
                if !r.only_first {
                    seqs.push(match r.to_seq {
                        Some(to) => format!("seq BETWEEN {} AND {to}", r.from_seq),
                        None => format!("seq >= {}", r.from_seq),
                    });
                    seqs.extend(r.coverage_seq.map(|c| format!("seq = {c}")));
                }
                wanted.push(format!("(producer = '{p}' AND epoch = '{e}' AND ({}))", seqs.join(" OR ")));
            }
            let cond = wanted.join(" OR ");
            let topo_sql = format!("SELECT k, line FROM infrensic_records WHERE tenant = {{tenant:String}} AND k <= {k}{void} AND kind != 'conn' AND ({cond}) FORMAT RowBinary");
            let conn_sql = format!("SELECT toFixedString(unhex(producer), 16), toFixedString(unhex(epoch), 16), seq, k, boot_ns, wall_ns FROM infrensic_records WHERE tenant = {{tenant:String}} AND k <= {k}{void} AND kind = 'conn' AND ({cond}) FORMAT RowBinary");
            let params = [("tenant", tenant)];
            let (topo_bytes, conn_bytes) = tokio::try_join!(
                self.clickhouse_binary(&topo_sql, &params),
                self.clickhouse_binary(&conn_sql, &params),
            )?;
            let mut rows = decode_bin(&topo_bytes)?;
            let mut bin = Bin { bytes: &conn_bytes, at: 0 };
            while bin.at < conn_bytes.len() {
                let (Some(p), Some(e), Some(seq), Some(rk), Some(boot_ns), Some(wall_ns)) = (bin.take::<16>(), bin.take::<16>(), bin.u64(), bin.u64(), bin.u64(), bin.u64()) else {
                    return Err(unavailable("reading a stored row", "conn header RowBinary truncated"));
                };
                rows.push(Stored {
                    k: rk,
                    record: Record {
                        v: 2,
                        producer: Id128(u128::from_be_bytes(p)),
                        epoch: Id128(u128::from_be_bytes(e)),
                        seq,
                        boot_id: String::new(),
                        boot_ns,
                        wall_ns,
                        body: infr_model::v2::Body::Samples(infr_model::v2::Samples {
                            subject: infr_model::v2::Subject::Host,
                            values: BTreeMap::new(),
                        }),
                    },
                });
            }
            rows.sort_by_key(|s| s.k);
            let mut seen = BTreeSet::new();
            rows.retain(|s| seen.insert((s.record.producer, s.record.epoch, s.record.seq)));
            return Ok(rows);
        }
        // For live tail reads (`to_seq.is_none()`), reuse our sliding per-run cache and fetch only
        // delta records with `seq > cached.window_max_seq` via `RowBinary`.
        let mut cached_rows: Vec<Stored> = Vec::new();
        let mut wanted: Vec<String> = Vec::new();
        let mut live_updates: Vec<((Id128, Id128), Range, bool)> = Vec::new();
        {
            let cache = self.record_runs.lock().unwrap();
            for (&(p, e), r) in ranges {
                let key = (tenant.to_string(), p, e);
                if r.to_seq.is_none()
                    && !r.only_first
                    && let Some(c) = cache.get(&key)
                    && c.void_snapshot == void
                    && k >= c.window_max_k
                    && r.from_seq >= c.window_from_seq
                    && c.first.as_ref().is_some_and(|f| f.record.seq == r.first_seq && f.k <= k)
                {
                    // Cache hit for the prefix [r.from_seq ..= c.window_max_seq]: only ask for new seqs > window_max_seq
                    // (plus coverage_seq if not cached yet).
                    if let Some(first) = &c.first {
                        cached_rows.push(first.clone());
                    }
                    let mut seqs = vec![format!("seq > {}", c.window_max_seq)];
                    if let Some(cov) = r.coverage_seq {
                        if let Some(hit) = c.coverage.get(&cov).or_else(|| c.window.get(&cov)) {
                            if hit.k <= k {
                                cached_rows.push(hit.clone());
                            } else {
                                seqs.push(format!("seq = {cov}"));
                            }
                        } else {
                            seqs.push(format!("seq = {cov}"));
                        }
                    }
                    for (_, row) in c.window.range(r.from_seq..) {
                        cached_rows.push(row.clone());
                    }
                    wanted.push(format!("(producer = '{p}' AND epoch = '{e}' AND ({}))", seqs.join(" OR ")));
                    live_updates.push(((p, e), r.clone(), true));
                } else {
                    let mut seqs = vec![format!("seq = {}", r.first_seq)];
                    if !r.only_first {
                        seqs.push(match r.to_seq {
                            Some(to) => format!("seq BETWEEN {} AND {to}", r.from_seq),
                            None => format!("seq >= {}", r.from_seq),
                        });
                        seqs.extend(r.coverage_seq.map(|c| format!("seq = {c}")));
                    }
                    wanted.push(format!("(producer = '{p}' AND epoch = '{e}' AND ({}))", seqs.join(" OR ")));
                    if r.to_seq.is_none() && !r.only_first {
                        live_updates.push(((p, e), r.clone(), false));
                    }
                }
            }
        }
        let fetched = if wanted.is_empty() {
            Vec::new()
        } else {
            let sql = format!("SELECT k, line FROM infrensic_records WHERE tenant = {{tenant:String}} AND k <= {k}{void} AND ({}) FORMAT RowBinary", wanted.join(" OR "));
            let bytes = self.clickhouse_binary(&sql, &[("tenant", tenant)]).await?;
            decode_bin(&bytes)?
        };
        // Update sliding cache for live tail runs.
        if !live_updates.is_empty() {
            let mut cache = self.record_runs.lock().unwrap();
            for ((p, e), r, was_hit) in live_updates {
                let key = (tenant.to_string(), p, e);
                if !was_hit && cache.len() >= MAX_CACHED_RUNS && !cache.contains_key(&key) {
                    if let Some(oldest) = cache.keys().next().cloned() {
                        cache.remove(&oldest);
                    }
                }
                let entry = cache.entry(key).or_default();
                if !was_hit || entry.void_snapshot != void {
                    *entry = CachedRun { void_snapshot: void.clone(), window_from_seq: r.from_seq, window_max_seq: r.from_seq, window_max_k: k, ..Default::default() };
                }
                for row in fetched.iter().filter(|s| s.record.producer == p && s.record.epoch == e) {
                    let seq = row.record.seq;
                    if seq == r.first_seq && entry.first.as_ref().is_none_or(|f| row.k < f.k) {
                        entry.first = Some(row.clone());
                    }
                    if r.coverage_seq == Some(seq) && entry.coverage.get(&seq).is_none_or(|c| row.k < c.k) {
                        entry.coverage.insert(seq, row.clone());
                    }
                    if seq >= r.from_seq {
                        match entry.window.get(&seq) {
                            Some(prev) if prev.k <= row.k => {}
                            _ => {
                                entry.window.insert(seq, row.clone());
                            }
                        }
                        entry.window_max_seq = entry.window_max_seq.max(seq);
                    }
                }
                entry.window_from_seq = r.from_seq;
                entry.window_max_k = k;
                // Evict records older than the current window and enforce strict upper bound.
                entry.window.retain(|&seq, _| seq >= r.from_seq);
                if entry.window.len() > MAX_CACHED_RECORDS_PER_RUN {
                    cache.remove(&(tenant.to_string(), p, e));
                }
            }
        }
        let mut rows = cached_rows;
        rows.extend(fetched);
        rows.sort_by_key(|s| s.k);
        let mut seen = std::collections::BTreeSet::new();
        rows.retain(|s| seen.insert((s.record.producer, s.record.epoch, s.record.seq)));
        Ok(rows)
    }
}

/// A sender from a row's tenant, name, sender, scope and project, read from `at` on.
fn sender_of(r: &tokio_postgres::Row, at: usize) -> Option<crate::store::Sender> {
    let id = u128::from_str_radix(&r.get::<_, String>(at + 2), 16).ok()?;
    Some(crate::store::Sender { tenant: r.get(at), name: r.get(at + 1), id: Id128(id), scope: r.get(at + 3), project: Some(r.get::<_, String>(at + 4)).filter(|p| !p.is_empty()) })
}

/// A live token as the repair lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveToken {
    pub tenant: String,
    pub name: String,
    pub sender: Id128,
    pub scope: String,
    /// None before the upgrade has added projects, or for a token of no project.
    pub project: Option<String>,
}

/// A connection for repairing what stops the upgrade, made without running the schema.
pub struct Repair {
    client: tokio_postgres::Client,
}

impl Repair {
    /// Every live token, whether or not the upgrade has added projects yet.
    pub async fn live_tokens(&self) -> Result<Vec<LiveToken>, StoreError> {
        let rows = self.client.query("SELECT tenant, name, sender, scope, to_jsonb(t) ->> 'project' FROM ingest_token t WHERE NOT revoked ORDER BY tenant, name, sender", &[]).await.map_err(pg_error)?;
        Ok(rows.iter().filter_map(|r| Some(LiveToken { tenant: r.get(0), name: r.get(1), sender: Id128(u128::from_str_radix(&r.get::<_, String>(2), 16).ok()?), scope: r.get(3), project: r.get::<_, Option<String>>(4).filter(|p| !p.is_empty()) })).collect())
    }

    /// Revokes every live token of one sender. How many there were.
    pub async fn revoke_sender(&self, tenant: &str, sender: Id128) -> Result<u64, StoreError> {
        self.client.execute("UPDATE ingest_token SET revoked = true WHERE tenant = $1 AND sender = $2 AND NOT revoked", &[&tenant, &sender.to_string()]).await.map_err(pg_error)
    }
}

/// A PostgreSQL error, in the database's own words where it has them.
fn pg_error(e: tokio_postgres::Error) -> StoreError {
    match e.as_db_error() {
        Some(db) => unavailable("PostgreSQL", db.message()),
        None => unavailable("PostgreSQL", &e),
    }
}

/// Takes, to the end of the transaction, the lock of the tokens a step reads: its project's, or
/// for a token of no project its name's. Taken before any live token is read, so a step that
/// waited for another reads what that one committed: a row the other revoked is never read
/// without the row it made in its place.
async fn token_turn(tx: &tokio_postgres::Transaction<'_>, tenant: &str, project: Option<&str>, name: &str) -> Result<(), tokio_postgres::Error> {
    let key = match project.filter(|p| !p.is_empty()) {
        Some(p) => format!("{tenant}\nproject\n{p}"),
        None => format!("{tenant}\nname\n{name}"),
    };
    tx.execute("SELECT pg_advisory_xact_lock($1::integer, hashtext($2))", &[&TOKEN_LOCKS, &key]).await.map(|_| ())
}

/// A head by its full key, locked to the end of the transaction.
async fn head_row(tx: &tokio_postgres::Transaction<'_>, tenant: &str, key: &DocKey) -> Result<Option<HeadRow>, tokio_postgres::Error> {
    let row = tx.query_opt("SELECT version, removed, landing FROM kept_doc WHERE tenant = $1 AND kind = $2 AND project = $3 AND slug = $4 FOR UPDATE", &[&tenant, &key.kind.name(), &key.project, &key.slug]).await?;
    Ok(row.map(|r| HeadRow { version: r.get::<_, i64>(0) as u64, removed: r.get(1), landing: r.get(2) }))
}

/// What is known of a version, read with its key's columns: version, author, note, at_ns, bytes, removed.
fn meta_of(r: &tokio_postgres::Row, at: usize) -> VersionMeta {
    VersionMeta { version: r.get::<_, i64>(at) as u64, author: r.get(at + 1), note: r.get(at + 2), at_ns: r.get::<_, i64>(at + 3) as u64, bytes: r.get::<_, i64>(at + 4) as u64, removed: r.get(at + 5) }
}

const META: &str = "version, author, note, at_ns, octet_length(document)::bigint, removed";

/// A head by its full key, with its current version's meta: tenant, kind, project and slug.
const HEAD: &str = "SELECT v.version, v.author, v.note, v.at_ns, octet_length(v.document)::bigint, v.removed, h.removed, h.title, h.landing, h.count FROM kept_doc h JOIN kept_version v ON v.tenant = h.tenant AND v.kind = h.kind AND v.project = h.project AND v.slug = h.slug AND v.version = h.version WHERE h.tenant = $1 AND h.kind = $2 AND h.project = $3 AND h.slug = $4";

fn head_of(row: Option<tokio_postgres::Row>) -> Head {
    match row {
        None => Head::Missing,
        Some(r) if r.get::<_, bool>(6) => Head::Removed(meta_of(&r, 0)),
        Some(r) => Head::Live(meta_of(&r, 0), HeadInfo { title: r.get(7), landing: r.get(8), count: r.get::<_, i32>(9) as u32 }),
    }
}

/// Live heads of a kind, of one project or of every one, by slug (or name) after `$4`, at most
/// `$5`: tenant, kind, project or null, after or null, limit.
fn list_sql(kind: DocKind) -> String {
    // Byte order, as the memory store and a page's next take it: a slug's hyphen is not passed over.
    let by = if kind == DocKind::Project { "h.project" } else { "h.slug" };
    format!(
        "SELECT v.version, v.author, v.note, v.at_ns, octet_length(v.document)::bigint, v.removed, h.project, h.slug, h.title, h.landing, h.count FROM kept_doc h JOIN kept_version v ON v.tenant = h.tenant AND v.kind = h.kind AND v.project = h.project AND v.slug = h.slug AND v.version = h.version WHERE h.tenant = $1 AND h.kind = $2 AND NOT h.removed AND ($3::text IS NULL OR h.project = $3::text) AND ($4::text IS NULL OR {by} COLLATE \"C\" > $4::text) ORDER BY h.project COLLATE \"C\", h.slug COLLATE \"C\" LIMIT $5::bigint"
    )
}

fn listed(rows: &[tokio_postgres::Row], kind: DocKind) -> Vec<(DocKey, VersionMeta, HeadInfo)> {
    rows.iter().map(|r| (DocKey { kind, project: r.get(6), slug: r.get(7) }, meta_of(r, 0), HeadInfo { title: r.get(8), landing: r.get(9), count: r.get::<_, i32>(10) as u32 })).collect()
}

/// A project's senders, one row each as `ingest_senders` gives it, by name, the live one first,
/// then by ID, after the sender `$3` where it is now, at most `$4`: tenant, project, after or null,
/// limit. Only the project's rows are read.
const PROJECT_TOKENS: &str = "WITH s AS (SELECT DISTINCT ON (sender) tenant, name, sender, scope, project, revoked FROM ingest_token WHERE tenant = $1 AND project = $2 ORDER BY sender, revoked, hash) SELECT tenant, name, sender, scope, project, revoked FROM s WHERE $3::text IS NULL OR (name COLLATE \"C\", revoked, sender COLLATE \"C\") > (SELECT name COLLATE \"C\", revoked, sender COLLATE \"C\" FROM s WHERE sender = $3::text) ORDER BY name COLLATE \"C\", revoked, sender COLLATE \"C\" LIMIT $4::bigint";

/// Stores a version, live with its head's new values, or a removal, and moves the head to it.
#[allow(clippy::too_many_arguments)]
async fn keep_version(tx: &tokio_postgres::Transaction<'_>, tenant: &str, key: &DocKey, version: u64, text: &str, info: Option<&HeadInfo>, change: &Change) -> Result<VersionMeta, tokio_postgres::Error> {
    let (kind, v, at, removed) = (key.kind.name(), version as i64, change.at_ns as i64, info.is_none());
    tx.execute(
        "INSERT INTO kept_version (tenant, kind, project, slug, version, document, author, note, at_ns, removed) VALUES ($1, $2, $3, $4, $5::bigint, $6, $7, $8, $9::bigint, $10)",
        &[&tenant, &kind, &key.project, &key.slug, &v, &text, &change.author, &change.note, &at, &removed],
    )
    .await?;
    match info {
        Some(info) => {
            let count = info.count as i32;
            tx.execute(
                "INSERT INTO kept_doc (tenant, kind, project, slug, version, removed, title, landing, count) VALUES ($1, $2, $3, $4, $5::bigint, false, $6, $7, $8::integer) ON CONFLICT (tenant, kind, project, slug) DO UPDATE SET version = EXCLUDED.version, removed = false, title = EXCLUDED.title, landing = EXCLUDED.landing, count = EXCLUDED.count",
                &[&tenant, &kind, &key.project, &key.slug, &v, &info.title, &info.landing, &count],
            )
            .await?
        }
        None => tx.execute("UPDATE kept_doc SET version = $5::bigint, removed = true WHERE tenant = $1 AND kind = $2 AND project = $3 AND slug = $4", &[&tenant, &kind, &key.project, &key.slug, &v]).await?,
    };
    Ok(VersionMeta { version, author: change.author.clone(), note: change.note.clone(), at_ns: change.at_ns, bytes: text.len() as u64, removed })
}

impl SqlStore {
    /// Holds every document write after its locks, until the pause lets it go. For tests.
    pub fn pause_writes(&self, pause: Option<std::sync::Arc<Pause>>) {
        *self.pause.lock().unwrap() = pause;
    }

    /// The most connections document writes had open at once. For tests.
    pub fn doc_connections_peak(&self) -> usize {
        self.doc_peak.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Holds every acknowledgment inside its transaction, once its journal's row is deleted,
    /// until the pause lets it go. For tests of an acknowledgment dropped part way.
    pub fn pause_acknowledgments(&self, pause: Option<std::sync::Arc<Pause>>) {
        *self.ack_pause.lock().unwrap() = pause;
    }

    /// Holds every read once it has read a project's head, until the pause lets it go. For tests
    /// of writes made between a read and the next.
    pub fn pause_head_reads(&self, pause: Option<std::sync::Arc<Pause>>) {
        *self.head_pause.lock().unwrap() = pause;
    }

    async fn head_read(&self) {
        let pause = self.head_pause.lock().unwrap().clone();
        if let Some(pause) = pause {
            pause.hold().await;
        }
    }

    async fn held_acknowledging(&self) {
        let pause = self.ack_pause.lock().unwrap().clone();
        if let Some(pause) = pause {
            pause.hold().await;
        }
    }

    async fn paused(&self) {
        let pause = self.pause.lock().unwrap().clone();
        if let Some(pause) = pause {
            pause.hold().await;
        }
    }

    /// A write that depends on others: one of `DOC_WRITES` permits, waited for at most
    /// `DOC_WAIT` (none, past it); then a plain connection of its own, which never takes the
    /// gateway's claim; then one transaction, committed only when the write says so, and rolled
    /// back when it is dropped.
    async fn alone<T>(&self, write: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<(T, bool), tokio_postgres::Error>) -> Result<Option<T>, StoreError> {
        let Ok(Ok(_turn)) = tokio::time::timeout(crate::store::DOC_WAIT, self.doc_permits.acquire()).await else { return Ok(None) };
        let _open = Open::new(&self.doc_open, &self.doc_peak);
        let (mut client, connection) = tokio_postgres::connect(&self.postgres_url, NoTls).await.map_err(pg_error)?;
        tokio::spawn(connection);
        let tx = client.transaction().await.map_err(pg_error)?;
        let (out, commit) = write(&tx).await.map_err(pg_error)?;
        if commit {
            tx.commit().await.map_err(pg_error)?;
        } else {
            tx.rollback().await.map_err(pg_error)?;
        }
        Ok(Some(out))
    }

    /// A document write, committed only when it is stored: `Busy` without a permit in time.
    async fn doc_write(&self, write: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<Put, tokio_postgres::Error>) -> Result<Put, StoreError> {
        let put = self.alone(async |tx| write(tx).await.map(|put| { let stored = matches!(put, Put::Stored(_)); (put, stored) })).await?;
        Ok(put.unwrap_or(Put::Busy))
    }

    /// A token step, in one transaction of its own: refused as not now without a permit in time.
    async fn token_step<T>(&self, step: impl AsyncFnOnce(&tokio_postgres::Transaction<'_>) -> Result<(T, bool), tokio_postgres::Error>) -> Result<T, StoreError> {
        self.alone(step).await?.ok_or_else(|| StoreError::Unavailable("too many changes at once: send it again".into()))
    }

    /// Connects to PostgreSQL without making or changing any table: for repairing what stops the
    /// schema's upgrade.
    pub async fn repair_connect(postgres_url: &str) -> Result<Repair, StoreError> {
        let (client, connection) = tokio_postgres::connect(postgres_url, NoTls).await.map_err(pg_error)?;
        tokio::spawn(connection);
        Ok(Repair { client })
    }
}

impl Documents for SqlStore {
    async fn doc_put(&self, tenant: &str, key: &DocKey, base: Base, text: &str, info: &HeadInfo, guard: &Guard, change: &Change) -> Result<Put, StoreError> {
        self.doc_write(async |tx| {
            // The project's head first, then the dashboard's: every write locks in this order. A
            // document of no project has no head above it to lock, so it takes its own turn.
            if key.kind != DocKind::Project && key.project.is_empty() {
                tx.execute("SELECT pg_advisory_xact_lock($1::integer, hashtext($2))", &[&DOC_LOCKS, &format!("{tenant}\n{}\n{}", key.kind.name(), key.slug)]).await?;
            }
            let project = head_row(tx, tenant, &key.of_project()).await?;
            let doc = if key.kind == DocKind::Project { project.clone() } else { head_row(tx, tenant, key).await? };
            let landing_live = match &guard.landing {
                None => true,
                Some(slug) => head_row(tx, tenant, &DocKey::dashboard(&key.project, slug)).await?.is_some_and(|h| !h.removed),
            };
            let current = match &doc {
                Some(h) if !h.removed => {
                    let row = tx.query_one(&format!("SELECT {META}, document = $6 FROM kept_version WHERE tenant = $1 AND kind = $2 AND project = $3 AND slug = $4 AND version = $5::bigint"), &[&tenant, &key.kind.name(), &key.project, &key.slug, &(h.version as i64), &text]).await?;
                    Some((meta_of(&row, 0), row.get::<_, bool>(6)))
                }
                _ => None,
            };
            self.paused().await;
            let found = Found { project, doc, same_text: current.as_ref().is_some_and(|(_, same)| *same), landing_live };
            match put_outcome(key, base, guard, &found, || current.map(|(meta, _)| meta)) {
                Err(put) => Ok(put),
                Ok(version) => Ok(Put::Stored(keep_version(tx, tenant, key, version, text, Some(info), change).await?)),
            }
        })
        .await
    }

    async fn doc_make_project(&self, tenant: &str, name: &str, text: &str, info: &HeadInfo, starter: Option<(&str, &HeadInfo)>, change: &Change) -> Result<Put, StoreError> {
        self.doc_write(async |tx| {
            let key = DocKey::project(name);
            let count = info.count as i32;
            // Made in one statement: of two makers, the second waits for the first and finds it there.
            let made = tx.execute("INSERT INTO kept_doc (tenant, kind, project, slug, version, removed, title, landing, count) VALUES ($1, 'project', $2, '', 1, false, $3, $4, $5::integer) ON CONFLICT DO NOTHING", &[&tenant, &name, &info.title, &info.landing, &count]).await?;
            if made == 0 {
                let current = head_row(tx, tenant, &key).await?.map_or(0, |h| h.version);
                return Ok(Put::Exists { current });
            }
            if starter.is_none()
                && let Some(slug) = &info.landing
                && !head_row(tx, tenant, &DocKey::dashboard(name, slug)).await?.is_some_and(|h| !h.removed)
            {
                return Ok(Put::NoLanding { slug: slug.clone() });
            }
            self.paused().await;
            let at = change.at_ns as i64;
            tx.execute("INSERT INTO kept_version (tenant, kind, project, slug, version, document, author, note, at_ns, removed) VALUES ($1, 'project', $2, '', 1, $3, $4, $5, $6::bigint, false)", &[&tenant, &name, &text, &change.author, &change.note, &at]).await?;
            if let Some((slug, head)) = starter {
                let made = Change { author: crate::store::STARTER_AUTHOR.into(), note: crate::store::STARTER_NOTE.into(), at_ns: change.at_ns };
                keep_version(tx, tenant, &DocKey::dashboard(name, slug), 1, &crate::store::starter_text(name, &head.title), Some(head), &made).await?;
            }
            Ok(Put::Stored(VersionMeta { version: 1, author: change.author.clone(), note: change.note.clone(), at_ns: change.at_ns, bytes: text.len() as u64, removed: false }))
        })
        .await
    }

    async fn doc_remove(&self, tenant: &str, key: &DocKey, base: u64, change: &Change) -> Result<Put, StoreError> {
        self.doc_write(async |tx| {
            let project = head_row(tx, tenant, &key.of_project()).await?;
            let doc = if key.kind == DocKind::Project { project.clone() } else { head_row(tx, tenant, key).await? };
            self.paused().await;
            match remove_outcome(key, base, &Found { project, doc, same_text: false, landing_live: true }) {
                Err(put) => Ok(put),
                Ok(version) => Ok(Put::Stored(keep_version(tx, tenant, key, version, "", None, change).await?)),
            }
        })
        .await
    }

    async fn doc_head(&self, tenant: &str, key: &DocKey) -> Result<Head, StoreError> {
        let row = self.with_postgres(async |pg| pg.query_opt(HEAD, &[&tenant, &key.kind.name(), &key.project, &key.slug]).await).await?;
        if key.kind == DocKind::Project {
            self.head_read().await;
        }
        Ok(head_of(row))
    }

    async fn doc_get(&self, tenant: &str, key: &DocKey, version: u64) -> Result<Option<KeptDoc>, StoreError> {
        let v = version as i64;
        let row = self.with_postgres(async |pg| pg.query_opt(&format!("SELECT {META}, document FROM kept_version WHERE tenant = $1 AND kind = $2 AND project = $3 AND slug = $4 AND version = $5::bigint"), &[&tenant, &key.kind.name(), &key.project, &key.slug, &v]).await).await?;
        Ok(row.map(|r| KeptDoc { meta: meta_of(&r, 0), text: r.get(6) }))
    }

    async fn doc_versions(&self, tenant: &str, key: &DocKey, before: Option<u64>, limit: usize) -> Result<Vec<VersionMeta>, StoreError> {
        let (before, limit) = (before.map(|b| b as i64), limit as i64);
        let rows = self
            .with_postgres(async |pg| pg.query(&format!("SELECT {META} FROM kept_version WHERE tenant = $1 AND kind = $2 AND project = $3 AND slug = $4 AND ($5::bigint IS NULL OR version < $5::bigint) ORDER BY version DESC LIMIT $6::bigint"), &[&tenant, &key.kind.name(), &key.project, &key.slug, &before, &limit]).await)
            .await?;
        Ok(rows.iter().map(|r| meta_of(r, 0)).collect())
    }

    async fn doc_list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<(DocKey, VersionMeta, HeadInfo)>, StoreError> {
        let (sql, limit) = (list_sql(kind), limit as i64);
        let rows = self.with_postgres(async |pg| pg.query(&sql, &[&tenant, &kind.name(), &project, &after, &limit]).await).await?;
        Ok(listed(&rows, kind))
    }

    async fn doc_dashboards(&self, tenant: &str, project: &str, after: Option<&str>, limit: usize) -> Result<Option<DashboardPage>, StoreError> {
        let (sql, limit) = (list_sql(DocKind::Dashboard), limit as i64);
        self.in_snapshot(async |tx| {
            let Head::Live(meta, info) = head_of(tx.query_opt(HEAD, &[&tenant, &DocKind::Project.name(), &project, &""]).await?) else { return Ok(None) };
            self.head_read().await;
            let rows = tx.query(&sql, &[&tenant, &DocKind::Dashboard.name(), &Some(project), &after, &limit]).await?;
            Ok(Some(DashboardPage { meta, info, dashboards: listed(&rows, DocKind::Dashboard) }))
        })
        .await
    }
}

impl Registry for SqlStore {
    async fn token_add(&self, tenant: &str, hash: &str, expires_s: u64) -> Result<(), StoreError> {
        let expires = expires_s as i64;
        self.with_postgres(async |pg| pg.execute("INSERT INTO join_token (hash, tenant, expires_s) VALUES ($1, $2, $3::bigint)", &[&hash, &tenant, &expires]).await).await.map(|_| ())
    }

    async fn token_take(&self, hash: &str, now_s: u64) -> Result<Option<String>, StoreError> {
        let now = now_s as i64;
        // One statement: of two agents with the same token, one finds it unspent.
        let row = self.with_postgres(async |pg| pg.query_opt("UPDATE join_token SET spent = true WHERE hash = $1 AND NOT spent AND expires_s > $2::bigint RETURNING tenant", &[&hash, &now]).await).await?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn producer_bind(&self, tenant: &str, producer: Id128, key_hash: &str, cert_ends_s: u64) -> Result<Bound, StoreError> {
        let (producer, ends) = (producer.to_string(), cert_ends_s as i64);
        // The row is written, or changed, only where the key is the one already there.
        let row = self
            .with_postgres(async |pg| {
                pg.query_opt(
                    "INSERT INTO producer (tenant, producer, key_hash, enrolled_s, cert_ends_s) VALUES ($1, $2, $3, extract(epoch from now())::bigint, $4::bigint) ON CONFLICT (tenant, producer) DO UPDATE SET cert_ends_s = EXCLUDED.cert_ends_s WHERE producer.key_hash = EXCLUDED.key_hash RETURNING key_hash",
                    &[&tenant, &producer, &key_hash, &ends],
                )
                .await
            })
            .await?;
        Ok(if row.is_some() { Bound::Enrolled } else { Bound::OtherKey })
    }

    async fn producers(&self, tenant: &str) -> Result<Vec<Id128>, StoreError> {
        let rows = self.with_postgres(async |pg| pg.query("SELECT producer FROM producer WHERE tenant = $1 ORDER BY producer", &[&tenant]).await).await?;
        Ok(rows.iter().filter_map(|r| u128::from_str_radix(&r.get::<_, String>(0), 16).ok().map(Id128)).collect())
    }

    async fn producer_key(&self, tenant: &str, producer: Id128) -> Result<Option<String>, StoreError> {
        let producer = producer.to_string();
        let row = self.with_postgres(async |pg| pg.query_opt("SELECT key_hash FROM producer WHERE tenant = $1 AND producer = $2", &[&tenant, &producer]).await).await?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn ingest_token_make(&self, sender: &crate::store::Sender, hash: &str) -> Result<Made, StoreError> {
        let (id, project) = (sender.id.to_string(), sender.project.clone().unwrap_or_default());
        self.token_step(async |tx| {
            token_turn(tx, &sender.tenant, sender.project.as_deref(), &sender.name).await?;
            // The live name's index refuses a second: of two makers, the second waits and finds it.
            let made = tx.execute("INSERT INTO ingest_token (hash, tenant, name, sender, scope, project) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING", &[&hash, &sender.tenant, &sender.name, &id, &sender.scope, &project]).await?;
            if made == 1 {
                return Ok((Made::Made, true));
            }
            let taken = tx.query_opt("SELECT project FROM ingest_token WHERE tenant = $1 AND name = $2 AND NOT revoked", &[&sender.tenant, &sender.name]).await?;
            match taken {
                Some(row) => Ok((Made::NameTaken { project: Some(row.get::<_, String>(0)).filter(|p| !p.is_empty()) }, false)),
                // Not the name: the hash, which a new token's never is. Inserted plainly, it says why.
                None => {
                    tx.execute("INSERT INTO ingest_token (hash, tenant, name, sender, scope, project) VALUES ($1, $2, $3, $4, $5, $6)", &[&hash, &sender.tenant, &sender.name, &id, &sender.scope, &project]).await?;
                    Ok((Made::Made, true))
                }
            }
        })
        .await
    }

    async fn ingest_token_rotate(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, hash: &str) -> Result<Rotate, StoreError> {
        let project = project.unwrap_or_default();
        self.token_step(async |tx| {
            token_turn(tx, tenant, Some(project), name).await?;
            let live = tx.query_opt("SELECT hash, sender, scope FROM ingest_token WHERE tenant = $1 AND name = $2 AND project = $3 AND NOT revoked FOR UPDATE", &[&tenant, &name, &project]).await?;
            self.paused().await;
            let Some(live) = live else { return Ok((Rotate::Missing, false)) };
            if live.get::<_, String>(1) != sender.to_string() {
                return Ok((Rotate::OtherSender, false));
            }
            let (old, id, scope): (String, String, String) = (live.get(0), live.get(1), live.get(2));
            tx.execute("UPDATE ingest_token SET revoked = true WHERE hash = $1", &[&old]).await?;
            tx.execute("INSERT INTO ingest_token (hash, tenant, name, sender, scope, project) VALUES ($1, $2, $3, $4, $5, $6)", &[&hash, &tenant, &name, &id, &scope, &project]).await?;
            Ok((Rotate::Rotated, true))
        })
        .await
    }

    async fn ingest_token_revoke(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, last: bool) -> Result<Revoke, StoreError> {
        self.token_step(async |tx| {
            token_turn(tx, tenant, project, name).await?;
            // A project's live tokens, all of them, so that two revocations count them in turn;
            // a token of no project is alone under its name.
            let live = match project {
                Some(p) => tx.query("SELECT name, sender FROM ingest_token WHERE tenant = $1 AND project = $2 AND NOT revoked FOR UPDATE", &[&tenant, &p]).await?,
                None => tx.query("SELECT name, sender FROM ingest_token WHERE tenant = $1 AND name = $2 AND project = '' AND NOT revoked FOR UPDATE", &[&tenant, &name]).await?,
            };
            self.paused().await;
            let Some(found) = live.iter().find(|r| r.get::<_, String>(0) == name) else { return Ok((Revoke::Missing, false)) };
            if found.get::<_, String>(1) != sender.to_string() {
                return Ok((Revoke::OtherSender, false));
            }
            if project.is_some() && !last && live.len() == 1 {
                return Ok((Revoke::LastLive, false));
            }
            let project = project.unwrap_or_default();
            tx.execute("UPDATE ingest_token SET revoked = true WHERE tenant = $1 AND name = $2 AND project = $3 AND NOT revoked", &[&tenant, &name, &project]).await?;
            Ok((Revoke::Revoked, true))
        })
        .await
    }

    async fn project_tokens(&self, tenant: &str, project: &str, after: Option<Id128>, limit: usize) -> Result<Vec<SenderRow>, StoreError> {
        let (after, limit) = (after.map(|a| a.to_string()), limit as i64);
        let rows = self.with_postgres(async |pg| pg.query(PROJECT_TOKENS, &[&tenant, &project, &after, &limit]).await).await?;
        // A capture's rows are of no project: none of these is only kept.
        Ok(rows.iter().filter_map(|r| Some(SenderRow { sender: sender_of(r, 0)?, revoked: r.get(5), capture_only: false })).collect())
    }

    async fn project_state(&self, tenant: &str, project: &str) -> Result<Option<ProjectState>, StoreError> {
        self.in_snapshot(async |tx| {
            let Head::Live(meta, info) = head_of(tx.query_opt(HEAD, &[&tenant, &DocKind::Project.name(), &project, &""]).await?) else { return Ok(None) };
            self.head_read().await;
            let live_tokens: i64 = tx.query_one("SELECT count(DISTINCT sender) FROM ingest_token WHERE tenant = $1 AND project = $2 AND NOT revoked", &[&tenant, &project]).await?.get(0);
            let dashboards: i64 = tx.query_one("SELECT count(*) FROM kept_doc WHERE tenant = $1 AND kind = $2 AND project = $3 AND NOT removed", &[&tenant, &DocKind::Dashboard.name(), &project]).await?.get(0);
            let slug = info.landing.clone().unwrap_or_default();
            let landing = head_of(tx.query_opt(HEAD, &[&tenant, &DocKind::Dashboard.name(), &project, &slug]).await?);
            Ok(Some(ProjectState { meta, info, live_tokens: live_tokens as u64, dashboards: dashboards as u64, landing }))
        })
        .await
    }

    async fn ingest_sender(&self, hash: &str) -> Result<Option<crate::store::Sender>, StoreError> {
        let row = self.with_postgres(async |pg| pg.query_opt("SELECT tenant, name, sender, scope, project FROM ingest_token WHERE hash = $1 AND NOT revoked", &[&hash]).await).await?;
        Ok(row.and_then(|r| sender_of(&r, 0)))
    }

    async fn ingest_senders(&self, tenant: &str) -> Result<Vec<SenderRow>, StoreError> {
        // One row for each sender: its live token's name and scope, when it has one.
        let rows = self
            .with_postgres(async |pg| {
                pg.query(
                    "SELECT tenant, (array_agg(name ORDER BY revoked, hash))[1], sender, (array_agg(scope ORDER BY revoked, hash))[1], (array_agg(project ORDER BY revoked, hash))[1], bool_and(revoked), bool_and(hash LIKE 'kept:%') FROM ingest_token WHERE tenant = $1 GROUP BY tenant, sender ORDER BY sender",
                    &[&tenant],
                )
                .await
            })
            .await?;
        Ok(rows.iter().filter_map(|r| Some(SenderRow { sender: sender_of(r, 0)?, revoked: r.get(5), capture_only: r.get(6) })).collect())
    }

    async fn ingest_senders_for(&self, tenant: &str, project: &str, scopes: &[String]) -> Result<Vec<SenderRow>, StoreError> {
        // The senders whose token is the project's or names one of the scopes, then each one's
        // row as `ingest_senders` gives it.
        let scopes = scopes.to_vec();
        let rows = self
            .with_postgres(async |pg| {
                pg.query(
                    "SELECT tenant, (array_agg(name ORDER BY revoked, hash))[1], sender, (array_agg(scope ORDER BY revoked, hash))[1], (array_agg(project ORDER BY revoked, hash))[1], bool_and(revoked), bool_and(hash LIKE 'kept:%') FROM ingest_token WHERE tenant = $1 AND sender IN (SELECT sender FROM ingest_token WHERE tenant = $1 AND (project = $2 OR scope = ANY($3))) GROUP BY tenant, sender ORDER BY sender",
                    &[&tenant, &project, &scopes],
                )
                .await
            })
            .await?;
        let rows = rows.iter().filter_map(|r| Some(SenderRow { sender: sender_of(r, 0)?, revoked: r.get(5), capture_only: r.get(6) }));
        Ok(rows.filter(|r| r.sender.project.as_deref() == Some(project) || scopes.contains(&r.sender.scope)).collect())
    }

    async fn ingest_senders_by_id(&self, tenant: &str, ids: &[Id128]) -> Result<Vec<SenderRow>, StoreError> {
        // Each one's row as `ingest_senders` gives it, of these senders alone.
        let ids: Vec<String> = ids.iter().map(Id128::to_string).collect();
        let rows = self
            .with_postgres(async |pg| {
                pg.query(
                    "SELECT tenant, (array_agg(name ORDER BY revoked, hash))[1], sender, (array_agg(scope ORDER BY revoked, hash))[1], (array_agg(project ORDER BY revoked, hash))[1], bool_and(revoked), bool_and(hash LIKE 'kept:%') FROM ingest_token WHERE tenant = $1 AND sender = ANY($2) GROUP BY tenant, sender ORDER BY sender",
                    &[&tenant, &ids],
                )
                .await
            })
            .await?;
        Ok(rows.iter().filter_map(|r| Some(SenderRow { sender: sender_of(r, 0)?, revoked: r.get(5), capture_only: r.get(6) })).collect())
    }

    async fn ingest_senders_keep(&self, senders: &[crate::store::Sender]) -> Result<Option<(crate::store::Sender, String)>, StoreError> {
        // A row of its own for each, revoked from the start: its hash is no token's, so nothing can
        // send as it. Kept again, it keeps the scope it was first kept with. One transaction, rolled
        // back when one was kept with another scope.
        self.token_step(async |tx| {
            for sender in senders {
                let id = sender.id.to_string();
                let hash = format!("kept:{}:{id}", sender.tenant);
                let kept: String = tx.query_one("INSERT INTO ingest_token (hash, tenant, name, sender, scope, revoked) VALUES ($1, $2, $3, $4, $5, true) ON CONFLICT (hash) DO UPDATE SET scope = ingest_token.scope RETURNING scope", &[&hash, &sender.tenant, &sender.name, &id, &sender.scope]).await?.get(0);
                if crate::store::canonical_scope(&kept) != crate::store::canonical_scope(&sender.scope) {
                    return Ok((Some((sender.clone(), kept)), false));
                }
            }
            Ok((None, true))
        })
        .await
    }
}

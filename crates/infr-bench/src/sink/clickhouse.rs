//! Storing batches in ClickHouse, one insert per batch, with the batch's token as its
//! deduplication token.

use std::time::Duration;

use clickhouse::error::Error;
use clickhouse::{Client, Row};
use infr_sim::{Batch, SeriesKind};
use serde::Serialize;

use super::{Backend, InsertError};

/// Server error codes that mean the insert was refused before anything was stored.
const REFUSED: &[u32] = &[
    202, // TOO_MANY_SIMULTANEOUS_QUERIES
    252, // TOO_MANY_PARTS
];
/// Server error codes after which part of the insert may already be stored.
const UNKNOWN_OUTCOME: &[u32] = &[
    159, // TIMEOUT_EXCEEDED
    209, // SOCKET_TIMEOUT
    210, // NETWORK_ERROR
    241, // MEMORY_LIMIT_EXCEEDED
];

/// Turns a client error into what the sink should do about it. An error the client cannot place
/// counts as one where the engine may have stored the batch, which is the safe reading.
pub fn classify(error: Error) -> InsertError {
    match error {
        Error::TimedOut | Error::Network(_) => InsertError::Timeout,
        Error::BadResponse(text) => {
            let code = text.strip_prefix("Code: ").and_then(|rest| rest.split('.').next()).and_then(|n| n.trim().parse::<u32>().ok());
            match code {
                Some(c) if REFUSED.contains(&c) => InsertError::Rejected(text),
                Some(c) if UNKNOWN_OUTCOME.contains(&c) => InsertError::Timeout,
                _ => InsertError::Fatal(text),
            }
        }
        other => InsertError::Fatal(other.to_string()),
    }
}

/// A minute as the `DateTime` column stores it. A time before 1970 or past 2106 does not fit,
/// and wrapping it would store a real-looking wrong time.
fn minute(seconds: i64) -> Result<u32, InsertError> {
    u32::try_from(seconds).map_err(|_| InsertError::Fatal(format!("minute {seconds} does not fit a DateTime column")))
}

type Attrs<'a> = Vec<(&'a str, &'a str)>;

fn attrs(pairs: &[(String, String)]) -> Attrs<'_> {
    pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[derive(Row, Serialize)]
struct SeriesCh<'a> {
    tenant: &'a str,
    metric: &'a str,
    entity_id: u64,
    series_id: u64,
    kind: &'a str,
    le: f64,
    labels: Attrs<'a>,
}

#[derive(Row, Serialize)]
struct SampleCh<'a> {
    tenant: &'a str,
    series_id: u64,
    ts: i64,
    value: f64,
}

#[derive(Row, Serialize)]
struct TemplateCh<'a> {
    tenant: &'a str,
    template_id: u64,
    pattern: &'a str,
    severity: u8,
}

#[derive(Row, Serialize)]
struct LogCh<'a> {
    tenant: &'a str,
    service: &'a str,
    entity_id: u64,
    template_id: u64,
    ts: i64,
    severity: u8,
    params: &'a [String],
    body: &'a str,
    trace_id: &'a str,
    attrs: Attrs<'a>,
}

#[derive(Row, Serialize)]
struct PatternCountCh<'a> {
    tenant: &'a str,
    service: &'a str,
    entity_id: u64,
    template_id: u64,
    minute: u32,
    count: u64,
}

#[derive(Row, Serialize)]
struct SpanCh<'a> {
    tenant: &'a str,
    service: &'a str,
    name: &'a str,
    ts: i64,
    trace_id: &'a str,
    span_id: &'a str,
    parent_id: &'a str,
    entity_id: u64,
    kind: u8,
    duration_ns: u64,
    error: bool,
    region: &'a str,
    version: &'a str,
    tier: &'a str,
    attrs: Attrs<'a>,
}

#[derive(Row, Serialize)]
struct FlowCh<'a> {
    tenant: &'a str,
    src_entity: u64,
    dst_entity: u64,
    port: u16,
    minute: u32,
    bytes: u64,
    conns: u64,
    errors: u64,
}

#[derive(Row, Serialize)]
struct ChangeCh<'a> {
    tenant: &'a str,
    entity_id: u64,
    ts: i64,
    kind: &'a str,
    before: &'a str,
    after: &'a str,
    source: &'a str,
}

#[derive(Row, Serialize)]
struct EdgeEventCh<'a> {
    tenant: &'a str,
    valid_from: i64,
    recorded_at: i64,
    src_entity: u64,
    dst_entity: u64,
    port: u16,
    present: bool,
}

#[derive(Row, Serialize)]
struct EntityEventCh<'a> {
    tenant: &'a str,
    valid_from: i64,
    recorded_at: i64,
    entity_id: u64,
    kind: &'a str,
    name: &'a str,
    present: bool,
}

/// The span attributes that have their own column.
const HOT_ATTRS: [&str; 3] = ["region", "version", "tier"];

pub struct ClickHouseBackend {
    client: Client,
    tenant: String,
    /// How long to wait for the server to finish one insert, materialized views included.
    end_timeout: Duration,
}

impl ClickHouseBackend {
    /// `client` must already name the database. The settings every insert needs are set here:
    /// synchronous inserts, and deduplication that reaches the tables fed by materialized views.
    pub fn new(client: Client, tenant: &str) -> ClickHouseBackend {
        let client = client
            .with_setting("async_insert", "0")
            .with_setting("insert_deduplicate", "1")
            .with_setting("deduplicate_blocks_in_dependent_materialized_views", "1");
        ClickHouseBackend { client, tenant: tenant.to_string(), end_timeout: Duration::from_secs(120) }
    }

    pub fn with_end_timeout(mut self, timeout: Duration) -> ClickHouseBackend {
        self.end_timeout = timeout;
        self
    }

    /// Finds out whether this writer's inserts are deduplicated, by doing it: the same rows go
    /// twice under one token into a scratch table with a rollup, and both are counted. Settings
    /// can be overridden by a server profile, so reading them back proves less than this does.
    pub async fn deduplication_works(&self) -> Result<bool, Error> {
        let run = |sql: &str| self.client.query(sql).execute();
        run("DROP TABLE IF EXISTS dedup_probe_mv").await?;
        run("DROP TABLE IF EXISTS dedup_probe_sum").await?;
        run("DROP TABLE IF EXISTS dedup_probe").await?;
        run("CREATE TABLE dedup_probe (x UInt64) ENGINE = MergeTree ORDER BY x SETTINGS non_replicated_deduplication_window = 10000").await?;
        run("CREATE TABLE dedup_probe_sum (k UInt8, n UInt64) ENGINE = SummingMergeTree ORDER BY k SETTINGS non_replicated_deduplication_window = 10000").await?;
        run("CREATE MATERIALIZED VIEW dedup_probe_mv TO dedup_probe_sum AS SELECT 0 AS k, count() AS n FROM dedup_probe GROUP BY k").await?;
        for _ in 0..2 {
            self.client.query("INSERT INTO dedup_probe SELECT number FROM numbers(1000)").with_setting("insert_deduplication_token", "probe").execute().await?;
        }
        let stored = self.client.query("SELECT count() FROM dedup_probe").fetch_one::<u64>().await?;
        let rolled_up = self.client.query("SELECT sum(n) FROM dedup_probe_sum").fetch_one::<u64>().await?;
        run("DROP TABLE dedup_probe_mv").await?;
        run("DROP TABLE dedup_probe_sum").await?;
        run("DROP TABLE dedup_probe").await?;
        Ok((stored, rolled_up) == (1000, 1000))
    }
}

/// One insert of `$rows`, each turned into the table's row type by `$make`.
macro_rules! insert_rows {
    ($self:ident, $token:ident, $table:literal, $row:ty, $rows:expr, $x:ident => $make:expr) => {{
        let mut insert = $self
            .client
            .insert::<$row>($table)
            .await
            .map_err(classify)?
            .with_setting("insert_deduplication_token", $token)
            .with_timeouts(Some(Duration::from_secs(30)), Some($self.end_timeout));
        for $x in $rows.iter() {
            let row: $row = $make;
            insert.write(&row).await.map_err(classify)?;
        }
        insert.end().await.map_err(classify)
    }};
}

impl Backend for ClickHouseBackend {
    async fn insert(&self, token: &str, batch: &Batch) -> Result<(), InsertError> {
        let tenant = self.tenant.as_str();
        match batch {
            Batch::Series(rows) => insert_rows!(self, token, "metrics_series", SeriesCh<'_>, rows, x => {
                let (kind, le) = match x.kind {
                    SeriesKind::Gauge => ("gauge", 0.0),
                    SeriesKind::Counter => ("counter", 0.0),
                    SeriesKind::HistogramBucket { le } => ("histogram_bucket", le),
                };
                SeriesCh { tenant, metric: &x.metric, entity_id: x.entity.0, series_id: x.id, kind, le, labels: attrs(&x.labels) }
            }),
            Batch::Samples(rows) => insert_rows!(self, token, "metrics_samples", SampleCh<'_>, rows, x => SampleCh {
                tenant,
                series_id: x.series_id,
                ts: x.ts_ms,
                value: x.value
            }),
            Batch::Templates(rows) => insert_rows!(self, token, "templates", TemplateCh<'_>, rows, x => TemplateCh {
                tenant,
                template_id: x.id,
                pattern: &x.pattern,
                severity: x.severity
            }),
            Batch::Logs(rows) => insert_rows!(self, token, "logs", LogCh<'_>, rows, x => LogCh {
                tenant,
                service: &x.service,
                entity_id: x.entity_id,
                template_id: x.template_id,
                ts: x.ts_ns,
                severity: x.severity,
                params: &x.params,
                body: &x.body,
                trace_id: &x.trace_id,
                attrs: attrs(&x.attrs)
            }),
            Batch::PatternCounts(rows) => insert_rows!(self, token, "pattern_counts_1m", PatternCountCh<'_>, rows, x => {
                PatternCountCh { tenant, service: &x.service, entity_id: x.entity_id, template_id: x.template_id, minute: minute(x.minute_s)?, count: x.count }
            }),
            Batch::Spans(rows) => insert_rows!(self, token, "spans", SpanCh<'_>, rows, x => {
                let hot = |key: &str| x.attrs.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str());
                SpanCh {
                    tenant,
                    service: &x.service,
                    name: &x.name,
                    ts: x.ts_ns,
                    trace_id: &x.trace_id,
                    span_id: &x.span_id,
                    parent_id: &x.parent_id,
                    entity_id: x.entity_id,
                    kind: x.kind,
                    duration_ns: x.duration_ns,
                    error: x.error,
                    region: hot("region"),
                    version: hot("version"),
                    tier: hot("tier"),
                    attrs: x.attrs.iter().filter(|(k, _)| !HOT_ATTRS.contains(&k.as_str())).map(|(k, v)| (k.as_str(), v.as_str())).collect(),
                }
            }),
            Batch::Flows(rows) => insert_rows!(self, token, "flows_1m", FlowCh<'_>, rows, x => FlowCh {
                tenant,
                src_entity: x.src_entity,
                dst_entity: x.dst_entity,
                port: x.port,
                minute: minute(x.minute_s)?,
                bytes: x.bytes,
                conns: x.conns,
                errors: x.errors
            }),
            Batch::Changes(rows) => insert_rows!(self, token, "changes", ChangeCh<'_>, rows, x => ChangeCh {
                tenant,
                entity_id: x.entity_id,
                ts: x.ts_ns,
                kind: &x.kind,
                before: &x.before,
                after: &x.after,
                source: &x.source
            }),
            Batch::EdgeEvents(rows) => insert_rows!(self, token, "edge_events", EdgeEventCh<'_>, rows, x => EdgeEventCh {
                tenant,
                valid_from: x.valid_from_ns,
                recorded_at: x.recorded_ns,
                src_entity: x.src_entity,
                dst_entity: x.dst_entity,
                port: x.port,
                present: x.present
            }),
            Batch::EntityEvents(rows) => insert_rows!(self, token, "entity_events", EntityEventCh<'_>, rows, x => {
                EntityEventCh { tenant, valid_from: x.valid_from_ns, recorded_at: x.recorded_ns, entity_id: x.entity_id, kind: &x.kind, name: &x.name, present: x.present }
            }),
        }
    }
}

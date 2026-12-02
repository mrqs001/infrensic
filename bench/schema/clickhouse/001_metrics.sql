-- Metrics: one row per series, one row per sample, and a one-minute rollup.
-- Every table keeps the tokens of its last 10,000 inserted blocks, so a batch sent twice
-- with the same insert_deduplication_token is stored once.

CREATE TABLE IF NOT EXISTS metrics_series
(
    tenant    LowCardinality(String),
    metric    LowCardinality(String),
    entity_id UInt64,
    series_id UInt64,
    kind      LowCardinality(String),
    le        Float64,
    labels    Map(LowCardinality(String), String)
)
ENGINE = ReplacingMergeTree
ORDER BY (tenant, metric, entity_id, series_id)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS metrics_samples
(
    tenant    LowCardinality(String),
    series_id UInt64,
    ts        DateTime64(3) CODEC(DoubleDelta, ZSTD(1)),
    value     Float64 CODEC(Gorilla, ZSTD(1))
)
ENGINE = MergeTree
PARTITION BY toDate(ts)
ORDER BY (tenant, series_id, ts)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS metrics_1m
(
    tenant    LowCardinality(String),
    series_id UInt64,
    minute    DateTime CODEC(DoubleDelta, ZSTD(1)),
    min       SimpleAggregateFunction(min, Float64),
    max       SimpleAggregateFunction(max, Float64),
    sum       SimpleAggregateFunction(sum, Float64),
    count     SimpleAggregateFunction(sum, UInt64),
    last      AggregateFunction(argMax, Float64, DateTime64(3))
)
ENGINE = AggregatingMergeTree
PARTITION BY toDate(minute)
ORDER BY (tenant, series_id, minute)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE MATERIALIZED VIEW IF NOT EXISTS metrics_1m_mv TO metrics_1m AS
SELECT
    tenant,
    series_id,
    toStartOfMinute(ts) AS minute,
    min(value) AS min,
    max(value) AS max,
    sum(value) AS sum,
    count() AS count,
    argMaxState(value, ts) AS last
FROM metrics_samples
GROUP BY tenant, series_id, minute;

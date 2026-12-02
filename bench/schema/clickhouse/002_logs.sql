-- Logs: the templates, the lines stored in full, and per-minute counts for every template.

CREATE TABLE IF NOT EXISTS templates
(
    tenant      LowCardinality(String),
    template_id UInt64,
    pattern     String,
    severity    UInt8,
    first_seen  DateTime DEFAULT now()
)
ENGINE = ReplacingMergeTree
ORDER BY (tenant, template_id)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS logs
(
    tenant      LowCardinality(String),
    service     LowCardinality(String),
    entity_id   UInt64,
    template_id UInt64,
    ts          DateTime64(9) CODEC(Delta, ZSTD(1)),
    severity    UInt8,
    params      Array(String),
    body        String CODEC(ZSTD(3)),
    trace_id    String,
    attrs       Map(LowCardinality(String), String),
    inserted_at DateTime DEFAULT now(),
    INDEX trace_bloom trace_id TYPE bloom_filter(0.01) GRANULARITY 4
)
ENGINE = MergeTree
PARTITION BY toDate(ts)
ORDER BY (tenant, service, entity_id, template_id, ts)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS pattern_counts_1m
(
    tenant      LowCardinality(String),
    service     LowCardinality(String),
    entity_id   UInt64,
    template_id UInt64,
    minute      DateTime CODEC(DoubleDelta, ZSTD(1)),
    count       UInt64
)
ENGINE = SummingMergeTree
PARTITION BY toDate(minute)
ORDER BY (tenant, service, entity_id, template_id, minute)
SETTINGS non_replicated_deduplication_window = 10000;

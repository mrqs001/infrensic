-- Spans. The three attributes that investigations filter and group on most are real columns.

CREATE TABLE IF NOT EXISTS spans
(
    tenant      LowCardinality(String),
    service     LowCardinality(String),
    name        LowCardinality(String),
    ts          DateTime64(9) CODEC(Delta, ZSTD(1)),
    trace_id    String,
    span_id     String,
    parent_id   String,
    entity_id   UInt64,
    kind        UInt8,
    duration_ns UInt64,
    error       Bool,
    region      LowCardinality(String),
    version     LowCardinality(String),
    tier        LowCardinality(String),
    attrs       Map(LowCardinality(String), String),
    inserted_at DateTime DEFAULT now(),
    INDEX trace_bloom trace_id TYPE bloom_filter(0.01) GRANULARITY 4
)
ENGINE = MergeTree
PARTITION BY toDate(ts)
ORDER BY (tenant, service, name, ts)
SETTINGS non_replicated_deduplication_window = 10000;

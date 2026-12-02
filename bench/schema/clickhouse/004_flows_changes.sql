-- Network flows per minute, and changes such as deploys.

CREATE TABLE IF NOT EXISTS flows_1m
(
    tenant     LowCardinality(String),
    src_entity UInt64,
    dst_entity UInt64,
    port       UInt16,
    minute     DateTime CODEC(DoubleDelta, ZSTD(1)),
    bytes      UInt64,
    conns      UInt64,
    errors     UInt64
)
ENGINE = SummingMergeTree
PARTITION BY toDate(minute)
ORDER BY (tenant, src_entity, dst_entity, port, minute)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS changes
(
    tenant    LowCardinality(String),
    entity_id UInt64,
    ts        DateTime64(9) CODEC(Delta, ZSTD(1)),
    kind      LowCardinality(String),
    before    String,
    after     String,
    source    LowCardinality(String)
)
ENGINE = MergeTree
ORDER BY (tenant, entity_id, ts)
SETTINGS non_replicated_deduplication_window = 10000;

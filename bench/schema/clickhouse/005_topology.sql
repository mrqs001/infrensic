-- Topology as events with two time axes: when a fact became true, and when it was recorded.

CREATE TABLE IF NOT EXISTS edge_events
(
    tenant      LowCardinality(String),
    valid_from  DateTime64(9),
    recorded_at DateTime64(9),
    src_entity  UInt64,
    dst_entity  UInt64,
    port        UInt16,
    present     Bool
)
ENGINE = MergeTree
ORDER BY (tenant, valid_from)
SETTINGS non_replicated_deduplication_window = 10000;

CREATE TABLE IF NOT EXISTS entity_events
(
    tenant      LowCardinality(String),
    valid_from  DateTime64(9),
    recorded_at DateTime64(9),
    entity_id   UInt64,
    kind        LowCardinality(String),
    name        LowCardinality(String),
    present     Bool
)
ENGINE = MergeTree
ORDER BY (tenant, valid_from)
SETTINGS non_replicated_deduplication_window = 10000;

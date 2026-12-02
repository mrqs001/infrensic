-- Q5, known at. Neighbours of an entity one and two edges away as the platform believed them to
-- be at a moment: only records written by then count. Of several records for one edge the latest wins, by the
-- time it became true and then by the time it was recorded.
WITH
    edges AS
    (
        SELECT src_entity, dst_entity, port, argMax(present, (valid_from, recorded_at)) AS is_present
        FROM edge_events
        WHERE tenant = {tenant:String} AND valid_from <= fromUnixTimestamp64Nano({at_ns:Int64})
          AND recorded_at <= fromUnixTimestamp64Nano({at_ns:Int64})
        GROUP BY src_entity, dst_entity, port
        HAVING is_present
    ),
    adjacent AS
    (
        SELECT src_entity AS a, dst_entity AS b FROM edges
        UNION DISTINCT
        SELECT dst_entity AS a, src_entity AS b FROM edges
    ),
    one AS (SELECT DISTINCT b AS n FROM adjacent WHERE a = {entity:UInt64})
SELECT 1 AS hop, n FROM one
UNION ALL
SELECT DISTINCT 2 AS hop, b AS n FROM adjacent
WHERE a IN (SELECT n FROM one) AND b != {entity:UInt64} AND b NOT IN (SELECT n FROM one)
ORDER BY hop, n

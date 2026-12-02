-- Q8m. p50, p95 and p99 of request duration per service per minute, from histogram buckets.
--
-- A bucket's growth is counted scrape by scrape: a sample adds its rise over the sample before
-- it, and after a reset it adds its own value. A series' first sample adds nothing. Growth belongs
-- to the minute of the later sample, and only minutes that start inside the window are returned.
-- Samples of the five minutes before the window are read so the first sample inside it has a
-- predecessor.
WITH
    fromUnixTimestamp64Milli({from_ms:Int64}) AS t_from,
    fromUnixTimestamp64Milli({to_ms:Int64}) AS t_to,
    buckets AS
    (
        SELECT series_id, entity_id, le
        FROM metrics_series FINAL
        WHERE tenant = {tenant:String} AND kind = 'histogram_bucket'
    ),
    instances AS
    (
        SELECT entity_id, any(name) AS service
        FROM entity_events
        WHERE tenant = {tenant:String} AND kind = 'instance'
        GROUP BY entity_id
    ),
    rises AS
    (
        SELECT
            series_id,
            toStartOfMinute(ts) AS minute,
            value,
            lagInFrame(value, 1, -1.) OVER (PARTITION BY series_id ORDER BY ts ASC ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS before
        FROM metrics_samples
        WHERE tenant = {tenant:String}
          AND series_id IN (SELECT series_id FROM buckets)
          AND ts >= t_from - INTERVAL 5 MINUTE AND ts < t_to
    )
SELECT
    service,
    toUnixTimestamp(minute) AS minute_s,
    ifNotFinite(quantilePrometheusHistogram(0.50)(le, grown), 0) AS p50,
    ifNotFinite(quantilePrometheusHistogram(0.95)(le, grown), 0) AS p95,
    ifNotFinite(quantilePrometheusHistogram(0.99)(le, grown), 0) AS p99
FROM
(
    SELECT service, minute, le, sum(multiIf(before < 0, 0., value >= before, value - before, value)) AS grown
    FROM rises
    INNER JOIN buckets ON buckets.series_id = rises.series_id
    INNER JOIN instances ON instances.entity_id = buckets.entity_id
    WHERE minute >= t_from AND minute < t_to
    GROUP BY service, minute, le
)
GROUP BY service, minute
ORDER BY service, minute

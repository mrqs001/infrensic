-- Q6. Which series of a candidate pool moved with one anomalous series: correlation of
-- one-minute averages over the window, strongest first. A series that never moved scores zero.
-- So does one with values in fewer than half of the anomaly's minutes: a series that lived for
-- a few minutes of the window lines up with anything.
WITH
    averages AS
    (
        SELECT series_id, minute, sum(sum) / sum(count) AS v
        FROM metrics_1m
        WHERE tenant = {tenant:String}
          AND (series_id IN {pool:Array(UInt64)} OR series_id = {anomaly:UInt64})
          AND minute >= toDateTime({from_s:Int64}) AND minute < toDateTime({to_s:Int64})
        GROUP BY series_id, minute
    )
SELECT
    c.series_id AS series_id,
    if(count() * 2 >= (SELECT count() FROM averages WHERE series_id = {anomaly:UInt64}), ifNotFinite(corr(a.v, c.v), 0), 0) AS r
FROM averages AS c
INNER JOIN (SELECT minute, v FROM averages WHERE series_id = {anomaly:UInt64}) AS a ON a.minute = c.minute
WHERE c.series_id != {anomaly:UInt64}
GROUP BY c.series_id
ORDER BY r DESC, series_id ASC
LIMIT 10

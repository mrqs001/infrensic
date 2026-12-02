-- Q8s. p50, p95 and p99 of span duration in milliseconds, and the share of spans that failed,
-- per service per minute.
SELECT
    service,
    toUnixTimestamp(toStartOfMinute(ts)) AS minute_s,
    quantileExact(0.50)(duration_ns) / 1e6 AS p50,
    quantileExact(0.95)(duration_ns) / 1e6 AS p95,
    quantileExact(0.99)(duration_ns) / 1e6 AS p99,
    countIf(error) / count() AS error_rate
FROM spans
WHERE tenant = {tenant:String}
  AND ts >= fromUnixTimestamp64Nano({from_ns:Int64}) AND ts < fromUnixTimestamp64Nano({to_ns:Int64})
GROUP BY service, minute_s
ORDER BY service, minute_s

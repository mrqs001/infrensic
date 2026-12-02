-- Q9. The 100 values of the endpoint label with the most samples in the window. Equal counts
-- are ordered by name.
SELECT endpoint, count() AS samples
FROM metrics_samples AS s
INNER JOIN
(
    SELECT series_id, labels['endpoint'] AS endpoint
    FROM metrics_series FINAL
    WHERE tenant = {tenant:String} AND mapContains(labels, 'endpoint')
) AS m ON m.series_id = s.series_id
WHERE s.tenant = {tenant:String}
  AND s.ts >= fromUnixTimestamp64Milli({from_ms:Int64}) AND s.ts < fromUnixTimestamp64Milli({to_ms:Int64})
GROUP BY endpoint
ORDER BY samples DESC, endpoint ASC
LIMIT 100

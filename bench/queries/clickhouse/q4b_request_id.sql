-- Q4b. One request ID kept inside the attribute map of a log line. The first condition is the
-- one a text index on the map's values can answer. The second makes sure of the key.
SELECT attrs['request_id'] AS request_id, toUnixTimestamp64Nano(ts) AS ts_ns
FROM logs
WHERE tenant = {tenant:String}
  AND has(mapValues(attrs), {request_id:String})
  AND attrs['request_id'] = {request_id:String}

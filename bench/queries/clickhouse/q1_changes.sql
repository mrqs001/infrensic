-- Q1. Every change in the window before the fault. The planted deploys are the ones to find.
SELECT entity_id, kind, toUnixTimestamp64Nano(ts) AS ts_ns
FROM changes
WHERE tenant = {tenant:String}
  AND ts >= fromUnixTimestamp64Nano({from_ns:Int64}) AND ts < fromUnixTimestamp64Nano({to_ns:Int64})
ORDER BY ts, entity_id

-- Q3. Which attribute values go with failure: every key=value on one service's spans, ranked by
-- how much more often spans with it fail than spans of the service do overall.
WITH
    base AS
    (
        SELECT
            error,
            arrayConcat(
                CAST([('region', region), ('version', version), ('tier', tier)] AS Array(Tuple(String, String))),
                CAST(arrayZip(mapKeys(attrs), mapValues(attrs)) AS Array(Tuple(String, String)))) AS pairs
        FROM spans
        WHERE tenant = {tenant:String} AND service = {service:String}
          AND ts >= fromUnixTimestamp64Nano({from_ns:Int64}) AND ts < fromUnixTimestamp64Nano({to_ns:Int64})
    ),
    (SELECT countIf(error) / count() FROM base) AS overall
SELECT
    pair.1 AS key,
    pair.2 AS value,
    countIf(error) / count() / overall AS lift,
    countIf(error) AS failing,
    count() AS support
FROM base
ARRAY JOIN pairs AS pair
WHERE pair.2 != ''
GROUP BY key, value
HAVING failing >= {min_support:UInt64}
ORDER BY lift DESC, key ASC, value ASC
LIMIT 20

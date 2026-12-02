-- Q2. Log templates of one service that appear after a moment and were absent in the equal
-- window before it, most frequent first.
SELECT
    template_id,
    sumIf(count, minute >= toDateTime({at_s:Int64})) AS after,
    sumIf(count, minute < toDateTime({at_s:Int64})) AS before
FROM pattern_counts_1m
WHERE tenant = {tenant:String} AND service = {service:String}
  AND minute >= toDateTime({from_s:Int64}) AND minute < toDateTime({to_s:Int64})
GROUP BY template_id
HAVING before = 0 AND after > 0
ORDER BY after DESC, template_id ASC
LIMIT 10

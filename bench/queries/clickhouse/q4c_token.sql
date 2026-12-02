-- Q4c. One rare token in a log body. The token has two parts joined by a hyphen, and a body
-- index splits on the hyphen, so both parts are asked for and the whole token is then confirmed.
SELECT body, toUnixTimestamp64Nano(ts) AS ts_ns
FROM logs
WHERE tenant = {tenant:String}
  AND hasToken(body, {word:String}) AND hasToken(body, {rest:String})
  AND position(body, {token:String}) > 0

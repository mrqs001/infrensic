-- Select a whole first nonvoid request at the held K or leave it entirely out.
-- The time test belongs AFTER choosing the first attempt and counting its ordinals.
SELECT k, seq, rows FROM (
    SELECT seq, argMin(k,k) AS first_k, argMin(n,k) AS rows,
           argMin(lo,k) AS first_time, argMin(hi,k) AS last_time,
           argMin(ordinals,k) AS ords
    FROM (
        SELECT seq, k, count() AS n, min({time:Identifier}) AS lo, max({time:Identifier}) AS hi,
               (min(ordinal)=0 AND max(ordinal)+1=n AND uniqExact(ordinal)=n) AS ordinals
        FROM {table:Identifier}
        WHERE tenant='default' AND producer={sender:String} AND epoch=producer
          AND k <= {held:UInt64} AND k NOT IN (SELECT k FROM volume.voids)
        GROUP BY seq,k
    ) GROUP BY seq
) ARRAY JOIN [first_k] AS k
WHERE first_time >= {from:UInt64} AND last_time < {to:UInt64} AND ords
ORDER BY cityHash64(seq),seq

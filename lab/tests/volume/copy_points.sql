SELECT p.* REPLACE (
    {name:String} AS sender, {sender:String} AS producer, {sender:String} AS epoch,
    {seq0:UInt64}+idx AS seq, {k0:UInt64}+idx AS k, received_ns+{shift:UInt64} AS received_ns,
    mapConcat(resource,map('volume.lane',toString({lane:UInt16}))) AS resource, own_source AS source_id, own_stream AS stream_id, time_ns+{shift:UInt64} AS time_ns,
    if(start_ns=0,0,start_ns+{shift:UInt64}-if(temporality='cumulative',cycle*3600000000000,0)) AS start_ns,
    if(monotonic AND temporality='cumulative', value+cycle*growth,value) AS value,
    if(temporality='cumulative',arrayMap((v,step)->v+cycle*step,counts,bucket_growth),counts) AS counts,
    if(temporality='cumulative',count+cycle*count_growth,count) AS count,
    if(temporality='cumulative',sum+cycle*sum_growth,sum) AS sum)
FROM volume.hour_points AS p INNER JOIN volume.point_limits AS m ON m.stream_id=p.stream_id AND m.lane={lane:UInt16}
INNER JOIN volume.identities AS ids ON ids.signal='points' AND ids.lane={lane:UInt16} AND ids.old_stream=p.stream_id
INNER JOIN (SELECT old_k, idx FROM volume.seed WHERE signal='points' AND lane={lane:UInt16}) AS req ON req.old_k=p.k

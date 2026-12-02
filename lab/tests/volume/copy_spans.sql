SELECT p.* REPLACE (
    {name:String} AS sender, {sender:String} AS producer, {sender:String} AS epoch,
    {seq0:UInt64}+idx AS seq, {k0:UInt64}+idx AS k, received_ns+{shift:UInt64} AS received_ns,
    mapConcat(resource,map('volume.lane',toString({lane:UInt16}))) AS resource, own_source AS source_id, move_id(trace_id) AS trace_id, move_id(span_id) AS span_id,
    move_id(parent_span_id) AS parent_span_id, start_ns+{shift:UInt64} AS start_ns,
    mapApply((key,v)->(key,move_attr(key,v)),attrs) AS attrs,
    arrayMap(t->if(t=0,0,t+{shift:UInt64}),event_times) AS event_times)
FROM volume.hour_spans AS p
INNER JOIN volume.identities AS ids ON ids.signal='spans' AND ids.lane={lane:UInt16} AND ids.old_stream=p.source_id
INNER JOIN (SELECT old_k, idx FROM volume.seed WHERE signal='spans' AND lane={lane:UInt16}) AS req ON req.old_k=p.k

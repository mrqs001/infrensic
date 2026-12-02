SELECT p.* REPLACE (
    {name:String} AS sender, {sender:String} AS producer, {sender:String} AS epoch,
    {seq0:UInt64}+idx AS seq, {k0:UInt64}+idx AS k, received_ns+{shift:UInt64} AS received_ns,
    mapConcat(resource,map('volume.lane',toString({lane:UInt16}))) AS resource, own_source AS source_id, if(time_ns=0,0,time_ns+{shift:UInt64}) AS time_ns,
    if(observed_ns=0,0,observed_ns+{shift:UInt64}) AS observed_ns,
    move_id(trace_id) AS trace_id, move_id(span_id) AS span_id,
    mapApply((key,v)->(key,move_attr(key,v)),attrs) AS attrs,
    replaceAll(replaceAll(replaceAll(replaceAll(replaceAll(body, if(empty(trace_id),'$no_trace',trace_id),move_id(trace_id)),
        if(empty(span_id),'$no_span',span_id),move_id(span_id)),
        if(empty(attrs['request_id']),'$no_request',attrs['request_id']),move_attr('request_id',attrs['request_id'])),
        if(empty(attrs['timestamp']),'$no_time',attrs['timestamp']),move_attr('timestamp',attrs['timestamp'])),
        if(empty(attrs['client_ip']),'$no_client',attrs['client_ip']),move_attr('client_ip',attrs['client_ip'])) AS body)
FROM volume.hour_logs AS p
INNER JOIN volume.identities AS ids ON ids.signal='logs' AND ids.lane={lane:UInt16} AND ids.old_stream=p.source_id
INNER JOIN (SELECT old_k, idx FROM volume.seed WHERE signal='logs' AND lane={lane:UInt16}) AS req ON req.old_k=p.k

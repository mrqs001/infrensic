WITH {cycle:UInt64} AS cycle,
id->if(empty(id),'',substring(lower(leftPad(hex(xxh3_128(concat(toString({h:UInt16}),':',toString({lane:UInt16}),':',id))),32,'0')),1,length(id))) AS move_id,
(key,v)->multiIf(key IN ('trace_id','span_id'),move_id(v),
  key IN ('request_id','app.request_id') AND notEmpty(v),concat(v,'-',toString({h:UInt16}),'-',toString({lane:UInt16})),
  key IN ('client_ip','client.address') AND startsWith(v,'10.42.'),concat('10.42.',toString(1+({h:UInt16}*7+{lane:UInt16})%254),'.',arrayElement(splitByChar('.',v),-1)),
  key='timestamp' AND notEmpty(v),formatDateTime(fromUnixTimestamp64Nano(toUnixTimestamp64Nano(parseDateTime64BestEffortOrZero(v,9))+toInt64({shift:UInt64})),'%Y-%m-%dT%H:%i:%S.%f+00:00','UTC'),v) AS move_attr

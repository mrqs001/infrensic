"""Replay a bulk receipt in every signal. Fresh traffic from the same pipelines must decode to the bulk identities."""
import os
from pathlib import Path
import ssl
import json
from urllib.request import Request,urlopen
from db import SIGNALS,OUT,ch,pg

work=Path(os.environ["VOLUME_WORK"])
context=ssl.create_default_context(cafile=work/"data/ca.pem")
def send(signal,body,token):
    req=Request("https://127.0.0.1:4319/v1/"+signal,data=body,headers={
        "Authorization":"Bearer "+token,"Content-Type":"application/x-protobuf"})
    with urlopen(req,context=context,timeout=30) as response:
        if response.status!=200 or response.read():
            raise ValueError("the refresh export was refused or taken in part")
def published():
    return int(pg("SELECT published_k FROM log_position WHERE tenant='default'"))

before=published()
for sig,(_,signal,_,_) in SIGNALS.items():
    body=(work/(sig+".sample")).read_bytes()
    token=(work/("volume-"+sig+"-0.token")).read_text().strip()
    send(signal,body,token)
    if published()!=before:
        raise ValueError(f"retrying the made {sig} request changed its published position")

# Protobuf permits an unknown field. It changes the receipt digest but not
# what the server decodes. Compare its source, stream, ordinal and row values
# with the bulk request it came from, through the production decode/insert path.
batches=json.loads((OUT/"batches.json").read_text())
last=max(b["h"] for b in batches)
for sig,(_,signal,_,_) in SIGNALS.items():
    batch=next(b for b in batches if b["h"]==last and b["lane"]==0 and b["sig"]==sig)
    changed=(work/(sig+".sample")).read_bytes()+b"\xa0\x06\x02"
    token=(work/("volume-"+sig+"-0.token")).read_text().strip()
    current=published()
    for _ in range(2):
        send(signal,changed,token)
        if published()!=current+1:
            raise ValueError("one new export and its identical retry must publish one K")
    fields={"points":"stream_id,name,labels,time_ns", "logs":"body,attrs,time_ns,trace_id,span_id",
            "spans":"name,attrs,start_ns,trace_id,span_id"}[sig]
    select=f"SELECT source_id,ordinal,{fields} FROM app_{sig} WHERE k="
    for left,right in [(current+1,batch["k0"]),(batch["k0"],current+1)]:
        if int(ch(f"SELECT count() FROM ({select}{left} EXCEPT ALL {select}{right})")):
            raise ValueError(f"the real listener decoded different {sig} identities or payload at K {current+1}")
print(published())

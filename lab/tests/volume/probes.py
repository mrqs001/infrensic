"""Actual startup recovery and API cuts on one void, a duplicate and a late request per signal."""
import json
import os
import subprocess
import sys
from db import api,ch,pg,rows,save,OUT,SIGNALS,HOUR

f=json.loads((OUT/"frame.json").read_text())
# In the empty hour between the recording and the lookbehind. Both the minute
# and the hour are complete source-projection buckets.
when=((f["start"]-3*HOUR//2)//60_000_000_000)*60_000_000_000+30_000_000_000
if sys.argv[1]=="prepare":
    probes=[]
    for sig,(time,signal,_,_) in SIGNALS.items():
        name="volume-recovery-"+sig
        subprocess.run([os.environ["VOLUME_SERVER"],"ingest-token","--name",name,"--scope","cluster:lab"],
                       stdout=subprocess.DEVNULL,check=True)
        sender=pg(f"SELECT sender FROM ingest_token WHERE name='{name}' AND NOT revoked")
        k=int(pg(f"""BEGIN; SELECT next_k FROM log_position WHERE tenant='default' FOR UPDATE;
          INSERT INTO insert_journal (tenant,query_id,stream,producer,epoch,first_seq,last_seq,first_k,last_k,expected_rows)
            SELECT 'default','probe-'||(next_k+i),'app_{sig}','{sender}','{sender}',(i=3)::int,(i=3)::int,next_k+i,next_k+i,2
            FROM log_position CROSS JOIN generate_series(0,3) AS i WHERE tenant='default';
          UPDATE log_position SET next_k=next_k+4 WHERE tenant='default';
          INSERT INTO app_seq VALUES ('default','{sender}','app_{sig}',2); COMMIT;"""))
        # The second K is the first whole attempt. The third is an exact copy
        # of its sequence. The last arrives later with an earlier event time.
        for i in range(4):
            at=when+(-1 if i==3 else 1)*1_000_000_000
            col="time_ns" if sig=="logs" else time
            body=",'yard application line containing DB::Exception' AS body" if sig=="logs" else ""
            ch(f"""INSERT INTO app_{sig} SELECT template.* REPLACE (
                '{name}' AS sender,'{sender}' AS producer,'{sender}' AS epoch,{int(i==3)} AS seq,
                {k+i} AS k,toUInt32(number) AS ordinal,toUInt64({at}+number) AS {col},
                {f['end']} AS received_ns,toUInt64(123) AS source_id{body})
                FROM (SELECT * FROM volume.hour_{sig} LIMIT 1) template CROSS JOIN numbers({1 if i==0 else 2}) AS ords""")
        probes.append(dict(sig=sig,sender=sender,k=k))
    save("probes.json",probes)
else:
    for p in json.loads((OUT/"probes.json").read_text()):
        k=p["k"]
        if pg(f"SELECT count(*) FROM void_range WHERE first_k<={k} AND last_k>={k}")!="1":
            raise ValueError("the listener did not void the partial first attempt")
        for i,n in enumerate([0,2,2,4]):
            for start,end in [(when//HOUR*HOUR,(when//HOUR+1)*HOUR-1),(when-2_000_000_000,when+2_000_000_000)]:
                answer=api(f"/v1/app/sources?from={start}&to={end}&k={k+i}")
                sources=[x["source"] for x in answer["sources"] if x["source"]["sender_id"]==p["sender"]]
                if [(s["source_id"],s["signals"],s["rows"]) for s in sources] != ([("123",[SIGNALS[p["sig"]][1]],n)] if n else []):
                    raise ValueError(f"{p['sig']} first-copy/void/late response differs at K {k+i}")
    log=next(p for p in json.loads((OUT/"probes.json").read_text()) if p["sig"]=="logs")
    answer=api(f"/v1/app/logs?from={when-2_000_000_000}&to={when+2_000_000_000}&k={log['k']+3}&text=yard%20application")
    if len(answer["lines"])!=4 or any("DB::Exception" not in r["body"] for r in answer["lines"]):
        raise ValueError("the valid application line did not survive the public log route")
    print("All three signals matched the manifest at four held cuts in raw-edge and whole-hour reads")

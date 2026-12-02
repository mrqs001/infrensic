"""Restate a recorded, complete topology on a continuous boot across the scored day."""
from collections import Counter
import hashlib
import json
import os
from db import ch,pg,save,HOUR,OUT

frame=json.loads((OUT/"frame.json").read_text())
# Fill the resolver's lookback before the metric lookbehind. At both ends of
# every hour the same machine is running and the same pods are being observed.
start=frame["start"]-HOUR-720_000_000_000
end=frame["end"]+15_000_000_000
cadence=5_000_000_000
latest={}

def recording(host):
    original=ch("""SELECT epoch FROM infrensic_records WHERE tenant='default' AND
        producer={host:String} AND k<{initial_k:UInt64} GROUP BY epoch
        HAVING min(seq)=0 AND count()=max(seq)+1 AND countIf(kind='checkpoint_end')>0
        ORDER BY count() DESC LIMIT 1""",host=host,**frame)
    def records(where):
        return [json.loads(line) for line in ch(f"""SELECT line FROM infrensic_records
            WHERE tenant='default' AND producer={{host:String}} AND epoch={{epoch:String}} AND ({where})
            ORDER BY seq FORMAT TSVRaw""",host=host,epoch=original).splitlines()]
    producer,coverage=records("kind IN ('producer','coverage')")[:2]
    for begin in records("kind='checkpoint_begin'"):
        scan,=records(f"kind='scan' AND JSONExtractUInt(line,'id')={begin['scan']}")
        stop,=records(f"kind='checkpoint_end' AND JSONExtractUInt(line,'id')={begin['id']}")
        census=records(f"seq>{begin['seq']} AND seq<{stop['seq']}")
        if (stop['truncated'] or not census or not all(r['kind']=='seen' and r['restated']
                and r['scan']==scan['id'] for r in census)):
            continue
        counts=Counter(r['object']['type'] for r in census)
        if counts=={k:v for k,v in stop['counts'].items() if v}:
            return producer,coverage,scan,begin,census,stop
    raise ValueError(f"agent {host} has no complete single-scan census")

def store(host,epoch,batch):
    first,last=batch[0]["seq"],batch[-1]["seq"]
    query_id=f"map-{epoch}-{first}"
    n=len(batch)
    k=int(pg(f"""BEGIN; SELECT next_k FROM log_position WHERE tenant='default' FOR UPDATE;
       INSERT INTO insert_journal (tenant,query_id,stream,producer,epoch,first_seq,last_seq,first_k,last_k,expected_rows)
       SELECT 'default','{query_id}','records','{host}','{epoch}',{first},{last},next_k,next_k+{n-1},{n}
       FROM log_position WHERE tenant='default';
       UPDATE log_position SET next_k=next_k+{n} WHERE tenant='default'; COMMIT;"""))
    data=[]
    for i,r in enumerate(batch):
        data.append(json.dumps(dict(tenant='default',k=k+i,producer=host,epoch=epoch,seq=r['seq'],
            boot_ns=r['boot_ns'],wall_ns=r['wall_ns'],kind=r['kind'],
            scan_started_boot_ns=r.get('started_boot_ns',0),scan_first_seq=r.get('first_seq',0),
            line=json.dumps(r,separators=(',',':'))),separators=(',',':')))
    ch("INSERT INTO infrensic_records FORMAT JSONEachRow\n"+"\n".join(data))
    pg(f"""BEGIN; SELECT infr_note_range('default','{host}','{epoch}','records',{first},{last});
       INSERT INTO run_roster VALUES ('default','{host}','{epoch}',{k}) ON CONFLICT DO NOTHING;
       DELETE FROM insert_journal WHERE query_id='{query_id}';
       UPDATE log_position SET acked_k={k+n-1},published_k=LEAST({k+n-1},(SELECT min(first_k)-1
         FROM insert_journal WHERE tenant='default')) WHERE tenant='default'; COMMIT;""")

def make_host(host):
    if len(host)!=32 or any(c not in '0123456789abcdef' for c in host):
        raise ValueError("the project has an invalid producer")
    producer,coverage,scan,begin,census,stop=recording(host)
    epoch=hashlib.sha256(f"{producer['epoch']}-{start}".encode()).hexdigest()[:32]
    offset=producer['wall_ns']-producer['boot_ns']
    duration=scan['ended_boot_ns']-scan['started_boot_ns']
    if not 0<=duration<cadence:
        raise ValueError("the recorded census takes longer than the scan interval")
    batch=[]
    seq=0
    def put(template,wall,**fields):
        nonlocal seq
        batch.append({**template,**fields,'epoch':epoch,'seq':seq,'wall_ns':wall,'boot_ns':wall-offset})
        seq+=1

    put(producer,start-1)
    put(coverage,start-1)
    for i,at in enumerate(range(start,end+1,cadence),1):
        first=seq
        # The initial scan discovers the standing objects. Later unchanged
        # scans are compact. Every five minutes a full checkpoint restates them.
        if i==1:
            for obj in census: put(obj,at+duration,scan=i,restated=False)
        put(scan,at+duration,id=i,first_seq=first,started_boot_ns=at-offset,ended_boot_ns=at-offset+duration)
        if (i-1)%60==0:
            number=1+(i-1)//60
            put(begin,at+duration,id=number,scan=i)
            for obj in census: put(obj,at+duration,scan=i)
            put(stop,at+duration,id=number)
        if len(batch)>=4096:
            store(host,epoch,batch)
            batch=[]
    if batch: store(host,epoch,batch)
    copied=ch("""SELECT count(),uniqExact(seq),min(seq),max(seq),countIf(JSONExtractUInt(line,'wall_ns')!=wall_ns
        OR JSONExtractString(line,'epoch')!=epoch OR JSONExtractUInt(line,'seq')!=seq)
        FROM infrensic_records WHERE producer={host:String} AND epoch={epoch:String}""",host=host,epoch=epoch)
    if list(map(int,copied.split("\t")))!=[seq,seq,0,seq-1,0]:
        raise ValueError("the continuous agent stream lost a record, sequence or clock")
    print(f"Agent {host}: {len(census)} recorded objects, {i} complete scans, {number} full checkpoints, {seq} records")
    return at

for host in json.loads(os.environ["VOLUME_HOSTS"]):
    latest[host]=make_host(host)
frame["scans"]=latest
frame["k"]=int(pg("SELECT next_k-1 FROM log_position WHERE tenant='default'"))
save("frame.json",frame)

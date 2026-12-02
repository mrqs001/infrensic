"""Make complete, calibrated requests in bounded inserts. No server runs while reserving positions."""
from pathlib import Path
import json
import math
import os
import subprocess
import sys
from time import sleep
from db import ch, pg, rows, save, HERE, OUT, SIGNALS, HOUR, REFERENCE_EXPORTS_PER_DAY

start, end, held, hours, replicas, divisor = map(int, sys.argv[1:7])
move=(HERE/"movement.sql").read_text()
copy_sql={sig:(HERE/f"copy_{sig}.sql").read_text() for sig in SIGNALS}
original = ch("SELECT DISTINCT producer FROM app_points WHERE k <= {held:UInt64}", held=held)
scope = pg(f"SELECT scope FROM ingest_token WHERE tenant='default' AND sender='{original}' AND NOT revoked")
if not scope or not original.isalnum():
    sys.exit("the kept hour needs one enrolled sender")
if int(pg("SELECT count(*) FROM insert_journal")):
    sys.exit("the recording has unfinished inserts")
ch("DROP DATABASE IF EXISTS volume SYNC")
for stmt in (HERE/"setup.sql").read_text().split(";"):
    if stmt.strip():
        ch(stmt)
for first,last in rows(pg("SELECT first_k,last_k FROM void_range WHERE tenant='default'")):
    ch(f"INSERT INTO volume.voids SELECT number+{first} FROM numbers({int(last)-int(first)+1})")

# Each pool is chosen from requests at the held K. Consume full copies, then the
# nearest whole request to the remaining quota in deterministic hashed order.
lanes = []
views = ch("SELECT name FROM system.tables WHERE engine='MaterializedView' AND database='default'")
for sig,(time,signal,daily,_) in SIGNALS.items():
    table = "app_"+sig
    stored={i for lo,hi in rows(pg(f"SELECT first_seq,last_seq FROM stored_range WHERE tenant='default' "
          f"AND producer='{original}' AND epoch=producer AND stream='{table}'")) for i in range(int(lo),int(hi)+1)}
    eligible=rows(ch((HERE/"hour.sql").read_text(),table=table,time=time,sender=original,held=held,**{"from":start,"to":end}))
    requests=[(int(k),int(n)) for k,_,n in eligible]
    if any(int(seq) not in stored for _,seq,_ in eligible):
        sys.exit(f"a selected {sig} request has no acknowledged sequence")
    if sig=="points" and divisor>1:
        dashboard=set(map(int,ch("SELECT DISTINCT k FROM app_points WHERE k<={held:UInt64} AND name IN "
              "('orchard_http_server_requests_total','orchard_http_server_request_duration_seconds')",held=held).splitlines()))
        requests.sort(key=lambda r:r[0] not in dashboard)
    if not requests:
        sys.exit(f"no whole held {sig} requests inside the hour")
    quota = round(daily / 24 / divisor)
    pool = sum(n for k,n in requests)
    for replica in range(replicas):
        remaining = quota
        for layer in range(math.ceil(quota/pool)):
            lane = replica*10 + layer
            selected = []
            for key,n in requests:
                if remaining < n/2:
                    break
                selected.append((key,n))
                remaining -= n
            selected.sort()
            name = f"volume-{sig}-{lane}"
            with (Path(os.environ["VOLUME_WORK"])/(name+".token")).open("w") as token:
                subprocess.run([os.environ["VOLUME_SERVER"],"ingest-token","--project","orchard","--name",name,"--scope",scope],
                           check=True,stdout=token)
            sender = pg(f"SELECT sender FROM ingest_token WHERE tenant='default' AND name='{name}' AND NOT revoked")
            ch("INSERT INTO volume.seed VALUES "+",".join(
                f"('{sig}',{lane},{k},{i},{n})" for i,(k,n) in enumerate(selected)))
            lanes.append((sig,lane,name,sender,selected))
    ch(f"CREATE TABLE volume.hour_{sig} ENGINE=MergeTree ORDER BY k AS SELECT * FROM {table} "
       f"WHERE tenant='default' AND producer={{s:String}} AND k IN (SELECT old_k FROM volume.seed WHERE signal='{sig}')",s=original)
    # Make MATERIALIZED event time available to the independent manifest too.
    if sig=="logs":
        ch("ALTER TABLE volume.hour_logs ADD COLUMN event_ns UInt64 ALIAS if(time_ns>0,time_ns,if(observed_ns>0,observed_ns,received_ns))")
ch("""CREATE TABLE volume.point_limits (lane UInt16,stream_id UInt64,growth Float64,bucket_growth Array(UInt64),
    count_growth UInt64,sum_growth Float64) ENGINE=Memory""")
for sig,lane,_,_,_ in lanes:
    if sig=="points":
        ch(f"""INSERT INTO volume.point_limits SELECT {lane},stream_id,
          argMax(value,time_ns)-argMin(value,time_ns),
          arrayMap((last,first)->last-first,argMax(counts,time_ns),argMin(counts,time_ns)),
          argMax(count,time_ns)-argMin(count,time_ns),argMax(sum,time_ns)-argMin(sum,time_ns)
          FROM volume.hour_points WHERE k IN (SELECT old_k FROM volume.seed WHERE signal='points' AND lane={lane})
          GROUP BY stream_id""")

# Recreate origin and stream identities from the fixture's declared OTLP types.
# The restored maps store text. This corpus explicitly sends those values as strings.
identity = """
    x -> concat(reinterpretAsFixedString(toUInt64(length(x))),x) AS field,
    attrs -> arrayStringConcat(arrayMap(key->concat(field(key),field('s'),field(attrs[key])),
                                      arraySort(mapKeys(attrs)))) AS typed,
    x -> xxh3(concat(field(reverse(unhex({sender:String}))),field(reinterpretAsFixedString(x)))) AS owned,
    xxh3(concat(typed(mapConcat(resource,map('volume.lane',toString({lane:UInt16})))),{logpath})) AS origin
"""
ch("CREATE TABLE volume.identities (signal String,lane UInt16,old_stream UInt64,own_stream UInt64,own_source UInt64) ENGINE=Memory")
for sig,lane,name,sender,selected in lanes:
    logpath = "if(mapContains(attrs,'log.file.path'),concat(field('log.file.path'),field(attrs['log.file.path'])),'')" if sig=="logs" else "''"
    stream = """owned(xxh3(concat(field(reinterpretAsFixedString(origin)),field(scope),field(scope_version),field(name),field(unit),
      field(concat(initcap(toString(kind)),'/',initcap(toString(temporality)),'/',if(monotonic,'true','false'))),typed(labels))))"""
    ch(f"INSERT INTO volume.identities WITH {identity.replace('{logpath}',logpath)} SELECT DISTINCT "
       f"'{sig}',{lane},{'stream_id' if sig=='points' else 'source_id'},{stream if sig=='points' else 'owned(origin)'},owned(origin) "
       f"FROM volume.hour_{sig} WHERE k IN (SELECT old_k FROM volume.seed WHERE signal='{sig}' AND lane={lane})",sender=sender,lane=lane)

# The made identities must be one-to-one with the input. Comparing only sums
# per generated ID would let two recorded streams collapse into one.
for sig in SIGNALS:
    old="stream_id" if sig=="points" else "source_id"
    stream_in,stream_out,stream_pairs,source_in,source_out,source_pairs=map(int,ch(f"""SELECT
        uniqExact((lane,old_stream)),uniqExact(own_stream),uniqExact((lane,old_stream,own_stream)),
        uniqExact((lane,src.source_id)),uniqExact(own_source),uniqExact((lane,src.source_id,own_source)) FROM volume.identities AS ids
        INNER JOIN (SELECT DISTINCT {old} AS s,source_id FROM volume.hour_{sig}) AS src ON src.s=ids.old_stream
        WHERE signal='{sig}'""").split("\t"))
    if not (stream_in==stream_out==stream_pairs and source_in==source_out==source_pairs):
        sys.exit(f"{sig}: a made stream or source is missing, repeated or collapsed")

# A short, independently stored manifest per template request and stream. These
# hashes cover every ordinal, its payload and time before the writer shifts it.
core = {"points":"name,unit,labels,bounds,no_value", "logs":"severity_number,severity_text,event_name,attrs['route']",
        "spans":"name,kind,status_code,duration_ns"}
ch("CREATE TABLE volume.expected (sig String,lane UInt16,idx UInt32,source UInt64,stream UInt64,n UInt32,"
   "payload UInt64,lo UInt64,hi UInt64) ENGINE=MergeTree ORDER BY (sig,lane,idx)")
for sig,lane,name,sender,selected in lanes:
    time = SIGNALS[sig][0]
    key = "stream_id" if sig=="points" else "source_id"
    ch(f"""INSERT INTO volume.expected SELECT '{sig}',{lane},idx,own_source,own_stream,count(),
      groupBitXor(cityHash64(ordinal,{time},{core[sig]})),min({time}),max({time})
      FROM volume.hour_{sig} p INNER JOIN
        (SELECT old_k,idx FROM volume.seed WHERE signal='{sig}' AND lane={lane}) req ON req.old_k=p.k
      INNER JOIN (SELECT * FROM volume.identities WHERE signal='{sig}' AND lane={lane}) ids ON ids.old_stream=p.{key}
      GROUP BY idx,own_source,own_stream""")

project=json.loads((Path(os.environ["VOLUME_WORK"])/"project.json").read_text())
settings={s["kind"]:s["fields"] for s in project.get("enrichers",[])}
if settings!={"geo":["attr.client_ip","attr.client.address"],"user-agent":["attr.user_agent","attr.user_agent.original"]}:
    sys.exit("the recording's enrichment settings differ from the fixture oracle")
tallies={}
for sig,lane,name,sender,chosen in lanes:
    if sig=="points":
        continue
    counts=rows(ch(f"""SELECT idx,count(),countIf(attrs['client_ip']!='' OR attrs['client.address']!=''),
      countIf(attrs['user_agent']!='' OR attrs['user_agent.original']!='') FROM volume.hour_{sig}
      INNER JOIN (SELECT idx,old_k FROM volume.seed WHERE signal='{sig}' AND lane={lane}) req ON req.old_k=k GROUP BY idx"""))
    for idx,n,geo,agent in counts:
        if int(agent):
            sys.exit("the fixture needs a user-agent classifier for this input")
        tallies[(sig,lane,int(idx))]=[("geo","no_field",int(n)-int(geo)),("geo","no_database",int(geo)),("user-agent","no_field",int(n))]

# Each offset includes a lookbehind hour before the scored window. The old hour
# and all of its documents remain at their original K. Keep one gap between them.
first = end + HOUR
last = first + hours*HOUR
k0 = int(pg("SELECT next_k FROM log_position WHERE tenant='default'"))
initial_k = k0
batches = []

for h in range(hours+1):
    for sig,lane,name,sender,chosen in lanes:
        q = h*len(chosen)
        shift = (h+2)*HOUR
        batches.append(dict(h=h,sig=sig,lane=lane,name=name,sender=sender,seq0=q,k0=k0,shift=shift,n=len(chosen)))
        k0 += len(chosen)
# h=0 starts at start+2h=end+1h (lookbehind).
first += HOUR
last += HOUR
save("frame.json", dict(start=first,end=last,initial_k=initial_k,app_k=k0-1,hours=hours))
save("batches.json",batches)
ch("CREATE TABLE volume.batches (h UInt16,sig String,lane UInt16,name String,sender String,seq0 UInt64,k0 UInt64,shift UInt64,n UInt64) ENGINE=Memory")
ch("INSERT INTO volume.batches FORMAT JSONEachRow\n"+"\n".join(map(json.dumps,batches)))
print(f"Reference load profile: 50,815,606 points, 2,137,140 lines, 299,593 spans/day. "
      f"3,625 whole exports in 1.38 h across all signals (~{REFERENCE_EXPORTS_PER_DAY:,.0f}/day). "
      "Per-signal export and source cardinalities below describe orchard.",flush=True)
print("signal   rows    requests   streams   sources (scored window, excluding lookbehind)",flush=True)
day_requests=0
for line in rows(ch("""SELECT sig,sum(n)*{hours:UInt16},uniqExact((lane,idx))*{hours:UInt16},uniqExact((lane,stream)),uniqExact((lane,source))
                     FROM volume.expected GROUP BY sig ORDER BY sig""", hours=hours)):
    sig,n,req,streams,sources=line
    target=SIGNALS[sig][2]*replicas/divisor
    if abs(int(n)-target)>0.02*target or min(map(int,(req,streams,sources)))<1:
        sys.exit(f"{sig} is outside the whole-request calibration tolerance of two percent")
    day_requests+=int(req)
    print(*line,flush=True)
print(f"{day_requests:,} orchard requests/day, {day_requests/(REFERENCE_EXPORTS_PER_DAY*replicas/divisor):.2f}x the reference export count at this profile's rate",flush=True)

# Reservation and intent commit together. Each OTLP intent has exactly one K,
# one sequence and the expected row count of that request, in the listener's schema.
# COPY keeps even the full day's intents out of the shell's argument list.
for h in range(hours+1):
    batch = [b for b in batches if b["h"]==h]
    init = ["BEGIN; SELECT next_k FROM log_position WHERE tenant='default' FOR UPDATE;",
            "CREATE TEMP TABLE intents (LIKE insert_journal INCLUDING DEFAULTS) ON COMMIT DROP;",
            "COPY intents (tenant,query_id,stream,producer,epoch,first_seq,last_seq,first_k,last_k,expected_rows) FROM STDIN;"]
    for b,(_,_,_,_,chosen) in zip(batch,lanes):
        for i,(_,n) in enumerate(chosen):
            k,q = b['k0']+i,b['seq0']+i
            init.append(f"default\tvolume-{k}\tapp_{b['sig']}\t{b['sender']}\t{b['sender']}\t{q}\t{q}\t{k}\t{k}\t{n}")
    init.extend([r"\.", "INSERT INTO insert_journal SELECT * FROM intents;",
      "INSERT INTO app_seq (tenant,sender,stream,next_seq) SELECT tenant,producer,stream,max(last_seq)+1 FROM intents GROUP BY tenant,producer,stream "
      "ON CONFLICT (tenant,sender,stream) DO UPDATE SET next_seq=excluded.next_seq;",
      "UPDATE log_position SET next_k=(SELECT max(last_k)+1 FROM intents) WHERE tenant='default'; COMMIT;"])
    pending=["COPY enrich_pending (tenant,query_id,kind,outcome,n) FROM STDIN;"]
    for b in batch:
        for i in range(b["n"]):
            for kind,outcome,n in tallies.get((b["sig"],b["lane"],i),[]):
                if n:
                    pending.append(f"default\tvolume-{b['k0']+i}\t{kind}\t{outcome}\t{n}")
    # The receipt's intent and its outcomes are reserved in the same transaction.
    init[-1]=init[-1].replace("COMMIT;","")
    init.extend([*pending,r"\.","COMMIT;"])
    reserved = pg("\n".join(init))
    if int(reserved)!=batch[0]['k0']:
        sys.exit("another writer changed the reserved positions")
    for b in batch:
        sig=b["sig"]
        time=SIGNALS[sig][0]
        table="app_"+sig
        # Keep the real sort order, indexes and projections on every inserted part.
        # One lane at a time bounds construction memory independently of profile.
        select = copy_sql[sig]
        stage="volume.stage_"+sig
        if h==0 and b["lane"]==0:
            ch(f"CREATE TABLE {stage} AS default.{table}")
            ch(f"SYSTEM STOP MERGES {stage}")
        # ATTACH is the only publication step. A failed INSERT SELECT may have
        # written some blocks, so retry a smaller set in an empty stage.
        width=b["n"]
        for attempt in range(6):
            try:
                for offset in range(0,b["n"],width):
                    part=select+f" WHERE idx>={offset} AND idx<{offset+width}"
                    ch(f"INSERT INTO {stage} "+move+part+
                       " SETTINGS max_threads=1,max_insert_threads=1,max_block_size=8192,"
                       "min_insert_block_size_rows=0,min_insert_block_size_bytes=8388608,prefer_column_name_to_alias=1",cycle=h%12,**b)
                break
            except RuntimeError as err:
                if "MEMORY_LIMIT_EXCEEDED" not in str(err) or attempt==5:
                    raise
                ch(f"TRUNCATE TABLE {stage}")
                width=max(1,width//2)
                print(f"{sig} hour {h} lane {b['lane']}: construction memory refusal, retry in groups of {width} whole requests",flush=True)
                sleep(attempt+1)
        # Compare streams and source pairs within requests, including ordinal-to-payload
        # fingerprints. A loss and a double in different requests cannot cancel.
        stream = "stream_id" if sig=="points" else "source_id"
        mismatch = ch(f"""SELECT count() FROM (
          SELECT idx,source,stream,n,payload FROM volume.expected WHERE sig={{sig:String}} AND lane={{lane:UInt16}}
          EXCEPT ALL
          SELECT toUInt32(k-{{k0:UInt64}}),source_id,{stream},toUInt32(count()),
            groupBitXor(cityHash64(ordinal,{time}-{{shift:UInt64}},{core[sig]}))
          FROM {stage} WHERE tenant='default' AND producer={{sender:String}} AND epoch=producer
            AND k BETWEEN {{k0:UInt64}} AND {{k0:UInt64}}+{{n:UInt64}}-1 AND seq={{seq0:UInt64}}+k-{{k0:UInt64}}
          GROUP BY k,source_id,{stream}) SETTINGS max_threads=1""",**b)
        actual = int(ch(f"SELECT count() FROM {stage}"))
        invalid = int(ch(f"SELECT count() FROM (SELECT k FROM {stage} GROUP BY k "
                         "HAVING min(ordinal)!=0 OR max(ordinal)+1!=count() OR uniqExact(ordinal)!=count())"))
        expected = int(ch("SELECT sum(rows) FROM volume.seed WHERE signal={sig:String} AND lane={lane:UInt16}",**b))
        if int(mismatch) or invalid or actual!=expected:
            sys.exit(f"{sig} hour {h}, lane {b['lane']}: {mismatch} manifest groups differ, {actual}/{expected} rows")
        if views:
            # ATTACH bypasses insert-triggered destination tables. Let the
            # serving schema populate any such rollups before measuring them.
            ch(f"INSERT INTO default.{table} SELECT * FROM {stage} SETTINGS max_threads=1")
        else:
            ch(f"ALTER TABLE default.{table} ATTACH PARTITION tuple() FROM {stage}")
        ch(f"TRUNCATE TABLE {stage}")
    # Leave the last complete request open for actual startup recovery.
    last_k=batch[-1]['k0']+batch[-1]['n']-1
    ack_to=last_k-int(h==hours)
    pg(f"""BEGIN;
      SELECT infr_note_range(tenant,producer,epoch,stream,lower(r),upper(r)-1)
        FROM (SELECT tenant,producer,epoch,stream,range_agg(int8range(first_seq,last_seq,'[]')) AS ranges
              FROM insert_journal WHERE tenant='default' AND last_k<={ack_to} GROUP BY tenant,producer,epoch,stream) AS stored,
             LATERAL unnest(ranges) AS r;
      INSERT INTO enrich_count SELECT p.tenant,p.kind,p.outcome,sum(p.n) FROM enrich_pending p
        JOIN insert_journal j USING (tenant,query_id) WHERE j.last_k<={ack_to} GROUP BY p.tenant,p.kind,p.outcome
        ON CONFLICT (tenant,kind,outcome) DO UPDATE SET n=enrich_count.n+excluded.n;
      DELETE FROM enrich_pending WHERE query_id IN (SELECT query_id FROM insert_journal WHERE last_k<={ack_to});
      DELETE FROM insert_journal WHERE tenant='default' AND last_k<={ack_to};
      UPDATE log_position SET acked_k={ack_to},published_k={ack_to} WHERE tenant='default'; COMMIT;""")
    print(f"validated {'lookbehind' if h==0 else 'hour '+str(h)}", flush=True)

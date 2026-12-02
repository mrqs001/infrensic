"""Write real wire digests for the bulk requests and optionally pair their bytes with Victoria."""
from contextlib import ExitStack
from pathlib import Path
import json
import os
import shutil
import subprocess
import sys
import time
from urllib.request import Request,urlopen
from urllib.error import HTTPError
from urllib.parse import urlencode
from manifest import whole_row,check_one_changed
from db import OUT,ch,pg,save,rows,WIRE_COLUMNS

full=sys.argv[1]=="full"
bin=Path(os.environ["CARGO_TARGET_DIR"])/"release/infr-lab"
frame=json.loads((OUT/"frame.json").read_text())
batches=json.loads((OUT/"batches.json").read_text())
work=Path(os.environ["VOLUME_WORK"])
stores={
    "points":("metrics","v1.155.0",8428,19428,"opentelemetry/v1/metrics"),
    "logs":("logs","v1.53.0",9428,19429,"insert/opentelemetry/v1/logs"),
    "spans":("traces","v0.12.1",10428,19430,"insert/opentelemetry/v1/traces")}
def run(*cmd,**options):
    return subprocess.run(cmd,check=True,**options)
def ready(port):
    for _ in range(100):
        try:
            with urlopen(f"http://127.0.0.1:{port}/health",timeout=1) as answer:
                if answer.status==200: return
        except OSError:
            pass
        time.sleep(.1)
    raise RuntimeError("the paired Victoria backend did not become ready")

def footprint(directory,allow_empty=False):
    files={}
    for p in directory.rglob("*"):
        if p.is_file():
            s=p.stat()
            files[s.st_dev,s.st_ino]=(s.st_size,s.st_blocks*512)
    if not files and not allow_empty: raise ValueError("the paired store has no readable files")
    return tuple(sum(s[i] for s in files.values()) for i in (0,1))

def metrics(port):
    with urlopen(f"http://127.0.0.1:{port}/metrics",timeout=10) as response:
        return [line.decode().strip() for line in response if not line.startswith(b"#")]

def count(lines,prefix):
    return sum(int(float(line.rsplit(" ",1)[1])) for line in lines if line.startswith(prefix))

def export(batch,receiver,fp):
    sig=batch["sig"]
    sql=f"""SELECT k,received_ns,resource,{WIRE_COLUMNS[sig]},ordinal FROM app_{sig} AS actual
      PREWHERE k BETWEEN {batch['k0']} AND {batch['k0']+batch['n']-1}
      WHERE throwIf(NOT ({whole_row(sig)}),'made ordinal differs from its input manifest')=0
      ORDER BY k,ordinal SETTINGS prefer_column_name_to_alias=1, max_threads=1,max_block_size=4096,max_bytes_before_external_sort=33554432,
      output_format_json_quote_64bit_integers=0 FORMAT JSONCompactEachRow"""
    params={**batch,"cycle":batch["h"]%12}
    # Wait for the entire DB query before delivering bytes to the paired store.
    # A memory refusal while parts merge can then be retried without duplicates.
    opts={"param_"+k:v for k,v in params.items()}
    url=os.environ["INFR_CLICKHOUSE_URL"]+"/?"+urlencode({**opts,"wait_end_of_query":1})
    req=Request(url,data=sql.encode(),headers={
        "X-ClickHouse-User":"default","X-ClickHouse-Key":os.environ["INFR_CLICKHOUSE_PASSWORD"]})
    command=[bin,"volume-wire","--signal",sig]
    if batch["h"]==frame["hours"] and batch["lane"]==0:
        command+=["--sample",work/(sig+".sample")]
    if receiver: command+=["--receiver",receiver]
    for attempt in range(4):
        try:
            data=urlopen(req,timeout=240)
            break
        except HTTPError as err:
            detail=err.read().decode(errors="replace")
            with (OUT/"fixture-errors.log").open("a") as log: log.write(detail+"\n")
            if "MEMORY_LIMIT_EXCEEDED" not in detail or attempt==3:
                raise ValueError(f"{sig} manifest query failed (HTTP {err.code}); see fixture-errors.log") from None
            print(f"{sig} manifest read retried after a memory refusal",flush=True)
            time.sleep(attempt+1)
    with data, subprocess.Popen(command,stdin=subprocess.PIPE,stdout=fp) as proc:
        try:
            shutil.copyfileobj(data,proc.stdin,1024*1024)
        finally:
            proc.stdin.close()
        if proc.wait(): raise RuntimeError(f"{sig} wire export failed")

with ExitStack() as cleanup:
    dirs={}
    empty={}
    for sig,(service,version,inside,outside,path) in stores.items():
        if not full: break
        directory=OUT/("victoria-"+service)
        directory.mkdir()
        name="infr-volume-victoria-"+service
        options=["-retentionPeriod=7d","-storageDataPath=/data"]
        if sig=="points": options+=["-opentelemetry.usePrometheusNaming=true"]
        if sig=="spans": options+=["-servicegraph.enableTask=true"]
        run("docker","run","-d","--name",name,"--user",f"{os.getuid()}:{os.getgid()}",
            "--cpus","2","-v",f"{directory}:/data","-p",f"127.0.0.1:{outside}:{inside}",
            f"victoriametrics/victoria-{service}:{version}",*options,stdout=subprocess.DEVNULL)
        cleanup.callback(subprocess.run,["docker","rm","-f",name],stdout=subprocess.DEVNULL)
        ready(outside)
        run("docker","stop",name,stdout=subprocess.DEVNULL)
        empty[sig]=footprint(directory,allow_empty=True)
        run("docker","start",name,stdout=subprocess.DEVNULL)
        ready(outside)
        dirs[sig]=(directory,name)
    # Finish every digest and the recovery test even when the paired backend
    # refuses input. A missing pair makes the full disk check fail closed.
    expected={(sig,int(lane),int(i)):int(n) for sig,lane,i,n in rows(ch("SELECT signal,lane,idx,rows FROM volume.seed"))}
    for sig in stores:
        check_one_changed(next(b for b in batches if b["sig"]==sig))
    print("Each signal detected one changed payload at the same K, ordinal and source",flush=True)
    failed=set()
    total=0
    scopes={(sender,stream):int(key) for sender,stream,key in rows(pg("SELECT sender,stream,receipt_scope FROM app_seq WHERE tenant='default'"))}
    for batch in batches:
        sig=batch["sig"]
        path=work/"wire.tsv"
        endpoint=f"http://127.0.0.1:{stores[sig][3]}/{stores[sig][4]}" if full else None
        if endpoint and sig not in failed:
            try:
                with path.open("w") as fp: export(batch,endpoint,fp)
            except (RuntimeError,BrokenPipeError) as err:
                print(f"Victoria {sig} did not take the full corpus: {err}",flush=True)
                failed.add(sig)
        if not endpoint or sig in failed:
            with path.open("w") as fp: export(batch,None,fp)
        records=[]
        for i,line in enumerate(path.read_text().splitlines()):
            k,received,n,digest=line.split("\t")
            if int(k)!=batch["k0"]+i or int(n)!=expected.get((sig,batch["lane"],i)):
                raise ValueError("wire request identity or row count differs from its input manifest")
            records.append(f"{scopes[batch['sender'],'app_'+sig]}\t\\\\x00{digest}\t{batch['seq0']+i}\t{received}")
        if len(records)!=batch["n"]: raise ValueError("wire manifest is short")
        pg("COPY app_receipt (receipt_scope,digest,seq,at_ns) FROM STDIN;\n"+"\n".join(records)+"\n\\.\n")
        total+=len(records)
        if batch["sig"]==batches[-1]["sig"] and batch["lane"]==batches[-1]["lane"] and batch["h"]%4==0:
            print(f"wire hour {batch['h']}, {total} request digests",flush=True)
    expired=pg("WITH old AS (DELETE FROM app_receipt WHERE at_ns<=(SELECT max(at_ns) FROM app_receipt)-86400000000000 RETURNING 1) SELECT count(*) FROM old")
    print(f"{expired} receipt entries older than the production 24-hour horizon pruned")
    size={}
    allocated={}
    kept={}
    for sig,(directory,name) in dirs.items():
        prefix={"points":"vm","logs":"vl","spans":"vt"}[sig]
        port=stores[sig][3]
        live=metrics(port)
        dropped=count(live,prefix+"_rows_"+("ignored" if sig=="points" else "dropped")+"_total{")
        # Histograms expand into Victoria samples. Count logical lines and spans
        # after reopening the gracefully closed files.
        input_rows=sum(n for (s,_,_),n in expected.items() if s==sig)*(frame["hours"]+1)
        wanted=count(live,'vm_protoparser_rows_read_total{type="opentelemetry"}') if sig=="points" else input_rows
        run("docker","stop",name,stdout=subprocess.DEVNULL)
        length,blocks=[n-base for n,base in zip(footprint(directory),empty[sig])]
        run("docker","start",name,stdout=subprocess.DEVNULL)
        ready(port)
        durable=count(metrics(port),('vm_rows{type="storage/' if sig=="points" else prefix+'_storage_rows{type="storage/'))
        visible=durable
        if sig!="points":
            # VictoriaTraces also stores search-index rows. Its span count comes
            # from the LogsQL filter used for the storage comparison.
            q=("span_id:*" if sig=="spans" else "*")+" | stats count() n"
            with urlopen(f"http://127.0.0.1:{port}/select/logsql/query?"+urlencode({"query":q}),timeout=120) as answer:
                visible=int(json.load(answer)["n"])
        kept[sig]=dict(input_rows=input_rows,expected=wanted,physical=durable,visible=visible,dropped=dropped)
        print(f"Victoria {sig} input / expected / reopened visible / physical / dropped: {input_rows}/{wanted}/{visible}/{durable}/{dropped}",flush=True)
        if sig not in failed and wanted>=input_rows>0 and wanted==visible and not dropped:
            size[sig]=length
            allocated[sig]=blocks
    pair=size or ("no signal passed the full paired check" if full else "not measured on reduced profile")
    print(f"{total} real request digests stored; paired Victoria incremental closed-file bytes {pair}")
    save("wire.json",dict(requests=total,victoria=size,allocated_victoria=allocated,empty_victoria=empty,kept=kept))

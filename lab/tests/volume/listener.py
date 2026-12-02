"""Reconcile the due schedule, OTLP acknowledgements, receipts and published identities."""
import gzip
import struct
import json
import os
from pathlib import Path
import resource
import re
import subprocess
import sys
from db import api,ch,pg,rows,save,OUT,SIGNALS
from listener_verdict import DRAIN_MS, MAX_LAG_MS, P95_LAG_MS, failures

lab,state,clock=sys.argv[1:]
work=Path(os.environ["VOLUME_WORK"])
# These are the checked-in rehearsal collector frames, before enrichment.
# Decode compression during preparation and let the sender move the native
# protobuf timestamps, including summary, log observation and span event clocks.
capture=Path(__file__).resolve().parents[3]/"lab/fixtures/app/capture"
index=work/"exports.jsonl"
with index.open("w") as manifest:
    count=0
    for segment in sorted(capture.glob("*.cap")):
        with segment.open("rb") as stream:
            while length:=stream.read(4):
                header=json.loads(stream.read(struct.unpack("<I",length)[0]))
                size=struct.unpack("<Q",stream.read(8))[0]
                body=stream.read(size)
                if len(body)!=size or len(stream.read(8))!=8:
                    raise ValueError("the checked-in capture ends in a partial request")
                path=work/f"export-{count}.pb"
                path.write_bytes(gzip.decompress(body) if header["encoding"]=="gzip" else body)
                manifest.write(json.dumps(dict(path=header["path"],received_ns=header["received_ns"],file=str(path)))+"\n")
                count+=1
args=["--capture",str(index)]

def trial(name,rate,seconds,workers):
    sender_name="volume-"+name
    token=work/(sender_name+".token")
    with token.open("w") as fp:
        subprocess.run([os.environ["VOLUME_SERVER"],"ingest-token","--name",sender_name,"--project","orchard",
              "--scope","cluster:lab"],stdout=fp,check=True)
    sender=pg(f"SELECT sender FROM ingest_token WHERE name='{sender_name}' AND NOT revoked")
    def cpu():
        r=resource.getrusage(resource.RUSAGE_CHILDREN)
        return r.ru_utime+r.ru_stime
    initial_cpu=cpu()
    log=OUT/(name+".json")
    subprocess.run([lab,"volume-send","--otlp","https://127.0.0.1:4319","--ca",str(work/"data/ca.pem"),
        "--token-file",str(token),"--at-ns",str(int(clock)*10**9),"--gzip","--rate",str(rate),
        "--seconds",str(seconds),"--drain-ms",str(DRAIN_MS),"--workers",str(workers),"--out",str(log),*args],stdout=subprocess.DEVNULL,check=True)
    sender_cpu=cpu()-initial_cpu
    summary=json.loads(log.read_text())
    pk,unpublished,open_intents=map(int,pg("""SELECT published_k,next_k-1-published_k,
         (SELECT count(*) FROM insert_journal) FROM log_position WHERE tenant='default'""").split("\t"))
    receipts={(s,d):int(seq) for s,d,seq in rows(pg(f"SELECT stream,encode(substring(digest FROM 2),'hex'),seq FROM app_receipt JOIN app_seq USING (receipt_scope) WHERE tenant='default' AND sender='{sender}' AND get_byte(digest,0)=0"))}
    ack={(r["path"],r["digest"]):r["rows"] for r in summary["receipts"]}
    expected={}
    for sig,(_,signal,_,_) in SIGNALS.items():
        for (path,d),n in ack.items():
            if path=="/v1/"+signal and ("app_"+sig,d) in receipts:
                expected[(sig,receipts["app_"+sig,d])]=n
    actual={}
    source_counts={}
    source_signals={}
    stored=0
    raw_parts={}
    for sig,(time,signal,_,_) in SIGNALS.items():
        where=f"tenant='default' AND producer='{sender}' AND epoch=producer"
        stored+=int(ch(f"SELECT count() FROM app_{sig} WHERE {where}"))
        cut=f"{where} AND k<={pk} AND k NOT IN (SELECT k FROM volume.voids)"
        for seq,n,nords,attempts,low,high in rows(ch(f"""SELECT seq,count(),uniqExact(ordinal),uniqExact(k),min(ordinal),max(ordinal)
              FROM app_{sig} WHERE {cut} GROUP BY seq""")):
            actual[(sig,int(seq))]=int(n) if (n==nords and attempts=="1" and low=="0" and int(high)+1==int(n)) else -1
        for source,n in rows(ch(f"SELECT source_id,count() FROM app_{sig} WHERE {cut} GROUP BY source_id")):
            source_counts[source]=source_counts.get(source,0)+int(n)
            source_signals.setdefault(source,set()).add(signal)
        raw_parts[sig]=ch(f"SELECT quantilesExact(0.5,0.95)(rows),quantilesExact(0.5,0.95)(marks) FROM system.parts WHERE active AND database='default' AND table='app_{sig}' AND name IN (SELECT DISTINCT _part FROM app_{sig} WHERE {where})")
    # An unscoped source read uses the server's actual first-copy/void and retention rules.
    # Use a narrow window at the fixture clock so the unrelated day cannot exhaust its work bound.
    a=api(f"/v1/app/sources?from={(int(clock)-3600)*10**9}&to={(int(clock)+seconds+3600)*10**9}&k={pk}")
    visible={s["source"]["source_id"]:s["source"]["rows"] for s in a["sources"] if s["source"]["sender_id"]==sender}
    signals={s["source"]["source_id"]:set(s["source"]["signals"]) for s in a["sources"] if s["source"]["sender_id"]==sender}
    no_void=int(pg(f"SELECT count(*) FROM void_range WHERE first_k>{json.loads((OUT/'frame.json').read_text())['k']}"))==0
    due=summary["rows_due"]
    identities_match=(len(ack)==len(receipts)==len(expected)==summary["requests_begun"] and expected==actual
                      and visible==source_counts and signals==source_signals)
    summary.update(stored=stored,visible=sum(visible.values()),unpublished=unpublished,journal=open_intents,
      identities_match=identities_match,no_void=no_void,
      matched_requests=sum(expected.get(i)==n for i,n in actual.items()),sender_cpu_s=round(sender_cpu,2),request_parts=raw_parts)
    why=failures(summary)
    summary.update(whole=not why,failures=why)
    save(name+".json",summary)
    print(f"{name}: {rate}/s offered for {seconds}s, gzip, {workers} workers, achieved {summary['held_rows_per_s']}/s; due / sent / taken / stored / visible "
      f"{due}/{summary['rows_sent']}/{summary['rows_taken']}/{stored}/{summary['visible']}; matched {summary['matched_requests']}/{summary['requests_due']} requests; "
      f"dispatch lag p95 / max {summary['lag_ms']['p95']}/{summary['lag_ms']['max']} ms (limits < {P95_LAG_MS}/{MAX_LAG_MS} ms); "
      f"backlog at close {summary['backlog_requests']} requests (limit 1), last answer {summary['last_answer_ms']} ms (deadline {seconds*1000+DRAIN_MS} ms), "
      f"peak due-unsent {summary['peak_due_unsent']}, post-window takes {summary['taken_after_window']}, refused rows {summary['rows_rejected']}, unanswered {summary['rows_unanswered']}, statuses {summary['statuses']}, unpublished {unpublished}, open intents {open_intents}; sender CPU including prep {sender_cpu:.1f}s")
    print("10s intervals (due/begun/taken):"," ".join(f"{i['due']}/{i['begun']}/{i['taken']}" for i in summary["intervals"]))
    print("request-ingest active part rows/marks p50,p95:",raw_parts)
    for words,n in summary["words"].items():
        print(f"listener {n} x {words}")
        if re.search(r"DB::Exception|Code: \d|SQLSTATE|db error",words,re.I):
            raise ValueError("the listener exposed database error text")
        if words.startswith(("429:", "503:")) and "Retry-After absent" in words:
            raise ValueError("listener refusal omitted Retry-After")
    verdict="not met: "+". ".join(why) if why else "met: all due rows reconciled within the lag, backlog and drain limits"
    print(f"{rate} rows/s offered and held: {verdict}")
    return not why

held=trial("ingest",2600,120,10)
# Saturation is a separate diagnostic. The reference load uses two gzip consumers.
trial("saturation",7800,20,2)
sys.exit(0 if held else 1)

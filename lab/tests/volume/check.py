"""Compare what the API served with the input manifest, preserving integer nanoseconds."""
import json
import os
from pathlib import Path
import sys
from urllib.parse import urlencode
from db import api,ch,pg,rows,save,OUT,HOUR,SIGNALS

work=Path(os.environ["VOLUME_WORK"])
def load(path): return json.loads(path.read_text())
cmd,*args=sys.argv[1:]
if cmd=="held":
    verify=load(work/"verify-held.json")
    ids=sorted(load(work/"want.json")["panels"])
    if not verify["ok"] or sorted(p["id"] for p in verify["panels"])!=ids:
        sys.exit("the verifier did not answer all twelve original panels")
    paths={q["request"] for panel in verify["panels"] for q in panel["queries"] if q.get("request")}
    if not paths:
        sys.exit("no held API requests")
    def normalized(v):
        if isinstance(v,dict):
            return {k:normalized(x) for k,x in v.items() if k not in ("examined_rows","took_ms","read_ms","available_from")}
        return [normalized(x) for x in v] if isinstance(v,list) else v
    w=verify["window"]
    # Read the held hour's other public app routes as well as its landing.
    # An edge window uses raw rows or a finer projection than the whole hour.
    for lo,hi in [(w["from"],w["to"]),(w["from"]+15_000_000_000,w["from"]+90_000_000_000)]:
        for scope in ("","&project=orchard&project_version=1&part=backend"):
            q=f"?from={lo}&to={hi}&k={w['k']}"+scope
            for route,extra in [("sources",""),("metrics",""),("metrics/values","&metric=orchard_http_server_requests_total&label=route"),
              ("logs","&limit=10"),("logs/stats","&agg=count&by=attr.route"),("logs/values","&field=attr.route"),("traces","&limit=10")]:
                paths.add("/v1/app/"+route+q+extra)
    if args[0]=="after": paths=set(load(OUT/"held-before.json"))
    answers={p:normalized(api(p)) for p in sorted(paths)}
    # Keep the actual normalized answers outside git for a byte comparison.
    save("held-"+args[0]+".json",answers)
    if args[0]=="after" and answers!=load(OUT/"held-before.json"):
        sys.exit("the API changed on the held hour: "+", ".join(p for p in answers if answers[p]!=load(OUT/"held-before.json").get(p)))
    print(f"{len(answers)} exact held answers {args[0]}")
    sys.exit()
f=load(OUT/"frame.json")
start,end,k=f["start"],f["end"],f["k"]
params=dict(k=k)
if cmd=="recovery":
    if pg("SELECT count(*) FROM insert_journal")!="0" or int(pg("SELECT published_k FROM log_position WHERE tenant='default'"))!=k:
        sys.exit("startup did not close the final request and publish the day")
    if int(pg(f"SELECT count(*) FROM void_range WHERE last_k>={f['initial_k']}")):
        sys.exit("startup voided a whole made request")
    baseline="SELECT kind,outcome,n FROM enrich_count WHERE tenant='default'"
    counts={(kind,outcome):int(n) for kind,outcome,n in rows(pg(baseline,"infrensic"))}
    for sig in ["logs","spans"]:
        n,with_ip=map(int,ch(f"""SELECT count(),countIf(attrs['client_ip']!='' OR attrs['client.address']!='')
           FROM volume.hour_{sig} AS src INNER JOIN volume.seed AS b ON b.old_k=src.k WHERE b.signal='{sig}'""").split("\t"))
        for kind,outcome,each in [("geo","no_field",n-with_ip),("geo","no_database",with_ip),("user-agent","no_field",n)]:
            if each:
                counts[kind,outcome]=counts.get((kind,outcome),0)+each*(f["hours"]+1)
    got={(kind,outcome):int(n) for kind,outcome,n in rows(pg(baseline))}
    user_agent={o:n for (kind,o),n in counts.items() if kind=="user-agent"}
    if got!=counts or api("/v1/enrichers")["user_agent"]["rows"]!=user_agent:
        sys.exit("published enrichment counts differ from the selected request manifest")
    now=api("/v1/now?project=orchard")
    newest=max(f["scans"].values())
    expected_v=min(v for v in f["scans"].values() if newest-v<=75_000_000_000)
    if now["v"]!=expected_v or now["hosts_last_scan_ns"]!=newest or now["basis"]!="hosts" or now["k"]!=k or abs(now["v"]-end)>75_000_000_000:
        sys.exit(f"fixture clock mismatch: {now['basis']}, V offset {(now['v']-end)/1e9}s, K {now['k']}/{k}")
    print(f"Listener recovery published K {k}; fixture V {now['v']}, {now['basis']} clock, {(now['v']-end)/1e9:.1f} s from frame end")
elif cmd=="sources":
    # Each fixture sender exports one signal. The public API coalesces signals of
    # a source, so keeping these pipelines distinct lets an exchange between
    # logs and traces be detected on that API as well as in the raw row check.
    held=load(work/"verify-held.json")["window"]
    query=urlencode({key:held[key] for key in ["from","to","k"]})
    original=api("/v1/app/sources?project=orchard&project_version=1&"+query)
    authority={(row["source"]["sender_id"],row["source"]["source_id"]):row.get("part") for row in original["sources"]}
    membership={}
    for sig in SIGNALS:
        key="stream_id" if sig=="points" else "source_id"
        for sender,own,origin,old in rows(ch(f"""SELECT DISTINCT b.sender,ids.own_source,src.producer,src.source_id
            FROM volume.hour_{sig} AS src JOIN volume.identities AS ids ON ids.old_stream=src.{key}
            JOIN volume.batches AS b ON b.sig=ids.signal AND b.lane=ids.lane
            WHERE ids.signal='{sig}' AND b.h=1""")):
            membership[sender,own]=authority[origin,old]
    def compare(h,cut,scoped):
        begin=start+(h-1)*HOUR
        expect={}
        for sender,source,sig,n,lo,hi in rows(ch("""SELECT b.sender,e.source,e.sig,sum(e.n),min(e.lo+b.shift),max(e.hi+b.shift)
           FROM volume.expected e INNER JOIN volume.batches b ON b.sig=e.sig AND b.lane=e.lane
           WHERE b.h={h:UInt16} AND e.idx+b.k0<={cut:UInt64} GROUP BY b.sender,e.source,e.sig""",h=h,cut=cut)):
            expect[(sender,source)]=([SIGNALS[sig][1]],int(n),int(lo),int(hi))
        q=urlencode({"from":begin,"to":begin+HOUR-1,"k":cut})
        a=api("/v1/app/sources?"+q+("&project=orchard&project_version=1" if scoped else ""))
        got={}
        for row in a["sources"]:
            s=row["source"]; key=(s["sender_id"],s["source_id"])
            if key in got: raise ValueError("server repeated a source identity")
            if scoped and (key not in membership or row.get("part")!=membership[key]):
                raise ValueError(f"hour {h}: source {key} expected {membership.get(key)}, got {row.get('part')}: {row.get('tie')}")
            got[key]=(s["signals"],s["rows"],s["first_ns"],s["last_ns"])
        if got!=expect:
            changed=sum(got.get(key)!=expect.get(key) for key in got.keys()|expect.keys())
            raise ValueError(f"hour {h}, K {cut}: {changed} source/signal identities, row counts or bounds differ")
        if scoped and not any(row.get("part")=="backend" for row in a["sources"]):
            raise ValueError(f"hour {h}: no source placed in backend")
    first=load(OUT/"batches.json")[0]
    windows=[(0,first["k0"]+first["n"]//2,False)]
    windows.extend((h,k,scoped) for scoped in [False,True] for h in range(1,f["hours"]+1))
    failures=[]
    for h,cut,scoped in windows:
        try:
            compare(h,cut,scoped)
        except ValueError as error:
            failures.append(f"hour {h}, scoped={scoped}, K {cut}: {error}")
    gap=urlencode(dict(project="orchard",project_version=1,part="backend",k=f["app_k"],
        **{"from":start,"to":start+120_000_000_000},step_s=120,name="orchard_http_server_request_duration_seconds",
        fn="quantile",q=0.95,window_s=120))
    answer=api("/v1/app/series?"+gap)
    if answer["series"] or not any("map" in r["why"] for r in answer["refused"]):
        failures.append("the same workload before the map's K needs to explain missing agent evidence")
    if failures:
        sys.exit("\n".join(failures))
    print("Matched request manifest to API source/signal identities in every hour, at intermediate K and all scoped hours.")
elif cmd=="labels":
    print(ch("""SELECT DISTINCT name,labels['route'] AS route,labels['status_code'] AS status_code,
              labels['service'] AS service FROM volume.hour_points WHERE name IN
              ('orchard_http_server_requests_total','orchard_http_server_request_duration_seconds') FORMAT JSONEachRow"""))
elif cmd=="log-groups":
    print(ch("""SELECT DISTINCT service,attrs['route'] AS route,attrs['event_name'] AS event_name,
              attrs['geo.country.iso_code'] AS country FROM volume.hour_logs FORMAT JSONEachRow"""))
elif cmd=="verify":
    a=load(OUT/"verify.json")
    ids=sorted(load(work/"want.json")["panels"])
    # The page must have issued every query needed for this exact document.
    # Different URL parameter order has identical public meaning.
    from urllib.parse import urlsplit,parse_qsl
    def identity(path,frame=None):
        u=urlsplit(path)
        return u.path,tuple(sorted((key,(frame or {}).get(key,value)) for key,value in parse_qsl(u.query)))
    required=[q["request"] for p in a["panels"] for q in p["queries"] if q.get("request")]
    coverage=bool(required)
    for trial in ("cold","reopen","following"):
        report=load(OUT/f"browser-{trial}.json")
        actual={identity(r["path"]) for r in report["replies"]}
        # The following board asks the same document at the new V and K.
        frame=report["frame"] if trial=="following" else None
        missing={identity(path,frame) for path in required}-actual
        if missing:
            print(f"{trial}: {len(missing)} verifier queries missing from the timed page")
            coverage=False
    print("Verifier exit",args[0],",",a["count"])
    for p in a["panels"]:
        if p["state"]!="answered":
            print(p["id"],p["state"],p["words"])
    w=a["window"]
    if not coverage or int(args[0]) or not a["ok"] or sorted(p["id"] for p in a["panels"])!=ids or not all(
        p["state"]=="answered" and (p["type"]!="living-drawing" or bool(p["figures"])) for p in a["panels"]) or [w["from"],w["to"],w["k"]]!=[start,end,k] or (
        a["project_version"]!=1 or a["version"]!=load(work/"dashboard.json")["version"]):
        sys.exit("verifier did not answer the exact landing and frame whole")
elif cmd=="questions":
    for scope in ["scoped","control"]:
        qs=[]
        def question(id,name,fn,by=None,reference=False,**extra):
            params={"from":end-6*HOUR,"to":end,"k":k,"step_s":120,"name":"orchard_http_server_"+name,
                    "fn":fn,"window_s":120,**extra}
            if by: params["by"]="label."+by
            if scope=="scoped":
                params.update(project="orchard",project_version=1,part="backend")
            filter_sql=""
            if reference:
                params["where"]=["label.service=orchard-api","label.route!~/healthz|/readyz"]
                filter_sql=" AND labels['service']='orchard-api' AND labels['route'] NOT IN ('/healthz','/readyz')"
            labels=ch("SELECT DISTINCT labels[{label:String}] FROM volume.hour_points WHERE name={name:String} AND mapContains(labels,{label:String})"+filter_sql+" ORDER BY 1",
                      label=by or "",name=params["name"]).splitlines()
            groups=[{"label."+by:l} for l in labels] if by else [{}]
            qs.append(dict(id=id,path="/v1/app/series?"+urlencode(params,doseq=True),groups=groups))
        for id,fn,by in [("rate","rate",None),("by-status","rate","status_code"),("by-route","rate","route"),("last-hour","increase",None)]:
            question(id,"requests_total",fn,by,window_s=3600 if id=="last-hour" else 120)
        for quantile in [50,95]:
            question("p"+str(quantile),"request_duration_seconds","quantile","route",q=quantile/100)
        question("reference-top12","requests_total","rate","route",reference=True,topk=12,window_s=135)
        for quantile in [50,95]:
            question("reference-p"+str(quantile),"request_duration_seconds","quantile",reference=True,q=quantile/100,window_s=135)
        save("questions-"+scope+".json",qs)
elif cmd=="six":
    scope,trial=args
    a=load(OUT/f"six-{scope}-{trial}.json")
    good=True
    for r in a["asked"]:
        print(f"{r['id']} {r['ms']} ms, HTTP {r['status']}, {r['series']} series",r['issues'],*r['words'])
        quantile=trial=="cold" and r["id"] in ("p50","p95","reference-p50","reference-p95")
        fast=r["ms"]<1000
        if quantile and not (r["whole"] and fast): print(r["id"],"missed the 1000 ms whole-answer target")
        good &= r["whole"] and not r["raw"] and (not quantile or fast or os.environ.get("VOLUME_PROFILE")=="reduced")
    sys.exit(0 if good and sorted(q["id"] for q in a["asked"])==sorted(q["id"] for q in load(OUT/f"questions-{scope}.json")) else 1)

"""Inject DB failures at the measured server's HTTP transport; disclose only public refusal fields."""
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
import json
import os
from pathlib import Path
import ssl
import re
import sys
import subprocess
from urllib.error import HTTPError
from urllib.request import Request,urlopen

work=Path(os.environ["VOLUME_WORK"])
mode=work/"fault"
faults={"rows":"Code: 158. DB::Exception: fixture row limit (TOO_MANY_ROWS)",
        "time":"Code: 159. DB::Exception: fixture deadline (TIMEOUT_EXCEEDED)",
        "memory":"Code: 241. DB::Exception: Query memory limit exceeded (MEMORY_LIMIT_EXCEEDED)",
        "availability":"Code: 210. DB::Exception: fixture unavailable (NETWORK_ERROR)"}
if sys.argv[1]=="proxy":
    upstream=os.environ["INFR_CLICKHOUSE_URL"]
    class Boundary(BaseHTTPRequestHandler):
        def log_message(self,*args):
            pass
        def do_POST(self):
            body=self.rfile.read(int(self.headers.get("Content-Length",0)))
            fault=mode.read_text().strip()
            summary=None
            if fault in faults:
                (work/"fault.seen").touch()
                status,data=500,faults[fault].encode()
            else:
                req=Request(upstream+self.path,data=body,headers={k:v for k,v in self.headers.items() if k.lower().startswith("x-clickhouse-") or k.lower()=="authorization"})
                try:
                    with urlopen(req,timeout=35) as answer:
                        status,data=answer.status,answer.read()
                        summary=answer.headers.get("X-ClickHouse-Summary")
                except HTTPError as err: status,data=err.code,err.read()
            self.send_response(status)
            if summary: self.send_header("X-ClickHouse-Summary",summary)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)
    server=ThreadingHTTPServer(("127.0.0.1",19125),Boundary)
    (work/"proxy.ready").touch()
    server.serve_forever()
else:
    frame=json.loads((Path(os.environ["VOLUME_OUT"])/"frame.json").read_text())
    token=Path(os.environ["INFR_TOKEN_FILE"]).read_text().strip()
    seen=work/"fault.seen"
    metric="orchard_http_server_requests_total"
    paths={"sources":"","logs":"","logs/stats":"&agg=count","logs/values":"&field=attr.route",
           "series":f"&name={metric}&fn=rate&window_s=120&step_s=120","traces":"",
           "traces/"+"1"*32:"","metrics":"","metrics/values":f"&metric={metric}&label=route"}
    problems=[]
    def check(route,fault,req,context=None):
        mode.write_text(fault)
        seen.unlink(missing_ok=True)
        try:
            with urlopen(req,context=context,timeout=35) as answer:
                status=answer.status
                why="unexpected success"
        except HTTPError as err:
            status=err.code
            body=err.read().decode()
            if context:
                why=body
                if status!=503 or not (err.headers.get("Retry-After") or "").isdigit():
                    problems.append(f"{route} must request a timed retry")
            else:
                try: why=json.loads(body)["error"]
                except (ValueError,KeyError): why="invalid public refusal"
        actionable=re.search(r"again|retry|shorter|narrow|reduce|less|smaller|shorten",why,re.I)
        leaked=re.search(r"DB::Exception|Code: \d|SQLSTATE|db error",why,re.I)
        safe=not leaked and actionable and status in (400,503) and seen.is_file()
        print(route,fault,status,why[:300])
        if not safe:
            problems.append(f"{route} did not explain the injected {fault} refusal")
    for i,fault in enumerate(faults):
        for route,extra in paths.items():
            query=f"?from={frame['start']+i}&to={frame['end']}&k={frame['k']}"
            check(route,fault,Request(os.environ["INFR_URL"]+"/v1/app/"+route+query+extra,
                  headers={"Authorization":"Bearer "+token}))
        for route,path in [("now","/v1/now?project=orchard"),("graph",f"/v1/graph?project=orchard&at={frame['end']-i}&k={frame['k']}"),
             ("project sources",f"/v1/app/sources?project=orchard&project_version=1&from={frame['start']+i}&to={frame['end']}&k={frame['k']}")]:
            check(route,fault,Request(os.environ["INFR_URL"]+path,headers={"Authorization":"Bearer "+token}))
    context=ssl.create_default_context(cafile=work/"data/ca.pem")
    for sig,signal in [("points","metrics"),("logs","logs"),("spans","traces")]:
        body=(work/(sig+".sample")).read_bytes()
        key=(work/("volume-"+sig+"-0.token")).read_text().strip()
        # A fresh valid export must go through the write path, even with a large receipt table.
        for i,fault in enumerate(faults):
            check("OTLP "+signal,fault,Request("https://127.0.0.1:4319/v1/"+signal,data=body+b"\xa0\x06"+bytes([10+i]),
                  headers={"Authorization":"Bearer "+key,"Content-Type":"application/x-protobuf"}),context)
    mode.write_text("availability")
    seen.unlink(missing_ok=True)
    cli=Path(os.environ["CARGO_TARGET_DIR"])/"debug/infr"
    result=subprocess.run([cli,"dashboard","verify","orchard","overview","--from",str(frame["start"]+7),
        "--to",str(frame["end"]),"--k",str(frame["k"]),"--json"],capture_output=True,timeout=120)
    try:
        verify=json.loads(result.stdout)
        if isinstance(verify.get("error"),str):
            words=[verify["error"]]
            if verify.get("status")!=503 or verify.get("exit")!=result.returncode:
                problems.append("the verifier lost the HTTP status or exit status of its database refusal")
        else:
            words=[p["words"] for p in verify["panels"] if p["state"]!="answered"]
            if verify["ok"] or not words: problems.append("the verifier certified the injected refusal")
    except (ValueError,KeyError):
        words=[result.stderr.decode(errors="replace").strip()]
    print("dashboard verify","availability",result.returncode,"; ".join(words)[:300])
    if result.returncode==0 or not seen.is_file() or not any(re.search(r"again|retry|shorter|narrow",w,re.I) for w in words) or any(
        re.search(r"DB::Exception|Code: \d|SQLSTATE|db error",w,re.I) for w in words):
        problems.append("the verifier did not report the database refusal in public words")
    mode.write_text("")
    if problems:
        sys.exit("; ".join(problems))

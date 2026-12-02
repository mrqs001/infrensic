"""The private fixture workspace and the two stores used by the running server."""
import json
import os
import re
from pathlib import Path
import subprocess
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
HOUR = 3_600_000_000_000
# Reference load across all signals: 3,625 exports per 1.38 hours.
# Each signal specifies its time column, wire type, daily rows and base bytes per row.
REFERENCE_EXPORTS_PER_DAY = 3625 * 24 / 1.38
SIGNALS = {"points": ("time_ns", "metrics", 50_815_606, 6.5),
           "logs": ("event_ns", "logs", 2_137_140, 236),
           "spans": ("start_ns", "traces", 299_593, 56)}
OUT = Path(os.environ["VOLUME_OUT"])


def ch(sql, **params):
    url = os.environ["INFR_CLICKHOUSE_URL"] + "/?" + urlencode({"param_"+k:v for k,v in params.items()})
    req = Request(url, data=sql.encode(), headers={"X-ClickHouse-User":"default",
                                                   "X-ClickHouse-Key":os.environ["INFR_CLICKHOUSE_PASSWORD"]})
    try:
        with urlopen(req, timeout=240) as response:
            return response.read().decode().strip()
    except HTTPError as err:
        detail=err.read().decode(errors="replace")
        code=re.search(r"Code: (\d+)",detail)
        name=re.search(r"\(([A-Z][A-Z_]+)\)",detail)
        with (OUT/"fixture-errors.log").open("a") as fp:
            fp.write(detail+"\n")
        raise RuntimeError(f"ClickHouse refused the fixture operation (HTTP {err.code}, "
                           f"code {code[1] if code else 'unknown'}, {name[1] if name else 'unknown'}); "
                           "see the run's private fixture-errors.log") from None


def pg(sql, database=None):
    cmd = ["docker","exec","-i","infr-server-postgres","psql","-XqAt","-F","\t",
           "-v","ON_ERROR_STOP=1","-U","postgres","-d",database or os.environ.get("VOLUME_PG_DATABASE","infrensic")]
    return subprocess.run(cmd, input=sql, text=True, stdout=subprocess.PIPE, check=True).stdout.strip()


def rows(tsv):
    return [line.split("\t") for line in tsv.splitlines()]


def save(name, obj):
    if name in ("frame.json","disk.json","wire.json","ingest.json","saturation.json"):
        obj={**obj,"profile":os.environ.get("VOLUME_LABEL",OUT.name)}
    (OUT/name).write_text(json.dumps(obj, indent=2)+"\n")


def api(path):
    token = Path(os.environ["INFR_TOKEN_FILE"]).read_text().strip()
    req = Request(os.environ["INFR_URL"]+path, headers={"Authorization":"Bearer "+token})
    try:
        with urlopen(req,timeout=120) as response:
            a=json.load(response)
    except HTTPError as err:
        try:
            why=json.load(err).get("error","missing error words")
        except ValueError:
            why="non-JSON refusal"
        print(f"HTTP {err.code} {path}: {why}",flush=True)
        raise ValueError(f"public refusal on {path}") from None
    if a.get("error"):
        raise ValueError(str(a["error"]))
    url=urlsplit(path)
    if url.path=="/v1/app/sources":
        params=parse_qs(url.query)
        if any(str(a.get(key))!=params[key][0] for key in ("from","to","k") if key in params) or any(
                a.get(key) for key in ("refused","partial","truncated","cut")):
            raise ValueError("the source inventory is partial or belongs to another frame")
        for query,field in [("project","name"),("project_version","version"),("part","part")]:
            if query in params and str(a.get("project",{}).get(field))!=params[query][0]:
                raise ValueError("the source inventory belongs to another project, version or part")
    return a


WIRE_COLUMNS={
  "points":"scope,scope_version,name,unit,toString(kind) AS kind,toString(temporality) AS temporality,monotonic,time_ns,start_ns,no_value,toString(value) AS value,arrayMap(x->toString(x),bounds) AS bounds,counts,count,toString(sum) AS sum,labels",
  "logs":"time_ns,observed_ns,severity_number,severity_text,event_name,body,attrs,trace_id,span_id",
  "spans":"trace_id,span_id,parent_span_id,name,kind,start_ns,duration_ns,status_code,status_message,attrs,event_times,event_names,event_attrs"}

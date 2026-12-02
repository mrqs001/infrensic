"""Rebase the disposable recording before starting its reader or enabling TTL."""
import sys
from db import ch,pg,rows,SIGNALS

shift=int(sys.argv[1])
# The restore detached the fact tables before the very first merge. Open them
# as read-only inputs with their TTL removed from the *disposable* metadata.
ch("CREATE DATABASE IF NOT EXISTS volume_origin")
for sig,(time,_,_,_) in SIGNALS.items():
    t="app_"+sig
    ch(f"ATTACH TABLE {t}")
    ch(f"SYSTEM STOP MERGES {t}")
    ch(f"RENAME TABLE {t} TO volume_origin.{t}")
    ch(f"CREATE TABLE {t} AS volume_origin.{t}")
    days={"points":30,"logs":14,"spans":7}[sig]
    ch(f"ALTER TABLE {t} MODIFY TTL toDateTime(intDiv({time},1000000000))+toIntervalDay({days})")
    def moved(col):
        return f"if({col}=0,0,toUInt64(toInt64({col})+({shift}))) AS {col}"
    columns={"logs":["received_ns","time_ns","observed_ns"],"spans":["received_ns","start_ns"],"points":["received_ns","time_ns","start_ns"]}[sig]
    replace=list(map(moved,columns))
    if sig=="spans":
        replace+= [f"arrayMap(t->if(t=0,0,toUInt64(toInt64(t)+({shift}))),event_times) AS event_times"]
    if sig=="logs":
        stamp=f"formatDateTime(fromUnixTimestamp64Nano(toUnixTimestamp64Nano(parseDateTime64BestEffortOrZero(attrs['timestamp'],9))+({shift})),'%Y-%m-%dT%H:%i:%S.%f+00:00','UTC')"
        replace+= [f"mapApply((key,v)->(key,if(key='timestamp' AND notEmpty(v),{stamp},v)),attrs) AS attrs",
                   f"if(empty(attrs['timestamp']),body,replaceAll(body,attrs['timestamp'],{stamp})) AS body"]
    ch(f"INSERT INTO {t} SELECT * REPLACE ({','.join(replace)}) FROM volume_origin.{t} SETTINGS max_threads=1,prefer_column_name_to_alias=1")
    if ch(f"SELECT count() FROM {t}")!=ch(f"SELECT count() FROM volume_origin.{t}"):
        sys.exit(f"the restored {t} lost rows during rebase")

for t in ("infrensic_records","metric_samples"):
    ch(f"RENAME TABLE {t} TO volume_origin.{t}")
    ch(f"CREATE TABLE {t} AS volume_origin.{t}")
    wall=f"toUInt64(toInt64(wall_ns)+({shift}))"
    parts=[wall+" AS wall_ns"]
    if t=="infrensic_records":
        parts.append(f"""replaceAll(line,concat('"wall_ns":',toString(wall_ns)),concat('"wall_ns":',toString({wall}))) AS line""")
    ch(f"INSERT INTO {t} SELECT * REPLACE ({','.join(parts)}) FROM volume_origin.{t} SETTINGS prefer_column_name_to_alias=1,max_threads=1")
pg(f"UPDATE app_receipt SET at_ns=at_ns+({shift})")
ch("DROP DATABASE volume_origin SYNC")

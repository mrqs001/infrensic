"""Count files in active parts once, and heap, TOAST and indexes once per PG table."""
import json
import os
from pathlib import Path
import statistics
from itertools import groupby
import sys
import time
from db import ch, pg, rows, save, OUT, HERE, SIGNALS, REFERENCE_EXPORTS_PER_DAY

phase=sys.argv[1]
serving="database NOT IN ('volume','volume_origin','system','information_schema','INFORMATION_SCHEMA')"
def parts():
    return ch(f"""SELECT if(database='default',table,concat(database,'.',table)),name,rows,marks,path
                 FROM system.parts WHERE {serving} AND active ORDER BY database,table,name FORMAT TSV""")

def pending():
    return int(ch(f"""SELECT (SELECT count() FROM system.merges WHERE {serving})+
        (SELECT count() FROM system.mutations WHERE {serving} AND NOT is_done)"""))

def snapshot():
    previous=None
    stable=0
    for _ in range(90):
        active=parts()
        stable=stable+1 if active==previous and not pending() else 0
        previous=active
        if stable>=3:
            break
        time.sleep(1)
    else:
        raise ValueError("active parts or mutations did not settle in 90 seconds")
    # A part directory includes its projections, indexes, marks and metadata.
    # Use its files rather than adding parent and projection figures together.
    by_table={}
    allocated={}
    additions={}
    inodes=set()
    for table,part,n,marks,path in rows(active):
        directory=Path(os.environ["INFR_TOKEN_FILE"]).parents[1]/"clickhouse"/Path(path).relative_to("/var/lib/clickhouse")
        size=0
        for path in directory.rglob("*"):
            if not path.is_file():
                continue
            stat=path.stat()
            identity=(stat.st_dev,stat.st_ino)
            if identity in inodes:
                continue
            inodes.add(identity)
            length=stat.st_size
            size+=length
            allocated[table]=allocated.get(table,0)+stat.st_blocks*512
            # The reference layout includes the primary, ks and span trace indexes.
            # Charge projections and other skipping indexes separately.
            key=path.name
            if any(x.endswith(".proj") for x in path.relative_to(directory).parts) or (
                key.startswith("skp_idx_") and not key.startswith(("skp_idx_ks.","skp_idx_traces."))):
                additions[table]=additions.get(table,0)+length
        if size==0:
            raise ValueError("could not measure an active part")
        by_table.setdefault(table,[]).append([int(n),int(marks),size])
    if parts()!=active or pending():
        raise ValueError("the disk population changed while measuring it")
    unsupported=ch(f"""SELECT name,engine FROM system.tables WHERE {serving} AND engine NOT LIKE '%MergeTree'
                       AND engine NOT IN ('View','MaterializedView')""")
    if unsupported or int(ch(f"SELECT count() FROM system.dictionaries WHERE {serving}")):
        raise ValueError("measure auxiliary storage engines before scoring their disk cost: "+unsupported)
    pg_sizes={t:int(n) for t,n in rows(pg("""SELECT s.nspname||'.'||c.relname,pg_total_relation_size(c.oid) FROM pg_class c
       JOIN pg_namespace s ON s.oid=c.relnamespace WHERE s.nspname NOT LIKE 'pg_%' AND s.nspname!='information_schema' AND c.relkind IN ('r','m','S') ORDER BY 1"""))}
    pg_indexes={name:int(n) for name,n in rows(pg("""SELECT schemaname||'.'||indexrelname,pg_relation_size(indexrelid)
        FROM pg_stat_user_indexes WHERE relname IN ('app_receipt','app_seq','stored_range','insert_journal','void_range','enrich_pending')
        ORDER BY 1"""))}
    columns={t+"\t"+c:[int(z),int(u)] for t,c,z,u in rows(ch(f"""SELECT
        if(database='default',table,concat(database,'.',table)),name,data_compressed_bytes,data_uncompressed_bytes
        FROM system.columns WHERE {serving} ORDER BY database,table,position"""))}
    return dict(parts=by_table,allocated=allocated,postgres=pg_sizes,pg_indexes=pg_indexes,additions=additions,columns=columns)

shot=snapshot()
save("disk-"+phase+".json",shot)
if phase=="before":
    sys.exit()
before=json.loads((OUT/"disk-before.json").read_text())
def size(parts): return sum(p[2] for p in parts)
by_table={}
allocated={}
for table in sorted(shot["parts"].keys()|before["parts"].keys()):
    after=shot["parts"].get(table,[])
    prior=before["parts"].get(table,[])
    by_table[table]=size(after)-size(prior)
    if "allocated" in before:
        allocated[table]=shot["allocated"].get(table,0)-before["allocated"].get(table,0)
    added=sum(p[0] for p in after)-sum(p[0] for p in prior)
    bpr=f"{by_table[table]/added:.2f} B/added row" if added else "no added rows"
    def distribution(index):
        values=sorted(p[index] for p in after)
        return [statistics.median(values),values[(95*len(values)+99)//100-1]] if values else []
    print(f"{table}: {added} added rows, {by_table[table]} added file bytes, {allocated.get(table,'unmeasured')} allocated bytes, {bpr}; {len(after)} active parts, "
          f"p50/p95 rows {distribution(0)}, marks {distribution(1)}")
pg_delta=sum(shot["postgres"].values())-sum(before["postgres"].values())
print(f"PostgreSQL heap, TOAST and indexes: {pg_delta} incremental bytes")
for name in sorted(shot["postgres"].keys()|before["postgres"].keys()):
    delta=shot["postgres"].get(name,0)-before["postgres"].get(name,0)
    if delta: print(f"  PostgreSQL {name}: {delta} incremental bytes including its indexes and TOAST")
for name in sorted(shot["pg_indexes"].keys()|before["pg_indexes"].keys()):
    delta=shot["pg_indexes"].get(name,0)-before["pg_indexes"].get(name,0)
    print(f"  Included PostgreSQL index {name}: {delta} incremental bytes")
# Compare the two base layouts on identical rows. Account for additional
# projections and indexes separately using the full day.
batches=json.loads((OUT/"batches.json").read_text())
for stmt in (HERE/"reference.sql").read_text().split(";"):
    if stmt.strip(): ch(stmt)

def identifier(name):
    return "`"+name.replace("\\","\\\\").replace("`","\\`")+"`"

def layout_ratio(sig):
    batch=next(b for b in batches if b["h"]==1 and b["sig"]==sig and b["lane"]==0)
    table="price_"+sig
    ch(f"CREATE TABLE volume.{table} AS default.app_{sig}")
    for name in ch("SELECT name FROM system.projections WHERE database='volume' AND table={t:String}",t=table).splitlines():
        ch(f"ALTER TABLE volume.{table} DROP PROJECTION {identifier(name)}")
    for name in ch("SELECT name FROM system.data_skipping_indices WHERE database='volume' AND table={t:String} "
                   "AND name NOT IN ('ks','traces')",t=table).splitlines():
        ch(f"ALTER TABLE volume.{table} DROP INDEX {identifier(name)}")
    size=[]
    for sample in ("reference_"+sig,table):
        # Insert by logical column name so column order cannot change the comparison.
        names=ch("SELECT name FROM system.columns WHERE database='volume' AND table={t:String} "
                 "AND default_kind NOT IN ('MATERIALIZED','ALIAS') ORDER BY position",t=sample).splitlines()
        cols=",".join(map(identifier,names))
        ch(f"INSERT INTO volume.{sample} ({cols}) SELECT {cols} FROM app_{sig} "
           f"WHERE k BETWEEN {batch['k0']} AND {batch['k0']+min(256,batch['n'])-1} SETTINGS max_threads=1,max_insert_threads=1")
        ch(f"OPTIMIZE TABLE volume.{sample} FINAL")
        size.append(tuple(map(int,ch("SELECT sum(rows),sum(bytes_on_disk) FROM system.parts WHERE active "
                           "AND database='volume' AND table={t:String}",t=sample).split("\t"))))
        ch(f"DROP TABLE volume.{sample} SYNC")
    (n,reference),(got,current)=size
    if got!=n or min(n,reference,current)<=0:
        raise ValueError("the reference layout and current layout differ in population")
    print(f"{sig} base price sample, {n} identical rows: reference {reference} bytes, current {current} bytes")
    return current/reference
reference=0
retention=0
factors=[]
charged=allocated or by_table
for sig,(_,_,daily,bpr) in SIGNALS.items():
    t="app_"+sig
    added=sum(p[0] for p in shot["parts"][t])-sum(p[0] for p in before["parts"][t])
    new_bytes=shot["additions"].get(t,0)-before.get("additions",{}).get(t,0)
    base=by_table[t]-new_bytes
    if added<=0 or base<=0: raise ValueError(f"unusable base price for {t}")
    ratio=layout_ratio(sig)
    factor=bpr*ratio/(base/added)
    factors.append(factor)
    cost=daily*charged[t]/added*factor
    reference+=cost
    retention+=cost*{"points":30,"logs":14,"spans":7}[sig]
    print(f"{sig}: {daily} rows/day x reference {bpr} B/row x base layout ratio {ratio:.4f} x ({base} base + {new_bytes} projection/index + {charged[t]-by_table[t]} file allocation adjustment)/{base} = {cost/2**20:.1f} MiB/day")
logical=sum(by_table.values())+pg_delta
actual=sum(charged.values())+pg_delta
aux=actual-sum(charged["app_"+sig] for sig in SIGNALS)
n=sum(sum(p[0] for p in shot["parts"]["app_"+sig])-sum(p[0] for p in before["parts"]["app_"+sig]) for sig in SIGNALS)
scale=sum(v[2] for v in SIGNALS.values())/n
agents=charged["infrensic_records"]+charged.get("metric_samples",0)
map_day=agents*24/25
other=aux-agents-pg_delta
# Scale PostgreSQL bookkeeping to the reference export rate. The measured
# orchard footprint retains its actual packet boundaries.
# Attribute a new shared ClickHouse payload table at the largest signal calibration until it has
# a signal-specific price. Its actual bytes always count once in direct parity.
made_exports=sum(b["n"] for b in batches)
pg_reference=pg_delta*REFERENCE_EXPORTS_PER_DAY/made_exports
shared=pg_reference+other*max(factors)*scale
print(f"PostgreSQL control estimate: {pg_delta} incremental bytes x {REFERENCE_EXPORTS_PER_DAY:.0f} reference exports/day / {made_exports} made exports = {pg_reference/2**20:.2f} MiB/day")
reference+=shared+map_day
w=OUT/"wire.json"
wire=json.loads(w.read_text()) if w.is_file() else {}
victoria=wire.get("allocated_victoria",{})
paired=bool(allocated) and set(victoria)==set(SIGNALS) and all(v>0 for v in victoria.values())
# The disk report uses the same key across runs for comparison.
save("disk.json",dict(owner_bytes=round(reference),actual_bytes=actual,logical_bytes=logical,aux_bytes=aux,
                      paired=paired,victoria_bytes=sum(victoria.values())))
if paired:
    print(f"Paired allocated serving bytes: Infrensic {actual}, Victoria {sum(victoria.values())}, by signal {victoria}")
else:
    print("Paired allocated Victoria disk not measured on this run.")
if wire.get("victoria"):
    print(f"Paired file lengths: Infrensic {logical}, Victoria {sum(wire['victoria'].values())}")
print(f"Serving footprint {actual} incremental bytes for 24 scored hours and one lookbehind hour. Calibrated reference estimate {reference/2**20:.1f} MiB/day; "
      f"3x {(3*(reference-map_day)+map_day)/2**20:.1f} MiB/day with the same hosts. Retention facts {retention/2**30:.2f} GiB (3x {3*retention/2**30:.2f} GiB); "
      f"shared storage {shared/2**20:.2f} MiB/day at reference rate and agents {map_day/2**20:.2f} MiB/day.")
prior=before.get("columns",{})
columns=[]
for key,(z,u) in shot["columns"].items():
    old_z,old_u=prior.get(key,[0,0])
    columns.append((*key.split("\t"),z-old_z,u-old_u))
columns.sort(key=lambda row:(row[0],-row[2],row[1]))
(OUT/"columns.tsv").write_text("".join("\t".join(map(str,row))+"\n" for row in columns))
for table,cs in groupby(columns,lambda r:r[0]):
    print(table+(" incremental" if prior else " total")+" compressed bytes by column: "+", ".join(f"{name} {n}" for _,name,n,u in cs))

# Keep the same two sets of positions, event times, keys, sample count and
# one merged part on both sides. Only payload values repeat in the control.
for sig,payload in {
    "points":["value","counts","count","sum"],
    "logs":["attrs","body","trace_id","span_id"],
    "spans":["attrs","trace_id","span_id","parent_span_id","event_attrs"],
}.items():
    first,second=[b for b in batches if b["sig"]==sig and b["lane"]==0 and b["h"] in (1,2)]
    requests=min(32,first["n"])
    source=f"default.app_{sig}"
    amounts=[]
    for variant in ("independent","repeated"):
        table="volume.compression_"+variant
        ch(f"CREATE TABLE {table} AS {source}")
        ch(f"INSERT INTO {table} SELECT * FROM {source} WHERE k BETWEEN {first['k0']} AND {first['k0']+requests-1}")
        later=f"(SELECT * FROM {source} WHERE k BETWEEN {second['k0']} AND {second['k0']+requests-1})"
        if variant=="independent":
            ch(f"INSERT INTO {table} SELECT * FROM {later}")
        else:
            prior=f"(SELECT * FROM {source} WHERE k BETWEEN {first['k0']} AND {first['k0']+requests-1})"
            fields=",".join(f"b.{c} AS {c}" for c in payload)
            ch(f"INSERT INTO {table} SELECT a.* REPLACE ({fields}) FROM {later} a JOIN {prior} b "
               f"ON a.k-{second['k0']}=b.k-{first['k0']} AND a.ordinal=b.ordinal SETTINGS max_threads=1")
        ch(f"OPTIMIZE TABLE {table} FINAL")
        amounts.append(list(map(int,ch("SELECT sum(rows),sum(bytes_on_disk) FROM system.parts WHERE active "
            "AND database='volume' AND table={t:String}",t=table.split(".")[1]).split("\t"))))
        ch(f"DROP TABLE {table} SYNC")
    if amounts[0][0]!=amounts[1][0] or not amounts[0][0]:
        raise ValueError("compression controls did not store equal row counts")
    print(f"{sig} matched compression sample: {amounts[0][0]} rows, independent / repeated "
          f"{amounts[0][1]/amounts[0][0]:.2f}/{amounts[1][1]/amounts[1][0]:.2f} B/row")

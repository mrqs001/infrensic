"""Match individual stored ordinals against their payload in the input, in the serving table."""
from functools import cache
from db import ch,rows,HERE

move=(HERE/"movement.sql").read_text()


@cache
def whole_row(sig):
    # Start with the input's columns at its original K, independently of the
    # writer's output list and joins. Only these declared fields may change.
    cols=[c for c,kind in rows(ch("SELECT name,if(empty(default_kind),'ordinary',default_kind) "
          "FROM system.columns WHERE database='default' AND table={t:String} ORDER BY position",t="app_"+sig))
          if kind not in ("MATERIALIZED","ALIAS")]
    shift="{shift:UInt64}"
    def clock(col):
        return f"if(p.{col}=0,0,p.{col}+{shift})"
    expected={
        "sender":"{name:String}","producer":"{sender:String}","epoch":"{sender:String}",
        "seq":"{seq0:UInt64}+r.idx","k":"{k0:UInt64}+r.idx",
        "received_ns":"p.received_ns+"+shift,"source_id":"ids.own_source",
        "resource":"mapConcat(p.resource,map('volume.lane',toString({lane:UInt16})))",
    }
    joins=""
    if sig=="points":
        joins=" JOIN volume.point_limits m ON m.stream_id=p.stream_id AND m.lane={lane:UInt16}"
        expected.update(stream_id="ids.own_stream",time_ns="p.time_ns+"+shift,
            start_ns="if(p.start_ns=0,0,p.start_ns+"+shift+"-if(p.temporality='cumulative',cycle*3600000000000,0))",
            value="if(p.temporality='cumulative' AND p.monotonic,p.value+cycle*m.growth,p.value)",
            counts="if(p.temporality='cumulative',arrayMap((v,d)->v+cycle*d,p.counts,m.bucket_growth),p.counts)",
            count="if(p.temporality='cumulative',p.count+cycle*m.count_growth,p.count)",
            sum="if(p.temporality='cumulative',p.sum+cycle*m.sum_growth,p.sum)")
    else:
        expected.update(trace_id="move_id(p.trace_id)",span_id="move_id(p.span_id)",
                        attrs="mapApply((key,v)->(key,move_attr(key,v)),p.attrs)")
        if sig=="spans":
            expected.update(parent_span_id="move_id(p.parent_span_id)",start_ns="p.start_ns+"+shift,
                            event_times="arrayMap(t->if(t=0,0,t+"+shift+"),p.event_times)")
        else:
            # Replace only nonempty tokens: an empty ID has no occurrence to rewrite.
            body="p.body"
            for key in ("trace_id","span_id","request_id","timestamp","client_ip"):
                old="p."+key if key in ("trace_id","span_id") else f"p.attrs['{key}']"
                new=expected.get(key,f"move_attr('{key}',{old})")
                body=f"if(empty({old}),{body},replaceAll({body},{old},{new}))"
            expected.update(body=body,time_ns=clock("time_ns"),observed_ns=clock("observed_ns"))
    reference=",".join(expected.get(c,"p."+c) for c in cols)
    actual=",".join("actual."+c for c in cols)
    key="stream_id" if sig=="points" else "source_id"
    # The database checks each actual K, ordinal and payload before emitting
    # the protocol row. Wire.py also checks each request's independent expected
    # count, so omission, repetition and a payload moved to another ordinal fail.
    return f"""(toUInt32(actual.k-{{k0:UInt64}}),actual.ordinal,sipHash128({actual})) IN (
        {move} SELECT r.idx,p.ordinal,sipHash128({reference}) FROM volume.hour_{sig} p
        JOIN (SELECT idx,old_k FROM volume.seed WHERE signal={{sig:String}} AND lane={{lane:UInt16}} AND idx<{{n:UInt64}}) r ON p.k=r.old_k
        JOIN volume.identities ids ON ids.old_stream=p.{key} AND ids.signal={{sig:String}} AND ids.lane={{lane:UInt16}}
        {joins})"""

def check_one_changed(batch):
    sig=batch["sig"]
    field={"points":"time_ns","logs":"time_ns","spans":"duration_ns"}[sig]
    # Change one value, with the same row count, source, K and ordinal. Neither
    # the serving table nor the manifest is written by this negative control.
    sql=f"""SELECT countIf(NOT ({whole_row(sig)})) FROM (
      SELECT * REPLACE ({field}+toUInt64(ordinal=0) AS {field}) FROM app_{sig} WHERE k={{k0:UInt64}}) AS actual
      SETTINGS max_threads=1,prefer_column_name_to_alias=1"""
    differences=int(ch(sql,**{**batch,"cycle":batch["h"]%12,"n":1}))
    if differences!=1:
        raise ValueError(f"{sig}: the input manifest did not catch exactly one changed ordinal")

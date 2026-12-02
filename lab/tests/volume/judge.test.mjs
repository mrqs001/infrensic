import assert from "node:assert/strict";
import { test } from "node:test";
import { judge, placeNote } from "./judge.mjs";

const path = "/v1/app/series?from=100&to=2000000100&k=9&step_s=1&by=label.route";
const q = { path, groups: [{ "label.route": "/a" }] };
const whole = { from:100, to:2000000100, k:9, steps:[100,1000000100,2000000100], step_s:1,
  series:[{ labels:{"label.route":"/a"}, values:[0,1,2] }], refused:[] };
test("latency belongs to the complete response in its requested frame", () => {
  assert.equal(judge(q, 200, whole).whole, true);
  for (const bad of [{ k:8 }, { series:[] }, { refused:[{why:"shorten the window"}] },
    { series:[{labels:{"label.route":"/b"},values:[1,2,3]}] },
    { series:[{labels:{"label.route":"/a"},values:[1,null,2]}] }, { steps:[101,1000000100,2000000100] }]) {
    assert.equal(judge(q, 200, {...whole,...bad}).whole, false);
  }
  assert.equal(judge(q, 400, {error:"shorten the window"}).whole, false);
});
test("only public refusal words are checked for database errors", () => {
  const q = {path:"/v1/app/logs?from=100&to=2000000100&k=9"};
  const a = {from:100,to:2000000100,k:9,lines:[{body:"DB::Exception"}]};
  assert.equal(judge(q,200,a).raw, null);
  assert.ok(judge(q,200,{...a, refused:[{why:"Code: 241 DB::Exception"}]}).raw);
  assert.ok(judge(q,503,{error:"SQLSTATE XX000"}).raw);
  assert.equal(judge(q,200,{...a,truncated:true}).whole,false);
});

test("a scoped response must name its part, including when its ties are internal", () => {
  const scoped={...q,path:q.path+"&project=orchard&project_version=1&part=backend"};
  const project={name:"orchard",version:1,part:"backend"};
  assert.ok(judge(scoped,200,{...whole,project,ties:[]}).whole);
  assert.equal(judge(scoped,200,{...whole,project:{...project,part:"other"}}).whole,false);
  assert.equal(judge(scoped,200,{...whole,project,available_from:101}).whole,false);
});

test("stats must include each expected group, aggregate and bucket", () => {
  const q={path:"/v1/app/logs/stats?from=100&to=2000000100&k=9&agg=count&by=attr.route",groups:[{"attr.route":"/a"}]};
  const g={by:q.groups[0],values:{count:2},left_out:{},buckets:[{values:{count:2},left_out:{}}]};
  const a={from:100,to:2000000100,k:9,groups:[g],steps:[100],step_s:null,aggs:["count"]};
  assert.ok(judge(q,200,a).whole);
  for (const bad of [{by:{"attr.route":"/b"}},{buckets:[]},{values:{}},{left_out:{count:1}}]) {
    assert.equal(judge(q,200,{...a,groups:[{...g,...bad}]}).whole,false);
  }
  for (const bad of [{steps:[],groups:[{...g,buckets:[]}]},{steps:[101]},{aggs:[]},{groups:[{...g,buckets:[null]}]}]) {
    assert.equal(judge(q,200,{...a,...bad}).whole,false);
  }
});

test("the unknown-place count uses the timed bucket and the dashboard's unit", () => {
  assert.equal(placeNote("36,144 requests from places not known", 36144, "requests"), true);
  assert.equal(placeNote("36,143 requests from places not known", 36144, "requests"), false);
  assert.equal(placeNote("36,144 lines from places not known", 36144, "requests"), false);
  assert.equal(placeNote("1 line from places not known", 1, "lines"), true);
  assert.equal(placeNote("0 lines from places not known", 0, "lines"), false);
});

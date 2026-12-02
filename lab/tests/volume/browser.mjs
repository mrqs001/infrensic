import { failsInWords, goto } from "../../../ui/scripts/navigation.mjs";
import { addressOf, readout, waitForBoard } from "../../../ui/scripts/board-readout.mjs";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { judge, parse, placeNote, databaseWords } from "./judge.mjs";

const { chromium } = createRequire(process.env.VOLUME_UI+"/package.json")("@playwright/test");
const [file,out,from,to,k,dv] = process.argv.slice(2);
const link = readFileSync(file,"utf8").trim();
failsInWords(link);
const truth=JSON.parse(readFileSync(process.env.VOLUME_WORK+"/want.json"));
const ids=truth.panels;
const dashboard=JSON.parse(readFileSync(new URL("../../../schema/examples/orchard.dashboard.json",import.meta.url)));
const geoUnit=dashboard.panels.find(p=>p.id==="places")?.options.unit || "lines";
function figuresShown(p) {
  const required=Object.keys(truth.figures??{}).filter(key=>key.startsWith(p.id+"/"));
  const edges=Object.keys(truth.edges??{}).filter(key=>key.startsWith(p.id+"/"));
  const number=v=>v!==null && v!==undefined && v!=="" && Number.isFinite(Number(v));
  return required.every(key=>number(p.figures[key])) && edges.every(key=>number(p.edges[key.slice(p.id.length+1)]?.value)) &&
    (p.type!=="living-drawing" || Object.keys(p.figures).length>0) && Object.values(p.figures).every(number);
}
const held = `?view=board&project=orchard&dash=overview&pv=1&dv=${dv}&from=${from}&to=${to}&v=${to}&k=${k}`;
const browser = await chromium.launch();
const context = await browser.newContext({ viewport:{width:1440,height:900} });
const inventory=(command)=>execFileSync("python3",[fileURLToPath(new URL("check.py",import.meta.url)),command],{encoding:"utf8"})
  .trim().split("\n").map(line=>JSON.parse(line));
const labels=inventory("labels"), logs=inventory("log-groups");
function groups(u) {
  const p=u.searchParams;
  const by=p.get("by");
  if (!by) return [{}];
  if (u.pathname.endsWith("/stats")) {
    const service={backend:"orchard-api",frontend:"orchard-frontend",importer:"orchard-importer"}[p.get("part")];
    const found=logs.filter(l=>(!service || l.service===service) && p.getAll("where").every(t=>{
      const m=/^attr\.(event_name|route)(!=|=)(.+)$/.exec(t);
      if (!m) throw new Error("unknown board log filter: "+t);
      return m[2]==="=" ? l[m[1]]===m[3] : l[m[1]]!==m[3];
    }));
    const key=by==="attr.geo.country.iso_code"?"country":by.substring(5);
    return [...new Set(found.map(l=>l[key]))].map(v=>({[by]:v}));
  }
  const found=labels.filter(l=>l.name===p.get("name") && p.getAll("where").every(test=>{
    const match=/^label\.(\w+)(!~|=~|!=|=)(.+)$/.exec(test);
    if (!match) throw new Error("unknown board series filter: "+test);
    const [,key,op,v]=match;
    const equal=op.endsWith("~") ? new RegExp("^(?:"+v+")$").test(l[key]) : l[key]===v;
    return op.startsWith("!") ? !equal : equal;
  }));
  return [...new Set(found.map(l=>l[by.substring(6)]))].map(v=>({[by]:v}));
}
let good=true;
try {
  for (const trial of ["cold","reopen","following"]) {
    let expectedK = k, expectedEnd=to, expectedStart=from;
    const page = await context.newPage();
    await page.addInitScript(() => {
      window.panelMarks = {};
      window.panelState = {};
      // Invoke the board's real polling callback once without waiting thirty
      // seconds. Rendering, fetches and performance.now all use real time.
      const interval=window.setInterval;
      window.setInterval=(callback,delay,...args) => {
        if (delay===30000) window.refreshBoard=callback;
        return interval(callback,delay,...args);
      };
      new MutationObserver(() => {
        for (const cell of document.querySelectorAll(".board-cell [data-panel]")) {
          const id=cell.dataset.panel;
          const state=[cell.dataset.snapshot,cell.dataset.drawn,cell.dataset.values,cell.dataset.said,
            cell.getAttribute("aria-busy"),...[...cell.querySelectorAll("[data-figure]")].map(e=>e.dataset.value)].join("|");
          if (state!==window.panelState[id]) {
            window.panelState[id]=state;
            window.panelMarks[id]=performance.now();
          }
        }
      }).observe(document,{subtree:true,childList:true,attributes:true});
    });
    const pending=[];
    page.on("response",response => {
      const u=new URL(response.url());
      if (!u.pathname.startsWith("/v1/")) return;
      pending.push((async () => {
        const path=u.pathname+u.search;
        let a;
        try { a=parse(await response.text()); } catch { a={error:"unreadable browser response"}; }
        if (trial==="following" && u.pathname==="/v1/now" && a.v) {
          expectedEnd=String(a.v); expectedStart=String(BigInt(expectedEnd)-86400000000000n);
        }
        const measured=u.pathname.startsWith("/v1/app/") || u.pathname==="/v1/graph";
        const r=measured ? judge({path,groups:/\/(series|stats)$/.test(u.pathname)?groups(u):undefined},response.status(),a) :
          {whole:response.ok() && !a.error,words:a.error?[a.error]:[],raw:a.error && databaseWords.test(a.error)};
        if (measured && u.searchParams.get("k")!==expectedK) r.whole=false;
        for (const [key,value] of [["from",expectedStart],["to",expectedEnd],["at",expectedEnd]]) {
          if (measured && u.searchParams.has(key) && u.searchParams.get(key)!==value) r.whole=false;
        }
        // Registry GET returns the document itself. Its version is the ETag.
        const version=u.pathname==="/v1/projects/orchard/dashboards/overview"?dv:
          u.pathname==="/v1/projects/orchard"?"1":null;
        if (version && (response.headers().etag!=='"'+version+'"' || u.searchParams.has("version") && u.searchParams.get("version")!==version)) {
          r.whole=false; r.issues=["registry version"];
        }
        if (u.pathname==="/v1/check/dashboard" && (a.ok!==true || a.project_version!==1)) {
          r.whole=false; r.issues=["dashboard check"];
        }
        const unnamed=a.groups?.find(g=>g.by?.["attr.geo.country.iso_code"]==="")?.values.count;
        return {path,status:response.status(),unnamed,...r};
      })());
    });
    await goto(page,addressOf(link,trial==="following"?"?view=board&project=orchard&range=24h":held),link);
    let settled=await waitForBoard(page,ids,30000);
    let since=0, previous={};
    const snapshots=()=>page.evaluate(()=>Object.fromEntries([...document.querySelectorAll(".board-cell [data-panel]")].map(el=>[el.dataset.panel,[el.dataset.snapshot,el.dataset.wanted]])));
    if (trial==="following") {
      previous=await snapshots();
      await Promise.all(pending);
      pending.length=0;
      expectedK=execFileSync("python3",[fileURLToPath(new URL("refresh.py",import.meta.url))],{
        encoding:"utf8",env:{...process.env,LD_PRELOAD:process.env.VOLUME_WORK+"/fixture-clock.so",
          VOLUME_CLOCK_FIXED:process.env.VOLUME_TLS_CLOCK,VOLUME_CLOCK_OFFSET:"0"},
      }).trim();
      const next=page.waitForResponse(r=>new URL(r.url()).searchParams.get("k")===expectedK,{timeout:30000});
      since=await page.evaluate(()=>{const at=performance.now(); window.refreshBoard(); return at;});
      await next;
      settled=await waitForBoard(page,ids,30000) && settled;
    }
    const result=await readout(page);
    const revisions=await snapshots();
    const marks=await page.evaluate(()=>window.panelMarks);
    const replies=await Promise.all(pending);
    // An explicit bucket for lines of unknown country is a complete group.
    // Accept its displayed count only when it came in this timed response.
    const unknown=replies.find(r=>r.whole && r.unnamed>0)?.unnamed;
    const saidWhole=p=>p.said?.every(word=>p.id==="places" && placeNote(word,unknown,geoUnit));
    const panels=result.panels.map(p=>({id:p.id,ms:Math.round((marks[p.id]??0)-since),words:[...(p.said??[]),...p.words],whole:revisions[p.id]?.[0] && revisions[p.id][0]===revisions[p.id][1] && revisions[p.id][0]!==previous[p.id]?.[0] && p.drawn && p.values>0 &&
      saidWhole(p) && p.words.length===0 && figuresShown(p)}));
    const same=JSON.stringify(panels.map(p=>p.id).sort())===JSON.stringify([...ids].sort());
    const paths=new Set(replies.map(r=>r.path.split("?")[0]));
    const required=trial==="following" ? ["/v1/now"] :
      ["/v1/now","/v1/projects/orchard","/v1/projects/orchard/dashboards/overview","/v1/check/dashboard"];
    const missing=required.filter(path=>!paths.has(path));
    if (missing.length) console.log("Missing browser requests",missing);
    const whole=settled && same && !missing.length && replies.length>0 && replies.every(r=>r.whole && !r.raw) && panels.every(p=>p.whole && p.ms>0);
    const ms=Math.max(0,...panels.map(p=>p.ms));
    console.log(`Browser ${trial}, K ${expectedK}: ${ms} ms, ${panels.filter(p=>p.whole).length}/12 complete drawings, `+
      `${replies.filter(r=>r.whole && !r.raw).length}/${replies.length} complete replies; `+
      panels.map(p=>p.id+" "+p.ms+(p.whole?"":" incomplete")).join(", "));
    for (const p of panels.filter(p=>!p.whole)) console.log("  ",p.id,...p.words);
    for (const r of replies.filter(r=>!r.whole)) console.log("  ",r.status,r.path,r.issues??[],...r.words);
    writeFileSync(out+"/browser-"+trial+".json",JSON.stringify({profile:process.env.VOLUME_LABEL,trial,whole,ms,panels,replies,address:result.address,
      frame:{from:expectedStart,to:expectedEnd,at:expectedEnd,k:expectedK}},null,2));
    if (trial==="cold" && (!whole || ms>3000)) console.log("Cold landing missed the 3000 ms whole-answer target");
    good &&= whole && (trial!=="cold" || process.env.VOLUME_PROFILE==="reduced" || ms<=3000);
    await page.close();
  }
} finally { await browser.close(); }
process.exitCode=good?0:1;

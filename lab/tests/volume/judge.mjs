// Only refusal fields are public error messages. Telemetry values may contain arbitrary text.
export const databaseWords = /DB::Exception|Code: \d{2,3}\b|\([A-Z_]{6,}\)|SQLSTATE|tokio_postgres|db error/i;

// JSON.parse rounds nanosecond timestamps. Preserve the integers before comparing frames.
export function parse(text) {
  return JSON.parse(text, (_, value, ctx) => typeof value === "number" && !Number.isSafeInteger(value)
    && /^\d+$/.test(ctx.source) ? ctx.source : value);
}

// The geo panel explains a complete bucket whose country is unknown.
export function placeNote(words, count, unit) {
  const noun=count===1 && unit==="lines" ? "line" : unit;
  return count>0 && words.replaceAll(",","")===count+" "+noun+" from places not known";
}

export function judge(question, status, a) {
  const url = new URL(question.path, "http://localhost");
  const p = url.searchParams;
  const issues = [];
  const refusals=a?.refused??[];
  if (!Array.isArray(refusals)) issues.push("invalid refusal list");
  const words = [a?.error, ...(Array.isArray(refusals)?refusals:[]).map(r => r?.why ?? r)].filter(Boolean);
  const raw = words.find(w => databaseWords.test(String(w))) ?? null;
  if (status !== 200 || !a || words.length || a.truncated || a.partial || a.cut) issues.push("refused, missing or cut");
  for (const key of ["k","from","to"]) {
    if (p.has(key) && String(a?.[key] ?? a?.graph?.[key]) !== p.get(key)) issues.push(key);
  }
  if (p.has("project") && (a?.project?.name !== p.get("project")
      || p.has("project_version") && String(a?.project?.version) !== p.get("project_version"))) issues.push("project version");
  if (p.has("part") && a?.project?.part !== p.get("part")) issues.push("part scope");
  if (p.has("from") && a?.available_from && BigInt(a.available_from)>BigInt(p.get("from"))) issues.push("retention cut");
  const keys = list => list.map(o=>JSON.stringify(Object.entries(o).sort())).sort().join("\n");
  function stepsMatch() {
    const from=BigInt(p.get("from")), to=BigInt(p.get("to"));
    const step=BigInt(p.get("step_s")??0)*1000000000n;
    const length=step>0n ? Number((to-from)/step)+1 : 1;
    return Array.isArray(a?.steps) && a.steps.length===length &&
      a.steps.every((v,i)=>String(v)===String(from+BigInt(i)*step));
  }
  let data = false;
  if (url.pathname.endsWith("/series")) {
    if (String(a?.step_s)!==p.get("step_s") || (p.has("q") && a?.q!==Number(p.get("q")))) issues.push("series function or step");
    const step = BigInt(p.get("step_s")) * 1000000000n;
    const from = BigInt(p.get("from")), to = BigInt(p.get("to"));
    const n = step > 0 ? Number((to - from) / step) + 1 : 0;
    if (!stepsMatch()) issues.push("step frame");
    const series = a?.series ?? [];
    data = series.length > 0 && series.every(s => s.values?.length === n && s.values.every(Number.isFinite));
    if (question.groups && keys(series.map(s=>s.labels))!==keys(question.groups)) issues.push("series groups");
  } else if (url.pathname.endsWith("/graph")) {
    data = (a?.parts?.length ?? 0) > 0 && (a?.graph?.workloads?.length ?? 0) > 0;
    if (p.has("at") && String(a?.at ?? a?.graph?.v) !== p.get("at")) issues.push("map time");
  } else if (Array.isArray(a?.groups)) {
    const aggs=p.getAll("agg");
    if (!stepsMatch() || String(a.step_s)!==String(p.get("step_s")) ||
        JSON.stringify(a.aggs)!==JSON.stringify(aggs)) issues.push("stat frame or aggregates");
    const complete=g=>g && aggs.length>0 && aggs.every(key=>Number.isFinite(g.values?.[key])) &&
      Object.values(g.left_out??{}).every(n=>n===0);
    data = a.groups.length>0 && a.groups.every(g=>complete(g) && g.buckets?.length===a.steps?.length &&
      g.buckets?.every(complete));
    if (question.groups && keys(a.groups.map(g=>g.by))!==keys(question.groups)) issues.push("stat groups");
  } else {
    data = [a?.values,a?.lines,a?.traces].some(items=>Array.isArray(items) && items.length > 0);
  }
  if (!data) issues.push("empty or missing values");
  return { whole: !issues.length, issues, words, raw, series: a?.series?.length ?? 0 };
}

// Time and judge one public response. Requests keep their order and share six browser slots.
import { judge, parse } from "./judge.mjs";
import { readFileSync, writeFileSync } from "node:fs";

const [base, tokenFile, inFile, outFile, many, selection] = process.argv.slice(2);
if (!base || !tokenFile || !inFile || !outFile) throw new Error("usage: node ask.mjs BASE TOKEN_FILE IN.json OUT.json [N]");
const token = readFileSync(tokenFile, "utf8").trim();
const questions = JSON.parse(readFileSync(inFile, "utf8")).filter(q=>!selection || (selection==="other" ? !q.id.includes("p50") && !q.id.includes("p95") : q.id===selection));
const atOnce = Number(many ?? 6);
const began = performance.now();
const asked = new Array(questions.length);
let next = 0;
async function worker() {
  while (next < questions.length) {
    const i = next++;
    const q = questions[i];
    const start = performance.now();
    let status = 0;
    let text = "";
    try {
      const answer = await fetch(`${base}${q.path}`, { signal: AbortSignal.timeout(120000), headers: { authorization: `Bearer ${token}` } });
      status = answer.status;
      text = await answer.text();
    } catch (e) {
      text = String(e?.cause?.message ?? e?.message ?? e).replaceAll(token, "TOKEN");
    }
    const end = performance.now();
    let body;
    try { body = parse(text); } catch { body = {error: status === 200 ? "invalid JSON" : text.slice(0,300)}; }
    asked[i] = { id:q.id, path:q.path, status, start_ms:Math.round(start-began),
      end_ms:Math.round(end-began), ms:Math.round(end-start), ...judge(q,status,body) };
  }
}
await Promise.all(Array.from({ length: Math.min(atOnce, questions.length) }, worker));
const out = { profile:process.env.VOLUME_LABEL, ms: Math.round(performance.now() - began), asked };
writeFileSync(outFile, JSON.stringify(out, null, 2));

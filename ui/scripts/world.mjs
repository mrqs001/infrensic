// Makes the world's outlines the geo panel draws, ui/public/world-110m.json, from Natural Earth's
// 1:110m countries (docs/credits.md names the commit and the file's SHA-256).
// - Refuses a source whose SHA-256 is not the one docs/credits.md records.
// - Each feature keeps only `iso` and `name`. `iso` is ISO_A2_EH, else ISO_A2, the two letters the
//   geo enricher gives a country. A place Natural Earth gives neither has `iso` "", and is land.
// - Coordinates are rounded to 0.01 degrees. A point that then repeats the one before it goes,
//   and so does a ring left with no area.
// usage: node ui/scripts/world.mjs SOURCE OUT
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const [source, out] = process.argv.slice(2);
if (!source || !out) {
  console.error("usage: node ui/scripts/world.mjs SOURCE OUT");
  process.exit(2);
}

const credits = readFileSync(resolve(import.meta.dirname, "../../docs/credits.md"), "utf8");
const recorded = /`ne_110m_admin_0_countries\.geojson`[^\n]*?SHA-256[^\n]*?`([0-9a-f]{64})`/.exec(credits)?.[1];
if (!recorded) {
  console.error("docs/credits.md records no SHA-256 for `ne_110m_admin_0_countries.geojson`");
  process.exit(1);
}
const bytes = readFileSync(source);
const sha = createHash("sha256").update(bytes).digest("hex");
if (sha !== recorded) {
  console.error(`${source} has the SHA-256 ${sha}, not the ${recorded} that docs/credits.md records: refused`);
  process.exit(1);
}

const round = (n) => Math.round(n * 100) / 100;

/** A ring rounded, with repeats gone; null when what is left has no area. */
function ring(points) {
  const kept = [];
  for (const [lon, lat] of points) {
    const p = [round(lon), round(lat)];
    const last = kept[kept.length - 1];
    if (!last || last[0] !== p[0] || last[1] !== p[1]) kept.push(p);
  }
  if (kept.length < 4) return null;
  let twice = 0;
  for (let i = 0; i + 1 < kept.length; i++) twice += kept[i][0] * kept[i + 1][1] - kept[i + 1][0] * kept[i][1];
  return twice === 0 ? null : kept;
}

/** A polygon's rings; null when its outer ring is gone. */
function polygon(rings) {
  const outer = ring(rings[0]);
  if (!outer) return null;
  return [outer, ...rings.slice(1).map(ring).filter((r) => r !== null)];
}

const world = JSON.parse(bytes.toString("utf8"));
if (world.type !== "FeatureCollection" || !Array.isArray(world.features)) {
  console.error(`${source} is not a GeoJSON FeatureCollection`);
  process.exit(1);
}
const code = (c) => (typeof c === "string" && /^[A-Z]{2}$/.test(c) ? c : null);
const features = [];
for (const f of world.features) {
  const p = f.properties;
  const iso = code(p.ISO_A2_EH) ?? code(p.ISO_A2) ?? "";
  let geometry;
  if (f.geometry.type === "Polygon") {
    const one = polygon(f.geometry.coordinates);
    geometry = one && { type: "Polygon", coordinates: one };
  } else if (f.geometry.type === "MultiPolygon") {
    const many = f.geometry.coordinates.map(polygon).filter((x) => x !== null);
    geometry = many.length > 0 ? { type: "MultiPolygon", coordinates: many } : null;
  } else {
    console.error(`${p.NAME} is a ${f.geometry.type}, which this script does not read`);
    process.exit(1);
  }
  if (!geometry) {
    console.error(`${p.NAME} has no outline left at 0.01 degrees`);
    process.exit(1);
  }
  features.push({ type: "Feature", properties: { iso, name: String(p.NAME) }, geometry });
}
const seen = new Map();
for (const f of features) if (f.properties.iso !== "") seen.set(f.properties.iso, (seen.get(f.properties.iso) ?? 0) + 1);
const twice = [...seen].filter(([, n]) => n > 1).map(([iso]) => iso);
if (twice.length > 0) {
  console.error(`more than one feature has the code ${twice.join(", ")}`);
  process.exit(1);
}
writeFileSync(out, JSON.stringify({ type: "FeatureCollection", features }) + "\n");
console.log(`${features.length} countries, ${features.filter((f) => f.properties.iso === "").length} with no code, ${JSON.stringify({ type: "FeatureCollection", features }).length + 1} bytes`);

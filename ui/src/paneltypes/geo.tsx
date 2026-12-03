// `geo`: where people are, on a world map.
//
// - By country, each country's outline is shaded by its lines in people's violet ramp; by city,
//   each city is a point at its coordinates, sized by its lines. The shade is the count's place
//   between the fewest and the most on a log scale, in five steps: busy and quiet places differ
//   at a glance where a straight scale would show one bright country.
// - It draws the groups it is given, whatever the server's own place database is now: places
//   come with the rows. What `/v1/enrichers` says of the server now is said apart, under the map:
//   its credit, that it looks up no places now, or that the question failed.
// - A group with an empty key is counted and said in one muted line under the map ("6,342
//   requests from places not known"), never shaded onto the two outlines the world has no code
//   for. A city with no coordinates is listed, not drawn.
// - The top five are beside the map, each by the world file's whole name, with a violet bar of
//   its count against the most and its count. The map takes the room that is left; in a narrow
//   panel it goes over the list.
// - Counts are of what the panel's unit names ("requests"), else of lines.
// - A range that begins before the server's retention has no counts, and nothing is shaded.
// - The world is read only when a geo panel is drawn, once a page load.

import { SelectField, TextField } from "../board/fields";
import { useEffect, useMemo, useState } from "react";
import type { Query } from "../dash/document";
import { alpha, registerMap, useChart, type Chart, type EChartsOption } from "../dash/echarts";
import { useEnrichers } from "../dash/enrichers";
import { at, list, text, u64 } from "../dash/figures";
import { linesOf, sortOf } from "../dash/lines";
import { PEOPLE_RAMP, SURFACE } from "../dash/palette";
import { saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { count } from "../format";

export interface GeoOptions {
  by: "country" | "city";
  unit?: string;
}

const COUNTRY = "attr.geo.country.iso_code";
const CITY = "attr.geo.city_name";
const LAT = "attr.geo.location.lat";
const LON = "attr.geo.location.lon";
/** Places listed beside the map. */
const TOP = 5;
const regions = new Intl.DisplayNames(["en"], { type: "region", fallback: "none" });

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: GeoOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "a geo panel's options are an object" };
  if (o.by !== undefined && o.by !== "country" && o.by !== "city") return { why: "its by is neither country nor city" };
  if (o.unit !== undefined && typeof o.unit !== "string") return { why: "its unit is not text" };
  return { options: { by: o.by === "city" ? "city" : "country", unit: o.unit as string | undefined } };
}

// ---- The world: Natural Earth's outlines, each with its ISO code and its name. ----

interface World {
  names: ReadonlyMap<string, string>;
  /** Each country's largest outline, in longitude and latitude. */
  outlines: ReadonlyMap<string, Ring>;
}

type Ring = [number, number][];

/** Whether a point is inside a ring, by a ray cast to the east. */
function inside(ring: Ring, x: number, y: number): boolean {
  let within = false;
  for (let i = 0, j = ring.length - 1; i < ring.length; j = i++) {
    const [xi, yi] = ring[i];
    const [xj, yj] = ring[j];
    if (yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi) within = !within;
  }
  return within;
}

/** How far a point is from a ring's nearest edge. */
function edgeDistance(ring: Ring, x: number, y: number): number {
  let least = Infinity;
  for (let i = 0; i < ring.length - 1; i++) {
    const [x0, y0] = ring[i];
    const [x1, y1] = ring[i + 1];
    const [dx, dy] = [x1 - x0, y1 - y0];
    const t = dx === 0 && dy === 0 ? 0 : Math.max(0, Math.min(1, ((x - x0) * dx + (y - y0) * dy) / (dx * dx + dy * dy)));
    least = Math.min(least, Math.hypot(x - (x0 + t * dx), y - (y0 + t * dy)));
  }
  return least;
}

/** A ring's area, by the shoelace formula. */
function area(ring: Ring): number {
  let sum = 0;
  for (let i = 0; i < ring.length - 1; i++) sum += ring[i][0] * ring[i + 1][1] - ring[i + 1][0] * ring[i][1];
  return Math.abs(sum / 2);
}

const centres = new Map<string, [number, number]>();

/**
 * A country's centre, as its place is marked: the point of its largest outline farthest from
 * that outline's edges, found on a grid of the outline's bounds. It is inside the country, away
 * from its borders, where a centroid may fall outside a bent outline or on its edge.
 */
function centreOf(known: World, iso: string): [number, number] | null {
  const kept = centres.get(iso);
  if (kept) return kept;
  const ring = known.outlines.get(iso);
  if (!ring) return null;
  const xs = ring.map((p) => p[0]);
  const ys = ring.map((p) => p[1]);
  const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
  let best: { at: [number, number]; far: number } = { at: ring[0], far: -1 };
  const n = 32;
  for (let i = 0; i <= n; i++)
    for (let j = 0; j <= n; j++) {
      const [x, y] = [x0 + ((x1 - x0) * i) / n, y0 + ((y1 - y0) * j) / n];
      if (!inside(ring, x, y)) continue;
      const far = edgeDistance(ring, x, y);
      if (far > best.far) best = { at: [x, y], far };
    }
  centres.set(iso, best.at);
  return best.at;
}

let world: Promise<World> | null = null;

/** The world, fetched and given to ECharts once a page load. */
function loadWorld(): Promise<World> {
  world ??= fetch("/world-110m.json", { cache: "force-cache", credentials: "omit", referrerPolicy: "no-referrer" })
    .then((r) => {
      if (!r.ok) throw new Error(`the world's outlines could not be read: ${r.status}`);
      return r.json() as Promise<{ features: { properties: { iso: string; name: string }; geometry: { type: string; coordinates: unknown } }[] }>;
    })
    .then((json) => {
      registerMap("world", json as unknown as Parameters<typeof registerMap>[1]);
      const names = new Map<string, string>();
      const outlines = new Map<string, Ring>();
      for (const f of json.features) {
        const iso = f.properties.iso;
        if (iso === "") continue;
        names.set(iso, f.properties.name);
        const polygons = (f.geometry.type === "Polygon" ? [f.geometry.coordinates] : f.geometry.coordinates) as Ring[][];
        let largest: Ring = polygons[0][0];
        for (const p of polygons) if (area(p[0]) > area(largest)) largest = p[0];
        outlines.set(iso, largest);
      }
      return { names, outlines };
    });
  world.catch(() => {
    world = null;
  });
  return world;
}

function useWorld(): World | { why: string } | null {
  const [got, setGot] = useState<World | { why: string } | null>(null);
  useEffect(() => {
    let live = true;
    loadWorld().then(
      (w) => live && setGot(w),
      (e: unknown) => live && setGot({ why: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, []);
  return got;
}

// ---- The places of an answer. ----

interface Place {
  key: string;
  name: string;
  count: number;
  /** Where it is drawn, when it can be: a country's code with an outline, or a city's coordinates. */
  at: { iso: string } | { lon: number; lat: number } | null;
}

interface Read {
  places: Place[];
  notes: string[];
  /** The count of groups with no place: lines from places not known. */
  unnamed: number;
  /** What the list beside the map is: the places with the most lines, the fewest, or the first by name. */
  ranked: "most" | "fewest" | "named";
}

const plural = (n: number, one: string, more: string) => `${n.toLocaleString("en-US")} ${n === 1 ? one : more}`;

function placesOf(snapshot: Snapshot, o: GeoOptions, known: World | null): Read {
  const none = (notes: string[]): Read => ({ places: [], notes, unnamed: 0, ranked: "most" });
  // The query as it was sent, its variables put in.
  const written = (snapshot.panel.queries ?? []).find((q) => q.kind === "log-stats") as Query | undefined;
  const query = written && ((snapshot.requests.find((r) => r.query === written.id)?.effective as Query | undefined) ?? written);
  if (query === undefined) return none(["a geo panel reads a log-stats query of its places, and this has none"]);
  const answered = snapshot.answers[query.id];
  if (answered === undefined) return none([]);
  const said = saidOf(answered);
  if (said !== null || !("answer" in answered)) return none([said ?? ""]);
  const json = answered.answer.json;
  // Counts of a range the server no longer holds whole are not known: nothing is shaded.
  const [held, from] = [u64(at(json, "available_from")), u64(at(json, "from"))];
  if (held !== null && from !== null && held > from) return none(["rows before the server's retention are gone: the range's total is not known"]);
  const aggs = list(at(json, "aggs"))
    .map(text)
    .filter((x): x is string => x !== null);
  const sort = sortOf(query);
  // A map is shaded by how many lines each place has: a count, and nothing else.
  if (!aggs.includes("count") || (sort !== null && sort.agg !== "count")) return none([`a map is shaded by its lines' count: give the query the aggregate count${sort !== null && sort.agg !== "count" ? `, and sort it by count, not ${sort.agg}` : ""}`]);
  const agg = "count";
  // A place is read from a place's own fields, never from another field's values.
  const by = Array.isArray(query.by) ? (query.by as unknown[]).filter((b): b is string => typeof b === "string") : [];
  if (o.by === "country" && !by.includes(COUNTRY)) return none([`a map by country reads groups by ${COUNTRY}; this query groups by ${by.join(", ") || "nothing"}`]);
  if (o.by === "city" && !by.includes(CITY) && !(by.includes(LAT) && by.includes(LON))) return none([`a map by city reads groups by ${CITY}, or by ${LAT} and ${LON}; this query groups by ${by.join(", ") || "nothing"}`]);
  // Groups by more than the place are parts of places: each place is their sum, which only a
  // whole answer gives.
  const own = o.by === "country" ? [COUNTRY] : [CITY, LAT, LON];
  const cut = at(json, "truncated") === true;
  // Cut short, the server's order is of its groups: it ranks places only when no group cut off
  // could come to a place shown, under this map's own key: a country by its code, a city by its
  // name. Coordinates are read as numbers, so groups the server tells apart by their text (39.8,
  // 39.80) are one place here, and which of them were cut off cannot be known from those that came.
  const alone = o.by === "country" ? `group by ${COUNTRY} alone` : `group by ${CITY} alone, or raise the query's limit so that its answer is whole`;
  if (cut && by.some((b) => !own.includes(b))) return none([`the answer was cut short and its groups are by more than the place, so no place's count is known: ${alone}`]);
  if (cut && o.by === "city" && (by.includes(LAT) || by.includes(LON))) return none([`the answer was cut short and its groups are by coordinates, which this map reads as numbers: groups written apart (39.8 and 39.80) are one place here, and one cut off could be a place shown, so no place's count is known: ${alone}`]);
  const keyed = o.by === "country" ? [[COUNTRY]] : [[CITY]];
  if (cut && !keyed.some((k) => k.length === new Set(by).size && k.every((f) => by.includes(f)))) return none([`the answer was cut short and its groups are by ${by.join(", ")}, not one place each, so no place's count is known: ${alone}`]);
  const read = linesOf(answered.answer, agg);
  if ("why" in read) return none([read.why]);
  let unnamed = 0;
  let unplaced = 0;
  let outline = 0;
  const byKey = new Map<string, Place>();
  // A place's groups added up: whether it is the first of its place. In a cut answer, a place of
  // two groups has a count that is not known.
  let twice: string | null = null;
  const add = (place: Place) => {
    const had = byKey.get(place.key);
    if (had !== undefined) had.count += place.count;
    else byKey.set(place.key, place);
    if (had !== undefined && twice === null) twice = place.name;
    return had === undefined;
  };
  for (const line of read.lines) {
    const value = line.whole;
    if (value === null) continue;
    if (o.by === "country") {
      const iso = line.labels[COUNTRY] ?? "";
      if (iso === "") {
        unnamed += value;
        continue;
      }
      const drawn = known === null || known.outlines.has(iso);
      if (add({ key: iso, name: known?.names.get(iso) ?? (/^[A-Z]{2}$/.test(iso) ? regions.of(iso) : undefined) ?? iso, count: value, at: drawn ? { iso } : null }) && !drawn) outline += 1;
    } else {
      const name = line.labels[CITY] ?? "";
      const [lat, lon] = [Number.parseFloat(line.labels[LAT] ?? ""), Number.parseFloat(line.labels[LON] ?? "")];
      const placed = Number.isFinite(lat) && Number.isFinite(lon) && Math.abs(lat) <= 90 && Math.abs(lon) <= 180;
      if (name === "" && !placed) {
        unnamed += value;
        continue;
      }
      if (add({ key: placed ? `${name}@${lat},${lon}` : name, name: name || `${lat.toFixed(2)}, ${lon.toFixed(2)}`, count: value, at: placed ? { lon, lat } : null }) && !placed) unplaced += 1;
    }
  }
  if (cut && twice !== null) return none([`the answer was cut short and more than one of its groups is ${twice} here, so no place's count is known: ${alone}`]);
  const places = [...byKey.values()];
  // A whole answer is ranked here, the most first, whatever its order. One cut short is the
  // server's: the most when it sorts by count descending, the fewest ascending, else the first by name.
  const ranked: Read["ranked"] = !cut || sort?.desc === true ? "most" : sort !== null ? "fewest" : "named";
  if (!cut) places.sort((a, b) => b.count - a.count);
  const notes = cut ? read.notes.filter((n) => n !== "the answer was cut short") : [...read.notes];
  const shown = plural(read.lines.length, "place", "places");
  if (ranked === "most" && cut) notes.unshift(`More places than shown: the answer was cut at ${shown}.`);
  if (ranked === "fewest") notes.unshift(`More places than shown: the answer was cut at ${shown}, the fewest first.`);
  if (ranked === "named") notes.unshift(`These are the first ${shown} by name, not the busiest: give the query a sort by count:desc.`);
  if (unplaced > 0) notes.push(plural(unplaced, "place with no coordinates", "places with no coordinates"));
  if (outline > 0) notes.push(`${plural(outline, "place", "places")} this map has no outline for`);
  return { places, notes, unnamed, ranked };
}

/** A count's step of people's ramp: its place between the fewest and the most, on a log scale. */
function step(value: number, least: number, most: number): number {
  if (most <= least || value <= 0) return PEOPLE_RAMP.length - 1;
  const at = (Math.log(value) - Math.log(least)) / (Math.log(most) - Math.log(least));
  return Math.max(0, Math.min(PEOPLE_RAMP.length - 1, Math.floor(at * PEOPLE_RAMP.length)));
}

/** Where the map's marks fell: each place's pixel, and the line that takes a longitude and latitude to a pixel. */
interface Fell {
  places: Record<string, [number, number]>;
  geo: string;
}

function Geo({ snapshot, options: given, drew }: RenderProps) {
  const o = given as GeoOptions;
  const known = useWorld();
  const enrichers = useEnrichers();
  const world = known !== null && "names" in known ? known : null;
  const read = useMemo(() => placesOf(snapshot, o, world), [snapshot, o, world]);
  const drawn = useMemo(() => read.places.filter((p) => p.at !== null), [read]);
  const [least, most] = [Math.min(...drawn.map((p) => p.count)), Math.max(...drawn.map((p) => p.count))];

  const option = useMemo<EChartsOption | null>(() => {
    if (world === null) return null;
    const countries = drawn.filter((p) => p.at !== null && "iso" in p.at);
    const cities = drawn.filter((p) => p.at !== null && "lon" in p.at);
    return {
      backgroundColor: "transparent",
      geo: {
        map: "world",
        nameProperty: "iso",
        roam: false,
        silent: true,
        // The world less Antarctica, fitted to the panel.
        boundingCoords: [
          [-180, 84],
          [180, -57],
        ],
        left: 2,
        right: 2,
        top: 2,
        bottom: 2,
        itemStyle: { areaColor: SURFACE.land, borderColor: SURFACE.track, borderWidth: 0.7 },
        emphasis: { disabled: true },
        select: { disabled: true },
        regions: countries.map((p) => ({ name: (p.at as { iso: string }).iso, itemStyle: { areaColor: PEOPLE_RAMP[step(p.count, least, most)] } })),
      },
      series: [
        {
          type: "scatter",
          coordinateSystem: "geo",
          geoIndex: 0,
          silent: true,
          data: cities.map((p) => {
            const colour = PEOPLE_RAMP[step(p.count, least, most)];
            const { lon, lat } = p.at as { lon: number; lat: number };
            return { name: p.key, value: [lon, lat, p.count], symbolSize: Math.round(6 + 14 * Math.sqrt(p.count / most)), itemStyle: { color: colour, opacity: 1, shadowBlur: 12, shadowColor: alpha(colour, 0.7) } };
          }),
        },
      ],
    };
  }, [world, drawn, least, most]); // eslint-disable-line react-hooks/exhaustive-deps

  // Where each place fell on the canvas, read back once it is drawn.
  const [fell, setFell] = useState<Fell | null>(null);
  const onDrawn = (chart: Chart) => {
    if (world === null || option === null) return;
    const px = (lon: number, lat: number) => chart.convertToPixel({ geoIndex: 0 }, [lon, lat]) as number[];
    const places: Record<string, [number, number]> = {};
    for (const p of drawn) {
      const centre = p.at === null ? null : "iso" in p.at ? centreOf(world, p.at.iso) : [p.at.lon, p.at.lat];
      if (!centre) continue;
      const [x, y] = px(centre[0], centre[1]);
      places[p.at !== null && "iso" in p.at ? p.at.iso : p.name] = [Math.round(x), Math.round(y)];
    }
    const [origin, east, north] = [px(0, 0), px(10, 0), px(0, 10)];
    const geo = [origin[0], (east[0] - origin[0]) / 10, origin[1], (north[1] - origin[1]) / 10].map((n) => Number(n.toFixed(4))).join(",");
    setFell((was) => (was && was.geo === geo && JSON.stringify(was.places) === JSON.stringify(places) ? was : { places, geo }));
  };
  const ref = useChart(option ?? {}, { onDrawn });

  const values = drawn.length;
  const why = known !== null && "why" in known ? known.why : null;
  // What is counted: the panel's unit, else lines.
  const noun = o.unit !== undefined && o.unit !== "" ? o.unit : "lines";
  const unknown = read.unnamed > 0 ? `${count(read.unnamed)} ${read.unnamed === 1 && noun === "lines" ? "line" : noun} from places not known` : null;
  const said = useMemo(() => [...read.notes, ...(unknown === null ? [] : [unknown]), ...(why === null ? [] : [why])], [read.notes, unknown, why]);
  const saying = JSON.stringify(said);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);

  const top = read.places.slice(0, TOP);
  const largest = Math.max(1, ...top.map((p) => p.count));
  // A place's count is a number in its column; what it counts is said in the list's name and under the map.
  const write = (n: number) => count(n);
  // What the server's own place lookups are now, in words: the unknown places' line carries it as its title.
  const lookups = enrichers.geo === "none" ? "This server looks up no places now: these came with the rows." : enrichers.geo === "unread" ? "The server's place database could not be read, so its credit is not known." : undefined;
  return (
    <figure className="geo" data-place={fell ? JSON.stringify(fell.places) : undefined} data-geo={fell?.geo}>
      <div className="geo-body">
        {top.length > 0 && (
          <ol className="places" aria-label={read.ranked === "most" ? `The places with the most ${noun}` : read.ranked === "fewest" ? `The places with the fewest ${noun}` : "The first places by name"}>
            {top.map((p) => (
              <li key={p.key} tabIndex={0}>
                <span className="place-name">{p.name}</span> <span className="place-bar" aria-hidden="true"><span className="place-fill" style={{ width: `${Math.max(2, Math.round((100 * p.count) / largest))}%` }} /></span>
                <span className="place-count">{write(p.count)}</span>
              </li>
            ))}
          </ol>
        )}
        <div className="geo-map" ref={ref} aria-hidden="true" />
      </div>
      {read.notes.length > 0 && (
        <ul className="notes">
          {read.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
      {unknown !== null && (
        <p className="geo-unknown" title={lookups}>
          {unknown}
        </p>
      )}
      {why !== null && <p className="geo-unknown">{why}</p>}
      {enrichers.geo === "has" && enrichers.credit !== null && (
        <p className="geo-said">
          <a href={enrichers.credit.link} rel="noopener noreferrer" target="_blank">
            {enrichers.credit.text}
          </a>
        </p>
      )}
      {enrichers.geo === "unread" && <p className="geo-said">{lookups}</p>}
    </figure>
  );
}

/** The side editor's form: by country or by city, and the unit. */
function GeoForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  return (
    <>
      <SelectField label="Places" at="/options/by" value={raw.by} blank="By country" choices={[["country", "By country"], ["city", "By city"]]} onSet={onPanel} help={`By country reads ${COUNTRY}; by city, ${CITY} at ${LAT} and ${LON}.`} />
      <TextField label="Unit" at="/options/unit" value={raw.unit} onSet={onPanel} help="The unit counts are shown in." />
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.geo;

export const geo: PanelType = {
  name: "geo",
  schema: { title: schema.title, description: schema.description },
  reads: ["log-stats"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({ options: { by: "country" }, queries: [{ id: "a", kind: "log-stats", by: [COUNTRY], agg: ["count"], sort: "count:desc", limit: 250 }], w: 6, h: 5 }),
  Render: Geo,
  Options: GeoForm,
};

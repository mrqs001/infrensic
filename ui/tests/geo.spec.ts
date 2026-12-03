import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, statsAnswer, type Group } from "./boards";
import { pixel } from "./drawn";
import { HOUR, MINUTE, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// Where people are: a world map in people's violet, drawn from the places the rows came with,
// whatever the server's own place database is now. What the server says of its database is said
// apart, under the panel and in the page's footer, with DB-IP's credit where it gives one.
test.use({ timezoneId: "UTC" });

const RAMP = ["#513f83", "#6851a5", "#8065c9", "#9b7fed", "#b5a0fc"];
const LAND = "#18202b";
const DBIP = { text: "IP Geolocation by DB-IP", link: "https://db-ip.com" };

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7`;

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const COUNTRY = "attr.geo.country.iso_code";
const [CITY, LAT, LON] = ["attr.geo.city_name", "attr.geo.location.lat", "attr.geo.location.lon"];

const geo = (id: string, by: "country" | "city", grid = { x: 0, y: 0, w: 12, h: 9 }) => ({
  id,
  type: "geo",
  title: "Where people are",
  grid,
  options: { by },
  queries: [{ id: "q", kind: "log-stats", by: by === "country" ? [COUNTRY] : [CITY, LAT, LON], agg: ["count"], sort: "count:desc", limit: 250 }],
});
const country = (iso: string, count: number): Group => ({ by: { [COUNTRY]: iso }, values: { count } });

/** What /v1/enrichers says of the server's place database: a database with its credit, none, or no answer. */
type Enrichers = { credit: typeof DBIP | null } | "none" | "fails";
function enrichers(said: Enrichers): unknown {
  if (said === "fails") return new Status(503, "the database could not answer this question now: it is asked again at the next refresh");
  return { geo: said === "none" ? null : { file: "/var/lib/infr/dbip.mmdb", kind: "DBIP-City-Lite", built: "2026-11-01", credit: said.credit, rows: 10 }, user_agent: { parser: "woothee", version: "0.13.0", rows: 0 } };
}

/** A world whose landing is the dashboard given, its places the groups given, and /v1/enrichers as said. */
function landing(doc: string, groups: () => Group[], said: () => Enrichers, more: { availableFrom?: bigint } = {}) {
  const also: Answerer = (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers(said());
    if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, groups(), more);
    return undefined;
  };
  return boards({ dashboards: { standin: { overview: [doc] } } }, also);
}

/** The panel's places, each at its pixel on the map's canvas, and the pixel of any longitude and latitude. */
async function mapOf(page: Page, id: string) {
  const figure = panel(page, id).locator("figure.geo");
  await expect(figure).toHaveAttribute("data-place", /./);
  const places = JSON.parse((await figure.getAttribute("data-place"))!) as Record<string, [number, number]>;
  const [x0, ax, y0, ay] = (await figure.getAttribute("data-geo"))!.split(",").map(Number);
  const canvas = figure.locator("canvas").first();
  return { places, canvas, at: (lon: number, lat: number) => pixel(canvas, x0 + ax * lon, y0 + ay * lat), of: (name: string) => pixel(canvas, places[name][0], places[name][1]) };
}

test("countries are shaded in people's violet by their lines", async ({ page, context }) => {
  const { api } = landing(dashboard("standin", "Places", [geo("places", "country")]), () => [country("GB", 30), country("US", 12), country("SE", 5)], () => ({ credit: DBIP }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  const map = await mapOf(page, "places");
  expect(Object.keys(map.places).sort()).toEqual(["GB", "SE", "US"]);
  expect(await map.of("GB")).toBe(RAMP[4]);
  expect(await map.of("SE")).toBe(RAMP[0]);
  expect(RAMP.slice(1, 4)).toContain(await map.of("US"));
  // France has no lines: it is land.
  expect(await map.at(2.5, 46.5)).toBe(LAND);
  await expect(panel(page, "places").locator("ol.places li")).toHaveText(["United Kingdom 30", "United States of America 12", "Sweden 5"]);
  expect(await violations(page)).toEqual([]);
});

test("places are drawn whatever the server's own database is now", async ({ page, context }) => {
  let said: Enrichers = "none";
  const { api } = landing(dashboard("standin", "Places", [geo("places", "country")]), () => [country("GB", 30), country("US", 12), country("SE", 5), country("", 6)], () => said);
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  // What the server's lookups are now is the title of the line of places not known: a note for
  // whoever asks, not a line of the panel. A database that could not be read is said, as its credit is not known.
  for (const [given, words, shown] of [
    ["none", "This server looks up no places now: these came with the rows.", []],
    ["fails", "The server's place database could not be read, so its credit is not known.", ["The server's place database could not be read, so its credit is not known."]],
  ] as const) {
    said = given;
    await page.goto("about:blank");
    await open(page, heldAt);
    await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
    const map = await mapOf(page, "places");
    expect(await map.of("GB"), given).toBe(RAMP[4]);
    await expect(panel(page, "places").locator(".geo-unknown")).toHaveText("6 lines from places not known");
    await expect(panel(page, "places").locator(".geo-unknown")).toHaveAttribute("title", words);
    await expect(panel(page, "places").locator(".geo-said")).toHaveText([...shown]);
    await expect(page.getByRole("link", { name: DBIP.text })).toHaveCount(0);
  }
  expect(await violations(page)).toEqual([]);
});

test("the busiest places are listed whole, each with a violet bar of its count, beside a map that takes the room left", async ({ page, context }) => {
  const doc = dashboard("standin", "Places", [{ ...geo("places", "country", { x: 0, y: 0, w: 9, h: 6 }), options: { by: "country", unit: "requests" } }]);
  const { api } = landing(doc, () => [country("GB", 11456), country("SE", 5823), country("US", 5793), country("", 6342)], () => "none");
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  const list = panel(page, "places").locator("ol.places");
  await expect(list).toHaveAttribute("aria-label", "The places with the most requests");
  await expect(list.locator("li")).toHaveText(["United Kingdom 11,456", "Sweden 5,823", "United States of America 5,793"]);
  // Each name whole, wrapped if it must be, never cut.
  const cut = await list.locator(".place-name").evaluateAll((els) => els.filter((e) => e.scrollWidth > e.clientWidth + 1 || e.scrollHeight > e.clientHeight + 1).map((e) => e.textContent));
  expect(cut).toEqual([]);
  // Each bar in violet, as long as its count against the most.
  const fills = await list.locator(".place-fill").evaluateAll((els) => els.map((e) => [e.getBoundingClientRect().width, (e.parentElement as HTMLElement).getBoundingClientRect().width, getComputedStyle(e).backgroundColor]));
  expect(fills).toHaveLength(3);
  for (const [i, share] of [1, 5823 / 11456, 5793 / 11456].entries()) {
    expect(Math.abs(Number(fills[i][0]) / Number(fills[i][1]) - share), `bar ${i}`).toBeLessThan(0.02);
    expect(fills[i][2]).toBe("rgb(167, 139, 250)");
  }
  // What has no place is one muted line, in what the panel counts.
  await expect(panel(page, "places").locator(".geo-unknown")).toHaveText("6,342 requests from places not known");
  await expect(panel(page, "places").locator(".notes")).toHaveCount(0);
  // The map takes the room the list leaves: more than half the panel, and tall enough to read.
  const [body, map] = [(await panel(page, "places").locator(".geo-body").boundingBox())!, (await panel(page, "places").locator(".geo-map").boundingBox())!];
  expect(map.width / body.width).toBeGreaterThanOrEqual(0.55);
  expect(map.height).toBeGreaterThanOrEqual(120);
  expect(await violations(page)).toEqual([]);
});

test("places by city are points sized by their lines", async ({ page, context }) => {
  const city = (name: string, lat: string, lon: string, count: number): Group => ({ by: { [CITY]: name, [LAT]: lat, [LON]: lon }, values: { count } });
  const { api } = landing(dashboard("standin", "Cities", [geo("places", "city")]), () => [city("Lisbon", "38.72", "-9.14", 40), city("São Paulo", "-23.55", "-46.63", 10), city("Nowhere", "", "", 3)], () => ({ credit: DBIP }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  const map = await mapOf(page, "places");
  // One point each of the two with coordinates; none for the one without.
  expect(Object.keys(map.places).sort()).toEqual(["Lisbon", "São Paulo"]);
  expect(RAMP).toContain(await map.of("Lisbon"));
  expect(RAMP).toContain(await map.of("São Paulo"));
  // Sized by count: Lisbon's point is wider than São Paulo's.
  const width = async (name: string) => {
    const [x, y] = map.places[name];
    let n = 0;
    for (let dx = -20; dx <= 20; dx++) if (RAMP.includes(await pixel(map.canvas, x + dx, y))) n += 1;
    return n;
  };
  expect(await width("Lisbon")).toBeGreaterThan(await width("São Paulo"));
  await expect(panel(page, "places").locator("ol.places li")).toHaveText(["Lisbon 40", "São Paulo 10", "Nowhere 3"]);
  await expect(panel(page, "places").locator(".notes")).toContainText("1 place with no coordinates");
  expect(await violations(page)).toEqual([]);
});

test("lines from places not named are counted and said", async ({ page, context }) => {
  const { api } = landing(dashboard("standin", "Places", [geo("places", "country")]), () => [country("PT", 40), country("", 12), country("BR", 10)], () => ({ credit: DBIP }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "places").locator(".geo-unknown")).toHaveText("12 lines from places not known");
  const map = await mapOf(page, "places");
  expect(Object.keys(map.places).sort()).toEqual(["BR", "PT"]);
  // The two outlines the world has no code for are not shaded by them: Somaliland is land.
  expect(await map.at(46, 9.5)).toBe(LAND);
  await expect(panel(page, "places").locator("ol.places li")).toHaveText(["Portugal 40", "Brazil 10"]);
  expect(await violations(page)).toEqual([]);
});

test("DB-IP is credited wherever its places are shown", async ({ page, context }) => {
  let said: Enrichers = { credit: DBIP };
  const { api } = landing(dashboard("standin", "Places", [geo("places", "country")]), () => [country("PT", 40)], () => said);
  await serve(context, api);
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  for (const where of [panel(page, "places"), page.locator("footer.page-foot")]) {
    const link = where.getByRole("link", { name: DBIP.text });
    await expect(link).toHaveAttribute("href", DBIP.link);
    await expect(link).toHaveAttribute("rel", "noopener noreferrer");
  }
  // On Explore's Logs too, as its places show there.
  await page.goto("about:blank");
  await open(page, `?view=logs&from=${F}&to=${V}&v=${V}&k=7`);
  await expect(page.locator("footer.page-foot").getByRole("link", { name: DBIP.text })).toHaveAttribute("href", DBIP.link);
  // A database with no credit: no credit, and no note.
  said = { credit: null };
  await page.goto("about:blank");
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  await expect(page.getByRole("link", { name: DBIP.text })).toHaveCount(0);
  await expect(panel(page, "places").locator(".geo-said")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("a range past retention is said, not mapped", async ({ page, context }) => {
  const { api } = landing(dashboard("standin", "Places", [geo("places", "country")]), () => [country("GB", 30), country("SE", 5)], () => ({ credit: DBIP }), { availableFrom: F + 5n * MINUTE });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(panel(page, "places")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "places")).toContainText("rows before the server's retention are gone");
  const figure = panel(page, "places").locator("figure.geo");
  await expect(figure).toHaveAttribute("data-geo", /./);
  await expect(figure).toHaveAttribute("data-place", "{}");
  const [x0, ax, y0, ay] = (await figure.getAttribute("data-geo"))!.split(",").map(Number);
  expect(await pixel(figure.locator("canvas").first(), x0 + ax * -1.5, y0 + ay * 53)).toBe(LAND);
  await expect(panel(page, "places").locator("ol.places li")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("the map claims the places with the most only where its answer establishes them, and a place only from a place's field", async ({ page, context }) => {
  const six = [country("SE", 1), country("PT", 2), country("BR", 3), country("FR", 4), country("GB", 5), country("US", 60)];
  const at = (x: number, y: number) => ({ x, y, w: 12, h: 6 });
  const panels = [
    // Sorted least first, and whole: the busiest is the answer's last.
    { ...geo("asc", "country", at(0, 0)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY], agg: ["count"], sort: "count:asc", limit: 250, text: "asc" }] },
    // Cut, and in no order but the groups': not the busiest.
    { ...geo("unsorted", "country", at(12, 0)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY], agg: ["count"], limit: 6, text: "unsorted" }] },
    // Cut, least first: the fewest, said as the fewest.
    { ...geo("fewest", "country", at(0, 6)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY], agg: ["count"], sort: "count:asc", limit: 6, text: "fewest" }] },
    // A route named US is not a country, and an average is not a count of lines.
    { ...geo("route", "country", at(12, 6)), queries: [{ id: "q", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", text: "route" }] },
    { ...geo("avg", "country", at(0, 12)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY], agg: ["avg:attr.ms"], sort: "avg:attr.ms:desc", text: "avg" }] },
  ];
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Places", panels)] } } }, (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers({ credit: DBIP });
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (text === "route") return statsAnswer(url, [{ by: { "attr.route": "US" }, values: { count: 9 } }]);
    if (text === "avg") return statsAnswer(url, six.map((g) => ({ by: g.by, values: { "avg:attr.ms": g.values.count } })));
    if (text === "unsorted") return statsAnswer(url, [...six].sort((a, b) => (a.by![COUNTRY] < b.by![COUNTRY] ? -1 : 1)), { truncated: true });
    return statsAnswer(url, six, { truncated: text === "fewest" });
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1400 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(5);
  const list = (id: string) => panel(page, id).locator("ol.places");
  // Whole, it is ranked here: the busiest first, whatever the answer's order.
  await expect(list("asc")).toHaveAttribute("aria-label", "The places with the most lines");
  await expect(list("asc").locator("li")).toHaveText(["United States of America 60", "United Kingdom 5", "France 4", "Brazil 3", "Portugal 2"]);
  // Cut short with no sort: the first by name, and said so.
  await expect(list("unsorted")).not.toHaveAttribute("aria-label", /most/);
  await expect(panel(page, "unsorted").locator(".notes")).toContainText("These are the first 6 places by name, not the busiest: give the query a sort by count:desc.");
  // Cut short least first: the fewest.
  await expect(list("fewest")).toHaveAttribute("aria-label", "The places with the fewest lines");
  await expect(list("fewest").locator("li").first()).toHaveText("Sweden 1");
  // Neither a route nor an average is shaded or listed.
  for (const id of ["route", "avg"]) {
    await expect(panel(page, id).locator("figure.geo")).toHaveAttribute("data-place", "{}");
    await expect(list(id)).toHaveCount(0);
  }
  await expect(panel(page, "route").locator(".notes")).toContainText(`a map by country reads groups by ${COUNTRY}`);
  await expect(panel(page, "avg").locator(".notes")).toContainText("a map is shaded by its lines' count");
  expect(await violations(page)).toEqual([]);
});

test("a map adds up each place's groups before it ranks and shades them, and reads a bare sort as the server does", async ({ page, context }) => {
  const route = (iso: string, path: string, count: number): Group => ({ by: { [COUNTRY]: iso, "attr.route": path }, values: { count } });
  const at = (x: number, y: number) => ({ x, y, w: 12, h: 6 });
  const panels = [
    // Grouped by country and route, whole: the US's two routes are one country of 12.
    { ...geo("routes", "country", at(0, 0)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY, "attr.route"], agg: ["count"], sort: "count:desc", limit: 250, text: "routes" }] },
    // The same, cut short: a country's count is not known, so nothing is mapped.
    { ...geo("cut", "country", at(12, 0)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY, "attr.route"], agg: ["count"], sort: "count:desc", limit: 3, text: "cut" }] },
    // A bare `count` sorts ascending, as the server sorts: cut, these are the fewest.
    { ...geo("bare", "country", at(0, 6)), queries: [{ id: "q", kind: "log-stats", by: [COUNTRY], agg: ["count"], sort: "count", limit: 2, text: "bare" }] },
  ];
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Places", panels)] } } }, (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers({ credit: DBIP });
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (text === "bare") return statsAnswer(url, [country("SE", 1), country("PT", 2)], { truncated: true });
    return statsAnswer(url, [route("FR", "/x", 10), route("US", "/a", 6), route("US", "/b", 6)], { truncated: text === "cut" });
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1400 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  const list = (id: string) => panel(page, id).locator("ol.places");
  await expect(list("routes")).toHaveAttribute("aria-label", "The places with the most lines");
  await expect(list("routes").locator("li")).toHaveText(["United States of America 12", "France 10"]);
  const map = await mapOf(page, "routes");
  expect(Object.keys(map.places).sort()).toEqual(["FR", "US"]);
  expect(await map.of("US")).toBe(RAMP[4]);
  expect(await map.of("FR")).toBe(RAMP[0]);
  await expect(panel(page, "cut").locator("figure.geo")).toHaveAttribute("data-place", "{}");
  await expect(list("cut")).toHaveCount(0);
  await expect(panel(page, "cut").locator(".notes")).toContainText("the answer was cut short and its groups are by more than the place, so no place's count is known: group by attr.geo.country.iso_code alone");
  await expect(list("bare")).toHaveAttribute("aria-label", "The places with the fewest lines");
  await expect(panel(page, "bare").locator(".notes")).not.toContainText("by name");
  expect(await violations(page)).toEqual([]);
});

test("a cut answer is ranked as the server's only when each of its groups is one place shown", async ({ page, context }) => {
  const at = (x: number, y: number) => ({ x, y, w: 12, h: 6 });
  const cities = (id: string, by: string[], text: string) => ({ ...geo(id, "city", at(x(id), y(id))), queries: [{ id: "q", kind: "log-stats", by, agg: ["count"], sort: "count:desc", limit: 2, text }] });
  const order = ["lat", "nolon", "whole"];
  const x = (id: string) => (order.indexOf(id) % 2) * 12;
  const y = (id: string) => Math.floor(order.indexOf(id) / 2) * 6;
  const panels = [
    // By city and latitude: a city's groups are one place by name, and a second Springfield of 6 may be cut off.
    cities("lat", [CITY, LAT], "lat"),
    // By city, latitude and longitude, but the server gives no longitude: two Springfields are one place by name.
    cities("nolon", [CITY, LAT, LON], "nolon"),
    // By city alone: each group is one place under this map's key, the server's ranking stands.
    cities("whole", [CITY], "whole"),
  ];
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Cities", panels)] } } }, (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers({ credit: DBIP });
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (text === "lat") return statsAnswer(url, [{ by: { [CITY]: "Paris", [LAT]: "48.85" }, values: { count: 10 } }, { by: { [CITY]: "Springfield", [LAT]: "39.80" }, values: { count: 6 } }], { truncated: true });
    if (text === "nolon")
      return statsAnswer(url, [{ by: { [CITY]: "Springfield", [LAT]: "39.80", [LON]: "" }, values: { count: 6 } }, { by: { [CITY]: "Springfield", [LAT]: "37.20", [LON]: "" }, values: { count: 6 } }], { truncated: true });
    return statsAnswer(url, [{ by: { [CITY]: "Paris" }, values: { count: 10 } }, { by: { [CITY]: "Lisbon" }, values: { count: 6 } }], { truncated: true });
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1400 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  for (const id of ["lat", "nolon"]) {
    await expect(panel(page, id).locator("ol.places")).toHaveCount(0);
    await expect(panel(page, id).locator(".notes")).toContainText("no place's count is known");
  }
  await expect(panel(page, "lat").locator(".notes")).toContainText(`group by ${CITY} alone, or raise the query's limit`);
  await expect(panel(page, "whole").locator("ol.places")).toHaveAttribute("aria-label", "The places with the most lines");
  await expect(panel(page, "whole").locator("ol.places li")).toHaveText(["Paris 10", "Lisbon 6"]);
});

test("a cut answer is ranked only where no group cut off could come to a place shown", async ({ page, context }) => {
  const at = (x: number, y: number) => ({ x, y, w: 12, h: 6 });
  const cities = (id: string, grid: ReturnType<typeof at>) => ({ ...geo(id, "city", grid), queries: [{ id: "q", kind: "log-stats", by: [CITY, LAT, LON], agg: ["count"], sort: "count:desc", limit: 2, text: id }] });
  const panels = [
    // A Springfield with a latitude and no longitude is shown by its name: a second one, of 6, cut off, would come to it.
    cities("onelat", at(0, 0)),
    // A Springfield with no coordinates at all: one cut off with a latitude would come to it too.
    cities("bare", at(12, 0)),
  ];
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Cities", panels)] } } }, (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers({ credit: DBIP });
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const paris = { by: { [CITY]: "Paris", [LAT]: "48.85", [LON]: "2.35" }, values: { count: 10 } };
    const text = url.searchParams.get("text");
    if (text === "onelat") return statsAnswer(url, [paris, { by: { [CITY]: "Springfield", [LAT]: "39.80", [LON]: "" }, values: { count: 6 } }], { truncated: true });
    return statsAnswer(url, [paris, { by: { [CITY]: "Springfield", [LAT]: "", [LON]: "" }, values: { count: 6 } }], { truncated: true });
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1400 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  for (const id of ["onelat", "bare"]) {
    await expect(panel(page, id).locator("ol.places")).toHaveCount(0);
    await expect(panel(page, id).locator("figure.geo")).toHaveAttribute("data-place", "{}");
    await expect(panel(page, id).locator(".notes")).toContainText("its groups are by coordinates");
    await expect(panel(page, id).locator(".notes")).toContainText("no place's count is known");
  }
});

test("coordinates written apart are one place: a cut answer by coordinates gives no count, and a whole one adds them up", async ({ page, context }) => {
  const at = (x: number, y: number) => ({ x, y, w: 12, h: 6 });
  const cities = (id: string, grid: ReturnType<typeof at>, limit: number) => ({ ...geo(id, "city", grid), queries: [{ id: "q", kind: "log-stats", by: [CITY, LAT, LON], agg: ["count"], sort: "count:desc", limit, text: id }] });
  const panels = [cities("cut", at(0, 0), 2), cities("whole", at(12, 0), 250)];
  const groups = [
    { by: { [CITY]: "Paris", [LAT]: "48.85", [LON]: "2.35" }, values: { count: 10 } },
    // The server groups these two apart, as their strings differ; the map reads one point.
    { by: { [CITY]: "Springfield", [LAT]: "39.8", [LON]: "-89.6" }, values: { count: 6 } },
    { by: { [CITY]: "Springfield", [LAT]: "39.80", [LON]: "-89.6" }, values: { count: 6 } },
  ];
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Cities", panels)] } } }, (url) => {
    if (url.pathname === "/v1/enrichers") return enrichers({ credit: DBIP });
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    return url.searchParams.get("text") === "cut" ? statsAnswer(url, groups.slice(0, 2), { truncated: true }) : statsAnswer(url, groups);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1400 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // Cut: Springfield's other group may be past the cut, so neither a count nor a ranking is shown.
  await expect(panel(page, "cut").locator("ol.places")).toHaveCount(0);
  await expect(panel(page, "cut").locator("figure.geo")).toHaveAttribute("data-place", "{}");
  await expect(panel(page, "cut").locator(".notes")).toContainText("the answer was cut short");
  await expect(panel(page, "cut").locator(".notes")).toContainText(`group by ${CITY} alone, or raise the query's limit`);
  // Whole: added up by the map's own key.
  await expect(panel(page, "whole").locator("ol.places li")).toHaveText(["Springfield 12", "Paris 10"]);
});

test("the world is read only when a geo panel is drawn", async ({ page, context }) => {
  const stat = { id: "rate", type: "stat", title: "rate", grid: { x: 0, y: 0, w: 6, h: 4 }, options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "log-stats", agg: ["count"] }] };
  const { api } = landing(dashboard("standin", "No map", [stat]), () => [{ values: { count: 3 } }], () => ({ credit: DBIP }));
  await serve(context, api);
  const worlds: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("world-110m")) worlds.push(r.url());
  });
  await open(page, heldAt);
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await page.waitForTimeout(300);
  expect(worlds).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("a country without an outline keeps its name in the list", async ({page, context}) => {
  const {api} = landing(dashboard("standin", "Places", [geo("places","country")]), () => [country("SG", 12)], () => "none");
  await serve(context, api);
  await open(page, heldAt);
  await expect(panel(page, "places").locator(".place-name")).toHaveText("Singapore");
});

import { expect, test, type Page } from "@playwright/test";
import { ORIGIN, Status, buildOnce, serve } from "./mock";
import type { Spec, SpecSeries } from "./harness/harness";

// The chart, drawn by tests/harness from data given here. Times are T plus seconds, shown in UTC.
test.use({ timezoneId: "UTC" });

const T = 1_800_000_000_000_000_000n; // 15 Jan 2027, 08:00:00 UTC
const at = (seconds: number) => String(T + BigInt(Math.round(seconds * 1e9)));
const S = (seconds: number) => String(BigInt(seconds) * 1_000_000_000n);
// The page's one series palette, five colours: dash/palette.ts, which tests/look.spec.ts holds the chart to.
const PALETTE = ["#3b9eff", "#a3e635", "#e879f9", "#22d3ee", "#fb923c"];
const rgb = (hex: string) => `rgb(${parseInt(hex.slice(1, 3), 16)}, ${parseInt(hex.slice(3, 5), 16)}, ${parseInt(hex.slice(5, 7), 16)})`;

async function draw(page: Page, specs: Spec[]) {
  await page.evaluate((s) => window.harness.render(s), specs);
}

test.beforeAll(async () => {
  await buildOnce();
});

test.beforeEach(async ({ page, context }) => {
  await serve(context, () => new Status(404, "the harness asks nothing"));
  await page.goto(`${ORIGIN}/harness`);
  await expect(page.locator("body[data-ready=yes]")).toHaveCount(1);
});

// Alpha: resource buckets of 15 s: 1, a true zero, 2, nothing, 3, 4, then nothing to the end.
// Beta: app instants every 30 s: 5, nothing, 7, and no point after 60 s.
const alpha: SpecSeries = { key: "a", label: "Alpha", grid: "bucket", width: S(15), points: [[at(0), 1], [at(15), 0], [at(30), 2], [at(45), null], [at(60), 3], [at(75), 4], [at(90), null], [at(105), null]] };
const beta: SpecSeries = { key: "b", label: "Beta", grid: "instant", width: S(30), points: [[at(0), 5], [at(30), null], [at(60), 7]] };
const values = (v: number): Spec => ({ id: "values", title: "Values", from: at(0), to: at(120), v: at(v), series: [alpha, beta] });

// Each row: its time, Alpha's and Beta's reading there, by time and interval.
const ROWS: [string, string, string][] = [
  ["08:00:00", "1.00", "5.00"],
  ["08:00:00 to 08:00:15", "1.00", "5.00"],
  ["08:00:15 to 08:00:30", "0.00", "5.00"],
  ["08:00:30", "2.00", "no value"],
  ["08:00:30 to 08:00:45", "2.00", "no value"],
  ["08:00:45 to 08:01:00", "no value", "no value"],
  ["08:01:00", "3.00", "7.00"],
  ["08:01:00 to 08:01:15", "3.00", "7.00"],
  ["08:01:15 to 08:01:30", "4.00", "7.00"],
  ["08:01:30 to 08:01:45", "no value", "no value"],
  ["08:01:45 to 08:02:00", "no value", "no value"],
];

test("a series with a gap is drawn as two paths, and a true zero is a point on the line", async ({ page }) => {
  await draw(page, [values(120)]);
  const chart = page.locator('[data-chart="values"]');
  const a = chart.locator('[data-series="a"] path.line');
  await expect(a).toHaveCount(2);
  // The first run holds 1, 0 and 2: three points, the zero among them.
  const d = await a.first().getAttribute("d");
  expect(d!.match(/[ML]/g)).toHaveLength(3);
  // Beta's readings stand alone, each between gaps: points, not one line through the gap.
  await expect(chart.locator('[data-series="b"] path.line')).toHaveCount(0);
  await expect(chart.locator('[data-series="b"] .lone')).toHaveCount(2);
});

test("the table reads every value by its time and interval: a zero, a gap, an all-absent row, two grids", async ({ page }) => {
  await draw(page, [values(120)]);
  const chart = page.locator('[data-chart="values"]');
  await chart.getByText("Show as a table").click();
  const rows = chart.locator(".chart-table tbody tr");
  await expect(rows).toHaveCount(ROWS.length);
  for (const [i, [time, a, b]] of ROWS.entries()) {
    await expect(rows.nth(i).locator("th, td")).toHaveText([time, a, b]);
  }
  // A row where nothing is known is marked so, and kept.
  await expect(chart.locator(".chart-table tbody tr.absent")).toHaveCount(3);
});

test("the crosshair reads the same values as the table, by keyboard and by pointer", async ({ page }) => {
  await draw(page, [values(120)]);
  const chart = page.locator('[data-chart="values"]');
  const plot = chart.locator(".plot > svg");
  await plot.focus();
  await page.keyboard.press("Home");
  const tip = chart.locator(".tooltip");
  for (const [i, [time, a, b]] of ROWS.entries()) {
    if (i > 0) await page.keyboard.press("ArrowRight");
    await expect(tip.locator(".tooltip-time")).toHaveText(time);
    await expect(tip.locator(".tooltip-row strong")).toHaveText([a, b]);
  }
  // The pointer over the all-absent stretch at 08:00:52 reads the same row.
  const box = (await plot.locator(".plot-area").boundingBox())!;
  await page.mouse.move(box.x + box.width * (52.5 / 120), box.y + box.height / 2);
  await expect(tip.locator(".tooltip-time")).toHaveText("08:00:45 to 08:01:00");
  await expect(tip.locator(".tooltip-row strong")).toHaveText(["no value", "no value"]);
});

test("the headline reads V the same way, and a reading older than V shows its own time", async ({ page }) => {
  const latest = page.getByTestId("values-latest");
  await draw(page, [values(25)]);
  await expect(latest).toHaveText("Alpha 0.00 at V; Beta 5.00 at V");
  // Nothing in V's own bucket or step: the last reading, with its own time.
  await draw(page, [values(50)]);
  await expect(latest).toHaveText("Alpha 2.00 from 08:00:30 to 08:00:45, 5 s before V; Beta 5.00 at 08:00:00, 50 s before V");
  // A trailing gap, and an instant series that stopped: neither is read as current.
  await draw(page, [values(120)]);
  await expect(latest).toHaveText("Alpha 4.00 from 08:01:15 to 08:01:30, 30 s before V; Beta 7.00 at 08:01:00, 60 s before V");
  // Nothing at all before V.
  await draw(page, [{ ...values(120), series: [{ ...alpha, points: alpha.points.map(([t]) => [t, null]) }] }]);
  await expect(page.getByTestId("values-note")).toContainText("No values");
});

test("refused, truncated and retention-cut answers are said beside the chart", async ({ page }) => {
  await draw(page, [{ ...values(120), incomplete: { refused: ["a histogram with more than 200 bounds"], truncated: true, availableFrom: at(30) } }]);
  const notes = page.locator('[data-chart="values"] .chart-notes');
  await expect(notes).toContainText("The server refused part of this question: a histogram with more than 200 bounds.");
  await expect(notes).toContainText("The server cut this answer short");
  await expect(notes).toContainText("Before 08:00:30 is past the server's retention");
  await expect(page.locator('[data-chart="values"] .retention')).toHaveCount(1);
  // Said even when nothing is left to draw.
  await draw(page, [{ ...values(120), series: [], incomplete: { truncated: true } }]);
  await expect(notes).toContainText("The server cut this answer short");
});

const level = (key: string, label: string, value: number): SpecSeries => ({ key, label, grid: "bucket", width: S(15), points: Array.from({ length: 8 }, (_, i) => [at(i * 15), value + (i % 2) * 0.1] as [string, number]) });
const names = ["One", "Two", "Three", "Four", "Five", "Six", "Seven"];
const many = (n: number): Spec => ({ id: "many", title: "Many", from: at(0), to: at(120), v: at(120), series: names.slice(0, n).map((name, i) => level(`s${i}`, name, (i + 1) * 2)) });

test("each series has the palette's colour in order, its own dash, and its label at the end", async ({ page }) => {
  await draw(page, [many(4)]);
  const chart = page.locator('[data-chart="many"]');
  const dashes = new Set<string>();
  for (let i = 0; i < 4; i++) {
    const line = chart.locator(`[data-series="s${i}"] path.line`).first();
    await expect(line).toHaveAttribute("stroke", PALETTE[i]);
    dashes.add((await line.getAttribute("stroke-dasharray")) ?? "solid");
  }
  expect(dashes.size).toBe(4);
  await expect(chart.locator(".end-label text")).toHaveText(["Four", "Three", "Two", "One"]);
  await expect(chart.locator(".legend li")).toHaveText(["One", "Two", "Three", "Four"]);
  // No text wears a series colour.
  const colours = await chart.evaluate((el) => {
    const out: string[] = [];
    for (const node of el.querySelectorAll("*")) {
      const own = [...node.childNodes].some((c) => c.nodeType === Node.TEXT_NODE && c.textContent!.trim() !== "");
      if (own) {
        const s = getComputedStyle(node);
        out.push(s.color, s.fill);
      }
    }
    return out;
  });
  for (const hex of PALETTE) expect(colours).not.toContain(rgb(hex));
});

test("past four series the ends go unlabelled; past five the rest are listed beside the chart, not drawn", async ({ page }) => {
  await draw(page, [many(5)]);
  const chart = page.locator('[data-chart="many"]');
  await expect(chart.locator(".end-label")).toHaveCount(0);
  await expect(chart.locator(".legend li")).toHaveCount(5);
  // The fifth series wears the palette's last colour and its own dash.
  await expect(chart.locator('[data-series="s4"] path.line').first()).toHaveAttribute("stroke", PALETTE[4]);
  await expect(chart.locator('[data-series="s4"] path.line').first()).toHaveAttribute("stroke-dasharray", "4 3");
  await draw(page, [many(7)]);
  await expect(chart.locator("[data-series]")).toHaveCount(5);
  // The five largest are drawn, in their own order and colours; the two smallest are listed.
  await expect(chart.locator('[data-series="s0"]')).toHaveCount(0);
  await expect(chart.locator('[data-series="s1"]')).toHaveCount(0);
  await expect(chart.locator('[data-series="s2"] path.line').first()).toHaveAttribute("stroke", PALETTE[0]);
  await expect(chart.locator('[data-series="s6"] path.line').first()).toHaveAttribute("stroke", PALETTE[4]);
  await expect(chart.locator(".chart-rest")).toContainText("One");
  await expect(chart.locator(".chart-rest")).toContainText("Two");
  // One series has no legend: the title names it.
  await draw(page, [many(1)]);
  await expect(chart.locator(".legend")).toHaveCount(0);
});

test("stacked areas break where a layer below has no value", async ({ page }) => {
  const layer = (key: string, label: string, gapAt: number | null): SpecSeries => ({ key, label, grid: "bucket", width: S(15), points: Array.from({ length: 8 }, (_, i) => [at(i * 15), i === gapAt ? null : 1] as [string, number | null]) });
  await draw(page, [{ id: "stack", title: "Stack", from: at(0), to: at(120), v: at(120), form: "stacked", series: [layer("x", "Bottom", null), layer("y", "Middle", 3), layer("z", "Top", null)] }]);
  const chart = page.locator('[data-chart="stack"]');
  await expect(chart.locator('[data-series="x"] path.area')).toHaveCount(1);
  await expect(chart.locator('[data-series="y"] path.area')).toHaveCount(2);
  // The top's place in the stack is not known where the middle has nothing.
  await expect(chart.locator('[data-series="z"] path.area')).toHaveCount(2);
  await chart.locator(".plot > svg").focus();
  await page.keyboard.press("Home");
  for (let i = 0; i < 3; i++) await page.keyboard.press("ArrowRight");
  await expect(chart.locator(".tooltip .tooltip-row strong")).toHaveText(["1.00", "no value", "1.00"]);
  await expect(chart.locator(".tooltip .tooltip-total")).toHaveText("Total not known: Middle has no value");
});

test("a stack of seven totals all seven, and its tooltip and table hold the two not drawn", async ({ page }) => {
  // Seven status codes, each 1 request a second.
  const code = (i: number): SpecSeries => ({ key: `c${i}`, label: `${200 + i}`, grid: "bucket", width: S(15), points: Array.from({ length: 8 }, (_, n) => [at(n * 15), 1] as [string, number]) });
  await draw(page, [{ id: "codes", title: "By status", from: at(0), to: at(120), v: at(120), form: "stacked", series: Array.from({ length: 7 }, (_, i) => code(i)) }]);
  const chart = page.locator('[data-chart="codes"]');
  await expect(chart.locator("[data-series]")).toHaveCount(5);
  await expect(chart.locator(".chart-rest")).toContainText("205");
  await expect(chart.locator(".chart-rest")).toContainText("206");
  const plot = chart.locator(".plot > svg");
  await plot.focus();
  await page.keyboard.press("Home");
  await expect(chart.locator(".tooltip .tooltip-total")).toHaveText("Total 7.00, including 2 series not drawn");
  await expect(chart.locator(".tooltip .tooltip-row")).toHaveCount(7);
  await expect(chart.locator(".tooltip .tooltip-row").last()).toContainText("206, not drawn");
  await expect(plot).toHaveAttribute("aria-valuetext", /206, not drawn 1\.00/);
  // The table has a column for each of the seven, the two not drawn said.
  await chart.getByText("Show as a table").click();
  const head = chart.locator(".chart-table thead th");
  await expect(head).toHaveCount(8);
  await expect(head.last()).toHaveText("206, not drawn");
  await expect(chart.locator(".chart-table tbody tr").first().locator("td")).toHaveText(Array.from({ length: 7 }, () => "1.00"));
});

test("the crosshair is shared by the charts of a view, and a drag sets the page's range", async ({ page }) => {
  await draw(page, [values(120), { ...many(2), id: "other" }]);
  const plot = page.locator('[data-chart="values"] .plot-area');
  const box = (await plot.boundingBox())!;
  await page.mouse.move(box.x + box.width * (60 / 120), box.y + box.height / 2);
  const here = await page.locator('[data-chart="values"] .crosshair').getAttribute("data-t");
  await expect(page.locator('[data-chart="other"] .crosshair')).toHaveAttribute("data-t", here!);
  // The tooltip is shown on the chart under the pointer only.
  await expect(page.locator('[data-chart="other"] .tooltip')).toHaveCount(0);
  await page.mouse.move(box.x + box.width * 0.25, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width * 0.5, box.y + box.height / 2, { steps: 5 });
  await page.mouse.move(box.x + box.width * 0.75, box.y + box.height / 2, { steps: 5 });
  await page.mouse.up();
  const zooms = await page.evaluate(() => window.harness.zooms);
  expect(zooms).toHaveLength(1);
  const [from, to] = zooms[0].map((t) => Number(BigInt(t) - T) / 1e9);
  expect(from).toBeCloseTo(30, 0);
  expect(to).toBeCloseTo(90, 0);
});

test("the tooltip is reached by keyboard and closed by Escape", async ({ page }) => {
  await draw(page, [values(120)]);
  const chart = page.locator('[data-chart="values"]');
  await page.keyboard.press("Tab");
  await expect(chart.locator(".plot > svg")).toBeFocused();
  // Focus starts at the row nearest V.
  await expect(chart.locator(".tooltip .tooltip-time")).toHaveText("08:01:45 to 08:02:00");
  await page.keyboard.press("ArrowLeft");
  await expect(chart.locator(".tooltip .tooltip-time")).toHaveText("08:01:30 to 08:01:45");
  await expect(chart.locator(".plot > svg")).toHaveAttribute("aria-valuetext", /08:01:30 to 08:01:45: Alpha no value, Beta no value/);
  await page.keyboard.press("Escape");
  await expect(chart.locator(".tooltip")).toHaveCount(0);
});

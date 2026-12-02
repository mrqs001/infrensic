import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Request } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { END, HOUR, MINUTE, ORIGIN, SECOND, WEB, open, selection, serve, world } from "./mock";

// The shell: the top bar, the band, the navigation, and time in the address. Most cases are
// answered by the test (tests/mock.ts), to control K, slow answers and times past 2^53; the last
// ones are on the fixture server.

const params = (page: Page) => new URL(page.url()).searchParams;
const sel = encodeURIComponent(selection(WEB));

/** Every chart, and the band, are of this range. */
async function expectRange(page: Page, from: bigint, to: bigint) {
  // This fixture draws the band and, for a selected workload, its three charts after their read.
  const count = params(page).has("sel") ? 4 : 1;
  const ranged = page.locator("figure.chart, .band");
  await expect(ranged).toHaveCount(count);
  await expect(page.locator(`:is(figure.chart, .band)[data-from="${from}"][data-to="${to}"]`)).toHaveCount(count);
}

async function dragAcross(page: Page, selector: string, start: number, end: number) {
  const box = (await page.locator(selector).boundingBox())!;
  await page.mouse.move(box.x + box.width * start, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width * ((start + end) / 2), box.y + box.height / 2, { steps: 4 });
  await page.mouse.move(box.x + box.width * end, box.y + box.height / 2, { steps: 4 });
  await page.mouse.up();
}

test.describe("with answers given by the test", () => {
  test("the range picker changes the address and every chart's range", async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    await open(page, `?view=map&sel=${sel}`);
    await expect(page.locator("figure.chart")).toHaveCount(3);
    await expectRange(page, END - HOUR, END);
    await page.getByRole("group", { name: "Range" }).getByRole("button", { name: "6 h" }).click();
    await expect.poll(() => params(page).get("range")).toBe("6h");
    await expectRange(page, END - 6n * HOUR, END);
    const asked = w.asked.filter((u) => u.pathname === "/v1/metrics").at(-1)!;
    expect([asked.searchParams.get("from"), asked.searchParams.get("to")]).toEqual([String(END - 6n * HOUR), String(END)]);
    await expect(page.getByRole("group", { name: "Range" }).getByRole("button", { name: "6 h" })).toHaveAttribute("aria-pressed", "true");
  });

  test("a drag on the band zooms, and z and Back return to the range before", async ({ page, context }) => {
    await serve(context, world().api);
    await open(page, `?view=map&sel=${sel}`);
    await expectRange(page, END - HOUR, END);
    await dragAcross(page, ".band-plot", 0.25, 0.5);
    await expect.poll(() => params(page).get("from")).not.toBeNull();
    const from = BigInt(params(page).get("from")!);
    const to = BigInt(params(page).get("to")!);
    // A quarter of the hour, frozen at the K it was dragged at, V at its end: the old V is outside it.
    expect(Number(to - from) / 1e9).toBeCloseTo(900, -1);
    expect(params(page).get("k")).toBe("4242");
    expect(params(page).get("v")).toBe(String(to));
    await expectRange(page, from, to);
    await page.keyboard.press("z");
    await expect.poll(() => params(page).get("range")).toBe("1h");
    expect(params(page).get("from")).toBeNull();
    await expectRange(page, END - HOUR, END);
    await dragAcross(page, ".band-plot", 0.5, 0.75);
    await expect.poll(() => params(page).get("from")).not.toBeNull();
    await page.goBack();
    await expect.poll(() => params(page).get("range")).toBe("1h");
    await expectRange(page, END - HOUR, END);
  });

  test("[ and ] move V by a step without moving any chart's range", async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    await open(page, `?view=map&sel=${sel}`);
    await expectRange(page, END - HOUR, END);
    await page.keyboard.press("[");
    // V moved one step of the hour, 15 s: the page is held where it was, its range unmoved.
    await expect.poll(() => params(page).get("v")).toBe(String(END - 15n * SECOND));
    expect([params(page).get("from"), params(page).get("to"), params(page).get("k")]).toEqual([String(END - HOUR), String(END), "4242"]);
    await expect(page.getByTestId("true-at")).toContainText(`.${String((END - 15n * SECOND) % SECOND).padStart(9, "0")}`);
    await expectRange(page, END - HOUR, END);
    await page.keyboard.press("[");
    await page.keyboard.press("[");
    await expect.poll(() => params(page).get("v")).toBe(String(END - 45n * SECOND));
    await expectRange(page, END - HOUR, END);
    // The map is asked at V; the charts keep their range and choose their members at V.
    await expect.poll(() => w.asked.some((u) => u.pathname === "/v1/graph" && u.searchParams.get("at") === String(END - 45n * SECOND))).toBe(true);
    await expect.poll(() => {
      const charted = w.asked.filter((u) => u.pathname === "/v1/metrics").at(-1)?.searchParams;
      return [charted?.get("from"), charted?.get("to"), charted?.get("members_at")];
    }).toEqual([String(END - HOUR), String(END), String(END - 45n * SECOND)]);
    // ] past the range's end stays at its end.
    for (let i = 0; i < 5; i++) await page.keyboard.press("]");
    await expect.poll(() => params(page).get("v")).toBe(String(END));
    await expectRange(page, END - HOUR, END);
    // Latest follows again, and asks the clock at once, not at the next tick.
    const newest = () => w.asked.filter((u) => u.pathname === "/v1/now").length;
    const before = newest();
    await page.getByRole("button", { name: "Latest" }).click();
    await expect.poll(() => params(page).get("range")).toBe("1h");
    await expect.poll(newest).toBe(before + 1);
    await expect(page.getByRole("button", { name: "Follow" })).toHaveAttribute("aria-pressed", "true");
  });

  test("a frozen link reopens exactly, past 2^53 and at K = 0; a following one keeps its length", async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    const from = 1_800_000_000_000_000_001n;
    const to = from + HOUR;
    const v = from + 1_234_567_890_123n;
    const address = `?view=map&from=${from}&to=${to}&v=${v}&k=0`;
    await open(page, address);
    await expect(page.getByTestId("known-at")).toContainText("the first 0 of 4242 records");
    expect(new URL(page.url()).search).toBe(address);
    await expect(page.getByTestId("true-at")).toContainText(`.${String(v % SECOND).padStart(9, "0")}`);
    await expect(page.getByTestId("shown-k")).toHaveText("K 0");
    await expect(page.getByRole("button", { name: "Follow" })).toHaveAttribute("aria-pressed", "false");
    // Every question is asked by that V and K, to the nanosecond.
    const graphAt = w.asked.find((u) => u.pathname === "/v1/graph" && u.searchParams.get("at") !== "newest")!;
    expect([graphAt.searchParams.get("at"), graphAt.searchParams.get("k")]).toEqual([String(v), "0"]);
    await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/metrics/host").length).toBe(2);
    for (const u of w.asked.filter((u) => u.pathname === "/v1/metrics/host")) expect([u.searchParams.get("from"), u.searchParams.get("to"), u.searchParams.get("k")]).toEqual([String(from), String(to), "0"]);
    await expectRange(page, from, to);

    // Opened in a new tab, the link has no token: the page asks for ui-link's, and keeps its place.
    await page.reload();
    await expect(page.getByRole("alert")).toContainText("opens from its link");
    await page.getByLabel("The link infr-server ui-link printed").fill(`${ORIGIN}/#token=another`);
    await page.getByRole("button", { name: "Open here" }).click();
    await expect(page.getByTestId("known-at")).toContainText("the first 0 of 4242 records");
    expect(new URL(page.url()).search).toBe(address);
    expect(page.url()).not.toContain("another");

    // Following: the address holds the length alone, and the range ends at the newest scan.
    await open(page, "?view=ports&range=6h");
    await expect(page.getByRole("region", { name: "Ports of alpha" })).toBeVisible();
    expect(new URL(page.url()).search).toBe("?view=ports&range=6h");
    await expectRange(page, END - 6n * HOUR, END);
    const ports = w.asked.filter((u) => u.pathname === "/v1/listeners").at(-1)!;
    expect([ports.searchParams.get("at"), ports.searchParams.get("k")]).toEqual([String(END), "4242"]);
  });

  test("the token never appears in the address after load, nor in history or a question's address", async ({ page, context }) => {
    const token = "s3cret-token-of-this-page";
    const seen: Request[] = [];
    page.on("request", (r) => seen.push(r));
    await serve(context, world().api);
    await open(page, `?view=map&sel=${sel}`, token);
    await expect(page.locator("figure.chart")).toHaveCount(3);
    expect(page.url()).not.toContain(token);
    expect(page.url()).not.toContain("#");
    await page.getByRole("group", { name: "Range" }).getByRole("button", { name: "15 min" }).click();
    await dragAcross(page, ".band-plot", 0.2, 0.6);
    await page.keyboard.press("[");
    await page.getByRole("link", { name: "Ports" }).click();
    for (let i = 0; i < 3; i++) {
      expect(page.url()).not.toContain(token);
      await page.goBack();
    }
    for (const r of seen) expect(r.url()).not.toContain(token);
  });

  test("one refresh asks every question with one K", async ({ page, context }) => {
    let refreshes = 0;
    let current: string | null = null;
    const wrong: string[] = [];
    const { api } = world(
      () => ({ at: END + BigInt(refreshes - 1) * 30n * SECOND, k: 1000n + BigInt(refreshes) }),
      (url) => {
        if (url.pathname === "/v1/now") {
          // The question that resolves K: the next ones of this refresh must ask with its answer's.
          refreshes += 1;
          current = String(1000 + refreshes);
          // What the server's enrichers are now is asked once a page load, of no K; so are the
          // map's kept places, which are configuration, not figures.
        } else if (url.pathname !== "/v1/enrichers" && url.pathname !== "/v1/map-places" && url.searchParams.get("k") !== current) wrong.push(`${url.pathname}?${url.searchParams}`);
        return undefined;
      },
    );
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, `?view=map&sel=${sel}`);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    await expect(page.locator('[data-chart="cpu"]')).toBeVisible();
    for (let i = 2; i <= 4; i++) {
      await page.clock.runFor(30_000);
      await expect(page.getByTestId("shown-k")).toHaveText(`K 1,00${i}`);
      await expect(page.locator('[data-chart="cpu"]')).toHaveAttribute("data-to", String(END + BigInt(i - 1) * 30n * SECOND));
    }
    expect(refreshes).toBe(4);
    expect(wrong).toEqual([]);
  });

  test("over 120 ticks, with a slow answer and a filter edited, a panel has one question in flight and drops late answers", async ({ page, context }) => {
    test.setTimeout(120_000);
    let tick = 0;
    const held: { release: () => void; url: URL }[] = [];
    let holdNext = false;
    const { world: w, api } = world(
      () => ({ at: END + BigInt(tick) * 30n * SECOND, k: 5000n + BigInt(tick) }),
      async (url) => {
        if (url.pathname !== "/v1/app/logs") return undefined;
        const text = url.searchParams.get("text") ?? "";
        const k = url.searchParams.get("k");
        if (holdNext) {
          holdNext = false;
          await new Promise<void>((release) => held.push({ release, url }));
        }
        return { k: BigInt(k!), from: 0n, to: 0n, available_from: 0, cursor: null, ties: [], lines: [{ time_ns: END, observed_ns: END, severity: "INFO", severity_number: 9, event_name: "", body: `text=${text} k=${k}`, attrs: {}, resource: {}, service: "web", source_id: "1", trace_id: "", span_id: "", k: 1, ordinal: 0 }] };
      },
    );
    await serve(context, api);
    // Questions in flight, per panel, counted in the page: one is in flight from its fetch until
    // it lands or is cancelled. A panel is a path, and the host a band question is of.
    await page.addInitScript(() => {
      const w = window as unknown as { flying: Record<string, number>; most: Record<string, number> };
      w.flying = {};
      w.most = {};
      const fetched = window.fetch;
      window.fetch = (input: RequestInfo | URL, init?: RequestInit) => {
        const u = new URL(String(input), window.location.href);
        const key = `${u.pathname}${u.searchParams.get("producers") ?? ""}`;
        let done = false;
        const land = () => {
          if (!done) w.flying[key] -= 1;
          done = true;
        };
        w.flying[key] = (w.flying[key] ?? 0) + 1;
        w.most[key] = Math.max(w.most[key] ?? 0, w.flying[key]);
        init?.signal?.addEventListener("abort", land);
        return fetched(input, init).finally(land);
      };
    });
    const flying = () => page.evaluate(() => Object.values((window as unknown as { flying: Record<string, number> }).flying).reduce((a, b) => a + b, 0));
    const logsAsked = () => w.asked.filter((u) => u.pathname === "/v1/app/logs");
    const shown = page.locator("table.lines tbody td.body");

    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=logs");
    await expect(shown).toHaveText(["text= k=5000"]);
    for (tick = 1; tick <= 120; tick++) {
      if (tick === 40 || tick === 80) holdNext = true;
      const before = logsAsked().length;
      await page.clock.runFor(30_000);
      await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/now").length).toBe(tick + 1);
      if (tick === 41) {
        // The question held since tick 40 is in flight: this tick's refresh waits for it.
        await expect.poll(flying).toBe(1);
        await page.waitForTimeout(100);
        expect(logsAsked().length).toBe(before);
        // Then the filter is edited: the held question is superseded and cancelled.
        await page.getByLabel("Text in the line").fill("after");
        await page.getByLabel("Text in the line").press("Enter");
        await expect(shown).toHaveText(["text=after k=5041"]);
        // Its answer, given now, is late, and is not shown.
        held.shift()!.release();
        await page.waitForTimeout(200);
        await expect(shown).toHaveText(["text=after k=5041"]);
        continue;
      }
      if (tick === 81) {
        // Held since tick 80 with no edit: no refresh starts while it flies, and none stack up.
        await expect.poll(flying).toBe(1);
        await page.waitForTimeout(100);
        expect(logsAsked().length).toBe(before);
        continue;
      }
      if (tick === 82) {
        // Answered at last, after two ticks: shown, then one question for the newest K, not two.
        const asked = logsAsked().length;
        held.shift()!.release();
        await expect(shown).toHaveText(["text=after k=5082"]);
        expect(logsAsked().length - asked).toBe(1);
        continue;
      }
      if (tick === 40 || tick === 80) {
        await expect.poll(() => held.length).toBe(1);
        continue;
      }
      await expect(shown).toHaveText([`text=${tick > 41 ? "after" : ""} k=${5000 + tick}`]);
    }
    const most = await page.evaluate(() => (window as unknown as { most: Record<string, number> }).most);
    expect(Object.entries(most).filter(([, n]) => n > 1)).toEqual([]);
    expect(Object.keys(most)).toContain("/v1/app/logs");
    expect(logsAsked().length).toBeLessThanOrEqual(123);
    await expect(shown).toHaveText(["text=after k=5120"]);
  });

  test("/ focuses search, and a search finds a service and opens it", async ({ page, context }) => {
    await serve(context, world().api);
    await open(page, "?view=map");
    await expect(page.getByTestId("summary")).toHaveText("2 hosts, all covered");
    await page.keyboard.press("/");
    const search = page.getByRole("combobox", { name: "Search services, hosts and ports" });
    await expect(search).toBeFocused();
    await search.pressSequentially("web");
    await expect(page.getByRole("option", { name: /web\.service/ })).toBeVisible();
    await expect(page.getByRole("option", { name: /front\.service/ })).toHaveCount(0);
    await search.press("Enter");
    await expect(page.getByRole("complementary", { name: "web.service" })).toBeVisible();
    expect(params(page).get("sel")).toBe(selection(WEB));
    // Hosts and ports are found too.
    await page.keyboard.press("/");
    await search.fill("7001");
    await expect(page.getByRole("option", { name: /7001/ })).toBeVisible();
    await search.fill("beta");
    await expect(page.getByRole("option", { name: /beta/ })).toBeVisible();
  });

  test("axe finds nothing serious, and range, zoom and focus work from the keyboard", async ({ page, context }) => {
    await serve(context, world().api);
    await open(page, `?view=map&sel=${sel}`);
    await expect(page.locator("figure.chart")).toHaveCount(3);
    await expect(page.locator(".map-stage[data-laid-ms]")).toBeVisible();
    for (const view of ["map", "logs", "ports", "hosts", "services"]) {
      if (view !== "map") await page.getByRole("link", { name: view[0].toUpperCase() + view.slice(1) }).click();
      await expect(page.locator("main")).not.toBeEmpty();
      const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${view}: ${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
    }
    // The range, chosen by keyboard.
    await page.keyboard.press("/");
    for (let i = 0; i < 3; i++) await page.keyboard.press("Tab");
    await expect(page.getByRole("button", { name: "6 h" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect.poll(() => params(page).get("range")).toBe("6h");
    // Zoomed in around V on the band, and back with z.
    await page.locator(".band-plot").focus();
    await page.keyboard.press("+");
    await expect.poll(() => [params(page).get("from"), params(page).get("to")]).toEqual([String(END - 3n * HOUR), String(END)]);
    await page.keyboard.press("z");
    await expect.poll(() => params(page).get("range")).toBe("6h");
    await expect(page.locator(".band-plot")).toBeFocused();
    // Search closed by Escape gives focus back to where it was.
    const ports = page.getByRole("link", { name: "Ports" });
    await ports.focus();
    await page.keyboard.press("/");
    await page.keyboard.press("Escape");
    await expect(ports).toBeFocused();
    // A service opened from the keyboard, and closed by Escape, gives focus back to its button.
    await page.getByRole("link", { name: "Services" }).click();
    if (params(page).get("sel")) await page.getByRole("button", { name: "Back to every service" }).click();
    const opener = page.getByRole("region", { name: "Services at V" }).getByRole("button", { name: "front.service", exact: true });
    await opener.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("article", { name: "front.service" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("article")).toHaveCount(0);
    await expect(opener).toBeFocused();
  });

  test("repeated where, or, by and agg arrive as sent", async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    await page.route(`${ORIGIN}/v1/echo**`, (route) => route.fulfill({ contentType: "application/json", body: JSON.stringify([...new URL(route.request().url()).searchParams]) }));
    await page.goto(`${ORIGIN}/harness`);
    const sent = { where: ["attr.route=/a&b", "status>=500", "attr.q=x+y z%"], or: ["service=web", "service=fr#ont"], by: ["route", "status"], agg: ["count", "avg:duration_ms"], k: "0", from: "1800000000000000001" };
    const got = await page.evaluate((q) => window.harness.echo("/v1/echo", q), sent);
    expect(got).toEqual(Object.entries(sent).flatMap(([k, vs]) => [vs].flat().map((v) => [k, v])));
    // From the address to the question, through the Logs view.
    const where = ["attr.route=/a&b", "status>=500"];
    await open(page, `?view=logs&${where.map((c) => `where=${encodeURIComponent(c)}`).join("&")}&or=${encodeURIComponent("service=web")}&or=${encodeURIComponent("service=front")}`);
    await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/app/logs").length).toBeGreaterThan(0);
    const asked = w.asked.filter((u) => u.pathname === "/v1/app/logs").at(-1)!;
    expect(asked.searchParams.getAll("where")).toEqual(where);
    expect(asked.searchParams.getAll("or")).toEqual(["service=web", "service=front"]);
    await expect(page.locator(".chips li")).toHaveText([/attr\.route=\/a&b/, /status>=500/, /or service=web/, /or service=front/]);
  });
});

// ---- On the fixture server: alpha and beta, as tests/page.spec.ts describes them. ----

const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const link = () => readFileSync(resolve(FIXTURE, "link"), "utf8").trim();

test.describe("on the fixture server", () => {
  test("a search finds web.service, and the range picker sets its charts' range", async ({ page }) => {
    // The map of everything, where the page lands with no project kept.
    await page.goto(link().replace("/#", "/?view=map#"));
    await expect(page.locator(".map-stage[data-laid-ms]")).toBeVisible();
    await page.keyboard.press("/");
    await page.getByRole("combobox", { name: "Search services, hosts and ports" }).pressSequentially("web.ser");
    await page.getByRole("option", { name: /web\.service/ }).click();
    // From the map, a service opens beside it, with what it used.
    const panel = page.getByRole("complementary", { name: "web.service" });
    await expect(panel.locator('[data-chart="cpu"]')).toBeVisible();
    const end = BigInt((await panel.locator('[data-chart="cpu"]').getAttribute("data-to"))!);
    await page.getByRole("button", { name: "15 min" }).click();
    await expect.poll(() => params(page).get("range")).toBe("15m");
    await expect(panel.locator('[data-chart="cpu"]')).toHaveAttribute("data-from", String(end - 15n * MINUTE));
    await expect(panel.getByTestId("cpu-latest")).toContainText("0.50 cores at V");
  });
});

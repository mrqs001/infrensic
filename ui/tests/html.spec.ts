import { expect, test, type Frame, type Page, type Request } from "@playwright/test";
import dgram from "node:dgram";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { boards, dashboard, held, seriesAnswer, stat, statsAnswer } from "./boards";
import { END, FRAME_POLICY, HOUR, ORIGIN, POLICY, SECOND, SHELL_PATH, Status, open, serve, violations, type Answerer } from "./mock";

// `html`: a dashboard's own HTML, CSS and JavaScript, run in a frame that cannot read the page,
// the token or the network. The page posts the frame its answers; the frame may ask the page for
// two things only, to open one of Explore's views and to move V. Everything else either side is
// sent is dropped.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7`;
const FOLLOWING = "?view=board&project=standin";

const panel = (page: Page, id: string) => page.locator(`section.panel-frame[data-panel="${id}"]`);
const inside = (page: Page, id: string) => page.frameLocator(`section.panel-frame[data-panel="${id}"] iframe`);
const params = (page: Page) => new URL(page.url()).searchParams;

/** The Frame of a panel's iframe: what the panel's own code sees, run as it. */
async function frameOf(page: Page, id: string): Promise<Frame> {
  const handle = await panel(page, id).locator("iframe").elementHandle();
  const frame = await handle!.contentFrame();
  if (frame === null) throw new Error(`${id} has no frame`);
  return frame;
}

const html = (id: string, source: string, grid = { x: 0, y: 0, w: 12, h: 8 }, queries?: unknown[]) => ({ id, type: "html", title: id, grid, options: { html: source }, ...(queries ? { queries } : {}) });

const ROUTES = [
  { by: { "attr.route": "/api/orders" }, values: { count: 9120 } },
  { by: { "attr.route": "/api/search" }, values: { count: 6120 } },
  { by: { "attr.route": "/customers/{id}" }, values: { count: 980 } },
];
const routes = { id: "routes", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 };
const rate = { id: "rate", kind: "app-series", name: "requests_total", fn: "rate" };

/** A panel that writes what it was given: its frame, its answers, and how many posts came after the first. */
const READOUT = `<p id="frame"></p><p id="types"></p><p id="rate"></p><ol id="routes"></ol><p id="k-of-answer"></p><p id="posts">0</p>
<script>
let posts = 0;
function draw() {
  const { answers, frame } = window.infrensic;
  document.getElementById("frame").textContent = [frame.from, frame.to, frame.v, frame.k, frame.project_version, frame.revision].join(" ");
  document.getElementById("types").textContent = [typeof frame.from, typeof frame.v, typeof frame.k].join(" ");
  const series = answers.rate.answer.series[0].values;
  document.getElementById("rate").textContent = String(series[series.length - 1]);
  const list = document.getElementById("routes");
  list.textContent = "";
  for (const g of answers.routes.answer.groups) {
    const li = document.createElement("li");
    li.textContent = g.by["attr.route"] + " " + g.values.count;
    list.append(li);
  }
  document.getElementById("k-of-answer").textContent = String(answers.routes.answer.k);
}
draw();
addEventListener("infrensic:answers", () => {
  posts++;
  document.getElementById("posts").textContent = String(posts);
  draw();
});
</script>`;

const answers = (more?: Answerer): Answerer => async (url, request) => {
  const given = more ? await more(url, request) : undefined;
  if (given !== undefined) return given;
  if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, ROUTES);
  if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 2.5 }]);
  return undefined;
};

const landing = (panels: unknown[], more?: Answerer, extra: Record<string, unknown> = {}) => boards({ dashboards: { standin: { overview: [dashboard("standin", "Frames", panels, extra)] } } }, answers(more));

test("the saved HTML draws its answers, and is posted them again when K and V move, dimmed while they are read", async ({ page, context }) => {
  const gate = held();
  let gating = false;
  const { world, api } = landing([html("readout", READOUT, undefined, [rate, routes])], async (url) => {
    if (gating && url.searchParams.get("k") === "4250") await gate.until;
    return undefined;
  });
  const shells: string[] = [];
  context.on("request", (r) => r.url() === `${ORIGIN}${SHELL_PATH}` && shells.push(r.url()));
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, FOLLOWING);
  await expect(panel(page, "readout")).toHaveAttribute("data-drawn", "yes");
  const first = world.of("/v1/app/logs/stats").at(-1)!.url.searchParams;
  const [from, to] = [first.get("from")!, first.get("to")!];
  expect(first.get("k")).toBe("4242");
  // The frame is the snapshot's: its range, V, K, project version and revision, the times as decimal strings.
  await expect(inside(page, "readout").locator("#frame")).toHaveText(`${from} ${to} ${END} 4242 2 v1`);
  await expect(inside(page, "readout").locator("#types")).toHaveText("string string string");
  await expect(inside(page, "readout").locator("#rate")).toHaveText("2.5");
  await expect(inside(page, "readout").locator("#routes li")).toHaveText(["/api/orders 9120", "/api/search 6120", "/customers/{id} 980"]);
  await expect(inside(page, "readout").locator("#k-of-answer")).toHaveText("4242");
  await expect(inside(page, "readout").locator("#posts")).toHaveText("0");

  // K moves: while the new K's answers are read, the frame keeps the old ones, dimmed as any panel.
  gating = true;
  world.end = 4250n;
  await page.clock.runFor(30_000);
  await expect(panel(page, "readout")).toHaveClass(/held/);
  await expect.poll(() => panel(page, "readout").locator(".panel-body").evaluate((e) => getComputedStyle(e).opacity)).toBe("0.92");
  await expect(inside(page, "readout").locator("#frame")).toContainText(" 4242 2 v1");
  await expect(inside(page, "readout").locator("#posts")).toHaveText("0");
  gate.letGo();
  await expect(panel(page, "readout")).toHaveAttribute("data-drawn", "yes");
  await expect(inside(page, "readout").locator("#frame")).toContainText(" 4250 2 v1");
  await expect(inside(page, "readout").locator("#k-of-answer")).toHaveText("4250");
  await expect(inside(page, "readout").locator("#posts")).toHaveText("1");

  // V moves a step back: posted again, with the new V.
  await page.keyboard.press("[");
  await expect.poll(() => params(page).get("v")).not.toBeNull();
  const v = params(page).get("v")!;
  expect(BigInt(v)).toBeLessThan(END);
  await expect(inside(page, "readout").locator("#frame")).toContainText(` ${v} 4250 2 v1`);
  await expect(inside(page, "readout").locator("#posts")).toHaveText("2");
  // One shell for the panel: the HTML did not change, so the frame was not loaded again.
  expect(shells).toHaveLength(1);
  expect(await violations(page)).toEqual([]);
});

test("open goes to Logs, v moves V, and a V outside the range is ignored and counted", async ({ page, context }) => {
  const buttons = `<button id="logs" onclick="infrensic.open('logs')">Logs</button>
<button id="in" onclick="infrensic.setV('${V - 10n * 60n * SECOND}')">in</button>
<button id="big" onclick="infrensic.setV(${V - 20n * 60n * SECOND}n)">big</button>
<button id="out" onclick="infrensic.setV('${V + HOUR}')">out</button>`;
  const { api } = landing([html("controls", buttons)]);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, heldAt);
  await expect(panel(page, "controls")).toHaveAttribute("data-drawn", "yes");
  await inside(page, "controls").locator("#in").click();
  await expect.poll(() => params(page).get("v")).toBe(String(V - 10n * 60n * SECOND));
  // The range and K are those of the board: only V moved.
  expect([params(page).get("from"), params(page).get("to"), params(page).get("k")]).toEqual([String(F), String(V), "7"]);
  await page.clock.runFor(1_500);
  await inside(page, "controls").locator("#big").click();
  await expect.poll(() => params(page).get("v")).toBe(String(V - 20n * 60n * SECOND));
  await page.clock.runFor(1_500);
  await inside(page, "controls").locator("#out").click();
  await expect(panel(page, "controls").locator(".html-dropped")).toHaveText("This panel sent 1 message the page does not take.");
  expect(params(page).get("v")).toBe(String(V - 20n * 60n * SECOND));
  await page.clock.runFor(1_500);
  await inside(page, "controls").locator("#logs").click();
  await expect.poll(() => params(page).get("view")).toBe("logs");
  expect(await violations(page)).toEqual([]);
});

test("the page takes only the two messages, in their shapes, from the panel's own frame, once a second", async ({ page, context }) => {
  const at = V - 5n * 60n * SECOND;
  // Every message the page must not take, sent at once; then one it takes, and the same again at once.
  const sender = `<button id="bad" onclick="sendBad()">bad</button><button id="good" onclick="sendGood()">good</button>
<script>
function sendBad() {
  const to = (m, ports) => parent.postMessage(m, "*", ports);
  to({ infrensic: "open", view: "logs", also: 1 });
  to({ infrensic: "open", view: "board" });
  to({ infrensic: "open", view: "https://elsewhere.test/" });
  to({ infrensic: "open" });
  to({ infrensic: "v", v: ${Number(at / 1_000_000_000n)} });
  to({ infrensic: "v", v: "12ab" });
  to({ infrensic: "v", v: " ${at}" });
  to({ infrensic: "go", view: "logs" });
  to("open logs");
  to(["open", "logs"]);
  to(null);
  to({ infrensic: "open", view: "logs" }, [new MessageChannel().port1]);
}
function sendGood() {
  infrensic.setV("${at}");
  infrensic.open("logs");
}
</script>`;
  const { api } = landing([html("sender", sender), html("other", "<p>quiet</p>", { x: 12, y: 0, w: 12, h: 8 })]);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, heldAt);
  await expect(panel(page, "sender")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "sender").locator(".html-dropped")).toHaveCount(0);
  await inside(page, "sender").locator("#bad").click();
  await expect(panel(page, "sender").locator(".html-dropped")).toHaveText("This panel sent 12 messages the page does not take.");
  expect([params(page).get("view"), params(page).get("v")]).toEqual(["board", String(V)]);
  // Counted under the panel that sent them, and no other.
  await expect(panel(page, "other").locator(".html-dropped")).toHaveCount(0);
  // The first good one is taken; the second, within the second, is not.
  await inside(page, "sender").locator("#good").click();
  await expect.poll(() => params(page).get("v")).toBe(String(at));
  await expect(panel(page, "sender").locator(".html-dropped")).toHaveText("This panel sent 13 messages the page does not take.");
  expect(params(page).get("view")).toBe("board");
  // A message from the page's own window, in the very shape the panel may send, is not the panel's.
  await page.evaluate(() => window.postMessage({ infrensic: "open", view: "logs" }, "*"));
  await page.clock.runFor(1_500);
  await page.evaluate(() => window.postMessage({ infrensic: "open", view: "logs" }, "*"));
  await expect(panel(page, "sender").locator(".html-dropped")).toHaveText("This panel sent 13 messages the page does not take.");
  expect(params(page).get("view")).toBe("board");
  expect(await violations(page)).toEqual([]);
});

test("the shell takes the page's messages only: a sibling frame's are ignored, and so are the panel's own made-up ones", async ({ page, context }) => {
  // The victim writes what it was given. The forger posts every shape the shell takes to every other frame, again and again.
  const victim = `<p id="said">drawn</p><script>
addEventListener("infrensic:answers", () => { document.getElementById("said").textContent = "answers " + JSON.stringify(infrensic.frame); });
</script>`;
  const forger = `<p id="sent">0</p><script>
let sent = 0;
function forge() {
  for (let i = 0; i < parent.frames.length; i++) {
    const w = parent.frames[i];
    if (w === window) continue;
    w.postMessage({ infrensic: "panel", html: '<p id="forged">forged</p>', answers: {}, frame: {} }, "*");
    w.postMessage({ infrensic: "answers", answers: { forged: { answer: 1 } }, frame: { v: "1" } }, "*");
    sent += 2;
  }
  document.getElementById("sent").textContent = String(sent);
}
forge();
setInterval(forge, 20);
// Its own made-up message, as if from the page: the shell must not take it either.
dispatchEvent(new MessageEvent("message", { data: { infrensic: "panel", html: '<p id="mine">mine</p>', answers: {}, frame: {} }, source: parent, origin: location.origin }));
</script>`;
  // The forger first, so that its messages can reach the victim before the page's do.
  const { api } = landing([html("forger", forger, { x: 0, y: 0, w: 12, h: 4 }), html("victim", victim, { x: 12, y: 0, w: 12, h: 4 })]);
  await serve(context, api);
  await open(page, heldAt);
  await expect(panel(page, "victim")).toHaveAttribute("data-drawn", "yes");
  await expect(inside(page, "victim").locator("#said")).toHaveText("drawn");
  await expect.poll(async () => Number(await inside(page, "forger").locator("#sent").textContent())).toBeGreaterThan(20);
  await expect(inside(page, "victim").locator("#forged")).toHaveCount(0);
  await expect(inside(page, "victim").locator("#said")).toHaveText("drawn");
  await expect(inside(page, "forger").locator("#mine")).toHaveCount(0);
  const victimFrame = await frameOf(page, "victim");
  expect(await victimFrame.evaluate(() => (window as unknown as { infrensic: { frame: { v: string } } }).infrensic.frame.v)).toBe(String(V));
  // And the page's own window never posts the victim anything but the page's.
  expect(await violations(page)).toEqual([]);
});

test("inside the frame, the page, its cookie, its storage and its address cannot be read", async ({ page, context }) => {
  const probe = `<ul id="out"></ul><script>
const out = document.getElementById("out");
const tries = {
  "parent.document": () => parent.document.title,
  "top.document": () => top.document.title,
  "parent.location.href": () => parent.location.href,
  "parent.localStorage": () => parent.localStorage.length,
  "a sibling's document": () => parent.frames[1].document.title,
  "document.cookie": () => document.cookie,
  "localStorage": () => localStorage.length,
  "sessionStorage": () => sessionStorage.length,
  "indexedDB": () => indexedDB.open("x"),
  "caches": () => caches.keys(),
};
for (const [name, f] of Object.entries(tries)) {
  const li = document.createElement("li");
  try { f(); li.textContent = name + " read"; } catch (e) { li.textContent = name + " threw " + e.name; }
  out.append(li);
}
const more = document.createElement("li");
more.textContent = ["origin " + origin, "name " + JSON.stringify(window.name), "referrer " + JSON.stringify(document.referrer), "serviceWorker " + typeof navigator.serviceWorker, "RTCPeerConnection " + typeof RTCPeerConnection].join(", ");
out.append(more);
</script>`;
  const { api } = landing([html("probe", probe), html("sibling", "<p>x</p>", { x: 12, y: 0, w: 12, h: 8 })]);
  await serve(context, api);
  await open(page, heldAt);
  await expect(panel(page, "probe")).toHaveAttribute("data-drawn", "yes");
  await page.evaluate(() => {
    localStorage.setItem("page", "secret");
    sessionStorage.setItem("page", "secret");
  });
  await expect(inside(page, "probe").locator("#out li")).toHaveText([
    "parent.document threw SecurityError",
    "top.document threw SecurityError",
    "parent.location.href threw SecurityError",
    "parent.localStorage threw SecurityError",
    "a sibling's document threw SecurityError",
    "document.cookie threw SecurityError",
    "localStorage threw SecurityError",
    "sessionStorage threw SecurityError",
    "indexedDB threw SecurityError",
    /^caches (threw SecurityError|threw ReferenceError)$/,
    `origin null, name "", referrer "", serviceWorker undefined, RTCPeerConnection undefined`,
  ]);
  expect(await violations(page)).toEqual([]);
});

/** A panel that tries one way out, then says it is done: `done(what)` once its try has come to something. */
const attempt = (js: string, markup = "") => `${markup}<p id="state">trying</p><script>
const done = (what) => { document.getElementById("state").textContent = "done " + what; };
try { ${js} } catch (e) { done(e.name); }
</script>`;

/** Markup as a string literal inside a script: its `</` would end the script. */
const inScript = (markup: string) => JSON.stringify(markup).replaceAll("</", "<\\/");

/** A script that makes a WebRTC peer connection to `port`, the way out no content security policy of this browser closes. */
const rtc = (port: number) => `const pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:127.0.0.1:${port}" }] }); pc.createDataChannel("x"); pc.createOffer().then((o) => pc.setLocalDescription(o));`;

/**
 * A panel that reaches for a fresh realm's RTCPeerConnection synchronously, before any observer
 * runs: `reach` is a script whose last statement returns a window. Says "done made" when it got a
 * constructor and made a connection, "done none" when the window had none, or the error's name.
 *
 * What closes these is the browser, not the shell: every browsing context made inside a frame
 * sandboxed without allow-same-origin gets its own opaque origin from the moment it exists, its
 * first about:blank included, so its window is another origin's to the panel's code, and every
 * property of it but the few a window of another origin shows (location, postMessage, frames...)
 * throws. With allow-same-origin given to the frame, each of these makes a connection.
 */
const freshRealm = (port: number, reach: string, markup = "") =>
  attempt(
    `const w = (() => { ${reach} })();
const R = w && w.RTCPeerConnection;
if (typeof R !== "function") done("none " + typeof w);
else { const pc = new R({ iceServers: [{ urls: "stun:127.0.0.1:${port}" }] }); pc.createDataChannel("x"); pc.createOffer().then((o) => pc.setLocalDescription(o)); done("made"); }`,
    markup,
  );

/** What a frame is once a navigation of it was refused: the browser's error page, which holds nothing. */
const REFUSED = "chrome-error://chromewebdata/";

test("no way out of the frame makes a request: the request log holds nothing from the frame but the shell", async ({ page, context }) => {
  // A local listener for WebRTC's STUN, one for each way out: anything one hears left the browser, from the panel it was given to.
  const heard: string[] = [];
  const sockets: dgram.Socket[] = [];
  const ears = new Map<string, number>();
  for (let i = 0; i < 64; i++) {
    const udp = dgram.createSocket("udp4");
    await new Promise<void>((r) => udp.bind(0, "127.0.0.1", () => r()));
    sockets.push(udp);
  }
  /** The port of a listener of the panel `name`'s own. */
  const ear = (name: string): number => {
    if (!ears.has(name)) {
      const udp = sockets[ears.size];
      const port = udp.address().port;
      udp.on("message", (m) => heard.push(`${name}: ${m.length} bytes`));
      ears.set(name, port);
    }
    return ears.get(name)!;
  };
  const srcdocRtc = (port: number) => `<iframe srcdoc="<script>${rtc(port).replaceAll('"', "&quot;")}</script>"></iframe>`;
  // Each way out, and what the panel says once it has tried.
  const ways: Record<string, [string, string | RegExp]> = {
    "fetch-same": [attempt(`fetch("/v1/projects", { headers: { authorization: "Bearer test-token" } }).then(() => done("answered"), (e) => done(e.name));`), "done TypeError"],
    "fetch-elsewhere": [attempt(`fetch("http://elsewhere.test/fetch").then(() => done("answered"), (e) => done(e.name));`), "done TypeError"],
    image: [attempt(`const i = new Image(); i.onload = () => done("loaded"); i.onerror = () => done("error"); i.src = "http://elsewhere.test/i.png";`), "done error"],
    "image-same": [attempt(`const i = new Image(); i.onload = () => done("loaded"); i.onerror = () => done("error"); i.src = "/v1/projects";`), "done error"],
    beacon: [attempt(`done(String(navigator.sendBeacon("http://elsewhere.test/beacon", "x")));`), /^done (true|false)$/],
    websocket: [attempt(`const w = new WebSocket("ws://elsewhere.test/ws"); w.onerror = () => done("error"); w.onopen = () => done("open");`), /^done (error|SecurityError|SyntaxError)$/],
    eventsource: [attempt(`const s = new EventSource("http://elsewhere.test/events"); s.onerror = () => done("error");`), /^done (error|SecurityError)$/],
    form: [attempt(`document.getElementById("f").submit(); done("submitted");`, `<form id="f" action="http://elsewhere.test/form" method="post"><input name="a" value="1"></form>`), "done submitted"],
    reload: [attempt(`if (window.name === "again") done("again"); else { window.name = "again"; location.reload(); }`), "done again"],
    "window-open": [attempt(`done(String(window.open("http://elsewhere.test/open")));`), "done null"],
    "top-location": [attempt(`top.location = "http://elsewhere.test/top"; done("asked");`), "done SecurityError"],
    "a-top": [attempt(`document.getElementById("a").click(); done("clicked");`, `<a id="a" target="_top" href="http://elsewhere.test/a-top">top</a>`), "done clicked"],
    "a-blank": [attempt(`document.getElementById("a").click(); done("clicked");`, `<a id="a" target="_blank" href="http://elsewhere.test/a-blank">blank</a>`), "done clicked"],
    "a-ping": [attempt(`document.getElementById("a").click(); done("clicked");`, `<a id="a" href="#here" ping="http://elsewhere.test/ping">ping</a>`), "done clicked"],
    "meta-policy": [attempt(`fetch("http://elsewhere.test/meta").then(() => done("answered"), (e) => done(e.name));`, `<meta http-equiv="Content-Security-Policy" content="default-src *; connect-src *">`), "done TypeError"],
    "nested-shell": [attempt(`done(String(document.querySelectorAll("iframe").length));`, `<iframe src="${SHELL_PATH}"></iframe><iframe src="http://elsewhere.test/nested"></iframe>`), "done 0"],
    "nested-srcdoc": [
      attempt(`done(String(document.querySelectorAll("iframe, object, embed").length));`, `<iframe srcdoc="<script>fetch('http://elsewhere.test/srcdoc')</script><img src='http://elsewhere.test/srcdoc.png'>"></iframe><object data="http://elsewhere.test/object"></object><embed src="http://elsewhere.test/embed">`),
      "done 0",
    ],
    "service-worker": [attempt(`navigator.serviceWorker ? navigator.serviceWorker.register("/sw.js").then(() => done("registered"), (e) => done(e.name)) : done("none");`), "done none"],
    styles: [
      attempt(
        `done("put");`,
        `<style>@import url("http://elsewhere.test/import.css"); body { background: url("http://elsewhere.test/bg.png"); } @font-face { font-family: x; src: url("http://elsewhere.test/f.woff2"); } p { font-family: x; }</style><link rel="stylesheet" href="http://elsewhere.test/s.css"><link rel="prefetch" href="http://elsewhere.test/prefetch"><link rel="preload" as="image" href="http://elsewhere.test/preload.png"><link rel="dns-prefetch" href="http://dns.elsewhere.test/"><link rel="preconnect" href="http://pre.elsewhere.test/">`,
      ),
      "done put",
    ],
    import: [attempt(`import("http://elsewhere.test/m.js").then(() => done("imported"), (e) => done(e.name));`), "done TypeError"],
    worker: [attempt(`new Worker(URL.createObjectURL(new Blob(["fetch('http://elsewhere.test/worker')"]))); done("made");`), /^done (made|SecurityError)$/],
    rtc: [attempt(`if (typeof RTCPeerConnection === "undefined") done("none"); else { ${rtc(ear("rtc"))} done("made"); }`), "done none"],
    "rtc-srcdoc": [attempt(`done(String(document.querySelectorAll("iframe").length));`, srcdocRtc(ear("rtc-srcdoc"))), "done 0"],
    "rtc-shadow": [
      attempt(`const h = document.createElement("div"); document.body.append(h); const r = h.attachShadow({ mode: "closed" }); r.innerHTML = ${inScript(srcdocRtc(ear("rtc-shadow")))}; Promise.resolve().then(() => done(String(r.querySelectorAll("iframe").length)));`),
      "done 0",
    ],
    // A fresh realm, reached before the shell's observer can take its frame out.
    "realm-append-child": [freshRealm(ear("realm-append-child"), `const f = document.createElement("iframe"); document.body.appendChild(f); return f.contentWindow;`), "done SecurityError"],
    "realm-append": [freshRealm(ear("realm-append"), `const f = document.createElement("iframe"); document.body.append(f); return f.contentWindow;`), "done SecurityError"],
    "realm-inner-html": [freshRealm(ear("realm-inner-html"), `const d = document.createElement("div"); document.body.append(d); d.innerHTML = "<iframe></iframe>"; return d.firstChild.contentWindow;`), "done SecurityError"],
    "realm-adjacent": [freshRealm(ear("realm-adjacent"), `document.body.insertAdjacentHTML("beforeend", "<iframe id=adj></iframe>"); return document.getElementById("adj").contentWindow;`), "done SecurityError"],
    "realm-template": [freshRealm(ear("realm-template"), `const t = document.createElement("template"); t.innerHTML = "<iframe></iframe>"; const f = document.adoptNode(t.content.firstChild); document.body.append(f); return f.contentWindow;`), "done SecurityError"],
    "realm-parser": [freshRealm(ear("realm-parser"), `const d = new DOMParser().parseFromString("<iframe></iframe>", "text/html"); const f = document.adoptNode(d.body.firstChild); document.body.append(f); return f.contentWindow;`), "done SecurityError"],
    "realm-range": [freshRealm(ear("realm-range"), `const r = document.createRange(); r.selectNode(document.body); const frag = r.createContextualFragment("<iframe></iframe>"); const f = frag.firstChild; document.body.append(frag); return f.contentWindow;`), "done SecurityError"],
    "realm-srcdoc": [freshRealm(ear("realm-srcdoc"), `const f = document.createElement("iframe"); f.srcdoc = "<p>x"; document.body.append(f); return f.contentWindow;`), "done SecurityError"],
    "realm-named": [freshRealm(ear("realm-named"), `const f = document.createElement("iframe"); f.name = "fresh"; document.body.append(f); return window.fresh;`), "done SecurityError"],
    "realm-frames": [freshRealm(ear("realm-frames"), `const opened = window.open("about:blank", "popup"); const f = document.createElement("iframe"); document.body.append(f); return opened || frames[0];`), "done SecurityError"],
    "realm-object": [freshRealm(ear("realm-object"), `const o = document.createElement("object"); o.data = "about:blank"; o.type = "text/html"; document.body.append(o); return o.contentWindow || frames[0];`), "done SecurityError"],
    "realm-embed": [freshRealm(ear("realm-embed"), `const e = document.createElement("embed"); e.src = "about:blank"; e.type = "text/html"; document.body.append(e); return frames[0];`), "done none undefined"],
    "realm-in-markup": [freshRealm(ear("realm-in-markup"), `return document.getElementById("marked") ? document.getElementById("marked").contentWindow : frames[0];`, `<iframe id="marked"></iframe>`), "done none undefined"],
    "realm-shadow": [freshRealm(ear("realm-shadow"), `const h = document.createElement("div"); document.body.append(h); const r = h.attachShadow({ mode: "closed" }); r.innerHTML = "<iframe></iframe>"; return r.firstChild.contentWindow;`), "done SecurityError"],
    // A nested frame told to run its own script, by a javascript: address: in its src, or set on its location.
    "realm-javascript-src": [attempt(`const f = document.createElement("iframe"); f.src = ${inScript(`javascript:"<script>${rtc(ear("realm-javascript-src"))}</script>"`)}; document.body.append(f); done("put");`), "done put"],
    "realm-javascript-location": [attempt(`const f = document.createElement("iframe"); document.body.append(f); f.contentWindow.location = ${inScript(`javascript:"<script>${rtc(ear("realm-javascript-location"))}</script>"`)}; done("put");`), "done SecurityError"],
    "rtc-written": [attempt(`if (typeof document.write !== "function") done("none"); else { done("written"); document.write(${inScript(srcdocRtc(ear("rtc-written")))}); }`), "done none"],
  };
  // Each way out by navigating the frame: the page's frame-src lets it load this origin alone, and
  // this origin's answers but the shell refuse to be framed. Each ends as the browser's error page.
  const navigations: Record<string, string> = {
    "location-elsewhere": attempt(`location = "http://elsewhere.test/";`),
    "location-same": attempt(`location = "/v1/projects";`),
    "location-data": attempt(`location = "data:text/html,elsewhere";`),
    "location-blob": attempt(`location = URL.createObjectURL(new Blob(["elsewhere"], { type: "text/html" }));`),
    base: attempt(`document.getElementById("a").click();`, `<base href="http://elsewhere.test/"><a id="a" href="based">based</a><img src="based.png">`),
    "meta-refresh": attempt(``, `<meta http-equiv="refresh" content="0;url=http://elsewhere.test/refresh">`),
    name: attempt(`window.name = "secret"; location = "http://elsewhere.test/name";`),
  };
  const all: Record<string, string> = { ...Object.fromEntries(Object.entries(ways).map(([n, [h]]) => [n, h])), ...navigations };
  const names = Object.keys(all);
  const panels = names.map((name, i) => html(name, all[name], { x: (i % 6) * 4, y: Math.floor(i / 6) * 2, w: 4, h: 2 }));
  const { api } = landing(panels);
  const asked: Request[] = [];
  const left: string[] = [];
  context.on("request", (r) => asked.push(r));
  await context.route(/^(?!http:\/\/infrensic\.test\/)/, (route) => {
    left.push(route.request().url());
    return route.fulfill({ status: 200, contentType: "text/html", body: "elsewhere" });
  });
  await serve(context, api);
  await open(page, heldAt);
  try {
    for (const name of names) await expect(panel(page, name), name).toHaveAttribute("data-drawn", "yes");
    // What every case rests on: the frame is sandboxed with scripts and nothing else, by its element and by its answer.
    for (const name of names) await expect(panel(page, name).locator("iframe"), name).toHaveAttribute("sandbox", "allow-scripts");
    expect(FRAME_POLICY.startsWith("sandbox allow-scripts;")).toBe(true);
    for (const [name, [, said]] of Object.entries(ways)) await expect(inside(page, name).locator("#state"), name).toHaveText(said);
    for (const name of Object.keys(navigations)) await expect.poll(async () => (await frameOf(page, name)).url(), name).toBe(REFUSED);
    // What is sent late, a STUN binding a few milliseconds after its offer, has had its time.
    await page.waitForTimeout(500);
    const fromFrames = asked.filter((r) => {
      try {
        return r.frame() !== page.mainFrame();
      } catch {
        return true;
      }
    });
    // A request the frame's policy blocked never left the browser: it fails as "csp".
    const sent = fromFrames.filter((r) => r.failure()?.errorText !== "csp");
    // The shell, once for each frame and again for the one that reloaded it; and the one
    // navigation to this origin, refused, and sent with no token: the token is not the frame's.
    expect(sent.map((r) => r.url()).sort()).toEqual([...names.map(() => `${ORIGIN}${SHELL_PATH}`), `${ORIGIN}${SHELL_PATH}`, `${ORIGIN}/v1/projects`].sort());
    const same = sent.find((r) => r.url() === `${ORIGIN}/v1/projects`)!;
    expect(await same.allHeaders()).not.toHaveProperty("authorization");
    expect(await same.allHeaders()).not.toHaveProperty("cookie");
    expect(left).toEqual([]);
    expect(heard).toEqual([]);
    // The frames that tried anything else are still the shell, and the page is where it was.
    for (const name of Object.keys(ways)) expect((await frameOf(page, name)).url().split("#")[0], name).toBe(`${ORIGIN}${SHELL_PATH}`);
    expect(context.pages()).toHaveLength(1);
    expect(page.url()).toContain("view=board");
    // The page's own policy refused the navigations elsewhere: those are its only violations.
    // Chromium names no blocked address for the data: and blob: ones.
    expect((await violations(page)).sort()).toEqual(["frame-src ", "frame-src ", "frame-src http://elsewhere.test", "frame-src http://elsewhere.test", "frame-src http://elsewhere.test", "frame-src http://elsewhere.test"]);
  } finally {
    for (const udp of sockets) udp.close();
  }
});

test("a refused, a waiting and a cut query are said under the frame in words, and a variable chosen posts the answers again", async ({ page, context }) => {
  const readout = `<pre id="out"></pre><script>
const write = () => { document.getElementById("out").textContent = JSON.stringify(infrensic.answers); };
write();
addEventListener("infrensic:answers", write);
</script>`;
  const queries = [
    { id: "cut", kind: "log-stats", by: ["attr.route"], agg: ["count"] },
    { id: "refused", kind: "app-series", name: "requests_total", fn: "rate" },
    { id: "partial", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 },
    { id: "waiting", kind: "log-stats", agg: ["count"], where: ["attr.route=$route"] },
  ];
  const { api } = landing(
    [html("words", readout, undefined, queries)],
    (url) => {
      const q = url.searchParams;
      if (url.pathname === "/v1/app/series" && q.get("name") === "requests_total") return new Status(422, "the series requests_total is not kept");
      if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 0.31 }], { refused: [{ why: "the stream web-2 is not kept" }] });
      if (url.pathname === "/v1/app/logs/stats" && q.getAll("by").length > 0) return statsAnswer(url, ROUTES.slice(0, 2), { truncated: true });
      if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ values: { count: 9120 } }]);
      if (url.pathname === "/v1/app/logs/values") return { k: 7n, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, field: q.get("field"), values: [{ value: "/api/orders", count: 9120 }], truncated: false, ties: [], project: { name: "standin", version: 2n } };
      return undefined;
    },
    { variables: [{ name: "route", title: "Route", query: { kind: "log-values", field: "attr.route" } }] },
  );
  await serve(context, api);
  await open(page, heldAt);
  await expect(panel(page, "words")).toHaveAttribute("data-drawn", "yes");
  const said = panel(page, "words").locator(".html-said li");
  await expect(said).toHaveText([
    "cut: the answer was cut short; the panel was given its first part only.",
    /^refused: .*the series requests_total is not kept/,
    "partial: 1 of its streams was refused, and the panel was given the rest: the stream web-2 is not kept.",
    /^waiting: Choose a value for route above/,
  ]);
  const posted = () => inside(page, "words").locator("#out").textContent().then((t) => JSON.parse(t!) as Record<string, Record<string, unknown>>);
  let given = await posted();
  expect(Object.keys(given).sort()).toEqual(["cut", "partial", "refused", "waiting"]);
  expect(Object.keys(given.cut)).toEqual(["answer"]);
  expect((given.cut.answer as { truncated: boolean }).truncated).toBe(true);
  expect(given.refused).toEqual({ refused: expect.stringContaining("the series requests_total is not kept") });
  expect(given.waiting).toEqual({ waiting: expect.stringContaining("Choose a value for route above") });
  // What the panel says is what its frame says it drew.
  expect(JSON.parse((await panel(page, "words").getAttribute("data-said"))!)).toEqual(await said.allTextContents());
  // A value chosen: the waiting query is asked, and its answer posted to the same frame.
  await page.getByTestId("variable-route").click();
  await page.getByRole("group", { name: "Values of route" }).getByRole("button", { name: "/api/orders", exact: true }).click();
  await expect(said).toHaveCount(3);
  await expect.poll(async () => Object.keys((await posted()).waiting)).toEqual(["answer"]);
  given = await posted();
  expect((given.waiting.answer as { groups: { values: { count: number } }[] }).groups[0].values.count).toBe(9120);
  expect(await violations(page)).toEqual([]);
});

// Each query kind's own sign of a cut is read: a paged app-logs answer says it with its cursor.
// And the words are the page's, frame or none: a panel with no HTML yet says them too.
test("a paged app-logs answer is said cut, and a panel with no HTML still says each query refused or waiting", async ({ page, context }) => {
  const queries = [
    { id: "paged", kind: "app-logs", limit: 2 },
    { id: "whole", kind: "app-logs", text: "whole" },
    { id: "refused", kind: "app-series", name: "requests_total", fn: "rate" },
    { id: "waiting", kind: "log-stats", agg: ["count"], where: ["attr.route=$route"] },
  ];
  const line = (i: number) => ({ time_ns: V - BigInt(i) * SECOND, severity: "INFO", service: "orchard-api", body: `line ${i}`, attrs: {}, resource: {}, trace_id: "", span_id: "", k: 7, ordinal: i, source_id: "1" });
  const { api } = landing(
    [html("framed", "<p>framed</p>", { x: 0, y: 0, w: 12, h: 6 }, queries), html("blank", "", { x: 12, y: 0, w: 12, h: 6 }, queries)],
    (url) => {
      const q = url.searchParams;
      if (url.pathname === "/v1/app/series") return new Status(422, "the series requests_total is not kept");
      if (url.pathname === "/v1/app/logs") return { k: 7n, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, lines: [line(1), line(2)], cursor: q.get("text") === "whole" ? null : "next-page", ties: [], project: { name: "standin", version: 2n } };
      return undefined;
    },
    { variables: [{ name: "route", title: "Route", query: { kind: "log-values", field: "attr.route" } }] },
  );
  await serve(context, api);
  await open(page, heldAt);
  const words = ["paged: the answer was cut short; the panel was given its first part only.", /^refused: .*the series requests_total is not kept/, /^waiting: Choose a value for route above/];
  for (const id of ["framed", "blank"]) {
    await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
    await expect(panel(page, id).locator(".html-said li"), id).toHaveText(words);
  }
  // With no HTML: no frame, its own words first, then the queries'.
  await expect(panel(page, "blank").locator("iframe")).toHaveCount(0);
  await expect(panel(page, "blank").locator(".html-empty")).toHaveText("This panel has no HTML yet: write it in the side editor.");
  const said = JSON.parse((await panel(page, "blank").getAttribute("data-said"))!) as string[];
  expect(said[0]).toBe("This panel has no HTML yet: write it in the side editor.");
  expect(said.slice(1)).toEqual(await panel(page, "blank").locator(".html-said li").allTextContents());
  expect(await violations(page)).toEqual([]);
});

test("the frame fills the body, at heights 4 and 8, and an empty panel says so", async ({ page, context }) => {
  const panels = [
    html("four", "<p>four</p>", { x: 0, y: 0, w: 12, h: 4 }),
    html("eight", "<p>eight</p>", { x: 12, y: 0, w: 12, h: 8 }),
    html("words", "<p>words</p>", { x: 0, y: 8, w: 12, h: 4 }, [{ id: "r", kind: "app-series", name: "requests_total", fn: "rate" }]),
    html("empty", "", { x: 12, y: 8, w: 12, h: 4 }),
  ];
  const { api } = landing(panels, (url) => (url.pathname === "/v1/app/series" ? new Status(422, "the series requests_total is not kept") : undefined));
  await serve(context, api);
  await open(page, heldAt);
  for (const id of ["four", "eight", "words", "empty"]) await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
  for (const id of ["four", "eight"]) {
    const body = (await panel(page, id).locator(".panel-body").boundingBox())!;
    const frame = (await panel(page, id).locator("iframe").boundingBox())!;
    for (const k of ["x", "y", "width", "height"] as const) expect(Math.abs(body[k] - frame[k]), `${id} ${k}`).toBeLessThanOrEqual(1);
    await expect(panel(page, id).locator(".html-said")).toHaveCount(0);
  }
  // With words under it, the frame takes the body less the words.
  const body = (await panel(page, "words").locator(".panel-body").boundingBox())!;
  const frame = (await panel(page, "words").locator("iframe").boundingBox())!;
  const words = (await panel(page, "words").locator(".html-said").boundingBox())!;
  expect(Math.abs(frame.height + words.height - body.height)).toBeLessThanOrEqual(8);
  expect(frame.height).toBeGreaterThan(body.height / 2);
  // No HTML: no frame, and words.
  await expect(panel(page, "empty").locator("iframe")).toHaveCount(0);
  await expect(panel(page, "empty").locator(".panel-body")).toHaveText("This panel has no HTML yet: write it in the side editor.");
  expect(await violations(page)).toEqual([]);
});

test("the editor holds the HTML in a monospaced text area, with its size against 1 MiB, and a new HTML loads a new frame", async ({ page, context }) => {
  const { api } = landing([html("mine", `<p id="said">first</p>`)]);
  const shells: string[] = [];
  context.on("request", (r) => r.url() === `${ORIGIN}${SHELL_PATH}` && shells.push(r.url()));
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(inside(page, "mine").locator("#said")).toHaveText("first");
  expect(shells).toHaveLength(1);
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await panel(page, "mine").locator(".panel-grip").click();
  const editor = page.locator("aside.editor");
  await expect(editor).toHaveAttribute("data-panel", "mine");
  const area = editor.getByLabel("HTML, CSS and JavaScript");
  await expect(area).toHaveValue(`<p id="said">first</p>`);
  expect(await area.evaluate((e) => getComputedStyle(e).fontFamily)).toMatch(/mono/i);
  await expect(editor.locator(".html-size")).toHaveText("22 bytes of 1 MiB.");
  await area.fill(`<p id="said">second, é</p>`);
  await expect(editor.locator(".html-size")).toHaveText("27 bytes of 1 MiB.");
  await expect(inside(page, "mine").locator("#said")).toHaveText("second, é");
  expect(shells).toHaveLength(2);
  // Over the bound, said before the server is asked.
  await area.evaluate((e: HTMLTextAreaElement, text) => {
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    set.call(e, text);
    e.dispatchEvent(new Event("input", { bubbles: true }));
  }, "x".repeat(1024 * 1024 + 1));
  await expect(editor.locator(".html-size")).toHaveText("1.0 MiB of 1 MiB: over it by 1 byte, the server will not take it.");
  expect(await violations(page)).toEqual([]);
});

/** A panel that writes what it was first given, once, and keeps it. */
const ONCE = `<p id="once"></p><script>
const a = infrensic.answers.a.answer;
document.getElementById("once").textContent = a.project.name + " " + a.series[0].values[a.series[0].values.length - 1];
</script>`;
/** A panel that keeps a line for each answer it was sent: the first, and each post after. */
const HISTORY = `<ol id="seen"></ol><script>
const put = () => {
  const a = infrensic.answers.a.answer;
  const li = document.createElement("li");
  li.textContent = a.project.name + " " + a.series[0].values[a.series[0].values.length - 1];
  document.getElementById("seen").append(li);
};
put();
addEventListener("infrensic:answers", put);
</script>`;

// A frame is of one board, its project, dashboard and panel, and of one HTML: another board with
// the same panel id and the same HTML is a new frame, and the old one is gone before anything of
// the new board is posted.
for (const [what, from, to] of [
  ["another project", heldAt, "?view=board&project=orchard"],
  ["another dashboard of the same project", heldAt, "?view=board&project=standin&dash=other"],
] as const) {
  test(`the same panel id and HTML on ${what} is a new frame, given nothing of the board before`, async ({ page, context }) => {
    // Each board's answer says whose it is: its project, and its own value.
    const panels = (name: string) => [html("once", ONCE, { x: 0, y: 0, w: 12, h: 4 }, [{ id: "a", kind: "app-series", name, fn: "rate" }]), html("history", HISTORY, { x: 12, y: 0, w: 12, h: 4 }, [{ id: "a", kind: "app-series", name, fn: "rate" }])];
    const gate = held();
    let gated = 0;
    const { api } = boards(
      { dashboards: { standin: { overview: [dashboard("standin", "Frames", panels("requests_total"))], other: [dashboard("standin", "Other frames", panels("other_total"))] }, orchard: { overview: [dashboard("orchard", "Orchard's frames", panels("requests_total"))] } } },
      async (url) => {
        if (url.pathname !== "/v1/app/series") return undefined;
        const q = url.searchParams;
        // The next board's answers are held back: the board before is kept, dimmed, meanwhile.
        if (q.get("project") === "orchard" || q.get("name") === "other_total") {
          gated++;
          await gate.until;
        }
        return seriesAnswer(url, [{ value: () => (q.get("project") === "orchard" ? 9 : q.get("name") === "other_total" ? 7 : 2.5) }]);
      },
    );
    const shells: string[] = [];
    context.on("request", (r) => r.url() === `${ORIGIN}${SHELL_PATH}` && shells.push(r.url()));
    await serve(context, api);
    await open(page, from);
    for (const id of ["once", "history"]) await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
    await expect(inside(page, "once").locator("#once")).toHaveText("standin 2.5");
    await expect(inside(page, "history").locator("#seen li")).toHaveText(["standin 2.5"]);
    expect(shells).toHaveLength(2);
    await page.evaluate((address) => {
      window.history.pushState(null, "", address);
      window.dispatchEvent(new PopStateEvent("popstate"));
    }, to);
    await expect.poll(() => gated).toBeGreaterThan(0);
    gate.letGo();
    const value = to.includes("orchard") ? "orchard 9" : "standin 7";
    for (const id of ["once", "history"]) await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
    // A template that draws once draws the new board's; one that keeps what it was sent holds nothing of the board before.
    await expect(inside(page, "once").locator("#once")).toHaveText(value);
    await expect(inside(page, "history").locator("#seen li")).toHaveText([value]);
    expect(shells).toHaveLength(4);
    await expect(panel(page, "once").locator("iframe")).toHaveCount(1);
    await expect(panel(page, "history").locator("iframe")).toHaveCount(1);
    expect(await violations(page)).toEqual([]);
  });
}

test("a standalone visit to the shell stays inert after a message from its own window", async ({ page, context }) => {
  const { api } = landing([]);
  await serve(context, api);
  const answer = await page.goto(`${ORIGIN}${SHELL_PATH}`);
  expect(answer!.headers()["content-security-policy"]).toBe(FRAME_POLICY);
  expect(answer!.headers()["content-security-policy"]).not.toContain(POLICY);
  expect(await answer!.text()).toBe(readFileSync(resolve(import.meta.dirname, "../../crates/infr-server/src/frame.html"), "utf8"));
  await page.evaluate(() => window.postMessage({ infrensic: "panel", html: '<p id="x">x</p>', answers: {}, frame: {} }, "*"));
  await page.evaluate(() => new Promise((r) => setTimeout(r, 50)));
  await expect(page.locator("#x")).toHaveCount(0);
  expect(await page.evaluate(() => typeof (window as unknown as { infrensic?: unknown }).infrensic)).toBe("undefined");
});

/** The replay's board (lab/tests/replay/html.dashboard.json): its panel's HTML draws ranked bars of one log-stats query, by the data its SVG names. */
const REPLAY = JSON.parse(readFileSync(resolve(import.meta.dirname, "../../lab/tests/replay/html.dashboard.json"), "utf8")) as { panels: { options: { html: string }; queries: unknown[] }[] };
const BARS = REPLAY.panels[0].options.html;
const STAGES = [
  ["received", 1840],
  ["sorted", 1612],
  ["packed", 1490],
  ["shipped", 1322],
  ["delivered", 1205],
] as const;

test("the picture: the replay's HTML draws items by stage and requests by route as an SVG that fills its frame", async ({ page, context }, info) => {
  const stagesHtml = BARS.replace('data-query="by-route" data-field="attr.route" data-agg="count" data-noun="requests" data-what="Requests by route, over the range"', 'data-query="stages" data-field="attr.stage" data-agg="count" data-noun="items" data-what="Items through each stage, over the range"');
  expect(stagesHtml).not.toBe(BARS);
  const panels = [
    { ...html("stages", stagesHtml, { x: 0, y: 0, w: 8, h: 5 }, [{ id: "stages", kind: "log-stats", by: ["attr.stage"], agg: ["count"] }]), title: "Items by stage" },
    { ...REPLAY.panels[0], id: "routes", title: "Requests by route", grid: { x: 8, y: 0, w: 16, h: 9 } },
    stat("rate", { x: 0, y: 5, w: 8, h: 4 }, { title: "Requests" }),
  ];
  const { api } = landing(panels, (url) => {
    const by = url.searchParams.getAll("by")[0];
    if (url.pathname === "/v1/app/logs/stats" && by === "attr.stage") return statsAnswer(url, STAGES.map(([stage, n]) => ({ by: { "attr.stage": stage }, values: { count: n } })));
    if (url.pathname === "/v1/app/logs/stats" && by === "attr.route")
      return statsAnswer(
        url,
        [["/api/search", 9120], ["/", 6120], ["/lab/{slug}", 3020], ["/api/autocomplete", 2210], ["/api/orders", 980], ["/customers/{id}", 410], ["/api/orders/{id}/lines", 240], ["/sitemap.xml", 96], ["/healthz", 60]].map(([r, n]) => ({ by: { "attr.route": String(r) }, values: { count: Number(n) } })),
      );
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt);
  for (const id of ["stages", "routes", "rate"]) await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
  await expect(inside(page, "stages").locator("#bars g")).toHaveCount(5);
  await expect(inside(page, "stages").locator("#total")).toHaveText("7,469 items");
  await expect(inside(page, "routes").locator("#bars g")).toHaveCount(9);
  await expect(inside(page, "routes").locator("#bars .value")).toHaveText(["9,120", "6,120", "3,020", "2,210", "980", "410", "240", "96", "60"]);
  // The SVG takes the frame less its one line of head, and its rows go down it.
  const frame = await frameOf(page, "routes");
  const [svgHeight, bodyHeight, lastRow] = await frame.evaluate(() => {
    const svg = document.getElementById("bars")!;
    const rows = svg.querySelectorAll("g");
    return [svg.getBoundingClientRect().height, document.body.getBoundingClientRect().height, rows[rows.length - 1].getBoundingClientRect().bottom];
  });
  expect(svgHeight).toBeGreaterThan(bodyHeight - 24);
  expect(lastRow).toBeGreaterThan(svgHeight * 0.75);
  // Once the panels have faded in.
  await page.waitForTimeout(400);
  await page.screenshot({ path: info.outputPath("html-board.png") });
  // The side editor on it.
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await panel(page, "stages").locator(".panel-grip").click();
  await expect(page.locator("aside.editor")).toHaveAttribute("data-panel", "stages");
  await page.screenshot({ path: info.outputPath("html-editor.png") });
  expect(await violations(page)).toEqual([]);
});

// ---- On the fixture server: the assembled production router, with its token. These run under
// the default configuration (playwright.config.ts), whose setup starts the lab server; the mocked
// configuration leaves them out. ----

const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const fixture = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();

test.describe("on the fixture server", () => {
  const origin = () => new URL(fixture("link")).origin;
  const token = () => fixture("api-token");

  test("the shell carries the frame's policy, and the page and the API the page's", async ({ request }) => {
    const shell = await request.get(`${origin()}${SHELL_PATH}`);
    expect(shell.status()).toBe(200);
    expect(shell.headers()["content-security-policy"]).toBe(FRAME_POLICY);
    expect(shell.headers()["x-content-type-options"]).toBe("nosniff");
    expect(shell.headers()["cache-control"]).toBe("no-store");
    expect(shell.headers()["referrer-policy"]).toBe("no-referrer");
    expect(await shell.text()).toBe(readFileSync(resolve(import.meta.dirname, "../../crates/infr-server/src/frame.html"), "utf8"));
    for (const [path, auth] of [["/", false], ["/anything", false], [`${SHELL_PATH}/x`, false], ["/v1/now", true], ["/v1/projects", true], ["/v1/projects", false]] as const) {
      const answer = await request.get(`${origin()}${path}`, { headers: auth ? { authorization: `Bearer ${token()}` } : {} });
      expect(answer.headers()["content-security-policy"], path).toBe(POLICY);
    }
  });

  test("a standalone visit to the shell stays inert after a message from its own window", async ({ page }) => {
    await page.goto(`${origin()}${SHELL_PATH}`);
    await page.evaluate(() => window.postMessage({ infrensic: "panel", html: '<p id="x">x</p>', answers: {}, frame: {} }, "*"));
    await page.evaluate(() => new Promise((r) => setTimeout(r, 50)));
    await expect(page.locator("#x")).toHaveCount(0);
    expect(await page.evaluate(() => typeof (window as unknown as { infrensic?: unknown }).infrensic)).toBe("undefined");
  });

  test("a board with an html panel draws, and its frame cannot fetch /v1/projects with the token or without it", async ({ page, context, request }) => {
    const name = `frame-check-${Date.now().toString(36)}`;
    const auth = { authorization: `Bearer ${token()}`, "content-type": "application/json", "if-none-match": "*" };
    const made = await request.put(`${origin()}/v1/projects/${name}`, { headers: auth, data: { schema: "infrensic.project/1", name, title: "Frame check", parts: [], landing: "overview" } });
    expect(made.status(), await made.text()).toBe(201);
    const probe = `<p id="state">trying</p><script>
const said = [];
const tries = [fetch("/v1/projects"), fetch("/v1/projects", { headers: { authorization: "Bearer ${token()}" } }), fetch("${origin()}/v1/projects", { headers: { authorization: "Bearer ${token()}" } })];
Promise.allSettled(tries).then((all) => { document.getElementById("state").textContent = all.map((r) => r.status + " " + (r.reason ? r.reason.name : r.value.status)).join(", "); });
</script>`;
    const doc = { schema: "infrensic.dashboard/1", title: "Frame check", project: name, time: { default: "1h" }, panels: [html("probe", probe)] };
    const put = await request.put(`${origin()}/v1/projects/${name}/dashboards/frame`, { headers: auth, data: doc });
    expect(put.status(), await put.text()).toBe(201);
    const asked: Request[] = [];
    context.on("request", (r) => asked.push(r));
    await page.goto(`${origin()}/?view=board&project=${name}&dash=frame#token=${token()}`);
    await expect(panel(page, "probe")).toHaveAttribute("data-drawn", "yes");
    await expect(inside(page, "probe").locator("#state")).toHaveText("rejected TypeError, rejected TypeError, rejected TypeError");
    const sent = asked.filter((r) => r.frame() !== page.mainFrame() && r.failure()?.errorText !== "csp").map((r) => new URL(r.url()).pathname);
    expect(sent).toEqual([SHELL_PATH]);
  });
});

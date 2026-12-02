// What a board says of itself, read from a Playwright page: the readout that board-judge.mjs
// judges. board-check.mjs reads the lab's boards with it, and tests/gate.spec.ts the mocked ones.
//
// It reads only what the page marks:
// - the root's `data-build`, and the page's own search;
// - each `[data-panel]` of the board's grid (in a `.board-cell`), every one, so that two cells of
//   one id are two panels; those of an open drawer (`.drawer`) apart, as `drawer`. Each: `data-type`, `data-drawn`, `data-values`, `data-said`, and the words it
//   says in place of a drawing (`.panel-said`, `.panel-problems li`, `.held-line`);
// - each `[data-figure]` in it, with its `data-value`;
// - each `[data-edge="FROM>TO"]` in it, with its count of `circle.dot`, and its value: the edge's
//   own `data-value`, else that of the figure `PANEL/FROM>TO`.

/** The address of SEARCH on the server a link file names: the link's origin and path, SEARCH, then its fragment, which holds the token. */
export function addressOf(link, search) {
  const at = link.indexOf("#");
  const [base, fragment] = at < 0 ? [link, ""] : [link.slice(0, at), link.slice(at)];
  const query = search === "" || search.startsWith("?") ? search : `?${search}`;
  return `${base.replace(/\?.*$/, "")}${query}${fragment}`;
}

/** The board's readout, as board-judge.mjs takes it. */
export async function readout(page) {
  return page.evaluate(() => {
    const read = (el) => {
      const id = el.getAttribute("data-panel");
      const figures = {};
      for (const f of el.querySelectorAll("[data-figure]")) {
        const name = f.getAttribute("data-figure");
        if (!Object.hasOwn(figures, name)) figures[name] = f.getAttribute("data-value");
      }
      const edges = {};
      for (const e of el.querySelectorAll("[data-edge]")) {
        const name = e.getAttribute("data-edge");
        if (Object.hasOwn(edges, name)) continue;
        edges[name] = { dots: e.querySelectorAll("circle.dot").length, value: e.getAttribute("data-value") ?? figures[`${id}/${name}`] ?? null };
      }
      const values = el.getAttribute("data-values");
      const said = el.getAttribute("data-said");
      return {
        id,
        type: el.getAttribute("data-type"),
        drawn: el.getAttribute("data-drawn") === "yes",
        values: values === null ? null : Number(values),
        said: said === null ? null : JSON.parse(said),
        words: [...el.querySelectorAll(".panel-said, .panel-problems li, .held-line")].map((w) => (w.textContent ?? "").trim()).filter((w) => w),
        figures,
        edges,
      };
    };
    // Every cell of the grid, two of one id as two; a drawer's copies apart, never in their stead.
    const panels = [...document.querySelectorAll(".board-cell [data-panel]")].map(read);
    const drawer = [...document.querySelectorAll(".drawer [data-panel]")].map(read);
    return { address: location.search, build: document.documentElement.getAttribute("data-build"), panels, drawer };
  });
}

/**
 * Waits until every panel of IDS is drawn and has said what it drew (or is of a type the page
 * does not draw), and no panel is reading for
 * half a second, or until `timeout` ms have passed. Resolves to whether it all came in time; the
 * readout is then read either way, so that a panel that never came is judged, not waited on.
 */
export async function waitForBoard(page, ids, timeout = 15_000) {
  return page.evaluate(
    async ({ ids, timeout }) => {
      const start = performance.now();
      let quietSince = null;
      while (performance.now() - start < timeout) {
        // A panel of a type the page does not draw (`.undrawn`) never will be: it has come as it is.
        const drawn = ids.every((id) => document.querySelector(`.board-cell [data-panel="${CSS.escape(id)}"]:is([data-drawn="yes"][data-values], .undrawn)`));
        const reading = document.querySelector('[data-panel][aria-busy="true"]') !== null;
        if (drawn && !reading) {
          quietSince ??= performance.now();
          if (performance.now() - quietSince >= 500) return true;
        } else quietSince = null;
        await new Promise((r) => setTimeout(r, 25));
      }
      return false;
    },
    { ids, timeout },
  );
}

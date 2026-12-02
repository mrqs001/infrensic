// What a gate holds a board to, and whether the board holds it. No browser here: a board's
// readout (scripts/board-readout.mjs reads one from a page) is judged against a want.
//
// readout: { address, build, panels: [{ id, type, drawn, values, said, words, figures, edges }], drawer? }
//   - panels: every cell of the board's grid, an id twice when the grid has it twice (which
//     fails it); drawer: the copies an open drawer shows, of the same shape, not judged;
//   - address: the page's own search, "?view=board&project=...";
//   - build: the root's data-build, or null;
//   - each panel: its data-panel and data-type; drawn, its data-drawn is "yes"; values, its
//     data-values as a number, or null; said, its data-said, or null; words, what it says in place
//     of a drawing; figures, each data-figure by name with its data-value (null when it has none);
//     edges, each data-edge ("FROM>TO") with its count of dots and its value (null when none).
//
// want: { address?, build?, panels, figures?, edges? }
//   - address: the search the page must have settled on, compared part by part, in any order;
//   - build: the data-build the page must carry;
//   - panels: the board's panel ids, exactly;
//   - figures: by name ("flow/web/0"), what its value is held to;
//   - edges: by panel and edge ("flow/web>store"), { value?, dots? }: what its value is held to,
//     and its dots: true (some), false (none), a count, or "dotsOf" (as many as the edge's
//     formula gives for the value it shows).
//   A value is held to { near, ratio } (within a share of near), { near, within } (within an
//   amount), { between: [lo, hi] }, or { above }.
//
// The lines: "FAIL address: …" and "FAIL build: …" first, only when they fail; then one line a
// panel wanted, in want's order, "ok ID" or "FAIL ID: WHY", every reason of a panel on its line;
// then "FAIL ID: on the board, but not wanted" for each panel the board has beyond them.

/**
 * A number of the want as written, where its double is another number (9007199254740993e0,
 * 0.30000000000000001): read as its double by a bound of some width, and by its text, digit for
 * digit, by a bound of none. It prints as written.
 */
export class Written {
  constructor(text) {
    this.text = text;
  }
  valueOf() {
    return Number(this.text);
  }
  toString() {
    return this.text;
  }
  toJSON() {
    return this.text;
  }
}

/**
 * A want read from its text: as JSON.parse reads it, except that a number a double does not hold
 * as written, whatever its form (an integer past 2^53, a decimal, an exponent), is kept as written,
 * a Written, so that an exact bound is the one the want says.
 */
export function readWant(text) {
  const inexact = (value, source) => typeof value === "number" && Number.isFinite(value) && typeof source === "string" && decimalOf(source) !== decimalOf(String(value));
  return JSON.parse(text, (_key, value, context) => (inexact(value, context?.source) ? new Written(context.source) : value));
}

/** Number of dots for a rate r a second: min(8, 1 + floor(log2(1 + r))), none at 0. */
export function dotsOf(rate) {
  return rate > 0 ? Math.min(8, 1 + Math.floor(Math.log2(1 + rate))) : 0;
}

/** A number of the want: a finite double, a BigInt, or a number as written (readWant's Written). */
const isNumber = (v) => (typeof v === "number" && Number.isFinite(v)) || typeof v === "bigint" || (v instanceof Written && Number.isFinite(Number(v)));

/** A bound as words, or throws when it is not one the judge reads. */
function boundWords(bound, of) {
  if (bound && typeof bound === "object") {
    if (isNumber(bound.near) && isNumber(bound.ratio)) return `${bound.near} within ${+(Number(bound.ratio) * 100).toPrecision(12)}%`;
    if (isNumber(bound.near) && isNumber(bound.within)) return `${bound.near} within ${bound.within}`;
    if (Array.isArray(bound.between) && bound.between.length === 2 && bound.between.every(isNumber)) return `between ${bound.between[0]} and ${bound.between[1]}`;
    if (isNumber(bound.above)) return `above ${bound.above}`;
  }
  const shown = JSON.stringify(bound, (_k, v) => (typeof v === "bigint" ? v.toString() : v));
  throw new Error(`the want holds ${of} to ${shown}, which is none of { near, ratio }, { near, within }, { between: [lo, hi] } or { above }`);
}

/**
 * A number written in decimal, as one text a value: "214e0" for "214", "214.0" and "2.14e2"; "0e0"
 * for every zero. Null for a text that is not a decimal number.
 */
function decimalOf(written) {
  const m = /^([+-]?)(\d*)(?:\.(\d*))?(?:[eE]([+-]?\d+))?$/.exec(String(written).trim());
  if (!m || `${m[2]}${m[3] ?? ""}` === "") return null;
  let digits = `${m[2]}${m[3] ?? ""}`.replace(/^0+/, "");
  if (digits === "") return "0e0";
  let exp = BigInt(m[4] ?? 0) - BigInt((m[3] ?? "").length);
  while (digits.endsWith("0")) {
    digits = digits.slice(0, -1);
    exp += 1n;
  }
  return `${m[1] === "-" ? "-" : ""}${digits}e${exp}`;
}

/** The one value a bound of no width holds; undefined for a bound of some width. */
function exactOf(bound) {
  const none = (x) => Number(x) === 0;
  if ("ratio" in bound) return none(bound.ratio) || none(bound.near) ? bound.near : undefined;
  if ("within" in bound) return none(bound.within) ? bound.near : undefined;
  if ("between" in bound) return decimalOf(bound.between[0]) === decimalOf(bound.between[1]) ? bound.between[0] : undefined;
  return undefined;
}

/**
 * A value on a bound's edge holds: 0.05 is within 0.03 of 0.02, though their difference in doubles
 * is 0.030000000000000002. A bound of no width (within 0, a ratio of 0 or of 0, between a value and
 * itself) is exact: its value and the text are compared as written, digit for digit, with nothing
 * allowed for rounding and no two integers past 2^53 taken as one double.
 */
const rounding = (...xs) => 1e-12 * Math.max(1, ...xs.map(Math.abs));

function holds(bound, text) {
  const exact = exactOf(bound);
  if (exact !== undefined) return decimalOf(text) === decimalOf(exact);
  const v = Number(text);
  if ("ratio" in bound) {
    const near = Number(bound.near);
    return Math.abs(v - near) <= Number(bound.ratio) * Math.abs(near) + rounding(v, near);
  }
  if ("within" in bound) {
    const near = Number(bound.near);
    return Math.abs(v - near) <= Number(bound.within) + rounding(v, near);
  }
  if ("between" in bound) {
    const [lo, hi] = bound.between.map(Number);
    return v >= lo - rounding(v, lo) && v <= hi + rounding(v, hi);
  }
  return v > Number(bound.above);
}

/** A value as text, judged against its bound: null when it holds, else why not. `what` is "figure a/0" or "edge x>y". */
function judgeValue(what, text, bound) {
  if (text === null || text === undefined) return `${what} has no value`;
  const v = Number(text);
  if (text === "" || !Number.isFinite(v)) return `${what} is ${JSON.stringify(text)}, not a number`;
  return holds(bound, text) ? null : `${what} is ${text}, wanted ${boundWords(bound, what)}`;
}

const dots = (n) => (n === 0 ? "no dots" : n === 1 ? "1 dot" : `${n} dots`);

function judgeDots(what, edge, wanted) {
  if (wanted === true) return edge.dots > 0 ? null : `${what} has no dots, wanted some`;
  if (wanted === false) return edge.dots === 0 ? null : `${what} has ${dots(edge.dots)}, wanted none`;
  if (Number.isInteger(wanted)) return edge.dots === wanted ? null : `${what} has ${dots(edge.dots)}, wanted ${wanted}`;
  // "dotsOf": as many as the rate shown gives.
  const rate = edge.value === null || edge.value === undefined ? NaN : Number(edge.value);
  if (!Number.isFinite(rate)) return `${what} has no value, so its dots cannot be counted`;
  const expected = dotsOf(rate);
  return edge.dots === expected ? null : `${what} has ${dots(edge.dots)}, wanted ${expected} for its rate of ${edge.value}`;
}

/** The want, checked: every figure and edge of a panel wanted, every bound one the judge reads. */
function checked(want) {
  if (!want || !Array.isArray(want.panels) || !want.panels.every((p) => typeof p === "string")) throw new Error("the want's panels are not a list of panel ids");
  const panels = new Set(want.panels);
  const panelOf = (name, what) => {
    const slash = name.indexOf("/");
    const panel = slash < 0 ? name : name.slice(0, slash);
    if (!panels.has(panel)) throw new Error(`the want holds ${what} ${name} of panel ${panel}, which is not among its panels`);
    return { panel, rest: name.slice(slash + 1) };
  };
  const figures = Object.entries(want.figures ?? {}).map(([name, bound]) => {
    boundWords(bound, name);
    return { name, ...panelOf(name, "figure"), bound };
  });
  const edges = Object.entries(want.edges ?? {}).map(([name, held]) => {
    const { panel, rest } = panelOf(name, "edge");
    if (!held || typeof held !== "object") throw new Error(`the want holds edge ${name} to ${JSON.stringify(held)}, not { value?, dots? }`);
    if (held.value !== undefined) boundWords(held.value, name);
    if (held.dots !== undefined && typeof held.dots !== "boolean" && !(Number.isInteger(held.dots) && held.dots >= 0) && held.dots !== "dotsOf") {
      throw new Error(`the want holds the dots of edge ${name} to ${JSON.stringify(held.dots)}: dots are true, false, a count or "dotsOf"`);
    }
    return { name, panel, edge: rest, value: held.value, dots: held.dots };
  });
  return { figures, edges };
}

/** Where two searches differ, part by part: "dv is 4, wanted 3". */
function addressDiffers(shown, wanted) {
  const params = (s) => {
    const out = new Map();
    for (const [k, v] of new URLSearchParams(s)) out.set(k, [...(out.get(k) ?? []), v]);
    return out;
  };
  const [is, was] = [params(shown), params(wanted)];
  const why = [];
  for (const [k, vs] of was) {
    const got = is.get(k);
    if (!got) why.push(`${k} is not in it, wanted ${vs.join(", ")}`);
    else if (got.join("\u0000") !== vs.join("\u0000")) why.push(`${k} is ${got.join(", ")}, wanted ${vs.join(", ")}`);
  }
  for (const [k, vs] of is) if (!was.has(k)) why.push(`it also says ${vs.map((v) => `${k}=${v}`).join(", ")}`);
  return why;
}

/**
 * Judges a board's readout against a want: { lines, ok }. A line is "ok ID" or "FAIL ID: WHY".
 * Throws when the want is not one it reads: a gate must not pass on a want it misread.
 */
export function judge(readout, want) {
  const { figures, edges } = checked(want);
  const lines = [];
  if (typeof want.address === "string") {
    const why = addressDiffers(readout.address ?? "", want.address);
    if (why.length > 0) lines.push(`FAIL address: ${why.join("; ")}`);
  }
  if (typeof want.build === "string" && readout.build !== want.build) {
    lines.push(readout.build ? `FAIL build: the page is ${readout.build}, wanted ${want.build}` : `FAIL build: the page names no build, wanted ${want.build}`);
  }
  // Every cell of the grid: an id on it twice is a board that fails, whatever the first one drew.
  const byId = new Map();
  for (const p of readout.panels ?? []) byId.set(p.id, [...(byId.get(p.id) ?? []), p]);
  for (const id of want.panels) {
    const cells = byId.get(id);
    if (!cells) {
      lines.push(`FAIL ${id}: not on the board`);
      continue;
    }
    if (cells.length > 1) {
      lines.push(`FAIL ${id}: on the board ${cells.length} times`);
      continue;
    }
    const p = cells[0];
    if (!p.drawn) {
      const words = [...(p.said ?? []), ...(p.words ?? [])].filter((w) => w);
      lines.push(words.length > 0 ? `FAIL ${id}: not drawn: ${words.join("; ")}` : `FAIL ${id}: not drawn, and it says nothing`);
      continue;
    }
    const why = [];
    if (!(p.values > 0)) {
      const said = (p.said ?? []).filter((w) => w);
      why.push(said.length > 0 ? `drew no value: ${said.join("; ")}` : "drew no value, and said nothing");
    }
    const shown = p.figures ?? {};
    for (const f of figures.filter((f) => f.panel === id)) {
      const what = `figure ${f.name}`;
      const why1 = Object.hasOwn(shown, f.name) ? judgeValue(what, shown[f.name], f.bound) : `${what} is not on the board`;
      if (why1) why.push(why1);
    }
    const drawnEdges = p.edges ?? {};
    for (const e of edges.filter((e) => e.panel === id)) {
      const what = `edge ${e.edge}`;
      const edge = drawnEdges[e.edge];
      if (!edge) {
        why.push(`${what} is not drawn`);
        continue;
      }
      if (e.value !== undefined) {
        const why1 = judgeValue(what, edge.value, e.value);
        if (why1) why.push(why1);
      }
      if (e.dots !== undefined) {
        const why1 = judgeDots(what, edge, e.dots);
        if (why1) why.push(why1);
      }
    }
    lines.push(why.length > 0 ? `FAIL ${id}: ${why.join("; ")}` : `ok ${id}`);
  }
  const wanted = new Set(want.panels);
  for (const id of byId.keys()) if (!wanted.has(id)) lines.push(`FAIL ${id}: on the board, but not wanted`);
  return { lines, ok: lines.every((l) => l.startsWith("ok ")) };
}

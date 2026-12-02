// Where a JSON pointer's value is in a text: the JSON pane selects a problem there. The text is
// read as JSON reads it, escapes and all, and nothing of it is changed: places are offsets into
// the text as typed.

import { keysOf } from "./lossless";

/** A value's place: where it begins and ends in the text, and the line and column of its first character, from 1. */
export interface Place {
  start: number;
  end: number;
  line: number;
  column: number;
}

interface Span {
  start: number;
  end: number;
  members: Map<string, Span> | null;
  items: Span[] | null;
}

class NotJson extends Error {}

/** The spans of a text's one value and of everything inside it. */
function spans(text: string): Span {
  let i = 0;
  const space = () => {
    while (i < text.length && (text[i] === " " || text[i] === "\t" || text[i] === "\n" || text[i] === "\r")) i += 1;
  };
  const string = (): string => {
    // At the opening quote.
    let out = "";
    i += 1;
    for (;;) {
      if (i >= text.length) throw new NotJson();
      const c = text[i];
      if (c === '"') {
        i += 1;
        return out;
      }
      if (c === "\\") {
        const e = text[i + 1];
        if (e === "u") {
          const hex = text.slice(i + 2, i + 6);
          if (!/^[0-9a-fA-F]{4}$/.test(hex)) throw new NotJson();
          out += String.fromCharCode(parseInt(hex, 16));
          i += 6;
        } else {
          const plain = { '"': '"', "\\": "\\", "/": "/", b: "\b", f: "\f", n: "\n", r: "\r", t: "\t" }[e];
          if (plain === undefined) throw new NotJson();
          out += plain;
          i += 2;
        }
      } else {
        if (c < " ") throw new NotJson();
        out += c;
        i += 1;
      }
    }
  };
  const value = (): Span => {
    space();
    const start = i;
    const c = text[i];
    if (c === "{") {
      i += 1;
      const members = new Map<string, Span>();
      space();
      if (text[i] === "}") {
        i += 1;
        return { start, end: i, members, items: null };
      }
      for (;;) {
        space();
        if (text[i] !== '"') throw new NotJson();
        const key = string();
        space();
        if (text[i] !== ":") throw new NotJson();
        i += 1;
        // A key given twice: the later one is kept, as every JSON reader keeps it.
        members.set(key, value());
        space();
        if (text[i] === ",") i += 1;
        else if (text[i] === "}") {
          i += 1;
          return { start, end: i, members, items: null };
        } else throw new NotJson();
      }
    }
    if (c === "[") {
      i += 1;
      const items: Span[] = [];
      space();
      if (text[i] === "]") {
        i += 1;
        return { start, end: i, members: null, items };
      }
      for (;;) {
        items.push(value());
        space();
        if (text[i] === ",") i += 1;
        else if (text[i] === "]") {
          i += 1;
          return { start, end: i, members: null, items };
        } else throw new NotJson();
      }
    }
    if (c === '"') {
      string();
      return { start, end: i, members: null, items: null };
    }
    const word = /true|false|null|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
    word.lastIndex = i;
    const found = word.exec(text)?.[0];
    if (found === undefined) throw new NotJson();
    i += found.length;
    return { start, end: i, members: null, items: null };
  };
  const root = value();
  space();
  if (i !== text.length) throw new NotJson();
  return root;
}

/**
 * A text's index of lines and characters, read once: where each line begins, and where each
 * character of two UTF-16 units has its second, so that a column is counted in characters with
 * no walk of the line, however long the line is.
 */
interface Lines {
  starts: number[];
  seconds: number[];
}

function linesOf(text: string): Lines {
  const starts = [0];
  for (let j = text.indexOf("\n"); j >= 0; j = text.indexOf("\n", j + 1)) starts.push(j + 1);
  const seconds: number[] = [];
  for (const m of text.matchAll(/[\uD800-\uDBFF][\uDC00-\uDFFF]/g)) seconds.push(m.index + 1);
  return { starts, seconds };
}

/** How many of a sorted list are below a number. */
function below(sorted: number[], n: number): number {
  let [lo, hi] = [0, sorted.length];
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (sorted[mid] < n) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** A place in the text, with the line and column of where it starts: a tab is one column, and so is any one character. */
function placed(lines: Lines, start: number, end: number): Place {
  const line = below(lines.starts, start + 1) - 1;
  const from = lines.starts[line];
  // The units from the line's start, less the second unit of each two-unit character among them.
  const column = start - from - (below(lines.seconds, start) - below(lines.seconds, from + 1)) + 1;
  return { start, end, line: line + 1, column };
}

/**
 * Every place of a text, read once: the place of a pointer's value, as the server's check writes
 * pointers (`~1` is a slash and `~0` a tilde), each found without reading the text again.
 * - The root, `/`, is the whole text.
 * - A pointer to a member that is not there gives its parent's place: the nearest value there is.
 * - When a key is given twice, the second is found.
 * Null when the text is not JSON: it has no places.
 */
export function positionsOf(text: string): (pointer: string) => Place | null {
  // Read at the first pointer that needs it, and kept.
  let root: Span | null | undefined;
  let lines: Lines | null = null;
  return (pointer) => {
    let keys: string[];
    try {
      keys = keysOf(pointer);
    } catch {
      return null;
    }
    if (keys.length === 0) return { start: 0, end: text.length, line: 1, column: 1 };
    if (root === undefined) {
      try {
        root = spans(text);
      } catch (e) {
        // Text that is not JSON, or nested past what this reader's stack holds.
        if (!(e instanceof NotJson || e instanceof RangeError)) throw e;
        root = null;
      }
    }
    if (root === null) return null;
    let here = root;
    for (const key of keys) {
      const next = here.members ? here.members.get(key) : here.items && /^(0|[1-9]\d*)$/.test(key) ? here.items[Number(key)] : undefined;
      if (next === undefined) break;
      here = next;
    }
    lines ??= linesOf(text);
    return placed(lines, here.start, here.end);
  };
}

/** The place of one pointer's value in a text: see positionsOf, which places many by one reading. */
export function placeOf(text: string, pointer: string): Place | null {
  return positionsOf(text)(pointer);
}

/**
 * Each problem of a text in words, at its place: "Line 14, column 22: /panels/1/queries/0/part:
 * WHY", or its pointer alone where the text has no such place. The text is read once for them all.
 */
export function problemLines(text: string, problems: readonly { at: string; why: string }[]): string[] {
  const placed = positionsOf(text);
  return problems.map((p) => {
    const at = placed(p.at);
    return `${at === null ? p.at : `Line ${at.line}, column ${at.column}: ${p.at}`}: ${p.why}`;
  });
}

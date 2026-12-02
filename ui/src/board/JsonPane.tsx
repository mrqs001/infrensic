// The "{ } JSON" pane: the draft's text, as typed, beside the grid.
//
// - The text is the draft's: a key typed is a revision (`apply({ do: "type", text })`), checked
//   300 ms after the last key and saved byte for byte, spacing included.
// - Each problem of the newest check is listed with its line, column and pointer; a click
//   selects it in the text. A parse error is listed at the line and column the server's words
//   name.
// - While the newest text has not checked, the grid stays on the last text that did, and says so.
// - A text over 1 MiB, counted in UTF-8 bytes, is not sent.
// - Tab indents by two spaces. Esc lets go of the text, so that the next Tab leaves it; a second
//   Esc closes the pane. The page's own keys ([, ], z) are typed here, as in any field.

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import type { Problem } from "../dash/document";
import type { Draft, DraftStep } from "../dash/draft";
import { positionsOf, type Place } from "../dash/positions";
import "./sheets.css";

/** The most the server takes, and what the pane sends. */
export const MOST = 1024 * 1024;

const encoder = new TextEncoder();
/** A text's size in UTF-8 bytes. */
export const bytesOf = (text: string) => encoder.encode(text).length;

/** Where a problem is in the text: its place, and its words. */
interface Found {
  problem: Problem;
  line: number;
  column: number;
  start: number;
  end: number;
}

/** The offset of a line and a column, from 1, in a text. */
function offsetOf(text: string, line: number, column: number): number {
  let at = 0;
  for (let l = 1; l < line; l++) {
    const next = text.indexOf("\n", at);
    if (next < 0) return text.length;
    at = next + 1;
  }
  // A column counts characters, not UTF-16 units.
  const rest = [...text.slice(at, text.indexOf("\n", at) < 0 ? undefined : text.indexOf("\n", at))];
  return at + rest.slice(0, Math.max(0, column - 1)).join("").length;
}

/** A problem's place: the server's "line N column M" for a text that does not parse, else its pointer's value, by the text's one index. */
function found(text: string, at: (pointer: string) => Place | null, p: Problem): Found {
  const said = p.at === "/" || p.at === "" ? /line (\d+) column (\d+)/.exec(p.why) : null;
  if (said) {
    const [line, column] = [Number(said[1]), Number(said[2])];
    const start = offsetOf(text, line, column);
    return { problem: p, line, column, start, end: Math.min(text.length, start + 1) };
  }
  const place = at(p.at);
  if (place === null) return { problem: p, line: 1, column: 1, start: 0, end: 0 };
  return { problem: p, line: place.line, column: place.column, start: place.start, end: place.end };
}

interface Props {
  draft: Draft;
  apply(s: DraftStep): void;
  close(): void;
}

export function JsonPane({ draft, apply, close }: Props) {
  const area = useRef<HTMLTextAreaElement>(null);
  const gutter = useRef<HTMLPreElement>(null);
  // Tab indents while the text holds it; Esc lets go, and focusing the text again takes it back.
  const [holds, setHolds] = useState(true);
  const caret = useRef<number | null>(null);

  const text = draft.text;
  const size = useMemo(() => bytesOf(text), [text]);
  const lines = useMemo(() => {
    let n = 1;
    for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) n += 1;
    return Array.from({ length: n }, (_, i) => i + 1).join("\n");
  }, [text]);
  const checked = draft.checked;
  const newest = checked !== null && checked.rev === draft.rev;
  // A check's problems are placed in the text it checked, and in no other: an earlier text's are not offered.
  const problems = useMemo(() => {
    if (!checked || !newest) return [];
    const at = positionsOf(text);
    return checked.problems.map((p) => found(text, at, p));
  }, [checked, newest, text]);
  const behind = draft.rev > 0 && (!newest || checked.problems.length > 0);

  useEffect(() => area.current?.focus(), []);
  useLayoutEffect(() => {
    if (caret.current === null || area.current === null) return;
    area.current.setSelectionRange(caret.current, caret.current);
    caret.current = null;
  });

  const type = (next: string) => apply({ do: "type", text: next });

  const keys = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      if (holds) setHolds(false);
      else close();
      return;
    }
    if (e.key === "Tab" && holds && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      const t = e.currentTarget;
      const [s, end] = [t.selectionStart, t.selectionEnd];
      caret.current = s + 2;
      type(`${t.value.slice(0, s)}  ${t.value.slice(end)}`);
    }
  };

  // Esc closes the pane when its text does not have focus.
  const shut = useRef(close);
  shut.current = close;
  useEffect(() => {
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      e.preventDefault();
      shut.current();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);

  const show = (f: Found) => {
    const t = area.current;
    if (t === null) return;
    t.focus();
    t.setSelectionRange(f.start, f.end);
    // The selection brought into view: the line's place, near the top.
    const lineHeight = parseFloat(getComputedStyle(t).lineHeight) || 18;
    t.scrollTop = Math.max(0, (f.line - 3) * lineHeight);
  };

  const status =
    size > MOST
      ? `This text is ${size.toLocaleString("en-US")} bytes, larger than 1 MiB, the most the server takes: it is not sent or checked. The grid shows the last text that checked.`
      : draft.rev === 0
        ? `Version ${draft.base} as stored. Each key typed is checked by the server; the grid shows the text once it checks.`
        : !newest
          ? "Checking this text. The grid shows the last text that checked."
          : checked.problems.length > 0
            ? "The grid shows the last text that checked."
            : "This text checked: the grid shows it.";

  return (
    <aside className="json-pane sheet" aria-labelledby="json-title">
      <header className="editor-head">
        <h2 id="json-title">
          {"{ }"} JSON <span className="quiet">version {String(draft.base)}{draft.rev > 0 ? `, revision ${draft.rev}` : ""}</span>
        </h2>
        <button type="button" className="quiet-button" onClick={close} aria-keyshortcuts="Escape">
          Close
        </button>
      </header>
      <p className={`json-status${behind || size > MOST ? " behind" : newest && draft.rev > 0 ? " fine" : ""}`} role="status">
        {status}
      </p>
      <div className="json-text">
        <pre className="json-lines" ref={gutter} aria-hidden="true">
          {lines}
        </pre>
        <textarea
          ref={area}
          aria-label="The dashboard's JSON"
          aria-describedby="json-keys"
          value={text}
          spellCheck={false}
          autoCapitalize="off"
          autoComplete="off"
          autoCorrect="off"
          wrap="off"
          onChange={(e) => type(e.target.value)}
          onKeyDown={keys}
          onFocus={() => setHolds(true)}
          onScroll={(e) => {
            if (gutter.current) gutter.current.style.transform = `translateY(${-e.currentTarget.scrollTop}px)`;
          }}
        />
      </div>
      <p className="field-help" id="json-keys">
        {holds ? "Tab indents by two spaces. Esc lets go of the text, so that Tab leaves it; a second Esc closes the pane." : "Tab now leaves the text. Esc closes the pane."}
        <span className="json-size"> {size.toLocaleString("en-US")} bytes</span>
      </p>
      {problems.length > 0 && (
        <ul className="json-problems" aria-label={newest ? "What the check found in this text" : "What the check found in an earlier text"}>
          {problems.map((f) => (
            <li key={`${f.problem.at} ${f.problem.why}`}>
              <button type="button" onClick={() => show(f)}>
                <span className="json-where">
                  Line {f.line}, column {f.column}: {f.problem.at}
                </span>{" "}
                <span className="json-why">{f.problem.why}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </aside>
  );
}

// One trace's spans as a waterfall: each span under its parent, a bar from its start for its
// duration on the trace's own time. A span that failed says so in words. A trace whose root was
// never received says that too, and its spans are drawn from the earliest one held.
//
// Every row held is shown once, whatever the rows say of each other: a later row with a span's
// ID is shown after the first and said to be another, a span whose parent was not received
// starts a tree of its own and says so, and spans whose parents loop back to them are shown
// from the earliest of them, and say that.

import { big } from "./api";
import { millis } from "./format";
import { clock } from "./time";
import type { SpanView } from "./types";

interface Placed {
  span: SpanView;
  depth: number;
  /** What the row says of its place, when it is not simply under its parent. */
  note: string | null;
  /** The row's place among the rows held. */
  n: number;
}

const COPY = "another row with this span's ID";
const ORPHAN = "its parent span was not received";

/** Each row held, once: each span after its parent, children by start, a later row of an ID after the first. */
function order(spans: SpanView[]): Placed[] {
  const starts = spans.map((s) => big(s.start_ns));
  const byStart = spans.map((_, i) => i).sort((a, b) => (starts[a] < starts[b] ? -1 : starts[a] > starts[b] ? 1 : a - b));
  const rank = new Map(byStart.map((i, r) => [i, r]));
  // The earliest row of an ID is the span. Children are indexed once, by it.
  const first = new Map<string, number>();
  const copies = new Map<number, number[]>();
  for (const i of byStart) {
    const earlier = first.get(spans[i].span_id);
    if (earlier === undefined) first.set(spans[i].span_id, i);
    else copies.set(earlier, [...(copies.get(earlier) ?? []), i]);
  }
  const children = new Map<string, number[]>();
  for (const i of first.values()) {
    const parent = spans[i].parent_span_id;
    if (parent && parent !== spans[i].span_id && first.has(parent)) children.set(parent, [...(children.get(parent) ?? []), i]);
  }
  for (const list of children.values()) list.sort((a, b) => rank.get(a)! - rank.get(b)!);

  const seen = new Set<number>();
  const out: Placed[] = [];
  const walk = (start: number, note: string | null) => {
    const stack: [number, number, string | null][] = [[start, 0, note]];
    while (stack.length > 0) {
      const [i, depth, said] = stack.pop()!;
      if (seen.has(i)) continue;
      seen.add(i);
      out.push({ span: spans[i], depth, note: said, n: i });
      const next: [number, number, string | null][] = [...(copies.get(i) ?? []).map((c): [number, number, string | null] => [c, depth, COPY]), ...(children.get(spans[i].span_id) ?? []).map((c): [number, number, string | null] => [c, depth + 1, null])];
      for (let n = next.length - 1; n >= 0; n--) stack.push(next[n]);
    }
  };
  const isFirst = (i: number) => first.get(spans[i].span_id) === i;
  // The roots: a span with no parent, and one whose parent was not received.
  for (const i of byStart) {
    if (!isFirst(i)) continue;
    const parent = spans[i].parent_span_id;
    if (!parent) walk(i, null);
    else if (!first.has(parent)) walk(i, ORPHAN);
  }
  // What is left is in a loop of parents, or under one: shown from its earliest span.
  for (const i of byStart) {
    if (seen.has(i) || !isFirst(i)) continue;
    walk(i, spans[i].parent_span_id === spans[i].span_id ? "it names itself as its parent" : "its parents loop back to it");
  }
  return out;
}

export function Waterfall({ spans, missingRoot }: { spans: SpanView[]; missingRoot: boolean }) {
  if (spans.length === 0) return <p className="quiet">No span of this trace is held.</p>;
  const placed = order(spans);
  let start = big(spans[0].start_ns);
  let end = start;
  for (const s of spans) {
    const from = big(s.start_ns);
    const to = from + big(s.duration_ns);
    if (from < start) start = from;
    if (to > end) end = to;
  }
  const length = Number(end - start) || 1;
  return (
    <>
      {missingRoot && (
        <p className="problem waterfall-note">Its root span was not received: the trace is drawn from the {spans.length === 1 ? "one span" : `${spans.length} spans`} held, and may be longer than shown.</p>
      )}
      <p className="quiet">
        From {clock(start)}, {millis(length / 1e6)} in all.
      </p>
      <ol className="waterfall" aria-label="Spans, each under its parent">
        {placed.map(({ span, depth, note, n }) => {
          const failed = span.status === "error";
          const left = (Number(big(span.start_ns) - start) / length) * 100;
          const width = Math.max(0.4, (Number(big(span.duration_ns)) / length) * 100);
          return (
            <li key={n} className={failed ? "failed" : undefined}>
              <span className="span-name" style={{ paddingLeft: `${depth * 1.1}rem` }}>
                {span.name} <span className="quiet">{span.service}</span>
              </span>
              <span className="span-bar" aria-hidden="true">
                <span className="bar" style={{ left: `${left}%`, width: `${width}%` }} />
              </span>
              <span className="span-time">{millis(Number(big(span.duration_ns)) / 1e6)}</span>
              <span className="span-status">{failed ? `failed${span.status_message ? `: ${span.status_message}` : ""}` : span.status === "ok" ? "ok" : ""}</span>
              {note && (
                <span className="span-note" style={{ paddingLeft: `${depth * 1.1}rem` }}>
                  {note}
                </span>
              )}
            </li>
          );
        })}
      </ol>
    </>
  );
}

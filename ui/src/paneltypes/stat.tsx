// `stat`: one figure, large, then up to three `also` figures small under it, each with its label,
// then the `area` query over the range: a line over a gradient of the figure's tone that fades to
// nothing at the baseline.
//
// - The figure wears its tone (palette.ts's toneOf): a state's colour, with its icon and its
//   word, only by a threshold; violet only by its document; ink otherwise. With no value, its
//   why is said in its place, in the muted ink.
// - The area: a query of rate, increase or count_rate is added over its lines at each step, only
//   where every line has a value. Any other function draws one line. A step with no value is a
//   gap. The area is drawn whether the figure has a value or not.
// - A figure alone, with no area and no small figures, is as large as its panel lets it be: its
//   height, less its state's line, and its width, from 30 px to 72.

import { useEffect, useMemo, useRef } from "react";
import { FigureField, SelectField } from "../board/fields";
import { StateIcon } from "../board/StateIcon";
import type { Figure } from "../dash/document";
import { alpha, BOARD_GROUP, useBox, useChart, type EChartsOption } from "../dash/echarts";
import type { Reading } from "../dash/figures";
import { added, linesOf, type Line } from "../dash/lines";
import { TONE, WORD, toneOf } from "../dash/palette";
import { figureOf, readFigure, refusedAt, saidOf, stated } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { byUnit } from "../format";

export interface StatOptions {
  figure: Figure;
  also: Figure[];
  area: { query: string } | null;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: StatOptions } | { why: string } {
  if (!isObject(raw)) return { why: "a stat's options are an object with its figure" };
  if (raw.figure === undefined) return { why: "a stat needs a figure, and its options have none" };
  const figure = figureOf(raw.figure, "its figure");
  if (typeof figure === "string") return { why: figure };
  const also: Figure[] = [];
  if (raw.also !== undefined) {
    if (!Array.isArray(raw.also) || raw.also.length > 3) return { why: "its also is a list of at most 3 figures" };
    for (const [i, f] of raw.also.entries()) {
      const read = figureOf(f, `also figure ${i + 1}`);
      if (typeof read === "string") return { why: read };
      also.push(read);
    }
  }
  let area: { query: string } | null = null;
  if (raw.area !== undefined) {
    if (!isObject(raw.area) || typeof raw.area.query !== "string") return { why: "its area names no query" };
    area = { query: raw.area.query };
  }
  return { options: { figure, also, area } };
}

/** The area's one line, and what its answer could not give; or why there is none. */
function areaOf(query: string, o: StatOptions, snapshot: Snapshot): { line: Line; notes: string[] } | { why: string } {
  const answered = snapshot.answers[query];
  if (answered === undefined) return { why: `the area's query ${query} is not one of this panel's` };
  const said = saidOf(answered);
  if (said !== null || !("answer" in answered)) return { why: said ?? "" };
  // A workload's, a host's or several aggregates' area reads the field its figure names.
  const reader = [o.figure, ...o.also].find((f) => "query" in f.value && f.value.query === query);
  const field = reader && "query" in reader.value ? (reader.value.field ?? null) : null;
  const read = linesOf(answered.answer, field);
  if ("why" in read) return read;
  const fn = answered.answer.fn ?? "rate";
  const adds = answered.answer.kind === "app-series" && (fn === "rate" || fn === "increase" || fn === "count_rate");
  if (read.lines.length === 0) return { why: "the area's answer has no series" };
  // A total of fewer series than the answer has is not the total: a gap, and why.
  if (adds && read.short.length > 0) return { why: `the area's total is not known: ${read.short[0]}` };
  if (adds) return { line: added(read.lines), notes: read.notes };
  if (read.lines.length > 1) return { why: `the area draws one line, and its answer has ${read.lines.length}: give its query a where that picks one` };
  return { line: read.lines[0], notes: read.notes };
}

/** The area: the line, over its gradient, on canvas. Steps with no value are gaps. */
function Area({ line, from, to, colour }: { line: Line; from: bigint; to: bigint; colour: string }) {
  const option = useMemo<EChartsOption>(() => {
    const data = line.times.map((t, i) => [Number(t - from) / 1e9, line.values[i] ?? "-"]);
    const lowest = Math.min(0, ...line.values.filter((v): v is number => v !== null));
    return {
      grid: { left: 0, right: 0, top: 3, bottom: 0 },
      xAxis: { type: "value", min: 0, max: Number(to - from) / 1e9, show: false },
      yAxis: { type: "value", min: lowest, show: false, splitLine: { show: false } },
      series: [
        {
          type: "line",
          data,
          silent: true,
          showSymbol: false,
          connectNulls: false,
          smooth: 0.18,
          lineStyle: { width: 2, color: colour },
          itemStyle: { color: colour },
          areaStyle: {
            color: {
              type: "linear",
              x: 0,
              y: 0,
              x2: 0,
              y2: 1,
              colorStops: [
                { offset: 0, color: alpha(colour, 0.42) },
                { offset: 0.55, color: alpha(colour, 0.12) },
                { offset: 0.9, color: alpha(colour, 0) },
                { offset: 1, color: alpha(colour, 0) },
              ],
            },
          },
        },
      ],
    };
  }, [line, from, to, colour]);
  const ref = useChart(option, { group: BOARD_GROUP });
  return <div className="stat-area" ref={ref} aria-hidden="true" />;
}

/** A lone figure's smallest and largest size, in px. */
const LONE = { smallest: 30, largest: 72 } as const;

/** The size a lone figure of these characters takes in a box: its height, less the state's line, and its width, within LONE. */
function loneSize(box: { width: number; height: number }, characters: number, stated: boolean): number {
  const high = (box.height - (stated ? 20 : 0)) / 1.05;
  // A figure's characters are about 0.6 of its size wide; a little room is kept at the right.
  const wide = (box.width - 4) / (Math.max(1, characters) * 0.62);
  return Math.round(Math.max(LONE.smallest, Math.min(LONE.largest, high * 0.85, wide)));
}

/** The figure, large, in its tone. Its value glows once when a refresh changes it. */
function Large({ at, reading, figure, size }: { at: string; reading: Reading; figure: Figure; size?: number }) {
  const tone = toneOf(reading, figure);
  const before = useRef<number | null | undefined>(undefined);
  const changed = before.current !== undefined && before.current !== null && reading.value !== null && before.current !== reading.value;
  useEffect(() => {
    before.current = reading.value;
  }, [reading.value]);
  const words = stated(reading, figure);
  return (
    <>
      <p key={changed ? `v${reading.value}` : "figure"} className={`figure tone-${tone}${reading.value === null ? " no-value" : ""}${changed ? " figure-glows" : ""}`} data-figure={at} data-value={reading.value === null ? undefined : String(reading.value)} data-state={reading.state} style={size === undefined || reading.value === null ? undefined : { fontSize: size }}>
        {reading.value === null ? reading.why : byUnit(reading.value, figure.unit)}
      </p>
      {words !== null && (
        <p className="figure-state">
          <StateIcon state={reading.state} />
          <span>{words}</span>
        </p>
      )}
    </>
  );
}

function Stat({ snapshot, options: given, drew }: RenderProps) {
  const o = given as StatOptions;
  const id = snapshot.panel.id;
  const main = useMemo(() => refusedAt(snapshot, "/figure") ?? readFigure(o.figure, snapshot), [o, snapshot]);
  const also = useMemo(() => o.also.map((f, i) => refusedAt(snapshot, `/also/${i}`) ?? readFigure(f, snapshot)), [o, snapshot]);
  const area = useMemo(() => (o.area ? areaOf(o.area.query, o, snapshot) : null), [o, snapshot]);
  const said = [...[main, ...also].filter((r) => r.value === null).map((r) => r.why ?? ""), ...(area === null ? [] : "why" in area ? [area.why] : area.notes)];
  const values = [main, ...also].filter((r) => r.value !== null).length;
  const saying = JSON.stringify(said);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);
  const lone = o.also.length === 0 && o.area === null;
  const [stage, box] = useBox();
  const size = lone && box && main.value !== null ? loneSize(box, byUnit(main.value, o.figure.unit).length, stated(main, o.figure) !== null) : undefined;
  return (
    <div className={`stat${lone ? " lone" : ""}`} ref={lone ? stage : undefined}>
      <Large at={`${id}/figure`} reading={main} figure={o.figure} size={size} />
      {o.also.length > 0 && (
        <ul className="also">
          {o.also.map((f, i) => {
            const r = also[i];
            return (
              <li key={i} data-figure={`${id}/also/${i}`} data-value={r.value === null ? undefined : String(r.value)} data-state={r.state} className={r.value === null ? "no-value" : undefined}>
                {r.value !== null && r.state !== "fine" && <StateIcon state={r.state} />}
                {[f.label, r.value === null ? r.why : byUnit(r.value, f.unit)].filter(Boolean).join(" ")}
                {/* The icon is hidden from a screen reader: its state's word is beside it. */}
                {r.value !== null && r.state !== "fine" && <span className="also-word">{` ${WORD[r.state]}`}</span>}
              </li>
            );
          })}
        </ul>
      )}
      {area !== null && "line" in area && <Area line={area.line} from={snapshot.from} to={snapshot.to} colour={TONE[toneOf(main, o.figure)]} />}
      {area !== null && "why" in area && <p className="area-why">{area.why}</p>}
      {area !== null && "line" in area && area.notes.length > 0 && (
        <ul className="notes">
          {area.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** The side editor's form: the figure, the area under it, and up to three small figures. */
function StatForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  const queries = (panel.queries ?? []).map((q) => q.id);
  const also = Array.isArray(raw.also) ? raw.also : [];
  const area = isObject(raw.area) && typeof raw.area.query === "string" ? raw.area.query : "";
  return (
    <>
      <FigureField legend="The figure" at="/options/figure" figure={raw.figure} queries={queries} onSet={onPanel} />
      <SelectField label="Area under it" at="/options/area" value={area} blank="No area" choices={queries.map((q) => [q, `Query ${q}, over the range`] as const)} onSet={(at, q) => onPanel(at, q === undefined ? undefined : { query: q })} help="The query whose series is drawn over the range, under the figure." />
      {also.map((f, i) => (
        <div key={i} className="field-stack">
          <FigureField legend={`Small figure ${i + 1}`} at={`/options/also/${i}`} figure={f} queries={queries} onSet={onPanel} />
          <button type="button" className="quiet-button" onClick={() => onPanel(also.length === 1 ? "/options/also" : `/options/also/${i}`, undefined)}>
            Remove small figure {i + 1}
          </button>
        </div>
      ))}
      {also.length < 3 && (
        <button type="button" className="quiet-button" onClick={() => onPanel(`/options/also/${also.length}`, { value: { query: queries[0] ?? "" } })}>
          Add a small figure
        </button>
      )}
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.stat;

export const stat: PanelType = {
  name: "stat",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats", "workload-metrics", "host-metrics"],
  options,
  overTime: (o) => (o as StatOptions).area !== null,
  needsParts: false,
  starter: () => ({ options: { figure: { value: { query: "a" } } }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }], w: 6, h: 4 }),
  Render: Stat,
  Options: StatForm,
};

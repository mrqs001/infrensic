// Charts drawn from data a test gives, and the query encoder, for tests/chart.spec.ts and the
// encoder's test. Built for the tests alone: the page's own bundle does not hold it.

import { createRoot } from "react-dom/client";
import "@fontsource/ibm-plex-sans/400.css";
import "@fontsource/ibm-plex-sans/500.css";
import "@fontsource/ibm-plex-sans/600.css";
import "../../src/theme.css";
import "../../src/styles.css";
import { Chart, ChartGroup, type Series } from "../../src/Chart";
import { encode, get, giveToken, type Query } from "../../src/api";

export interface SpecSeries {
  key: string;
  label: string;
  grid: "bucket" | "instant";
  width: string;
  points: [string, number | null][];
  steps?: boolean;
}

export interface Spec {
  id: string;
  title: string;
  from: string;
  to: string;
  v?: string;
  form?: "line" | "area" | "stacked";
  unit?: string;
  digits?: number;
  series: SpecSeries[];
  rules?: { label: string; value: number }[];
  marks?: { t: string; label: string }[];
  incomplete?: { refused?: string[]; truncated?: boolean; availableFrom?: string; missing?: string };
  note?: string;
}

const root = createRoot(document.getElementById("root")!);
const zooms: [string, string][] = [];

function series(s: SpecSeries): Series {
  return { key: s.key, label: s.label, grid: s.grid, width: BigInt(s.width), steps: s.steps, points: s.points.map(([t, value]) => ({ t: BigInt(t), value })) };
}

function render(specs: Spec[]) {
  root.render(
    <ChartGroup onZoom={(from, to) => zooms.push([String(from), String(to)])}>
      {specs.map((s) => (
        <section key={s.id} className="harness-panel">
          <Chart
            id={s.id}
            title={s.title}
            from={BigInt(s.from)}
            to={BigInt(s.to)}
            v={s.v === undefined ? null : BigInt(s.v)}
            form={s.form}
            series={s.series.map(series)}
            format={(v) => `${v.toFixed(s.digits ?? 2)}${s.unit ? ` ${s.unit}` : ""}`}
            rules={s.rules}
            marks={s.marks?.map((m) => ({ t: BigInt(m.t), label: m.label }))}
            note={s.note}
            incomplete={s.incomplete && { ...s.incomplete, availableFrom: s.incomplete.availableFrom === undefined ? null : BigInt(s.incomplete.availableFrom) }}
          />
        </section>
      ))}
    </ChartGroup>,
  );
}

/** Asks a path with the page's own encoder; the answer is what the test's route made of it. */
async function echo(path: string, query: Query): Promise<unknown> {
  giveToken("harness");
  return get(path, query);
}

declare global {
  interface Window {
    harness: { render: typeof render; zooms: typeof zooms; encode: typeof encode; echo: typeof echo };
  }
}

window.harness = { render, zooms, encode, echo };
document.body.dataset.ready = "yes";

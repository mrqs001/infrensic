// Orchard's telemetry queries share the page's range, step and K.

import { big, get, type Query } from "./api";
import type { Series } from "./Chart";
import { keyId } from "./parties";
import type { Frame } from "./state";
import { NS } from "./time";
import type { AppSeriesAnswer, SourcesAnswer } from "./types";

/** The seconds between two points of an app chart: the page's step. */
export function stepS(frame: Frame): number {
  return Number(frame.step / NS);
}

/** Grafana's `$__rate_interval` for Orchard's 15-second scrape interval. */
export function rateWindow(frame: Frame): number {
  return Math.max(60, stepS(frame) + 15);
}

/** A series question over the page's range. */
export function askSeries(frame: Frame, q: Query, signal: AbortSignal): Promise<AppSeriesAnswer> {
  return get<AppSeriesAnswer>("/v1/app/series", { from: frame.from, to: frame.to, step_s: stepS(frame), k: frame.k, ...q }, signal);
}

/** An answer's series as a chart's: instants a step apart. */
export function charted(a: AppSeriesAnswer, label: (labels: Record<string, string>) => string, key = ""): Series[] {
  const steps = a.steps.map(big);
  const width = BigInt(Math.round(a.step_s * 1e9));
  return a.series.map((s, i) => ({ key: `${key}${i}:${JSON.stringify(s.labels)}`, label: label(s.labels), grid: "instant", width, points: steps.map((t, n) => ({ t, value: s.values[n] ?? null })) }));
}

/**
 * Join numerator and denominator by their grouping labels at each step. Clamp the denominator
 * to the given floor. A missing value leaves a gap in the chart.
 */
export function ratio(num: AppSeriesAnswer, den: AppSeriesAnswer, floor: number, label: (labels: Record<string, string>) => string, key = "ratio"): Series[] {
  const steps = den.steps.map(big);
  const width = BigInt(Math.round(den.step_s * 1e9));
  return den.series.map((d, i) => {
    const n = num.series.find((s) => JSON.stringify(s.labels) === JSON.stringify(d.labels));
    return {
      key: `${key}${i}:${JSON.stringify(d.labels)}`,
      label: label(d.labels),
      grid: "instant" as const,
      width,
      points: steps.map((t, j) => {
        const top = n?.values[j] ?? null;
        const bottom = d.values[j] ?? null;
        return { t, value: top === null || bottom === null ? null : top / Math.max(bottom, floor) };
      }),
    };
  });
}

/** What a refused part of an answer says, for a chart's notes. */
export function refusals(...answers: (AppSeriesAnswer | null | undefined)[]): string[] {
  return answers.flatMap((a) => a?.refused.map((r) => `${Object.entries(r.labels).map(([k, v]) => `${k}=${v}`).join(", ") || "a series"}: ${r.why}`) ?? []);
}

export function askSources(frame: Frame, signal: AbortSignal): Promise<SourcesAnswer> {
  return get<SourcesAnswer>("/v1/app/sources", { from: frame.from, to: frame.to, k: frame.k }, signal);
}

/** The signals each workload has from the sources tied to it. */
export function tiedSignals(answer: SourcesAnswer | null): Map<string, Set<string>> {
  const out = new Map<string, Set<string>>();
  for (const { source, tie } of answer?.sources ?? []) {
    if (!("Tied" in tie)) continue;
    const id = keyId(tie.Tied.workload);
    if (!out.has(id)) out.set(id, new Set());
    for (const s of source.signals) out.get(id)!.add(s);
  }
  return out;
}

// A small chart that is not interactive: a series over the page's range, drawn on a scale it may
// share with others, with a gap where there is no value. It opens nothing itself: the tile or row
// it is in opens the full chart.

import { useId } from "react";
import type { Series } from "./Chart";

interface Props {
  series: Series;
  from: bigint;
  to: bigint;
  /** The top of the scale: shared by the charts of one grid. The series' own largest when not given. */
  max?: number;
  /** Where V is, drawn as a thin mark. */
  v?: bigint | null;
  height?: number;
  /** A limit, drawn as a dashed line where it is known. */
  limit?: Series | null;
  label: string;
}

const W = 240;

export function Spark({ series, from, to, max, v, height = 34, limit, label }: Props) {
  const id = useId();
  const values = series.points.flatMap((p) => (p.value === null ? [] : [p.value]));
  const top = Math.max(max ?? 0, ...values, 1e-12);
  const length = Number(to - from) || 1;
  const x = (t: bigint) => (Number(t - from) / length) * W;
  const y = (value: number) => height - 1 - (Math.max(0, value) / top) * (height - 3);
  const at = (t: bigint) => (series.grid === "bucket" ? t + series.width / 2n : t);
  const runs: { t: bigint; value: number }[][] = [];
  let run: { t: bigint; value: number }[] = [];
  for (const p of series.points) {
    if (p.value === null || p.t + (series.grid === "bucket" ? series.width : 0n) < from || p.t > to) {
      if (run.length) runs.push(run);
      run = [];
    } else run.push({ t: p.t, value: p.value });
  }
  if (run.length) runs.push(run);
  const limitRuns: string[] = [];
  if (limit) {
    let d = "";
    for (const p of limit.points) {
      if (p.value === null || p.value > top * 1.02) {
        if (d) limitRuns.push(d);
        d = "";
        continue;
      }
      const seg = `${x(p.t < from ? from : p.t).toFixed(1)},${y(p.value).toFixed(1)}H${x(p.t + limit.width > to ? to : p.t + limit.width).toFixed(1)}`;
      d += d ? `L${seg}` : `M${seg}`;
    }
    if (d) limitRuns.push(d);
  }
  return (
    <svg className="spark" viewBox={`0 0 ${W} ${height}`} preserveAspectRatio="none" height={height} role="img" aria-labelledby={`${id}-t`} data-max={top} data-runs={runs.length}>
      <title id={`${id}-t`}>{label}</title>
      <line className="spark-base" x1={0} x2={W} y1={height - 0.5} y2={height - 0.5} />
      {runs.map((r, i) => {
        const pts = r.map((p) => `${x(at(p.t)).toFixed(1)},${y(p.value).toFixed(1)}`);
        if (r.length === 1) return <circle key={i} className="spark-dot" cx={x(at(r[0].t))} cy={y(r[0].value)} r={1.6} />;
        return (
          <g key={i}>
            <path className="spark-area" d={`M${pts[0].split(",")[0]},${height}L${pts.join("L")}L${pts[pts.length - 1].split(",")[0]},${height}Z`} />
            <path className="spark-line" d={`M${pts.join("L")}`} vectorEffect="non-scaling-stroke" />
          </g>
        );
      })}
      {limitRuns.map((d, i) => (
        <path key={`l${i}`} className="spark-limit" d={d} vectorEffect="non-scaling-stroke" />
      ))}
      {v !== undefined && v !== null && v >= from && v <= to && <line className="spark-v" x1={x(v)} x2={x(v)} y1={0} y2={height} vectorEffect="non-scaling-stroke" />}
    </svg>
  );
}

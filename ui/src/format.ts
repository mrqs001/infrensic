// How numbers are written on the page: one way each, so a figure reads the same in a tile, a
// chart, a table and a test. An absent value is never written as zero: callers say it in words.

const KIB = 1024;
const MIB = KIB * 1024;
const GIB = MIB * 1024;

/** Cores: two decimals under ten, one under a hundred. */
export function cores(v: number): string {
  return v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2);
}

/** Bytes, in the largest unit that keeps a whole number in front. */
export function bytes(v: number): string {
  const a = Math.abs(v);
  if (a >= GIB) return `${(v / GIB).toFixed(1)} GiB`;
  if (a >= MIB) return `${(v / MIB).toFixed(a >= 100 * MIB ? 0 : 1)} MiB`;
  if (a >= KIB) return `${(v / KIB).toFixed(a >= 100 * KIB ? 0 : 1)} KiB`;
  return `${v.toFixed(0)} B`;
}

export const bytesPerSecond = (v: number) => `${bytes(v)}/s`;

/** The unit a byte chart's ticks are round in: the largest of KiB, MiB and GiB its top reaches. */
export function byteUnit(series: { points: { value: number | null }[] }[]): number {
  const top = Math.max(0, ...series.flatMap((s) => s.points.map((p) => p.value ?? 0)));
  return top >= GIB ? GIB : top >= MIB ? MIB : top >= KIB ? KIB : 1;
}

/** A rate a second: two decimals under ten, so 0.8 reads 0.80. */
export function perSecond(v: number): string {
  const a = Math.abs(v);
  return a >= 1000 ? v.toFixed(0) : a >= 10 ? v.toFixed(1) : v.toFixed(2);
}

/** A share of one, as a percentage with one decimal. */
export function percent(v: number): string {
  return `${(v * 100).toFixed(1)}%`;
}

/** Seconds, as milliseconds below one second and seconds above. */
export function seconds(v: number): string {
  if (v < 1) return `${(v * 1000).toFixed(v < 0.01 ? 1 : 0)} ms`;
  return `${v.toFixed(2)} s`;
}

/** Milliseconds as a log line gives them. */
export function millis(v: number): string {
  return v >= 1000 ? `${(v / 1000).toFixed(2)} s` : `${v >= 10 ? v.toFixed(0) : v.toFixed(1)} ms`;
}

/** A count: whole, with thousands apart. */
export function count(v: number): string {
  return Math.round(v).toLocaleString("en-US");
}

/** A plain number with up to two decimals: a load, a gauge. */
export function plain(v: number): string {
  const a = Math.abs(v);
  return a >= 1000 ? count(v) : a >= 10 ? v.toFixed(1) : v.toFixed(2);
}

/** "1 host", "2 hosts". */
export function many(n: number, one: string, more = `${one}s`): string {
  return `${n.toLocaleString("en-US")} ${n === 1 ? one : more}`;
}

/**
 * A value in its unit, as a figure, a threshold and a legend write it: `s` as seconds ("73 ms",
 * "1.46 s"), `ms` as milliseconds, `%` as a share of one, `bytes`, `cores` ("0.40 cores"),
 * `req/s` ("6.78/s"), and any other unit after a plain number and a space.
 */
export function byUnit(value: number, unit: string | undefined): string {
  switch (unit) {
    case "s":
      return seconds(value);
    case "ms":
      return millis(value);
    case "%":
      return percent(value);
    case "bytes":
      return bytes(value);
    case "cores":
      return `${cores(value)} cores`;
    case "req/s":
      return `${perSecond(value)}/s`;
    case undefined:
    case "":
      // A whole number with no unit is a count of things, such as people or requests: whole, with
      // thousands apart ("7", "12,345"), never "7.00".
      return Number.isInteger(value) ? count(value) : plain(value);
    default:
      return `${plain(value)} ${unit}`;
  }
}

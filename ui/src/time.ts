// Times are nanoseconds since 1970, as BigInt. They are shown in the browser's time zone, to the nanosecond.

export const NS = 1_000_000_000n;

function pad(n: number | bigint, width: number): string {
  return String(n).padStart(width, "0");
}

/** "25 Nov 2026, 14:02:11.123456789" in local time. */
export function showTime(given: bigint | number): string {
  const ns = typeof given === "bigint" ? given : BigInt(given);
  const ms = Number(ns / 1_000_000n);
  const d = new Date(ms);
  const fraction = pad(((ns % NS) + NS) % NS, 9);
  const date = d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
  return `${date}, ${pad(d.getHours(), 2)}:${pad(d.getMinutes(), 2)}:${pad(d.getSeconds(), 2)}.${fraction}`;
}

/** How long ago, in plain words, from `now`. */
export function ago(ns: bigint, now: bigint): string {
  const s = Number((now - ns) / NS);
  if (s < 0) return "after this time";
  if (s < 90) return `${s} s before`;
  if (s < 5400) return `${Math.round(s / 60)} min before`;
  return `${Math.round(s / 3600)} h before`;
}

/** The value for a datetime-local input, to the second, in local time. */
export function toInput(ns: bigint): string {
  const d = new Date(Number(ns / 1_000_000n));
  return `${d.getFullYear()}-${pad(d.getMonth() + 1, 2)}-${pad(d.getDate(), 2)}T${pad(d.getHours(), 2)}:${pad(d.getMinutes(), 2)}:${pad(d.getSeconds(), 2)}`;
}

export function fromInput(value: string): bigint | null {
  const ms = new Date(value).getTime();
  return Number.isNaN(ms) ? null : BigInt(ms) * 1_000_000n;
}

export const MINUTE = 60n * NS;
export const HOUR = 60n * MINUTE;
export const DAY = 24n * HOUR;

/** "14:02:11" in local time, to the second: a chart's own times. */
export function clock(ns: bigint): string {
  const d = new Date(Number(ns / 1_000_000n));
  return `${pad(d.getHours(), 2)}:${pad(d.getMinutes(), 2)}:${pad(d.getSeconds(), 2)}`;
}

/** "14:02" in local time: an axis's ticks over a long range. */
export function hhmm(ns: bigint): string {
  return clock(ns).slice(0, 5);
}

/** A length of time in plain words: "15 s", "3 min", "1 h 30 min". */
export function span(ns: bigint): string {
  const s = Number(ns / NS);
  if (s < 90) return `${s} s`;
  if (s < 5400) return `${Math.round(s / 60)} min`;
  const h = Math.floor(s / 3600);
  const m = Math.round((s % 3600) / 60);
  return m === 0 ? `${h} h` : `${h} h ${m} min`;
}

const NICE_S = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 259200, 604800, 1209600];

/**
 * The step V moves by and a chart is read in: the shortest clean length of which 240 cover the
 * range, to the nanosecond, so a range with a fraction of a second never asks for 241 steps.
 */
export function stepOf(length: bigint): bigint {
  const clean = NICE_S.find((s) => 240n * BigInt(s) * NS >= length);
  if (clean !== undefined) return BigInt(clean) * NS;
  // Past every clean length: whole seconds, rounded up.
  const most = 240n * NS;
  return ((length + most - 1n) / most) * NS;
}

/** Clean times across [from, to] for an axis about `width` pixels wide, on the local clock. */
export function timeTicks(from: bigint, to: bigint, width: number): bigint[] {
  const seconds = Number(to - from) / 1e9;
  const most = Math.max(2, Math.floor(width / 90));
  const every = NICE_S.find((s) => seconds / s <= most) ?? 1209600;
  // Aligned on the local clock: a tick every hour falls on the hour where the page is read.
  const offset = BigInt(new Date(Number(from / 1_000_000n)).getTimezoneOffset()) * 60n * NS;
  const step = BigInt(every) * NS;
  const out: bigint[] = [];
  let t = from - offset;
  t = (t / step + (t % step === 0n ? 0n : 1n)) * step + offset;
  for (; t <= to; t += step) out.push(t);
  return out;
}

/** A tick's label: to the second under a minute, HH:MM within a day, date over multi-day windows. */
export function tickLabel(t: bigint, ticks: bigint[]): string {
  const apart = ticks.length > 1 ? ticks[1] - ticks[0] : MINUTE;
  if (apart < MINUTE) return clock(t);
  if (apart >= DAY) {
    const d = new Date(Number(t / 1_000_000n));
    return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }
  if (apart >= 6n * HOUR && ticks.length > 1 && ticks[ticks.length - 1] - ticks[0] > DAY) {
    const d = new Date(Number(t / 1_000_000n));
    return `${d.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${hhmm(t)}`;
  }
  return hhmm(t);
}

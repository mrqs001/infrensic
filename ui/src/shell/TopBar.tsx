// The top bar: the name, search, the range picker, following or held, the K shown, and how many
// hosts are watched: of the scope's hosts, so under a project its own, and one that names none
// says so.

import { useState, type ReactNode } from "react";
import { REFRESH_OPTIONS, setRefreshMs, useRefreshMs } from "../dash/clock";
import { projectOf, type ExploreFrame } from "../scope";
import { EXTRA_PRESETS, MAX_RANGE, PRESETS, follow, pause, pickRange, zoomTo, type Frame, type Time } from "../state";
import { clock, fromInput, showTime, toInput } from "../time";

interface Props {
  time: Time;
  frame: ExploreFrame | null;
  /** Hosts the server knows at V, and how many of them were not watched then. */
  hosts: { count: number; missing: number } | null;
  search: ReactNode;
}

/** The ranges the page offers: 5 minutes to 24 hours, following, plus optional custom range picker. */
export function RangePicker({ time, frame }: { time: Time; frame?: Frame | null }) {
  const [open, setOpen] = useState(false);
  const [fromStr, setFromStr] = useState("");
  const [toStr, setToStr] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const openCustom = () => {
    if (!open && frame) {
      setFromStr(toInput(frame.from));
      setToStr(toInput(frame.to));
      setErr(null);
    }
    setOpen((o) => !o);
  };
  const applyCustom = () => {
    if (!frame) return;
    const f = fromInput(fromStr);
    const t = fromInput(toStr);
    if (f === null || t === null || t <= f) return setErr("End time must be after start time.");
    if (t - f > MAX_RANGE) return setErr("Custom range can be at most 30 days.");
    zoomTo(frame, f, t, "drag");
    setOpen(false);
    setErr(null);
  };
  return (
    <div className="range" role="group" aria-label="Range">
      {PRESETS.map((p) => (
        <button key={p.label} type="button" aria-pressed={time.following && time.length === p.length} onClick={() => (setOpen(false), pickRange(p.length))}>
          {p.label}
        </button>
      ))}
      {frame && (
        <div className="range-custom-wrap">
          <button type="button" className="range-custom-btn" aria-expanded={open} onClick={openCustom} title="Choose a custom start and end time">
            Custom
          </button>
          {open && (
            <div className="range-custom-pop" role="dialog" aria-label="Custom time range">
              <div className="range-extra-presets">
                {EXTRA_PRESETS.map((p) => (
                  <button key={p.label} type="button" onClick={() => (setOpen(false), pickRange(p.length))}>
                    {p.label}
                  </button>
                ))}
              </div>
              <label>
                From
                <input type="datetime-local" step={1} value={fromStr} onChange={(e) => setFromStr(e.target.value)} />
              </label>
              <label>
                To
                <input type="datetime-local" step={1} value={toStr} onChange={(e) => setToStr(e.target.value)} />
              </label>
              {err && <p className="range-custom-err">{err}</p>}
              <div className="range-custom-actions">
                <button type="button" onClick={applyCustom}>Apply</button>
                <button type="button" onClick={() => setOpen(false)}>Cancel</button>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** Auto-refresh cadence selector when following live data. */
export function RefreshPicker({ following }: { following: boolean }) {
  const ms = useRefreshMs();
  if (!following) return null;
  return (
    <select
      className="refresh-picker"
      aria-label="Refresh interval"
      title="Live refresh interval"
      value={String(ms)}
      onChange={(e) => setRefreshMs(Number(e.target.value))}
    >
      {REFRESH_OPTIONS.map((o) => (
        <option key={o.ms} value={String(o.ms)}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

/** "2 hosts, all covered", "3 hosts of orchard, 1 not covered at this time", "standin names no host". */
function hostsWords(hosts: Props["hosts"], project: string | null): string {
  if (!hosts) return "";
  if (hosts.count === 0 && project !== null) return `${project} names no host`;
  return `${hosts.count} ${hosts.count === 1 ? "host" : "hosts"}${project ? ` of ${project}` : ""}${hosts.missing ? `, ${hosts.missing} not covered at this time` : ", all covered"}`;
}

export function TopBar({ time, frame, hosts, search }: Props) {
  const refreshMs = useRefreshMs();
  const refreshLabel = REFRESH_OPTIONS.find((o) => o.ms === refreshMs)?.label ?? `${Math.round(refreshMs / 1000)} s`;
  const range = time.following
    ? `Last ${PRESETS.find((p) => p.length === time.length)?.label ?? `${Number(time.length / 60_000_000_000n)} min`}, every ${refreshLabel}`
    : `${clock(time.from)} to ${clock(time.to)}, held`;
  return (
    <header className="topbar">
      <h1>Infrensic</h1>
      {search}
      <RangePicker time={time} frame={frame} />
      <button type="button" className="follow" aria-pressed={time.following} onClick={() => (time.following ? frame && pause(frame) : follow())} title={time.following ? "Hold the page where it is" : "Follow the newest scans again"}>
        Follow
      </button>
      <RefreshPicker following={time.following} />
      <span className="shown-range" data-testid="shown-range" title={time.following ? undefined : `${showTime(time.from)} to ${showTime(time.to)}`}>
        {range}
      </span>
      <span className="shown-k" data-testid="shown-k" title="Every answer on the page is as the server knew it at this place in its log">
        {frame ? `K ${frame.k.toLocaleString("en-US")}` : ""}
      </span>
      <span className="hosts-summary" data-testid="summary">
        {hostsWords(hosts, frame ? projectOf(frame.scope) : null)}
      </span>
    </header>
  );
}

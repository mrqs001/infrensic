// Unified 44px Grafana-style top bar, compact Time Range picker popover (with optional
// Forensic V/K snapshot info), and Live auto-refresh control shared across Dashboards,
// Explore, Topology & Infra, and Data & Storage.

import { ChevronDown, Clock, History, Pause, Play } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { REFRESH_OPTIONS, setRefreshMs, useRefreshMs } from "../dash/clock";
import type { ExploreFrame } from "../scope";
import { EXTRA_PRESETS, MAX_RANGE, PRESETS, follow, pause, pickRange, zoomTo, type Frame, type Time, type View } from "../state";
import { clock, fromInput, showTime, toInput } from "../time";
import { sectionLabel, sectionOf } from "./AppRail";

interface TopBarProps {
  view: Exclude<View, "board">;
  viewLabel: string;
  time: Time;
  frame: ExploreFrame | null;
  search: ReactNode;
  showBand: boolean;
  onToggleBand: () => void;
}

function rangeSummary(time: Time): string {
  if (time.following) {
    const preset = [...PRESETS, ...EXTRA_PRESETS].find((p) => p.length === time.length);
    if (preset) return `Last ${preset.label}`;
    const mins = Number(time.length / 60_000_000_000n);
    return mins >= 60 ? `Last ${Math.round(mins / 60)} h` : `Last ${mins} min`;
  }
  return `${clock(time.from).slice(0, 5)} – ${clock(time.to).slice(0, 5)}`;
}

/** Compact Grafana-style time range dropdown with quick presets, custom From/To, and V/K snapshot info. */
export function RangePicker({
  time,
  frame,
  onToggleBand,
  showBand,
}: {
  time: Time;
  frame?: Frame | null;
  onToggleBand?: () => void;
  showBand?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [fromStr, setFromStr] = useState("");
  const [toStr, setToStr] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (root.current && e.target instanceof Node && !root.current.contains(e.target)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setOpen(false);
      }
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open]);

  const toggle = () => {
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
    if (t - f > MAX_RANGE) return setErr("Range can be at most 30 days.");
    zoomTo(frame, f, t, "drag");
    setOpen(false);
    setErr(null);
  };

  const summary = rangeSummary(time);

  return (
    <div className="range-wrap" ref={root}>
      <button
        type="button"
        className="tb-btn range-trigger"
        aria-expanded={open}
        data-testid="shown-range"
        title={time.following ? `Time range: ${summary}` : `${showTime(time.from)} to ${showTime(time.to)}`}
        onClick={toggle}
      >
        <Clock size={13} strokeWidth={2} aria-hidden="true" />
        <span>{summary}</span>
        <ChevronDown size={12} strokeWidth={2.2} aria-hidden="true" />
      </button>

      {open && (
        <div className="range-pop" role="dialog" aria-label="Time range">
          <div className="range-pop-head">Quick ranges</div>
          <div className="range-pop-grid" role="group" aria-label="Range">
            {PRESETS.map((p) => (
              <button
                key={p.label}
                type="button"
                className="range-opt"
                aria-pressed={time.following && time.length === p.length}
                onClick={() => {
                  setOpen(false);
                  pickRange(p.length);
                }}
              >
                {p.label}
              </button>
            ))}
          </div>
          <div className="range-pop-extras">
            {EXTRA_PRESETS.map((p) => (
              <button
                key={p.label}
                type="button"
                className="range-opt subtle"
                aria-pressed={time.following && time.length === p.length}
                onClick={() => {
                  setOpen(false);
                  pickRange(p.length);
                }}
              >
                {p.label}
              </button>
            ))}
          </div>

          {frame && (
            <>
              <div className="range-pop-divider" />
              <div className="range-pop-head">Custom absolute range</div>
              <div className="range-pop-fields">
                <label>
                  <span>From</span>
                  <input type="datetime-local" step={1} value={fromStr} onChange={(e) => setFromStr(e.target.value)} />
                </label>
                <label>
                  <span>To</span>
                  <input type="datetime-local" step={1} value={toStr} onChange={(e) => setToStr(e.target.value)} />
                </label>
              </div>
              {err && <p className="range-custom-err">{err}</p>}
              <div className="range-custom-actions">
                <button type="button" className="tb-btn primary" onClick={applyCustom}>
                  Apply
                </button>
                <button type="button" className="tb-btn" onClick={() => setOpen(false)}>
                  Cancel
                </button>
              </div>

              <div className="range-pop-divider" />
              <div className="range-pop-head">Forensic Snapshot</div>
              <div className="range-forensic">
                <div>
                  <span className="rf-k">V</span>
                  <span className="rf-v" title={showTime(frame.v)}>
                    {clock(frame.v)}
                  </span>
                </div>
                <div>
                  <span className="rf-k">K</span>
                  <span className="rf-v">{frame.k.toLocaleString("en-US")}</span>
                </div>
              </div>
              {onToggleBand && (
                <button
                  type="button"
                  className="tb-btn range-band-btn"
                  aria-pressed={showBand}
                  onClick={() => {
                    onToggleBand();
                    setOpen(false);
                  }}
                >
                  <History size={13} strokeWidth={2} aria-hidden="true" />
                  <span>{showBand ? "Hide timeline & K scrubber" : "Open timeline & K scrubber"}</span>
                </button>
              )}
            </>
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

/** Compact Grafana-style Live / Paused + cadence pill. */
export function LiveControl({ time, frame }: { time: Time; frame?: Frame | null }) {
  const ms = useRefreshMs();
  const [menuOpen, setMenuOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const label = REFRESH_OPTIONS.find((o) => o.ms === ms)?.label ?? `${Math.round(ms / 1000)} s`;

  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: PointerEvent) => {
      if (root.current && e.target instanceof Node && !root.current.contains(e.target)) setMenuOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenuOpen(false);
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [menuOpen]);

  return (
    <div className="live-control" ref={root}>
      <button
        type="button"
        className={`tb-btn live-btn${time.following ? " is-live" : ""}`}
        aria-pressed={time.following}
        disabled={!frame && time.following}
        onClick={() => (time.following ? frame && pause(frame) : follow())}
        title={time.following ? "Pause live refresh (hold current snapshot)" : "Resume live refresh"}
      >
        {time.following ? (
          <>
            <span className="live-dot" aria-hidden="true" />
            <span>{label}</span>
          </>
        ) : (
          <>
            <Play size={11} strokeWidth={2.2} aria-hidden="true" />
            <span>Follow</span>
          </>
        )}
      </button>
      {time.following && (
        <button
          type="button"
          className="tb-btn live-caret"
          aria-label="Refresh interval"
          aria-expanded={menuOpen}
          title="Change refresh interval"
          onClick={() => setMenuOpen((o) => !o)}
        >
          <ChevronDown size={12} strokeWidth={2.2} aria-hidden="true" />
        </button>
      )}
      {menuOpen && (
        <div className="live-menu" role="menu" aria-label="Refresh interval">
          {REFRESH_OPTIONS.map((o) => (
            <button
              key={o.ms}
              type="button"
              role="menuitemradio"
              aria-checked={o.ms === ms}
              className={`live-opt${o.ms === ms ? " is-active" : ""}`}
              onClick={() => {
                setRefreshMs(o.ms);
                setMenuOpen(false);
              }}
            >
              <span>Every {o.label}</span>
            </button>
          ))}
          {frame && (
            <>
              <div className="range-pop-divider" />
              <button
                type="button"
                role="menuitem"
                className="live-opt"
                onClick={() => {
                  pause(frame);
                  setMenuOpen(false);
                }}
              >
                <Pause size={12} aria-hidden="true" />
                <span>Pause (Hold V &amp; K)</span>
              </button>
            </>
          )}
        </div>
      )}
    </div>
  );
}

export function TopBar({ view, viewLabel, time, frame, search, showBand, onToggleBand }: TopBarProps) {
  const section = sectionLabel(sectionOf(view));
  return (
    <header className="topbar">
      <div className="tb-left">
        <div className="tb-crumb">
          <span className="crumb-root">{section}</span>
          <span className="crumb-sep" aria-hidden="true">
            /
          </span>
          <h1 className="crumb-title">{viewLabel}</h1>
        </div>
        {search}
      </div>
      <div className="tb-right">
        <RangePicker time={time} frame={frame} showBand={showBand} onToggleBand={onToggleBand} />
        <LiveControl time={time} frame={frame} />
        {frame && (
          <span className="sr-only" data-testid="shown-k">
            K {frame.k.toLocaleString("en-US")}
          </span>
        )}
      </div>
    </header>
  );
}

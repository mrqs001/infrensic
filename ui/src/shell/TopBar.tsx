// The top bar: the name, search, the range picker, following or held, the K shown, and how many
// hosts are watched: of the scope's hosts, so under a project its own, and one that names none
// says so.

import type { ReactNode } from "react";
import { projectOf, type ExploreFrame } from "../scope";
import { PRESETS, follow, pause, pickRange, type Time } from "../state";
import { clock, showTime } from "../time";

interface Props {
  time: Time;
  frame: ExploreFrame | null;
  /** Hosts the server knows at V, and how many of them were not watched then. */
  hosts: { count: number; missing: number } | null;
  search: ReactNode;
}

/** The ranges the page offers: the last 15 minutes to the last 24 hours, following. Explore's bar and a board's both hold it. */
export function RangePicker({ time }: { time: Time }) {
  return (
    <div className="range" role="group" aria-label="Range">
      {PRESETS.map((p) => (
        <button key={p.label} type="button" aria-pressed={time.following && time.length === p.length} onClick={() => pickRange(p.length)}>
          {p.label}
        </button>
      ))}
    </div>
  );
}

/** "2 hosts, all covered", "3 hosts of orchard, 1 not covered at this time", "standin names no host". */
function hostsWords(hosts: Props["hosts"], project: string | null): string {
  if (!hosts) return "";
  if (hosts.count === 0 && project !== null) return `${project} names no host`;
  return `${hosts.count} ${hosts.count === 1 ? "host" : "hosts"}${project ? ` of ${project}` : ""}${hosts.missing ? `, ${hosts.missing} not covered at this time` : ", all covered"}`;
}

export function TopBar({ time, frame, hosts, search }: Props) {
  const range = time.following
    ? `Last ${PRESETS.find((p) => p.length === time.length)?.label ?? `${Number(time.length / 60_000_000_000n)} min`}, every 30 s`
    : `${clock(time.from)} to ${clock(time.to)}, held`;
  return (
    <header className="topbar">
      <h1>Infrensic</h1>
      {search}
      <RangePicker time={time} />
      <button type="button" className="follow" aria-pressed={time.following} onClick={() => (time.following ? frame && pause(frame) : follow())} title={time.following ? "Hold the page where it is" : "Follow the newest scans again"}>
        Follow
      </button>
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

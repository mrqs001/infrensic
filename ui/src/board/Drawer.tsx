// The drawer beside the board: the panels a part, a row or a line opens,
// and the panels that live there alone (`"drawer": true`).
//
// - Each panel in it is the board's own cell, drawn from its own snapshot. A panel of the grid
//   wants the same requests as on the grid, so the board's Asker gives the answers it holds, and
//   nothing new is asked; one of the drawer's is asked when it opens. A panel of a type this page
//   does not draw is said here as on the grid, and never mounted.
// - It is as wide as the widest of the drawer's own panels it holds (Board.tsx), at most the window.
// - Opened from a part that reads rows, it links into Explore: "Logs of backend", "Traces of
//   backend", and for a workload part "backend's page". Each is made with exploreAddress from the
//   snapshot the part was drawn from, its held times and project version, and is followed only
//   while that snapshot is the board shown (`ActsFor`), as every outward action is.
// - Focus goes into the drawer when it opens. `Esc` closes it, the innermost thing open, and gives
//   focus back to what opened it.

import { createContext, useContext, useEffect, useLayoutEffect, useRef, type CSSProperties, type MouseEvent, type ReactNode } from "react";
import type { Snapshot } from "../dash/registry";
import { boardLink, exploreAddress, openExplore, type ExploreLink } from "../state";
import type { WorkloadKey } from "../types";
import "./drawer.css";

/**
 * Whether an action taken from what a panel drew acts now: a row's or a line's, or a link of it
 * into Explore. It acts for the snapshot it was drawn from, or not at all: only while the board
 * that snapshot is of is the one shown and the one the page's address names, at the time and the
 * values it was drawn at. The board gives it (Board.tsx); outside a board, nothing acts.
 */
export const ActsFor = createContext<(drawn: Snapshot) => boolean>(() => false);

/**
 * The titles of the board's panels, by id, so that a part can name what it opens. They are the
 * board's words, not figures of a snapshot.
 */
export const PanelTitles = createContext<ReadonlyMap<string, string>>(new Map());

/** A scope statement for panels whose evidence extends beyond the service page that opened them. */
export const DrawerScope = createContext<{ panels: readonly string[]; words: string } | null>(null);

/** What a part opened: the panels' ids, and the element that opened them. */
export interface DrawerOpen {
  panels: string[];
  from: Element;
  /**
   * The panels a clicked row could not give a value they read, by id: each the row's field it
   * lacks and the variable. Such a panel is said, not drawn: it would show an earlier choice.
   */
  unbound?: Readonly<Record<string, { parameter: string; name: string }>>;
  /**
   * The project's part a drawing's part is, when that opened the drawer and it reads rows: its
   * id, its name, its workload when it is one, and the snapshot it was drawn from.
   */
  part?: { id: string; name: string; workload: WorkloadKey | null; of: Snapshot };
}

/** What a clicked thing is called, as it says: a logs panel's `line`, else a `row`. */
export const clickedOf = (from: Element) => from.closest("[data-clicked]")?.getAttribute("data-clicked") ?? "row";

/** The name of what opened the drawer, as the element says it: a part's `data-name`. */
const nameOf = (from: Element) => from.closest("[data-name]")?.getAttribute("data-name") ?? null;

export function Drawer({ opened, width = null, onClose, children }: { opened: DrawerOpen; width?: number | null; onClose(): void; children: ReactNode }) {
  const close = useRef<HTMLButtonElement>(null);
  const scope = useContext(DrawerScope);
  const name = nameOf(opened.from);
  const label = name === null ? "Panels opened beside the board" : `Panels of ${name}`;

  // Focus goes back to what opened it; when that is no longer on the page (a refresh took the
  // part out), to the part of that name drawn now, else to the board.
  const shut = useRef(() => {});
  shut.current = () => {
    const back = opened.from.isConnected ? opened.from : name === null ? null : document.querySelector(`.board-grid [data-name="${CSS.escape(name)}"]`);
    const to = back instanceof HTMLElement || back instanceof SVGElement ? back : document.getElementById("main");
    to?.focus();
    onClose();
  };

  // Closed by the board, drawn at another revision or version, with focus in it: focus goes to the
  // board, before the drawer leaves the page. What opened it is of the board before, and goes too.
  const box = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const el = box.current;
    return () => {
      if (el !== null && el.contains(document.activeElement)) document.getElementById("main")?.focus();
    };
  }, []);

  useEffect(() => {
    close.current?.focus();
  }, [opened]);

  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      e.preventDefault();
      shut.current();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);

  return (
    <aside ref={box} className="drawer" aria-label={label} style={width === null ? undefined : ({ "--drawer-width": `${width}px` } as CSSProperties)}>
      <header className="drawer-head">
        <h2>{label}</h2>
        <button ref={close} type="button" className="drawer-close" aria-keyshortcuts="Escape" onClick={() => shut.current()}>
          Close
        </button>
      </header>
      {opened.part !== undefined && <PartLinks part={opened.part} />}
      {scope && opened.panels.some((id) => scope.panels.includes(id) && !opened.unbound?.[id]) && <p className="quiet" data-testid="trace-scope">{scope.words}</p>}
      <div className="drawer-panels">{children}</div>
    </aside>
  );
}

/** The part's links into Explore: its logs, its traces, and a workload's page. */
function PartLinks({ part }: { part: NonNullable<DrawerOpen["part"]> }) {
  const links: [string, "logs" | "traces" | "services", ExploreLink][] = [
    [`Logs of ${part.name}`, "logs", boardLink(part.of, { part: part.id })],
    [`Traces of ${part.name}`, "traces", boardLink(part.of, { part: part.id })],
  ];
  if (part.workload !== null) links.push([`${part.name}'s page`, "services", boardLink(part.of, { sel: part.workload })]);
  return (
    <nav className="drawer-links" aria-label={`${part.name} in Explore`}>
      {links.map(([words, view, link]) => (
        <ExploreOf key={view} view={view} link={link} drawn={part.of}>
          {words}
        </ExploreOf>
      ))}
    </nav>
  );
}

/** A link into Explore: a new entry, so that Back returns to the board; with a modifier, the browser's own. */
function ExploreOf({ view, link, drawn, children }: { view: "logs" | "traces" | "services"; link: ExploreLink; drawn: Snapshot; children: string }) {
  const acts = useContext(ActsFor);
  return (
    <a
      href={exploreAddress(view, link)}
      onClick={(e: MouseEvent<HTMLAnchorElement>) => {
        if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
        e.preventDefault();
        // Of the snapshot drawn, or nothing.
        if (acts(drawn)) openExplore(view, link);
      }}
    >
      {children}
    </a>
  );
}

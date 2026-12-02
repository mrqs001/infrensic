// The board: a dashboard's panels on its grid, each drawn from its own snapshot.
//
// - The text is read by its schema first: a document of a version this page has no registry for
//   is named, and nothing else of it is read.
// - The check's problems label what they touch: one under a panel's query stops that query; one
//   under its options is handed to its type; one outside any panel is said above the grid.
// - A type this page does not draw keeps its place and is never asked, read or mounted.
// - The grid: 24 columns, rows of 30 px, 12 px between panels and 16 px around. Under 1200 px
//   wide, panels stack in grid order at full width, at their own height.
// - Edit mode: panels drag by their grip and resize by their corner, over a faint 24-column grid.
//   Nothing compacts: a panel dropped on others pushes those down, and nothing else moves.
// - The drawer: a panel with `"drawer": true` is never on the grid. It opens beside
//   the board when a part, a row or a line names it, as wide and high as its grid's w and h. In
//   edit mode a row under the grid lists the drawer's panels, each opening the side editor; the
//   check's words on one, such as nothing opening it, are said above the grid.

import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import ReactGridLayout, { noCompactor, type Layout } from "react-grid-layout";
import type { BoardFrame } from "../dash/clock";
import { problemsUnder, type Grid, type Panel, type Problem } from "../dash/document";
import type { Opened } from "../dash/opening";
import { registry, type PanelType, type Snapshot } from "../dash/registry";
import { FrameContext, OrderContext, useSnapshot, wantedOf } from "../dash/snapshots";
import { drawnFrame, getPlace, setValue } from "../state";
import type { WorkloadKey } from "../types";
import { ActsFor, clickedOf, Drawer, PanelTitles, type DrawerOpen } from "./Drawer";
import { PanelFrame, Undrawn, type OpenOf, type PanelEdit } from "./PanelFrame";

const COLUMNS = 24;
const ROW = 30;
const GAP = 12;
const AROUND = 16;
/** Narrower than this, panels stack. */
const NARROW = 1200;

/** The names of the variables a board's document declares. */
const declared = new WeakMap<Opened, ReadonlySet<string>>();
function declaredOf(opened: Opened): ReadonlySet<string> {
  let names = declared.get(opened);
  if (names === undefined) {
    names = new Set(opened.read.is === "v1" ? (opened.read.doc.variables ?? []).map((v) => v.name) : []);
    declared.set(opened, names);
  }
  return names;
}

const VARIABLE = /^\$([a-z_][a-z0-9_]*)$/;
const has = (record: Readonly<Record<string, string>>, name: string) => Object.prototype.hasOwnProperty.call(record, name);

/**
 * The values a clicked row gives the panels it opens: each declared variable that a
 * query of theirs uses as a whole parameter (`trace_id: "$trace"`) is the row's field of that
 * parameter's name. A parameter the row has no field of sets nothing; the first that sets a
 * variable wins. A variable inside a longer string or a list (`where: ["trace_id=$trace"]`) is
 * not whole, and is not set.
 */
function valuesOfRow(panels: readonly Panel[], ids: readonly string[], row: Readonly<Record<string, string>>, declared: ReadonlySet<string>): { values: Record<string, string>; unbound: Record<string, { parameter: string; name: string }> } {
  const out: Record<string, string> = {};
  const wholes = (panel: Panel) =>
    (panel.queries ?? []).flatMap((query) =>
      Object.entries(query).flatMap(([parameter, value]) => {
        const name = parameter === "id" || parameter === "kind" || typeof value !== "string" ? undefined : VARIABLE.exec(value)?.[1];
        return name === undefined || !declared.has(name) ? [] : [{ parameter, name }];
      }),
    );
  const opened = panels.filter((p) => ids.includes(p.id));
  for (const panel of opened) {
    for (const { parameter, name } of wholes(panel)) {
      if (has(out, name) || !has(row, parameter)) continue;
      Object.defineProperty(out, name, { value: row[parameter], enumerable: true, writable: true, configurable: true });
    }
  }
  // A panel that reads a variable the row gives no value of would show the value chosen before:
  // it is named, with the field the row lacks.
  const unbound: Record<string, { parameter: string; name: string }> = {};
  for (const panel of opened) {
    const lacking = wholes(panel).find(({ name }) => !has(out, name));
    if (lacking !== undefined && !Object.prototype.hasOwnProperty.call(unbound, panel.id)) Object.defineProperty(unbound, panel.id, { value: lacking, enumerable: true, writable: true, configurable: true });
  }
  return { values: out, unbound };
}

/** Whether the page's address now names the board a snapshot is of: its project, its dashboard and its versions. */
function namedNow(of: Snapshot): boolean {
  const place = getPlace();
  const base = /^v(\d+)/.exec(of.revision);
  if (place.view !== "board" || place.project !== of.project.name || base === null) return false;
  if (place.dash !== null && place.dash !== of.slug) return false;
  return (place.dashVersion === null || place.dashVersion === BigInt(base[1])) && (place.projectVersion === null || place.projectVersion === of.projectVersion);
}

/** A panel's height on the grid. */
const heightOf = (h: number) => h * ROW + Math.max(0, h - 1) * GAP;

/**
 * Whether a panel is in the board's drawer: `"drawer": true`. It is then never on
 * the grid; its grid's w and h are its size in the drawer, and its x and y are not read.
 */
export const inDrawer = (panel: Panel): boolean => (panel as { drawer?: unknown }).drawer === true;

/** Every panel id the `opens` under a value names: a part's, a table's, a logs panel's. */
function opensIn(value: unknown, out: string[] = []): string[] {
  if (Array.isArray(value)) for (const v of value) opensIn(v, out);
  else if (typeof value === "object" && value !== null) {
    for (const [key, v] of Object.entries(value)) {
      if (key === "opens" && Array.isArray(v)) out.push(...v.filter((x): x is string => typeof x === "string"));
      opensIn(v, out);
    }
  }
  return out;
}

/**
 * What opens a panel, in words, each once, itself left out: a drawing's part by its id, any other
 * panel by its title.
 */
export function openersOf(panels: readonly Panel[], id: string): string[] {
  const out: string[] = [];
  for (const p of panels) {
    if (p.id === id) continue;
    const parts = p.type === "living-drawing" && typeof p.options === "object" && p.options !== null ? (p.options as { parts?: unknown }).parts : undefined;
    if (Array.isArray(parts)) {
      for (const e of parts) if (typeof e === "object" && e !== null && opensIn({ opens: (e as { opens?: unknown }).opens }).includes(id)) out.push(String((e as { part?: unknown }).part ?? p.id));
    } else if (opensIn(p.options).includes(id)) out.push((typeof p.title === "string" && p.title) || p.id);
  }
  return [...new Set(out)];
}

/** The drawer's padding, each side, as drawer.css has it; and the least it is wide for its panels. */
const DRAWER_PAD = 16;
const DRAWER_LEAST = 420;

/** Panels in grid order: top row first, then by column, then as the document lists them. */
function inGridOrder(panels: Panel[]): Panel[] {
  return panels
    .map((p, i) => [p, i] as const)
    .sort(([a, i], [b, j]) => a.grid.y - b.grid.y || a.grid.x - b.grid.x || i - j)
    .map(([p]) => p);
}

interface Props {
  opened: Opened;
  frame: BoardFrame;
  /** An earlier board, shown while the one wanted is read: every panel is held. */
  stale: boolean;
  /** The revision drawn, "v5+3@12" for a draft's (draft.ts's revisionOf): the stored version's when not given. */
  revision?: string;
  /** Edit mode: panels drag by their grip and resize by their corner. */
  edit?: BoardEdit | null;
  /** A sheet (the JSON pane, the history) is open beside the grid: on a wide window the grid is narrowed for it, never stacked. */
  beside?: boolean;
  /** Whether the address names the board a snapshot is of, for an action from it: the board page's own place by default. A workload's page names its own. */
  named?: (of: Snapshot) => boolean;
}

/** What edit mode is given: the panel chosen, how to choose one, and where the grid's edits go. */
export interface BoardEdit {
  chosen: string | null;
  choose(id: string): void;
  /**
   * The grids a drag or a resize changed, each panel by its id, with its grid when the gesture
   * began: only what differs from that was moved. Nothing compacts: a panel dropped on others
   * pushes those down.
   */
  moved(changes: { id: string; from: Grid; grid: Grid }[]): void;
  /** One value under a panel, by its id, at a pointer under the panel ("/options/parts/2/x"): a type's own edits on the board. */
  set(id: string, pointer: string, value: unknown): void;
}

/**
 * react-draggable, which the grid brings, adds a <style> element of its own when a drag begins,
 * which the server's policy refuses. Its place is kept by an element of the id it looks for, made
 * before the first drag, and its two rules are in board.css.
 */
function keepDragStylePlace() {
  if (document.getElementById("react-draggable-style-el")) return;
  const place = document.createElement("meta");
  place.id = "react-draggable-style-el";
  document.head.appendChild(place);
}

/**
 * The width of the element the returned ref is given, as it changes, and the layout of the page
 * (`layout`) it was measured under. Once the page's layout changes (a sheet or the side editor
 * opened or closed beside the grid), the width is measured again before the page is painted, and
 * also where the width did not change. Between gestures the grid takes that width at once, with
 * no slide (Panels), so a corner pressed just after is where it is drawn.
 */
function useWidth(layout: string): [(el: HTMLDivElement | null) => void, { width: number; layout: string } | null] {
  const [measured, setMeasured] = useState<{ width: number; layout: string } | null>(null);
  const seen = useRef<ResizeObserver | null>(null);
  const element = useRef<HTMLDivElement | null>(null);
  const under = useRef(layout);
  under.current = layout;
  const measure = useCallback(() => {
    const el = element.current;
    if (el === null) return;
    const width = Math.floor(el.getBoundingClientRect().width);
    const of = under.current;
    setMeasured((m) => (m !== null && m.width === width && m.layout === of ? m : { width, layout: of }));
  }, []);
  const ref = useCallback(
    (el: HTMLDivElement | null) => {
      seen.current?.disconnect();
      seen.current = null;
      element.current = el;
      if (el === null) return;
      measure();
      seen.current = new ResizeObserver(measure);
      seen.current.observe(el);
    },
    [measure],
  );
  useLayoutEffect(measure, [layout, measure]);
  return [ref, measured];
}

export function Board({ opened, frame, stale, revision, edit = null, beside = false, named = namedNow }: Props) {
  // What beside the grid sets its width: a sheet, or the side editor of a panel chosen.
  const layout = `${beside} ${edit !== null && edit.chosen !== null}`;
  const [area, measured] = useWidth(layout);
  const width = measured?.width ?? null;
  // Stacked or on the grid. A width measured under another layout of the page than this render's
  // (a sheet or the side editor just closed, the grid's area not yet measured again) decides
  // nothing: the layout decided before is kept, so that no cell is drawn in another layout for
  // one render, and mounted again, its state lost.
  const editing = edit !== null;
  const before = useRef<boolean | null>(null);
  const measuredStacked = width !== null && width < NARROW && !editing && !(beside && window.innerWidth >= NARROW);
  const fresh = measured !== null && measured.layout === layout;
  const stacked = fresh || before.current === null ? measuredStacked : !editing && before.current;
  if (fresh) before.current = stacked;

  // Panel actions use the displayed snapshot only while the board, revision, time and values
  // still match the current address.
  const board = `${opened.projectName}\n${opened.slug}\n${revision ?? `v${opened.dashVersion}`}\n${frame.projectVersion}`;
  const acts = useCallback(
    (of: Snapshot) => {
      if (stale || `${of.project.name}\n${of.slug}\n${of.revision}\n${of.projectVersion}` !== board || !named(of)) return false;
      return drawnFrame(frame, of) !== null && of.from === frame.from && of.to === frame.to && of.v === frame.v && of.k === frame.k;
    },
    [stale, board, frame, named],
  );

  const read = opened.read;
  if (read.is === "other") return <p className="board-message">This page reads infrensic.dashboard/1; this dashboard is {read.schema}.</p>;
  if (read.is === "none") return <p className="board-message">{read.why}</p>;
  const doc = read.doc;
  const types = registry(doc.schema)!;
  // What no panel on the grid says: a problem outside every panel, and one under a panel in the
  // drawer, which is drawn only once something opens it (its own, such as nothing opening it).
  const drawerAt = (at: string) => {
    const i = /^\/panels\/(\d+)(\/|$)/.exec(at);
    const p = i === null ? undefined : doc.panels[Number(i[1])];
    return p !== undefined && inDrawer(p) ? p : null;
  };
  const outside = opened.problems.filter((p) => !/^\/panels\/\d+(\/|$)/.test(p.at) || drawerAt(p.at) !== null);
  return (
    <div className="board-area" ref={area}>
      {opened.unchecked !== null && <p className="board-unchecked">Drawn as stored: the document could not be checked: {opened.unchecked}</p>}
      {outside.length > 0 && (
        <ul className="board-problems" aria-label="What the check found in the document">
          {outside.map((p) => {
            const of = drawerAt(p.at);
            return (
              <li key={`${p.at} ${p.why}`} data-drawer-problem={of?.id}>
                {of !== null && <>{(typeof of.title === "string" && of.title) || of.id}, in the drawer: </>}
                {p.why} <span className="quiet">({p.at})</span>
              </li>
            );
          })}
        </ul>
      )}
      {doc.panels.length === 0 ? (
        <p className="board-message">This dashboard has no panels yet. Add one with + Panel, or write the document in {"{ }"} JSON.</p>
      ) : (
        width !== null && (
          <FrameContext.Provider value={frame}>
            <ActsFor.Provider value={acts}>
              <Panels panels={doc.panels} types={types} opened={opened} frame={frame} stale={stale} width={width} stacked={stacked} revision={revision ?? `v${opened.dashVersion}`} edit={edit} />
            </ActsFor.Provider>
          </FrameContext.Provider>
        )
      )}
    </div>
  );
}

function Panels({ panels, types, opened, frame, stale, width: measuredWidth, stacked, revision, edit }: { panels: Panel[]; types: ReadonlyMap<string, PanelType>; opened: Opened; frame: BoardFrame; stale: boolean; width: number; stacked: boolean; revision: string; edit: BoardEdit | null }) {
  // The grid's panels in grid order, then the drawer's, as the document lists them: those are
  // never on the grid, and are asked only once something opens them.
  const sorted = useMemo(() => [...inGridOrder(panels.filter((p) => !inDrawer(p))), ...panels.filter(inDrawer)], [panels]);
  const order = useMemo(() => new Map(sorted.map((p, i) => [p.id, i])), [sorted]);
  // Each panel by the key it is kept by: its id, once.
  const keyed = useMemo(() => {
    const seen = new Map<string, number>();
    return sorted.map((panel) => {
      const n = seen.get(panel.id) ?? 0;
      seen.set(panel.id, n + 1);
      return { panel, key: n === 0 ? panel.id : `${panel.id}#${n}`, index: panels.indexOf(panel) };
    });
  }, [sorted, panels]);
  const onGrid = useMemo(() => keyed.filter((k) => !inDrawer(k.panel)), [keyed]);
  const inTheDrawer = useMemo(() => keyed.filter((k) => inDrawer(k.panel)), [keyed]);
  // The drawer: the panels a part, a row or a line opens, each the board's own cell, from its own
  // snapshot. It is of the board drawn when it was opened, its dashboard, revision and project
  // version, and lives no longer than it: another dashboard, another version of this one, a
  // draft's next revision or another project version closes it, even with the same panel ids. A
  // drawing kept from another board while this one's is read opens nothing here: its panel ids
  // are of that board, not this one.
  const board = `${opened.projectName}\n${opened.slug}\n${revision}\n${frame.projectVersion}`;
  const [opening, setDrawer] = useState<(DrawerOpen & { board: string }) | null>(null);
  if (opening !== null && opening.board !== board) setDrawer(null);
  const drawer = opening !== null && opening.board === board ? opening : null;
  const acts = useContext(ActsFor);
  const open = useCallback<OpenOf>((ids, from, of, row) => {
    if (!acts(of)) return;
    // What was clicked sets the variables the opened panels read, in the address, before they open.
    let unbound: DrawerOpen["unbound"] = {};
    if (row !== undefined) {
      const given = valuesOfRow(panels, ids, row, declaredOf(opened));
      for (const [name, value] of Object.entries(given.values)) setValue(name, { value });
      unbound = given.unbound;
    }
    setDrawer({ panels: ids, from, board, unbound, part: partOf(from, of) });
  }, [acts, board, panels, opened]);
  const titles = useMemo(() => new Map(panels.map((p) => [p.id, p.title || p.id])), [panels]);
  const editing = edit !== null;
  useEffect(() => {
    if (editing) keepDragStylePlace();
  }, [editing]);
  // The grid of each panel, by its key, when a drag or a resize began.
  const began = useRef<Map<string, { id: string; grid: Grid }> | null>(null);
  // A drag or a resize held: the cells, layout and width the grid was given when it began, given
  // again until the release, each cell's content as it is now. A check, an answer or a refresh
  // that lands meanwhile neither mounts, unmounts or reorders a cell nor moves one, the one under
  // the pointer least of all: what it brought is laid out once the pointer lets go.
  const [held, setHeld] = useState<{ cells: typeof onGrid; layout: Layout; width: number } | null>(null);
  const width = held?.width ?? measuredWidth;
  const [gridKey, setGridKey] = useState(0);
  const cancel = useCallback(() => {
    if (began.current === null) return;
    began.current = null;
    setHeld(null);
    // The grid keeps its unfinished move internally. A fresh grid starts at the document's layout.
    setGridKey((key) => key + 1);
  }, []);
  if (held !== null && !editing) cancel();
  useLayoutEffect(() => {
    if (held === null) return;
    const escape = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      cancel();
    };
    const lostCapture = (e: PointerEvent) => {
      if (e.buttons !== 0) cancel();
    };
    // A normal release reaches the grid's document listener first and lands the gesture.
    const ends = ["mouseup", "touchend", "pointercancel", "touchcancel", "blur"] as const;
    for (const event of ends) window.addEventListener(event, cancel);
    window.addEventListener("lostpointercapture", lostCapture);
    window.addEventListener("keydown", escape, true);
    return () => {
      for (const event of ends) window.removeEventListener(event, cancel);
      window.removeEventListener("lostpointercapture", lostCapture);
      window.removeEventListener("keydown", escape, true);
    };
  }, [held, cancel]);
  // When the grid takes a new width, including at release, its cells take it before paint so a
  // corner stays where it is drawn for the next press.
  const gridElement = useRef<HTMLDivElement | null>(null);
  const drawnWidth = useRef(width);
  useLayoutEffect(() => {
    if (drawnWidth.current === width) return;
    drawnWidth.current = width;
    const cells = [...(gridElement.current?.children ?? [])].filter((c): c is HTMLElement => c instanceof HTMLElement);
    for (const c of cells) c.style.transition = "none";
    for (const c of cells) void getComputedStyle(c).width;
    for (const c of cells) c.style.transition = "";
  }, [width]);
  // While a gesture is held, the grid stays where it is in the window: what a late result changes
  // above it (a note said, the toolbar's Save offered) is taken up by the page's scroll, as the
  // browser's own scroll anchoring takes it up once the page is scrolled. The grid moved by the
  // reader's scroll, or by the grid's own edge scroll, is left where it went.
  const anchor = useRef<{ top: number; scroll: number } | null>(null);
  useLayoutEffect(() => {
    const el = gridElement.current;
    if (held === null || el === null) return void (anchor.current = null);
    const at = () => ({ top: el.getBoundingClientRect().top, scroll: window.scrollY });
    const keep = () => {
      const was = anchor.current;
      if (was === null) return;
      const now = at();
      if (now.top !== was.top && now.top + now.scroll !== was.top + was.scroll) window.scrollBy({ top: now.top - was.top, behavior: "instant" });
      anchor.current = at();
    };
    if (anchor.current === null) anchor.current = at();
    keep();
    let frame = requestAnimationFrame(function each() {
      keep();
      frame = requestAnimationFrame(each);
    });
    return () => cancelAnimationFrame(frame);
  });
  // A cell on the grid is edited in edit mode; the same cell in the drawer never is.
  const cellOf = (k: (typeof keyed)[number], drawerCell = false) => (
    <Cell panel={k.panel} index={k.index} type={types.get(k.panel.type) ?? null} types={types} opened={opened} frame={frame} stale={stale} revision={revision} edit={drawerCell ? null : edit} open={open} />
  );
  const column = (width - 2 * AROUND - (COLUMNS - 1) * GAP) / COLUMNS;
  // The drawer is as wide as the widest of its own panels it holds, by the grid's columns; with
  // none of them, as drawer.css has it.
  const widest = drawer === null ? 0 : Math.max(0, ...drawer.panels.map((id) => keyed.find((c) => c.panel.id === id)).flatMap((k) => (k !== undefined && inDrawer(k.panel) ? [k.panel.grid.w] : [])));
  const drawerWidth = widest > 0 ? Math.max(DRAWER_LEAST, Math.round(widest * column + (widest - 1) * GAP + 2 * DRAWER_PAD)) : null;
  const drawn = drawer && (
    <Drawer opened={drawer} width={drawerWidth} onClose={() => setDrawer(null)}>
      {drawer.panels.map((id) => {
        const k = keyed.find((c) => c.panel.id === id);
        if (k === undefined) return <p key={id} className="drawer-missing">This dashboard has no panel {id}.</p>;
        const lacking = drawer.unbound !== undefined && Object.prototype.hasOwnProperty.call(drawer.unbound, id) ? drawer.unbound[id] : undefined;
        if (lacking !== undefined)
          return (
            <p key={id} className="drawer-missing" data-unbound={id}>
              {titles.get(id) ?? id}: this {clickedOf(drawer.from)} names no {lacking.parameter}, which the panel reads as ${lacking.name}. Nothing of an earlier {lacking.name} is shown.
            </p>
          );
        return (
          <div key={id} className="drawer-cell" data-drawer-cell={id} style={{ height: heightOf(k.panel.grid.h) }}>
            {cellOf(k, true)}
          </div>
        );
      })}
    </Drawer>
  );
  // In edit mode, the drawer's panels under the grid: each opens the side editor.
  const row = edit !== null && inTheDrawer.length > 0 && <DrawerRow panels={inTheDrawer} all={panels} types={types} problems={opened.problems} titles={titles} edit={edit} />;
  // Narrower than the grid needs, panels stack (Board decides it): editing, which needs the grid, is refused there by the page.
  if (stacked) {
    return (
      <OrderContext.Provider value={order}>
        <PanelTitles.Provider value={titles}>
          <div className="board-grid board-stack">
            {onGrid.map((k) => (
              <div key={k.key} className="board-cell" style={{ height: heightOf(k.panel.grid.h) }}>
                {cellOf(k)}
              </div>
            ))}
          </div>
          {row}
          {drawn}
        </PanelTitles.Provider>
      </OrderContext.Provider>
    );
  }
  const now = new Map(onGrid.map((k) => [k.key, k]));
  const cells = held === null ? onGrid : held.cells.map((k) => now.get(k.key) ?? k);
  // Edit mode is said to the grid by its props alone (dragConfig, resizeConfig), never by a cell's
  // `static`: react-grid-layout takes a new layout in an effect, a render after the one that draws
  // the grips, and a press between the two (as Edit is pressed, on a page slow to render) began no drag.
  const layout: Layout = held?.layout ?? onGrid.map(({ panel, key }) => ({ i: key, x: panel.grid.x, y: panel.grid.y, w: panel.grid.w, h: panel.grid.h }));
  // A drag or a resize: each panel whose grid it changed, the one moved and those it pushed down,
  // told from the grids when it began (`began`), not from a revision drawn while it was held.
  const lifted = () => {
    if (held !== null) return;
    began.current = new Map(onGrid.map((k) => [k.key, { id: k.panel.id, grid: k.panel.grid }]));
    setHeld({ cells: onGrid, layout, width });
  };
  const landed = (after: Layout) => {
    const start = began.current;
    if (start === null) return;
    began.current = null;
    setHeld(null);
    const changes: { id: string; from: Grid; grid: Grid }[] = [];
    for (const l of after) {
      const b = start.get(l.i);
      if (!b) continue;
      const g = b.grid;
      if (g.x !== l.x || g.y !== l.y || g.w !== l.w || g.h !== l.h) changes.push({ id: b.id, from: g, grid: { x: l.x, y: l.y, w: l.w, h: l.h } });
    }
    if (changes.length > 0) edit?.moved(changes);
  };
  return (
    <OrderContext.Provider value={order}>
      <PanelTitles.Provider value={titles}>
        <ReactGridLayout
          key={gridKey}
          innerRef={gridElement}
          className={`board-grid${editing ? " editing" : ""}`}
          style={editing ? ({ "--column": `${column}px` } as CSSProperties) : undefined}
          width={width}
          layout={layout}
          gridConfig={{ cols: COLUMNS, rowHeight: ROW, margin: [GAP, GAP], containerPadding: [AROUND, AROUND] }}
          // A drag is held from the press, as a resize is: nothing that lands before the pointer has gone 3 px is laid out under it.
          dragConfig={{ enabled: editing, handle: ".panel-grip", threshold: 0 }}
          resizeConfig={{ enabled: editing, handles: ["se"] }}
          compactor={noCompactor}
          onDragStart={lifted}
          onResizeStart={lifted}
          onDragStop={(after) => landed(after)}
          onResizeStop={(after) => landed(after)}
        >
          {cells.map((k) => (
            <div key={k.key} className="board-cell">
              {cellOf(k)}
            </div>
          ))}
        </ReactGridLayout>
        {row}
        {drawn}
      </PanelTitles.Provider>
    </OrderContext.Provider>
  );
}

/**
 * The part of the project a click on a drawing's part is, for the drawer's links into Explore:
 * one that reads rows, a workload or a source, with the snapshot it was drawn from. A row, a
 * line, or a part with no counterpart (the outside) has none.
 */
function partOf(from: Element, of: Snapshot): DrawerOpen["part"] {
  const id = from.closest(".react-flow__node[data-id]")?.getAttribute("data-id");
  const part = id === null || id === undefined ? undefined : of.project.parts.find((p) => p.id === id);
  if (part === undefined || (part.workload === undefined && part.source === undefined)) return undefined;
  return { id: part.id, name: part.title || part.id, workload: part.workload === undefined ? null : ({ ...part.workload } as WorkloadKey), of };
}

/**
 * The drawer's panels, under the grid in edit mode, each as a button that opens the side editor:
 * its title, its type and size there, what opens it, and the check's first word on it.
 */
function DrawerRow({ panels, all, types, problems, titles, edit }: { panels: { panel: Panel; key: string; index: number }[]; all: readonly Panel[]; types: ReadonlyMap<string, PanelType>; problems: readonly Problem[]; titles: ReadonlyMap<string, string>; edit: BoardEdit }) {
  return (
    <section className="drawer-row" aria-label="Panels in the drawer">
      <h2>In the drawer</h2>
      <p className="drawer-row-about">Not on the grid: each opens beside the board when a part, a row or a line that names it is clicked.</p>
      <ul>
        {panels.map(({ panel, key, index }) => {
          const by = openersOf(all, panel.id);
          const own = problemsUnder([...problems], `/panels/${index}`);
          const title = titles.get(panel.id) ?? panel.id;
          return (
            <li key={key}>
              <button type="button" data-drawer-panel={panel.id} aria-pressed={edit.chosen === panel.id} className={own.length > 0 ? "has-problem" : undefined} onClick={() => edit.choose(panel.id)}>
                <span className="drawer-row-title">{title}</span>
                <span className="drawer-row-size">
                  {types.get(panel.type)?.schema.title ?? panel.type}, {panel.grid.w} by {panel.grid.h}
                </span>
                <span className="drawer-row-by">{by.length > 0 ? `Opened by ${by.join(", ")}` : "Nothing opens it"}</span>
                {own.length > 0 && <span className="drawer-row-problem">{own[0].why}</span>}
              </button>
            </li>
          );
        })}
      </ul>
    </section>
  );
}


/** One panel: a type this page draws, from its snapshot; or one it does not, left as it is. */
function Cell({ panel, index, type, types, opened, frame, stale, revision, edit, open }: { panel: Panel; index: number; type: PanelType | null; types: ReadonlyMap<string, PanelType>; opened: Opened; frame: BoardFrame; stale: boolean; revision: string; edit: BoardEdit | null; open: OpenOf }) {
  const chosen = edit === null ? null : { chosen: edit.chosen === panel.id, choose: () => edit.choose(panel.id), setOptions: (pointer: string, value: unknown) => edit.set(panel.id, `/options${pointer}`, value) };
  if (type === null) return <Undrawn panel={panel} edit={chosen} />;
  return <Drawn panel={panel} index={index} type={type} types={types} opened={opened} frame={frame} stale={stale} revision={revision} edit={chosen} open={open} />;
}

function Drawn({ panel, index, type, types, opened, frame, stale, revision, edit, open }: { panel: Panel; index: number; type: PanelType; types: ReadonlyMap<string, PanelType>; opened: Opened; frame: BoardFrame; stale: boolean; revision: string; edit: PanelEdit | null; open: OpenOf }) {
  const problems = useMemo(() => problemsUnder(opened.problems, `/panels/${index}`), [opened.problems, index]);
  // The check stops each query a problem is under.
  const stopped = useMemo(() => {
    const out = new Map<string, string>();
    for (const p of problems) {
      const at = new RegExp(`^/panels/${index}/queries/(\\d+)(/|$)`).exec(p.at);
      const query = at ? panel.queries?.[Number(at[1])] : undefined;
      if (query) out.set(query.id, out.has(query.id) ? `${out.get(query.id)}; ${p.why}` : p.why);
    }
    return out;
  }, [problems, index, panel.queries]);
  const guarded = useMemo(() => type.options(panel.options), [type, panel.options]);
  const wanted = useMemo(
    () => ("why" in guarded ? null : wantedOf(panel, type, { slug: opened.slug, revision, frame, stopped, options: guarded.options, declared: declaredOf(opened), problems })),
    [guarded, panel, type, opened, frame, stopped, revision, problems],
  );
  const { shown, current, reading } = useSnapshot(wanted, opened.project);
  // The drawing is of the panel its snapshot is of, never the document's now: its type, its
  // options and the check's problems of that revision.
  const shownType = shown === null ? type : (types.get(shown.panel.type) ?? null);
  const options = useMemo(() => {
    if (shown === null || shownType === null) return null;
    const of = shownType.options(shown.panel.options);
    return "options" in of ? of.options : null;
  }, [shown, shownType]);
  return <PanelFrame panel={panel} type={shownType ?? type} wanted={wanted} shown={shownType === null ? null : shown} current={current} reading={reading} stale={stale} problems={problems as Problem[]} cannot={"why" in guarded ? guarded.why : null} options={options} edit={edit} open={open} />;
}

// A project's dashboard: the page's top level. The bar names the project, the dashboard and its
// version, and holds the range, V and K; under it is the board.
//
// The address names one board whole. The page opens it in one order (dash/opening.ts): the
// clock, the project at its version, the dashboard's text, and its check. Then it writes the
// address once, to say what it shows: the project and the range of a bare address, and the
// slug, both versions and the K of a held one.
//
// The board has no left navigation: its project menu holds the links to Explore.
//
// Editing (useEditing) works on one draft (dash/draft.ts), in memory only. The grid draws its
// preview, the last revision the server's check took; the side editor edits its newest
// revision. A save names the version the draft was made from, and another's newer version is
// never saved over unasked. Leaving a draft with changes asks first, Back and Forward included.
// What a save or a check comes to is said in the bar's live region.

import { LosslessNumber, isLosslessNumber } from "lossless-json";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { big, cancelled, get, refusal, send, type Sent } from "../api";
import { useAnswer } from "../ask";
import { boardFrame, useBoardClock, type BoardFrame } from "../dash/clock";
import { boardOf, problemsUnder, type Grid, type Problem } from "../dash/document";
import { atRisk, checkedOf, dirty, draftOf, LAST_ROW, freeId, freePlace, readBack, revisionOf, save, step, versionMeta, type Checked, type Draft, type DraftStep, type Saved } from "../dash/draft";
import { keysOf, sameTree, setAt, viewOf, writeTree, type Tree } from "../dash/lossless";
import { NO_TOKEN, UNREACHABLE, currentVersion, readText, useOpening, type Opened } from "../dash/opening";
import { registry, type PanelType } from "../dash/registry";
import { Asker, AskerContext } from "../dash/snapshots";
import { AppRail } from "../shell/AppRail";
import { typing } from "../shell/Search";
import { LiveControl, RangePicker } from "../shell/TopBar";
import { MAX_RANGE, defaultRange, destination, entryId, entryVisit, getPlace, guardLeaving, leaveForExplore, openVersion, settleBoard, stepV, writePlace, zoomOut, type Place } from "../state";
import { clock, showTime } from "../time";
import type { ProjectsAnswer, VersionsAnswer } from "../types";
import { AddPanel, type Place as AddPlace } from "./AddPanel";
import { Board, inDrawer, openersOf } from "./Board";
import { DraftingContext, type Drafting } from "./drafting";
import { Editor } from "./Editor";
import { useGenerating } from "./generating";
import { History, OldVersionNote, restoreVersion, useOldVersion, type Restored, type Where } from "./History";
import { JsonPane, MOST, bytesOf } from "./JsonPane";
import { PageFoot } from "./PageFoot";
import { DashboardMenu, ProjectMenu, Switcher } from "./Switcher";
import { Variables, resolveVariables } from "./Variables";
import "./board.css";

/** The place a board is drawn at: the address's, with what the address left to the board filled in. */
function resolved(place: Place, opened: Opened): Place {
  const next: Place = { ...place, project: opened.projectName };
  if (place.time.following) {
    // A bare address takes the dashboard's own range.
    if (place.bare) {
      next.time = { following: true, length: defaultRange(opened.read.is === "v1" ? opened.read.doc.time?.default : null).length };
      next.bare = false;
    }
    return next;
  }
  // A held address names its board whole: the dashboard's own slug, and both versions.
  return { ...next, dash: opened.slug, dashVersion: opened.dashVersion, projectVersion: opened.projectVersion, bare: false };
}

/**
 * The board's one Asker, made when the board opens and let go when it closes: leaving the board
 * cancels every question and lets every answer go.
 */
function useAsker(): Asker | null {
  const [asker, setAsker] = useState<Asker | null>(null);
  useEffect(() => {
    const made = new Asker();
    setAsker(made);
    return () => made.dispose();
  }, []);
  return asker;
}

/**
 * Who saved the version a following page has moved to, and when, read from the dashboard's
 * history for exactly that version: "Version 6 was saved by editor-b at 14:03:12."
 */
function useSavedElsewhere(shown: Opened | null, following: boolean): string | null {
  const [said, setSaid] = useState<{ of: string; words: string } | null>(null);
  const before = useRef<{ board: string; version: bigint } | null>(null);
  useEffect(() => {
    if (shown === null) return;
    const board = `${shown.projectName} ${shown.slug}`;
    const was = before.current;
    before.current = { board, version: shown.dashVersion };
    if (!following || was === null || was.board !== board || was.version >= shown.dashVersion) return;
    const version = shown.dashVersion;
    const controller = new AbortController();
    get<VersionsAnswer>(`/v1/projects/${encodeURIComponent(shown.projectName)}/dashboards/${encodeURIComponent(shown.slug)}/versions`, { before: version + 1n, limit: 1 }, controller.signal).then(
      (answer) => {
        const row = answer.versions[0];
        if (row && big(row.version) === version) setSaid({ of: `${board} ${version}`, words: `Version ${version} was saved by ${row.author} at ${clock(big(row.at_ns))}.` });
      },
      (e: unknown) => {
        if (!cancelled(e)) setSaid({ of: `${board} ${version}`, words: `Version ${version} is shown: who saved it could not be read.` });
      },
    );
    return () => controller.abort();
  }, [shown, following]);
  return said !== null && shown !== null && said.of === `${shown.projectName} ${shown.slug} ${shown.dashVersion}` ? said.words : null;
}

// ---- Editing: one draft, its checks, its saves, and what is said of them. ----

/** Narrower than this, editing is refused: the grid it needs is not drawn. */
const EDIT_WIDTH = 1200;

/** A panel added or duplicated that has nowhere to go (draft.ts's freePlace). */
const noPlace = `There is no free place on the grid for it from row 0 to row ${LAST_ROW.toLocaleString("en-US")}: make room, or correct a panel's place.`;

const isMap = (t: Tree): t is { [key: string]: Tree } => typeof t === "object" && t !== null && !Array.isArray(t) && !isLosslessNumber(t);

/** A value of the side editor as the tree holds it: a number is written as JavaScript writes it, and what is undefined is left out. */
function toTree(value: unknown): Tree | undefined {
  if (value === undefined) return undefined;
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number" || typeof value === "bigint") return new LosslessNumber(String(value));
  if (isLosslessNumber(value)) return value;
  if (Array.isArray(value)) return value.map((v) => toTree(v) ?? null);
  const out: { [key: string]: Tree } = {};
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    const t = toTree(v);
    if (t !== undefined) Object.defineProperty(out, k, { value: t, enumerable: true, writable: true, configurable: true });
  }
  return out;
}

/** The node at a pointer's keys, or undefined where there is none. */
function nodeAt(tree: Tree, keys: string[]): Tree | undefined {
  let node: Tree | undefined = tree;
  for (const key of keys) {
    if (node === undefined) return undefined;
    if (Array.isArray(node)) node = /^\d+$/.test(key) ? node[Number(key)] : undefined;
    else if (isMap(node)) node = Object.prototype.hasOwnProperty.call(node, key) ? node[key] : undefined;
    else return undefined;
  }
  return node;
}

/** One panel of a tree, as its text is written. */
const viewTreeAt = (tree: Tree, index: number): Tree => nodeAt(tree, ["panels", String(index)]) ?? null;

const pointerOf = (keys: string[]) => `/${keys.map((k) => k.replaceAll("~", "~0").replaceAll("/", "~1")).join("/")}`;

/** The index of the panel of this id in a tree's panels, or -1. */
function panelIndexOf(tree: Tree, id: string): number {
  const read = boardOf(viewOf(tree));
  return read.is === "v1" ? read.doc.panels.findIndex((p) => p.id === id) : -1;
}

/**
 * A pointer's keys, each `[FIELD=VALUE]` key under a list made the index of the item whose FIELD
 * is VALUE (drafting.ts's itemKey); null when no item is so named, or when what is there is no
 * list: a named item is never made a member's name. Other keys are as given.
 */
function itemsNamed(tree: Tree, keys: string[]): string[] | null {
  const out: string[] = [];
  let node: Tree | undefined = tree;
  for (const key of keys) {
    const named = /^\[([A-Za-z_]+)=(.*)\]$/.exec(key);
    let k = key;
    if (named && !Array.isArray(node)) return null;
    if (named && Array.isArray(node)) {
      const i = node.findIndex((item) => isMap(item) && Object.prototype.hasOwnProperty.call(item, named[1]) && item[named[1]] === named[2]);
      if (i < 0) return null;
      k = String(i);
    }
    out.push(k);
    node = node === undefined ? undefined : nodeAt(node, [k]);
  }
  return out;
}

/**
 * The one step that puts a value at a pointer: where the objects on the way are not there yet,
 * the nearest one that is gets them, made around the value. Null when nothing would change.
 */
function setStepOf(tree: Tree, pointer: string, value: Tree | undefined): DraftStep | null {
  const keys = keysOf(pointer);
  for (let i = 0; i < keys.length - 1; i++) {
    if (nodeAt(tree, keys.slice(0, i + 1)) !== undefined) continue;
    if (value === undefined) return null;
    let made: Tree = value;
    for (let j = keys.length - 1; j > i; j--) made = /^\d+$/.test(keys[j]) ? [made] : { [keys[j]]: made };
    return { do: "set", pointer: pointerOf(keys.slice(0, i + 1)), value: made };
  }
  const now = nodeAt(tree, keys);
  if (now === undefined && value === undefined) return null;
  if (now !== undefined && value !== undefined && sameTree(now, value)) return null;
  return { do: "set", pointer, value };
}

/**
 * Whether a place the page would go to is provably the draft's own board: its project, its
 * dashboard, the version it was made from and the project version it is checked against. Each
 * navigation, Back and Forward included, is let through without asking only then.
 * - Staying: the place is written in the entry the page is on (`same`), and names the board the
 *   address names now. A new entry, or one of history's, is never staying, whatever it names.
 * - The board's versions: none named (the newest, under which the draft keeps its own), or the
 *   draft's.
 * - Its dashboard: the draft's slug named; or the landing, only where an opening read at the
 *   project version the place will be opened at says the landing is the draft's dashboard (a
 *   project version's landing never changes). That version is the one the place names; from a
 *   following page to a following place, the one the clock says is current, at which the place is
 *   opened. Anywhere else it is not known until the place is opened, and the landing is not proven.
 */
function ofDraft(next: Place, d: Draft, now: Place, shown: Opened | null, origin: Opened | null, current: bigint | null, same: boolean): boolean {
  if (next.view !== "board" || next.project !== d.project) return false;
  const staying = same && now.view === "board" && now.project === next.project && now.dash === next.dash && now.dashVersion === next.dashVersion && now.projectVersion === next.projectVersion;
  if (!staying && ((next.dashVersion !== null && next.dashVersion !== d.base) || (next.projectVersion !== null && next.projectVersion !== d.projectVersion))) return false;
  if (next.dash !== null) return next.dash === d.slug;
  if (staying) return true;
  const at = next.projectVersion ?? (now.view === "board" && now.time.following && next.time.following ? current : null);
  return at !== null && [shown, origin].some((o) => o !== null && o.projectName === d.project && o.projectVersion === at && o.landing && o.slug === d.slug);
}

interface Said {
  words: string;
  actions: { label: string; run(): void }[];
  /** A check's words: replaced by the next check, and never moves focus. */
  check?: boolean;
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** A version as an answer gives it: a whole number from 0, read exactly; null for anything else (1.5, 1e400, "2"). */
function versionOf(given: unknown): bigint | null {
  if (typeof given === "bigint") return given >= 0n ? given : null;
  return typeof given === "number" && Number.isSafeInteger(given) && given >= 0 ? BigInt(given) : null;
}

/** What the board's editing gives the page: the draft, the bar's tools, the side editor, and what is said. */
function useEditing(shown: Opened | null, frame: BoardFrame | null, projectName: string | null, currentPv: bigint | null, onSaved: (saved: { board: string; version: bigint; text: string }) => void) {
  const [draft, setDraft] = useState<Draft | null>(null);
  const [editing, setEditing] = useState(false);
  const [chosen, setChosen] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [said, setSaid] = useState<Said | null>(null);
  const [names, setNames] = useState<string[]>([]);
  // The draft as its last change left it: written where each change is made (apply, drop, begin),
  // and never from a render, which may be of an earlier state than a change made since (a render
  // of an urgent update while a check's answer waits for its own): every step is made on the newest.
  const draftRef = useRef<Draft | null>(null);
  // The opening a draft was made from, by the draft's id: its project, at the version it is checked against.
  const origin = useRef<{ id: number; opened: Opened } | null>(null);
  // A save is this draft's own: another draft's, in flight, does not hold this one's Save back.
  const saving = draft?.sending != null;
  // `currentPv`: the project version the clock says is current.
  const at = useRef({ shown, frame, projectName, currentPv, onSaved });
  at.current = { shown, frame, projectName, currentPv, onSaved };
  const editButton = useRef<HTMLButtonElement>(null);
  const plusButton = useRef<HTMLButtonElement>(null);
  const actions = useRef<HTMLSpanElement>(null);
  const focusNext = useRef<HTMLElement | "action" | null>(null);
  // What the page knows of the version it shows, set as it draws: whether it may be changed (a
  // held version, only once this visit has read that it is the newest), and which version it is.
  // And the frame drawn, which an action offered with words opens at.
  const page = useRef<{ editable: boolean; version: bigint | null; frame: BoardFrame | null }>({ editable: false, version: null, frame: null });
  // The save asked last, by its id: what an earlier one offers once it lands is not offered.
  const lastSave = useRef(0);
  // A held version a save's 412 proved old, on the visit it did: "VISIT VERSION".
  const [provedOld, setProvedOld] = useState<string | null>(null);
  const readOnly = () => `${page.current.version === null ? "This version" : `Version ${page.current.version}`} is read only until it is known to be the newest`;

  /**
   * Every change of the draft goes through here. An edit (a value set, a text typed) is made only
   * while the version shown may be changed: a held version not known to be the newest takes none,
   * whatever control made it.
   */
  const apply = useCallback((s: DraftStep): Draft | null => {
    const cur = draftRef.current;
    if (cur === null) return null;
    if ((s.do === "set" || s.do === "type") && !page.current.editable) {
      focusNext.current = null;
      setSaid({ words: `${readOnly()}: this change is not made.`, actions: [] });
      return cur;
    }
    const next = step(cur, s);
    draftRef.current = next;
    setDraft(next);
    return next;
  }, []);

  /** Says words in the live region. Focus goes to their first action, or back to the control given. */
  const say = useCallback((words: string, acts: Said["actions"] = [], back: HTMLElement | null = null, check = false) => {
    focusNext.current = acts.length > 0 ? "action" : back;
    setSaid({ words, actions: acts, check });
  }, []);
  useEffect(() => {
    const f = focusNext.current;
    focusNext.current = null;
    if (f === "action") actions.current?.querySelector("button")?.focus();
    else f?.focus();
  }, [said]);

  const drop = useCallback(() => {
    draftRef.current = null;
    origin.current = null;
    setDraft(null);
    setEditing(false);
    setChosen(null);
    setAdding(false);
    // What was said with actions was of the draft that ended: its actions go with it.
    setSaid((s) => (s && s.actions.length > 0 ? null : s));
  }, []);

  /** The draft, made from the version shown when there is none yet. */
  const begin = useCallback((): Draft | null => {
    if (draftRef.current) return draftRef.current;
    const base = at.current.shown;
    if (!base || base.read.is !== "v1") return null;
    const made = draftOf(base.slug, base.dashVersion, base.text, base.projectVersion, base.projectName);
    draftRef.current = made;
    origin.current = { id: made.id, opened: base };
    setDraft(made);
    return made;
  }, []);

  const wide = () => window.innerWidth >= EDIT_WIDTH;
  const toggleEdit = () => {
    if (editing) {
      setEditing(false);
      setChosen(null);
      setAdding(false);
      // Opened and left with no change: nothing to keep, and nothing is sent. A draft whose save
      // flies is kept until the save lands: what it comes to is said of it.
      if (draft && !atRisk(draft)) drop();
      return;
    }
    if (!wide()) return say(`Editing needs a window ${EDIT_WIDTH} px wide or more.`, [], editButton.current);
    if (begin()) setEditing(true);
  };
  const plus = () => {
    if (!wide()) return say(`Editing needs a window ${EDIT_WIDTH} px wide or more.`, [], plusButton.current);
    if (!begin()) return;
    setEditing(true);
    setAdding((a) => !a);
  };

  // The draft's newest revision, read: what the side editor and "+ Panel" stand on.
  const newest = useMemo(() => {
    if (!draft?.tree) return null;
    const read = boardOf(viewOf(draft.tree));
    return read.is === "v1" ? read.doc : null;
  }, [draft?.tree]); // eslint-disable-line react-hooks/exhaustive-deps

  /** One value of the newest revision, at a pointer of the document. */
  const setValue = useCallback(
    (pointer: string, value: unknown) => {
      const tree = draftRef.current?.tree;
      if (!tree) return;
      const s = setStepOf(tree, pointer, toTree(value));
      if (s) apply(s);
    },
    [apply],
  );

  /**
   * One value under a panel, the panel named by its id, and a list's item under it by one of its
   * fields where the pointer says so (drafting.ts's `[part=web]`): their places in the newest
   * revision may differ from the grid's. Nothing is written where the panel or the item is gone.
   */
  const setIn = useCallback(
    (id: string, pointer: string, value: unknown) => {
      const tree = draftRef.current?.tree;
      const i = tree ? panelIndexOf(tree, id) : -1;
      const keys = i >= 0 ? itemsNamed(nodeAt(tree!, ["panels", String(i)])!, keysOf(pointer)) : null;
      if (keys !== null) setValue(`/panels/${i}${pointerOf(keys)}`, value);
    },
    [setValue],
  );

  /**
   * A type's writes as one revision, only while the draft is as `now` found it: its tree and its
   * revision, the revision the grid draws, and the panel of that id still of the type the gesture
   * was made on (drafting.ts); and only when what the gesture was made on, the snapshot shown, was
   * of the draft's newest revision, so that what it worked out from is what it writes into. Every
   * write's place must be there, or none is made.
   */
  const drafting = useMemo<Drafting>(
    () => ({
      // The draft a gesture began on: its identity, its tree, its revision, the revision drawn, the panel's type shown, and whether the snapshot shown is of the newest revision.
      now: (panel, revision) => {
        const d = draftRef.current;
        const newest = d !== null && d.preview !== null && d.preview.rev === d.rev && revision === revisionOf(d, d.rev);
        if (!newest) say("The drawing shown is not yet of your newest changes: it is arranged once they are checked and drawn.");
        return { id: d?.id ?? -1, tree: d?.tree ?? null, rev: d?.rev ?? -1, drawn: d?.preview?.rev ?? -1, type: panel.type, newest };
      },
      commit(began, id, writes) {
        const d = draftRef.current;
        const was = began as { id: number; tree: Tree | null; rev: number; drawn: number; type: string; newest: boolean };
        if (!was.newest || !d?.tree || d.id !== was.id || d.tree !== was.tree || d.rev !== was.rev || (d.preview?.rev ?? -1) !== was.drawn) return false;
        const i = panelIndexOf(d.tree, id);
        if (i < 0) return false;
        let node: Tree = nodeAt(d.tree, ["panels", String(i)])!;
        if (!isMap(node) || node.type !== was.type) return false;
        for (const w of writes) {
          const keys = itemsNamed(node, keysOf(`/options${w.pointer}`));
          if (keys === null) return false;
          const s = setStepOf(node, pointerOf(keys), toTree(w.value));
          if (s?.do === "set") node = setAt(node, s.pointer, s.value);
        }
        const s = setStepOf(d.tree, `/panels/${i}`, node);
        if (s) apply(s);
        return true;
      },
    }),
    [apply, say],
  );

  const add = (type: PanelType, where: AddPlace = "grid") => {
    // A starter is of the project the draft is checked against: the opening it was made from, whatever was read since.
    const project = draftRef.current && origin.current?.id === draftRef.current.id ? origin.current.opened.project : null;
    if (!newest || !project) return;
    const s = type.starter(project);
    const id = freeId(newest.panels, type.name);
    // On the grid at its first free place; in the drawer at its size, its x and y not read.
    const drawer = where === "drawer";
    const grid = drawer ? { x: 0, y: 0, w: s.w, h: s.h } : freePlace(newest.panels.filter((p) => !inDrawer(p)), s.w, s.h);
    if (grid === null) return say(noPlace, [], plusButton.current);
    const panel = { id, type: type.name, ...(drawer ? { drawer: true } : {}), grid, ...(s.options !== undefined ? { options: s.options } : {}), ...(s.queries !== undefined ? { queries: s.queries } : {}) };
    // With it, in the same revision, each variable its starter names that the draft does not declare yet (by name).
    const tree = draftRef.current?.tree;
    if (!tree) return;
    const vars = newest.variables;
    const more = vars === undefined || Array.isArray(vars) ? (s.variables ?? []).filter((v) => !(vars ?? []).some((d) => d.name === v.name)) : [];
    let next = setAt(tree, `/panels/${newest.panels.length}`, toTree(panel)!);
    if (more.length > 0) next = vars === undefined ? setAt(next, "/variables", toTree(more)!) : more.reduce((t, v, i) => setAt(t, `/variables/${vars.length + i}`, toTree(v)!), next);
    apply({ do: "set", pointer: "", value: next });
    setAdding(false);
    setChosen(id);
    focusEditor.current = id;
  };

  // Focus goes into the side editor a panel was added or duplicated to, and back to the panel's
  // grip, or "+ Panel" when it has none, when the side editor is closed.
  const focusEditor = useRef<string | null>(null);
  useEffect(() => {
    const id = focusEditor.current;
    if (id === null || chosen !== id) return;
    focusEditor.current = null;
    requestAnimationFrame(() => {
      // Its first field, the title; the Close button for a panel with none.
      const aside = document.querySelector(`aside.editor[data-panel="${CSS.escape(id)}"]`);
      (aside?.querySelector<HTMLElement>("input, select, textarea") ?? aside?.querySelector<HTMLElement>("button"))?.focus();
    });
  }, [chosen]);
  const closeEditor = useCallback(() => {
    const id = chosen;
    setChosen(null);
    if (id !== null) requestAnimationFrame(() => (document.querySelector<HTMLElement>(`.board-grid [data-panel="${CSS.escape(id)}"] .panel-grip, [data-drawer-panel="${CSS.escape(id)}"]`) ?? plusButton.current)?.focus());
  }, [chosen]);
  const closeAdding = useCallback(() => {
    setAdding(false);
    requestAnimationFrame(() => plusButton.current?.focus());
  }, []);

  const chosenIndex = newest && chosen !== null ? newest.panels.findIndex((p) => p.id === chosen) : -1;
  // The panel chosen was taken out: the side editor closes.
  useEffect(() => {
    if (chosen !== null && newest && chosenIndex < 0) setChosen(null);
  }, [chosen, newest, chosenIndex]);

  const duplicate = () => {
    const tree = draftRef.current?.tree;
    if (!tree || !newest || chosenIndex < 0) return;
    const panel = newest.panels[chosenIndex];
    const id = freeId(newest.panels, panel.type);
    const named = setAt(nodeAt(tree, ["panels", String(chosenIndex)])!, "/id", id);
    // A copy of a panel in the drawer is in the drawer, its grid as it is; one of the grid, at the grid's first free place.
    const grid = inDrawer(panel) ? null : freePlace(newest.panels.filter((p) => !inDrawer(p)), panel.grid.w, panel.grid.h);
    if (!inDrawer(panel) && grid === null) return say(noPlace);
    const copy = grid === null ? named : setAt(named, "/grid", toTree(grid)!);
    apply({ do: "set", pointer: `/panels/${newest.panels.length}`, value: copy });
    setChosen(id);
    focusEditor.current = id;
  };
  /** The panel chosen moved into the drawer, or onto the grid at its first free place: one change. */
  const place = (where: AddPlace) => {
    const tree = draftRef.current?.tree;
    if (!tree || !newest || chosenIndex < 0) return;
    const panel = newest.panels[chosenIndex];
    const node = nodeAt(tree, ["panels", String(chosenIndex)])!;
    if (where === "drawer") return apply({ do: "set", pointer: `/panels/${chosenIndex}`, value: setAt(node, "/drawer", true) });
    const grid = freePlace(newest.panels.filter((p, i) => i !== chosenIndex && !inDrawer(p)), panel.grid.w, panel.grid.h);
    if (grid === null) return say(noPlace);
    apply({ do: "set", pointer: `/panels/${chosenIndex}`, value: setAt(setAt(node, "/drawer", undefined), "/grid", toTree(grid)!) });
  };
  const remove = () => {
    if (chosenIndex < 0) return;
    apply({ do: "set", pointer: `/panels/${chosenIndex}`, value: undefined });
    setChosen(null);
  };

  /**
   * A drag or a resize on the grid: each number it changed from the grid as it was when the
   * gesture began, put in the newest revision by the panel's id, and nothing else: a width typed
   * and not yet checked is not undone by a drag that moved the panel across, though its check
   * lands while the panel is held.
   */
  const moved = useCallback(
    (changes: { id: string; from: Grid; grid: Grid }[]) => {
      for (const c of changes) for (const key of ["x", "y", "w", "h"] as const) if (c.from[key] !== c.grid[key]) setIn(c.id, `/grid/${key}`, c.grid[key]);
    },
    [setIn],
  );

  // Checked as edited: 300 ms after the last edit, one in flight. A check whose answer would find
  // the draft moved on is not taken (draft.ts's step): once the newest revision is due, the one in
  // flight of any other revision or draft is cancelled, and the newest is asked. So no check, slow
  // or never answered, keeps the draft's newest revision from being checked.
  const flying = useRef<{ of: Checked; cancel: AbortController } | null>(null);
  useEffect(() => () => flying.current?.cancel.abort(), []);
  // The check that could not be had: of one draft and revision, so that another draft's revision of the same number is checked.
  const failed = useRef<Checked | null>(null);
  const [landed, setLanded] = useState(0);
  useEffect(() => {
    // A text over 1 MiB is not sent: the JSON pane says so.
    if (!draft || draft.rev === 0 || draft.checked?.rev === draft.rev || (failed.current?.id === draft.id && failed.current.rev === draft.rev) || bytesOf(draft.text) > MOST) return;
    const timer = window.setTimeout(() => {
      const d = draftRef.current;
      if (!d || d.checked?.rev === d.rev) return;
      const of = checkedOf(d);
      const was = flying.current;
      // Its own check is on its way: what it comes to is taken.
      if (was !== null && was.of.id === of.id && was.of.projectVersion === of.projectVersion && was.of.rev === of.rev) return;
      was?.cancel.abort();
      // Said only while what it checked is the draft's newest: its draft, project version and revision.
      const mine = () => {
        const now = draftRef.current;
        return now !== null && now.id === of.id && now.projectVersion === of.projectVersion && now.rev === of.rev;
      };
      // Every answer, whatever its body, ends as one check of its revision, taken or failed: a
      // failed one is not asked again.
      const cannot = (why: string) => {
        failed.current = of;
        if (mine()) say(`These changes could not be checked: ${why}`, [], null, true);
      };
      const taken = (sent: Sent) => {
        const body = sent.body as { problems?: unknown; project_version?: unknown } | null;
        const ok = sent.status >= 200 && sent.status <= 299;
        // A check of another version of the project than the draft's is not this draft's check.
        const version = ok ? versionOf(body?.project_version) : null;
        if (ok && version !== of.projectVersion) return cannot(`the server answered for ${version === null ? "no version" : `version ${version}`} of the project ${of.project}, not version ${of.projectVersion}, the draft's.`);
        if (sent.status === 422 || ok) {
          const given = body?.problems;
          const problems = sent.status === 422 && Array.isArray(given) ? given.filter((p): p is Problem => typeof p?.at === "string" && typeof p?.why === "string") : [];
          const before = draftRef.current;
          const after = apply({ do: "checked", of, problems });
          if (after !== before && after?.checked?.rev === of.rev) {
            if (problems.length > 0) say(`The document has ${plural(problems.length, "problem")}`, [], null, true);
            else setSaid((s) => (s?.check ? null : s));
          }
        } else cannot(sent.status === 401 ? NO_TOKEN : refusal(sent));
      };
      const flight = { of, cancel: new AbortController() };
      flying.current = flight;
      send("POST", "/v1/check/dashboard", { project: of.project, project_version: of.projectVersion }, { body: d.text }, flight.cancel.signal).then(
        (sent) => {
          if (flight.cancel.signal.aborted) return;
          try {
            taken(sent);
          } catch {
            cannot("its answer could not be read.");
          }
        },
        (e: unknown) => {
          // Cancelled for a newer revision: it comes to nothing, and is not a failure.
          if (!flight.cancel.signal.aborted && !cancelled(e)) cannot(UNREACHABLE);
        },
      ).finally(() => {
        if (flying.current !== flight) return;
        flying.current = null;
        setLanded((n) => n + 1);
      });
    }, 300);
    return () => window.clearTimeout(timer);
  }, [draft?.id, draft?.rev, draft?.base, landed]); // eslint-disable-line react-hooks/exhaustive-deps

  const unsaved = draft !== null && dirty(draft);
  // A revision the server refused to store is not offered again while the page knows of no newer
  // version of the project than when it was refused: the next edit is, and so is the same revision
  // once a newer one is read. A refusal of no version the page knew is offered again at once.
  const refusedNow = draft?.refused != null && draft.refused.rev === draft.rev && draft.refused.against !== null && draft.refused.against === currentPv;
  const offered = draft !== null && unsaved && !saving && draft.checked?.rev === draft.rev && draft.checked.problems.length === 0 && !refusedNow;

  /**
   * Sends the newest revision with If-Match its base, or, asked to save over another's version,
   * that version. `of` is the draft an action was offered for: an action of a draft that has
   * ended does nothing. Whoever asks, only a text that checked, at its newest revision, within
   * 1 MiB, is sent, and one save at a time. An ordinary save, Save again included, is sent only
   * while the version shown may be changed; a save over a version a notice named (`over`) answers
   * that notice, and its If-Match is that version.
   */
  const saveDraft = useCallback(
    async (over?: bigint, of?: number) => {
      const cur = draftRef.current;
      if (!cur || (of !== undefined && cur.id !== of)) return;
      if (over === undefined && !page.current.editable) return say(`${readOnly()}: these changes are not sent.`);
      if (cur.sending !== null) return say("A save of these changes is on its way: what it comes to is said here.");
      if (bytesOf(cur.text) > MOST) return say("This text is larger than 1 MiB, the most the server takes: it is not sent.");
      if (cur.checked?.rev !== cur.rev) return say("These changes have not checked yet: they are not sent until they do.");
      if (cur.checked.problems.length > 0) return say(`The document has ${plural(cur.checked.problems.length, "problem")}: it is not sent.`);
      const project = cur.project;
      // The version saved over is this PUT's precondition alone: the draft's base moves once it is stored.
      const d = apply({ do: "sending", over })!;
      const sending = d.sending!;
      lastSave.current = sending.id;
      // The entry it is sent from, and the project version it is checked against there: a refusal
      // is of that version, and only that entry is held on what it made.
      const from = { entry: entryId(), against: at.current.currentPv };
      // What was offered for an earlier save (a conflict's, a refusal's) is retired while this one flies.
      if (actions.current?.contains(document.activeElement)) editButton.current?.focus();
      setSaid((s) => (s && s.actions.length > 0 ? null : s));
      const board = `${project} ${d.slug}`;
      let result: Saved;
      try {
        result = await save(project, d, "");
      } catch (e) {
        apply({ do: "unsent", save: sending.id });
        throw e;
      }
      // A save whose draft ended, or was left, while it flew says nothing and changes nothing here.
      if (draftRef.current?.sending?.id !== sending.id) return;
      // No HTTP answer: whether the server stored it is not known. The bytes sent stay the save's
      // (the draft at risk, its text held to them) until the stored head says what it came to.
      while ("refused" in result && result.unknown) {
        const known = await readBack(project, d);
        if (draftRef.current?.sending?.id !== sending.id) return;
        if (known !== null) result = known;
        else await new Promise<void>((again) => say("The server did not answer this save, and what it stored could not be read: your changes are kept, as sent and not known to be stored.", [{ label: "Read it again", run: again }]));
      }
      if ("stored" in result || "unchanged" in result) {
        const version = "stored" in result ? result.stored : result.unchanged;
        const words = "stored" in result ? `Saved as version ${version}` : `Nothing changed: version ${version} is this document.`;
        const ended = apply({ do: "saved", save: sending.id, version }) === null;
        // The draft has ended: the page shows the new version.
        if (ended) {
          at.current.onSaved({ board, version, text: sending.text });
          drop();
        }
        // A page held on the draft's board at the version the save was made from is held on the
        // version it made: what the draft ended in, or the draft's base now, edits since kept.
        const place = getPlace();
        if (entryId() === from.entry && place.view === "board" && !place.time.following && (place.project === null || place.project === project) && place.dash === d.slug && place.dashVersion === d.base) settleBoard({ dashVersion: version });
        if (ended) say(words, [], editButton.current);
        else say(words);
        return;
      }
      // A 422's problems are the save's refusal, of the project as it is now: the draft's own check stays.
      apply({ do: "unsent", save: sending.id, problems: "problems" in result ? result.problems : undefined, against: from.against });
      // An action is of this draft alone.
      const mine = (run: () => void) => () => {
        if (draftRef.current?.id === d.id) run();
      };
      if ("stale" in result) {
        const version = result.stale;
        // A newer version than the one held, the draft's base: on this visit it is known to be old.
        if (!getPlace().time.following && page.current.version === d.base && version > d.base) setProvedOld(`${entryVisit()} ${d.base}`);
        const meta = await versionMeta(project, d.slug, version);
        // Said only while this save is the draft's last: a later one has retired what this one would offer.
        if (draftRef.current?.id !== d.id || lastSave.current !== sending.id) return;
        const by = meta ? `, by ${meta.author} at ${clock(meta.at_ns)}` : "";
        if (meta?.removed)
          say(`This dashboard was removed at version ${version}${by}. Your changes are kept. Save them to bring it back, or discard them.`, [
            { label: "Save to bring it back", run: () => void saveDraft(version, d.id) },
            { label: "Discard them", run: mine(drop) },
          ]);
        else {
          // Opened at the frame drawn: the draft's, while it is.
          const frame = page.current.frame;
          say(`Version ${version} was saved after you began${by}. Your changes are kept here.`, [
            ...(frame ? [{ label: `Open version ${version}`, run: mine(() => openVersion(d.slug, version, frame)) }] : []),
            { label: "Save mine over it", run: () => void saveDraft(version, d.id) },
          ]);
        }
        return;
      }
      if ("problems" in result) {
        const found = result.problems.length === 0 ? "did not take it" : `found ${plural(result.problems.length, "problem")}: ${result.problems.map((p) => `${p.why} (${p.at})`).join("; ")}`;
        say(`Not saved: the server checks a save against the project as it is now, not version ${d.projectVersion} as these changes were checked, and ${found}.`);
        return;
      }
      say(result.status === 401 ? NO_TOKEN : result.refused, [{ label: "Save again", run: () => void saveDraft(undefined, d.id) }]);
    },
    [apply, drop, say],
  );

  // Leaving a draft with changes asks first: another dashboard, project or view, and Back and
  // Forward. Staying keeps the draft, and the address on its board.
  useEffect(
    () =>
      guardLeaving((next) => {
        const d = draftRef.current;
        if (d === null) return true;
        if (ofDraft(next, d, getPlace(), at.current.shown, origin.current?.id === d.id ? origin.current.opened : null, at.current.currentPv, destination()?.same ?? false)) return true;
        if (atRisk(d)) {
          const title = (d.tree && (viewOf(d.tree) as { title?: unknown }).title) || d.slug;
          if (!window.confirm(`Leave without saving your changes to ${String(title)}?`)) return false;
        }
        drop();
        setSaid(null);
        return true;
      }),
    [drop],
  );
  // Closing the tab with changes not saved, or not yet acknowledged, asks too.
  const atStake = draft !== null && atRisk(draft);
  useEffect(() => {
    if (!atStake) return;
    const ask = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = "";
    };
    window.addEventListener("beforeunload", ask);
    return () => window.removeEventListener("beforeunload", ask);
  }, [atStake]);

  // Esc closes the innermost thing open: the list of types, then the side editor.
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (adding) {
        setAdding(false);
        plusButton.current?.focus();
      } else if (chosen !== null) {
        const id = chosen;
        setChosen(null);
        requestAnimationFrame(() => document.querySelector<HTMLElement>(`[data-panel="${CSS.escape(id)}"] .panel-grip, [data-drawer-panel="${CSS.escape(id)}"]`)?.focus());
      } else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [adding, chosen]);

  // The project's metric names, as the side editor's suggestions: asked once an edit begins.
  useEffect(() => {
    const f = at.current.frame;
    if (!editing || !projectName || !f) return;
    const controller = new AbortController();
    get<{ metrics?: { name: string }[] }>("/v1/app/metrics", { project: projectName, project_version: f.projectVersion, from: f.from, to: f.to, k: f.k }, controller.signal).then(
      (answer) => setNames((answer.metrics ?? []).map((m) => m.name)),
      () => setNames([]),
    );
    return () => controller.abort();
  }, [editing, projectName]);

  // The opening the draft was made from: its project, at the version the draft is checked against.
  const made = draft !== null && origin.current?.id === draft.id ? origin.current.opened : null;
  // apply, say and begin are what the JSON pane and the history drive the draft with.
  return { apply, say, begin, draft, origin: made, editing, chosen, setChosen, adding, setAdding, saving, said, names, newest, chosenIndex, unsaved, offered, editButton, plusButton, actions, toggleEdit, plus, add, duplicate, place, remove, moved, setValue, setIn, drafting, closeEditor, closeAdding, saveDraft, drop, page, provedOld };
}

export function BoardPage({ place, railExpanded = false, onToggleRail = () => {} }: { place: Place; railExpanded?: boolean; onToggleRail?: () => void }) {
  // A bare address: the first project by name.
  const first = useAnswer(place.project === null ? (signal) => get<ProjectsAnswer>("/v1/projects", { limit: 1 }, signal) : null, "the first project");
  const none = place.project === null && first.answer !== null && first.answer.projects.length === 0;
  useEffect(() => {
    // No project is kept: Explore's map of everything, which says how to make one.
    if (none) leaveForExplore("map");
  }, [none]);
  const projectName = place.project ?? first.answer?.projects[0]?.name ?? null;
  const named = useMemo(() => ({ ...place, project: projectName }), [place, projectName]);
  const time = useBoardClock(named);
  // Moved by each restore: a dashboard restored while its removal is shown is opened again.
  const [restoredTick, setRestoredTick] = useState(0);
  const { opened, pending, current, stop } = useOpening(place, projectName, time.now, restoredTick);

  // A version this page saved is drawn at once, until the opening reads it.
  const [savedAs, setSavedAs] = useState<{ board: string; version: bigint; text: string } | null>(null);
  const following = place.time.following;
  const clockNow = time.now;
  const askedVersion = place.dashVersion;
  const shown = useMemo(() => {
    // Only the board the place names is shown as current: one kept from before, while another
    // could not be read, is not that board. A held board waits for its own entry's clock: the end
    // of the log its K is resolved against.
    const now = opened && current && (following || clockNow !== null) ? opened : null;
    if (!now || !savedAs || savedAs.board !== `${now.projectName} ${now.slug}` || now.dashVersion >= savedAs.version) return now;
    // It stands for its board only where the address asks for no other version: a following
    // page, or one held on that version. A version opened by name is shown as its GET read it,
    // and once an opening has read the version saved, or a later one, it stands for nothing.
    if (askedVersion !== null && askedVersion !== savedAs.version) return now;
    return { ...now, dashVersion: savedAs.version, text: savedAs.text, read: readText(savedAs.text), problems: [], unchecked: null };
  }, [opened, current, following, clockNow, savedAs, askedVersion]);
  const at = useMemo(() => (shown ? resolved(named, shown) : null), [named, shown]);
  // Every question is asked with each declared variable's value: the address's, else its default, or any.
  const frame: BoardFrame | null = useMemo(() => {
    if (!shown || !at) return null;
    const variables = resolveVariables(shown.read.is === "v1" ? shown.read.doc.variables : undefined, at);
    return boardFrame({ ...at, ...variables }, at.time.following || time.now === null ? shown.now : time.now, shown.slug, shown.dashVersion, shown.projectVersion);
  }, [shown, at, time.now]);
  // The board last drawn, kept while another is read: its panels are then held, dimmed.
  const last = useRef<{ opened: Opened; frame: BoardFrame } | null>(null);
  if (shown && frame) last.current = { opened: shown, frame };
  const asker = useAsker();
  const edits = useEditing(shown, frame, projectName, currentVersion(time.now), setSavedAs);
  const { draft } = edits;
  // Who saved a version the page moved to: not said of a version this page saved itself.
  const elsewhere = useSavedElsewhere(shown, place.time.following);
  const savedElsewhere = shown && savedAs && savedAs.version === shown.dashVersion && savedAs.board === `${shown.projectName} ${shown.slug}` ? null : elsewhere;
  // The generator, on a following landing still its own (generating.ts): a version it wrote is read as a restore's is; what it could not do is said in the foot.
  const generating = useGenerating(shown, frame, draft !== null, () => setRestoredTick((t) => t + 1));

  // The board's work, on its root: in flight, waiting, answers kept, and their bytes. A question
  // the server answered 401 stops the board.
  const root = useRef<HTMLElement>(null);
  const [lost, setLost] = useState(false);
  useEffect(() => {
    if (!asker) return;
    const show = () => {
      root.current?.setAttribute("data-work", asker.work());
      setLost(asker.lostToken);
    };
    show();
    return asker.watch(show);
  }, [asker]);

  // A held link whose K is past the end of the server's log: said once, and kept while this entry is open.
  const said = useRef<{ board: string; asked: bigint; end: bigint } | null>(null);
  const board = frame ? `${time.opening} ${frame.project} ${frame.slug}` : null;
  if (frame && frame.linkK !== null) said.current = { board: board!, asked: frame.linkK, end: frame.k };
  else if (said.current && board !== null && said.current.board !== board) said.current = null;

  // The address, written to what the board shows: once, when the board is open.
  useEffect(() => {
    if (!at || !frame) return;
    const next = at.time.following || at.time.k === frame.k ? at : { ...at, time: { ...at.time, k: frame.k } };
    if (writePlace(next) !== window.location.search) settleBoard(next);
  }, [at, frame]);

  // What is not open, and why: the clock's refusal, or the opening's.
  const clockStop = time.problem === null ? null : time.status === 401 ? NO_TOKEN : time.status === 503 ? `The server is busy: ${time.problem}` : time.status === null ? "The server could not be reached." : time.problem;
  const firstStop = place.project === null && first.problem !== null ? (first.status === 401 ? NO_TOKEN : first.problem) : null;
  const problem = lost ? NO_TOKEN : (firstStop ?? stop?.why ?? clockStop);
  // A refresh that did not answer leaves the board as it was; anything else is in place of it.
  const standing = !lost && shown !== null && (stop === null || stop.kind === "later") && (clockStop === null || time.status !== 401);
  const doc = shown?.read.is === "v1" ? shown.read.doc : null;
  // A dashboard removed while it was open: the version before its removal is offered.
  const removedAt = stop?.kind === "gone" ? /was removed at version (\d+)$/.exec(stop.why) : null;
  const before = removedAt && last.current && last.current.opened.slug === (place.dash ?? last.current.opened.slug) ? BigInt(removedAt[1]) - 1n : null;
  // With a draft, the grid draws its preview, the last revision that checked, and nothing else:
  // of the project as the draft is checked against it, read with the preview's own variables, at
  // the page's time. A following page does not move under it whatever the opening reads meanwhile.
  const preview = draft?.preview ?? null;
  const origin = edits.origin;
  const draftOpened = useMemo(() => {
    if (!origin || !preview) return null;
    const stored = preview.rev === 0;
    return { ...origin, read: { is: "v1" as const, doc: preview.doc }, problems: stored ? origin.problems : [], unchecked: stored ? origin.unchecked : null };
  }, [origin, preview]);
  const timeOf = shown ?? last.current?.opened ?? null;
  const draftFrame = useMemo(() => {
    if (!draft || !draftOpened || !timeOf) return null;
    const placed = resolved(named, timeOf);
    const variables = resolveVariables(draftOpened.read.doc.variables, placed);
    return boardFrame({ ...placed, ...variables }, placed.time.following || time.now === null ? timeOf.now : time.now, draft.slug, draft.base, draft.projectVersion);
  }, [draftOpened, timeOf, named, time.now, draft?.slug, draft?.base, draft?.projectVersion]); // eslint-disable-line react-hooks/exhaustive-deps
  // The frame the bar's controls and words are of: the draft's, while it is drawn, else the board's.
  // A project version read since under a draft is not the one its grid shows.
  const controls = frame && draftOpened && draftFrame ? draftFrame : frame;

  // [ and ] move V, and z zooms out, as on every view.
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || typing(e.target) || !controls) return;
      if (e.key === "[") stepV(controls, -1);
      else if (e.key === "]") stepV(controls, 1);
      else if (e.key === "z") zoomOut(controls);
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [controls]);
  // A token the server did not take stops every drawing, a draft's too: the draft itself is kept in memory.
  const tokenLost = lost || stop?.kind === "token" || (clockStop !== null && time.status === 401) || (firstStop !== null && first.status === 401);
  const drawing = tokenLost
    ? null
    : draftOpened && draftFrame
      ? { opened: draftOpened, frame: draftFrame, stale: false }
      : standing && shown && frame
        ? { opened: shown, frame, stale: false }
        : pending && last.current && stop === null
          ? { ...last.current, stale: true }
          : null;
  const drawn = drawing?.opened ?? null;
  const revision = draft && preview ? revisionOf(draft) : undefined;
  const types = useMemo(() => (drawn?.read.is === "v1" ? [...(registry(drawn.read.doc.schema)?.values() ?? [])] : []), [drawn]);
  const boardEdit = useMemo(() => (edits.editing ? { chosen: edits.chosen, choose: edits.setChosen, moved: edits.moved, set: edits.setIn } : null), [edits.editing, edits.chosen, edits.setChosen, edits.moved, edits.setIn]);
  const chosenPanel = edits.newest && edits.chosenIndex >= 0 ? edits.newest.panels[edits.chosenIndex] : null;
  // While a draft is open, the bar names what it is made from: its preview's title and its base.
  const title = draft && preview ? preview.doc.title || draft.slug : shown ? (doc?.title ?? shown.slug) : null;
  const version = draft ? draft.base : (shown?.dashVersion ?? null);
  const cut = doc && at?.time.following && at.time.length === MAX_RANGE ? defaultRange(doc.time?.default).cut : null;

  // ---- The JSON pane and the history: sheets beside the grid, one at a time, in the side editor's place. ----
  const [sheet, setSheet] = useState<"json" | "history" | null>(null);
  const jsonButton = useRef<HTMLButtonElement>(null);
  const historyButton = useRef<HTMLButtonElement>(null);
  // An old version is read only: restoring it is the way to change it. A held version is edited
  // only once it is known to be the head.
  // Verified for the opening shown alone: what an earlier opening of the same version found is not this one's.
  const headCheck = useOldVersion(projectName, shown?.slug ?? null, shown?.dashVersion ?? null, !place.time.following, restoredTick, shown ? opened : null, entryVisit());
  const old = headCheck.is === "old" ? headCheck : null;
  // A 412 naming a newer version proves the held version old, whatever its head was read as.
  const editable = (headCheck.is === "following" || headCheck.is === "head") && !(shown && !place.time.following && edits.provedOld === `${entryVisit()} ${shown.dashVersion}`);
  edits.page.current = { editable, version: shown?.dashVersion ?? draft?.base ?? null, frame: controls };
  // The board drawn, which the history, its restores and the menu's removal are of: the draft's
  // own dashboard while a draft is drawn (the slug it was made from, pinned, whatever the landing
  // is since), at its base and its project version; else the board shown.
  const drawnBoard =
    draft && draftOpened
      ? { project: draft.project, slug: draft.slug, dashVersion: draft.base, projectVersion: draft.projectVersion, head: draft.base }
      : shown
        ? { project: shown.projectName, slug: shown.slug, dashVersion: shown.dashVersion, projectVersion: shown.projectVersion, head: old?.head ?? shown.dashVersion }
        : null;
  const removable = drawnBoard ? { slug: drawnBoard.slug, title: title ?? drawnBoard.slug, head: drawnBoard.head } : null;
  // The history is of the board drawn; else of the dashboard the address names, else the board
  // kept from before only when it is this project's landing at the project version the address
  // asks for (its own, else the clock's current one): the landing of another version may be another dashboard.
  const kept = last.current?.opened;
  const askedProject = place.projectVersion ?? currentVersion(time.now);
  const historySlug = drawnBoard?.slug ?? place.dash ?? (kept && kept.projectName === projectName && kept.landing && kept.projectVersion === askedProject ? kept.slug : null);
  // Open holds the page at the frame drawn (the draft's, while it is), else at the address's own: its time, variables and project version, never a board kept from another.
  const historyFrame = useMemo(
    () => controls ?? (projectName !== null && historySlug !== null && askedProject !== null && time.now !== null ? boardFrame(named, time.now, historySlug, place.dashVersion ?? 0n, askedProject) : null),
    [controls, projectName, historySlug, askedProject, time.now, named, place.dashVersion],
  );
  // What is shown now, for a restore that lands later.
  const restoreAt = useRef({ shown, projectName, drawnBoard });
  restoreAt.current = { shown, projectName, drawnBoard };
  /** Where the page is now, as a restore asks it when it begins and again when it lands (History's restoreVersion): the board drawn. */
  const where = (): Where => {
    const b = restoreAt.current.drawnBoard;
    return { entry: entryVisit(), following: getPlace().time.following, board: b ? `${b.project} ${b.slug}` : null, dashVersion: b?.dashVersion ?? null, projectVersion: b?.projectVersion ?? null };
  };
  const closeSheet = () => {
    const was = sheet;
    setSheet(null);
    // The pane opened and closed with no change leaves nothing to keep.
    if (was === "json" && draft && !atRisk(draft) && !edits.editing) edits.drop();
    (was === "json" ? jsonButton : historyButton).current?.focus();
  };
  const toggleJson = () => {
    if (sheet === "json") return closeSheet();
    if (window.innerWidth < 1200) return edits.say("Editing needs a window 1200 px wide or more.", [], jsonButton.current);
    if (!edits.begin()) return;
    edits.setChosen(null);
    edits.setAdding(false);
    setSheet("json");
  };
  const toggleHistory = () => {
    if (sheet === "history") return closeSheet();
    edits.setChosen(null);
    setSheet("history");
  };
  // A panel chosen for the side editor takes the sheets' place; a draft that ended closes the pane.
  useEffect(() => {
    if (edits.chosen !== null) setSheet(null);
  }, [edits.chosen]);
  useEffect(() => {
    if (draft === null) setSheet((s) => (s === "json" ? null : s));
  }, [draft]);
  /**
   * A version restored is shown, when the page is still where the restore began (`where`) and the
   * restore is the one asked last (History's restoreVersion calls this only then): the board is
   * read again by its opening, its versions checked (restoredTick), a held page is held on the
   * new version, and its removal shown is opened again.
   */
  const restored = (target: Restored) => {
    setRestoredTick((t) => t + 1);
    const now = getPlace();
    const { shown: s, projectName: p } = restoreAt.current;
    if (now.view !== "board" || p !== target.project || (now.project !== null && now.project !== target.project)) return;
    // The address names it, or names the landing and the landing shown is it.
    if (now.dash === null ? !(s && s.landing && s.projectName === target.project && s.slug === target.slug) : now.dash !== target.slug) return;
    if (!now.time.following) settleBoard({ dashVersion: target.version });
  };
  const historyNode =
    sheet === "history" && projectName !== null && historySlug !== null ? (
      <History project={projectName} slug={historySlug} title={title ?? historySlug} frame={historyFrame} shown={drawnBoard?.dashVersion ?? null} say={(words, acts) => edits.say(words, acts ?? [])} restored={restored} where={where} close={closeSheet} />
    ) : null;
  const sheetOpen = sheet === "history" ? historyNode !== null : sheet === "json" && draft !== null;

  const hasLiveRow = Boolean(draft || edits.said?.words || edits.offered);

  return (
    <div className={`app-shell${railExpanded ? " is-expanded" : ""}`}>
      <a className="skip" href="#main">
        Skip to the dashboard
      </a>
      <AppRail view="board" project={projectName} expanded={railExpanded} onToggle={onToggleRail} />
      <div className="app-main board-page">
        <header className="topbar board-bar">
          <div className="tb-left board-names">
            <span className="crumb-root">Dashboards</span>
            <span className="crumb-sep" aria-hidden="true">
              /
            </span>
            <Switcher testId="project" title="Switch project" label={projectName ?? "Projects"}>
              {(close) => <ProjectMenu current={projectName} close={close} />}
            </Switcher>
            {projectName !== null && (
              <>
                <span className="crumb-sep" aria-hidden="true">
                  /
                </span>
                <Switcher testId="dashboard" title="Switch dashboard" label={title ?? (opened && pending ? "Opening" : "Dashboards")}>
                  {(close) => (
                    <DashboardMenu
                      project={projectName}
                      current={shown?.slug ?? null}
                      known={shown && title !== null ? { slug: shown.slug, title } : null}
                      close={close}
                      removable={removable}
                      say={(words) => edits.say(words)}
                    />
                  )}
                </Switcher>
              </>
            )}
            {shown && controls && (
              <span className="board-when">
                <span className="board-version" data-testid="version" title={`Version ${version} of this dashboard, drawn with version ${controls.projectVersion} of the project ${controls.project}`}>
                  {`v${version}`}
                  {!controls.following && <span className="sr-only">{`, held, with version ${controls.projectVersion} of the project`}</span>}
                </span>
                <span className="sr-only" data-testid="basis" title={basisTitle(controls)}>
                  {basisOf(controls)}
                </span>
              </span>
            )}
          </div>
          <div className="tb-right">
            <div className="board-tools">
              <BoardAlertPill />
              <button ref={edits.editButton} type="button" className="tb-btn ghost" aria-pressed={edits.editing} disabled={!shown || shown.read.is !== "v1" || !editable} onClick={edits.toggleEdit}>
                Edit
              </button>
              <button ref={edits.plusButton} type="button" className="tb-btn ghost" aria-expanded={edits.adding} disabled={!shown || shown.read.is !== "v1" || !editable} onClick={edits.plus}>
                + Panel
              </button>
              <button ref={jsonButton} type="button" className="tb-btn ghost" aria-pressed={sheet === "json"} disabled={!shown || shown.read.is !== "v1" || !editable} onClick={toggleJson}>
                {"{ }"} JSON
              </button>
              <button ref={historyButton} type="button" className="tb-btn ghost" aria-pressed={sheet === "history"} disabled={projectName === null || historySlug === null} onClick={toggleHistory}>
                History
              </button>
            </div>
            <div className="board-time">
              <RangePicker time={place.bare && at ? at.time : place.time} frame={controls} />
              <LiveControl time={place.bare && at ? at.time : place.time} frame={controls} />
              <span className="sr-only" data-testid="shown-v" title={controls ? `V, the time every figure is read at: ${showTime(controls.v)}` : undefined}>
                {controls ? `V ${clock(controls.v)}` : ""}
              </span>
              <span className="sr-only" data-testid="shown-k" title="K, the place in the server's log that every answer on the page is read as of">
                {controls ? `K ${controls.k.toLocaleString("en-US")}` : ""}
              </span>
            </div>
          </div>
        </header>
        {hasLiveRow && (
          <div className="board-live-row">
            {edits.offered && editable && (
              <button type="button" className="tb-btn primary" onClick={() => void edits.saveDraft()}>
                Save
              </button>
            )}
            {draft && edits.unsaved && !edits.saving && (
              <button type="button" className="tb-btn ghost" onClick={edits.drop}>
                Discard changes
              </button>
            )}
            {draft && <span className="board-draft">{edits.saving ? "Saving" : edits.unsaved ? `Changes not saved, made from version ${draft.base}` : "Nothing to save"}</span>}
            <p className="board-live" role="status" title={edits.said?.words || undefined}>
              {edits.said?.words ?? ""}
            </p>
            <span className="board-live-actions" ref={edits.actions}>
              {edits.said?.actions.map((a) => (
                <button key={a.label} type="button" className="tb-btn" onClick={a.run}>
                  {a.label}
                </button>
              ))}
            </span>
          </div>
        )}
      <div className="board-said">
        {cut !== null && (
          <p className="board-note" role="status">
            This dashboard asks for {cut}; the page shows at most 30 days.
          </p>
        )}
        {savedElsewhere !== null && (
          <p className="board-note" role="status">
            {savedElsewhere}
          </p>
        )}
        {old !== null && projectName !== null && shown && (
          <OldVersionNote old={old} restoreIt={() => void restoreVersion({ project: projectName, slug: shown.slug, version: old.version, head: old.head, say: (words, acts) => edits.say(words, acts ?? []), restored, where })} />
        )}
        {headCheck.is === "unknown" && shown && (
          <p className="board-note" role="status">
            Whether version {String(shown.dashVersion)} is the newest could not be read: {headCheck.why}. It is read only until it is known.
          </p>
        )}
        {said.current && frame && said.current.board === board && (
          <p className="board-note" role="status">
            This link asked for K {said.current.asked.toLocaleString("en-US")}. The server's log ends at K {said.current.end.toLocaleString("en-US")}, which is what is shown.
          </p>
        )}
      </div>
      <main id="main" ref={root} tabIndex={-1} className="board" aria-busy={(!standing || pending) && problem === null} aria-label={title ?? "Dashboard"}>
        {problem !== null && (
          <p className="problem" role="alert">
            {problem}
          </p>
        )}
        {before !== null && before > 0n && last.current && (
          <p className="board-offer">
            <button type="button" onClick={() => openVersion(last.current!.opened.slug, before, last.current!.frame)}>
              Open version {String(before)}, the last before it was removed
            </button>
          </p>
        )}
        {/* No board drawn, a removed dashboard among them: the history stands alone. */}
        {!tokenLost && !(drawing && drawn && asker) && historyNode && <div className="board-work with-editor board-work-alone">{historyNode}</div>}
        {drawing && drawn && asker && (
          <AskerContext.Provider value={asker}>
            {drawn.read.is === "v1" && <Variables doc={drawn.read.doc} frame={drawing.frame} problems={drawn.problems} />}
            {edits.adding && <AddPanel types={types} add={edits.add} close={edits.closeAdding} />}
            <div className={`board-work${chosenPanel || sheetOpen ? " with-editor" : ""}`}>
              <DraftingContext.Provider value={edits.editing ? edits.drafting : null}>
                <Board opened={drawn} frame={drawing.frame} stale={drawing.stale} revision={revision} edit={boardEdit} beside={sheetOpen} />
              </DraftingContext.Provider>
              {sheet === "json" && draft && <JsonPane draft={draft} apply={edits.apply} close={closeSheet} />}
              {historyNode}
              {chosenPanel && draft?.tree && !sheet && (
                <Editor
                  key={chosenPanel.id}
                  panel={chosenPanel}
                  index={edits.chosenIndex}
                  type={types.find((t) => t.name === chosenPanel.type) ?? null}
                  project={drawing.opened.project}
                  problems={draft.checked?.rev === draft.rev ? problemsUnder(draft.checked.problems, `/panels/${edits.chosenIndex}`) : []}
                  names={edits.names}
                  json={writeTree(viewTreeAt(draft.tree, edits.chosenIndex))}
                  onSet={(pointer, value) => edits.setValue(`/panels/${edits.chosenIndex}${pointer}`, value)}
                  duplicate={edits.duplicate}
                  drawer={inDrawer(chosenPanel)}
                  openedBy={edits.newest ? openersOf(edits.newest.panels, chosenPanel.id) : []}
                  place={edits.place}
                  remove={edits.remove}
                  close={edits.closeEditor}
                  mend={toggleJson}
                />
              )}
            </div>
          </AskerContext.Provider>
        )}
      </main>
      {/* Asked once the board is open, after its opening's questions. */}
      {shown && <PageFoot />}
      {generating !== null && (
        <p className="page-foot" role="status" data-testid="generating">
          {generating}
        </p>
      )}
      </div>
    </div>
  );
}

/** A time of the bar's line: to the minute, unless the range is too short for minutes to tell its ends apart. */
const atMinute = (t: bigint, frame: BoardFrame) => (frame.to - frame.from < 120_000_000_000n ? clock(t) : clock(t).slice(0, 5));

/** Live threshold alert summary: surfaces any panel currently in failing or slow state and scrolls to it. */
function BoardAlertPill() {
  const [alerts, setAlerts] = useState<{ failing: { id: string; title: string }[]; slow: { id: string; title: string }[] }>({ failing: [], slow: [] });
  useEffect(() => {
    const scan = () => {
      const root = document.getElementById("main");
      if (!root) return;
      const failing: { id: string; title: string }[] = [];
      const slow: { id: string; title: string }[] = [];
      const seen = new Set<string>();
      for (const el of root.querySelectorAll<HTMLElement>("[data-state='failing'], [data-state='slow']")) {
        const panel = el.closest<HTMLElement>(".panel-frame[data-panel]");
        if (!panel) continue;
        const id = panel.dataset.panel ?? "";
        const st = el.dataset.state;
        const key = `${st}:${id}`;
        if (!id || seen.has(key)) continue;
        seen.add(key);
        const title = panel.getAttribute("aria-label") || id;
        if (st === "failing") failing.push({ id, title });
        else if (st === "slow") slow.push({ id, title });
      }
      setAlerts((was) => (was.failing.length === failing.length && was.slow.length === slow.length && was.failing[0]?.id === failing[0]?.id && was.slow[0]?.id === slow[0]?.id ? was : { failing, slow }));
    };
    scan();
    const root = document.getElementById("board-main");
    if (!root) return;
    let raf: number | null = null;
    const obs = new MutationObserver(() => {
      if (raf === null) raf = requestAnimationFrame(() => ((raf = null), scan()));
    });
    obs.observe(root, { subtree: true, childList: true, attributes: true, attributeFilter: ["data-state"] });
    return () => {
      obs.disconnect();
      if (raf !== null) cancelAnimationFrame(raf);
    };
  }, []);
  const total = alerts.failing.length + alerts.slow.length;
  if (total === 0) return null;
  const first = alerts.failing[0] ?? alerts.slow[0];
  const tone = alerts.failing.length > 0 ? "failing" : "slow";
  const label = [alerts.failing.length > 0 ? `${alerts.failing.length} failing` : null, alerts.slow.length > 0 ? `${alerts.slow.length} slow` : null].filter(Boolean).join(", ");
  return (
    <button
      type="button"
      className={`alert-pill alert-pill-${tone}`}
      title={`Active threshold alerts: ${[...alerts.failing, ...alerts.slow].map((a) => a.title).join(", ")}. Click to jump to ${first.title}.`}
      onClick={() => document.querySelector(`.panel-frame[data-panel="${CSS.escape(first.id)}"]`)?.scrollIntoView({ behavior: "smooth", block: "center" })}
    >
      {label}
    </button>
  );
}

/** What V follows, in words a person reads: "15:33 to 16:33, held", "following orchard's hosts". */
function basisOf(frame: BoardFrame): string {
  if (frame.basis === "held") return `${atMinute(frame.from, frame)} to ${atMinute(frame.to, frame)}, held`;
  if (frame.basis === "hosts") return `following ${frame.project}'s hosts`;
  return frame.hostsLastScan === null ? `following the server's clock: no host of ${frame.project} has scanned` : `following the server's clock: ${frame.project}'s hosts last scanned at ${clock(frame.hostsLastScan)}`;
}

/** The same, exactly: the held range to the second and the day. */
function basisTitle(frame: BoardFrame): string {
  if (frame.basis === "held") return `Held at the range from ${showTime(frame.from)} to ${showTime(frame.to)}: the page does not move until Follow is pressed`;
  return `The range ends at V and moves with it: ${basisOf(frame)}`;
}

// A panel's frame: its title, the held line of an earlier snapshot, its problems, and its type's
// drawing inside an error boundary. The frame says what the drawing is of:
// - `data-snapshot`, the snapshot shown, and `data-wanted`, the one the page wants now;
// - `data-drawn="yes"` only while the snapshot shown is the one wanted;
// - `aria-busy` and `.waiting` while its questions are being answered;
// - `data-values` and `data-said`, what its type drew.
// An earlier snapshot is shown whole and dimmed, with its own revision, V and K.

import { Component, useCallback, useState, type ReactNode } from "react";
import type { Panel, Problem } from "../dash/document";
import type { Drew, PanelType, RenderProps, Snapshot, Wanted } from "../dash/registry";
import { clock } from "../time";

/** "Of version 5, V 14:02:11, K 7: an earlier answer, kept until the page's is read." */
export function heldLine(s: Snapshot): string {
  const draft = /^v(\d+)\+(\d+)(@\d+)?$/.exec(s.revision);
  const version = draft ? `version ${draft[1]}, revision ${draft[2]} of its draft` : `version ${s.revision.replace(/^v/, "")}`;
  return `Of ${version}, V ${clock(s.v)}, K ${s.k.toLocaleString("en-US")}: an earlier answer, kept until the page's is read.`;
}

/** A renderer that throws is caught here: its panel says so, and the rest of the board stands. */
class Boundary extends Component<{ reset: string; children: ReactNode }, { failed: string | null; at: string }> {
  state = { failed: null as string | null, at: this.props.reset };
  static getDerivedStateFromError(e: unknown) {
    return { failed: e instanceof Error ? e.message : String(e) };
  }
  static getDerivedStateFromProps(props: { reset: string }, state: { failed: string | null; at: string }) {
    return props.reset === state.at ? null : { failed: null, at: props.reset };
  }
  render() {
    return this.state.failed === null ? this.props.children : <p className="panel-said">This panel could not be drawn: {this.state.failed}</p>;
  }
}

interface Props {
  panel: Panel;
  type: PanelType;
  wanted: Wanted | null;
  shown: Snapshot | null;
  current: boolean;
  reading: boolean;
  /** The board is showing an earlier document while the one wanted is read: every panel is held. */
  stale: boolean;
  /** The check's problems under this panel. */
  problems: Problem[];
  /** Why its type cannot draw its options, when it cannot. */
  cannot: string | null;
  /** Its options, as its type's guard gives them, of the snapshot shown. */
  options: unknown;
  /** In edit mode: whether the side editor is on it, and how to put it there. */
  edit?: PanelEdit | null;
  /** Opens panels in the board's drawer, for the snapshot whose drawing asked. */
  open?: OpenOf;
}

/**
 * A drawing's ask to open panels, with the snapshot it was drawn from: the board takes it only from
 * a snapshot of its own dashboard. `row` is what was clicked, as the drawing gave it (RenderProps's open).
 */
export type OpenOf = (panels: string[], from: Element, of: Snapshot, row?: Record<string, string>) => void;

/** A panel in edit mode: chosen for the side editor or not. */
export interface PanelEdit {
  chosen: boolean;
  choose(): void;
  /** Its type's own edits on the board, at a pointer under its options. */
  setOptions?(pointer: string, value: unknown): void;
}

/** The grip a panel is dragged by in edit mode; a click or Enter opens the side editor on it. */
function Grip({ title, edit }: { title: string; edit: PanelEdit }) {
  return (
    <button type="button" className="panel-grip" aria-pressed={edit.chosen} aria-label={`Move or edit ${title}`} title="Drag to move; click to edit" onClick={edit.choose}>
      <span aria-hidden="true" />
    </button>
  );
}

export function PanelFrame({ panel, type, wanted, shown, current, reading, stale, problems, cannot, options, edit = null, open = noOpen }: Props) {
  const [drew, setDrew] = useState<Drew | null>(null);
  const onDrew = useCallback((d: Drew) => setDrew((was) => (was && was.values === d.values && JSON.stringify(was.said) === JSON.stringify(d.said) ? was : d)), []);
  // What the drawing opens is of the snapshot it shows, whichever board the page has now.
  const openShown = useCallback<RenderProps["open"]>((ids, from, row) => shown !== null && open(ids, from, shown, row), [open, shown]);
  const drawn = shown !== null && current && !stale;
  const held = shown !== null && !drawn;
  const of = shown?.panel ?? panel;
  // The panel's own problems, beside its queries' and its options', which its drawing says: those
  // of the snapshot shown, while one is; else the revision wanted.
  const own = (shown?.problems ?? problems).filter((p) => !/^\/panels\/\d+\/(queries|options)(\/|$)/.test(p.at));
  // The problems the drawing is handed are those of the revision its snapshot is of.
  const optionProblems = (shown?.problems ?? []).filter((p) => /^\/panels\/\d+\/options(\/|$)/.test(p.at));
  // Those its drawing did not say where they are are said on the panel: none is dropped.
  const unsaid = shown === null ? [] : optionProblems.filter((p) => !(drew?.said ?? []).some((s) => s.includes(p.why)));
  const listed = [...own, ...unsaid];
  return (
    <section
      className={`panel-frame${held ? " held" : ""}${reading ? " waiting" : ""}${edit?.chosen ? " chosen" : ""}`}
      data-panel={panel.id}
      data-type={panel.type}
      data-snapshot={shown?.id}
      data-wanted={wanted?.id}
      data-drawn={drawn ? "yes" : undefined}
      data-values={drew && shown ? String(drew.values) : undefined}
      data-said={drew && shown ? JSON.stringify(drew.said) : undefined}
      aria-busy={reading}
      aria-label={of.title || of.id}
    >
      <header className="panel-head">
        {edit && <Grip title={of.title || of.id} edit={edit} />}
        <h2>{of.title || of.id}</h2>
      </header>
      {held && shown && <p className="held-line">{heldLine(shown)}</p>}
      {listed.length > 0 && (
        <ul className="panel-problems">
          {listed.map((p) => (
            <li key={`${p.at} ${p.why}`}>{p.why}</li>
          ))}
        </ul>
      )}
      <div className="panel-body">
        {cannot !== null ? (
          <p className="panel-said">This panel's options cannot be drawn: {cannot}</p>
        ) : shown === null ? (
          <p className="panel-said quiet">Reading.</p>
        ) : (
          <Boundary reset={shown.id}>
            <type.Render snapshot={shown} options={options} problems={optionProblems} editing={edit !== null} onOptions={edit?.setOptions ?? noSet} open={openShown} drew={onDrew} />
          </Boundary>
        )}
      </div>
    </section>
  );
}

/** Where there is no drawer to open panels in. */
function noOpen() {}

/** Outside edit mode, a type's edits go nowhere. */
function noSet() {}

/** A panel of a type this page does not draw: its place on the grid, and nothing of it read, asked or mounted. */
export function Undrawn({ panel, edit = null }: { panel: Panel; edit?: PanelEdit | null }) {
  return (
    <section className={`panel-frame undrawn${edit?.chosen ? " chosen" : ""}`} data-panel={panel.id} data-type={panel.type} aria-label={panel.title || panel.id}>
      <header className="panel-head">
        {edit && <Grip title={panel.title || panel.id} edit={edit} />}
        <h2>{panel.title || panel.id}</h2>
      </header>
      <div className="panel-body">
        <p className="panel-said">This page does not draw {panel.type} panels yet. The panel is kept in the document as it is.</p>
      </div>
    </section>
  );
}

// The side editor: one panel of the draft, as its newest revision has it. It opens on the panel
// chosen and narrows the grid beside it. It holds:
// - the title;
// - the type's own form;
// - the queries, a form for each kind, built from its query schema;
// - grid position and size, drawer size and triggers, and controls for moving between the two;
// - this panel's problems, each at its field, and the rest below them;
// - "Duplicate" and "Remove panel".
// A panel of a type this page does not draw shows its JSON, read only: none of it is mounted.
// So does a panel whose JSON is not in a shape the form edits (queries that are not a list, a
// title that is not words), with the way to mend it in { } JSON; and a form that throws is caught
// here, so that the draft, which lives above the side editor, is never lost with it.

import { Component, useMemo, type ReactNode } from "react";
import type { Panel, Problem, Query } from "../dash/document";
import type { PanelType } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import type { Project } from "../types";
import { FieldsContext, NumberField, QueryField, SelectField, TextField, Unsaid, type OnSet } from "./fields";

interface Props {
  panel: Panel;
  /** Its index in the draft's panels. */
  index: number;
  type: PanelType | null;
  project: Project;
  /** The newest check's problems under this panel. */
  problems: Problem[];
  /** The project's metric names, as suggestions. */
  names: readonly string[];
  /** The panel as the draft's text writes it, for a type this page does not draw. */
  json: string;
  onSet: OnSet;
  duplicate(): void;
  remove(): void;
  close(): void;
  /** Opens the draft in { } JSON, where a panel the form cannot edit is mended. */
  mend?(): void;
  /** Whether the panel is in the drawer, and the panels whose opens name it, by title. */
  drawer?: boolean;
  openedBy?: readonly string[];
  /** Moves it to the grid, at its first free place, or into the drawer: one change. */
  place?(where: "grid" | "drawer"): void;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/**
 * Why the form cannot edit a panel as its JSON is now, or null. The board's reader takes a panel
 * with an id, a type and a grid; the form reads its title, options and queries too.
 */
export function unformed(panel: Panel): string | null {
  const p = panel as unknown as Record<string, unknown>;
  if (p.title !== undefined && typeof p.title !== "string") return "its title is not a string";
  if (p.options !== undefined && !isObject(p.options)) return "its options are not an object";
  if (p.queries === undefined) return null;
  if (!Array.isArray(p.queries)) return "its queries are not a list";
  for (const [i, q] of (p.queries as unknown[]).entries()) {
    if (!isObject(q)) return `its query ${i + 1} is not an object`;
    if (typeof q.id !== "string") return `its query ${i + 1} has no id`;
    if (typeof q.kind !== "string") return `its query ${i + 1} has no kind`;
  }
  return null;
}

/** The panel's JSON, read only, and why the form does not edit it. */
function Unformed({ why, title, json, mend }: { why: string; title: string; json: string; mend?: () => void }) {
  return (
    <div className="editor-undrawn">
      <p>The form cannot edit this panel as its JSON is now: {why}. Its JSON is kept as it is, and shown here as text.</p>
      <pre className="editor-json" tabIndex={0} aria-label={`The JSON of ${title}`}>
        {json}
      </pre>
      {mend ? (
        <button type="button" onClick={mend}>
          Mend it in {"{ }"} JSON
        </button>
      ) : (
        <p>Mend it in {"{ }"} JSON.</p>
      )}
    </div>
  );
}

/** A form that throws: said in the side editor, which shows the panel's JSON in its place. `reset` draws the form again. */
class FormBoundary extends Component<{ reset: string; title: string; json: string; mend?: () => void; children: ReactNode }, { failed: string | null; at: string }> {
  state = { failed: null as string | null, at: this.props.reset };
  static getDerivedStateFromError(e: unknown) {
    return { failed: e instanceof Error ? e.message : String(e) };
  }
  static getDerivedStateFromProps(props: { reset: string }, state: { failed: string | null; at: string }) {
    return props.reset === state.at ? null : { failed: null, at: props.reset };
  }
  render() {
    if (this.state.failed === null) return this.props.children;
    return <Unformed why={`the form failed: ${this.state.failed}`} title={this.props.title} json={this.props.json} mend={this.props.mend} />;
  }
}

/** A query id not yet taken: a, b, c, …, then q27 and on. */
function freeQueryId(queries: readonly Query[]): string {
  const taken = new Set(queries.map((q) => q.id));
  for (const c of "abcdefghijklmnopqrstuvwxyz") if (!taken.has(c)) return c;
  for (let n = 27; ; n++) if (!taken.has(`q${n}`)) return `q${n}`;
}

export function Editor({ panel, index, type, project, problems, names, json, onSet, duplicate, remove, close, mend, drawer = false, openedBy = [], place }: Props) {
  const why = unformed(panel);
  const title = (typeof panel.title === "string" && panel.title) || panel.id;
  // A fresh set each render: the fields claim their pointers as they draw, and Unsaid, drawn last, says the rest.
  const fields = useMemo(() => ({ base: `/panels/${index}`, problems, claimed: new Set<string>(), json }), [index, problems, panel, json]); // eslint-disable-line react-hooks/exhaustive-deps
  fields.claimed.clear();
  const queries = why === null ? (panel.queries ?? []) : [];
  const kinds = SCHEMAS["infrensic.dashboard/1"].queries;
  return (
    <aside className="editor" data-panel={panel.id} aria-label={`Edit ${title}`}>
      <header className="editor-head">
        <h2>
          {title} <span className="quiet">{type ? type.schema.title : panel.type}</span>
        </h2>
        <button type="button" className="quiet-button" onClick={close} aria-label="Close the side editor">
          Close
        </button>
      </header>
      {why !== null && type !== null ? (
        <Unformed why={why} title={title} json={json} mend={mend} />
      ) : type === null ? (
        <div className="editor-undrawn">
          <p>This page does not draw {panel.type} panels yet. Its JSON is kept as it is, and shown here as text.</p>
          <pre className="editor-json" tabIndex={0} aria-label={`The JSON of ${title}`}>
            {json}
          </pre>
          <p>Edit it in {"{ }"} JSON.</p>
        </div>
      ) : (
        <FormBoundary reset={json} title={title} json={json} mend={mend}>
          <FieldsContext.Provider value={fields}>
            <TextField label="Title" at="/title" value={panel.title} onSet={onSet} help="What the panel shows, in sentence case." />
            <section className="editor-section" aria-label="Options">
              <h3>{type.schema.title}</h3>
              <type.Options panel={panel} project={project} problems={problems} onPanel={onSet} />
            </section>
            <section className="editor-section" aria-label="Queries">
              <h3>Queries</h3>
              {queries.map((q, i) => (
                <QueryField key={`${i} ${q.id}`} at={`/queries/${i}`} query={q} schema={kinds[q.kind]} project={project} names={names} onSet={onSet} onRemove={() => onSet(`/queries/${i}`, undefined)} />
              ))}
              {type.reads.length > 0 && (
                <SelectField
                  label="Add a query"
                  at="/queries"
                  value=""
                  blank="Choose its kind"
                  choices={type.reads.map((k) => [k, kinds[k]?.title ?? k] as const)}
                  onSet={(_, kind) => typeof kind === "string" && onSet(`/queries/${queries.length}`, { id: freeQueryId(queries), kind })}
                />
              )}
            </section>
            {drawer ? (
              <section className="editor-section" aria-label="In the drawer">
                <h3>In the drawer</h3>
                <p className="field-help">
                  Not on the grid: it opens beside the board when a part, a row or a line that names it in its opens is clicked.{" "}
                  {openedBy.length > 0 ? `Opened by ${openedBy.join(", ")}.` : "Nothing opens it yet: name it in a part's, a table's or a logs panel's opens."} Its size there is w columns of the grid and h rows of 30 px; its x and y are not read.
                </p>
                <div className="editor-grid">
                  <NumberField label="w" at="/grid/w" value={panel.grid.w} whole required onSet={onSet} />
                  <NumberField label="h" at="/grid/h" value={panel.grid.h} whole required onSet={onSet} />
                </div>
                {place && (
                  <button type="button" onClick={() => place("grid")}>
                    Put it on the grid
                  </button>
                )}
              </section>
            ) : (
              <section className="editor-section" aria-label="Place on the grid">
                <h3>Place on the grid</h3>
                <p className="field-help">24 columns, counted from 0 at the left; rows of 30 px, from 0 at the top.</p>
                <div className="editor-grid">
                  <NumberField label="x" at="/grid/x" value={panel.grid.x} whole required onSet={onSet} />
                  <NumberField label="y" at="/grid/y" value={panel.grid.y} whole required onSet={onSet} />
                  <NumberField label="w" at="/grid/w" value={panel.grid.w} whole required onSet={onSet} />
                  <NumberField label="h" at="/grid/h" value={panel.grid.h} whole required onSet={onSet} />
                </div>
                {place && panel.type !== "living-drawing" && (
                  <button type="button" onClick={() => place("drawer")}>
                    Put it in the drawer
                  </button>
                )}
              </section>
            )}
            <Unsaid />
          </FieldsContext.Provider>
        </FormBoundary>
      )}
      <footer className="editor-foot">
        <button type="button" onClick={duplicate}>
          Duplicate
        </button>
        <button type="button" className="danger" onClick={remove}>
          Remove panel
        </button>
      </footer>
    </aside>
  );
}

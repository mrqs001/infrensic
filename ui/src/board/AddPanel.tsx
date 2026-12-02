// "+ Panel": the registry's types, each with its schema's title and description, and where it goes:
// on the grid, or in the drawer, which a part, a row or a line opens beside the board.
// Each card's button puts the type at its own place (a trace, which waits for a row's trace, in
// the drawer; every other type on the grid), and the smaller button under it at the other.
// On the grid, a panel is put at the first free place of its starter's size, row by row from the
// top (draft.ts's freePlace); in the drawer, at its starter's size. Its id is the type's name, or
// its name and the first free number.

import { useEffect, useRef } from "react";
import type { PanelType } from "../dash/registry";
import "./drawer.css";

export type Place = "grid" | "drawer";

/** Where a type goes unless the other place is asked: a trace waits for a row's trace, in the drawer. */
export const placeOf = (type: string): Place => (type === "trace" ? "drawer" : "grid");

const WORDS: Record<Place, string> = { grid: "on the grid", drawer: "in the drawer" };

export function AddPanel({ types, add, close }: { types: readonly PanelType[]; add(type: PanelType, where: Place): void; close(): void }) {
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    list.current?.querySelector<HTMLButtonElement>("ul button")?.focus();
  }, []);
  return (
    <div className="add-panel" role="dialog" aria-label="Add a panel" ref={list}>
      <div className="add-panel-head">
        <h2>Add a panel</h2>
        <button type="button" className="quiet-button" onClick={close}>
          Close
        </button>
      </div>
      <ul>
        {types.map((t) => {
          const here = placeOf(t.name);
          const other: Place = here === "grid" ? "drawer" : "grid";
          return (
            <li key={t.name} className="add-panel-type" data-type={t.name}>
              <button type="button" data-place={here} onClick={() => add(t, here)}>
                <span className="add-panel-title">{t.schema.title}</span>
                <span className="add-panel-about">{t.schema.description}</span>
                <span className="add-panel-place">Goes {WORDS[here]}</span>
              </button>
              <button type="button" className="add-panel-other" data-place={other} aria-label={`${other === "drawer" ? "In the drawer" : "On the grid"}: ${t.schema.title}`} onClick={() => add(t, other)}>
                or {WORDS[other]}
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

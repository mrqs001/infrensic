// A type's edits that land as one change of the draft, or not at all: the living drawing's
// "Arrange", whose layout is worked out off the page's thread while edits can continue. The
// board page gives it in edit mode; outside edit mode there is none.
//
// A pointer here, as in a type's onOptions, is under the panel's options, and a list's item may
// be named by one of its fields instead of its index: `/parts/[part=web]/x` is the x of the part
// whose `part` is web, wherever the newest revision has it. A write whose item is not there, or
// whose list is not a list, is not made, and a change with one such write is not made at all.

import { createContext } from "react";

/** One value under a panel's options, at a pointer under them; undefined takes it out. */
export interface Write {
  pointer: string;
  value: unknown;
}

export interface Drafting {
  /**
   * What the draft is now, and what the gesture is made on as it is drawn: the panel, and the
   * revision of the snapshot shown ("v5+3@12", dash/registry.ts's Snapshot.revision). To be given
   * back to `commit`.
   */
  now(panel: { id: string; type: string }, revision: string): unknown;
  /**
   * The writes under the options of the panel of this id, as one revision, only while the draft
   * is still as `now` found it, the snapshot shown then was of its newest revision, its panel of
   * the type drawn, and each write's item there: whether they were made. None is made when one
   * cannot be.
   */
  commit(at: unknown, panel: string, writes: Write[]): boolean;
}

export const DraftingContext = createContext<Drafting | null>(null);

/** A list's item, named by one of its fields, as a pointer's key: `[part=web]`. */
export const itemKey = (field: string, value: string) => `[${field}=${value.replaceAll("~", "~0").replaceAll("/", "~1")}]`;

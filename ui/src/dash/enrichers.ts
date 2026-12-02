// What the server's enrichers say of themselves now (`/v1/enrichers`), asked once a page load:
// whether it has a place database, and the credit that database asks for. DB-IP's licence asks
// for its link on every page that shows its places: the page's footer gives it, on the board and
// in Explore, and so does every geo panel. A geo panel draws the places its rows came with
// whatever this says; it only says what the server does now.

import { useSyncExternalStore } from "react";
import { ask } from "../api";
import { at, text } from "./figures";

export interface Enrichers {
  credit: { text: string; link: string } | null;
  /** `has` a place database, `none`, or `unread`: the question failed. `reading` until it answers. */
  geo: "has" | "none" | "unread" | "reading";
}

let known: Enrichers = { credit: null, geo: "reading" };
let asked = false;
const listeners = new Set<() => void>();

function told(next: Enrichers) {
  known = next;
  for (const l of listeners) l();
}

function askOnce() {
  if (asked) return;
  asked = true;
  ask("/v1/enrichers").then(
    (sent) => {
      if (sent.status < 200 || sent.status > 299 || typeof sent.body !== "object" || sent.body === null) return told({ credit: null, geo: "unread" });
      const geo = at(sent.body, "geo");
      if (geo === null) return told({ credit: null, geo: "none" });
      const [words, link] = [text(at(geo, "credit", "text")), text(at(geo, "credit", "link"))];
      // A link is given only to an address of the web, never to anything a page could run.
      const safe = link !== null && /^https:\/\/[^\s"<>]+$/.test(link);
      told({ credit: words !== null && safe ? { text: words, link: link! } : null, geo: "has" });
    },
    () => told({ credit: null, geo: "unread" }),
  );
}

/** The server's enrichers, as they said once this page load. The first call asks. */
export function useEnrichers(): Enrichers {
  return useSyncExternalStore(
    (changed) => {
      askOnce();
      listeners.add(changed);
      return () => listeners.delete(changed);
    },
    () => known,
    () => known,
  );
}

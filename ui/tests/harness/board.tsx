// The test page registers a renderer that throws. The panel catches the failure so the other
// panels on the board stay usable.

import { useEffect } from "react";
import type { PanelType } from "../../src/dash/registry";
import { TYPES } from "../../src/paneltypes";
import { boardLink, exploreAddress, openExplore } from "../../src/state";

const throws: PanelType = {
  name: "throws",
  schema: { title: "A type that throws", description: "Its drawing throws, always." },
  reads: ["app-series"],
  options: (raw) => ({ options: raw }),
  overTime: () => false,
  needsParts: false,
  starter: () => ({ w: 6, h: 4 }),
  Render: () => {
    throw new Error("this type was made to fail");
  },
  Options: () => null,
};

// The part link carries the board's displayed snapshot into Explore's Logs view.
const partLinks: PanelType = {
  name: "part-links",
  schema: { title: "A part's links", description: "Logs of the part backend, as a board links it." },
  reads: [],
  options: (raw) => ({ options: raw }),
  overTime: () => false,
  needsParts: false,
  starter: () => ({ w: 6, h: 4 }),
  Render: ({ snapshot, drew }) => {
    useEffect(() => drew({ values: 0, said: [] }), [drew]);
    const link = boardLink(snapshot, { part: "backend" });
    return (
      <a
        href={exploreAddress("logs", link)}
        onClick={(e) => {
          e.preventDefault();
          openExplore("logs", link);
        }}
      >
        Logs of backend
      </a>
    );
  },
  Options: () => null,
};

(TYPES as PanelType[]).push(throws, partLinks);
// The page, once the type is listed: its registry is read when it first draws a board.
void import("../../src/main");

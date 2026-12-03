// `health`: one tile a part. Each tile is the worst of its figures' states
// and its part's state on the map, by figures.ts's health: `gone` is failing, `maybe running` and
// `not covered` are unknown, and unknown never hides a failure.
//
// - The map is one of the snapshot's own requests (dash/snapshots.ts): a tile is never joined to
//   another frame's map.
// - Each tile has its state's icon, its part's name and its state's word; its colour is on its
//   border and its glow, never on its text. Unknown is hatched.
// - What a tile is made of, the figures and the map's why, is said in the panel's readout while
//   the tile is focused or hovered, and is the tile's description for a screen reader.
// - Above the tiles a summary counts each state, fine first: "4 fine, 1 slow, 1 failing".
// - The tiles fill the panel: in as few columns as let every row be at least a tile's smallest
//   height, at least 118 px wide each, each row growing with the room to its largest (board.css).
// - Tiles past the panel's height scroll inside it; a long name is cut with an ellipsis and said
//   whole in the readout.

import { useEffect, useId, useMemo, useState } from "react";
import { FigureField, PartsField } from "../board/fields";
import { StateIcon } from "../board/StateIcon";
import type { Figure } from "../dash/document";
import { useBox } from "../dash/echarts";
import { health, type Reading, type State } from "../dash/figures";
import { WORD } from "../dash/palette";
import { checkedAt, figureOf, partsOf, readFigure, refusedAt } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { byUnit } from "../format";

export interface HealthOptions {
  tiles: { part: string; figures: Figure[] }[];
}

/** A tile's narrowest width and smallest height, and the gap between tiles, in px: as board.css has them. */
const TILE = { narrowest: 118, lowest: 24, gap: 4 } as const;

/** The fewest columns that let n tiles' rows fit in a box at their smallest height; as many as fit across, when none do. */
function columnsFor(n: number, width: number, height: number): number {
  const across = Math.max(1, Math.floor((width + TILE.gap) / (TILE.narrowest + TILE.gap)));
  for (let c = 1; c < across; c++) {
    const rows = Math.ceil(n / c);
    if (rows * TILE.lowest + (rows - 1) * TILE.gap <= height) return c;
  }
  return across;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: HealthOptions } | { why: string } {
  if (!isObject(raw) || !Array.isArray(raw.tiles)) return { why: "health's options are an object with its tiles, a list" };
  if (raw.tiles.length > 200) return { why: "health draws at most 200 tiles" };
  const tiles: HealthOptions["tiles"] = [];
  for (const [i, t] of raw.tiles.entries()) {
    if (!isObject(t) || typeof t.part !== "string") return { why: `tile ${i + 1} names no part` };
    const figures: Figure[] = [];
    if (t.figures !== undefined) {
      if (!Array.isArray(t.figures)) return { why: `tile ${t.part}'s figures are not a list` };
      for (const [j, f] of t.figures.entries()) {
        const read = figureOf(f, `tile ${t.part}'s figure ${j + 1}`);
        if (typeof read === "string") return { why: read };
        figures.push(read);
      }
    }
    tiles.push({ part: t.part, figures });
  }
  return { options: { tiles } };
}

const ORDER: State[] = ["fine", "slow", "failing", "unknown"];

interface Tiled {
  part: string;
  name: string;
  state: State;
  readings: Reading[];
  /** The tile in words: its name and state, its figures, and what the map says of its part. */
  says: string;
  /** What the check refused of the tile, its figures apart. */
  refused: string | null;
}

/** "4 fine, 1 slow, 1 failing": each state there is, fine first. */
function summary(tiles: Tiled[]): string {
  return ORDER.map((s) => [s, tiles.filter((t) => t.state === s).length] as const)
    .filter(([, n]) => n > 0)
    .map(([s, n]) => `${n.toLocaleString("en-US")} ${WORD[s]}`)
    .join(", ");
}

function Health({ snapshot, options: given, drew }: RenderProps) {
  const o = given as HealthOptions;
  const id = snapshot.panel.id;
  const base = useId();
  const map = useMemo(() => partsOf(snapshot), [snapshot]);
  const tiles = useMemo<Tiled[]>(() => {
    const onMap = "why" in map ? new Map() : new Map(map.parts.map((p) => [p.id, p]));
    return o.tiles.map((t, j) => {
      const part = snapshot.project.parts.find((p) => p.id === t.part);
      const name = part?.title || t.part;
      // What the check refused of the tile, its figures apart: the tile is then not known, and says why.
      const refused = checkedAt({ ...snapshot, problems: snapshot.problems.filter((p) => !new RegExp(`/options/tiles/${j}/figures(/|$)`).test(p.at)) }, `/tiles/${j}`);
      const readings = t.figures.map((f, i) => refusedAt(snapshot, `/tiles/${j}/figures/${i}`) ?? readFigure(f, snapshot));
      const seen = onMap.get(t.part) ?? null;
      // A workload the map could not be read for is not known: it never counts as fine.
      const workload = seen !== null ? seen.state : "why" in map && part?.workload !== undefined ? "not known" : null;
      const state = refused !== null ? "unknown" : health(readings, workload);
      const figures = t.figures.map((f, i) => {
        const r = readings[i];
        const label = f.label ?? `figure ${i + 1}`;
        return r.value === null ? `${label}: ${r.why ?? "no value"}` : `${label} ${byUnit(r.value, f.unit)}`;
      });
      let onTheMap: string;
      if (refused !== null) onTheMap = refused;
      else if (part === undefined) onTheMap = `the project has no part ${t.part} at version ${snapshot.projectVersion}`;
      else if ("why" in map && part.workload !== undefined) onTheMap = map.why;
      else if (seen === null || seen.is !== "workload") onTheMap = part.source !== undefined ? "a telemetry source, which the map holds no state of" : "a part with no counterpart on the map";
      else onTheMap = seen.state === "running" ? "running on the map" : `${seen.state ?? "not known"} on the map: ${seen.why ?? "the map gives no why"}`;
      if (t.figures.length === 0 && state === "unknown" && (seen === null || seen.is !== "workload")) onTheMap += ", and it has no figure: nothing is known of it";
      const sentence = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);
      const says = [`${name}: ${WORD[state]}`, ...[...(figures.length > 0 ? [figures.join(", ")] : []), onTheMap].map(sentence)].join(". ");
      return { part: t.part, name, state, readings, says: `${says}.`, refused };
    });
  }, [o, snapshot, map]);
  const [hovered, setHovered] = useState<number | null>(null);
  const [focused, setFocused] = useState<number | null>(null);
  const active = hovered ?? focused;

  const known = tiles.filter((t) => t.state !== "unknown").length;
  const said = useMemo(() => [...("why" in map ? [map.why] : []), ...tiles.flatMap((t) => [...(t.refused === null ? [] : [t.refused]), ...t.readings.filter((r) => r.value === null && r.why !== null).map((r) => r.why!)])], [map, tiles]);
  const saying = JSON.stringify(said);
  useEffect(() => drew({ values: known, said: JSON.parse(saying) as string[] }), [known, saying, drew]);
  // The list's room, less its 2 px of padding round the tiles' glow.
  const [list, room] = useBox();
  const columns = room ? columnsFor(tiles.length, room.width - 4, room.height - 4) : null;

  return (
    <div className="health">
      <p className="health-summary">{tiles.length === 0 ? "This panel has no tiles." : summary(tiles)}</p>
      {"why" in map && <p className="health-note">{map.why}</p>}
      <ul className="health-tiles" ref={list} aria-label={`Parts, ${summary(tiles)}`} style={columns === null ? undefined : { gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}>
        {tiles.map((t, i) => (
          <li
            key={`${t.part}#${i}`}
            className="health-tile"
            data-tile={t.part}
            data-state={t.state}
            tabIndex={0}
            aria-describedby={`${base}-${i}`}
            onFocus={() => setFocused(i)}
            onBlur={() => setFocused((f) => (f === i ? null : f))}
            onMouseEnter={() => setHovered(i)}
            onMouseLeave={() => setHovered((h) => (h === i ? null : h))}
          >
            <StateIcon state={t.state} />
            <span className="tile-name">{t.name}</span>
            {t.readings.length === 1 && t.readings[0].value !== null && (
              <span className="tile-value" title={o.tiles[i].figures[0].label}>{byUnit(t.readings[0].value, o.tiles[i].figures[0].unit)}</span>
            )}
            <span className="tile-word">{WORD[t.state]}</span>
            <span id={`${base}-${i}`} hidden>
              {t.says}
              {o.tiles[i].figures.map((_, j) => {
                const r = t.readings[j];
                return <span key={j} data-figure={`${id}/${t.part}/${j}`} data-value={r.value === null ? undefined : String(r.value)} data-state={r.state} />;
              })}
            </span>
          </li>
        ))}
      </ul>
      {active !== null && tiles[active] && (
        <p className="tile-readout" data-of={tiles[active].part}>
          <StateIcon state={tiles[active].state} />
          <span>{tiles[active].says}</span>
        </p>
      )}
    </div>
  );
}

/** The side editor's form: one tile a part, each with its figures. */
function HealthForm({ panel, project, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  const tiles = Array.isArray(raw.tiles) ? raw.tiles.map((t) => (isObject(t) ? t : {})) : [];
  const queries = (panel.queries ?? []).map((q) => q.id);
  const unused = project.parts.find((p) => !tiles.some((t) => t.part === p.id));
  return (
    <>
      {tiles.map((tile, i) => {
        const figures = Array.isArray(tile.figures) ? tile.figures : [];
        return (
          <fieldset key={i} className="field-group">
            <legend>Tile {i + 1}</legend>
            <PartsField label="Part" at={`/options/tiles/${i}/part`} value={tile.part} project={project} onSet={onPanel} help="The part whose state on the map, and whose figures, the tile is the worst of." />
            {figures.map((f, j) => (
              <div key={j}>
                <FigureField legend={`Figure ${j + 1} of tile ${i + 1}`} at={`/options/tiles/${i}/figures/${j}`} figure={f} queries={queries} onSet={onPanel} />
                <button type="button" className="quiet-button" onClick={() => onPanel(figures.length === 1 ? `/options/tiles/${i}/figures` : `/options/tiles/${i}/figures/${j}`, undefined)}>
                  Remove figure {j + 1}
                </button>
              </div>
            ))}
            {figures.length < 8 && (
              <button type="button" className="quiet-button" onClick={() => onPanel(`/options/tiles/${i}/figures/${figures.length}`, { value: { query: queries[0] ?? "" } })}>
                Add a figure
              </button>
            )}
            <button type="button" className="quiet-button" onClick={() => onPanel(`/options/tiles/${i}`, undefined)}>
              Remove tile {i + 1}
            </button>
          </fieldset>
        );
      })}
      <button type="button" className="quiet-button" onClick={() => onPanel(`/options/tiles/${tiles.length}`, { part: unused?.id ?? project.parts[0]?.id ?? "" })}>
        Add a tile
      </button>
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.health;

export const healthType: PanelType = {
  name: "health",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats", "workload-metrics", "host-metrics"],
  options,
  overTime: () => false,
  needsParts: true,
  starter: () => ({ options: { tiles: [] }, queries: [], w: 6, h: 4 }),
  Render: Health,
  Options: HealthForm,
};

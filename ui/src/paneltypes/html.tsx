// `html`: a dashboard's own HTML, CSS and JavaScript, run in a frame that cannot read the page,
// the token or the network.
//
// - The frame is the server's shell, `/frame/html` (crates/infr-server/src/frame.html), under its
//   own policy: a sandbox with scripts and no origin, no network, framed by the page alone. The
//   element is sandboxed too, so it has no origin whatever the answer's headers say.
// - The page posts it `{ infrensic: "panel", html, answers, frame }` once it has loaded, and
//   `{ infrensic: "answers", answers, frame }` on every complete snapshot after: when the range,
//   V, K or a variable changes. A frame is of one board, its project, dashboard and panel, and of
//   one HTML: when any of them changes, a new frame is loaded, and the old one is gone before
//   anything of the new board is posted to it. Another board with the same panel id and the same
//   HTML is never given to a document that holds what the board before drew.
// - `answers` holds each query's `{ answer }`, `{ refused }` or `{ waiting }`, by its id; the
//   answer is the server's JSON, with each whole number too large for a JavaScript number as a
//   decimal string. `frame` is `{ from, to, v, k, project_version, revision }` of the snapshot, the
//   numbers as decimal strings.
// - The page takes two messages from the frame, and only from its own frame window, of origin
//   "null", with exactly their keys and no ports, at most one a second: `{ infrensic: "open", view }`,
//   view one of Explore's, and `{ infrensic: "v", v }`, v a decimal string inside the board's range.
//   Every other message the frame sends is dropped and counted under it.
// - What the HTML cannot be trusted to say is said under the frame: each query refused, stopped or
//   waiting, and each answer cut short.

import { useCallback, useContext, useEffect, useId, useMemo, useRef, useState } from "react";
import { ActsFor } from "../board/Drawer";
import { Said } from "../board/fields";
import { saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { FrameContext } from "../dash/snapshots";
import { boardLink, drawnFrame, moveV, openExplore } from "../state";
import { wasCut } from "./table";
import "./html.css";

/** The shell's address: the page's own origin, the one path the frame's policy is sent on. */
export const SHELL = "/frame/html";

/** The views the frame may open: Explore's. */
const VIEWS_OPENED = ["services", "logs", "traces", "platform", "map", "ports", "hosts"] as const;
type Opened = (typeof VIEWS_OPENED)[number];

/** The least time between two messages the page takes from one frame. */
const EVERY_MS = 1000;
/** The document's bound, which the HTML is part of. */
const MIB = 1024 * 1024;
const EMPTY = "This panel has no HTML yet: write it in the side editor.";

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

export interface HtmlOptions {
  html: string;
}

function options(raw: unknown): { options: HtmlOptions } | { why: string } {
  if (!isObject(raw)) return { why: "its options are an object, with its html" };
  if (typeof raw.html !== "string") return { why: "its html is not text" };
  return { options: { html: raw.html } };
}

/** A value as the frame is given it: plain objects and arrays, each BigInt as its decimal string. */
function plain(value: unknown): unknown {
  if (typeof value === "bigint") return String(value);
  if (Array.isArray(value)) return value.map(plain);
  if (isObject(value)) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, plain(v)]));
  return value;
}

type Posted = { answer: unknown } | { refused: string } | { waiting: string };

interface Message {
  answers: Record<string, Posted>;
  frame: { from: string; to: string; v: string; k: string; project_version: string; revision: string };
}

/** What the frame is posted of a snapshot, and what the page says under it. */
function read(snapshot: Snapshot): { message: Message; said: string[]; answered: number } {
  const said: string[] = [];
  const entries: [string, Posted][] = [];
  let answered = 0;
  for (const query of snapshot.panel.queries ?? []) {
    const a = snapshot.answers[query.id];
    if (a === undefined) continue;
    if ("answer" in a) {
      answered++;
      entries.push([query.id, { answer: plain(a.answer.json) }]);
      const json = a.answer.json;
      if (wasCut(a.answer)) said.push(`${query.id}: the answer was cut short; the panel was given its first part only.`);
      if (isObject(json) && Array.isArray(json.refused) && json.refused.length > 0) {
        const n = json.refused.length;
        const why = json.refused.map((r) => (isObject(r) && typeof r.why === "string" ? r.why : "")).filter((w) => w !== "");
        said.push(`${query.id}: ${n} of its streams ${n === 1 ? "was" : "were"} refused, and the panel was given the rest${why.length > 0 ? `: ${[...new Set(why)].join("; ")}` : ""}.`);
      }
      continue;
    }
    const why = saidOf(a) ?? "";
    said.push(`${query.id}: ${why}`);
    entries.push([query.id, "waiting" in a ? { waiting: why } : { refused: why }]);
  }
  const frame = { from: String(snapshot.from), to: String(snapshot.to), v: String(snapshot.v), k: String(snapshot.k), project_version: String(snapshot.projectVersion), revision: snapshot.revision };
  return { message: { answers: Object.fromEntries(entries), frame }, said, answered };
}

type Asked = { open: Opened } | { v: bigint };

/** A message the frame may send, read: null for any other. */
function taken(e: MessageEvent): Asked | null {
  if (!e.isTrusted || e.origin !== "null" || e.ports.length !== 0) return null;
  const m: unknown = e.data;
  if (!isObject(m) || Object.getPrototypeOf(m) !== Object.prototype) return null;
  const keys = Object.keys(m).sort().join(" ");
  if (m.infrensic === "open" && keys === "infrensic view" && typeof m.view === "string" && (VIEWS_OPENED as readonly string[]).includes(m.view)) return { open: m.view as Opened };
  if (m.infrensic === "v" && keys === "infrensic v" && typeof m.v === "string" && /^[0-9]{1,20}$/.test(m.v)) return { v: BigInt(m.v) };
  return null;
}

/** What the page says under the panel of its queries: each refused, stopped or waiting, and each answer cut short or missing streams. */
function Words({ said }: { said: string[] }) {
  if (said.length === 0) return null;
  return (
    <ul className="html-said">
      {said.map((s) => (
        <li key={s}>{s}</li>
      ))}
    </ul>
  );
}

const dropped = (n: number) => `This panel sent ${n.toLocaleString("en-US")} message${n === 1 ? "" : "s"} the page does not take.`;

/** One frame of one board's panel and one HTML: another of either is a new frame, with its own count. */
function Framed({ html, title, snapshot, message, said, drew, answered }: { html: string; title: string; snapshot: Snapshot; message: Message; said: string[]; drew: RenderProps["drew"]; answered: number }) {
  const ref = useRef<HTMLIFrameElement>(null);
  const board = useContext(FrameContext);
  const [refused, setRefused] = useState(0);
  // What the frame was last posted, and what it is to be: posted on its load, and on each new snapshot after.
  const latest = useRef(message);
  latest.current = message;
  const sent = useRef<Message | null>(null);
  const post = useCallback(
    (first: boolean) => {
      const w = ref.current?.contentWindow;
      if (!w) return;
      const m = latest.current;
      sent.current = m;
      // The shell has no origin to name: "*" is the only target its window takes.
      w.postMessage(first ? { infrensic: "panel", html, answers: m.answers, frame: m.frame } : { infrensic: "answers", answers: m.answers, frame: m.frame }, "*");
    },
    [html],
  );
  useEffect(() => {
    if (sent.current !== null && sent.current !== message) post(false);
  }, [message, post]);

  // What the frame asks: taken from its own window alone, at most one a second.
  const acts = useContext(ActsFor);
  const of = useRef({ snapshot, board, acts });
  of.current = { snapshot, board, acts };
  const last = useRef(-Infinity);
  useEffect(() => {
    const listen = (e: MessageEvent) => {
      const w = ref.current?.contentWindow;
      if (!w || e.source !== w) return;
      const asked = taken(e);
      const now = performance.now();
      const { snapshot: s, board: b, acts: shown } = of.current;
      const at = b && drawnFrame(b, s);
      const inside = asked !== null && "v" in asked ? asked.v >= s.from && asked.v <= s.to : true;
      if (asked === null || !inside || !at || now - last.current < EVERY_MS) {
        setRefused((n) => n + 1);
        return;
      }
      last.current = now;
      // Explore of the board's project, at the time drawn: only for the board shown and named now.
      if ("open" in asked) {
        if (shown(s)) openExplore(asked.open, boardLink(s));
      }
      else moveV(at, asked.v);
    };
    window.addEventListener("message", listen);
    return () => window.removeEventListener("message", listen);
  }, []);

  const words = refused > 0 ? [...said, dropped(refused)] : said;
  const saying = JSON.stringify(words);
  useEffect(() => drew({ values: answered, said: JSON.parse(saying) as string[] }), [answered, saying, drew]);
  return (
    <div className="html-panel">
      <iframe ref={ref} className="html-frame" src={SHELL} sandbox="allow-scripts" referrerPolicy="no-referrer" title={title} onLoad={() => post(true)} />
      <Words said={said} />
      {refused > 0 && <p className="html-dropped">{dropped(refused)}</p>}
    </div>
  );
}

function Html({ snapshot, options: given, drew }: RenderProps) {
  const o = given as HtmlOptions;
  const { message, said, answered } = useMemo(() => read(snapshot), [snapshot]);
  const title = `${snapshot.panel.title || snapshot.panel.id}: the panel's own HTML`;
  const empty = o.html.trim() === "";
  // With no HTML, no frame: the queries' words are said all the same.
  const saying = JSON.stringify([EMPTY, ...said]);
  useEffect(() => {
    if (empty) drew({ values: 0, said: JSON.parse(saying) as string[] });
  }, [empty, saying, drew]);
  if (empty)
    return (
      <div className="html-panel">
        <p className="panel-said html-empty">{EMPTY}</p>
        <Words said={said} />
      </div>
    );
  // The frame's identity: the board's project, its dashboard, the panel, and the HTML.
  const identity = `${snapshot.project.name}\n${snapshot.slug}\n${snapshot.panel.id}\n${o.html}`;
  return <Framed key={identity} html={o.html} title={title} snapshot={snapshot} message={message} said={said} drew={drew} answered={answered} />;
}

/** A size in bytes, against the document's 1 MiB. */
export function sizeLine(bytes: number): string {
  const size = bytes < 1024 ? `${bytes.toLocaleString("en-US")} byte${bytes === 1 ? "" : "s"}` : bytes < MIB ? `${(bytes / 1024).toFixed(1)} KiB` : `${(bytes / MIB).toFixed(1)} MiB`;
  if (bytes <= MIB) return `${size} of 1 MiB.`;
  const over = bytes - MIB;
  return `${size} of 1 MiB: over it by ${over.toLocaleString("en-US")} byte${over === 1 ? "" : "s"}, the server will not take it.`;
}

/** The side editor's form: the HTML, in a monospaced text area, with its size. */
function HtmlForm({ panel, onPanel }: OptionsProps) {
  const id = useId();
  const raw = isObject(panel.options) && typeof panel.options.html === "string" ? panel.options.html : "";
  const bytes = useMemo(() => new TextEncoder().encode(raw).length, [raw]);
  return (
    <div className="field">
      <label htmlFor={id}>HTML, CSS and JavaScript</label>
      <textarea id={id} className="html-source" value={raw} rows={18} spellCheck={false} autoComplete="off" autoCapitalize="off" wrap="off" aria-describedby={`${id}-size ${id}-help`} onChange={(e) => onPanel("/options/html", e.target.value)} />
      <p className="html-size" id={`${id}-size`} data-over={bytes > MIB ? "yes" : undefined}>
        {sizeLine(bytes)}
      </p>
      <p className="field-help html-help" id={`${id}-help`}>
        It runs in a frame of its own, with no network: it cannot read the page or ask the server. Its one way out is to navigate its own frame to this server, which receives the URL with no token, refuses it and logs nothing of it; nobody else can be reached. Its scripts read <code>infrensic.answers</code>, each query&apos;s answer, refusal or wait by its id, and <code>infrensic.frame</code>, the range, V, K, project version and revision, as decimal strings. An <code>infrensic:answers</code> event comes with each new answer. <code>infrensic.open(view)</code> opens one of Explore&apos;s views, and <code>infrensic.setV(ns)</code> moves V inside the range, at most once a second. The whole document is at most 1 MiB.
      </p>
      <Said at="/options/html" />
    </div>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.html;

export const html: PanelType = {
  name: "html",
  schema: { title: schema.title, description: schema.description },
  // Any query: what its answers become is the panel's own code's.
  reads: Object.keys(SCHEMAS["infrensic.dashboard/1"].queries),
  options,
  // A log-stats query gives its totals over the range; an app series steps as it always does.
  overTime: () => false,
  needsParts: false,
  starter: () => ({ options: { html: "" }, w: 6, h: 4 }),
  Render: Html,
  Options: HtmlForm,
};

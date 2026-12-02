// The board's two menus: the projects, with the way to Explore, and a project's dashboards, its
// landing first. Each list is read when its menu opens, a page at a time: the next page is asked
// with `after` set to the answer's `next`.
//
// A menu is a button that discloses a list of links. A link is followed in the page, since a
// full load would lose the token; a click with a modifier is left to the browser, which opens
// the address in a new tab. Escape closes the menu and gives focus back to its button.

import { useCallback, useEffect, useId, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { ApiError, cancelled, get } from "../api";
import { makeDashboard, removeDashboard, slugOf } from "../dash/draft";
import { VIEWS, boardAddress, entryId, exploreAddress, linkTime, openBoard, openExplore, type ExploreLink, type View } from "../state";

/** The view Everything and Everything else open on, from the board's menu. */
const EXPLORE_VIEW: Exclude<View, "board"> = "services";
import type { DashboardsAnswer, ProjectsAnswer } from "../types";

/** Whether a click is the reader's plain one, which the page follows itself. */
function plain(e: MouseEvent): boolean {
  return e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

/** A button that discloses a menu under it. `children` is given how to close it. */
export function Switcher({ label, testId, title, children }: { label: ReactNode; testId: string; title: string; children: (close: () => void) => ReactNode }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useEffect(() => {
    if (!open) return;
    const outside = (e: PointerEvent) => {
      if (root.current && e.target instanceof Node && !root.current.contains(e.target)) setOpen(false);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // The innermost thing open closes, and nothing else hears this Escape.
      e.preventDefault();
      setOpen(false);
      button.current?.focus();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", key, true);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", key, true);
    };
  }, [open]);
  return (
    <div className="switcher" ref={root}>
      <button ref={button} type="button" className="switcher-button" data-testid={testId} title={title} aria-expanded={open} aria-controls={open ? id : undefined} onClick={() => setOpen((o) => !o)}>
        <span className="switcher-label">{label}</span>
        <svg className="caret" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" focusable="false">
          <path d="M2 3.5 L5 6.5 L8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
      {open && (
        <div className="menu" id={id}>
          {children(close)}
        </div>
      )}
    </div>
  );
}

/** A list read a page at a time: the pages so far, the name the next begins after, and how to read it. */
export function usePages<A, R>(path: string, rows: (answer: A) => R[], next: (answer: A) => string | null) {
  const [state, setState] = useState<{ rows: R[]; first: A | null; next: string | null; busy: boolean; problem: string | null }>({ rows: [], first: null, next: null, busy: true, problem: null });
  const live = useRef(new AbortController());
  const read = useCallback(
    (after: string | null) => {
      setState((s) => ({ ...s, busy: true, problem: null }));
      get<A>(path, after === null ? {} : { after }, live.current.signal).then(
        (answer) => setState((s) => ({ rows: [...s.rows, ...rows(answer)], first: s.first ?? answer, next: next(answer), busy: false, problem: null })),
        (e: unknown) => {
          if (!cancelled(e)) setState((s) => ({ ...s, busy: false, problem: e instanceof ApiError ? e.message : "The server could not be reached." }));
        },
      );
    },
    [path], // eslint-disable-line react-hooks/exhaustive-deps
  );
  useEffect(() => {
    const controller = new AbortController();
    live.current = controller;
    setState({ rows: [], first: null, next: null, busy: true, problem: null });
    read(null);
    return () => controller.abort();
  }, [read]);
  return { ...state, more: () => read(state.next) };
}

export function Rest({ pages, what }: { pages: { next: string | null; busy: boolean; problem: string | null; more: () => void; rows: unknown[] }; what: string }) {
  return (
    <>
      {pages.problem && (
        <p className="menu-note problem" role="alert">
          {pages.problem}
        </p>
      )}
      {pages.busy && pages.rows.length === 0 && <p className="menu-note quiet">Reading the {what}.</p>}
      {pages.next !== null && (
        <button type="button" className="menu-more" disabled={pages.busy} onClick={pages.more}>
          Show more {what}
        </button>
      )}
    </>
  );
}

/**
 * The projects, by name, and under them the way to Explore, as Explore's own scope menu has it:
 * Everything, with each of its views, then Everything else, what no project claims. Each opens
 * Explore at the board's time, as a new entry.
 */
export function ProjectMenu({ current, close }: { current: string | null; close: () => void }) {
  const pages = usePages<ProjectsAnswer, ProjectsAnswer["projects"][number]>(
    "/v1/projects",
    (a) => a.projects,
    (a) => a.next,
  );
  const link = (unclaimed: boolean): ExploreLink => ({ project: null, unclaimed, time: linkTime() });
  const explore = (e: MouseEvent, view: Exclude<View, "board">, unclaimed = false) => {
    if (!plain(e)) return;
    e.preventDefault();
    close();
    openExplore(view, link(unclaimed));
  };
  return (
    <>
      <nav aria-label="Projects">
        <ul>
          {pages.rows.map((p) => (
            <li key={p.name}>
              <a
                href={boardAddress(p.name, null)}
                aria-current={p.name === current ? "page" : undefined}
                title={p.title}
                onClick={(e) => {
                  if (!plain(e)) return;
                  e.preventDefault();
                  close();
                  openBoard(p.name, null);
                }}
              >
                {p.name}
              </a>
            </li>
          ))}
        </ul>
        <Rest pages={pages} what="projects" />
      </nav>
      <nav aria-label="Explore" className="menu-explore">
        <ul>
          <li>
            <a href={exploreAddress(EXPLORE_VIEW, link(false))} onClick={(e) => explore(e, EXPLORE_VIEW)}>
              Everything
            </a>
            <ul className="menu-views" aria-label="Everything's views">
              {VIEWS.map((v) => (
                <li key={v.id}>
                  <a href={exploreAddress(v.id, link(false))} onClick={(e) => explore(e, v.id)}>
                    {v.label}
                  </a>
                </li>
              ))}
            </ul>
          </li>
          <li>
            <a href={exploreAddress(EXPLORE_VIEW, link(true))} onClick={(e) => explore(e, EXPLORE_VIEW, true)}>
              Everything else
            </a>
          </li>
        </ul>
      </nav>
    </>
  );
}

/**
 * A project's dashboards: its landing first, then the rest by slug. The landing is named by the
 * title the page knows for it: the list's, or the board's own when it is the one open.
 */
export function DashboardMenu({ project, current, known, close, removable = null, say = () => {} }: { project: string; current: string | null; known: { slug: string; title: string } | null; close: () => void; removable?: { slug: string; title: string; head: bigint } | null; say?: (words: string) => void }) {
  const pages = usePages<DashboardsAnswer, DashboardsAnswer["dashboards"][number]>(
    `/v1/projects/${encodeURIComponent(project)}/dashboards`,
    (a) => a.dashboards,
    (a) => a.next,
  );
  const landing = pages.first?.landing ?? null;
  const titleOf = (slug: string) => pages.rows.find((d) => d.slug === slug)?.title ?? (known?.slug === slug ? known.title : slug);
  const rest = pages.rows.filter((d) => d.slug !== landing);
  const link = (slug: string, text: string, isLanding: boolean) => (
    <li key={slug}>
      <a
        href={boardAddress(project, isLanding ? null : slug)}
        aria-current={slug === current ? "page" : undefined}
        onClick={(e) => {
          if (!plain(e)) return;
          e.preventDefault();
          close();
          openBoard(project, isLanding ? null : slug);
        }}
      >
        {text}
      </a>
    </li>
  );
  return (
    <nav aria-label={`Dashboards of ${project}`}>
      <ul>
        {landing !== null && link(landing, `${titleOf(landing)}, the landing`, true)}
        {rest.map((d) => link(d.slug, d.title || d.slug, false))}
      </ul>
      <Rest pages={pages} what="dashboards" />
      <DashboardActions project={project} removable={removable} close={close} say={say} />
    </nav>
  );
}

/**
 * Making a dashboard and removing the one open.
 * - "New dashboard" asks for a title and makes its slug; it is put with `If-None-Match: *`, so a
 *   name taken is said, and the name offered again: nothing offers to save over it.
 * - "Remove this dashboard" asks first, then deletes with `If-Match` its version. The server's
 *   words are said when it refuses, as for the landing, which is never removed.
 */
function DashboardActions({ project, removable, close, say }: { project: string; removable: { slug: string; title: string; head: bigint } | null; close(): void; say(words: string): void }) {
  const [doing, setDoing] = useState<"new" | "remove" | null>(null);
  // What the question asked of: the project, the dashboard, its title and version, as they were
  // when it was asked. A newer version read meanwhile is not what was confirmed.
  const [asked, setAsked] = useState<{ project: string; slug: string; title: string; head: bigint } | null>(null);
  const [title, setTitle] = useState("");
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const id = useId();
  const slug = slugOf(title);
  useEffect(() => {
    if (doing === "new") field.current?.focus();
  }, [doing]);

  // What a change comes to is of the entry it was asked on: once the page has gone to another, it opens nothing and says nothing.
  const make = async () => {
    if (slug === "") return setNote("Give it a title with a letter or a digit: its name is made from them.");
    setBusy(true);
    setNote(null);
    const began = entryId();
    const result = await makeDashboard(project, title.trim(), slug).finally(() => setBusy(false));
    if (entryId() !== began) return;
    if ("made" in result) {
      close();
      openBoard(project, result.made);
      say(`Made ${title.trim()}, at ${result.made}.`);
      return;
    }
    setNote("taken" in result ? `A dashboard named ${result.taken} is there already: choose another name.` : result.refused);
    field.current?.focus();
  };

  const remove = async () => {
    const it = asked;
    if (!it) return;
    setBusy(true);
    setNote(null);
    const began = entryId();
    const result = await removeDashboard(it.project, it.slug, it.head).finally(() => setBusy(false));
    if (entryId() !== began) return;
    if ("stored" in result) {
      close();
      openBoard(it.project, null);
      say(`Removed ${it.title}, as version ${result.stored}. Its history keeps every version, and can bring it back.`);
      return;
    }
    // A newer version: the question is withdrawn, to be asked again of what is there now.
    if ("stale" in result) {
      setDoing(null);
      setAsked(null);
    }
    setNote("stale" in result ? `Version ${result.stale} was saved after this page read the dashboard: read it again before removing it.` : "refused" in result ? result.refused : "The dashboard was not removed.");
  };

  return (
    <div className="menu-actions">
      {doing === "new" ? (
        <form
          className="menu-form"
          onSubmit={(e) => {
            e.preventDefault();
            void make();
          }}
        >
          <label htmlFor={id}>Title of the new dashboard</label>
          <input ref={field} id={id} type="text" value={title} autoComplete="off" spellCheck={false} aria-describedby={`${id}-name`} onChange={(e) => setTitle(e.target.value)} />
          <p className="menu-note" id={`${id}-name`}>
            {slug === "" ? "Its name is made from its title." : `Its name: ${slug}`}
          </p>
          <div className="menu-buttons">
            <button type="submit" className="menu-more" disabled={busy}>
              Make it
            </button>
            <button type="button" className="menu-more" onClick={() => setDoing(null)}>
              Cancel
            </button>
          </div>
        </form>
      ) : doing === "remove" && asked ? (
        <div className="menu-form">
          <p className="menu-note">
            Remove {asked.title}? Version {String(asked.head)} is the one removed. Its versions are kept, and its history can bring it back.
          </p>
          <div className="menu-buttons">
            <button type="button" className="menu-more danger" disabled={busy} onClick={() => void remove()}>
              Remove it
            </button>
            <button type="button" className="menu-more" onClick={() => setDoing(null)}>
              Keep it
            </button>
          </div>
        </div>
      ) : (
        <div className="menu-buttons">
          <button type="button" className="menu-more" onClick={() => (setNote(null), setDoing("new"))}>
            New dashboard
          </button>
          {removable && (
            <button type="button" className="menu-more" onClick={() => (setNote(null), setAsked({ project, ...removable }), setDoing("remove"))}>
              Remove this dashboard
            </button>
          )}
        </div>
      )}
      {note !== null && (
        <p className="menu-note problem" role="alert">
          {note}
        </p>
      )}
    </div>
  );
}

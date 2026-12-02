// Explore's left navigation: at its top the scope menu (each project, then Everything, then
// Everything else) and the line that says the scope; then the way back to the project's
// dashboards, and one link for each view. A link keeps the rest of the place, the scope among it,
// so it opens the same scope, range, V and K in a new tab too.

import type { MouseEvent } from "react";
import { Rest, Switcher, usePages } from "../board/Switcher";
import { projectOf, scopeWords, type Scope } from "../scope";
import { VIEWS, boardAddress, openBoard, scopeAddress, setScope, setView, viewAddress, type View } from "../state";
import type { ProjectsAnswer } from "../types";

/** Whether a click is the reader's plain one, which the page follows itself. */
function plain(e: MouseEvent): boolean {
  return e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

/**
 * A link to a view, followed in the page: the token is kept in memory, and a full load of the
 * address would lose it. A click with a modifier, or another button, is left to the browser,
 * which opens the address in a new tab or window. Enter on a link is a click.
 */
export function openView(e: MouseEvent, to: Exclude<View, "board">) {
  if (!plain(e)) return;
  e.preventDefault();
  setView(to);
}

/** What the scope menu's button says: the project, Everything or Everything else. */
function scopeName(scope: Scope): string {
  return scope === "everything" ? "Everything" : scope === "unclaimed" ? "Everything else" : scope.project;
}

/** The scopes: each project by name, a page at a time, then Everything and Everything else. Each keeps the view. */
function ScopeMenu({ scope, close }: { scope: Scope; close: () => void }) {
  const pages = usePages<ProjectsAnswer, ProjectsAnswer["projects"][number]>(
    "/v1/projects",
    (a) => a.projects,
    (a) => a.next,
  );
  const current = projectOf(scope);
  const choose = (e: MouseEvent, project: string | null, unclaimed: boolean) => {
    if (!plain(e)) return;
    e.preventDefault();
    close();
    setScope(project, unclaimed);
  };
  return (
    <nav aria-label="Scope">
      <ul>
        {pages.rows.map((p) => (
          <li key={p.name}>
            <a href={scopeAddress(p.name, false)} aria-current={p.name === current ? "page" : undefined} title={p.title} onClick={(e) => choose(e, p.name, false)}>
              {p.name}
            </a>
          </li>
        ))}
      </ul>
      <Rest pages={pages} what="projects" />
      <ul className="menu-explore">
        <li>
          <a href={scopeAddress(null, false)} aria-current={scope === "everything" ? "page" : undefined} onClick={(e) => choose(e, null, false)}>
            Everything
          </a>
        </li>
        <li>
          <a href={scopeAddress(null, true)} aria-current={scope === "unclaimed" ? "page" : undefined} onClick={(e) => choose(e, null, true)}>
            Everything else
          </a>
        </li>
      </ul>
    </nav>
  );
}

/**
 * `said` is what the frame and its answers say of the scope: the project's version shown, and,
 * under Everything else, each project's version the map's answer was made at (null until read).
 */
export function Nav({ view, scope, said }: { view: View; scope: Scope; said: { version: bigint | null; projects: readonly { name: string; version: number | bigint }[] | null } }) {
  const project = projectOf(scope);
  return (
    <nav className="nav" aria-label="Views">
      <div className="nav-scope">
        <Switcher label={scopeName(scope)} testId="scope" title="What Explore shows: a project, everything, or what no project claims">
          {(close) => <ScopeMenu scope={scope} close={close} />}
        </Switcher>
        <p className="nav-scope-words" data-testid="scope-words">
          {scopeWords(scope, said)}
        </p>
      </div>
      <ul>
        <li className="nav-boards">
          <a
            href={boardAddress(project, null)}
            onClick={(e) => {
              if (!plain(e)) return;
              e.preventDefault();
              openBoard(project, null);
            }}
          >
            {project === null ? "Dashboards" : `Dashboards of ${project}`}
          </a>
        </li>
        {VIEWS.map((v) => (
          <li key={v.id}>
            <a href={viewAddress(v.id)} aria-current={v.id === view ? "page" : undefined} onClick={(e) => openView(e, v.id)}>
              {v.label}
            </a>
          </li>
        ))}
      </ul>
    </nav>
  );
}

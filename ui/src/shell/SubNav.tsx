// Section sub-navigation bar: clean Grafana-style pill tabs for Explore and Topology & Infra,
// paired with the scope selector so users stay inside one unified shell.

import type { MouseEvent } from "react";
import { Rest, Switcher, usePages } from "../board/Switcher";
import { projectOf, scopeWords, type Scope } from "../scope";
import { scopeAddress, setScope, setView, viewAddress, type View } from "../state";
import type { ProjectsAnswer } from "../types";
import { sectionOf } from "./AppRail";

function plain(e: MouseEvent): boolean {
  return e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

const EXPLORE_TABS: { id: Exclude<View, "board">; label: string }[] = [
  { id: "logs", label: "Logs" },
  { id: "traces", label: "Traces" },
];

const TOPOLOGY_TABS: { id: Exclude<View, "board">; label: string }[] = [
  { id: "services", label: "Services" },
  { id: "map", label: "Map" },
  { id: "hosts", label: "Hosts" },
  { id: "ports", label: "Ports" },
  { id: "platform", label: "Platform" },
];

function scopeName(scope: Scope): string {
  return scope === "everything" ? "Everything" : scope === "unclaimed" ? "Everything else" : scope.project;
}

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

interface Props {
  view: Exclude<View, "board">;
  scope: Scope;
  said: { version: bigint | null; projects: readonly { name: string; version: number | bigint }[] | null };
  hostsBadge?: string;
}

export function SubNav({ view, scope, said, hostsBadge }: Props) {
  const section = sectionOf(view);
  const tabs = section === "explore" ? EXPLORE_TABS : section === "topology" ? TOPOLOGY_TABS : [];

  const go = (e: MouseEvent, id: Exclude<View, "board">) => {
    if (!plain(e)) return;
    e.preventDefault();
    setView(id);
  };

  return (
    <div className="subnav" aria-label="Views">
      <div className="subnav-left">
        {tabs.length > 0 && (
          <nav className="subnav-pills" aria-label="Section views">
            {tabs.map((t) => (
              <a
                key={t.id}
                className={`subnav-pill${t.id === view ? " is-active" : ""}`}
                href={viewAddress(t.id)}
                aria-current={t.id === view ? "page" : undefined}
                onClick={(e) => go(e, t.id)}
              >
                {t.label}
              </a>
            ))}
          </nav>
        )}
        {section === "storage" && (
          <div className="subnav-title">
            <span>Data &amp; Storage</span>
            <span className="subnav-dim">ClickHouse tables, 5m rollups, collectors &amp; time-travel</span>
          </div>
        )}
      </div>
      <div className="subnav-right">
        {hostsBadge && (
          <span className="subnav-badge" data-testid="summary">
            {hostsBadge}
          </span>
        )}
        {section !== "storage" && (
          <div className="subnav-scope">
            <span className="subnav-scope-k">Scope</span>
            <Switcher label={scopeName(scope)} testId="scope" title={scopeWords(scope, said)}>
              {(close) => <ScopeMenu scope={scope} close={close} />}
            </Switcher>
            <span className="sr-only" data-testid="scope-words">
              {scopeWords(scope, said)}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}

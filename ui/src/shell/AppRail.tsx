// Persistent collapsible Grafana-style left navigation rail shared across
// Dashboards, Explore, Topology & Infra, and Data & Storage.

import { Database, LayoutDashboard, LogOut, Network, PanelLeftClose, PanelLeftOpen, Search } from "lucide-react";
import { useEffect, useState, type MouseEvent } from "react";
import { clearToken } from "../api";
import { boardAddress, exploreAddress, linkTime, openBoard, openExplore, setView, viewAddress, type View } from "../state";

const RAIL_KEY = "infr.rail.expanded";

function plain(e: MouseEvent): boolean {
  return e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

export type Section = "dashboards" | "explore" | "topology" | "storage";

export function sectionOf(view: View): Section {
  if (view === "board") return "dashboards";
  if (view === "logs" || view === "traces") return "explore";
  if (view === "storage") return "storage";
  return "topology";
}

export function sectionLabel(section: Section): string {
  switch (section) {
    case "dashboards":
      return "Dashboards";
    case "explore":
      return "Explore";
    case "topology":
      return "Topology & Infra";
    case "storage":
      return "Data & Storage";
  }
}

export function useRailExpanded(): [boolean, () => void] {
  const [expanded, setExpanded] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(RAIL_KEY) === "1";
    } catch {
      return false;
    }
  });
  useEffect(() => {
    try {
      window.localStorage.setItem(RAIL_KEY, expanded ? "1" : "0");
    } catch {
      /* ignore storage errors */
    }
  }, [expanded]);
  return [expanded, () => setExpanded((e) => !e)];
}

interface Props {
  view: View;
  project: string | null;
  expanded: boolean;
  onToggle: () => void;
}

export function AppRail({ view, project, expanded, onToggle }: Props) {
  const active = sectionOf(view);
  const onBoard = view === "board";

  const goDashboard = (e: MouseEvent) => {
    if (!plain(e)) return;
    e.preventDefault();
    if (view !== "board") openBoard(project, null);
  };

  const goView = (e: MouseEvent, target: Exclude<View, "board">) => {
    if (!plain(e)) return;
    e.preventDefault();
    if (onBoard) {
      openExplore(target, { project: null, unclaimed: false, time: linkTime() });
    } else {
      setView(target);
    }
  };

  const hrefFor = (target: Exclude<View, "board">) =>
    onBoard ? exploreAddress(target, { project: null, unclaimed: false, time: linkTime() }) : viewAddress(target);

  const items: { id: Section; label: string; title: string; href: string; icon: typeof LayoutDashboard; onClick: (e: MouseEvent) => void }[] = [
    {
      id: "dashboards",
      label: "Dashboards",
      title: "Front dashboards",
      href: boardAddress(project, null),
      icon: LayoutDashboard,
      onClick: goDashboard,
    },
    {
      id: "explore",
      label: "Explore",
      title: "Explore logs and traces",
      href: hrefFor("logs"),
      icon: Search,
      onClick: (e) => goView(e, view === "traces" ? "traces" : "logs"),
    },
    {
      id: "topology",
      label: "Topology & Infra",
      title: "Services, live map, hosts, ports, and platform",
      href: hrefFor("services"),
      icon: Network,
      onClick: (e) => goView(e, active === "topology" ? (view as Exclude<View, "board">) : "services"),
    },
    {
      id: "storage",
      label: "Data & Storage",
      title: "Stored data, ClickHouse rollups, collectors, and forensic time-travel",
      href: hrefFor("storage"),
      icon: Database,
      onClick: (e) => goView(e, "storage"),
    },
  ];

  return (
    <div className={`app-rail${expanded ? " is-expanded" : ""}`}>
      <a className="rail-brand" href={boardAddress(project, null)} onClick={goDashboard} title="Infrensic">
        <span className="rail-mark" aria-hidden="true">
          In
        </span>
        <span className="rail-brand-name">Infrensic</span>
      </a>
      <nav className="rail-nav" aria-label="Primary navigation">
        {items.map((item) => {
          const Icon = item.icon;
          const isCurrent = active === item.id;
          return (
            <a
              key={item.id}
              className={`rail-link${isCurrent ? " is-active" : ""}`}
              href={item.href}
              aria-current={isCurrent ? "page" : undefined}
              title={item.title}
              data-section={item.id}
              onClick={item.onClick}
            >
              <Icon size={16} strokeWidth={1.9} aria-hidden="true" />
              <span className="rail-label">{item.label}</span>
            </a>
          );
        })}
      </nav>
      <div className="rail-foot">
        <button
          type="button"
          className="rail-toggle"
          title="Sign out"
          onClick={() => clearToken()}
        >
          <LogOut size={16} strokeWidth={1.9} aria-hidden="true" />
          <span className="rail-label">Sign out</span>
        </button>
        <button
          type="button"
          className="rail-toggle"
          aria-expanded={expanded}
          title={expanded ? "Collapse sidebar" : "Expand sidebar"}
          onClick={onToggle}
        >
          {expanded ? <PanelLeftClose size={16} strokeWidth={1.9} aria-hidden="true" /> : <PanelLeftOpen size={16} strokeWidth={1.9} aria-hidden="true" />}
          <span className="rail-label">{expanded ? "Collapse" : "Expand"}</span>
        </button>
      </div>
    </div>
  );
}

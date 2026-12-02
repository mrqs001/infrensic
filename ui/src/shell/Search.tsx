// Search: services, hosts and ports at V, of the scope: under a project its services,
// its hosts and the sockets its workloads hold, never another's; under Everything else every
// socket, since no project claims one. `/` focuses it from anywhere but a text field; Escape
// closes it and gives focus back to where it was.

import { useEffect, useRef, useState } from "react";
import { get } from "../api";
import { notOurs } from "../hosts";
import { kindLabel, keyId, workloadLabel } from "../parties";
import { useQuestion, hostParams, type ExploreFrame } from "../scope";
import type { Graph, ProducerFacts, WorkloadKey } from "../types";

interface Listener {
  producer: string;
  id: string;
  bind: { ip: string; port: number };
  holders: { workload: WorkloadKey | null; process: { pid: number } }[];
}

export interface Found {
  id: string;
  label: string;
  detail: string;
  kind: "service" | "host" | "port";
  key?: WorkloadKey;
}

/** Whether a key press is typing into a field, where `/` and the other keys are text. */
export function typing(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement) return true;
  return target instanceof HTMLInputElement && !["range", "checkbox", "radio", "button", "submit"].includes(target.type);
}

const MOST = 12;

interface Props {
  frame: ExploreFrame | null;
  graph: Graph | null;
  problem: string | null;
  producers: ProducerFacts[];
  /** Chosen: with the element focus was on before `/`, to give it back to. */
  onChoose: (found: Found, returnTo: Element | null) => void;
}

export function Search({ frame, graph, problem, producers, onChoose }: Props) {
  const input = useRef<HTMLInputElement>(null);
  const back = useRef<Element | null>(null);
  const [text, setText] = useState("");
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  // Ports are asked for once search is used, at V and K.
  const [wanted, setWanted] = useState(false);
  const listeners = useQuestion(
    wanted && frame ? (signal) => get<{ listeners: Listener[] }>("/v1/listeners", { at: frame.v, k: frame.k, ...hostParams(frame.scope, frame) }, signal) : null,
    `search ports ${frame?.what}`,
    frame?.refresh,
    frame ?? undefined,
  );
  // Sockets of another project or version than the frame's are not found.
  const socketProblem = listeners.problem ?? (frame && notOurs(listeners.answer, frame));
  const sockets = socketProblem ? [] : (listeners.answer?.listeners ?? []);
  const pending = !graph ? (problem ?? "Reading services and hosts at V") : null;
  const portStatus = socketProblem ? `Sockets at V could not be read: ${socketProblem}` : frame && !listeners.answer ? "Reading sockets at V" : null;
  const status = [pending, portStatus].filter(Boolean).join(". ");

  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey || typing(e.target)) return;
      e.preventDefault();
      back.current = document.activeElement === document.body ? null : document.activeElement;
      input.current?.focus();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);

  const host = (id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8);
  const q = text.trim().toLowerCase();
  const found: Found[] = [];
  if (q) {
    for (const w of graph?.workloads ?? []) {
      if (workloadLabel(w.key).toLowerCase().includes(q)) {
        const on = [...new Set(w.members.map((m) => host(m.producer)))].join(", ");
        found.push({ id: `s:${keyId(w.key)}`, label: workloadLabel(w.key), detail: `${kindLabel(w.key.kind)}${on ? ` on ${on}` : ""}`, kind: "service", key: w.key });
      }
    }
    for (const p of producers) {
      const name = p.hostname ?? p.producer;
      if (name.toLowerCase().includes(q) || p.producer.includes(q)) found.push({ id: `h:${p.producer}`, label: name, detail: "host", kind: "host" });
    }
    for (const l of sockets) {
      const address = `${l.bind.ip.includes(":") ? `[${l.bind.ip}]` : l.bind.ip}:${l.bind.port}`;
      if (String(l.bind.port).startsWith(q) || address.includes(q)) {
        const by = [...new Set(l.holders.map((h) => (h.workload ? workloadLabel(h.workload) : `PID ${h.process.pid}`)))].join(", ");
        found.push({ id: `p:${l.producer}:${l.id}`, label: `port ${l.bind.port}`, detail: `${address} on ${host(l.producer)}${by ? `, held by ${by}` : ""}`, kind: "port" });
      }
    }
  }
  const shown = found.slice(0, MOST);
  const expanded = open && q !== "";

  const close = (refocus: boolean) => {
    setOpen(false);
    setText("");
    setActive(0);
    if (refocus) {
      const to = back.current;
      back.current = null;
      if (to instanceof HTMLElement && to.isConnected) to.focus();
      else input.current?.blur();
    }
  };
  const choose = (f: Found) => {
    const to = back.current;
    back.current = null;
    close(false);
    onChoose(f, to);
  };

  return (
    <div className="search">
      <input
        ref={input}
        type="text"
        role="combobox"
        aria-label="Search services, hosts and ports"
        aria-expanded={expanded}
        aria-controls={expanded && shown.length > 0 ? "search-found" : undefined}
        aria-activedescendant={expanded && shown[active] ? `found-${active}` : undefined}
        aria-autocomplete="list"
        autoComplete="off"
        placeholder="Search services, hosts and ports"
        value={text}
        onFocus={() => setWanted(true)}
        onChange={(e) => {
          setText(e.target.value);
          setActive(0);
          setOpen(true);
        }}
        onBlur={() => setOpen(false)}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown") {
            e.preventDefault();
            setOpen(true);
            setActive((a) => Math.max(0, Math.min(shown.length - 1, a + 1)));
          } else if (e.key === "ArrowUp") {
            e.preventDefault();
            setActive((a) => Math.max(0, a - 1));
          } else if (e.key === "Enter" && expanded && shown[active]) {
            e.preventDefault();
            choose(shown[active]);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            close(true);
          }
        }}
      />
      <kbd aria-hidden="true">/</kbd>
      {expanded && shown.length === 0 && <p className="found none" role="status">{status || "Nothing at V by that name or port."}</p>}
      {expanded && shown.length > 0 && (
        <div className="found">
          <ul id="search-found" role="listbox" aria-label="Found" className="plain">
            {shown.map((f, i) => (
              <li
                key={f.id}
                id={`found-${i}`}
                role="option"
                aria-selected={i === active}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => choose(f)}
                onMouseEnter={() => setActive(i)}
              >
                <span className="found-label">{f.label}</span> <span className="found-detail">{f.detail}</span>
              </li>
            ))}
          </ul>
          {status && <p className="quiet" role="status">{status}</p>}
        </div>
      )}
    </div>
  );
}

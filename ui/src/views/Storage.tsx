// Data & Storage view: live ClickHouse table & 5m rollup statistics, disk compression,
// memory footprint, active collectors & enrichers, and the forensic V/K time-travel inspector.

import { Database, HardDrive, History, Layers, Radio } from "lucide-react";
import type { ReactNode } from "react";
import { get } from "../api";
import { useAnswer } from "../ask";
import type { ExploreFrame } from "../scope";
import { clock, showTime } from "../time";
import type { Covered, EnrichersAnswer, ProducerFacts, StorageStatsAnswer } from "../types";
import "./storage.css";

interface Props {
  frame: ExploreFrame;
  producers: ProducerFacts[];
  bandNode: ReactNode;
}

function bytes(n: number): string {
  if (n >= 1024 ** 3) return `${(n / 1024 ** 3).toFixed(2)} GiB`;
  if (n >= 1024 ** 2) return `${(n / 1024 ** 2).toFixed(1)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${Math.round(n)} B`;
}

function coverageLabel(c: Covered | undefined): { ok: boolean; text: string } {
  if (c === "Yes") return { ok: true, text: "covered" };
  if (c && typeof c === "object" && "Uncertain" in c) return { ok: false, text: "uncertain" };
  if (c && typeof c === "object" && "No" in c) return { ok: false, text: "not covered" };
  return { ok: false, text: "unknown" };
}

function compactCount(n: number): string {
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}B`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(n);
}

export function Storage({ frame, producers, bandNode }: Props) {
  const stats = useAnswer<StorageStatsAnswer, string>(
    (signal) => get<StorageStatsAnswer>("/v1/storage/stats", {}, signal),
    "storage-stats",
    frame.refresh,
    "storage-stats",
  );
  const enrichers = useAnswer<EnrichersAnswer, string>(
    (signal) => get<EnrichersAnswer>("/v1/enrichers", {}, signal),
    "storage-enrichers",
    frame.refresh,
    "storage-enrichers",
  );

  const data = stats.answer;
  const tables = data?.tables ?? [];
  const totalRows = tables.reduce((s, t) => s + Number(t.rows), 0);
  const totalDisk = tables.reduce((s, t) => s + Number(t.bytes_on_disk), 0);
  const totalRaw = tables.reduce((s, t) => s + Number(t.bytes_uncompressed), 0);
  const avgRatio = totalDisk > 0 && totalRaw > 0 ? totalRaw / totalDisk : null;
  const memBytes = data?.memory_bytes != null ? Number(data.memory_bytes) : null;
  const memLimit = data?.memory_limit_bytes != null ? Number(data.memory_limit_bytes) : null;
  const maxDisk = Math.max(1, ...tables.map((t) => Number(t.bytes_on_disk)));

  return (
    <div className="storage-view">
      {stats.problem && (
        <p className="problem" role="alert">
          {stats.problem}
        </p>
      )}

      {/* 4 KPI cards matching the unified Grafana layout */}
      <div className="storage-kpis">
        <section className="st-card">
          <div className="st-card-hd">
            <span>Stored Rows</span>
            <Layers size={14} strokeWidth={1.8} aria-hidden="true" />
          </div>
          <div className="st-card-val">{data ? compactCount(totalRows) : "—"}</div>
          <div className="st-card-sub">
            {data ? `${tables.length} active ${data.engine} table${tables.length === 1 ? "" : "s"}` : "Reading storage…"}
          </div>
        </section>

        <section className="st-card">
          <div className="st-card-hd">
            <span>Disk Footprint</span>
            <HardDrive size={14} strokeWidth={1.8} aria-hidden="true" />
          </div>
          <div className="st-card-val st-ok">{data ? bytes(totalDisk) : "—"}</div>
          <div className="st-card-sub">
            {avgRatio !== null ? `${avgRatio.toFixed(1)}× compression (${bytes(totalRaw)} raw)` : data ? `${bytes(totalRaw)} uncompressed` : "—"}
          </div>
        </section>

        <section className="st-card">
          <div className="st-card-hd">
            <span>Engine Memory</span>
            <Database size={14} strokeWidth={1.8} aria-hidden="true" />
          </div>
          <div className="st-card-val st-accent">{memBytes !== null ? bytes(memBytes) : data?.engine ?? "—"}</div>
          <div className="st-card-sub">
            {memLimit !== null ? `of ${bytes(memLimit)} limit` : data?.engine === "memory" ? "In-memory test store" : "Tracking active"}
          </div>
        </section>

        <section className="st-card">
          <div className="st-card-hd">
            <span>Collectors &amp; Watermark</span>
            <Radio size={14} strokeWidth={1.8} aria-hidden="true" />
          </div>
          <div className="st-card-val">
            {producers.length} {producers.length === 1 ? "host" : "hosts"}
          </div>
          <div className="st-card-sub mono">K {Number(data?.published_k ?? frame.k).toLocaleString("en-US")}</div>
        </section>
      </div>

      {/* ClickHouse Tables & 5m Rollups */}
      <section className="st-panel">
        <div className="st-panel-hd">
          <h2>Storage Tables &amp; 5m Rollups</h2>
          {data && (
            <span className={`st-badge${data.rollups_active ? " ok" : ""}`}>
              {data.rollups_active ? "5m rollups active" : `${data.engine} store`}
            </span>
          )}
        </div>
        {tables.length > 0 ? (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>Table</th>
                  <th>Role</th>
                  <th className="r">Rows</th>
                  <th className="r">On Disk</th>
                  <th className="r">Uncompressed</th>
                  <th className="r">Ratio</th>
                  <th className="r">Share</th>
                  <th className="r">Parts</th>
                </tr>
              </thead>
              <tbody>
                {tables.map((t) => {
                  const disk = Number(t.bytes_on_disk);
                  const raw = Number(t.bytes_uncompressed);
                  const ratio = disk > 0 && raw > 0 ? `${(raw / disk).toFixed(1)}×` : "—";
                  const pct = Math.max(2, Math.round((disk / maxDisk) * 100));
                  const isRollup = t.name.endsWith("_5m");
                  return (
                    <tr key={t.name}>
                      <td className="mono st-tbl-name">{t.name}</td>
                      <td>
                        {isRollup ? <span className="st-badge ok">{t.role}</span> : <span className="st-dim">{t.role}</span>}
                      </td>
                      <td className="r mono">{compactCount(Number(t.rows))}</td>
                      <td className="r mono">{bytes(disk)}</td>
                      <td className="r mono st-dim">{bytes(raw)}</td>
                      <td className="r mono">{ratio}</td>
                      <td className="r">
                        <span className="st-bar-track" aria-hidden="true">
                          <span className={`st-bar-fill${isRollup ? " ok" : ""}`} style={{ width: `${pct}%` }} />
                        </span>
                      </td>
                      <td className="r mono st-dim">{Number(t.parts)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="st-empty">{stats.asked ? "No ClickHouse table statistics reported for this store." : "Loading table statistics…"}</p>
        )}
      </section>

      {/* Connected Collectors + Enrichers */}
      <div className="st-grid2">
        <section className="st-panel">
          <div className="st-panel-hd">
            <h2>Connected Hosts &amp; Agents</h2>
            <span className="st-dim mono">{producers.length} enrolled</span>
          </div>
          {producers.length > 0 ? (
            <table className="st-table">
              <thead>
                <tr>
                  <th>Host</th>
                  <th>Coverage</th>
                  <th className="r">Agent</th>
                </tr>
              </thead>
              <tbody>
                {producers.map((p) => {
                  const cov = coverageLabel(p.coverage);
                  return (
                    <tr key={p.producer}>
                      <td className="mono">{p.hostname || p.producer.slice(0, 12)}</td>
                      <td>
                        <span className={`st-badge${cov.ok ? " ok" : ""}`}>{cov.text}</span>
                      </td>
                      <td className="r mono st-dim">{p.agent_version || "—"}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          ) : (
            <p className="st-empty">No host agents reporting yet.</p>
          )}
        </section>

        <section className="st-panel">
          <div className="st-panel-hd">
            <h2>OTLP Enrichers</h2>
            <span className="st-dim">Ingest pipeline</span>
          </div>
          {enrichers.answer ? (
            <table className="st-table">
              <thead>
                <tr>
                  <th>Enricher</th>
                  <th>Status</th>
                  <th className="r">Matched</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>User-Agent parser</td>
                  <td>
                    <span className="st-badge ok">{enrichers.answer.user_agent.parser ?? "active"}</span>
                  </td>
                  <td className="r mono">{compactCount(enrichers.answer.user_agent.rows?.found ?? 0)}</td>
                </tr>
                <tr>
                  <td>GeoIP database</td>
                  <td>
                    <span className={`st-badge${enrichers.answer.geo ? " ok" : ""}`}>{enrichers.answer.geo ? "active" : "not configured"}</span>
                  </td>
                  <td className="r mono">{compactCount(enrichers.answer.geo?.rows?.found ?? 0)}</td>
                </tr>
              </tbody>
            </table>
          ) : (
            <p className="st-empty">Loading enricher status…</p>
          )}
        </section>
      </div>

      {/* Forensic Time-Travel & K Snapshot Inspector */}
      <section className="st-panel">
        <div className="st-panel-hd">
          <h2 className="st-hd-icon">
            <History size={14} strokeWidth={1.9} aria-hidden="true" />
            <span>Forensic Snapshot &amp; Time-Travel</span>
          </h2>
          <span className="st-dim mono" title={showTime(frame.v)}>
            V {clock(frame.v)} · K {frame.k.toLocaleString("en-US")}
          </span>
        </div>
        <div className="st-forensic-body">
          <p className="st-forensic-note">
            Scrub to any point in time <code>V</code> or ingested log position <code>K</code> to replay exact historical service topology and metrics.
          </p>
          {bandNode}
        </div>
      </section>
    </div>
  );
}

<h1 align="center">Infrensic</h1>

<p align="center">Map what runs on your Linux hosts and see each app’s metrics, logs and traces in one dashboard.</p>

<p align="center">
  <img src="https://img.shields.io/badge/status-work_in_progress-orange" alt="Work in progress"/>
  <img src="https://img.shields.io/badge/Rust-2024-b7410e?logo=rust" alt="Rust"/>
  <img src="https://img.shields.io/badge/React_19-TypeScript-3178c6?logo=typescript&logoColor=white" alt="React and TypeScript"/>
  <img src="https://img.shields.io/badge/ClickHouse-PostgreSQL-ffcc01?logo=clickhouse&logoColor=black" alt="ClickHouse and PostgreSQL"/>
  <img src="https://img.shields.io/badge/OpenTelemetry-OTLP-425cc7?logo=opentelemetry&logoColor=white" alt="OpenTelemetry"/>
  <img src="https://img.shields.io/badge/license-MIT-green" alt="MIT licence"/>
</p>

<p align="center">
  <img src="docs/images/demo.gif" width="100%" alt="Orchard’s dashboard, panel editor, structured log explorer, workload map, service metrics and Data &amp; Storage view"/>
</p>

| Orchard dashboard | Workload connections |
| --- | --- |
| [![Requests, latency and failures](docs/images/dashboard.png)](docs/images/dashboard.png) | [![Backend connections on the lab nodes](docs/images/map.png)](docs/images/map.png) |
| **Explore logs** | **Data &amp; Storage** |
| [![Structured logs with one-click status filters](docs/images/logs.png)](docs/images/logs.png) | [![ClickHouse tables, 5-minute rollups and forensic time-travel](docs/images/storage.png)](docs/images/storage.png) |
| **Panel editor** | **Backend metrics** |
| [![Editing the failure-rate panel](docs/images/dashboard-edit.png)](docs/images/dashboard-edit.png) | [![Backend request rate and duration](docs/images/service.png)](docs/images/service.png) |

> [!WARNING]
> **Work in progress.** The API and document formats can change.

## What it does

- A host agent observes processes, containers, Kubernetes pods, systemd units, listening sockets and connections. The map shows which workloads ran and which ones communicated at time V, using the records known at log position K. You can reopen that view later.
- Applications send metrics, logs and traces over OTLP/HTTP. The server ties each source to a workload when a rule matches and gives the reason when a source stays untied.
- The lab sends orchard traffic through an OpenTelemetry Collector. It checks request counts against the app’s counters and compares rates, latency quantiles and grouped logs with VictoriaMetrics and VictoriaLogs.
- A project groups an app’s parts across hosts and has its own ingest tokens and versioned settings.
- Each dashboard is a JSON document with a published schema. You can drag panels, edit JSON or write the document through the API. Validation identifies the field that needs a change.
- Long ranges up to 30 days query 5-minute ClickHouse materialized rollups (`app_points_5m` and `metric_samples_5m`) while keeping exact counter-reset and stepped-rate evaluation. The **Data & Storage** view surfaces live table sizes, compression ratios, engine memory, rollup health and forensic time-travel (`V`/`K`).
- The unified web shell groups **Dashboards**, **Explore** (structured JSON logs with one-click status pills and distributed traces), **Topology & Infra** (searchable services, app-only connection map, hosts, ports and platform), and **Data & Storage** under one persistent sign-in session.
- The page marks missing host coverage and tells you when a figure has only partial data.

## Quick start

Use x86-64 Ubuntu 24.04 with systemd, Docker using the systemd cgroup driver, at least 5 GiB of available memory and 64 GiB free under `/var/lib`.

Follow the archive verification steps in the [installation guide](docs/install.md). Once the guide sets `release` to the verified bundle directory, its block finishes with these three commands.

```sh
cd "$release" &&
sudo ./install server --project orchard &&
infr projects
```

The installer prints the page address and the location of your login file. The guide also shows how to connect an app’s collector and generate its first dashboard.

## Use it from an AI or a script

- `infr --json discover orchard` lists the project’s telemetry sources and dashboards as JSON.
- `infr mcp` serves the Model Context Protocol over standard input and output.
- `infr skill install ./skills` writes the dashboard guide to `./skills/infrensic/SKILL.md`.

## How it fits together

```mermaid
flowchart LR
  subgraph host["Each host"]
    agent["infr-agent<br/>processes, containers, pods,<br/>sockets, connections, metrics"]
  end
  subgraph apps["Your apps"]
    otel["OpenTelemetry SDKs<br/>or a collector"]
  end
  subgraph server["infr-server (Rust)"]
    gw["gateway<br/>mTLS batches, acknowledged<br/>only once stored"]
    otlp["OTLP/HTTP ingest<br/>project tokens, enrichers<br/>(place, browser)"]
    resolver["resolver<br/>workloads and the map<br/>at V, as known by K"]
    api["API<br/>projects, dashboards,<br/>questions, schemas"]
  end
  ch[("ClickHouse<br/>records, samples, 5m rollups,<br/>app metrics, logs, spans")]
  pg[("PostgreSQL<br/>enrolment, tokens,<br/>projects, dashboards")]
  page["Page (React)<br/>dashboards, explore,<br/>topology, storage"]
  ai["An AI or a script<br/>infr CLI, MCP server, skill"]

  agent --> gw
  otel --> otlp
  gw --> ch
  otlp --> ch
  gw --> pg
  api --> resolver
  resolver --> ch
  api --> ch
  api --> pg
  page --> api
  ai -.-> api
```

## Status

| Part | Available today |
| --- | --- |
| Hosts and workloads | Process and workload discovery, resource metrics, app-filtered connection maps and historical views at V and K |
| Application telemetry | OTLP metrics, structured JSON logs with quick status filters, distributed traces, source-to-workload attribution, and place and browser enrichment |
| Storage and rollups | ClickHouse 5-minute materialized rollups (`app_points_5m`, `metric_samples_5m`) for ranges up to 30 days, plus live storage metrics at `/v1/storage/stats` and in Data & Storage |
| Projects and dashboards | Scoped tokens, versioned documents, published schemas and a generated first dashboard |
| Dashboard editing | Twelve panel types, a service graph, drag-and-drop layout, a JSON editor and version history |
| Exploration and automation | Unified navigation rail, project and workload pages, service drawers, the API, CLI, MCP server and dashboard skill |
| Ingest volume | The server sustains about 2,600 telemetry rows per second on the lab’s 120-second reference load |
| Ubuntu 24.04 release | Install, upgrade, backup, restore and uninstall |

## Stack

| | |
| --- | --- |
| Agent | Rust, eBPF (libbpf), runs as a systemd service |
| Server | Rust, Tokio, Axum |
| Storage | ClickHouse, PostgreSQL |
| Page | React 19, TypeScript, Vite, Apache ECharts, React Flow |
| Ingest | OpenTelemetry (OTLP/HTTP) |
| Lab | QEMU VMs, k3s, Playwright |

## Development

For toolchain requirements, build commands and tests, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Security

To report a vulnerability privately, follow [SECURITY.md](SECURITY.md).

## Licence

The [MIT licence](LICENSE) covers Infrensic. Five BPF source and header files carry `LGPL-2.1 OR BSD-2-Clause`, and the BPF translation unit for the generic tracer carries `Apache-2.0`. The [credits](docs/credits.md) list those files and the third-party notices.

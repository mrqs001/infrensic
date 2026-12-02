---
name: infrensic
description: Look at what an app sends to Infrensic, and write, check, save, verify and undo its dashboards with the infr command (or the same tools through infr mcp). Use it whenever the user asks for an Infrensic dashboard or panel, asks how a project's requests, latency, failures, logs, traces or people look, or asks to change or undo a dashboard, even when the user does not name infr.
---

# Infrensic dashboards with infr

`infr` finds the server and its token by itself (`INFR_URL`, `INFR_TOKEN_FILE`, or the owner's config file). Never print, echo or paste the token, and never put it in a command's arguments. If `infr` says it has no token, ask the owner to configure one.

Every command takes `--json`, which prints the same value an MCP tool of `infr mcp` returns. Projects and tokens are the owner's, in a shell: `infr project put` and `infr token make` have no MCP tool. The examples use `orchard`, the lab's sample project. Use the name of your project.

A question is asked over the hour before the project's newest moment, V. Give `--last 6h` for a longer range. If the owner gives you a page address, give it with `--at`: it holds its moment and its versions.

## The loop

1. **Discover** what the project sends. Make no panel for data that discover does not show, or shows as idle.
2. **Read** the landing (discover names it) and the schema of each panel type that you will use.
3. **Ask** each query before you put it in a panel. A query that gives nothing makes an empty panel.
4. **Write** the document. **Check** it. Then **diff** it against the version that is kept.
5. **Put** it, with the version that you read and a note that says why.
6. **Verify** it. Read the state of each panel, and fix what is not `answered`.
7. **Tell** the owner the dashboard, the version that you verified, the undo command that `put` printed, and the address of what `verify` read: `?view=board&project=orchard&dash=SLUG&dv=VERSION&pv=PV&from=FROM&to=TO&k=K`. Take each value from `infr dashboard verify orchard backend --json`: its `version`, `project_version` and `window`. That address shows the owner the same moment and version, not a later one.

```sh
infr discover orchard
infr dashboard get orchard overview -o overview.json
infr schema stat
```

`discover` gives each part with its metrics and their labels, its log fields and the share of lines that hold each, its traces, the clients and places it sees, and its "fits". A fit is a panel that the evidence supports, written as a query. Each fit runs as `infr ask` takes it. A part that "sends nothing in this window" gets no panel. Lab output, cut:

```text
backend  a workload: K8s orchard/backend in cluster:lab, running
  histogram  orchard_http_server_request_duration_seconds in s: 28798 observations, p95 1.443 s; route route, status status_code
  counter    orchard_http_server_requests_total: 28798 requests; route route: /api/customers/{id} /api/orders /api/search /lab/{slug}; health /healthz /readyz; status status_code: 200 404 500 503
  lines      29414 lines in the window; of the newest 1000: … attr.duration_ms 98% number, attr.route 98% text …
  clients    attr.client_ip: 7 distinct; places attr.geo.country.iso_code
people  the outside: a part with no counterpart: sends nothing in this window
```

`infr schema` lists the 12 panel types and 11 query kinds. `infr schema NAME` gives the whole schema of one of them, and `infr schema example` gives a document with all 12 types. `infr generate orchard --dry --json` gives a candidate document: what the generator makes from the same evidence, and its evidence. It is a good first draft. It is not always what a write would install: the live generator keeps a landing that someone edited, and does not write over it. To draw the app, copy its `living-drawing`, or the landing's, and keep the positions of the parts.

## The document

```text
{ "schema": "infrensic.dashboard/1", "title": "…", "project": "orchard",
  "variables": [ … ],                 optional: { name, query: { kind: "label-values", metric, label }, default, any }
  "panels": [ { "id": "latency", "type": "stat", "title": "…",
                "grid": { "x": 0, "y": 0, "w": 12, "h": 4 },     24 columns wide
                "options": { … },        the type's own: infr schema TYPE
                "queries": [ { "id": "p95", "kind": "app-series", … } ] } ] }
```

- **A figure** is one value at V, the moment the page shows: `{ "value": { "query": "ID" }, "unit": "s", "slow_above": 1 }`. For a share, use `{ "ratio": ["failed", "all"] }` with `"unit": "%"`: a share is from 0 to 1, so `"failing_above": 0.05` is 5%. For one aggregate of a `log-stats` query, add `"field": "quantile:attr.duration_ms:0.95"`. `failing_above` and `slow_above` give the state. `"tone": "traffic"` is for requests and people with no threshold. `"per_second": true` turns a count of lines into a rate.
- **`app-series`** reads a metric: `name`, `part`, `fn`, `by` (`label.route`), `where` (`label.route!~/healthz|/readyz`), and `window_s`. Use `fn` `rate` or `increase` on a counter, `quantile` with `q` on a histogram, `last`, `avg`, `min` or `max` on a gauge, and `count_rate` for the count of a histogram.
- **`log-stats`** reads lines: `part`, `agg` (`count`, `count_distinct:F`, `avg:F`, `quantile:F:Q`), `by`, `where` (`attr.route?` holds it, `attr.duration_ms>=0`, `=`, `!=`, `=~`, `!~`), `sort` (`count:desc`) and `limit`.
- **`traces`** (`order` newest, duration or errors, `limit`), **`app-logs`** (`limit`, `text`) and **`trace`** (`trace_id`) read requests and lines.
- **A variable** is used as `$route` in a `where`. With `"any": true`, the reader can choose any value, and then each condition that names it is left out.

## What makes a dashboard good here

- **Dense, meaningful instruments.** Each panel answers a question that the owner asks: how many requests, how slow, how many fail, which routes, where people are. Make no panel that is there only to fill space.
- **The app drawn as a living diagram on top, the instruments under it.** A landing starts with a `living-drawing` 24 columns wide: the app as its parts, with their figures. Requests move along an edge only where there is evidence of requests between those two parts, such as a part's request lines that name a client address, or client spans. Without evidence, an edge is a plain line, or it is not there.
- **Readable lines, with their values in the legend.** A `timeseries` has few lines, and each line has a label. The legend gives the value of each line at V. Put failures by status on their own panel, on their own scale.
- **Heatmaps never by default.** Make a `heatmap` only when the owner asks for one.
- **No idle or empty panels.** A panel of something idle tells the owner nothing. If discover says a part is idle, or a query answers nothing, make no panel for it. If `verify` says `empty`, remove the panel or fix its query.
- **Colour means state, never decoration.** Teal is fine, amber is slow, rose is failing, violet is people and traffic. Give a state with `slow_above` or `failing_above` on a figure. Use `"tone": "traffic"` only on counts of requests and people.
- **What a panel shows fills the panel.** Size the grid to the content: a stat or a ring is about 4 high, lines and bars 5 or 6. Fill each row to column 24, and leave no holes.
- **Nothing that looks like a toy.** No HTML for a number, no emoji, no gauge of a value that has no limit.

## What must stay true

The system tells the truth, and your dashboard must do the same. Do not work around these rules.

- **Latency comes only from a real measurement of duration:** a duration histogram, or a numeric duration field of the lines (discover says `duration attr.duration_ms in ms`). Never derive latency from a counter.
- **A count is a count of what its label says.** Call a counter "requests" only when it counts requests, not bytes or other operations. If a quantile needs a `where` that keeps only the lines with a duration (`attr.duration_ms>=0`), ask it in a query of its own, so that the count is still of all the requests.
- **One unit for each figure.** Use the unit that discover gives. Write a threshold in the same unit: 1 for seconds, 1000 for milliseconds. If a measure changes, give the query a new id.
- **A figure is of one moment and one version.** A figure is the value at V. When you report a figure, give the version and the moment that it was read at.
- **A refusal or a missing answer is said, never drawn as zero.** Do not fill a gap with 0. Do not hide a query that the server refused. Tell the owner what `verify` says.

## The twelve panel types

| Type | Reads | When it fits, and the options that matter |
|---|---|---|
| `living-drawing` | `app-series` `log-stats` `workload-metrics` `host-metrics` | The top of a landing. `parts` (`part`, `x`, `y`, `figures`, `opens`) and `edges` (`from_part`, `to_part`, and `rate` only with evidence). |
| `stat` | `app-series` `log-stats` `workload-metrics` `host-metrics` | One number that matters now: requests a second, p95, people. `figure`, `area` (the query drawn under it), `also` (up to 3 small figures). |
| `ring` | `app-series` `log-stats` `workload-metrics` `host-metrics` | A share of a whole: 5xx of all requests, CPU of its quota. `figure` with a `ratio`, and `of` (1 for a share). |
| `health` | `app-series` `log-stats` `workload-metrics` `host-metrics` | One tile for each part, with its state. `tiles` (`part`, `figures` with thresholds). |
| `timeseries` | `app-series` `log-stats` `workload-metrics` `host-metrics` | How values move over the range. `unit`, and `series` (`query`, `label`, `state`) to name and colour each query's lines. |
| `bars` | `app-series` `log-stats` | A ranking: the slowest routes, the most used routes. `limit`, `unit`, `slow_above`, or `tone`. |
| `table` | `traces` `log-stats` `app-series` `app-logs` `sources` `label-values` `log-values` | Rows to open, such as the slowest requests (`traces` with `order: duration`). `columns`, `opens`. |
| `logs` | `app-logs` | A part's newest lines, when the lines tell what the numbers do not. `fields`. |
| `trace` | `trace` | One request's spans, of a `trace_id`. On a landing it goes in the drawer, opened by a table's row that gives the trace. |
| `geo` | `log-stats` | Where people are, by `country` or `city`. Only when discover shows places: group by `attr.geo.country.iso_code`. |
| `heatmap` | `app-series` | How durations spread, from `fn: bucket_rate`. Only when the owner asks for one. |
| `html` | any kind | Only when no other type can show it. It runs in a frame with no network. |

A panel with `"drawer": true` is in the drawer, not on the grid: it opens beside the board when a part's, a table's or a logs panel's `opens` names it, its `grid` gives only its size (`w` and `h`), the check refuses one that nothing on the grid opens, and `verify` says one that waits for the value its opener gives as `waiting`, and does not fail for it.

## A worked example: three panels from one part

The backend part sends a request counter by route and status, and a duration histogram in seconds. Read the p95 by route first. Then write the document.

```sh
infr ask app-series name=orchard_http_server_request_duration_seconds fn=quantile q=0.95 part=backend by=label.route window_s=300 --project orchard
```

```json backend.json
{ "schema": "infrensic.dashboard/1", "title": "Backend: how its requests go", "project": "orchard",
  "panels": [
    { "id": "latency", "type": "stat", "title": "Slowest 5% wait over", "grid": { "x": 0, "y": 0, "w": 12, "h": 4 },
      "options": { "figure": { "value": { "query": "p95" }, "unit": "s", "slow_above": 1 },
        "also": [{ "value": { "query": "p50" }, "unit": "s", "label": "half under" }], "area": { "query": "p95" } },
      "queries": [
        { "id": "p95", "kind": "app-series", "name": "orchard_http_server_request_duration_seconds", "fn": "quantile",
          "q": 0.95, "window_s": 60, "part": "backend", "where": ["label.route!~/healthz|/readyz"] },
        { "id": "p50", "kind": "app-series", "name": "orchard_http_server_request_duration_seconds", "fn": "quantile",
          "q": 0.5, "window_s": 60, "part": "backend", "where": ["label.route!~/healthz|/readyz"] } ] },
    { "id": "failed", "type": "ring", "title": "Failed with 5xx", "grid": { "x": 12, "y": 0, "w": 12, "h": 4 },
      "options": { "figure": { "value": { "ratio": ["failed", "all"] }, "unit": "%", "failing_above": 0.05 }, "of": 1 },
      "queries": [
        { "id": "failed", "kind": "app-series", "name": "orchard_http_server_requests_total", "fn": "rate", "window_s": 60,
          "part": "backend", "where": ["label.route!~/healthz|/readyz", "label.status_code=~5.."] },
        { "id": "all", "kind": "app-series", "name": "orchard_http_server_requests_total", "fn": "rate", "window_s": 60,
          "part": "backend", "where": ["label.route!~/healthz|/readyz"] } ] },
    { "id": "answered", "type": "timeseries", "title": "Answered and failed, a second", "grid": { "x": 0, "y": 4, "w": 24, "h": 5 },
      "options": { "unit": "req/s", "series": [
        { "query": "ok", "label": "answered, 2xx to 4xx", "state": "fine" },
        { "query": "failed", "label": "failed, 5xx", "state": "failing" } ] },
      "queries": [
        { "id": "ok", "kind": "app-series", "name": "orchard_http_server_requests_total", "fn": "rate", "window_s": 60,
          "part": "backend", "where": ["label.route!~/healthz|/readyz", "label.status_code!~5.."] },
        { "id": "failed", "kind": "app-series", "name": "orchard_http_server_requests_total", "fn": "rate", "window_s": 60,
          "part": "backend", "where": ["label.route!~/healthz|/readyz", "label.status_code=~5.."] } ] } ] }
```

```sh
infr dashboard check orchard backend.json
infr dashboard put orchard backend backend.json --new --note "backend at a glance: p95, 5xx share, answered and failed"
infr dashboard verify orchard backend
```

```text
backend.json is taken: checked against orchard at project version 1
version 1 of backend in orchard, made new: there is no version before it to restore
next: infr dashboard verify orchard backend --version 1, which asks every panel as the page does
backend of orchard, version 1, at project version 1: from … to …, V …, K 28
latency   stat        answered  1.875 s, slow; also 0.1938 s
failed    ring        answered  3.077%, fine
answered  timeseries  answered  2 lines; at V: ok 6.3 req/s, failed 0.2 req/s
3 panels: 3 answered
```

To change a dashboard that is kept, read it, edit it, and compare it before you put it:

```sh
infr dashboard get orchard backend -o backend.json
infr dashboard diff orchard backend backend.json
infr dashboard put orchard backend backend.json --base-version 1 --note "mark p95 above 0.5 s as slow"
```

```text
backend.json against version 1 of backend in orchard: 1 panel changed
~ panel latency (stat): ~ /panels/0/options/figure/slow_above  1 -> 0.5
version 2 of backend in orchard (was 1); undo: infr dashboard restore orchard backend 1 --base-version 2
```

`put` checks the file first, and sends nothing when the file is the same as the version that is kept. `infr dashboard history orchard backend` lists the versions, each with its author and note. To undo, run the command that `put` printed, such as `infr dashboard restore orchard backend 1 --base-version 2`. A restore is a new version, so it can be undone too.

On the lab, a page address that the owner copies holds its moment and its versions. Ask at exactly that moment:

```sh lab
infr dashboard verify orchard overview --at '?view=board&project=orchard&dash=overview&dv=2&pv=1&from=1795793590000000000&to=1795797190000000000&k=72834'
```

## When infr says no

The exit status tells you what to do next. Each refusal gives the server's words. Each problem is on its own line, at its JSON pointer.

| Status | Means | Do |
|---|---|---|
| 0 | done | Read the answer. |
| 1 | not taken: a 422, or a panel that `verify` found not `answered` | Fix each problem at its pointer (`/panels/1/queries/0/fn`) and line, check again, then put again. |
| 2 | usage or configuration | Read the help, such as `infr dashboard put --help`. |
| 3 | stale or conflict: a 412 or a 409 | Somebody else saved. Read their version, run `diff` against it, and make your change on it. |
| 4 | refused: a 400, 401, 403 or 404 | A 403 names the token's scope (`read`, `dashboards`, `admin`). Tell the owner. Do not look for another token. |
| 5 | not now: no connection, a 5xx, a time-out | Try again later, and tell the owner. |

```text
infr: stale (412): the dashboard backend is at version 2, not 1: read it again, and make the change on version 2
  version 2 is by owner, 2026-11-28 09:06:55 UTC: p95 slow above 0.5 s
nothing was written: infr dashboard diff orchard backend backend.json shows what the file would change on version 2
```

`verify` gives each panel one state, and exits 1 unless all are `answered`:

- `waiting`: a variable has no value. Give one with `--var route=/api/orders`, or give the variable a `default` or `"any": true`.
- `empty`: the queries found nothing. Remove the panel, or fix its query.
- `partial`: some of its figures have no value. Read why, and fix or remove those figures.
- `refused`: read the server's words, which name the field.
- `cut`: the answer holds less than all of the data. Ask a shorter range, or tell the owner.
- `unjudged`: an `html` panel, which `verify` cannot read. Look at it on the page.

`infr generate orchard` writes the landing from the evidence only while the generator owns it. When another author changes the landing, `generate` gives a 409 and keeps the landing as it is.

## Never

- Never write over a version that you did not read. After a 412, read the new version before you give its number to `--base-version`.
- Never put a document that did not pass `check`, and never put a file to find out what the check says.
- Never add a panel for a part or a measure that discover shows as idle or absent.
- Never hide a refusal, an empty panel or a cut answer from the owner, and never draw one as zero.
- Never change the project's landing without being asked: the dashboard that discover names as the landing. Make a dashboard of your own.

## Adding an app

Read the app's folder, and find what it already sends: OpenTelemetry metrics, logs or traces. Propose an exporter and the metrics that it needs: a request counter and a duration histogram by route and status. Change the app only where the owner allows. Then the owner, or a token of scope `admin`, makes the project, its ingest token and its first dashboard:

```sh lab
infr project put shop shop.project.json --new
infr token make shop shop-collector --to shop-collector.token
infr generate shop
```

`token make` writes the token to a new file that only you can read, and never prints it. Configure the collector with that file.

# Credits

Licences and attribution for Infrensic dependencies and data. `lab/tests/licences.sh BASE` checks added or changed crates. `lab/tests/licences-npm.sh` checks every package in the UI lockfile. An optional base revision limits the npm check to additions and version changes.

## BPF source licences

The Rust workspace uses the MIT licence. The following files in `crates/infr-bpf/src/bpf/` carry their own SPDX licence headers.

| Files | Licence |
| --- | --- |
| `conntrack.bpf.c`, `conntrack.h`, `edges.bpf.c`, `edges.h`, `probe.bpf.c` | `LGPL-2.1 OR BSD-2-Clause` |
| `obi_generic.bpf.c` | `Apache-2.0` |

## Crates

| Crate | Version | Licence | What it does here |
|---|---|---|---|
| `jsonschema` | 0.63.2 | MIT | Checks dashboards and projects against their published schemas. |
| `maxminddb` | 0.33.0 | ISC | Reads a MaxMind-format city database for the geo enricher. |
| `woothee` | 0.13.0 | Apache-2.0 | Names a browser, its system and its device from a user agent. |
| `borrow-or-share` | 0.2.4 | MIT-0 (MIT No Attribution) | Comes with `jsonschema`, through `referencing` and `fluent-uri`. Its licence asks for no notice. |

`jsonschema` is used without its default features, so it never fetches a schema over the network and brings no HTTP client or TLS of its own.

### What woothee names

The table gives the fields that woothee 0.13.0 supplies for each sample. “none” represents an unknown value.

The enricher adds all four keys to a line or a span, or none. A value woothee cannot tell is added empty, as a key the row does not have reads in every question. So Googlebot is `user_agent.name=Googlebot` and `user_agent.device.type=crawler`, with its version and system empty. An agent woothee names nothing of, neither a name, a system nor a device, adds nothing and is counted `not_found`.

| Agent | `user_agent.name` | `user_agent.version` | `user_agent.os.name` | `user_agent.device.type` |
|---|---|---|---|---|
| `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36` | Chrome | 120.0.0.0 | Windows 10 | pc |
| `Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0` | Firefox | 121.0 | Linux | pc |
| `Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1` | Safari | 17.2 | iPhone | smartphone |
| `Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)` | Googlebot | none | none | crawler |

## Page packages

The dashboard uses these packages for its charts, service graph and grid.

| Package | Version | Licence | What it does here | Its peers |
|---|---|---|---|---|
| `echarts` | 6.1.0 | Apache-2.0 (`LICENSE`, with `NOTICE`) | Draws time charts, the stat's area, the ring and the world map, on canvas. | none |
| `@xyflow/react` | 13.0.3 | MIT (`LICENSE`: "Copyright (c) 2019-2025 webkid GmbH") | React Flow: the living drawing. | `react` and `react-dom` `>=18`; `@types/react` and `@types/react-dom` `>=18`, optional |
| `react-grid-layout` | 2.3.0 | MIT (`LICENSE`: "Copyright (c) 2016 Samuel Reed") | The grid panels are moved and sized on. It has its own types. | `react` and `react-dom` `>= 16.3.0` |

The dashboard dependencies include the following licence notices.

| Licence | Packages |
|---|---|
| MIT | `@xyflow/react`, `@xyflow/system` 1.0.1, `react-grid-layout`, `react-draggable` 4.7.2, `react-resizable` 3.2.0, `zustand` 5.1.0, `classcat`, `clsx`, `fast-equals`, `loose-envify`, `object-assign`, `prop-types`, `react-compiler-runtime`, `react-is`, `resize-observer-polyfill`, and six `@types/d3-*` |
| ISC | `d3-color`, `d3-dispatch`, `d3-drag`, `d3-interpolate`, `d3-selection`, `d3-timer`, `d3-transition`, `d3-zoom` |
| BSD-3-Clause | `zrender` 6.1.0 ("Copyright (c) 2017, Baidu Inc."), which comes with `echarts` and draws its canvas; `d3-ease` |
| Apache-2.0 | `echarts` |
| 0BSD | `tslib` 2.3.0, which comes with `echarts`. Like MIT-0, 0BSD asks for no notice, and the npm list allows it for that. |

### Apache ECharts' notice

`NOTICE` of `echarts` 6.1.0, word for word:

> Apache ECharts
> Copyright 2017-2026 The Apache Software Foundation
>
> This product includes software developed at
> The Apache Software Foundation (https://www.apache.org/).

Its `LICENSE` adds, under "Apache ECharts Subcomponents", that four of its source files embed d3.js under BSD 3-Clause, with the licence in `licenses/LICENSE-d3`: "Copyright 2010-2016 Mike Bostock".

### React Flow attribution

The service graph displays the React Flow attribution link. The library integration test checks that the link remains visible. [React Flow](https://reactflow.dev)

### Content Security Policy

The page serves stylesheets with `style-src 'self'`. ECharts uses a canvas. The grid keeps a placeholder with the ID `react-draggable-style-el` and supplies the drag-selection rules in its own stylesheet. This lets users drag panels without inserting inline styles. `ui/tests/libraries.spec.ts` checks the chart, graph and grid under the served policy.

## Data

### DB-IP's IP to City Lite

DB-IP distributes a monthly gzip-compressed MMDB with database type `DBIP-City-Lite`. The download uses `https://download.db-ip.com/free/dbip-city-lite-YYYY-MM.mmdb.gz`, where `YYYY-MM` is the release month. [IP to City Lite](https://db-ip.com/db/download/ip-to-city-lite) · [MMDB format](https://db-ip.com/db/format/ip-to-city-lite/mmdb.html)

- **Licence:** Creative Commons Attribution 4.0 International, <http://creativecommons.org/licenses/by/4.0/>.

The notice, word for word from the download page:

> The free IP to City Lite database by DB-IP is licensed under a Creative Commons Attribution 4.0 International License.
>
> You are free to use this IP to City Lite database in your application, provided you give attribution to DB-IP.com for the data.
>
> In the case of a web application, you must include a link back to DB-IP.com on pages that display or use results from the database. You may do it by pasting the HTML code snippet below into your code :
>
> `<a href='https://db-ip.com'>IP Geolocation by DB-IP</a>`

The credit a page shows is that snippet's: "IP Geolocation by DB-IP", linking to <https://db-ip.com>. A server started with `serve --geo-db` and a DB-IP database gives it on `/v1/enrichers` as `geo.credit`: `{ "text": "IP Geolocation by DB-IP", "link": "https://db-ip.com" }`. For any other database `geo.credit` is null: whoever configures one gives its credit.

No database file is committed. `lab/server/geo-db.sh dbip` fetches it for the lab; an installation fetches it at install.

### MaxMind's test database

`GeoIP2-City-Test.mmdb` from <https://github.com/maxmind/MaxMind-DB>, at commit `1b0113ab55f0428c00fe30b9709742ac52f4e9cc` ("Rebuild the test databases", 2026-10-22), whose `test-data/GeoIP2-City-Test.mmdb` has the SHA-256 `1394af009121820d43b620fea19fc4b6f09141698091c00f70f225a982389035`. The repository is under Apache-2.0 or MIT. `lab/server/geo-db.sh test` fetches it for tests and refuses any other file.

### Natural Earth's countries

The world's outlines the geo panel draws, `ui/public/world-110m.json`, are made from Natural Earth's 1:110m countries: `geojson/ne_110m_admin_0_countries.geojson` of <https://github.com/nvkelso/natural-earth-vector> at commit `9380cca83db5f9aef52d5e762765100745f84b27` ("v5.1.1 DBF var char length fix", 2022-05-13). Its `VERSION` is 5.1.1.

- **The file:** `ne_110m_admin_0_countries.geojson` has the SHA-256 `6866c877d39cba9c357620878839b336d569f8c662d3cfab4cb1dbe2d39c977f`. It holds 177 countries in 838,726 bytes.
- **What is committed:** `node ui/scripts/world.mjs SOURCE ui/public/world-110m.json` makes it, and refuses a source with any other SHA-256. Each country keeps only `iso` and `name`, with its coordinates rounded to 0.01°. `iso` is Natural Earth's `ISO_A2_EH`, else its `ISO_A2`: Natural Earth gives France and Norway `-99` as `ISO_A2`, and `FR` and `NO` as `ISO_A2_EH`. Northern Cyprus and Somaliland have neither, so their `iso` is empty and they are drawn as land.
- **To fetch the source:** `https://raw.githubusercontent.com/nvkelso/natural-earth-vector/9380cca83db5f9aef52d5e762765100745f84b27/geojson/ne_110m_admin_0_countries.geojson`.

The terms, word for word from that commit's `LICENSE.md`:

> Everything here is public domain.
>
> All versions of Natural Earth raster + vector map data found on this website are in the public domain. You may use the maps in any manner, including modifying the content and design, electronic dissemination, and offset printing. The primary authors, _Tom Patterson_ and _Nathaniel Vaughn Kelso_, and all other contributors renounce all financial claim to the maps and invites you to use them for personal, educational, and commercial purposes.
>
> No permission is needed to use Natural Earth. Crediting the authors is unnecessary.
>
> However, if you wish to cite the map data, simply use one of the following.
>
> Short text: Made with Natural Earth.
>
> Long text: Made with Natural Earth. Free vector and raster map data @ naturalearthdata.com.

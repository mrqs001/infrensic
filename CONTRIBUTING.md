# Contributing

## What you need

- Linux on x86-64. The agent's eBPF programs and the lab's virtual machines need it.
- Rust 1.99 or later with `clang` and `libbpf` headers for the eBPF build.
- A current Node.js and `pnpm` for the page.
- Docker, for ClickHouse and PostgreSQL in the SQL tests.
- QEMU with KVM, only for the lab's gates on virtual machines.

## Build

```sh
third_party/fetch.sh            # fetches the pinned eBPF sources
cargo build --workspace
cd ui && pnpm install --frozen-lockfile && pnpm build
```

## Test

```sh
cargo test --workspace                      # SQL tests are skipped without databases
cd ui && pnpm exec playwright install chromium
pnpm exec playwright test -c playwright.mock.config.ts
python3 -m unittest discover -s packaging/tests
```

To run the tests against real stores, start the lab's databases and load their settings:

```sh
lab/server/up.sh
. lab/runs/server/env
INFR_REQUIRE_SQL=1 cargo test --workspace
```

`lab/tests/` holds the gates that run on virtual machines: a clean install, telemetry, upgrade, restore and uninstall (`lab/tests/install.sh`), a recorded hour replayed against the page (`lab/tests/page_replay.sh`), and volume (`lab/tests/volume.sh`).

## What a change needs

- A test that fails without it. Both stores answer alike: a change in `store_sql.rs` has its twin in `store_memory.rs`, and a test that runs on both.
- No waiting on a real clock in tests.
- A refusal, a missing answer or a cut answer is said in words, never returned as zero or empty.
- A change to a stored schema changes its marker in the same commit, with a test that opens a database made by the previous code.
- A change to the API updates `schema/api/openapi.json`; a test compares the two.
- No token, password or key in a log, a process argument or a fixture.

## Licence

Contributions are accepted under the repository's licence (MIT). Files that come from other projects keep their own licence headers; see [docs/credits.md](docs/credits.md).

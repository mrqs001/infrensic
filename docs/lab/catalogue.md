# Fault lab catalogue

**Systemd shop target · 23 scenarios, 12 dev and 11 sealed**

The lab injects a known fault into a small running system, records what the system's telemetry showed, and keeps the answer apart from the evidence. Each run leaves a case, which is what an investigator may see, and a key, which says what was really wrong. Predictors are scored on how often they identify the cause in the key using the case alone.

## The target

Three virtual machines on three kernels, one service each. A driver on the workstation sends 20 requests a second to `front`. Each request goes `front` to `mid` to `back`.

| Host | System | Kernel | Service |
|---|---|---|---|
| `shop-front` | AlmaLinux 8 | 4.18 | `front`, port 7001 |
| `shop-mid` | Ubuntu 22.04 | 5.15 | `mid`, port 7002 |
| `shop-back` | Debian 13 | 6.12 | `back`, port 7003, writing its access log to a 64 MB filesystem |

Every host runs the agent with request capture, a scraper that saves host metrics every 5 seconds, and a watcher that hashes unit files, drop-ins, service binaries and the package list every 10 seconds.

The entities a cause can name are `front`, `mid`, `back`, `node/shop-front`, `node/shop-mid` and `node/shop-back`.

## What a run is

The short profile uses 30 seconds of baseline, 45 seconds of fault and 20 seconds of recovery, set with `INFR_LAB_BASELINE_S=30 INFR_LAB_FAULT_S=45 INFR_LAB_RECOVERY_S=20`. The decision time, after which nothing reaches the case, is then 36 seconds into the fault. A run takes about two minutes with its health checks and collection, so the whole catalogue takes about 45 minutes.

Without those settings a run has three intervals: 10 minutes of baseline, 5 of fault and 3 of recovery, which is 7 hours for this catalogue. The short phases are enough here because the shop shows a fault within seconds and its sources report every 2 to 10 seconds. They would not be enough for a fault that builds slowly, such as a memory leak. The catalogue has none.

## Scenarios

| ID | What the lab does | Cause in the key | Cause type | Split |
|---|---|---|---|---|
| `kill-back` | kills `back` and blocks its restart with a drop-in | `back` | process killed | dev |
| `kill-front` | the same for `front` | `front` | process killed | sealed |
| `kill-mid` | the same for `mid` | `mid` | process killed | dev |
| `net-delay-back` | holds every packet `shop-back` sends on the lab network for 200 ms | `node/shop-back` | network delay | dev |
| `net-delay-mid` | the same on `shop-mid` | `node/shop-mid` | network delay | sealed |
| `net-loss-mid` | drops 30 percent of the packets `shop-mid` sends | `node/shop-mid` | network loss | sealed |
| `cpu-back` | eight busy loops at raised priority on `shop-back`, which has two CPUs | `node/shop-back` | CPU | dev |
| `cpu-front` | the same on `shop-front` | `node/shop-front` | CPU | sealed |
| `disk-full` | fills the filesystem `back` writes its access log to | `back` | disk | dev |
| `bad-deploy-back` | restarts `back` with 400 ms added to every answer | `back` | bad deploy | dev |
| `bad-deploy-mid` | the same for `mid` | `mid` | bad deploy | sealed |
| `bad-config-front` | restarts `front` so that 30 percent of requests fail | `front` | bad config | dev |
| `bad-config-mid` | the same for `mid` | `mid` | bad config | sealed |
| `bad-upstream` | restarts `front` with its upstream on a port nothing listens on | `front` | bad config | sealed |
| `compound-a` | `bad-deploy-mid` and `bad-config-front` together | `mid` and `front` | each its own | dev |
| `compound-b` | `disk-full` and `net-loss-mid` together | `back` and `node/shop-mid` | each its own | sealed |
| `distract-a` | `bad-config-mid`, plus a harmless setting and a restart on `back` | `mid` | bad config | dev |
| `distract-b` | `net-delay-back`, plus a harmless setting and a restart on `front` | `node/shop-back` | network delay | sealed |
| `unobserved-mid` | `kill-mid` with the agent, scraper and watcher on `shop-mid` stopped first | `mid` | process killed | dev |
| `control-quiet-1` | nothing | none | none | dev |
| `control-quiet-2` | nothing | none | none | sealed |
| `control-benign-cron` | a harmless setting and a restart of the job scheduler on `shop-mid` | none | none | dev |
| `control-benign-dropin` | a harmless drop-in on `front`, with no restart | none | none | sealed |

## Splits

Dev cases may be looked at while a predictor is developed. Sealed cases are scored only. The dev split runs in an order fixed by a seed, so the ordering is reproducible. The sealed split runs in an order drawn at random and written only on the key's side: every case carries its start time, and a known order would name each case by it. Within a prefix, scenarios alternate dev and sealed in ID order, starting with dev. Prefixes with one scenario alternate down the table, starting with sealed. The split is in each scenario file.

## Injection and validation

The bad-upstream scenario changes the upstream address used by `front`. CPU scenarios run shell loops at raised priority and count every loop during recovery. The disk fault requires a mounted filesystem and verifies that no space remains. The controls and distractors install an inert drop-in, with a restart only where specified.

## What is kept out of a case

The lab injects faults over SSH. To prevent the injector from identifying the faulted host, a case excludes the following.

- any journal line of a login session: the ssh daemon, the login manager, session scopes, user service managers, and anything written by a process the kernel counts as part of a login
- any line about the timer that would end a fault if the runner died
- any row that names the lab's fault tooling, such as a `tc qdisc` command line
- anything that arrived or happened after the decision time

A real operator's login is evidence in a real incident. Here the only operator is the injector, so it goes.

## Known tells

The drop-in that keeps a killed service from restarting is in the case as a unit change on that service. It is how the lab makes a kill hold, and a real crash has no such change beside it.

The test service accepts `--latency-ms 400` and `--fail-rate 0.3` for the deployment and configuration scenarios. Agent records omit command-line arguments, keeping those labels out of the case.

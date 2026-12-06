# ClickStack application and collector replicas

## Quick start

Run here with local Docker Compose, Python 3.13 and Rust 1.98+ with Cargo. Go/protobuf compilation and
tests run inside Docker; no host Go, cloud credentials or external account is used.

1. `make docker-up` — build the workload and start the example-owned services.
2. `make up` — verify shared sessions/settings and seed a small telemetry control once.
3. `make test` — independently recheck the preserved control and application APIs.
4. `make down` — reconcile every recorded case, then stop the owned services.
5. `make docker-down` — destroy owned infrastructure only with a current verified teardown receipt.

Failed/incomplete histories block teardown. `make preserve-stop` stops the lab
while retaining all data, containers and evidence; it never authorizes deletion.
Do not reset data to make a recovery case pass.

## What is replicated

This example scales **ClickStack itself**: two authenticated HyperDX API/UI
instances and two native ClickStack collectors, with shared metadata. HAProxy
balances API, UI, OpAMP and OTLP traffic. ClickHouse stays at **one copy** to isolate
application/ingestion behavior. This is a separate project and state from the
[single-node platform comparison](../incident-platforms/).

| Role | Instances | Total CPU limit | Total memory limit |
|---|---:|---:|---:|
| ClickStack API/UI | 2 | 2 | 3 GiB |
| Native collector/supervisor | 2 | 1.5 | 2 GiB |
| MongoDB replica set | 3 | 1.5 | 1.5 GiB |
| Alert scheduler | 1 | 0.5 | 512 MiB |
| HAProxy | 1 | 0.5 | 256 MiB |
| ClickHouse | 1 | 2 | 4 GiB |
| **Whole backend** | **10** | **8** | **11.25 GiB** |

Publisher and live reader together add 1 CPU / 512 MiB; read-only disk observers
add bounded measurement overhead. Do not run competing heavyweight labs.
There are no published host ports; probe the UI/API through native app containers.
The network is internal, credentials are static lab-only, and MongoDB auth/TLS is
not configured. This is not a production security or independent-host HA proof.

## Layout and ownership

- `compose.yaml`: all backend roles and workload services, pinned by digest.
- `deploy/`: load balancing, app entrypoint, native UI sources, backend contract
  and ClickHouse settings. `clickhouse.xml` links to repository-tracked native
  configuration; this example provides its own users/resource limits.
- `incident-workload/`: meaningful tracked-source link to the existing Go OTLP
  generator/oracle. `scripts/prepare.py` materializes links into regular files in
  ignored `.build/`; building never invokes another example's Makefile or data.
- `scripts/`: owned setup, telemetry/fault controller and guarded cleanup.
  The resource observer links to tracked source and runs against this project's
  labels, without sharing services or generated state.
- `tests/`: offline safety checks; `reports/`: compact curated measurements;
  ignored `results/`: complete journals, native state observations and raw reports.

## Native multi-instance decisions

The pinned upstream API uses MongoDB-backed sessions. Both app replicas use the
same explicit session and token-encryption secrets; randomly generated per-process
secrets would invalidate sessions across replicas. Organization/source configuration
is written through app1 and checked through app2. Registration/setup is serial.

The vendor app entrypoint launches an alert scheduler alongside every API/UI.
`deploy/app-entrypoint.sh` instead runs its native API and UI commands only; one
separate service runs the native alert task. This is a **derived deployment
adaptation**, not a claim of elected or replicated scheduler ownership. Its outage
remains a separate unrun failure case.

Each collector owns a separate supervisor volume and identity. Supervisor state
is configuration/identity, **not a telemetry WAL**. The native pre-export batch
buffer remains; a second collector does not automatically protect records already
acknowledged by the failed collector. HAProxy does not replay failed OTLP requests.
OpAMP agent inventory is held in each app's memory; shared MongoDB sessions do not
establish globally replicated agent status. Observe configuration/reconnect behavior
rather than claiming distributed control-plane consistency.

Versions: ClickStack/collector **2.47.0**, ClickHouse **26.11.4.11**, MongoDB **9.0.8**,
HAProxy **3.4.8**. HAProxy upstream lists 3.4.9, but both standard and Alpine 3.4.9
image tags were unavailable during setup; the published stable 3.4 image resolved
to 3.4.8 and is digest-pinned. Recheck that artifact before future evaluations.
The current ClickHouse/MongoDB versions are local compatibility choices; they
are not a vendor-supported production matrix claim.

Sources: [native pinned app entrypoint](https://github.com/ClickHouse/ClickStack/blob/041c19bc547bca37308aecc17da141c8340e1d35/docker/hyperdx/entry.prod.sh),
[session storage](https://github.com/ClickHouse/ClickStack/blob/041c19bc547bca37308aecc17da141c8340e1d35/packages/api/src/api-app.ts),
[scheduled task behavior](https://github.com/ClickHouse/ClickStack/blob/041c19bc547bca37308aecc17da141c8340e1d35/packages/api/src/tasks/index.ts),
[Helm deployment](https://clickhouse.com/docs/use-cases/observability/clickstack/deployment/oss/helm/v2/helm).

## Bounded tests

**Performance depth 3**: representative paced workloads and failure diagnostics,
not saturation, long soaks or a capacity winner.

- `make full`: 10,000 requests, **1 million metrics, 1 million logs and 30,000 spans**.
- `make failover-app`: same workload; kill app1 for ten seconds while checking an
  existing session through the gateway and independently reading telemetry.
- `make failover-collector`: same workload; kill collector1 for ten seconds while
  the other collector stays available. Reconcile all source ACKs, ambiguous
  requests and returned duplicates after publication.
- `make failover-metadata`: discover and SIGKILL the current MongoDB primary;
  keep writers/readers live, require a different primary before restarting the old
  member, then verify one primary/two healthy secondaries and the existing session
  through both app replicas. Hold at least 10 s; election deadline 60 s after the
  hold, restored redundancy 90 s after restart. Record transient API failures;
  exact telemetry ACK reconciliation must pass. This does not qualify metadata
  write linearizability or majority-loss durability.
- `make query-failover`: short retained-data analytical query routing check with
  app1 down; records transient failures and exact counts through app2.
- `make test-production`: serial control, full workload and the app, metadata and collector fault cases;
  exits nonzero on the first failed gate. Independent fault commands retain their
  own input and history. Run them separately when investigating a failure.

Each case uses a fresh run identity and timestamp, fixed payload seed and the same
logical shape; fault corpora are not byte-identical to one another. Source
retries are disabled. Successful HTTP ingestion is admission, not proof of durable
commit. Exact native readback is independent of the app UI; UI-driven analytical
queries are not established by an API health/session check. Native OTLP projection
limits remain the same as the single-node example. The live reader separates
repeated old-point (hot) reads from recently acknowledged points; query cache is
disabled, but engine/OS cache state is warm and physical cold reads are unrun.
Curated results report native point-query latency in milliseconds by signal,
old/recent access and observed result, separately from batch HTTP admission.

### Replay saved reports

Run `make report CASE=<case-id> RESOURCE=results/resources-<run>.jsonl` with
Cargo. It builds the tracked `scripts/resource-reducer` source link locally.
Use the resource stream from the same invocation as the
case. The offline replay checks the resource command and sampling window,
verifies fenced request histories, and writes `results/reports/<case-id>.json`.
Passed cases require the source fence and a successful independent readback.
`make check-report` runs the Rust checks. Six retained cases matched the Python
curator, including both failed collector runs. The first collector failure's
replay also includes a later diagnostic readback. Its original report stays in
`reports/` with the original verdict.

## Results and remaining coverage

The small **10,000 / 10,000 / 300** control and the
[healthy million-record case](reports/075ade93976245e8bc9179450c678c8e.json)
passed exact ACK reconciliation with zero missing or duplicated returned records.
The latter contains **1 million metrics, 1 million logs and 30,000 spans**.
Sessions, saved connection/source settings and UI HTTP serving passed across the
app replicas. MongoDB reported **one primary / two secondaries**, with implicit
majority write concern and local read concern. Collector identities were distinct
and both reported the same applied remote configuration hash.

Single paced healthy diagnostic window: backend **111.251 CPU core-seconds**,
**5,677,056 disk read bytes / 600,854,528 disk write bytes**; aggregate sampled
memory including actors **3,645.7 MiB mean / 4,183.6 MiB peak**. Owned volume
allocation grew **668,467,200 → 1,375,936,512 bytes**. Native active parts occupied
**109,614,225 bytes**, with **55,679,724 compressed / 1,390,347,203 uncompressed
bytes (24.970×)**; this includes retained control/self-telemetry and excludes MongoDB
and collector storage. Source protobuf gzip ratios were **23.063× metrics / 17.025×
logs / 5.121× traces**. These are different compression/accounting scopes.

HTTP batch admission p50/p99 was **0.968/2.644 ms metrics**, **8.972/17.721 ms logs**,
**0.546/2.025 ms spans**. These are batch admission times, not per-record durable
commit latency. Device IOPS, I/O latency and queue depth remain unavailable from
the collected Docker counters; read/write bytes are measured separately from disk
allocation. This single paced run does not establish a capacity or comparative
performance winner. Raw samples and their limits are linked from the curated report.

The [app crash](reports/51b845693af74c1fb18aaa69f9e39fae.json) held app1 down for
**10.239 seconds** and passed final reconciliation of **1 million metrics,
1 million logs and 30,000 spans**, with zero missing ACKs or returned duplicates.
One of six session/gateway probes returned **503** during routing adjustment;
subsequent probes succeeded through app2. This was not seamless failover.

The additional [native analytical query routing proof](reports/QUERY_FAILOVER.json)
used an existing session and retained million-record corpus with app1 down.
One initial query returned **503**, followed by **9/9 correct** results through
app2. Each successful query counted all three signals exactly; the measured
~0.5-second controller timings include two Node/container API probe executions
and are not engine query latency. This extra read-only proof had no live writer;
the separate main app-crash case did. [Topology/configuration evidence](reports/TOPOLOGY.json)
records metadata roles, collector identities and both apps' native query results.

The [collector crash](reports/0f10eb38c4a64f75a8e83c342d779224.json) held collector1
down for **10.666 seconds**, proved exit 137 without OOM and kept all other
native roles running. Application APIs returned **8/8 HTTP 200** during the hold.
Source publication completed its full plan, but ACK reconciliation **failed**:

| Signal | Source ACK records | Present at final audit | Missing ACKs | Unacknowledged/ambiguous, absent at cut |
|---|---:|---:|---:|---:|
| Metrics | 998,000 | 993,000 | **5,000** | 2,000 |
| Logs | 998,000 | 992,000 | **6,000** | 2,000 |
| Spans | 29,940 | 29,820 | **120** | 60 |

The second collector preserved an available ingestion route, but did not protect
records in collector1's volatile buffer. This fails the lab's source-ACK survival
gate; it does not prove ClickHouse lost synchronously committed records.
No source replay, reset or deletion was used. Preserve the original single-node
[collector-loss result](../incident-platforms/docker-compose/deploy/clickstack/)
as well; this topology does not erase it. The native same-container collector
restart resumed ingestion. A durable-queue/configuration variant is future work,
not a tested remedy.

The original small control and native application session/settings/analytical-query
checks passed again after the faults. `make check` runs seven offline safety/metadata-victim tests
and the workload's Go tests/vet/build. `make test-production` has the same serial
cases and fails when the collector oracle fails; it is not an all-pass claim.
Teardown/destruction remain blocked by the failed history; use `make preserve-stop`
to retain all data. The destructive lifecycle guard is tested offline, not by
attempting to remove failed volumes.

Startup corrections (native shell availability, lab-network allowlist,
and required UI source display columns) retained existing data; no reset was used.

Future work: app/collector scale up/down, rolling restart, additional MongoDB failure boundaries,
alert evaluation exactly-once/duplicate effects, OpAMP configuration changes and
agent inventory after app replacement. Multi-instance Kubernetes, node/disk loss, independent
restore, upgrades, partitions and long-term retention are unrun. A replicated
ClickHouse backend is separate coverage; this example cannot survive its loss.


## Post-cleanup collector retry — 2026-11-28

The original failed history was reread after Docker cleanup and retained restart:
its **5,000 metric / 6,000 log / 120 span ACK omissions remained unchanged**.
No source input was replayed or data reset. Four unused, publicly downloadable
old ClickHouse/PostgreSQL image caches were removed; no containers, volumes,
Doris images or evidence were removed.

A fresh [collector-crash trial](reports/699929e0ad4a4da9843cef065cda2d7d.json)
started with **13,692,727,296 bytes (12.75 GiB) free**, using the same topology,
limits, source shape and ten-second fault. Collector 1 exited **137**, without
OOM, and stayed down **10.616 seconds**; other native roles and live workload
actors remained running. Full publication completed. Exact reconciliation found:

| Signal | ACK records | Present | Missing |
|---|---:|---:|---:|
| Metrics | 998,000 | 993,000 | **5,000** |
| Logs | 998,000 | 993,000 | **5,000** |
| Spans | 29,940 | 29,820 | **120** |

Each signal also had two ambiguous/unacknowledged batches; those are separate
from the missing ACKs. No returned duplicates or wrong values were observed.
The strict test **failed again**. Extra free space did not eliminate the
collector ACK-survival failure; this does not isolate every possible contributor
to the original runs. The peer collector does not replicate the killed
collector's volatile pre-export state. Failed histories remain preserved.

The report includes sampled CPU utilization/core-seconds, memory, disk read/write
bytes, owned-volume allocation, native part compression, source gzip ratios and
batch-admission p50/p95/p99/p99.9 timings. This is a recovery diagnostic at level 3,
not a new performance campaign or capacity ranking. Device IOPS/latency remain
unavailable through these counters. `make preserve-stop` stopped all ten native
roles after the audit; no destructive teardown was performed.

## Metadata-primary failure — bounded level-3 result

The [metadata failover](reports/0b0cad6280624a47be161c39708326c7.json) passed exact
reconciliation of **1,000,000 metrics, 1,000,000 logs and 30,000 spans**, zero
missing ACKs, ambiguous source requests or returned duplicates. The live producer
and reader continued through the fault. Native discovery selected **mongo3**, the
actual primary; SIGKILL exited **137**, without OOM. It remained stopped for
**11.600 s**. **mongo2** became primary in term **4**, while mongo3 was still down;
term before the fault was **3**. After restart, native state reported one primary
and two healthy secondaries. The same existing session returned **200 through both
app replicas**. This verifies those native roles/session observations, not a full
per-member metadata-content or linearizability proof.

The gateway was **not continuously available**: four hold-period probes produced
**one timeout and three HTTP 503s**. Session recovery and complete telemetry do not
erase that outage. Application metadata writes under majority loss, rollback,
alert firing and OpAMP inventory correctness remain untested.

Sampled publication/fault/recovery actors consumed **146.699 CPU core-s**; aggregate
sampled memory peaked at **5,018,021,888 B**. Attributed device bytes were
**390,201,344 read / 1,109,680,128 written**. Owned-volume allocation grew
**1,159,892,992 → 2,336,346,112 B**. Active ClickHouse parts contained
**6,915,850,417 uncompressed / 274,611,078 compressed bytes (25.184×)**,
**410,416,026 B** on disk; this includes retained fixtures/self-telemetry, excludes
metadata/collector storage, and is not whole-platform compression. HTTP batch
admission p50/p99: metrics **0.915/2.795 ms**, logs **8.165/16.602 ms**,
traces **0.536/2.154 ms**. Raw/gzip ratios **23.050× / 17.024× / 5.119×**.
The resource window excludes final full-audit work; sampling misses boundaries and
restart gaps. Device IOPS/latency remain unavailable. This is one recovery trial,
not a capacity or comparative performance winner.

The run also exposed an **invalid inherited scheduler healthcheck**: the native
alert-task entrypoint does not serve the image's API/UI `:8000/health` endpoint.
Its process remained running, but Docker marked that unrelated HTTP probe
unhealthy. Final Compose disables that mismatched inherited probe; it does not
substitute process existence for verified alert execution. Functional scheduler
health is still unqualified. The source-only probe correction was Compose-validated;
the recorded trial used the original inherited probe.

`make preserve-stop` retained all data afterward, including the earlier failed
collector trials. That collector loss remains a failure. MongoDB's
[official election documentation](https://www.mongodb.com/docs/manual/core/replica-set-elections/)
and [9.0.8 election eligibility source](https://github.com/mongodb/mongo/blob/r9.0.8/src/mongo/db/repl/topology_coordinator.cpp)
explain the native mechanism; this local test does not prove independent-host HA.

## Native case qualification and teardown

The Rust gate verifies the retained source fence and the publication of all
three signals. A full baseline must cover 10,000 requests and at least one
million metrics and logs before it can qualify a failover run. The independent
workload verifier checks acknowledged bodies and readback correctness.

A new teardown receipt binds the publisher logs, retained witness hashes and
owned stopped containers. Failed cases block deletion. A legacy receipt can
be inspected with `--gate receipt ROOT` and an empty JSON object on stdin.
Run `make down` to verify and bind the publisher logs before deletion.

`make check-case-gate` passed 11 Rust and 11 Python controls. Replay matched all
six publication, fence and report results, 42 witness hashes and five baseline
selections. Both failed collector cases and all 204 retained input hashes
stayed unchanged. A fresh Compose run remains unrun.

### Native resource observation

Observed Make commands build and invoke the Rust `scripts/resource-observer/`
source link locally. `prepare-resource-observer` checks its fixed tracked target
and copies regular source files into ignored `.build/resource-observer-source/`;
Copies isolate tracked source from edits in the generated tree. Cargo uses this
example's `.build/resource-observer/`. It invokes no sibling
Makefile and uses no sibling build, state or results. No generated tree is deleted.
`make check-resource-observer` runs self-contained Unix HTTP and process fixtures;
these require permission to bind a temporary Unix socket. Rust 1.98+, Cargo and
curl with `--unix-socket` and `--fail-with-body` are required.

The collector preserves project-filtered raw counters, initial resource limits,
phase, environment and co-tenancy in this example's own `results/`. Explicit Unix
`DOCKER_HOST` takes precedence over context discovery; remote endpoints
are rejected. The observer pins this socket into its child Make environment and
clears `DOCKER_CONTEXT`; the local controller honors that same endpoint. Request deadlines are 15 seconds. Configuration remains emitted
once per container ID, including across same-ID restarts; curl per request changes
observer overhead. Missing actors retain collector errors. SIGTERM and failures
preserve diagnostics and fail nonzero. Accepted owned-group SIGKILL fences further
userspace execution before bounded leader reap; it does not prove completed kernel
I/O or contain processes that leave their group. Existing backend failures and
performance/recovery qualifications are unchanged by this controller replacement.

The [observer activation report](reports/NATIVE_RESOURCE_OBSERVER.json) records
this example's local build, fixtures and actual Docker capture: six frames with
five samples from the exact owned fixture actor, with 64 MiB / 250 mCPU limits.
SIGTERM intentionally returned 1 and preserved the raw journal and failure receipt.
The capture shared the Docker VM with Garage recovery; it is a correctness
observation, not a performance trial or a fresh backend lifecycle. Original
raw/curated inputs retained their hashes. The former Python observer link is retired.

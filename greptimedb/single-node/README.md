# GreptimeDB — single-node telemetry baseline

One GreptimeDB process with a durable local WAL, compared with single-node
VictoriaMetrics and VictoriaLogs on identical deterministic metrics and event-time logs.

## Quick start

1. `make docker-up` — build the client/probe and start all three database services.
2. `make up` — create the event-time pipeline and ingest one million samples/logs per backend.
3. `make test` — verify every sample, log body and timestamp against the external fixture.
4. `make down` — remove tables/pipeline and the Victoria datasets, keeping services running.
5. `make docker-down` — remove this project's services, volumes, network and built images.

Requires Docker Compose, Rust 1.98+ with Cargo, Python 3.8+ and enough Docker RAM
for three 2 GiB database caps plus one 2 GiB client. Each database and the client
have 2 CPUs and 2 GiB.
No ports are published. Defaults `SERIES=10000`, `POINTS=100`, `LOGS=1000000` are
Make variables. Use the full cleanup lifecycle before reseeding; old result files
are archived when a new empty database is seeded.

## Setup and semantics

GreptimeDB 1.3.1 uses the native local `raft_engine` WAL with `sync_write=true`.
VictoriaMetrics 1.156.0 and VictoriaLogs 1.54.0 use their own native local storage.
These admission/durability paths are not identical. No standalone service has a
replica or automatic failover. A single durable WAL is not a distributed quorum.

The local `telemetry-workload/` contains this example’s Go application and schemas.
This baseline has one region per Greptime table. Complete body/value/time readback
is required on all backends; ETags, counts or HTTP success alone are insufficient.

## Results

2026-11-15, Apple M4 Pro, Docker Linux aarch64, 11 CPUs / 24.42 GiB RAM;
Compose 5.1.4, native ARM64. Tests ran sequentially; unrelated host workloads were not isolated. Each backend
passed **1,000,000 metric samples and 1,000,000 log events**, with **0 missing,
0 duplicate and 0 wrong values**. Workload and infrastructure cleanup both passed.

### Bounded ingestion API timing

Rates below use successful HTTP-request-active time, excluding body generation
and fsynced external journals. They describe API admission during a short synthetic
historical backfill, not sustained end-to-end throughput or equivalent durable
commits. Metrics use 100 requests × 10,000 samples; logs 1,000 × 1,000 events per
backend. All 2,200 requests succeeded. Payloads are deterministic/compressible.

| Signal | Greptime per request-active s | Batch p50 / p99 ms | Victoria per request-active s | Batch p50 / p99 ms |
|---|---:|---|---:|---|
| metrics | 1,117,541 | 7.961 / 15.133 | 9,349,260 | 0.953 / 2.069 |
| logs | 255,214 | 3.129 / 9.522 | 726,668 | 0.735 / 12.762 |

### Warm matched PromQL

One warmup and 20 measured requests per query/backend; p99 is the maximum of this
small sample. All vectors are checked against independently computed expected values.

| Query | Greptime p50 / p99 ms | VictoriaMetrics p50 / p99 ms |
|---|---|---|
| `sum(fleet_load)` | 64.07 / 66.61 | 9.20 / 12.68 |
| `sum by (tenant) (fleet_load)` | 67.33 / 70.65 | 9.84 / 16.42 |
| `max_over_time(fleet_load[60s])` | 90.39 / 100.41 | 33.34 / 35.76 |

Raw results are ignored under `results/`. These measurements do not establish
hardware power-loss durability, production capacity, retention/compaction under
steady load, cold-cache latency or replicated failover. See the cluster example
for real continuous-load datanode failures, disk replacement and region migration.

## Sources

- [Pinned standalone configuration and WAL controls](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/config/standalone.example.toml).
- [Architecture](https://docs.greptime.com/user-guide/concepts/architecture/), [event-time pipeline configuration](https://docs.greptime.com/reference/pipeline/pipeline-config/).
- [Related research and cluster gotchas](../docker-compose-cluster/#sources-inspected).

## Source and build

`telemetry-workload/` is a tracked symlink to this system’s workload source.
`make docker-up` calls the Rust context preparer through `make prepare-rust`.
It materializes regular files under ignored `.build/telemetry-workload/`, the
build context for the Go client and health probe. It checks the source link
and build paths and restores the prior generated context after an interrupted
publish.
`make check-prepare-rust` checks formatting, tests and strict Clippy offline
with cached dependencies. Five offline controls passed. The previous Python
preparer and the Rust preparer produced the same seven files with matching
paths, modes and SHA-256 hashes.

On 2026-11-29, both the Rust and Python preparers passed the five lifecycle
commands in a disposable ARM64 Docker project with the same backend versions,
one CPU and 2 GiB per service, and an internal network. Each run verified
64 metric samples and 72 log events per backend, with zero missing, duplicate
or incorrect values. Client and VictoriaLogs OCI runtime manifests and image
configurations matched. Both completed cleanup and archived their evidence
under the fixture's ignored results. Those two runs used a cached Go 1.27.4
builder to fit the Docker disk budget. The subsequent interrupted-publication
fix reproduced the live fixture's seven input hashes offline.

`make docker-up` uses the Rust archive controller. It checks the cleanup marker,
the selected Compose project's containers and
volumes, and containers labeled with this checkout's Compose working directory.
An interrupted move keeps its original file list and staged files in
`results/.archive-pending`. Resume with the same Compose project after its
containers and volumes are gone. Keep the lifecycle serial and use the same local
Docker daemon and project name throughout.

Single-node `make up` records the Compose project and Docker daemon in
`results/owner.json` before seeding. `make down` checks that owner before any
backend call and includes it in the successful `cleanup.json` receipt. If seed
stops while writing the owner, retry `make up` with the same project and daemon.
A process interruption before publication cannot leave a partly written active
owner. Use `make test` for a retained workload. Before reseeding, run `make down`,
`make docker-down`, then `make docker-up` to archive the previous run. The
controller moves the owner with the completed evidence. The next seed can bind
a different project or daemon after archival. Historical markers retain
their earlier checks and lack independent project or daemon attribution. Cluster
and kind workloads keep their argument-free seed and cleanup commands.
The host checks ownership before `make test` or `make benchmark` rotates reports
and before `make docker-down` removes resources.

Thirteen archive controls passed against a fake Docker CLI. Using read-only queries
against local Docker 29.5.3, Python and Rust archived copies of three retained
result sets with matching paths, modes and SHA-256 hashes for all 18 files
(499,037 bytes). Both preserved evidence when the daemon was unavailable. The
qualification project remained empty before and after the check. Seven Go tests
with mocked backend responses verified the old and bound formats, checked owner
publication before a backend mutation, rejected foreign operations with zero
backend requests and preserved prior evidence through a failed retry.

Two additional isolated ARM64 lifecycles with the unchanged Go 1.25.4 Dockerfile
each verified **64 metrics and 72 logs per backend** with zero missing, duplicate
or wrong values. Python and Rust archived the first new ownership-bound run with
identical modes and SHA-256 hashes across **six files / 2,349 bytes**. The Rust
default then archived that evidence during startup and completed a fresh lifecycle.
Retained reseed, wrong-project testing and wrong-project teardown were rejected,
and all five checked evidence files kept their hashes. Both workloads and their
infrastructure cleaned up successfully. These are lifecycle checks.

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Qualify retained-volume whole-stack shutdown/cold reopen and independent restore, without borrowing clustered recovery claims.
- [ ] Exercise bounded storage/memory pressure and supported version changes.
- [ ] Extend the planned GreptimeDB versus Victoria comparison with matched single-node budgets, single/batched ingestion and cold/warm queries.

## File organization

- [`context-preparer/`](context-preparer/): Rust build-context and result-archive controllers.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.

# Three-signal checkout incident lab

**Historical restart qualification failed:** Loki's original cut omitted 44,274
previously verified log ACKs. A bounded native recheck still missed **7,000**;
a separate **168-hour query-window configuration plus restart** recovered every
original ACK without source replay/reset. Original failures and data remain
preserved. This is a visibility-recovery observation, not physical-loss or full
durability qualification. [Evidence](reports/LOKI_RETAINED_RECHECK.json).

Level 3 local comparison. All full healthy cases reconciled one million metric
points, one million logs and 30,000 spans. Victoria's exact trace attribute types
failed. Greptime collector recovery passed; Victoria recovered all acknowledged
values with that same type failure. Grafana collector injection remains unrun
after Loki's failed retained-restart prerequisite. All services are now stopped
with their data preserved. [Measured findings](../docs/FINDINGS.md).

## Quick start

Prerequisites: Docker Compose, Make, Python 3.10+ for controllers and Rust 1.98+
with Cargo for the local evidence checker. The Go
workload builds, vets and tests inside Docker; no host Go toolchain is required.
Reserve 8 CPU / 11 GiB in Docker and at least 8 GiB free disk space.

1. `make docker-up` — build the workload, pull pinned images and prepare owned infrastructure.
2. `make up` — initialize or verify the example's experiment plan.
3. `make test` — run exact native readback with live writers/readers; declared fidelity violations fail.
4. `make down` — reconcile frozen journals, then stop owned services and retain storage.
5. `make docker-down` — require a current verified receipt before removing owned infrastructure/state.

`make test` first establishes the small driver control on a clean checkout and
stops on its first contract violation. `make driver-control` runs that initial 10,000-metric / 10,000-log / 300-span mapping
control explicitly. It precedes the million-record case. Re-running publication over an
existing control is refused: use `make resume-control CASE=<id> BACKEND=<name>`
for unrun profiles and frozen readback, not reseeding. The million-record diagnostic requires that control's preserved input and readback. The observed Victoria type failure
must be inspected with `make diagnose-projection CASE=<id>` before a separately
labeled value/recovery diagnostic proceeds. This diagnostic never changes the
failed exact-type verdict.

## Separate scenarios

- `make collector-crash`: kill the collector, hold it down for 10 seconds with
  publishers/readers live, restart the same container and reconcile frozen ACKs.
- `make verify-retained`: read-only logical value/history audit of all retained cases.
- `make resume-experiment CASE=<id>`: reconcile existing fenced inputs and run
  previously unrun profiles; preserve the original failure and write a new status.
- `make correctness BACKEND=victoria`: a separately identified full healthy
  case for just that profile, useful after fixing an adapter. No source replay.
- `make test-production`: serial correctness then collector recovery; a contract
  failure stops qualification. The independent collector target remains a
  clearly labeled diagnostic for investigating the known failed trace contract.
- `make report CASE=<id>`: compact journal/readback summary without raw payloads.
  `make check-report` runs its offline controls.
- `make check-evidence`: build the same native checker used by lifecycle commands,
  then run Rust and Python evidence controls without Docker.
- `make check`: materialize source, validate Compose and build with Go vet/tests.

The Rust report reader matched every field from the original Python report in
all five saved cases. The comparison covered 16,811 request responses and six
frozen readbacks, including the recorded failures. It used only saved files.
The reader checks the three journal SHA256 values when a stopped fence declares
them. Missing or changed fenced journals and linked readback directories fail
the command before it emits a report.

A full fixture is 1,000,000 gauge points, 1,000,000 logs and 30,000 correlated spans.
Publication is paced, not a maximum-throughput benchmark. Native trace readers
check exact values, parentage, timestamps, attributes, events and links. Missing
ACKs, RPC failures, ambiguous source outcomes and changed types remain separate.

This example owns project `obs-three-signal-incident`, internal subnet
172.30.74.0/24 and its own backend/collector-queue volumes. It shares no state,
network, ports, controllers or lifecycle with the metrics/log comparison.
`incident-workload` links to this comparison's tracked Go source; preparation must
materialize it into ignored `.build/incident-workload` before Docker builds.

One profile runs at a time: GreptimeDB; VictoriaMetrics/Logs/Traces; or
Prometheus/Loki/Tempo. Total backend including collector: **6 CPU / 8 GiB**.
Publisher 0.75 CPU / 384 MiB plus live reader 0.25 CPU / 128 MiB; the one-shot
verifier runs after they stop with the same aggregate 1 CPU / 512 MiB budget.
All credentials/endpoints remain local. No AWS files, hosted exporters or MinIO.

The collector deliberately has no volatile batch processor ahead of its fsynced
persistent exporter queue: source OTLP requests are already batched. That still
cannot upgrade a buffered backend ACK into durable end-to-end delivery. Physical
duplicates, logical completeness and wrong answers need separate measurements.

Configuration choices are documented in [the contract](../docs/CONTRACT.md).
Loki's explicit 8 MB/s ingestion/stream ceiling avoids silently comparing a
low default quota against an unthrottled endpoint; actual offered/admitted rates
must still be recorded. These are unreplicated local profiles, not production HA.

The workload also exposes the repository-tracked, read-only volume inspector
through `storage-observer.go`; preparation resolves that source link into a regular
Docker-context file. It uses no sibling example state, binaries or Make targets.
The materialized context remains ignored.

## Limits and future work

These are **single-copy, single-host profiles**, not replicated production
clusters. A collector restart with retained storage does not establish database
crash durability, node/disk-loss tolerance, partition behavior or independent
restore. Those are future deployment-specific cases, outside this level-3 batch.

Native backend admission policies differ. The collector's fsynced queue does not
make a downstream buffered ACK synchronous storage; an OTLP success is reconciled
against native readback rather than assumed durable. Victoria's type failure blocks
exact typed trace qualification even when its projected values reconcile. Span
sampling flags are outside this initial common oracle; [the contract](../docs/CONTRACT.md)
records that explicit boundary. Deduplicating query APIs do not establish the
absence of physical duplicate storage.

The publisher measures batch HTTP admission in ms; the live reader measures
individual native point-query duration and sampled ACK age. Full-oracle times
include fetching and verification of many queries and are labeled separately.
The workload is closed-loop and deliberately paced; there is no maximum-throughput
or long-tail capacity winner from these single functional runs. Cold/warm repeated
query comparisons are future work here; completed metrics/log-specific comparison
results live in the [separate lab](../../greptime-victoria/).

The source-bound Rust observer records every running owned role at approximately
1 Hz, including CPU core-seconds, cache-inclusive memory, network and available
disk read/write bytes. The tracked `scripts/resource-observer` link exposes the
Greptime/Victoria collector source; this example builds it in its own ignored
`.build/resource-observer`, using an explicit ThreeSignal project and Make target
allowlist. It does not run another example's Makefile or use its generated state.
All twelve observed Make entry points build the collector before collection.
Ordinary disappearing actors are retained as collector gaps; foreign IDs or
checkout labels fail the capture. Collection stops on interrupt while its
foreground fault controller drains its own recovery. No new Docker capture or
recovery case was executed for this host-only migration.

New streams record source/binary hashes and exact Docker ID/StartedAt epoch keys.
A separate completion receipt seals the exact journal bytes and terminal status.
`make resource-report WINDOW=results/resources-<id>.jsonl
PHASE_PREFIX=live-publish:<backend>` checks that receipt before reducing new
captures through the local case checker. Failed, interrupted, changed or missing
seals refuse; zero valid samples refuse for measured operations (infrastructure
setup and teardown may have none). Restart edges are excluded by separate epoch
keys. Whole-capture epoch/gap counts are labeled separately from filtered metrics.
Missing selected network counters omit that epoch's network totals and deltas;
other within-epoch reset arithmetic remains unchanged. Aggregate memory is a sum
of available actors per poll, not a full-fleet estimate during gaps.

Old unsealed streams retain their exact legacy reduction and are not relabeled
as completed native captures. Offline normal-Make replay matched all 16 genuine
retained windows (2,584 samples / 12,095 actor observations / 21,213,384 bytes),
with all 13 tracked reports unchanged, including the failed Loki and Victoria
outcomes. The earlier independent reference checked 24 summaries including live
phase filters; its zero-time and negative-duration corrections remain unchanged.
Native pre-exit cgroup counters still supplement short-lived actors. The new
seal/epoch/command negative controls use synthetic observations; raw Docker API
envelopes and a fresh end-to-end runtime capture are unavailable for this port.

Disk snapshots run every 30 seconds and
before/after publication; they are sampled allocation, not an exact transient
peak. Missing device IOPS/latency/queue or native codec counters remain unavailable.
Gzip ratios cover only the source OTLP wire payload and are never called on-disk
compression. Raw evidence stays ignored; compact selected reports are tracked.

## Executed healthy controls

| Profile | Metric ACKs present | Log ACKs present | Span ACKs present | Selected typed fields |
|---|---:|---:|---:|---|
| GreptimeDB | 1,000,000 | 1,000,000 | 30,000 | Pass |
| Victoria, corrected reader | 1,000,000 | 1,000,000 | 30,000 | **Fail: integer attributes become strings** |
| Prometheus/Loki/Tempo | 1,000,000 | 1,000,000 | 30,000 | Pass |

Zero missing acknowledged IDs in these frozen healthy readbacks. Victoria's
original partial-publication case and exact-type failures remain failed; the
separate projected-value diagnostic never qualifies them as typed passes.
Greptime collector recovery passed. Victoria collector values reconcile but
exact typed fidelity remains failed. Grafana collector injection remains **unrun**
after Loki's failed restart prerequisite. No whole-stack winner is qualified.

[Initial full/partial evidence](reports/HEALTHY_INITIAL.json),
[corrected Victoria evidence](reports/VICTORIA_HEALTHY.json),
[live Greptime resources](reports/GREPTIME_LIVE_RESOURCES.json),
[live Victoria resources](reports/VICTORIA_LIVE_RESOURCES.json),
[live Grafana resources](reports/GRAFANA_LIVE_RESOURCES.json),
and [sampled storage](reports/STORAGE.json) retain scopes and gaps.
[Findings](../docs/FINDINGS.md) explain adapter mistakes, visibility, type loss and
verified counts. Eight Go tests/vet and five Python safety tests pass.

## Preserve a failed lab without deleting data

`make preserve-stop` refuses live actors, stops only this example's services, and
records their stopped state and preserved witness hashes. It retains containers,
networks and data volumes. This is **not** a verified teardown receipt or a passing
recovery. The Loki restart failure currently prevents `make down` from producing
that receipt, so `make docker-down` must remain blocked. Do not replay/reset Loki
or remove its data to make cleanup appear successful.


## Original Loki history: one native cut and one recovery variant

Both [bounded cuts](reports/LOKI_RETAINED_RECHECK.json) use the original fenced
case **9bae05ff7ecb4206a821c9cfd82f925d**, Loki **3.7.11**, the same retained volumes
and exact logical-value oracle. Source fixture, ACK journals and existing verdict
hashes stayed unchanged. No application publication/replay or data reset occurred.

| Cut | Log ACKs present | Missing log ACKs | Metrics / spans present | Verdict |
|---|---:|---:|---:|---|
| Original historical restart cut | 955,726 | 44,274 | 1,000,000 / 30,000 | Failed, retained |
| New native-configuration cut | 993,000 | 7,000 | 1,000,000 / 30,000 | Failed, retained |
| Explicit 168h windows plus Loki restart | 1,000,000 | 0 | 1,000,000 / 30,000 | All ACK values recovered |

No returned duplicates, ambiguous original source requests or unexpected IDs were
found. The improvement before the configuration variant is not causally isolated.
The final result demonstrates a supported **query-window-plus-restart recovery**;
it does not prove that one flag alone caused recovery or that another outage will
preserve these results. Original failed cuts remain failed, and the lab is stopped
with all data retained. Collector fault injection here remains unrun.

Native effective readback showed `query_ingesters_within: 3h` and
`query_store_max_look_back_period: 2h41m`; the variant verified **168h for both**.
`max_query_lookback` stayed **0s**. These are query-path windows, not evidence of
TTL deletion or physical reclamation. The [named override](deploy/loki-read-window/)
uses this example's owned project/volume; it is not another backend or shared lab.

- `make loki-retained-recheck` audits the original history under native settings.
- `make loki-window-recheck` restarts only owned Loki with the named native flags,
  waits for health, then audits the same history. It does not replace the source.
- `CASE=<fenced-case-id>` explicitly selects another history from this example;
  the default is the original failed case. Missing histories fail rather than seed.
- `make preserve-stop` retains the resulting state. Ordinary setup uses the original
  configuration; do not treat this variant's passing cut as permission to delete
  failed data or as a full destructive-lifecycle qualification.

The source guard first rejected the old verifier image. That image was preserved;
the current one passed Go vet/tests/build in Docker. Embedded manifests differ
**only in storage-observer.go**; query/oracle/module inputs are unchanged. Five
Python safety tests passed. The controllers extend the existing Python harness
rather than replacing the Go application/oracle.

Measured whole-command CPU was **148.523 / 153.274 core-s** (native / variant),
aggregate sampled memory peaks **1,746,907,136 / 1,888,604,160 B**, attributed disk
read bytes **59,715,584 / 364,544**, write bytes **1,896,448 / 102,400**.
Full log fetch/verification took **38.002 / 40.001 s**; trace audits
**68.716 / 69.562 s**, metrics **0.804 / 0.875 s**. These include many API calls
and client verification, not single-query engine latency. Sequential cache state
and startup differ: **no performance winner** follows from this recovery exercise.
Counters include setup/oracle/measurement actors and miss sampling boundaries and
restart gaps; physical-media IOPS/latency remain unavailable. One post-variant
owned-volume snapshot measured **59,920,384 allocated / 59,479,011 logical file
bytes**. No before/growth/peak or native compression ratio was measured for these
read-only audits; earlier ingestion compression results remain separate.

References: [query/storage configuration](https://grafana.com/docs/loki/latest/configure/),
[filesystem-store production limitation](https://grafana.com/docs/loki/latest/operations/storage/filesystem/).
This local filesystem investigation is not production filesystem-storage guidance,
HA qualification or a universal 168h tuning recommendation. Further fault tests,
independent restore and post-restart verification of the retained variant remain
unrun at this bounded level.

## Retained-evidence qualification

The lifecycle builds and checks the Rust reporter before using it to validate
retained audit plans, stopped source fences, fresh readbacks and Loki summaries.
Fresh readbacks must match the case run, backend and projection mode and cover
all three signals. Strict qualification requires explicit type fidelity and
rejects duplicate copies. Cleanup refuses missing case metadata, incomplete
retirement receipts and non-boolean verification. Python still runs the workload,
backend switches, faults and Docker cleanup.

Offline replay matched **58 readback decisions**, **nine fences**, **six
readiness journals** and **four selection plans**. Both Loki results reproduced:
the original missed **7,000 ACKs**, while the 168-hour variant recovered their
values. Victoria's strict type failure remains recorded. All five current
`make report` outputs matched the original Python publisher. Four older curated
reports lacked the current storage fields. All **813 original files** retained
their hashes. The retirement controls use synthetic receipts. A fresh Docker
lifecycle, backend readback and cleanup remain unrun.

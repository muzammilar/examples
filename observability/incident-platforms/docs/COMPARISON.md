# Level-3 native incident-platform comparison

All four selected profiles independently reconciled the same healthy
**1 million metrics, 1 million logs and 30,000 spans**. This is a bounded local
correctness/resource/recovery comparison, **not a qualified capacity ranking**.
The [input proof](../docker-compose/reports/CANONICAL_FOUR_PLATFORMS.json) verifies
all **3,000 batch boundaries, raw SHA-256 hashes and raw/gzip byte counts** match
across OpenObserve synchronous WAL, ClickStack, SigNoz and Grafana.

Each whole backend had **8 CPU / 12 GiB**, including native collector, metadata,
coordination and API/UI roles. One platform ran at a time in the same ARM64 Docker
Desktop VM (11 CPU, 24.4 GiB, Linux 6.12.76-linuxkit, Docker 29.5.3). Publisher and
live reader together had another 1 CPU / 512 MiB. Images, limits, client settings,
source hashes, structured operation histories and sampling limits are recorded in
the linked reports. No real cloud resource or credential was used.

The corpus has 10,000 checkout requests, 100 tenants with a hot tenant, typed
trace attributes/events/links and correlated JSON logs, including 1% larger
payloads. It contains 250 failed business requests, 25,000 error logs, 500 error
spans and 1,250 latency-spike points. Business failures are distinct from failed
ingestion RPCs or wrong readback. Native projection/precision differences remain
explicit; this is not lossless OTLP export qualification.

## Healthy publication diagnostics

One paced healthy run per platform: three source streams, fixed seed, 1,000
metric/log records or 30 spans per batch, gzip, zero source retries, four maximum
connections per host and a 200 ms closed-loop delay after each batch. This caps
offered load and includes no saturation sweep or repeated confidence interval.
CPU/disk counters below cover the **publication window**, not total deferred
compaction/block-building work or the later full checker queries.

| Profile and evidence | Backend CPU core-s | Sampled aggregate mean / peak MiB | Backend disk read / write bytes |
|---|---:|---:|---:|
| [OpenObserve synchronous WAL](../docker-compose/reports/bd209e76f1ee4eacb0cdfb16d8d1381c.json) | 59.077 | 1,279.1 / 1,936.7 | 0 / 221,921,280 |
| [ClickStack](../docker-compose/reports/7957dd7b3a064fe4b6c974570015f9b1.json) | 116.586 | 2,888.7 / 3,403.5 | 856,064 / 570,499,072 |
| [SigNoz](../docker-compose/reports/8e8139a3f08d4121a27bd12d4d4e6893.json) | 137.437 | 3,207.6 / 3,935.4 | 9,494,528 / 539,226,112 |
| [Grafana stack](../docker-compose/reports/d4ca1e15ea474a01bb6d42bfdb5dbd5c.json) | 42.642 | 2,334.7 / 2,752.3 | 1,126,400 / 2,180,767,744 |

CPU/disk select backend roles only; aggregate memory includes workload/measurement
actors. CPU interval utilization and each role's memory/network/counter deltas are
in the reports. Block read/write bytes measure observed device I/O, not logical
reads served from cache. Device IOPS, queue depth and I/O latency were unavailable
from the collected counters, not zero. Image downloads, host tooling and deferred
maintenance are not a normalized total-cost benchmark. Native schemas, self-telemetry
and background behavior differ.

| HTTP **batch admission** p99, ms | Metrics | Logs | Spans |
|---|---:|---:|---:|
| OpenObserve synchronous WAL | 13.391 | 17.377 | 12.206 |
| ClickStack | 2.570 | 17.051 | 1.927 |
| SigNoz | 3.573 | 8.159 | 3.081 |
| Grafana stack | 4.126 | 5.864 | 5.489 |

These are neither per-record latency nor equal durable-commit boundaries.
Reports include p50/p95/p99/p99.9 and live old/hot versus selected recent-point
query timings where collected. Observed ACK age is a polling observation, not
exact visibility latency. First/warm query screens are not physical cold reads;
no common, qualified cross-platform cold-query ranking is established here.

The shared raw protobuf input totals **701,440,877 bytes**. Source gzip ratios
are **23.047× metrics / 17.027× logs / 5.122× spans**. Owned-volume snapshots report
physical allocation separately. Native codecs, WALs, queues, indexes and metadata
have different denominators; allocation or wire compression is not a whole-stack
codec ratio. [Grafana native counters](../docker-compose/reports/GRAFANA_NATIVE_COMPRESSION.json)
include a Loki closed-chunk compression histogram but no common combined codec
ratio. Native retention also differs; all test data lies inside each window, and
retention/reclamation costs remain unqualified.

## Failure and recovery outcomes

Clients and independent old/recent readers remained live through a ten-second
SIGKILL hold. OpenObserve's monolith outage removes its storage/API too; the other
profiles target only their collector. These blast radii are **not equivalent**.

| Profile | Final observed outcome |
|---|---|
| [OpenObserve synchronous WAL](../docker-compose/reports/f3b84be721604799933b2304d50bd49d.json) | Old/new visibility in 14.625 s including hold; 941,000 metric, 966,000 log and 28,230 span ACKs all present at the bounded audit. |
| [ClickStack](../docker-compose/reports/ea4765f19b2f49bc9a775df084de006b.json) | Partial publication after the 120 s recovery gate failed; **4,000 metric / 3,000 log / 90 span ACKs** not returned. Consistent with volatile pre-export buffering, not proof that ClickHouse lost synchronous commits. |
| [SigNoz](../docker-compose/reports/cbc2a89b2b494386a9217dc77acf35b6.json) | Partial publication after the 120 s recovery gate failed; **3,000 metric / 9,000 log / 210 span ACKs** not returned by corrected independent readback. |
| [Grafana](../docker-compose/reports/cbd52958cb634d479a6d1ce3a9ba386c.json) | Old/new point visibility in 12.026 s, but full-history trace checks failed: **6,693**, then **20,370** ACK spans were not returned at successive cuts. A final retained-history recheck recovered **all 947,000 metric / 949,000 log / 28,410 span ACKs** without replay. The original case stays **failed** for the availability gap. |

Grafana's empty exporter queues, no observed refused spans, native trace-created
count and changing returned population are consistent with live-store/block-list
handoff. The exact mechanism and causal role of the collector crash remain
unisolated. [Timeline](../docker-compose/reports/GRAFANA_RECOVERY_TIMELINE.json)
records every cut; full-check completion includes checker cost and is not an
exact system-recovery latency. A single passing recent-point probe did not prove
all prior ACKs were visible.

The extra OpenObserve **default-buffered** variant omitted 30 acknowledged spans;
its failed data remains separate from synchronous WAL. The separate
[multi-instance ClickStack application lab](../../clickstack-multi-instance/)
shows app-replica recovery and collector ACK omissions; its 11.25 GiB allocation
and different topology are not another row in this matched 12 GiB comparison.

## Operational findings and remaining boundaries

- [Grafana backfill query recovery](../docker-compose/deploy/grafana/default-query-window/): native/default Loki windows returned none of 10,000 received historical logs. A filesystem/TSDB-derived bound overrode the querier setting. Corrected windows recovered the same input without replay/reset. This was visibility/configuration failure, not established erasure.
- Tempo's read-only startup exposed default live-store state outside the old `/data` mount. The new profile persists `/var/tempo`, including native default paths.
- A [time-filtered Tempo lookup](../docker-compose/reports/GRAFANA_TRACE_ROUTING.json) missed a known synthetic trace while the unfiltered ID lookup returned it. Attribution remains unresolved; narrowing queries is not assumed equivalent.
- Native precision/types/scope/links differ across products. Preserved wrong/unsupported projections are not silently normalized into lossless fidelity.
- The older three-signal lab's 44,274 unreadable Loki ACKs remain a separate failed result. The newly isolated query-window boundary is a hypothesis for that history, not proof of recovery for it.

There is **no overall winner**. The healthy dataset/resource comparison is useful,
but durability, visibility and projection gates prevent an equal-guarantee speed
ranking. This completes the bounded measurements and records failures instead of
expanding into level 4/5. Future work is explicit: isolate the trace/query findings,
qualify durable-ingress alternatives, then consider matched HA topologies, disk/
node loss, upgrades, independent restore, retention and sustained performance.


## Post-cleanup retained-history rechecks — 2026-11-28

Docker's available filesystem space increased **9,229,475,840 → 12,699,353,088
bytes** after removing four unused, exact-digest-downloadable old ClickHouse and
PostgreSQL image caches. No containers, volumes, Doris images or failed evidence
were removed; unused build-cache pruning reclaimed zero bytes. Rechecks used
retained storage and the same frozen source journals, without replay or reset.

| Original case | Missing metric / log / span ACKs after cleanup and restart |
|---|---|
| ClickStack | **4,000 / 3,000 / 90**, unchanged |
| SigNoz | **3,000 / 9,000 / 210**, unchanged |
| OpenObserve default-buffered | **0 / 0 / 30**, unchanged |
| Multi-instance ClickStack | **5,000 / 6,000 / 120**, unchanged |
| Grafana | **0 / 0 / 0**; all 947,000 metric, 949,000 log and 28,410 span ACKs readable again; original availability failure retained |

The [compact recheck evidence](../docker-compose/reports/POST_CLEANUP_RECHECK.json)
records report hashes, numeric outcomes and sampled native resource diagnostics.
Failure to recover historical omissions does not alone isolate their original
cause. The original strict verdicts remain unchanged.

A separate [fresh multi-instance collector fault](../../clickstack-multi-instance/reports/699929e0ad4a4da9843cef065cda2d7d.json)
started with **12.75 GiB free**, completed the million-metric/million-log/30,000-span
publication and again failed exact reconciliation: **5,000 metric / 5,000 log /
120 span ACKs missing**, no returned duplicates. Collector 1 exited 137 without
OOM during a 10.616-second hold, with live writers/readers. This reproduces the
failure with more disk headroom; freeing space does not make volatile buffering
durable. It is a bounded recovery diagnostic, not a capacity benchmark.

The rejected Tempo time-filtered lookup also still fails: unfiltered ID lookup
returns the known trace; bounded v1 returns 404 and bounded v2 an empty trace.
Effective Tempo block retention is **336 hours**, versus configured seven-day
Prometheus/Loki retention; this corrects an overbroad contract description, not a
runtime setting. Equal-retention costs remain unqualified.


The [fresh Grafana repeat](../docker-compose/reports/b4b4d51f0ac540089af9e35bea0fc63d.json)
**passed**: 947,000 metric / 949,000 log / 28,410 span ACKs all present, no
returned duplicates or measurement errors, and all three older fixtures passing
both before and after the fault. Selected old/recent reads resumed in **11.951 s**
including the ten-second hold. All observed disk snapshots exceeded **11 GiB
free**. This repeat did not reproduce the earlier trace gap; it does not prove
cleanup caused a fix. The original failed case and the negative time-filtered
query remain failed evidence. Labs were stopped with data retained afterward.

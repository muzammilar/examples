# Native whole-platform Grafana comparison

Select `export PLATFORM=grafana` and use the [parent five-command lifecycle](../../README.md).
This configuration component owns no separate cluster; the parent lab owns its
services, state, workload and reports. **Performance depth: 3.**

Native roles, within the same **8 CPU / 12 GiB** backend budget:

| Role | CPU | Memory |
|---|---:|---:|
| Prometheus 3.16.0 | 2 | 3 GiB |
| Loki 3.7.11 | 2 | 4 GiB |
| Tempo 3.1.1 | 2 | 3 GiB |
| Grafana 13.3.2 | 1.5 | 1.5 GiB |
| OTel Collector 0.166.0 | 0.5 | 512 MiB |

Publisher/reader add 1 CPU / 512 MiB; read-only measurement helpers add bounded
overhead. Native metadata/UI, storage, collector queues and coordination inside
these processes are included. All images are digest-pinned, no host ports are
published and the network is internal. Static admin credentials are lab-only;
there is no real cloud, account, S3 endpoint or user credential discovery.

## Deployment and query boundaries

The collector uses **fsynced persistent exporter queues**, two consumers per
signal and no volatile batch processor before those queues. The producer still
sends the common 1,000-point/log and 30-span batches. This changes its ACK boundary
relative to native volatile pre-export batching; do not call unequal contracts a
performance winner.

Each native writable path has an owned persistent volume. Prometheus uses its
native `/prometheus` path. Tempo uses `/var/tempo` for configured WAL/blocks **and**
its default live-store state. The first read-only startup caught the old `/data`
configuration attempting to write live-store shutdown state outside the volume;
that pre-input failure and logs are retained. No business input was reset.

The [rejected Loki query settings](default-query-window/) are preserved separately.
Historical events can be newly ingested and still reside in memory. Loki's
filesystem/TSDB-derived ingester/store lookback overrides the querier window.
Both are now explicitly **168h** to cover the seven-day retained/backfilled
corpus; this can increase ingester work on historical queries. The original
small ACKs became readable after this configuration change and retained restart,
without reingestion. A healthy service did not establish correct data visibility.

The small control/faults use fresh run IDs in the canonical healthy event-time
window. "Old" live reads mean previously published data, not an earlier event
timestamp. This avoids unrelated out-of-order metadata effects while the full
healthy corpus stays byte-identical across the four platforms.

Grafana's native metadata health and three provisioned datasource definitions are
verified. Independent data oracles query native Prometheus, Loki and Tempo APIs;
they do not qualify every Grafana browser workflow or dashboard. Trace canonical
fields preserve types, events and links; all OTLP flags/export behavior and
lossless round trips remain unqualified.

## Executed evidence and remaining cases

The original **10,000 metrics / 10,000 logs / 300 spans** small input now passes
exact native reconciliation. Initial/default-window failures remain failed
readbacks beside the recovered result. The [healthy full case](../../reports/d4ca1e15ea474a01bb6d42bfdb5dbd5c.json)
reconciled **1 million metrics, 1 million logs and 30,000 spans**. All 3,000 raw
batch hashes/boundaries/gzip sizes match the other three platforms.

Publication diagnostics: **42.642 backend CPU core-seconds**, sampled aggregate
memory **2,334.7 MiB mean / 2,752.3 MiB peak**, backend disk read/write counters
**1,126,400 / 2,180,767,744 bytes**. Owned volume allocation grew
**11,530,240 → 802,852,864 bytes**. HTTP batch-admission p50/p99 was
**1.559/4.126 ms metrics**, **2.997/5.864 ms logs**, **1.292/5.489 ms spans**.
Source protobuf gzip ratios were **23.047× / 17.027× / 5.122×** respectively.
These are single paced publication-window diagnostics, excluding later checker
queries/deferred work; they do not establish a capacity winner. Native component
compression counters and unavailable combined-codec/IOPS/latency measurements are
explicit in the [comparison](../../../docs/COMPARISON.md).

The [collector crash](../../reports/cbd52958cb634d479a6d1ce3a9ba386c.json) proved
exit 137 without OOM and recovered old/new point reads in **12.026 seconds**,
including the ten-second hold. All metric and log ACKs reconciled. Trace reads
were nonmonotonic: **6,693**, then **20,370** ACK spans were absent at successive
cuts. The final preserved-history audit found **all 947,000 metrics, 949,000 logs
and 28,410 spans**, without source replay/reset. The original strict case remains
**failed** for the availability gap, not rewritten as an all-pass run.

[Timeline](../../reports/GRAFANA_RECOVERY_TIMELINE.json) and native counters are
consistent with live-store/block-list handoff, not established permanent loss;
attribution and whether the collector crash caused it remain unisolated.
A [time-filtered ID lookup](../../reports/GRAFANA_TRACE_ROUTING.json) also missed
a known trace that the unfiltered lookup returned. Preserve that negative query
variant for a minimal follow-up; do not silently add time bounds as an optimization.

The older separate [three-signal lab](../../../../three-signal-incident/) returned
44,274 fewer previously verified log ACKs after a retained Loki restart. Physical
loss was not isolated; the new historical-query finding is a hypothesis to check
against that original history, not proof of recovery for it. No old state or
failed report was removed.

Backend/power/disk loss, independent restore, upgrades, HA, partitioning,
retention/reclamation and production security are unrun. No qualified capacity or
durability-equivalent performance winner is claimed. `make preserve-stop` retains
state; destructive teardown is unqualified and refuses to remove these volumes.


## Post-cleanup repeat — 2026-11-28

The original collector-fault history was reconciled after freeing Docker image
cache and restarting retained storage. All **947,000 metric / 949,000 log /
28,410 span ACKs** were present without replay. Its original availability verdict
remains failed; a later passing readback does not erase that observation.

A fresh [collector-fault repeat](../../reports/b4b4d51f0ac540089af9e35bea0fc63d.json)
uses a new run ID, identical source shape, the same resource limits and persistent
queues, and a held ten-second SIGKILL. The collector exited **137 without OOM**;
selected old/recent ACK reads resumed in **11.951 seconds**, including the hold.
All 3,000 planned batches were attempted. The first full-history audit found
**947,000 metrics, 949,000 logs and 28,410 spans**, with zero missing ACKs or
returned duplicates. Ambiguous/unacknowledged input is tracked separately.

The previously rejected time-filtered Tempo lookup still fails after cleanup:
unfiltered ID lookup returns the trace, while bounded v1 returns 404 and bounded
v2 an empty trace. This is separate from the unfiltered complete-history oracle.
The effective Tempo block-retention setting was read back as **336h (14 days)**;
Prometheus/Loki are configured for seven days. The backend contract description
was corrected; runtime settings were not changed or compared as equal-retention.
See the [post-cleanup comparison](../../../docs/COMPARISON.md#post-cleanup-retained-history-rechecks--2026-11-28)
and [recheck evidence](../../reports/POST_CLEANUP_RECHECK.json).


The complete retry **passed**, with no measurement errors; all three older
fixtures passed both before and after the fault. Disk-capacity snapshots stayed
above **11 GiB free** at every observed cut. This single repeat did not reproduce
the earlier visibility gap and does not establish disk cleanup as its fix.
Original failures and rejected query settings remain recorded.

Publication/fault-window diagnostics: **49.363 backend CPU core-seconds**,
aggregate sampled RAM **3,279.1 MiB mean / 3,659.4 MiB peak** (including workload
actors), and backend disk read/write counters **8,675,328 / 2,068,627,456 bytes**.
Accepted batch p50/p99: **1.537/4.244 ms metrics**, **2.742/5.501 ms logs** and
**1.191/5.268 ms spans**. Source gzip ratios: **23.021× / 17.029× / 5.120×**.
Owned-volume allocation was **118,018,048 → 177,176,576 bytes**, including retained
fixtures and background maintenance, not isolated fresh-data storage cost.
Retained caches/history and fault-time traffic differ from healthy trials; these
are diagnostics, not a throughput ranking or equal durable-commit latency.
[Native compression counters](../../reports/GRAFANA_POST_CLEANUP_COMPRESSION.json)
are cumulative across retained fixtures; the combined storage-codec ratio and
physical-device IOPS/latency remain unavailable. The lab was stopped with all
state preserved after the final audit.


## Bounded retained trace-routing reproducer

`make tempo-routing-probe PLATFORM=grafana CASE=<preserved-case-id> REQUEST=9000`
performs only **four read-only HTTP queries**, with no source replay/reset. Start
the retained native lab with `make docker-up PLATFORM=grafana`; preserve it with
`make preserve-stop PLATFORM=grafana`. The source case must already exist; this is
a retained-data reproducer, not a minimal independent fresh-ingestion fixture.
The original example's five lifecycle commands remain its primary entry points.

The [executed recheck](../../reports/TEMPO_ROUTING_RECHECK.json) used Tempo **3.1.1**
and trace **5d74bad6f56b6f6f62a2f400b0a00d11**, source request **9000**.
Both unfiltered **v1 and v2 returned all 3 spans** with matching identity/name/
parent/time projections. Bounds **1795865419–1795865639 epoch seconds** contain
those spans' actual start/end timestamps, yet bounded **v1 returned 404**, while
bounded **v2 returned HTTP 200 with 0 spans (25 bytes)**. The strict equivalence
probe exits nonzero and retains full responses. This backfilled fixture's filtered
and unfiltered lookups are not interchangeable; it does not isolate the underlying
block-index/query-routing cause or establish permanent loss. Original failures
remain recorded separately.

Controller elapsed times were **74–124 ms** including Docker exec/native wget,
not engine-only query latency. The single pre-query memory sample was
**1,820,225,536 B** across five roles; no observer sample matched the sub-second
query phase, so CPU utilization, query-phase memory peak and disk/network deltas
are **unavailable**, not zero. This is a correctness diagnostic, not a benchmark.
The lab was stopped with its historical data retained afterward.

The controller remains in the existing Python harness; application/oracle source
is unchanged. Upstream [trace-ID API semantics](https://grafana.com/docs/tempo/latest/api_docs/)
and [pinned frontend sharding source](https://github.com/grafana/tempo/blob/v3.1.1/modules/frontend/traceid_sharder.go)
were inspected. Store/live-store isolation and a tiny fresh-ingestion reproducer
remain unrun; this bounded follow-up does not claim their completion.

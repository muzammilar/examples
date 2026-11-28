# Native platform findings

OpenObserve OSS **1.2.0**, pinned native ARM64 image, one local SQLite/filesystem
node at **8 CPU / 12 GiB**. Workload builds/vets/tests in Docker. Healthy native readback and a failed buffered recovery were executed below.
No whole-platform benchmark winner is qualified.

The first setup failed before any workload publication: its root-password policy
requires uppercase/lowercase, a digit and a symbol. The initial container exited
1 without OOM. A corrected lab-only credential started on the **same volume**;
no data reset/reseed was needed. Read-only root filesystem, dropped capabilities
and explicit local Docker socket were verified before input.

The first driver control admitted **10,000 gauge points, 10,000 logs and 300 spans**.
Native schema/sample inspection is separate from full-body qualification. Input
case `0c4c2fd57dc54308b618415dbb06e22c` remains preserved with its original pending
status and source manifest; later independent readbacks qualified its supported
logical projection without altering that original status.

## Native trace projection is lossy

Observed native schemas/samples represent integer span/event attributes as strings.
Ordinary trace instrumentation scope and main-span trace state are absent. Events
and links are JSON strings; parent IDs, nanosecond start/end, microsecond duration,
status and selected correlation fields remain exposed. The pinned
[trace ingestion source](https://github.com/openobserve/openobserve/blob/v1.2.0/src/core/src/traces/mod.rs)
uses string-oriented attribute conversion, builds the stored Span projection and
hardcodes main-span flags to 1. A successful ingest/count therefore does **not**
qualify lossless OTLP trace replay/export. Alternate flags are unqualified, not
claimed measured corruption from this fixture whose flags are already 1.

This SQL projection differs from an API returning typed OTLP protobufs: declare
and verify its supported logical values while separately reporting lost types and
absent fields. Do not silently reconstruct absent scope/trace-state or describe
this native schema as a lossless copy. The [checked-in contract](../docker-compose/deploy/openobserve-contract.json)
records that boundary before the full corpus and query comparison.

The [log ingestion source](https://github.com/openobserve/openobserve/blob/v1.2.0/src/core/src/logs/otlp.rs)
retains log-attribute types and scope metadata; the
[metrics source](https://github.com/openobserve/openobserve/blob/v1.2.0/src/core/src/metrics/otlp.rs)
stores gauges as native points. The oracle compares exact body/value/correlation,
not counts alone. The native [search request](https://github.com/openobserve/openobserve/blob/v1.2.0/src/config/src/meta/search.rs)
exposes top-level `use_cache`; independent correctness queries set it false and
reject partial or result-cached responses. Physical file/page caching is a
separate question from stale query-result caching.

## Executed buffered reference and crash

The initial reader misinterpreted native link JSON casing/flattening and rejected
trace links. Its failed reports remain; correcting the reader against native
samples plus a wrong-ID regression check made the **same** small corpus pass
without replay/reset. This was an oracle defect, not a demonstrated backend link
failure. A full healthy case `b13c086902e3479b9403459c0372e702` then reconciled
**1,000,000 metric ACKs, 1,000,000 log ACKs and 30,000 span ACKs**, with zero
missing selected values or duplicate returned copies.

In crash case `7394da0773a04d169db860d23a517b68`, native ingress/storage/UI shared
one process. SIGKILL exited **137, not OOM**; both workload actors remained live
through a held ten-second outage. The 120-second old/new visibility gate failed.
Later ingestion succeeded, but its pending accepted trace anchor never appeared;
this is not evidence that the service was wholly unavailable for 120 seconds.

After fencing the partial run, the independent uncached audit found:

| Signal | ACK records | ACK records present | Missing | Ambiguous records absent at this cut |
|---|---:|---:|---:|---:|
| Metrics | 577,000 | 577,000 | 0 | 59,000 |
| Logs | 548,000 | 548,000 | 0 | 58,000 |
| Spans | 17,310 | 17,280 | **30** | 1,770 |

The missing spans belong to requests 90–99, one OTLP batch whose HTTP 200 completed
about **78 ms before the recorded process exit**. The older full healthy corpus
and small control still reconciled. No source replay, repair or reset occurred.
Physical WAL loss versus index/read-path omission is not fully isolated, and one
run does not establish a statistical loss bound.

The [pinned configuration source](https://github.com/openobserve/openobserve/blob/v1.2.0/src/config/src/config.rs)
defaults `ZO_WAL_FSYNC_DISABLED` to true. The pinned trace write path passes its
inverse to WAL writing. This is consistent with a buffered admission boundary,
but does not alone prove the observed omission's mechanism or a violated vendor
power-loss promise. It **fails this lab's ACK-survival gate**. Preserve its volume,
source, failed statuses and [curated evidence](../docker-compose/reports/7394da0773a04d169db860d23a517b68.json).
A separately named/owned synchronous-WAL reference sets that flag false; its
results cannot retroactively repair this original configuration.

## Separate synchronous-WAL reference

Service `openobserve-sync`, its own volume, explicitly
`ZO_WAL_FSYNC_DISABLED=false`; the buffered service was stopped with original data
retained. Effective environment, budgets, image and mounts were recorded before
input. Small control `394804bc0ac64c869a7f6eef819af923` and full healthy case
`bd209e76f1ee4eacb0cdfb16d8d1381c` passed the selected logical projection; the
latter reconciled **1,000,000 metrics, 1,000,000 logs and 30,000 spans**.

Crash case `f3b84be721604799933b2304d50bd49d` demonstrated exit 137 without OOM,
retained container/storage and continuously running publisher/reader. All-signal
old/new ACK visibility recovered **14.625 seconds after the kill**, including the
ten-second hold. Final uncached reconciliation found:

| Signal | ACK records | ACK records present | Missing | Ambiguous records absent at this cut |
|---|---:|---:|---:|---:|
| Metrics | 941,000 | 941,000 | 0 | 59,000 |
| Logs | 966,000 | 966,000 | 0 | 34,000 |
| Spans | 28,230 | 28,230 | 0 | 1,770 |

Older small/full fixtures also reconciled before and after the fault. No source
replay or reset occurred. This **single** bounded process-crash result supports
this configuration's measured ACK survival, not physical power-loss, permanent
disk loss, HA or a statistical durability guarantee. Native trace type/scope/state
limitations still apply. See [curated evidence](../docker-compose/reports/f3b84be721604799933b2304d50bd49d.json).


## Native SigNoz: healthy values pass, collector ACK survival fails

The [native SigNoz deployment](../docker-compose/deploy/signoz/) reconciled the
canonical million metrics, million logs and 30,000 spans. Its ten-second collector
crash failed the 120-second recovery gate; the final independent audit found
**3,000 metric, 9,000 log and 210 span ACKs missing**. All failed input/state is
retained. The metadata-cap and live disk-walk harness issues are separately
documented, with original failed and corrected audits preserved. No qualified
durability-equivalent performance ranking follows from these runs.


## Native Grafana: healthy values pass, trace availability fails then recovers

The [native profile](../docker-compose/deploy/grafana/) includes Prometheus,
Loki, Tempo, Grafana and a collector with fsynced persistent exporter queues,
within 8 CPU / 12 GiB. All 1,000,000 metrics, 1,000,000 logs and 30,000 spans
reconcile on the byte-identical healthy fixture. This ACK boundary differs from
native volatile batching in the ClickStack/SigNoz profiles.

The ten-second collector SIGKILL recovered selected old/new reads in 12.026 s.
Full-history trace audits nevertheless returned 6,693, then 20,370 fewer ACK
spans. A final audit recovered all 947,000 metrics, 949,000 logs and 28,410 spans
without input replay or reset. The strict original verdict stays failed. Native
counters and changing returned populations are consistent with live-store/block-
list handoff; the mechanism and causal role of the fault remain unisolated.
[Every audit cut](../docker-compose/reports/GRAFANA_RECOVERY_TIMELINE.json)
is preserved; checker completion time is not exact recovery latency.

The small historical control initially returned zero of 10,000 acknowledged
logs. Loki's filesystem/TSDB-derived ingester lookback overrode the querier
window. Explicitly setting both relevant windows recovered the same data after
a retained restart, without reingestion. Keep the [failed configuration](../docker-compose/deploy/grafana/default-query-window/)
beside the corrected profile. This establishes query invisibility, not physical
erasure; it does not resolve the older three-signal lab's 44,274 unreadable logs.
A separate [time-filtered Tempo lookup](../docker-compose/reports/GRAFANA_TRACE_ROUTING.json)
missed a known trace returned by the unfiltered lookup; attribution is unresolved.

[All four healthy fixtures](../docker-compose/reports/CANONICAL_FOUR_PLATFORMS.json)
match at every batch boundary and raw protobuf hash. The [comparison](COMPARISON.md)
reports CPU, memory, compression scope, storage, disk I/O bytes, admission and
query timing limitations. Unequal ACK/visibility contracts prevent an overall
performance winner. These are completed bounded observations, not HA or full
production qualification. All labs are stopped with evidence/state retained.


## Why ClickStack and the Grafana stack failed

### ClickStack: collector acceptance is not durable storage

In the tested **ClickStack/collector 2.47.0** path, telemetry can be acknowledged
while waiting in an in-memory batch, before export to ClickHouse. A SIGKILL can
remove that volatile state. Another collector provides a route for new traffic;
it does not replicate the killed collector's RAM. The supervisor's persistent
configuration/identity volume is not a telemetry WAL. See the
[pinned native configuration and ACK boundary](../docker-compose/deploy/clickstack/#native-data-and-acknowledgement-boundaries).

The [fresh multi-instance retry](../../clickstack-multi-instance/reports/699929e0ad4a4da9843cef065cda2d7d.json)
started with **12.75 GiB free** and still returned **5,000 fewer metric ACKs,
5,000 fewer log ACKs and 120 fewer span ACKs** after a 10.616-second collector
outage. Exact readback found no returned duplicates. The original single-node
omissions also persisted after cleanup and retained restart.

These observations fit loss at the collector's pre-export buffering/ACK boundary;
they do **not** demonstrate that ClickHouse lost synchronously committed data.
Disk cleanup did not eliminate the reproduced failure. A remedy must protect
records **before the source receives success**: adding a disk queue downstream
of an earlier volatile ACK is insufficient. A separately named durable-ingress
configuration and its crash/reconciliation test remain future work, not a proven
fix. Preserve the native failed configuration and results beside any replacement.

### Grafana stack: Tempo trace visibility, not an isolated UI failure

The tested stack uses **Grafana 13.3.2 / Tempo 3.1.1**. Its collector has fsynced
persistent exporter queues without a volatile batch processor before them. In
the original fault case, full readbacks temporarily omitted **6,693**, then
**20,370 acknowledged spans**. Every ACK eventually reappeared without replay or
reset; permanent trace loss was not established. The independent native Tempo API
showed the gap, so this is not an isolated Grafana UI/dashboard failure.

Empty exporter queues, native trace-created counts and changing readback
populations suggest a recent-trace/live-store to historical-block discovery
handoff. Tempo documents [how blocklist polling and query routing can create
visibility gaps](https://grafana.com/docs/tempo/latest/configuration/polling/).
That is a **working hypothesis**, not an isolated root cause for this monolithic
local deployment; the collector crash's causal role also remains unresolved.

The [fresh post-cleanup repeat](../docker-compose/reports/b4b4d51f0ac540089af9e35bea0fc63d.json)
**passed**: all **947,000 metric / 949,000 log / 28,410 span ACKs** and all three
older fixtures reconciled before/after the fault. Selected old/recent reads
recovered in **11.951 seconds**, including the ten-second outage. This repeat
did not reproduce the gap; it does not prove disk cleanup fixed its cause or
erase the original failed availability verdict.

A separate [time-filtered trace-ID lookup](../docker-compose/reports/GRAFANA_TRACE_ROUTING.json)
**still fails after cleanup/restart**: the unfiltered lookup returns the trace,
while bounded v1 returns 404 and bounded v2 returns an empty trace. Attribution
remains unresolved. A minimal reproducer must compare identical trace IDs and
bounds through both paths and observe live-store/block discovery before claiming
a configuration fix or upstream defect.

Loki's historical-query windows and Tempo's writable-storage mount were separate
lab configuration mistakes already corrected. They are not established causes
of the intermittent Tempo trace gap. [Post-cleanup evidence](../docker-compose/reports/POST_CLEANUP_RECHECK.json)
keeps these outcomes separate; no experiments were rerun for this notes update.


## Separate persistent-ingress ClickStack reference

The [native persistent-queue variant](../docker-compose/deploy/clickstack/persistent-queue/)
keeps the failed original configuration separate. Applied OpAMP configuration
moves batching behind fsynced exporter queues, with native schemas/transforms
retained. Healthy **1,000,000 metrics / 1,000,000 logs / 30,000 spans** reconcile;
the ten-second collector crash preserves all **946,000 metric / 946,000 log /
28,350 span ACKs**, with no missing ACKs or returned duplicates. Selected old/new
reads recover in **21.750 seconds** including the hold; prior fixtures reconcile.

This addresses the tested collector-process ACK-survival failure, not power-loss,
permanent queue-volume loss or exactly-once delivery. Measured healthy backend
write counters are **10,678,345,728 bytes** in this configuration, versus
**570,499,072 bytes** in the earlier native healthy publication. These one-off
counter windows/configurations do not isolate physical-device or queue-only
write amplification and are not a performance winner; the durable buffering cost
must remain visible alongside successful recovery. The separate [SigNoz persistent variant](../docker-compose/deploy/signoz/persistent-queue/)
also passed healthy full and collector-crash primary-signal checks: **948,000
metric / 949,000 log / 28,410 span ACKs present**, no returned duplicates or
measurement errors, with **21.694-second** selected old/recent visibility recovery.
Its healthy backend write counters were **13,423,579,136 bytes**; source and
resource evidence remain explicit. Neither reference establishes exactly-once,
physical power-loss or permanent-volume-loss safety.


## Bounded Kubernetes follow-up — 2026-11-28

[OpenObserve](../kubernetes/openobserve/) synchronous-WAL Helm deployment passed
its live retained-container crash: **995,000 metric / 992,000 log / 29,850 span ACKs**
all independently present, zero missing ACKs or duplicate returned copies. Native
readiness took **11.586 s**; unchanged Pod/PVC identities, retained-state reapply,
verified teardown and clean-recreation control were checked. Initial importer/
report-directory/sampler failures are disclosed separately in its README.

[Grafana stack](../kubernetes/grafana/) native StatefulSets passed the small control
and retained reapply. A collector SIGKILL recovered native readiness in **2.507 s**,
but its first full readback found only **25,440 / 29,850 acknowledged spans**;
all **995,000 metric and 995,000 log ACKs** were present. A second full read-only
audit completed **203.563 s later**, with every acknowledged span present without
replay or reset. The original visibility/availability verdict remains **failed**.
This establishes later convergence, not irreversible loss or an isolated Tempo
mechanism. Its stopped kind node, PVCs, source histories and both cuts are retained.
No performance winner or independent-host HA qualification follows from these runs.


ClickStack's [native Helm Kubernetes deployment](../kubernetes/clickstack/) also
passed: **995,000 metric / 996,000 log / 29,880 span ACKs** all independently present,
zero missing ACKs or duplicate returned copies, **3.639 s** to native readiness.
The same Pod/PVC identities survived the collector crash; retained reapply,
verified teardown and a fresh-cluster control passed. Pre-input subnet-ACL,
metadata bootstrap and Helm strategy failures are documented separately. Resource
and gzip measurements are diagnostic; native table-codec statistics were not
collected before that run's verified teardown and remain a measurement gap.


SigNoz's [native Helm Kubernetes deployment](../kubernetes/signoz/) passed a live
collector crash: all **994,000 metric / 994,000 log / 29,790 span ACKs** were present,
zero duplicates, **11.485 s** to native readiness. Retained reapply and the original
verified teardown passed. A separate fresh start failed: app SQL migration raced
native ClickHouse schema migration, a liveness restart left a stale metadata lock,
and after fenced lock repair a small control caught an OTLP-Service readiness gap
(**2/10** batches accepted per signal). All **2,000 / 2,000 / 60** ACK records survived;
**8,000 / 8,000 / 240** remained ambiguous/absent. The failed admission verdict and
node are preserved. Native migration-first bootstrap plus actual empty OTLP probes
passed a separate retained-state **10,000 / 10,000 / 300** diagnostic. The final
cold-start path is not yet qualified; none of these runs establishes full HA.


The [bounded retained Tempo recheck](../docker-compose/reports/TEMPO_ROUTING_RECHECK.json)
reproduces filtered/unfiltered non-equivalence on **3.1.1**: both unfiltered APIs
return the same **3 spans**, all inside the supplied **1795865419–1795865639 s**
range; bounded v1 returns **404**, bounded v2 **200 with 0 spans**. Four queries,
no application replay/reset; original failure retained. This does not establish
permanent loss or isolate live-store/block/query-routing responsibility. A separate
fresh minimal input and store/live-store isolation remain unrun.


The separate [original Loki history follow-up](../../three-signal-incident/docker-compose/reports/LOKI_RETAINED_RECHECK.json)
returned **993,000/1,000,000** log ACKs under native settings, then **all 1,000,000**
after explicit **168h query windows plus restart**. Metrics/spans stayed complete;
source hashes unchanged and no application replay/reset. Original **44,274-missing**
and new **7,000-missing** cuts remain failed. This is retained-data query visibility
recovery, not isolated one-setting causality or another-outage durability proof.

# Versioned delivery status on Kubernetes

Three Pinot 1.6.0 servers on three owned kind workers, using the upstream Helm
chart, Kafka input and a Docker-built Go producer/reader/verifier. The control,
worker-outage case and nine bounded benchmark trials passed exact readback.
Verified cleanup, a fresh five-command lifecycle and repeated completed cleanup also passed.

## Quick start

Requires local Docker, kind, Helm, curl and Python 3.13. The lifecycle installs a
checksum-verified matching kubectl into ignored `.build/bin/`; it does not replace
the host binary. Allow at least 20 GiB free Docker disk before initial image imports.

1. `make kind-up` — build the workload and create this example's cluster.
2. `make up` — install the pinned chart/dependencies and verify the control corpus.
3. `make test` — reconcile every completed source case through fresh exact queries.
4. `make down` — verify again and delete the example's release and namespace.
5. `make kind-down` — remove its cluster, owned node volumes and private kubeconfig.

Run steps separately. Repeating `make up` verifies retained input; it must not
replace an incomplete corpus. Failed cases block ordinary teardown and remain
available for diagnosis. Do not delete their journals to make a rerun pass.

## Architecture and files

Cluster `pinot-helm`, context **`kind-pinot-helm`**, private kubeconfig
`results/kubeconfig`. Every kubectl and Helm call includes that explicit context.
The three servers have required pod anti-affinity. Controller, broker, ZooKeeper,
single Kafka broker/controller and workload actors run on worker 1. This qualifies
neither Kafka nor control-plane HA. All kind workers still share one physical VM.

| Path | Responsibility |
|---|---|
| `delivery-workload/` | Tracked symlink to the Go Kafka/SQL application in `../delivery-status/delivery-workload` |
| `scripts/prepare.py` | Hard-link/copy source into ignored `.build/delivery-workload`, built independently by this example |
| `deploy/` | Native schema, FULL upsert table and Helm values |
| `config/` | Declared backend/client contract and immutable native image pins |
| `scripts/deployment.py`, `scripts/pods.py` | Own the chart, dependency and bounded workload Pods |
| `scripts/scenarios.py` | Healthy cases, exact verification and whole-worker fault |
| `scripts/measure.py`, `scripts/tools.py` | Symlinks to tracked stateless kubelet observation and local kubectl preparation tools; use this example's CWD and state |
| `scripts/curate.py`, `reports/` | Offline reduction and compact measured outcomes |
| `results/` | Ignored external journals, full operation evidence and retired witnesses |

The symlinks require no sibling lifecycle, generated files or running services.
The controller remains Python to reuse the existing lab's tooling; the application
uses Go, franz-go and standard HTTP/JSON libraries. No custom Java program is used.
No AWS configuration, credentials or public bucket is used.

The released chart is 1.0.0; its stale app-version metadata is overridden with
immutable **Pinot 1.6.0** images. ZooKeeper is 3.9.7 and Kafka is 4.3.2. Runtime
compatibility must be established by the tests, not inferred from chart metadata.

## Focused level-3 experiments

Run these between `make test` and `make down`:

- `make benchmark`: three repeats each of 1,000 entities/batch 1, 1,000/batch 128
  and 100,000/batch 128. Override `SMALL_ROWS`, `ROWS` and `REPEATS` in Make.
- `make failover`: pause one actual server-only worker for at least 45 seconds;
  keep a source producer and live reader active during the outage, verify the
  final ACK set while paused, resume the worker and require three assigned copies.
- `make test-production`: serial test → failover → test. It does not include the
  benchmark or qualify every production operation.
- `make report`: reduce preserved evidence, including failed cases.

Each entity emits versions **1, 3, 2, 3**, four Kafka events with identical duplicate
version-3 content. Batch 1 therefore means four events per producer call, not one
message. The producer has no inter-batch pause in these trials. Kafka ACK rate is
reported separately from Pinot catch-up; it is not synchronous indexed throughput.
The finite producer may finish before the worker returns, so recovery is not a
continuous-write-during-rejoin claim.

Fresh queries compare every field against the highest acknowledged source version.
Three native ONLINE/CONSUMING assignments establish recovered placement, not exact
readback from each individual replica. Query passes are first/repeated parameters
on an already queried backend, not physical cold reads.

Before/after cgroup counters, per-role allocated directories and kubelet samples
record CPU, memory and available disk/network measurements. Application cgroup
counters cover its lifetime; backend deltas also include catch-up and verification.
Directory sizes include all retained tables, archives and logs. Reference gzip
compressibility of the actual source is distinct from native segment compression.
Empty/unavailable device counters are not zero; device latency is not measured.

## Remaining scope

No cross-system performance winner is claimed. Permanent disk loss, metadata/Kafka quorum loss,
scaling, upgrades, independent restore, retention and matched competitor trials
remain future work. No soak, saturation sweep or level-5 campaign belongs here.

## Measured level-3 results

Pinot 1.6.0, Kubernetes 1.37.0, one ARM64 Docker VM with 11 CPUs and 24.4 GiB
memory. Three servers each have 1 CPU / 1,536 MiB limits and a 512 MiB Java heap;
producer and reader each have 1 CPU / 1 GiB. No other heavy lab/build ran during
the matrix. Previously completed tables remained present. All results are in the
[curated report](reports/QUALIFICATION.json); raw witnesses remain ignored.

| Entities / producer call size | Repeats | Kafka ACK events/s, median (min … max) |
|---|---:|---:|
| 1,000 / 1 entity = 4 events | 3 | 6,676 (6,477 … 7,652) |
| 1,000 / 128 entities = up to 512 events | 3 | 118,857 (109,568 … 127,070) |
| 100,000 / 128 entities = up to 512 events | 3 | 141,799 (115,488 … 153,708) |

These short, repeated diagnostics include producer connection setup, encoding and
witness overhead; they do not qualify sustained capacity or a five-minute stage-4
comparison. Every source case also passed exact latest-row reconciliation.
For the bulk trials, producer elapsed time was **2.602–3.464 s**; native batch p99
was **8.121–38.483 ms**. Subsequent reconciliation took **0.362–3.547 s** and is
reported separately from Kafka ACK throughput. These are batch latencies, not
individual-message latency inferred from reciprocal throughput.

The actual worker pause lasted at least **45.111 s** before return was requested.
**400,000 events** acknowledged, including **399,488** during the confirmed outage.
The live reader made **51 queries**, with **4 failures** and up to **48,311 lagging
entities**; exact 100,000-row readback passed while paused and after return.
Native placement recovered **123 segments × three assigned copies**. The finite
producer finished before rejoin; continuous source writes through rejoin remain
an explicit coverage gap, not a passing claim.

Bulk producers consumed **1.592–1.671 CPU-core-seconds**, with native lifetime
memory peaks **87.18–114.13 MiB**. The highest sampled server working set reached
**1.010 GiB**. Native role counters and sampled CPU/memory for all roles are
reported separately; sampled peaks can miss short-lived actors, so per-exit
application counters are retained too.

Across the complete bulk-case observation windows, Kafka wrote
**20,328,448–20,418,560 physical block-counter bytes** in **290–352 writes**
(**12.53–13.44 write IOPS** over the wider windows). Physical read deltas were
**0 bytes / 0 reads**, consistent with cached access, not proof of cold-storage
performance. Native device counters, network byte deltas/rates and observation
windows remain in the report. Empty application block-I/O counters are unavailable,
not zero. Device latency/queue depth were not measured.

The actual 400,000-event JSONL corpus was **152,749,444 bytes**, compressing to
**6,171,504–6,172,094 bytes** with reference gzip level 6, about **24.75×**.
That is source compressibility, not Pinot's codec. Final server data directories
allocated **70,224–70,668 KiB per replica** across all retained cases, including
old versions/indexes; controller archives, Kafka and ZooKeeper storage are separate.
No isolated native codec ratio was measured.

Startup first failed before input because digest-only imports lacked canonical
names and Kafka's controller endpoint was withheld until broker readiness. The
native `ctr --base-name` import and `publishNotReadyAddresses` fixes are retained;
failed logs are preserved. These were harness/bootstrap failures, not data loss
attributed to Pinot. The three-reviewer [code-review record](../../docs/example-plans/pinot-ozone-slatedb-review.md)
documents additional corrected oracle, resource and cleanup bugs.

Kind disables disk-pressure eviction in this local node configuration. Per-case
disk reserves therefore protect the shared VM; this is not a production kubelet
eviction-policy qualification. PVC requests are not independent physical disks.

See the independently tested [Compose lab](../delivery-status/) for existing
measurements and preserved failures. Upstream references:
[released chart](https://github.com/apache/pinot/tree/release-1.6.0/helm),
[upsert guidance](https://docs.pinot.apache.org/build-with-pinot/ingestion/upsert-dedup/upsert).

# Versioned delivery status on Kubernetes

Three Pinot 1.6.0 servers on three owned kind workers, using the upstream Helm
chart, Kafka input and a Docker-built Go producer/reader/verifier. The historical
Python controller completed the control, worker-outage case and nine bounded
benchmark trials with exact readback. Its results remain unchanged below.
The Rust controller passed three independent reviews, the native lifecycle and
the worker outage test. Historical measurements remain available below.

## Quick start

Requires local Docker, kind, Helm, curl and Rust/Cargo (the repository Nix
environment supplies the pinned compiler). The lifecycle installs a
checksum-verified matching kubectl into ignored `.build/bin/`; it does not replace
the host binary. Allow at least 20 GiB free Docker disk before initial image imports.

1. `make kind-up` — build the workload and create this example's cluster.
2. `make up` — install the pinned chart/dependencies and verify the control corpus.
3. `make test` — reconcile every completed source case through fresh exact queries.
4. `make down` — verify again and delete only the UID-bound example namespace.
5. `make kind-down` — remove its cluster, owned node volumes and private kubeconfig.

Run steps separately. Repeating `make up` verifies retained input; it must not
replace an incomplete corpus. Failed cases block ordinary teardown and remain
available for diagnosis. Do not delete their journals to make a rerun pass.

## Architecture and files

The native controller uses cluster `pinot-helm-<canonical-checkout-SHA-prefix>`, context **`kind-pinot-helm-<canonical-checkout-SHA-prefix>`**, and private kubeconfig `results/native-kubeconfig`. Every kubectl and Helm call includes that explicit context/configuration. The historical fixed-name `pinot-helm` generation remains separate; the new controller never adopts it.
The three servers have required pod anti-affinity. Controller, broker, ZooKeeper,
single Kafka broker/controller and workload actors run on worker 1. This qualifies
neither Kafka nor control-plane HA. All kind workers still share one physical VM.

| Path | Responsibility |
|---|---|
| `delivery-workload/` | Tracked symlink to the Go Kafka/SQL application in `../delivery-status/delivery-workload` |
| `deployment-controller/src/source.rs` | Guarded hard-link/copy materialization into ignored `.build/delivery-workload` |
| `deployment-controller/src/{cluster,deployment,tasks}.rs` | Own the local daemon, private cluster, chart/dependencies and UID-bound workload Pods |
| `deployment-controller/src/{oci_image,oci_image_tests}.rs` | Maintained OCI models, verified selected manifest/config chain and image-identity regressions |
| `deployment-controller/src/{image_alias,image_alias_tests}.rs` | Exact native manifest-alias verification, create-only local tagging and CRI readiness controls |
| `deployment-controller/src/{scenarios,history,resources}.rs` | Source trials, independent seven-field oracle, faults and scoped counters |
| `deployment-controller/src/{teardown,state,process}.rs` | Evidence-first cleanup, durable receipts/OS lock and bounded owned process groups |
| `deployment-controller/src/{report,native_report,report_tests}.rs` | Historical streaming replay and separate native diagnostic publication |
| `deploy/`, `config/` | Native schema/table/Helm values, backend contract and immutable image pins |
| `reports/QUALIFICATION.json` | Original compact historical measurements; never overwritten by new controller reporting |
| `reports/RUST_CONTROLLER_VALIDATION.json` | Native lifecycle and worker-outage measurements with retained evidence hashes |
| `results/` | Ignored source journals, native diagnostic reports and archived generations |

The shared Go workload uses bounded primary-key sweeps for live and final
readback. The million-key window plan and correctness guards passed offline
tests. Native reader diagnostics count sweeps and broker requests separately.
Live multi-page sweep cadence and Pinot performance at that size remain
unmeasured. See the
[workload README](../delivery-status/) for response limits and proof scope.
The tracked source link requires no sibling lifecycle, generated files or running
services. The original Python controller is available in Git at `492a0d5`. The
current entry points build and run the Rust controller against the local kind cluster.

`make check` runs small offline controller regressions and strict formatting/Clippy.
`make historical-replay` explicitly streams the ignored historical witnesses (about
1.2 GiB) and checks them against the original report. It fails when that raw corpus
is unavailable. `make report` writes only ignored `results/native-report.json`:
with any old raw footprint, strict complete historical replay is mandatory; on a
clean checkout, validated native generations reference the tracked old report by
path/SHA and explicitly mark its raw evidence unavailable/not replayed. Native
migration diagnostics never become new historical matrix members.

Interrupted bootstrap is deliberately fail-closed in ordinary `make kind-up`. If a bootstrap intent and the complete original owner receipt exist, `make finish-bootstrap` explicitly validates the exact original four nodes/volumes, root/daemon/private API identity, unchanged source and immutable workload image, no pending helpers, and absence of namespace/workload data. It may repeat digest-addressed image imports and verifies CRI configuration IDs on the original nodes before sealing a separate completion receipt and removing the intent. It never recreates nodes, adopts a namespace, reloads data or rewrites the original bootstrap/owner provenance. An unreceipted or partially identified bootstrap still requires manual diagnosis.
Interrupted Pod mutations retain launch tokens, UIDs and immutable image identities.
`make finish-tasks` collects completed owned Pods and exact-ID exited local inspection helpers, retaining separate reconciliation captures and the original unknown invocation outcome. It does not retry ambiguous writes, restart helpers or delete unknown/running tasks. A helper without a sealed ID, or one still in Docker's never-started `created` state, requires manual diagnosis; its default exit code zero is not execution success. Namespace and infrastructure
cleanup seal source proofs before deletion, preserve failed/ambiguous cases, and
archive native generations under `results/native-retired/`. Repeated completed
cleanup rechecks the archived source proof and daemon/root binding. Deliberately
detached OS sessions and a separate Docker daemon are outside process-group cleanup.


OCI import records distinguish Docker target IDs, selected platform manifests and configuration IDs. The [migration notes](docs/CONTROLLER_MIGRATION.md#oci-import-failure-docker-target-versus-configuration-identity) preserve the failed identity assumption and correction; the retained failed export remains unchanged.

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
- `make report`: publish the separate native diagnostic report, preserving the tracked historical result and all failed evidence.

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

## Rust controller validation

The 83 offline tests and three independent reviews covered the controller. The
live check ran a 10,000-entity control and a 100,000-entity server-worker pause.
The separate retained `make up` verified the existing data. The serial
`make test-production` passed. See the [native report](reports/RUST_CONTROLLER_VALIDATION.json)
for per-role counters, exit captures, latency measurements and source hashes.

| Case | Kafka events acknowledged | Live queries (OK / failed) | Exact latest rows | Recovered segment placement |
|---|---:|---:|---:|---:|
| Healthy | 40,000 | 39 / 0 | 10,000 | 15 × 3 assigned copies |
| Server worker paused | 400,000 | 62 / 3 | 100,000 | 123 × 3 assigned copies |

The worker stayed paused for at least **45.096 s**, during which Kafka acknowledged
**399,488 events** and the reader recorded **29 successful queries and 3 timeouts**.
The first full query during the outage also timed out after about 5 s. A retry
matched all 100,000 rows while the worker was still paused, and exact reconciliation
passed again after the worker returned. No acknowledged events were missing from
the source history, and no wrong latest-row results were observed. Kafka retained
the full source history while Pinot served the latest versions. The producer
finished before the worker returned.

Healthy batch ACK p50/p95/p99 was **1.878/9.512/309.781 ms**. During the fault
case it was **1.181/3.197/16.868 ms**, with up to 512 events per call. These are
diagnostics from different workloads that ran alongside independent agent work.
During the worker-pause case, Kafka used **5.889 core-seconds** over roughly 86 s,
and its data directory grew from **2,336 to 21,816 KiB**. Its block counters recorded
**21,082,112 bytes in 961 writes** and **0 measured block read bytes** for that window.
The highest sampled Pinot server working set was **896 MiB**. Four resource
samples failed while the worker was paused. Native compression and device latency
were not measured in this migration run.

## Historical measured level-3 results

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

## Controller migration measurement limits

The Rust port changes orchestration, ownership and offline evidence validation; it
is not an engine upgrade or a new performance comparison. Parent-run native
correctness/recovery validation remains pending. Host-controller CPU/memory and
setup-only database time series have not been measured for this port. Backend
kubelet gauges, per-role bracketed cgroup counters and Go process counters cover
only their recorded components/windows. Disk read/write bytes and I/O operations
remain per native major:minor device; stacked devices are never summed. Missing
fields, counter resets and changed epochs are unavailable, not zero. Compression
replay retains the original Go field order and gzip-6 measurements; any runtime
codec/library difference is reported separately rather than replacing old bytes.

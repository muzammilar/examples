# Kafka on Strimzi — live JBOD recovery

Three dedicated KRaft controllers and three brokers in an example-owned kind
cluster. A CMake C++ producer writes protobuf orders while an independent Rust
consumer checks bodies, partition ordering and offsets. External fsynced journals
retain attempts, delivery outcomes and reads through each failure and repair.

## Quick start

1. `make kind-up` — build/check the workload images and create the isolated kind cluster.
2. `make up` — install pinned Strimzi/Kafka and load the workload images.
3. `make test` — verify at least 1,000,000 acknowledged orders and all retained histories.
4. `make down` — replay retained ACK histories, then remove Kafka and the operator.
5. `make kind-down` — remove kind, its private kubeconfig and example-built images; archive witnesses/results.

Prerequisites: Docker, Make, kind, kubectl, Helm and Python 3.12+ for controllers.
The host order-history reporter uses CMake, a C++20 compiler, nlohmann JSON,
Boost headers, zlib and OpenSSL 3 from the repository's `nix develop` shell.
It also constructs workload Jobs and validates their owned Job/Pod UIDs and
executable specification before releasing the startup gate; Python retains
Kubernetes transport. `make check-controls` builds and tests that same native
entry point. Its offline replay matched 171 retained manifests; new API identity
and replacement controls use synthetic responses, with no fresh cluster run.
C++, protoc and Rust compile inside Docker. Every kubectl/Helm call names
`kind-kafka-strimzi-jbod`; Make exports `results/kubeconfig` before kind creation.
The default user context is untouched. Workload Pods run on the control plane;
one broker/controller pair runs on each of three workers. All share one host.

## Independent experiments

| Command | Operation |
|---|---|
| `make test COUNT=2000000` | Larger correctness run; default minimum is 1,000,000 ACKs |
| `make chaos-broker` | Discover a partition leader, SIGKILL its actual CRI container process, prove exit and native restart/ISR recovery |
| `make chaos-controller` | Discover the active KRaft leader, crash its process, verify replacement and restored quorum/replicas |
| `make chaos-disk` | Add a second log directory, move six replicas to one broker's volume 1, inject directory write denial, hold 30 seconds after native offline/ISR evidence, restore permissions and restart its container |
| `make test-production` | Run correctness, broker, controller and disk cases serially |
| `make benchmark` | Three fresh workload-process trials, 2,000,000 minimum ACKs/trial, offered live rate 50,000 records/s |
| `make verify-history` | Read back every retained history without generating new data |
| `make diagnose-history CASE_ID=<id>` | Inspect a failed history; diagnostic results are never strict passes |
| `make freeze-failed-history CASE_ID=<id>` | Record the unchanged failed physical state from two full scans; requires zero lost/corrupt/duplicated ACKs and terminated writers |
| `make status` / `make logs` / `make cli` | Inspect the owned lab |

`COUNT`, `LIVE_RATE` (default 1,000/s), `BURST_RATE` (default 0: unlimited), and
`DURATION_SECONDS` (default 1,800 s), and `DELIVERY_TIMEOUT_MS` (default 300,000 ms)
are Make variables. The producer bursts through
half the minimum dataset, then continues at the offered live rate during faults
and native repair. It never pauses for injection. After recovery the controller
requests completion; the producer continues until the minimum ACK count is met.
Individual cases have a four-times-minimum safety bound and bounded deadlines.
Benchmark knobs: `BENCHMARK_COUNT=2000000`, `BENCHMARK_RATE=50000`.

Each case creates a unique six-partition topic; it never resets earlier data.
RF=3, minimum ISR=2, `acks=all`, producer idempotence, unclean election disabled.
The producer journals intents before admission and records native delivery ACKs
with partition, full protobuf SHA-256 and a known or explicitly unknown offset.
A successful idempotent duplicate-sequence retry can have no usable offset;
require native persisted status, then bind its body to exactly one replayed
partition/offset. Known ACK offsets must match exactly. Delivery failures stay ambiguous;
a later visible body does not turn one into an ACK. Queue-admission retries and
native retry statistics are retained separately from application mutation retries.
The reader fsyncs its observations before committing explicit next offsets.

Both actors remain live through repair. Native checks require all three ISR
members, zero log-directory replica lag and the original topic/cluster identities.
A fresh Rust verifier replays every retained topic through fixed native end offsets,
checking every acknowledged body and physical position. Final committed consumer
offsets must equal native end offsets. Host reconciliation checks the complete live
reader journal too. Duplicate deliveries at the same offset differ from duplicate
logical IDs at different offsets; the latter fail.

The disk case then makes the repaired broker preferred leader for every retained
partition and replays their complete bodies through it. This proves service from
the repaired member; it does not independently decode every follower's disk bytes.

## Storage boundary and disk walkthrough

The lab uses ephemeral EmptyDir storage. Adding a JBOD volume recreates broker
Pods and loses their previous local volumes; surviving replicas rebuild them.
A container-process restart retains the Pod's volumes. These are different faults.
Strimzi recommends block storage for production; this lab does not establish
independent-host power-loss durability or production disk performance.

Volume 0 holds the KRaft metadata directory and remains untouched. Write denial
on volume 1 is an injected permission error, not physical device failure or EIO.
Small segments and a 5-second roll make Kafka create new files: chmod alone does
not revoke writes through already-open file descriptors. The test requires a fresh
native offline-directory error and ISR loss, not a grep of old logs. Permissions
are restored on failure without resetting data.

The separate Cruise Control walkthrough remains available after `make up`:

1. `make disk-add` — add volume 1 on all brokers.
2. `make disk-rebalance-plan` — inspect a `ProposalReady` intra-broker proposal.
3. `make disk-approve` — approve and wait for completion.
4. `make disk-remove-plan` — inspect removal of volume 1.
5. `make disk-approve` — move replicas off it.
6. `make disk-remove-finish` — remove the now-empty directory from the pool.

Do not remove a disk while it owns replicas. Run the automated disk-fault case
from either its initial one-volume topology or its own retained two-volume state.
`disk-remove-finish` requires the actual `remove-disks` plan and native proof that
all added directories contain zero partitions; an unrelated Ready plan is refused.

## Measurement boundaries

Raw journals, phase markers, native membership/log-directory snapshots, manifests,
controller source snapshots and results live under ignored `results/`. Failed
histories remain failed, even when a later replay proves their bodies survived.
Teardown requires a fresh replay before removing storage and preserves evidence.
A deliberately frozen failed history stays labelled FAILED: later tests require
its full per-partition physical checksums, offsets and counts to remain identical.
This checks retention of the known failed state; it does not turn that original
experiment into a passing idempotence test or permit ACK loss/corruption.

Rates include fsynced witness and validation costs. Write latency covers admission
through delivery callback, including native retries. Message-poll latency may
serve prefetched data; producer-created-to-reader-observed latency is separate.
Periodic ListOffsets calls measure a read RPC, not a body read. Success and error
latencies/counts are separate, with 1-microsecond histogram buckets. Fault workloads
are rate-limited observations, not capacity benchmarks.

The benchmark uses fresh applications against a retained warm Kafka cluster, not
three fresh engines or cold caches. CRI samples target five-second cadence and
retain cumulative all-thread cgroup CPU plus RSS/charged/working-set memory.
Sample maxima are not guaranteed peaks; work after the last sample can be missed.
Native CLI observers, Kubernetes and witness overhead must be disclosed with results.

## Verified production cases

2026-11-19: Apple M4 Pro (14 host cores, 48 GiB RAM), Docker Linux aarch64
(11 CPUs, 24.42 GiB RAM). One serial `make test-production COUNT=1000000`
aggregate passed with `DELIVERY_TIMEOUT_MS=300000`: **4,004,096 ACKs**, zero
ambiguous deliveries, missing/corrupt ACK bodies or duplicated acknowledged orders.
Each case wrote 68,960,570 B of protobuf payload (65.77 MiB). Every retained
history was checked; the known failed history below remained explicitly failed.

| Case | ACKs | Unknown ACK offsets | Write callback p50 / p99 ms | Message observation p50 / p99 ms | Watermark / message-poll errors |
|---|---:|---:|---:|---:|---:|
| Correctness | 1,001,024 | 0 | 11.290 / 889.477 | 3745.356 / 7851.063 | 0 / 0 |
| Broker crash | 1,001,024 | 2 | 11.471 / 796.043 | 3270.616 / 6799.318 | 6 / 2 |
| Controller crash | 1,001,024 | 0 | 11.392 / 854.365 | 3567.183 / 7417.096 | 0 / 0 |
| Disk write denial + restart | 1,001,024 | 6 | 11.519 / 11950.524 | 2864.029 / 12411.340 | 2 / 0 |

These percentiles cover each complete workload, including bursts and client
backlog; message observation is creation-to-decoding, not a fetch-RPC benchmark.
The configured live upper bound was 1,000 records/s between bursts. Actual rates,
counts and latency histograms for each phase/partition remain in `measurements.json`.
Native retries are included; application mutation retries were zero.

| Fault | Container restart → Ready | Injection → observed native repair |
|---|---:|---:|
| Broker crash | 23.5 s | 30.4 s |
| Controller crash | 23.4 s | 29.7 s |
| Disk write denial | 42.5 s after the recovery SIGKILL | 98.7 s from initial write denial |

Disk-offline detection took 12.0 s; the test deliberately held the fault for
30 s after confirmation. Repair times include polling and controller work.
The repaired broker became preferred leader for every retained partition at
121.4 s after injection; fresh full-body replays then read through that member.
Kubernetes identity polls run at 1 s; a native health observation includes three
serial JVM tools (about 6–7 s). Election and replica catch-up were not timed
separately. One current host/VM clock probe bounded offset to -6.0…45.8 ms;
sub-millisecond completion-after-marker values are not outage measurements.

### Failed short-deadline experiment: preserved, not passed

With the same Kafka/SDK versions and a 10,000 ms delivery deadline, the disk test
failed logical uniqueness during its offline hold. After native recovery:

| Observation | Count |
|---|---:|
| Attempts / recorded ACKs | 587,040 / 574,474 |
| Ambiguous delivery outcomes | 12,566 |
| Unique visible ambiguous orders | 8,365 |
| Extra physical copies among ambiguous orders | 10,427 |
| Lost / corrupt / duplicated acknowledged orders | 0 / 0 / 0 |
| Total physical records | 593,266 |

A native Java consumer independently confirmed the same 69-byte order at offsets
94,403 and 94,734 in partition 3 (SHA-256
`b042571f3024bb1b81cea90b3d8386be4790e4a9aab2a54933ce803ec549b63c`).
Its producer outcome was `Local: Message timed out`, not an ACK. Native statistics
record producer-epoch churn. All 593,266 binary records were exported and checked
against durable intents and the Rust reader's per-partition fingerprints.

The original test remains **FAILED**. Two independent complete scans froze its
observed state; later operations require those exact bytes/offsets/counts to remain
unchanged, alongside complete ACK reconciliation. No records were removed or
replayed to repair the result. The five-minute variant above passed once on the retained two-directory topology;
it did not repeat the first run's preceding pool rollout. This is an observed
configuration/state difference, not an isolated upstream root cause or a universal
idempotence guarantee. The example defaults to the larger delivery
budget recommended by librdkafka. Applications still need stable IDs and explicit
reconciliation of timed-out sends.

Three earlier harness failures are also retained: final consumer commit returned
`NoOffset`; resource reporting assumed stopped CRI entries had CPU counters; an
old ACK check rejected legitimate unknown offsets after idempotent retries. Each
was corrected and requalified; their original failed reports remain unchanged.

## Benchmark

`make benchmark` passed three fresh workload-process trials against the same
retained warm Kafka cluster. Each requested at least 2,000,000 ACKs, with a
configured live upper bound of 50,000 records/s between bursts. This measures the
C++/Kafka/Rust path with protobuf validation and durable witnesses; it is neither
a Kafka saturation test nor a comparison with another product. No cold-cache or
alternative batching sweep was run. Native batching uses `linger.ms=5` and LZ4.

| Trial | ACKs / attempts | Payload B | Admission → final ACK s | ACKs/s | Payload MiB/s | Callback p50 / p99 ms | Message observation p50 / p99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2,001,024 / 2,001,024 | 138,960,570 | 60.149 | 33,267.58 | 2.203 | 10.832 / 1248.716 | 5437.332 / 12518.893 |
| 2 | 2,002,048 / 2,002,048 | 139,032,250 | 60.006 | 33,364.39 | 2.210 | 10.877 / 705.332 | 5890.495 / 12647.985 |
| 3 | 2,001,024 / 2,001,024 | 138,960,570 | 59.997 | 33,352.06 | 2.209 | 10.866 / 720.255 | 5860.597 / 12310.233 |

Median of the three trial summaries: **33,352.06 ACKs/s**,
**2.209 MiB/s**, callback p99 **720.255 ms**.
These are not pooled percentiles. Each trial has at least 2,001,024 successful
write/message samples. All 6,004,096 ACKs were reconciled, with zero ambiguous
deliveries, lost/corrupt bodies or duplicate logical records in those trials.
Application mutation retries were zero; queue-admission retries were 52, 5 and 0.
Native retries remain separately recorded in native statistics.

The throughput clock runs from order 0's first admission attempt to the final
delivery callback. It includes subsequent serialization, SDK queuing and witness
work, but excludes initial cluster creation, the first batch's preparation,
final witness close and historical replay. Message observation includes producer
queuing and reader backlog. It is not a network-fetch latency measurement.

| Trial | Observed producer CPU core-s | Producer / reader sampled max RSS MiB | Verifier sampled max RSS MiB | CRI-pod CPU core-s, including historical verification |
|---|---:|---:|---:|---:|
| 1 | 23.653 | 81.83 / 388.80 | 754.02 | 206.797 |
| 2 | 22.499 | 81.36 / 410.39 | 849.09 | 218.547 |
| 3 | 23.434 | 77.60 / 395.82 | 843.32 | 216.246 |

Five-second CRI sampling produced 204, 224 and 232 node samples. CPU uses cumulative
cgroup core-nanoseconds across all threads; short-lived work/final unsampled tails
can be missed. RSS values are sampled maxima, not guaranteed peaks. Charged
memory/working-set samples are retained separately. Whole-case CPU includes
Kubernetes containers, JVM observers and increasing historical readback, so it is
not a fixed-size producer-only cost comparison. Host controllers, node runtimes/kubelets, Docker VM
kernel overhead and cluster installation costs are excluded.

Budget: three broker + three controller CPU limits of 1 each, 1,536 MiB each;
Cruise Control 1 CPU / 1,536 MiB; cluster operator 1 CPU / 384 MiB. Topic/user
operator containers had no individual limits and shared the VM budget. Producer
1 CPU / 512 MiB, reader 1 CPU / 1 GiB, and one serial verifier at 2 CPUs /
2 GiB for two-million-message plans (1 GiB for million-message histories).
All roles share the 11-CPU / 24.42-GiB Docker VM and its virtual disk; there are
no dedicated IOPS/network caps. This is a client/witness workload result on one
host, not evidence of production disk capacity or independent-host durability.

The input is four non-null protobuf fields: order ID, customer ID, signed integer
amount and creation time. There are 10 customer IDs and one unique Kafka key per
order, uniform customer rotation, sequential order numbers scoped by a captured
random run UUID, and live timestamps. Full inputs are identified by per-order
payload hashes in the durable intent journal; no fixed random corpus is implied.
Producer witness artifact SHA-256 checksums:

- Trial 1, `49cb69b1a51a4129848479c996d8e09a`: `1d6138be136fab3401f5727a13a12a9253163f6e4bc035f9ca2acbcc1db3dda7`.
- Trial 2, `d7833c50cbe44a999b8e96671657cc0f`: `060311399cc69ad61c155dd07468ca6bfe7be1762904e5c5cd4d975a44f31900`.
- Trial 3, `8e76e6f7c2a344b9afb5b96df1e9f079`: `bf15eaecd9f6441a8e99f6439d46e0100a5c9a30589b88cf9430bf5bfd153028`.

## Historical runs

On 2026-11-14, `make chaos-broker COUNT=1000000` deleted broker pod `kafka-brokers-3` after the live producer had enqueued about 410,000 records. The producer completed and the Rust consumer validated 1,000,000 unique orders with an amount sum of 3,499,500,000 cents. `make chaos-disk COUNT=1000000` injected a write-permission failure on broker 3's volume 1 while producing; Kafka reported a failed log directory, the producer completed, the broker recovered after the directory was restored and its pod restarted, and the Rust consumer validated all 1,000,000 unique orders with the same amount sum. These counts verify correctness and recovery, not throughput. The disk fault is a filesystem permission error, not a physical-device failure. A separate earlier 100-order disk walkthrough added volume 1 to brokers 3–5, completed 9 intra-broker movements for the rebalance proposal and 189 movements for the remove-disks proposal, then returned all 3 brokers to one volume; Cruise Control reported 0 MB to move in both plans. Those disk-movement figures are not measurements from the million-order runs.


These historical tests used the earlier one-shot consumer and do not establish
continuous read availability, preserved cross-case witnesses or the new barriers.

## Setup and remaining limits

| Component | Version / budget |
|---|---|
| kind | `kindest/node:v1.34.0`, one control plane + three workers |
| Strimzi / Kafka | `1.3.1` / `4.3.2` |
| Kafka processes | 3 controllers + 3 brokers, each CPU limit 1, memory 1,536 MiB, JVM heap 512 MiB |
| Cruise Control | CPU limit 1, memory 1,536 MiB; operator/entity services add costs |
| Producer | C++20/CMake/protobuf; source-checksummed librdkafka `2.12.1`; CPU 1, memory 512 MiB |
| Reader / verifier | Rust `1.91`, rdkafka `0.39.0`, native `2.12.1`, prost `0.14.1`; CPU 1 / 2; reader 1 GiB, verifier 1 GiB for million-message plans or 2 GiB above that |

The synthetic orders have unique run/order IDs, 10 customer IDs (Kafka keys are
unique order IDs), integer amounts
1,000–5,999 cents, and creation timestamps. No corpus or string-heavy workload is
implied. Report actual serialized input bytes per case, not Kafka persisted size.
No TLS/SASL is configured; use only this isolated development cluster.

Scaling horizontally/vertically, operator outage/drift/invalid CRs, rolling
maintenance, worker restart, PDB/drain, partitions/quorum loss, upgrades, bounded
pressure, persistent-PVC replacement, whole-stack cold reopen and independent
backup restore remain unrun in this backfill. The core aggregate does not qualify the full operator matrix.
Redpanda comparison, batching/linger sweeps and saturation/soak measurements also
remain unrun. Full teardown archived and hash-verified 1,535 files under
`results/archives/45ac3389ca4f4b4bb9822a096685bf3d/`. The private cluster/kubeconfig
were removed, and 23 unrelated Docker volumes were preserved.

## Archived evidence recheck — 2026-11-21

The [committed result summary](reports/VERIFIED_RESULTS.json) preserves the core recovery
numbers, three diagnostic benchmark trials and original case verdicts. On
2026-11-21, all **1,535 archived file hashes** matched again and **11 controller
tests** passed. These were offline/host checks, not new live fault experiments.
At the user's request, bulky archived message journals are being removed after
publication; reports and proof summaries remain. Hashes alone cannot replay deleted
journals. The extended unrun cases above remain unqualified.

## Layout

- `producer/`, `consumer/`: application source, dependency locks/builds and Dockerfiles.
- `cluster.py`: private cluster ownership and workload Job admission.
- `control.py`, `report.py`, `resources.py`: serial operations, reconciliation and measurements.
- `manifests/`: pinned KafkaNodePools/Kafka and Cruise Control plans; the controller creates each case's topic.
- `scripts/`: native log-directory reassignment helper for manual inspection.

## Sources

- [Strimzi 1.3.1 deployment/storage guidance](https://strimzi.io/docs/operators/1.3.1/deploying).
- [Pinned Kafka reconciliation source](https://github.com/strimzi/strimzi-kafka-operator/blob/1.3.1/cluster-operator/src/main/java/io/strimzi/operator/cluster/operator/assembly/KafkaReconciler.java).
- [Kafka 4.3 native operations](https://kafka.apache.org/43/operations/basic-kafka-operations/), [4.3.2 ReplicaManager log-directory failure handling](https://github.com/apache/kafka/blob/4.3.2/core/src/main/scala/kafka/server/ReplicaManager.scala).
- [librdkafka 2.12.1 guarantees/source](https://github.com/confluentinc/librdkafka/blob/v2.12.1/INTRODUCTION.md).
- [Rust consumer 0.39.0 commit/offset contracts](https://github.com/fede1024/rust-rdkafka/blob/v0.39.0/src/consumer/mod.rs).

- [Pinned idempotent duplicate-sequence handling: successful delivery with invalid offset/timestamp](https://github.com/confluentinc/librdkafka/blob/v2.12.1/src/rdkafka_request.c).

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Change broker/controller counts and CPU/memory through supported Strimzi APIs; verify ISR, reassignment and retained histories in both directions.
- [ ] Test operator outage/reconciliation, rolling maintenance, worker restart and safe drain/PDB behavior.
- [ ] Exercise peer partitions, controller/broker quorum loss, supported upgrades and bounded pressure.
- [ ] Replace a safely fenced persistent PVC/device and verify rebuilt replicas; keep this distinct from the existing directory/process recovery.
- [ ] Isolate the short-deadline duplicate/ambiguous-copy finding and test independent restore without changing its failed verdict.

## File organization

- [`scripts/`](scripts/): lifecycle, fault and report controllers.
- [`tests/`](tests/): offline controller tests.
- [`reports/`](reports/): compact tracked result summaries.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.

## Native history reconciliation

[order-history-report](order-history-report/README.md) is a C++20 port of the
complete host journal reconciliation, with explicit same-log and replicated-log
offset rules. Strimzi's controller checks the native build before the workload,
records the source and binary identities, and uses same-log reconciliation.
`make check-controls` runs the C++ controls and Python controller tests offline.
The native reporter exactly reproduced the saved same-log result from the
Connect source journal, including **1,001,024 acknowledged orders** and zero
observed ACK loss. This reporter check used retained journals. A fresh Strimzi
cluster and live chaos run were not started for the language migration.

The same C++ reporter now parses native topic and log-directory responses and
checks JBOD recovery before disk removal or teardown. It requires three
controllers and three brokers spread by role across the lab's three workers,
one healthy copy of each owned partition per broker and a caught-up controller
quorum. Archived replay matched 65 native snapshots (64 healthy and one
unhealthy) and their topic descriptions with unchanged inputs. The shared
MirrorMaker evaluator also matched all 30 retained topology verdicts and 138
CLI parser results. Live topology and fault validation for this port remains
unrun.

Disk-fault planning and qualification also use the source-bound C++ reporter.
It chooses partition zero's broker and checks the selected volume-1 log
directory, metadata on volume 0, all six moved replicas, native offline/ISR
evidence, and the complete repaired-broker election roster. The controller
still runs Kafka and permission changes and saves the original replies.
Offline replay matched both saved move requests, the **72-partition** repair
request, **eight** movement observations and **three** offline observations.
The properties and `find` text were reconstructed from their saved receipts.
The completed and failed cases and all **28** captured input hashes remain
intact. No live fault ran for this port.

### Native physical capture checker

`make capture-failed-history CASE_ID=<failed-case>` builds the source-bound C++
checker before the controller runs. Collection, compression and lifecycle remain
in Python. The checker validates binary framing, every sequential native offset,
full payload SHA-256 against the durable producer intent journal, and the frozen
per-partition physical digest. Its preflight freezes the parsed intent map; later
partitions must use the same map. Raw evidence remains on any validation failure.
New manifests include checker source/binary hashes and the intent-map digest.

Offline migration replay matched all six retained compressed partitions of the
original failed case: 593,266 physical records and 87,517,418 uncompressed bytes.
The old producer intent journal is absent, so this proves physical framing/count/
digest parity only. The explicit native `--physical-replay` diagnostic mode labels
that missing contract and preserves the failed disposition; normal capture has
no intent-validation bypass. Synthetic controls exercise the full intent contract,
wrong bodies, gaps, truncated frames, changed intents and unsafe paths. No fresh
capture or live recovery was run for this migration.

The same C++ reporter now verifies the failed-history baseline before a
diagnostic replay can release the teardown gate. It checks the case and topic,
complete six-partition offsets and digests, and exact integer ACK counters.
All 12 saved diagnostics matched the original state with 14 input hashes
unchanged. The case still records 574,474 ACKs and 10,427 duplicate logical
records and remains failed. A fresh kind replay and teardown remain unrun.

### Teardown archive checks

`make kind-down` checks the owned image IDs and references and inventories
the witness and production evidence before deleting kind. It checks the moved
tree against the original inventory before publishing checksums. A linked
destination, missing receipt or changed archive blocks publication. Both
teardown commands also require the same regular, unlinked private kubeconfig
before inspecting the cluster and before deleting its resources.

Offline replay matched **1,505 of 1,535** archived file hashes and the two
recorded workload image IDs. **30** producer/reader gzip journals are absent
from the retained archive, which prevents a complete archive recheck. The
original checksum manifest and four failure records stayed unchanged. Image
inspections and runtime absence checks were projected for the tests.

### Native process and progress admission

The source-bound C++ checker verifies the selected running CRI process, an
exact cgroup match, the old container's exit, and one restart on the same Pod
UID and worker. It checks that the five survivors retain their process
identities. The controller sends SIGKILL by full containerd task ID, which
avoids targeting a recycled host PID. During live traffic, both independent
actors must report fresh samples and increase their respective ACK and
verified-read counts. [containerd 2.1.4 task kill](https://github.com/containerd/containerd/blob/v2.1.4/cmd/ctr/commands/tasks/kill.go)

Offline replay matched **7** crash identity transitions, **9** CRI observations
and **31** progress windows. All **65** retained files were unchanged, including
four original failure records. The original proc cgroup text and host poll
timestamps were unavailable, so those replay inputs were reconstructed. No
fresh kind fault ran for this migration.

## Native kind ownership admission

The same local history reporter now checks the exact four-node kind ownership
roster, immutable Docker IDs, node names/roles, running state, pinned loopback API
endpoint, kube-system UID and external witness marker. It also decides retained
versus fresh kind admission and checks an existing namespace's owner label.
Python retains Docker/kind/kubectl transport, namespace creation and the original
fixed context. Endpoint admission still precedes the namespace API request; the
control plane is inspected again before validating that endpoint.

The previous owner loop trusted whichever nodes were present in `owner.json`:
an empty or control-plane-only roster could pass without inspecting any worker.
The native guard requires all four fixed names with distinct full Docker IDs,
and rejects those incomplete records before running tools. A missing/stale
reporter also refuses before direct `kind_up` creates state or calls kind. Make
builds/checks it before kind-up's image prerequisite and every direct ownership
route, including kind-down. After this preflight, the retained-cluster path still
checks ownership and returns without recreating the cluster or changing witnesses.
Make pins the cluster, namespace, kubeconfig, kubectl/Helm wiring and Python
ownership wrappers to the physical checkout (`pwd -P`). Command-line variable
overrides, including `CURDIR`, cannot redirect a recipe after ownership admission.

Qualification here is offline. The archived owner record is genuine; Docker
inspection, kube-system, endpoint and marker responses used to replay its
admission are explicitly projected from it because original runtime responses
were not retained. These controls establish guard behavior, not a fresh cluster,
transport or daemon-isolation qualification. `make check-controls` exercises the
actual Python bridge with bounded fake tools, including the retained setup path,
partial rosters, replacement/role changes and independent namespace/marker drift.
The shared reporter source inventory remains unchanged, so the linked MirrorMaker
and Connect examples continue to use the same canonical source in their own
normal builds. No histories or archived verdicts are reset by this migration.

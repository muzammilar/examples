# Kafka Connect — PostgreSQL customer enrichment

A local three-broker Kafka cluster, a two-worker distributed Kafka Connect cluster, PostgreSQL, and a Go enrichment processor. The C++ producer emits protobuf orders to `orders`; Debezium PostgreSQL source connector publishes the customer table's snapshot and changes to a compacted topic; the Go processor joins each order with that Kafka-backed customer state and writes an enriched protobuf to `orders.enriched`; the Rust consumer validates the output.

Kafka Connect connector plugins implement JVM APIs, so a Go program cannot run as a connector or Single Message Transform inside a Connect worker. This example uses the supported Java Debezium plugin for PostgreSQL CDC and keeps application logic in Go with `franz-go`. The Go join is fed by PostgreSQL CDC rather than issuing one database query per order, avoiding an N+1 lookup path and making database changes visible as a Kafka stream.

## Quick start

1. `make docker-up` — start Kafka, PostgreSQL, and the Connect workers.
2. `make up` — create topics, register Debezium, and wait for the Go processor.
3. `make test` — run the witnessed baseline with at least 2,000,000 protobuf orders and replay every acknowledged source/enriched body, key and partition (`COUNT=1000000` selects one million).
4. `make down` — reconcile retained histories, then stop and remove the Go processor while keeping infrastructure and data.
5. `make docker-down` — reconcile again, stop the stack, and remove its owned volumes and built workload images; preserve external evidence.

Use Docker with Compose, Make and Python 3.11+. The application C++, Go, Rust
and `protoc` toolchains run in Docker. The host history reporter uses CMake,
a C++20 compiler, nlohmann JSON, zlib, liblz4, Boost headers and OpenSSL 3 from
`nix develop`.

Use `make status`, `make logs`, and `make cli` for inspection and database access. `make demo` reruns the producer/consumer flow without rebuilding the infrastructure.

`make up` also works directly. It prepares infrastructure, builds the C++/Rust
witness workloads and Go processor, and configures topics/CDC. `make demo` is an
alias for `make test`. The recovery harness accepts **1–2 million** minimum orders
and **10,000 customers**; completed delivery batches may slightly exceed `COUNT`.
The older simple producer/consumer remain available as Compose `apps` services.

The lifecycle saves its owner and chosen loopback ports in ignored `results/`.
Override ports on the first `make docker-up`, for example `CONNECT_PORT=18083
PROCESSOR_PORT=18080`; later commands reuse those saved ports. Reapplying `make up`
preserves the current processor topics, group and transaction identity. Run repeat
setup as a separate Make invocation. `make cli` opens an interactive PostgreSQL
session using the saved configuration.

One lock serializes lifecycle and experiment commands. An unqualified failed
history blocks destructive cleanup until separately diagnosed/reconciled. Teardown
saves stopped-process inspection, checks for clean exits, and removes anonymous
volumes only after a healthy runtime listing proves no container references them.
The next setup archives a closed fixture under `results/archives/<owner>/`, keeping
its failed verdicts and evidence separate from the fresh fixture. It refuses to
adopt an unowned existing project or start over remaining owned storage.
The cleanup checks supplement [Compose's documented `down` behavior](https://docs.docker.com/reference/cli/docker/compose/down/)
and its [v5.1.4 removal implementation](https://github.com/docker/compose/blob/v5.1.4/pkg/compose/down.go),
which can report an in-use resource as a warning rather than a failed command.

## Operational commands

| Command | Scope |
|---|---|
| `make test-production` | Serial baseline, broker, active Connect worker, processor and PostgreSQL crash cases; each replays current/prior ACK histories |
| `make chaos-broker` / `make chaos-connect` | One native role-aware crash and recovery case |
| `make chaos-processor` / `make chaos-postgres` | One application/CDC dependency crash and recovery case |
| `make benchmark` | Three fresh minimum-count diagnostic cases; not a sustained capacity benchmark |
| `make verify-history` | Read-only strict source/output replay and SQL witness reconciliation |
| `make reconcile-prior CASE_ID=<id>` | Separate data reconciliation for an interrupted case; keeps its failed verdict |
| `make workload-images` | Explicitly rebuild local workload images; normal `up` reuses matching source/image receipts |

All load cases use `COUNT=2000000` by default, allowing **1–2 million** minimum
orders. Keep operational cases serial. Extended partition/disk/quorum/scaling,
pressure, upgrade and independent restore cases are not implemented by these targets.

## Persistent mount observations

Phase snapshots keep Docker capture in `enrichment_metrics.storage_snapshot` and
use the existing source-bound `retained-history` C++ health checker for admission.
The case's pinned native binary is passed at both snapshot call sites. Ten serial
pre-inspections are planned in one native call; running roles with volume mounts
are measured serially using `docker exec` with the full immutable container ID.
Only IDs, the three Compose ownership labels, `StartedAt`/`Running`, and mounts
are sent to the checker; container environment variables are excluded. Each
measurement is followed by inspection of that same ID, then one native fold
checks the complete captured cohort. These extra sampled inspections and helper
calls add controller overhead; no new timing or performance claim is made.

The fold requires the same container ID, `StartedAt`, running state and complete
mount inventory before and after `du -sk`. It refuses duplicate destinations or
output paths, foreign/missing paths, malformed/negative counts and uint64 byte
overflow. Counts remain exact unsigned KiB multiplied by 1024. Stopped containers
remain unavailable, with no du call; roles without persistent volumes are omitted.
This is sampled allocated mount usage, not host capacity or a transient peak.
The resource recorder and its CPU/memory collection are unchanged.

Offline replay matched all 55 retained snapshots exactly (495 role observations,
including four stopped/unavailable observations), preserving every saved raw hash.
The saved byte allocations and timestamps are genuine; du stdout and full Docker
ownership/incarnation before/after envelopes are explicitly projected because the
archives did not retain them. Offline controls exercise altered IDs, restarts,
mounts, output rosters and stale native pins. These tests do not qualify a live
Docker run or change any prior successful or failed case verdict.

## What it demonstrates

- Kafka Connect distributed mode with shared, replicated config, offset, and status topics.
- Debezium's PostgreSQL source connector, which snapshots the customer table and then streams committed inserts, updates, and deletes using PostgreSQL logical decoding (`pgoutput`).
- A compacted customer topic keyed by customer ID, used as the Go processor's restartable lookup state.
- `franz-go` consumer-group transactions: output records and consumed order offsets commit atomically to Kafka. The PostgreSQL source is read-only from the application's perspective; no external database side effect participates in that Kafka transaction.
- Protobuf as the application event contract between C++, Go, and Rust. The Connect CDC topic uses Debezium's JSON envelope and is decoded by the Go processor.

The Compose setup is local development infrastructure. Kafka has three brokers and three KRaft controllers, but it has no TLS or SASL and is not a production security configuration. The demo binds host access to loopback and keeps services on a private Compose network.

## Verified run

On 2026-11-14, the default `make test` built the C++ producer and Rust consumer images, sent 2,000,000 protobuf orders, and validated 2,000,000 unique enriched protobuf orders. PostgreSQL contained 10,000 customer rows; the Go processor log confirmed it loaded all 10,000 from the Debezium CDC topic before processing orders. These counts verify the end-to-end join and republish path; they are not throughput measurements. Set `COUNT` to change the message count and `CUSTOMER_COUNT` to change the PostgreSQL seed size and matching application configuration.

## CDC fix and native qualification — 2026-11-20

The original processor stopped polling customer changes after loading its seed.
A SQL-acknowledged update was visible in the CDC topic, but a later enriched order
still used the old name after **7.291 s**. The failed observation is retained.
The processor now keeps CDC consumption active, safely clones protobuf lookup
values, bounds transactions to 5,000 input records, preserves input partition IDs,
and exposes `/status` with CDC positions and committed-order counters. Input and
output topics must have matching partition counts (six in this example).

The pinned Debezium image has a mixed environment interface: internal topic RF
settings require `CONNECT_CONFIG_STORAGE_REPLICATION_FACTOR`,
`CONNECT_OFFSET_STORAGE_REPLICATION_FACTOR` and
`CONNECT_STATUS_STORAGE_REPLICATION_FACTOR`; advertised identity uses
`ADVERTISED_HOST_NAME`, and flush timing uses `OFFSET_FLUSH_INTERVAL_MS`.
The old RF variables were ignored and actual internal topics had **one replica**.
Existing replicas were expanded natively without resetting state; both generated
worker configurations and actual RF3/ISR3/zero-lag state were checked. New setups
request RF3 from creation. The configurable 10-second rebalance grace is a local
lab setting; it does not weaken replication or durability.

The [independent witness baseline](docs/RECOVERY_TEST_STATUS.md)
verified **2,004,096 ACKs / 10,000 customers**, every source/enriched order body,
key and partition, and **zero acknowledged loss/corruption**. Serialized input:
**144,964,788 bytes**; enriched output: **228,691,806 bytes**. Callback p50/p99:
**18.874/835.920 ms**; enriched creation-to-observation p50/p99:
**12,410.462/34,828.717 ms** (2,004,096 successful observations each).
Those include SDK/witness queues and reader backlog. The mixed rate-limited/final
burst ACK window was **22,921.20 ACK/s**, not a capacity benchmark. Resource
sampling counted **448.620 CPU core-seconds** across the observed experiment,
including native inspection and full verification. Largest sampled individual-container charged/anonymous memory was **1,153,605,632 / 881,565,696 bytes** (the replay verifier); these are sample maxima, not process peak RSS or a simultaneous stack peak. Three benchmark trials have
not run at that pause. Docker builds passed Go vet and race tests; the baseline also used C++
CTest and eight Rust observer tests. Tested HTTP ports were 18083/18080.

At the 2026-11-20 pause, the broker experiment was **stopped during final replay**
and the other fault cases and benchmark trials were unrun. The follow-up below
closes those core cases. Extended disk, partition, scaling, pressure, upgrade and
restore cases remain unrun.

## Recovery and diagnostic trials — 2026-11-21

[Committed results](reports/VERIFIED_RESULTS.json) retain counts, latency distributions,
phase markers, resource/storage measurements, image/source hashes and original
failed verdicts. The existing ten service containers and volumes were resumed;
no failed dataset was reset. Every new case kept independent writers/readers and
SQL probes live through the operation and native repair, then replayed every
current and earlier acknowledged order body, key and partition on both topics.

| Fresh fault case | Source ACKs | Callback p50 / p99 ms | Enriched creation-to-observation p50 / p99 ms | ACK loss / corruption |
|---|---:|---:|---:|---:|
| Broker SIGKILL; repaired broker promoted to lead all 12 input/output partitions | 2,009,216 | 41.828 / 1271.923 | 28856.776 / 39775.313 | 0 / 0 |
| Active Connect worker SIGKILL; surviving worker takes over CDC task | 2,001,024 | 27.791 / 704.158 | 9402.412 / 20396.451 | 0 / 0 |
| Go processor SIGKILL; retained transactional group resumes | 2,004,096 | 49.916 / 699.223 | 9977.676 / 24362.953 | 0 / 0 |
| PostgreSQL SIGKILL; cached enrichment continues and CDC catches up | 2,006,144 | 60.520 / 654.242 | 8298.486 / 21753.101 | 0 / 0 |

The original interrupted broker case separately reconciled **2,001,024 ACKs** on
both paths; its original verdict remains failed/interrupted. Including that
history, the earlier baseline and the three trials below, the final replay covers
**18,038,912 ACKs across nine data histories**, with zero acknowledged loss or
corruption. The RF1 setup failure remains failed and has zero order records. The
known one-record stale-CDC negative control is preserved separately and excluded
from this passing cohort. All **1,161 acknowledged SQL probe operations** reconcile;
ambiguous outcomes remain distinct from ACKs in the JSON reports.

### Three healthy minimum-count trials

Measured on **Apple M4 Pro / 48 GiB host RAM**, Docker Desktop **29.5.3**, native
aarch64 Linux **6.12.76-linuxkit**, **11 vCPUs / 24.42 GiB VM RAM**. Six Kafka
processes each have **1 CPU / 1,536 MiB**, two Connect workers each **1 CPU / 1 GiB**,
PostgreSQL **1 CPU / 512 MiB**, Go **1 CPU / 256 MiB**, producer **1 CPU / 512 MiB**,
each independent reader **1 CPU / 1 GiB**, and each replay verifier **2 CPUs / 2 GiB**.
This is one shared host, not independent machines or a capacity comparison.
Images were prebuilt; Docker builds and the initial retained-cluster restart are
outside these trial windows. Each trial includes Go cache rebuild/setup. Witness
producer/readers use librdkafka **2.12.1**; the Go processor uses franz-go **1.22.3**.

Each trial uses a fresh Go process/topic/group, six partitions, RF3/min-ISR2 and
**10,000 customers**. Source orders contain unique run/order IDs, customer IDs,
integer amounts and creation timestamps; output adds the cached customer fields.
Trials 1–2 contain **144,815,284 input / 228,456,286 output protobuf bytes** each;
trial 3 contains **145,338,548 / 229,280,608 bytes**. UUIDs/timestamps differ; the
generation pattern and client budgets are unchanged. In-flight drain can exceed
the two-million minimum, so actual ACK counts are reported.

| Trial | ACKs | First intent → last ACK / last enriched observation s | ACK / pipeline records/s | Callback mean / p50 / p99 ms | Enriched p50 / p99 ms |
|---|---:|---:|---:|---:|---:|
| 1 | 2,002,048 | 37.746 / 56.789 | 53040.49 / 35253.99 | 88.141 / 56.293 / 698.295 | 13267.920 / 26535.850 |
| 2 | 2,002,048 | 38.810 / 57.881 | 51586.12 / 34589.33 | 100.927 / 69.574 / 774.035 | 14796.749 / 32073.589 |
| 3 | 2,009,216 | 39.243 / 59.766 | 51199.91 / 33617.91 | 98.660 / 65.603 / 758.630 | 16606.815 / 27064.930 |

Median ACK rate: **51,586.12 records/s** (range **51,199.91–53,040.49 records/s**,
IQR **920.29 records/s**).
Median pipeline observation rate: **34,589.33 records/s** (range
**33,617.91–35,253.99 records/s**, IQR **818.04 records/s**). IQR uses inclusive
linear interpolation across three trial rates. JSON includes mean/p50/p95/p99/p99.9
and sample counts. Callback timing includes SDK queues/retries; observation latency
includes encoding, processing, buffering and fsynced reader journals. These are
different timing boundaries, not language performance comparisons.

| Trial | Observed container / host-controller CPU core-s | Largest sampled individual-container charged memory MiB | Persistent allocated storage before → last sample MiB | Cgroup block read / write MiB | Source / enriched record-section compression ratio |
|---|---:|---:|---:|---:|---:|
| 1 | 505.555 / 84.247 | 1376.379 | 2231.609 → 2575.809 | 0.004 / 370.512 | 5.764 / 4.772 |
| 2 | 474.086 / 86.022 | 1500.543 | 2576.129 → 2919.996 | 0.016 / 370.312 | 5.775 / 4.771 |
| 3 | 513.361 / 87.354 | 1535.895 | 2920.348 → 3265.441 | 0.117 / 373.914 | 5.773 / 4.774 |

Resource costs cover the **whole experiment**, including native inspection and
growing historical replay work; the request/pipeline windows above are shorter.
Raw samples target five-second cadence. JSON separates roles, CPU utilization
(one core = 100%), memory sample means/maxima and read/write byte rates. Memory
is cgroup charged usage, not heap, peak RSS or a simultaneous whole-stack peak.
Host CPU excludes child CLI processes, which are recorded separately; VM/daemon
overhead is excluded. Disk snapshots cover all owned persistent volumes, retained
topics/replicas, WAL and metadata; phase samples can miss transient peaks.

Compression was measured **after** the trials from every source/output partition
on one in-sync replica after native repair: CRC32C-verified Kafka magic-2 batches, decoded with pinned
LZ4/CRC libraries using the [documented record format](https://kafka.apache.org/43/implementation/message-format/)
and [Kafka 4.3.2 source](https://github.com/apache/kafka/blob/4.3.2/clients/src/main/java/org/apache/kafka/common/record/internal/DefaultRecordBatch.java).
Ratios are uncompressed/compressed record-section bytes for the same stored data;
batch headers, indexes and RF3 overhead are separate. Physical output had **19
additional data records** in the processor-crash case and **45** in the original
interrupted broker case; they were not visible to strict read-committed replay.
Physical counts therefore do not establish duplicate committed processing. The
inspector does not independently classify individual transaction outcomes.

These are short pipeline diagnostics: no discarded 60-second warmup, sustained
five-minute measurement or controlled cold-cache state. The customer cache is
loaded before orders; replaying older data does not prove cold reads. Runtime
block I/O accounting does not provide cache-hit rates; this API exposed no IOPS,
I/O latency or queue depth. Customer display fields stay fixed during traffic
while CDC probe versions change; no temporal-join/linearizability claim is made.
Partitions/quorum loss, disk replacement, scaling, upgrades, pressure, independent
restore, batch/skew/cold-read matrices and competing-system comparisons remain
unrun. Eight host controller tests pass; the compression inspector also rejected
corrupted-CRC and truncated native segments.

The local witness harness produced these results. Its subsequent lifecycle
qualification is recorded below; the individual core cases do not establish the
extended production-test matrix. After publishing the original results, cleanup removed **129 owned containers / 25 owned
volumes**, with **nine unrelated containers / ten unrelated volumes unchanged**.
All example-built image tags are gone. Compose left **six unused anonymous Connect
volumes**; the initial teardown post-check failed. A separate scoped cleanup used
the saved mount identities and healthy empty-reference listings to remove exactly
those six volumes. The original failed teardown log remains preserved.

At the user's request, **145 large journal/log-copy paths** were deleted after
publication, reclaiming **5.48 GiB allocated**. That cleanup left **60.3 MiB** from this cohort:
reports, SQL journals, metric samples, failure records and proof summaries remain.
Hashes cannot replay deleted raw events, and native topics/volumes no longer exist.
New full reproduction uses a fresh dataset; the original control survives under
`results/archives/757176bf1c4b4340aa567867c271f156/` as local evidence rather than a
live Kafka topic.

## Recovery-harness lifecycle — 2026-11-21

The final corrected revision also passed **all five commands serially without
retries on empty owned infrastructure**, using `make test COUNT=1000000`:
**1,001,024 ACK orders**, zero acknowledged loss/corruption, followed by verified
application removal and complete owned-resource cleanup. This was an independent
fixture; the larger retained-state qualification below was not reused as its data.

[Lifecycle results](reports/LIFECYCLE_RESULTS.json) record a fresh **2,001,024-ACK** baseline
with **10,000 customers / 104 SQL probe ACKs**, zero acknowledged loss/corruption,
and retained-state replay after setup, application removal/recreation and native
service stop/start. Corrected repeated setup retained all **10 service IDs/start
times**. Application recreation restored the exact topics, consumer group and
transaction identity while leaving the other **nine services unchanged**.

The prototype exposed four failed checks: an unnecessary rebuild replaced the Go
container, removed application configuration fell back to demo defaults, and two
shutdown checks rejected normal JVM SIGTERM exits or expected an obsolete broker
message. These attempts remain failed evidence. The final checks use source/image
hash receipts, saved processor configuration and current-incarnation native
shutdown logs. **23 controller tests pass**. No failed data was reset. Final
teardown removed **25 owned volumes**, all owned containers/networks and built
image tags, preserving **nine foreign containers / ten foreign volumes**.
The role-specific shutdown checks follow Kafka 4.3.2's
[broker](https://github.com/apache/kafka/blob/4.3.2/core/src/main/scala/kafka/server/BrokerServer.scala),
[controller](https://github.com/apache/kafka/blob/4.3.2/core/src/main/scala/kafka/server/ControllerServer.scala)
and [Raft server](https://github.com/apache/kafka/blob/4.3.2/core/src/main/scala/kafka/server/KafkaRaftServer.scala)
paths; exit 143 alone is insufficient.

The C++ shutdown gate verifies the same container ID, start time and restart
count before accepting an exact role-specific completion line. It uses the
Docker log timestamp to reject markers older than the inspected process. A
fresh inspection after log capture must agree with the saved terminal state.
`make check-controls` exercises failed exits, replacement, stale markers,
malformed log records and partial lines. Offline replay matched 24 saved
shutdown decisions across 38 unchanged artifacts. Older logs lack Docker's
outer timestamps, so the timestamped adapter checks use explicit projections.
The earlier obsolete-marker failure is preserved. A fresh Compose teardown
with this gate remains unrun.

During the baseline and its original verification, observed container CPU deltas
totaled **326.816 core-seconds**. The largest sampled individual-container charged
memory was **1,169,002,496 bytes** (Rust verifier); this is not a simultaneous stack
peak. Owned allocated storage snapshots grew from **95,592,448** to
**466,477,056 bytes**. Exposed block counters covered **12/16 container incarnations**:
observed reads/writes were **6,037,504 / 390,254,592 bytes**; missing counters are
unknown, and IOPS/I/O latency/queue depth were unavailable. These resource counters
exclude later lifecycle replays, image builds and teardown.

CRC-verified copies of all twelve source/output partitions contained exactly
**2,001,024 data records per side**. Source LZ4 record sections occupied
**45,502,053 bytes** from **255,192,651 uncompressed bytes**; output occupied
**71,348,613 bytes** from **339,223,142 bytes**, excluding headers/control records,
indexes and RF3 overhead. Callback p50/p99 was **13.409/796.807 ms**; enriched
creation-to-observation p50/p99 was **8,839.286/23,853.897 ms**, including buffering
and reader backlog. This mixed live/final-burst correctness run is not a capacity
benchmark. Lifecycle maintenance ran with writers stopped: retained readback
establishes persistence, not uninterrupted availability. The earlier crash tests
used live independent workloads.

## Setup

| Service | Image / version | Host port | Role |
|---|---|---:|---|
| Kafka brokers and controllers | `apache/kafka:4.3.2` | `29092`, `39092`, `49092` (override with `KAFKA_BROKER_n_PORT`) | Three brokers and a three-node KRaft controller quorum |
| Kafka Connect | `quay.io/debezium/connect:3.7.1.Final` | `8083` (override with `CONNECT_PORT`) | Two distributed workers with Debezium PostgreSQL plugin |
| PostgreSQL | `postgres:18.7` | `55432` (override with `POSTGRES_PORT`) | Logical replication source database |
| Go processor | Go `1.27.4`, `franz-go 1.22.3` | `8080` (override with `PROCESSOR_PORT`) | CDC cache, transactional order enrichment, readiness endpoint |
| C++ producer / Rust consumer | CMake / Cargo; built from local Dockerfiles | — | Protobuf application clients; started by `make demo` |

The Go service rebuilds its in-memory lookup from the compacted CDC topic at startup and continues applying changes after readiness. Restarting it rebuilds the cache before processing orders. Readiness marks the configured seed population, not a transactionally consistent PostgreSQL snapshot. Joins use the latest customer value observed by this process; freshness is asynchronous. Cached joins can continue during source outages. The default 10,000-row seed exercises a larger in-memory lookup set; it does not implement a general-purpose persistent state store or handle schema evolution. PostgreSQL credentials are demo-only values in Compose and are not suitable for a shared or production environment.

## Layout

| Path | Purpose |
|---|---|
| `docker-compose.yml` | Kafka, Connect workers, PostgreSQL, and application images |
| `postgres/init.sh`, `postgres/init.sql` | Logical-replication role, schema, and configurable customer seed (10,000 by default) |
| `connectors/postgres-customers.json` | Debezium PostgreSQL connector configuration |
| `proto/order.proto` | Shared order, customer, and enriched-order protobuf contract |
| `producer/`, `processor/`, `consumer/` | C++, Go, and Rust applications |
| `orders-producer`, `enrichment-observer/`, `scripts/order_report.py` | Tracked source links for the C++ witness producer and Rust/Python observation helpers |
| `order-history-report/`, `scripts/order_history.py` | Tracked source links for the native journal reporter and its Python adapter, built into this example's ignored `.build/` |

`make check-controls` builds and runs the native reporter controls before the
Python checks. The source and enriched reports share the independent C++
reconciliation, with destination offsets allowed for enriched records. The
existing Python Postgres probes and wire-byte accounting use the same journal
helpers. Offline replay reproduced every field in the saved source and enriched
reports, each with **1,001,024 acknowledged orders and zero observed ACK loss**.
Fresh Compose fault validation remains pending for this port.
| `prepare_workload.py`, `.build/enrichment/` | Materialize linked source as regular hard links/copies for local Docker builds; `.build/` is ignored and regenerated |
| `enrichment_lifecycle.py`, `enrichment_control.py`, `enrichment_probes.py`, `enrichment_metrics.py` | Example-owned lifecycle, fault controller, durable SQL probes and resource recorder |

## Links

- [Apache Kafka 4.3 Connect user guide](https://kafka.apache.org/43/kafka-connect/user-guide/)
- [Apache Kafka 4.3 connector development guide](https://kafka.apache.org/43/kafka-connect/connector-development-guide/)
- [Debezium 3.7 PostgreSQL connector guide](https://debezium.io/documentation/reference/3.7/connectors/postgresql.html)
- [Debezium 3.7.1 PostgreSQL connector source](https://github.com/debezium/debezium/blob/3.7.1.Final/debezium-connector-postgres/src/main/java/io/debezium/connector/postgresql/PostgresConnector.java)
- [Debezium 3.7.1 release notes and tested Kafka compatibility](https://debezium.io/releases/3.7/release-notes)
- [Kafka 4.3.2 JVM connector API source](https://github.com/apache/kafka/blob/4.3.2/connect/api/src/main/java/org/apache/kafka/connect/connector/Connector.java)
- [franz-go 1.22.3 transaction guide](https://github.com/twmb/franz-go/blob/v1.22.3/docs/transactions.md)
- [franz-go 1.22.3 `GroupTransactSession` source](https://github.com/twmb/franz-go/blob/v1.22.3/pkg/kgo/txn.go)
- [librdkafka 2.0.2 C++ API](https://github.com/confluentinc/librdkafka/blob/v2.0.2/INTRODUCTION.md)
- [Protocol Buffers language guide](https://protobuf.dev/programming-guides/proto3/)
- [protobuf-go 1.36.12 runtime source](https://github.com/protocolbuffers/protobuf-go/tree/v1.36.12)
- [rust-rdkafka documentation](https://docs.rs/rdkafka/0.39.0/rdkafka/)
- [rust-rdkafka 0.39.0 source](https://github.com/fede1024/rust-rdkafka/tree/v0.39.0)

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Exercise network partitions/quorum loss across Kafka, Connect, the Go enricher and PostgreSQL dependencies.
- [ ] Test permanent broker/database volume loss, supported scaling, bounded pressure and rolling upgrades.
- [ ] Restore Kafka/PostgreSQL state independently and reconcile input/output bodies, customer versions and consumer offsets.
- [ ] Extend ambiguous-commit/idempotent-replay checks without reclassifying stale-CDC or interrupted-broker failures as successes.

## File organization

- [`scripts/`](scripts/): lifecycle, fault and report controllers.
- [`tests/`](tests/): offline controller tests.
- [`docs/`](docs/): detailed procedures and limitations.
- [`reports/`](reports/): compact tracked result summaries.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.

### Offline Docker resource replay

`make check-controls` builds and tests the C++20 reporter. Run the local binary
with `--docker-resources <gzip-path>` to replay one saved cgroup stream. The build
uses Boost 1.87+ headers, nlohmann JSON, zlib and OpenSSL 3. Set `CMAKE_PREFIX_PATH` for
nonstandard dependency prefixes.

All 12 saved streams and 9,070 samples matched the Python reducer, including
missing timestamps, memory and block I/O. Counters are grouped by container and
start time. A role change, a decreasing counter within an epoch or a repeated
sample timestamp rejects the report. Each experiment pins the reporter identity
before collection. The original reports retain their recorded results.

## Retained-history evidence gate

The project-local C++20 `retained-history/` tool adjudicates the setup-only failure,
interrupted-history receipt and PostgreSQL probe-history gates. SQL queries, Kafka
offset reads, live probe actors, receipt publication and lifecycle locking remain
in their Python controllers. `make check-retained-history` builds the tool and runs
its offline controls; it requires CMake 3.25+, nlohmann JSON 3.12+, OpenSSL 3, zlib
and Python 3.11+. Normal `check-controls`, `down`, `docker-down` and `verify-history`
build it before the gate. Direct script callers must build it first.

Setup adoption requires an unchanged failed original, matching owner, no started
order journals and current zero offsets for all six partitions of both topics.
An interrupted receipt keeps the original failed verdict, hashes the original
failure/experiment and both verification files, and binds each proof to its own
case, topic and source/enriched offset policy. Both paths must retain the same ACK
count and exact observed ACK count with zero loss/corruption. Strict diagnostic
flags and the receipt's embedded proof must agree with the hashed report. Passing
this gate permits existing lifecycle reconciliation; it never upgrades a failed
experiment to a passing operational case.

SQL reduction reads all retained writer/reader journals for the selected owner.
It preserves acknowledged writes, explicit ambiguous outcomes and applied/absent
ambiguities separately, rejects missing/corrupt ACKs and unwitnessed database
operations, and summarizes only the selected case's phase timings. A pending
intent may have an unknown outcome. Duplicate intents/outcomes, wrong numeric
types, corrupt/truncated gzip members and malformed receipt paths fail closed.
All parsed receipt and compressed-journal bytes are SHA-bound and rechecked before
return. Limits are 4 MiB of captured facts, 32 MiB per evidence file, 1 MiB per
journal record, 2 million SQL records and 10,000 retained cases; larger histories
require separate qualification rather than silent truncation.

The nine explicit native production/build inputs carry one compiled source SHA
across every translation unit. The adapter checks source and binary identity across each
validation, and normal experiments pin the helper binary through final SQL
reconciliation. New experiment inventories record the actual `scripts/*.py`
paths plus native source/binary identities. Existing archived metadata, including
older empty controller-source rosters, stays unchanged: replay verifies its sealed
data/failure receipts and does not qualify those missing historical source facts.

Offline migration evidence replayed the archived RF1 setup failure and the
interrupted broker receipt, preserving both failed verdicts and all nine pinned
receipt/failure/verification hashes. Twelve retained SQL journal pairs reproduced
all 116 saved phase-summary groups. The operation-table snapshots for these replay
checks were explicitly simulated ACK-complete references; the database snapshots
were not saved. Independent fixtures exercise both applied and absent ambiguous
writes, missing/wrong ACKs and different/missing/changed receipts. No Docker, live
SQL/Kafka query, new recovery trial or benchmark ran for this migration. Existing
curated results remain unchanged.

## Native readiness policy

The C++20 readiness check verifies the eight base topics, six contiguous
partitions per observed workload topic, RF3/ISR3 on brokers 4–6, a leader among
controllers 1–3 and each broker's expected log inventory. Python collects facts
and runs the staged outage checks, CDC wait and lifecycle operations. The normal
setup checks both native builds before changing infrastructure. Run
`make check-native-health` for offline controls covering duplicate fields and
voters, malformed CDC facts, pending replication and outage short-circuits.

The offline replay matched **41 saved readiness snapshots** and **8,473 partition
observations**. These snapshots contain parsed partition and log facts and raw
quorum output. The replay reconstructed liveness and partition/log CLI inputs.
Existing interrupted verdicts and the 12 retained SQL phase reductions were
preserved, with simulated database responses for SQL reconciliation. Docker
Compose configuration validation passed. A fresh workload, recovery run and
benchmark remain unrun.

## Native lifecycle resource custody

The same local C++ tool now selects checkout-owned containers, checks named,
labelled and recorded resource absence, records mounted volumes, rejects foreign
references before volume removal, admits unused workload images, and verifies
foreign container state and volume metadata after cleanup. Docker collection and
mutation, archive movement and receipt publication remain Python. The adapter
sends only the policy's labels, identities, mount names and running flag; complete
foreign metadata is compared through deterministic SHA-256 digests. It does not
send environment, health-log, volume-option or unrelated label values.

`make docker-up`, `make up`, `make down`, `make docker-down` and `make workload-images`
build and validate the source-bound tool before changing state. Direct lifecycle
entry points refuse missing/stale tooling first. Read-only logs and CLI retain
their existing paths. Cleanup still tolerates already absent recorded
volumes. Workload image removal rechecks the tag's exact image ID immediately before
removing that named tag without force; it never removes by image ID or removes
unrelated aliases. The example lock serializes its own commands. Concurrent
external retagging is outside that lock; the final check/removal is not atomic.

`make check-retained-history` includes the focused custody controls; `make
check-controls` remains the normal complete offline check. Migration replay matched
15 genuine retained lab container snapshots (60 decisions) and preserved the
original lifecycle failures and curated reports. Global volume/network inventories,
image-removal calls and foreign resource transitions were reconstructed offline;
those tests do not establish a fresh Docker cleanup or crash-interrupted archive
qualification. Existing Docker volume receipts identify volumes by name, as before.
No new live workload, recovery experiment or performance trial ran.

### Workload build provenance

`make up` reuses the three workload images when the retained source and build
definition digests match and all three image IDs agree. `make workload-images`
requests a fresh build. The native checker fingerprints the materialized context,
tracked sources, new files matched by `processor/*.go`, and the effective Compose
and Docker ignore files. Older receipts without a build definition digest trigger
one rebuild. Python runs the build and gathers Docker metadata. Source changes
during validation or construction abort before publishing a new receipt. A linked
receipt or missing producer/observer ownership label also fails validation.

Offline replay hashed **22 source files** and reproduced the fingerprints in
**two saved receipts**. Replay also checked the legacy rebuild gate and six
reuse/rebuild decisions for receipts carrying the added digest. Source and receipt
bytes were unchanged. Image listings, labels and build responses were projected
from the retained IDs. Fresh image builds and runtime workloads remain unrun for
this migration.

### Offline copied-segment inspection

`make inspect-compression SEGMENTS='results/<case>/compression-copies/<segment>.log ...'`
builds the local source-bound C++20 retained-evidence tool and prints JSON to
stdout. The Python `inspect(path)` entry point remains a thin adapter. This fixes
the stale Make path to the moved script and removes the inspector's runtime
`uv`, `google-crc32c` and Python `lz4` dependency. The native build additionally
requires Boost headers and liblz4's CMake package (1.9+); the pinned `nix develop`
environment supplies them. It uses Boost.CRC's CRC32C/Castagnoli implementation
and liblz4's maintained frame decoder, including concatenated frames.

Offline migration replay matched every original counter and codec-list order
for **24 genuine copied segments / 179,014,625 bytes / 6,004,096 physical data
records** across the retained current and archived cohorts. Both saved
`compression.json` reports remain unchanged, including the archived path strings.
The focused controls use small batches generated independently by the original
Python parser: uncompressed/LZ4, mixed data/control and concatenated frames,
plus corrupt CRC, incomplete frames, bad batch framing/magic/codec/count bounds.
An ignored 128 MiB + 1 decoded-byte control also failed both implementations.
`make check-controls` includes the focused inspector controls; the real-segment
replay explicitly skips when its ignored original freeze is unavailable.

Inputs must be explicit copied regular files with unlinked ancestry; duplicate
paths, NUL-containing paths, invalid batches and more than 1,024 selected files
are refused. Encoded and decoded batch budgets remain 128 MiB. A failed request
emits no partial JSON. The tool checks its complete compiled source inventory
before and after execution. It reads supplied files; it neither captures broker
files nor changes storage or prior evidence. Use quiescent copies, as before.
Record counts come from CRC-checked batch headers; this is not a complete Kafka
record/protobuf decoder, ACK oracle, transaction classifier or a new benchmark.
The historical aborted/extra physical records retain their original disposition.

## Native completion evidence

Connect's live reconciliation requests the shared reporter's `connect` mode.
It computes source/enriched serialized byte totals in the existing reader decode;
there is no second Python gzip pass. The original policy counts messages flagged
nonduplicate by the witness, rather than deriving a new deduplication rule.
Strimzi and MirrorMaker retain their existing output shapes. Invalid typed byte
counters or unsigned 64-bit overflow fail before a report is returned.

The local `retained-history` tool binds each strict verifier receipt to its case
run ID and topic, the source/enriched offset policy, and the experiment owner and
case plan. Diagnostic-only or diagnostic-order-error receipts cannot pass. Live
verification and interrupted-history reconciliation share that strict predicate.
It also checks all ten initial/final role identities, exempting only the captured fault target
from the survivor comparison. Native completion checks use the existing pinned
source/binary adapter. Python still launches and stops verifiers, selects the
fault, records phases and publishes results. A rejected verification file remains
on disk; a successful receipt cannot promote an earlier failed experiment.
`make check-controls` includes the offline completion controls. These changes do
not exercise a new live Kafka/Connect run or change Java integration.

Offline migration replay matched the complete former reports for two retained
cohorts (1,001,024 and 2,001,024 ACKs), including serialized source/enriched totals
of 71,851,532/113,670,118 and 144,740,532/228,336,918 bytes. All 118 saved strict
verification decisions and ten final survivor decisions matched. Older archived
cases with no remaining order journals qualify only their saved receipts here;
their removed journal bytes are not reconstructed or claimed as replayed. The
interrupted broker and stale-CDC failures remain at their original paths.

# Versioned delivery status in a Pinot cluster

## Quick start

Requires local Docker Compose and Python 3.13 for lifecycle control, plus
Rust 1.98+, Cargo and curl for resource observation.
The Go workload is built in Docker. No custom Java program or real cloud account
is used. Images are pinned and `make docker-up` pulls them anonymously before setup.

1. `make docker-up` — build/check the workload and start the owned local cluster.
2. `make up` — create a fresh topic/table and verify 10,000 deliveries from 40,000 versioned events.
3. `make test` — reconcile every completed source case using a fresh verifier.
4. `make down` — recheck source histories and remove stopped workload actors.
5. `make docker-down` — verify the teardown proof, remove owned infrastructure and archive passed evidence locally.

`make failover` between steps 3 and 4 runs the **100,000-delivery / 400,000-event**
server-loss scenario; override `ROWS` or `CONTROL_ROWS` in Make. `make test-production`
runs test → failover → test serially. Failed source cases block normal teardown;
`make preserve-stop` stops the lab while preserving its state.

## Architecture and ownership

`compose.yaml` owns three Pinot 1.6.0 servers with three copies per segment,
a controller, broker, ZooKeeper 3.9.7 and Kafka 4.3.2. Kafka has three partitions
but one broker/copy: Kafka or metadata dependency HA is **not** qualified here.
All services use an internal Compose network without published ports. Server data,
controller segment archives, ZooKeeper and Kafka logs use example-owned volumes.
The server test kills one actual process/container and retains its storage.

| Path | Responsibility |
|---|---|
| `delivery-workload/` | Go producer, independent live reader, exact verifier, native HTTP/Kafka clients and Dockerfile |
| `deploy/` | Separate native schema and upsert-table configuration |
| `scripts/` | Owned lifecycle and disk/resource observers |
| `config/` | Declared backend/client contract |
| `reports/` | Compact measured results; raw journals and logs remain ignored in `results/` |
| `docs/failed-kafka40/` | Preserved unavailable-plugin configuration and pre-input HTTP 500 finding |

The observer symlinks point to tracked stateless Docker counter adapters. They do
not run another example, access its generated state or require another lab.

The producer uses maintained `franz-go`, explicit partition `order_id % 3`,
idempotent producer defaults and all-ISR acknowledgements. One ID always stays
in its partition. Versions arrive **1, 3, 2, 3**; the duplicate version 3 has
identical content. Pinot compares the version, not arrival order. The external
fsynced journal stores actual acknowledged event bodies; the independent oracle
selects the highest acknowledged version and compares every field of every row.
A timeout/error remains ambiguous and fails the case; no replay hides it.

The live reader and final verifier now sweep disjoint primary-key ranges of at
most 16,384 expected rows. Each SQL request includes one extra row in its limit
to expose overfull ranges and caps the HTTP response at 16 MiB. The edge ranges
also select keys outside the requested corpus so the oracle can reject them.
Only the highest acknowledged version per key stays in memory after checking
every ACK body. Each sweep reports its page count and sums native counters across
pages. Live sweeps observe a changing table, and the verifier covers the full
acknowledged set after source publication finishes. A synthetic broker check
verified 1,000,000 exact rows across 62 windows and decoded 315,625,758 JSON bytes.
Its largest response was 5,176,331 bytes. Live cluster measurements below are
from earlier runs.

`make report` uses Cargo, zlib and the shared Rust resource reducer to replay
retained evidence offline into `results/current-report.json`. It reports single
queries, paged sweeps and broker requests separately. The replay matched all four
retained cases and four resource windows, including 440,000 acknowledgements and
both gzip corpus ratios. The tracked qualification report kept its original bytes.
Run `make check-report` for the offline Rust checks. Live multi-page sweep cadence
and the load that those sweeps add to Pinot remain unmeasured.

Strict replica-group routing and FULL upsert are enabled. Snapshot/preload use the
current enum fields, and native preload threads are nonzero. A separate append-only
table would be required for star-tree; this example does not enable it on upsert.
The configured Kafka 3 plugin is packaged in this image and is tested against the
Kafka 4 broker. The unshipped Kafka 4 plugin failed table creation before input.

The live reader remains active through source publication and crash/recovery.
Permitted ingestion lag is separate from wrong bodies at the current version.
A fresh verifier checks the final ACK set **while server1 is still down**, then
checks again after restart. Native external-view observations must show all three
copies ONLINE/CONSUMING before initial fault and after recovery. This proves
assignment/readback, not independent per-copy physical-disk checksums.

## Evidence and remaining scope

The initial healthy control passed **40,000 acknowledged events → 10,000 exact
latest rows**, with zero wrong/missing final bodies. Its first reconciliation took
**3.289 seconds**, including catch-up polling; the final native query scanned
10,000 documents in **24 ms**, with one server queried/responding. This is an
initial diagnostic, not a sustained comparison or a physical cold-read benchmark.
The [measured report](reports/QUALIFICATION.json) now also records the larger
server-loss case: **400,000 acknowledged events → 100,000 / 100,000 exact latest
rows**, verified while server1 was still down and after restart. Native metadata
restored **123 segments × three assigned copies**. The actual stop-to-restart
interval was **46.315 seconds**; the live reader made **94 queries**, of which
**80 succeeded and 14 failed** during transition. No wrong final bodies or missing
acknowledged entities were found. Temporary ingestion lag reached 3,812 entities;
this is asynchronous ingestion, not an immediate read-your-writes guarantee.

The final small customer-filter diagnostic checked 20 customers twice. First /
repeated median latency was **4.136 / 4.023 ms**, p99 **5.459 / 5.137 ms**.
Each result was compared with the source oracle. The broker/data caches were
already populated; these are not physical cold queries. The producer's original
percentile summary used a floor rank; the report recomputes nearest-rank tails
from the unchanged ACK journal (batch p50 **1.084 ms**, p99 **58.348 ms**).

During the failure workflow the sampled combined memory peak was **5.156 GiB**.
Server2/server3 CPU averaged **20.85% / 20.92% of one core**, with block-write
counter deltas **154,058,752 / 153,931,776 bytes**. The producer used **1.732
CPU-core-seconds**, with a **36.61 MiB** final cgroup memory peak. The original
full verifier approached its **512 MiB** limit. The current implementation bounds
SQL response size and streams the source journal. Its live resource usage at
the configured one-million-key ceiling remains unmeasured.

The final source case represented **38,162,361 logical latest-row JSON bytes**.
At observation, retained data/index allocation was **16,994,304 bytes** on each
surviving server; controller archives used **6,701,056 bytes**, Kafka logs
**22,188,032 bytes**. These include the earlier control and historical versions;
three replicas, archives and Kafka are distinct costs. Native segment metadata
records raw, non-dictionary body forward indexes. An isolated codec compression
ratio was **not measured**; do not relabel these scope-mismatched sizes as one.
Separately, actual acknowledged event JSONL compressed from **152,749,444 to
6,097,254 bytes** with reference gzip level 6 (**25.052×**). That measures the
corpus, not Pinot's codec. Bodies deliberately alternate a repeated label and a
per-order SHA-256 hex string repeated four times: this is highly compressible
synthetic data, not a production-fitted random-object distribution.

All five lifecycle commands, separate retained-state setup/test invocations and
source-image checks passed. Teardown verified absence of owned containers,
networks and named/anonymous volumes. Failed pre-input plugin attempts and the
original raw summaries remain preserved.

Resource reports include CPU utilization/core-seconds, cgroup memory, disk/network
bytes and allocated directories. Raw batch/query timings are nanoseconds. Backend
caches survive fresh verifier processes; label first/repeated requests accordingly.
Data/index/archive sizes and replication overhead must be reported separately
from any isolated compression-codec claim. Unavailable I/O counters are not zero.

No saturation sweeps, upgrade/partition matrix, long soak or broad tuning campaign
belongs to this level-3 pass. A matched ClickHouse/StarRocks delivery workload is a
future comparison; no performance winner is established. Separate
[minimal](../single-node/) and [Helm](../kubernetes-helm/) examples now ran;
permanent disk loss, retention pressure, backup/restore and metadata/Kafka HA
remain follow-ups linked from the parent README.

The shared Go workload's review corrected callback-ordered Kafka ACK attribution,
live row-domain/body validation, incomplete native responses and redirect isolation.
Pinned SDK regressions and the Kubernetes workload exercised the corrected code.
The Compose measurements above remain historical evidence for their recorded
source; they are not a newly rerun Compose performance comparison. See the
[three-reviewer findings](../../docs/example-plans/pinot-ozone-slatedb-review.md).

[Tagged validation source](https://github.com/apache/pinot/blob/release-1.6.0/pinot-segment-local/src/main/java/org/apache/pinot/segment/local/utils/TableConfigUtils.java),
[upsert guidance](https://docs.pinot.apache.org/build-with-pinot/ingestion/upsert-dedup/upsert),
[ZooKeeper stable release](https://zookeeper.apache.org/releases/).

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

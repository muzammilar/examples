# SlateDB durable writer handoff

## Quick start

Requires local Docker Compose, Rust 1.98+, Cargo and curl for the resource
observer. The application is built in Docker; the resource observer uses host
Cargo. No AWS configuration or cloud account is used.

1. `make docker-up` — build/check the Rust workload and start the owned S3 backend.
2. `make up` — configure the local bucket, test conditional operations, write and verify 10,000 keys.
3. `make test` — independently scan every acknowledged body from the preserved witnesses.
4. `make down` — verify preserved state and remove stopped workload containers.
5. `make docker-down` — recheck the witness proof, destroy owned infrastructure and archive passed evidence locally.

Run `make failover` between steps 3 and 4 for the paused-writer handoff. Defaults:
`ROWS=100000 PAYLOAD_BYTES=1024 BATCH_SIZE=128`; these are workload knobs, not claims
of measured results. `make test-production` runs test → failover → test serially.
`make preserve-stop` stops the backend without destroying its volume.

New cases allow at most 250,000 rows per writer. A native batch must fit a
32 MiB allowance, calculated as `BATCH_SIZE × (PAYLOAD_BYTES + 512)`. For 1 MiB
values, set `BATCH_SIZE` to 31 or fewer. Oversized input is rejected before
opening a writer, and each admitted batch remains one native write. Live and
final witness readers parse one journal record at a time. The writer applies
native backpressure at a 64 MiB unflushed-data threshold.

## What runs

`compose.yaml` owns one SeaweedFS 4.55 reference backend and separate Rust writer,
successor, independent live reader and verifier containers. The network is internal
and publishes no ports. The workload explicitly constructs its local S3 client;
SDK credential discovery and metadata lookup are disabled. SeaweedFS is a local
reference backend, not Tigris, AWS S3, or a replicated SlateDB cluster.

| Path | Responsibility |
|---|---|
| `kv-workload/` | Native SlateDB 0.18.1 application, Dockerfile, lockfile, exact hash witnesses and conditional-operation control |
| `deploy/` | Static lab-only S3 identity and persistent filer configuration |
| `config/backend-contract.json` | Checked-in guarantees, limits and reference client settings |
| `scripts/lab.sh` | Owned lifecycle, actor supervision, fault proof, verification and guarded teardown |
| `scripts/resource-observer/`, `scripts/resource-reducer/` | Tracked symlinks to the Docker counter observer and Rust reducer source. Cargo builds the reducer locally. |
| `report-curator/` | Rust reduction of retained case and resource evidence |
| `reports/` | Curated measured summaries; raw histories, logs and builds stay ignored in `results/` |

The prerequisite runs two independent processes against the same conditional
create/update keys for 20 rounds. Exactly one winner and stale-version rejection
are required. The healthy control uses 10,000 keys. The handoff pauses the actual
old writer before exhaustion, opens a successor, resumes the old writer and
requires native `Closed(Fenced)`. The successor continues to 100,000 keys while
an independently refreshing reader checks bodies. No replay/reset repairs missing
acknowledgements. Full scans compare every stored body with the original witness
hash; invoked-but-unacknowledged batches remain ambiguous and are counted separately.

Writes are acknowledged only after `WriteHandle.await_durable()` and then recorded
in a fsynced external journal. That journal can miss an acknowledgement if its own
process dies in between; invoked records preserve that ambiguity. It is not an
atomic distributed commit protocol. Fencing concerns ownership of future mutations;
a response to a previously committed in-flight mutation may arrive after takeover.

## Measurements and limits

The [measured report](reports/QUALIFICATION.json) records a passing 10,000-key
healthy control and two 100,000-key successor handoffs. Each handoff retained
**103,200 / 103,200 acknowledged keys**, with **zero wrong or missing bodies**;
the old writer returned native `Closed(Fenced)`. The final-source successor wrote
100,000 keys in **18.281 s** (about **5,470 keys/s**); median / p99 durable
128-key batch latency was **21.647 / 30.047 ms**. These are one-host diagnostics,
not a sustained cross-system ranking.

The final handoff's successor used **1.929 CPU-core-seconds** and peaked at
**175.18 MiB** cgroup memory. Sampled backend CPU averaged **39.42% of one core**;
its memory peaked at **893.84 MiB** including cache. Aggregate sampled peak was
**1.056 GiB**, including transient verification. Backend block-write delta was
**157,270,016 bytes**; observed block-read delta was zero under this cached run,
not proof that the workload needs no storage reads. Native workload `io.stat`
was empty; operation-count IOPS and device I/O latency are **unavailable** here.

The final database held **105,676,800 logical value bytes** in **145,790,839 object
bytes** across **874 objects** at observation (about **1.380 object bytes per
logical byte**). WAL, metadata and pending maintenance are included. Whole-backend
allocation reached **304,455,680 bytes** across all retained cases. This does not
isolate LZ4's codec compression ratio. First/repeated point-read p99 values were
**354.815 / 9.215 microseconds** after the full scan. The live reader observed a
successor key **187.510 ms after its open marker**, which includes publication
and polling; this is not a commit-to-visibility SLA. Temporarily absent recent
keys occurred during asynchronous refresh; final full reconciliation passed.

All five lifecycle commands, a separate retained-state `make up`, and repeated
fresh verification were executed. Setup findings: the native metadata path must
exist, the HTTP client needs CA roots, and bucket creation must preserve existing
state. A Docker/Cargo cache reused an old application binary during review;
package-scoped cleaning plus image source hashes now prevent that harness error.

The review follow-up adds native resource capture to full verification and uses
timestamped files for distinct invocations. Historical full-verifier captures
were missing; later files are not reconstructed. Captures are container-lifetime
counters and may overlap, so do not sum them. The historical source manifest is
preserved in [HISTORICAL_SOURCE.sha256](reports/HISTORICAL_SOURCE.sha256) as a
documentary artifact, without retroactively binding it to individual cases. The
report labels the last build-check manifest separately. New cases record the
native preflight container's manifest/image identity; missing case provenance
remains unavailable. A new build cannot relabel older measurements.

The new provenance path was exercised through a separate **10,000-key** healthy
control: all bodies matched, native preflight source/image identity was recorded,
and the five-command cleanup passed. This functional follow-up overlapped
independent kind cleanup; its timings are diagnostics, not a comparative
benchmark. The two older Compose handoff measurements above were not rerun;
the rebuilt shared workload's fencing was revalidated in the Kubernetes example.
The failed pre-write attempt and earlier diagnostic runs remain in the report.
The compiler image uses stable Rust 1.100.0: a 1.100.1 Docker artifact was not
available when checked; the database library itself is pinned to latest stable
0.18.1. Every run captures resource samples,
actor limits/images, durable batch latency in microseconds, point-read latency in
nanoseconds and allocated directory size. First/repeated point passes follow a full
scan: **they are not physical cold reads**. LZ4 is enabled; logical values/object
bytes/allocated space have different scopes and must not be labeled codec ratios.

A single local object store cannot establish independent-host, zone or physical
power-loss durability. Sustained backend outage, disk loss, interrupted compaction,
GC/retention pressure, backup/restore and Kubernetes deployment remain unrun.
Native background compaction/GC remain enabled; defaults are overridden to a 20 ms
WAL flush, 200 ms manifest poll and 8 MiB L0 SST threshold for this bounded lab.
No custom compactor or cache implementation is introduced.

Failed cases block normal teardown and remain on disk for investigation. Successful
teardown archives only verified source histories under ignored `results/retired/`;
compact reports belong in Git. Avoid concurrent heavyweight labs during timing.

### Offline report replay

`make report` builds the local curator with Rust 1.98 or newer and prints JSON
to stdout. It reads this example's existing `results/` and uses the shared Rust
resource reducer for Docker counters. Redirect stdout to an ignored
file when a saved replay is needed. The tracked qualification stays intact.
`make check-report` runs formatting, offline tests and Clippy with cached dependencies.

The Rust replay matched every JSON value in the Python output and tracked
qualification across eight saved cases and ten resource windows. The explicit
failed case, missing historical source identities and separate verification
counter captures were retained. Historical source manifests describe files;
without a captured source-container receipt they cannot identify an image.
Eight Rust checks passed. This was offline replay of existing witnesses.

The replay preserves the historical resource arithmetic. The shared analyzer
reported zero mean memory for one verifier with no memory sample. One missing
final reader sample lowered its reported mean from 21,917,013 bytes over the
available samples to 20,763,486 bytes, and produced three apparent counter
resets. Treat those specific measurements as incomplete.

Upstream references: [versioned native source](https://github.com/slatedb/slatedb/tree/v0.18.1/slatedb/src),
[SeaweedFS tagged source](https://github.com/seaweedfs/seaweedfs/tree/4.55).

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

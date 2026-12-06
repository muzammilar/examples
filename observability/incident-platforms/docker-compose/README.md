# Native incident-platform lab

## Quick start

Run from this directory. Requires local Docker Compose, Python 3.13, Rust 1.98, Cargo and curl; workload
Go, official OTLP protobufs, vet and tests build inside Docker. The default is the
separate OpenObserve **synchronous-WAL** profile. Select the native
[ClickStack component](deploy/clickstack/) with `export PLATFORM=clickstack` before
the lifecycle sequence. Select `export PLATFORM=signoz` for the [native SigNoz results](deploy/signoz/). Its healthy corpus passes but collector recovery fails; the [whole-platform Grafana profile](deploy/grafana/) passes its healthy million-record corpus; collector recovery exposed a trace-visibility gap before all ACKs eventually reconciled. The original fault verdict stays failed. Select `export PLATFORM=grafana` for it. Run profiles serially; backend budget is 8 CPU / 12 GiB, with
another 1 CPU / 512 MiB for publisher/reader and additional measurement overhead.

1. `make docker-up` — validate/build and start the pinned native platform.
2. `make up` — publish a small control once, then independently verify its values.
3. `make test` — recheck that preserved control without reseeding it.
4. `make down` — reconcile every acknowledged case on this profile, then stop it.
5. `make docker-down` — remove only owned infrastructure after every existing
   profile has a current verified teardown receipt.

A failed or unfenced case blocks destructive cleanup. `make preserve-stop` stops
owned services while retaining containers, volumes and histories; it does **not**
issue a deletion receipt. The measured default-buffered failure remains on its
own volume, so this working checkout deliberately cannot complete `docker-down`.
A fresh checkout with only passing cases can use the normal sequence. Full
successful destruction/recreation of this new lab remains unrun. Automatic
approval review rejected exercising live `docker-down` even as an expected-refusal
test because a faulty guard could erase the failed dataset; focused offline safety
tests cover the refusal path. See [lifecycle evidence](reports/LIFECYCLE.json).

`make check-lifecycle-custody` builds the local Rust case reporter and exercises
source-pinned lifecycle admission with fake Docker transport. The same gate runs
before direct OpenObserve setup/readback/stop/destruction commands. Python keeps
the Docker ownership checks, full logical readback, controller lock and mutation;
Rust selects preserved cases, hashes the exact witness roster, validates retired
proofs and admits current stopped incarnations. Any backend publication evidence
requires all three signal journals and an unchanged existing stopped-history fence;
only an absent/empty backend with no publisher log is treated as unstarted.
A failed volume inspection alone
never establishes absence: a successful complete volume listing must agree.
New verified-down receipts bind container ID, restart count, start/finish times and
all current witness hashes. Historical receipts remain unchanged and readable,
but need fresh verification before authorizing destruction. `preserve-stop`
continues to publish an explicitly unverified receipt.

Offline replay covers 24 real case directories, 158 witness files and 11 saved
stop/down receipts, including the original failed/stale evidence. No saved full
destruction or retirement registry exists; successful destruction, restart-race,
linked-input and sparse-retirement controls are synthetic. No new live teardown,
resource deletion or crash-cutpoint durability claim is made. Independent external
Docker mutations are outside the controller lock protocol.

## Bounded cases

- `make full`: 10,000 checkout requests, **1,000,000 metrics, 1,000,000 logs and
  30,000 spans** with continuous old/recent reads and exact fenced readback.
- `make ingress-crash`: same corpus with a held **10-second SIGKILL** of native
  ingress; source writers/readers continue. Preserve ACK/ambiguous journals,
  demonstrate exit 137 without OOM, restart the same container/storage and verify
  all histories. The 120-second gate requires old and new ACK visibility; one
  missing recent anchor can fail this gate even after newer requests succeed.
- `make verify-control CASE=<32-hex-id>`: independently reread a named preserved
  case on its original selected profile. It also supports a partial case after
  its actors have demonstrably stopped; investigate before freezing its history.
- `make test-production`: serial control, full healthy corpus and ingress crash.
- `make queries`: three fresh workers, three incident queries, ten warm repeats
  per query; requires healthy and recovery gates first.
- `make status`: owned service states.

### SigNoz bootstrap admission

`PLATFORM=signoz make bootstrap-case` builds and invokes the same example-owned
`platform-bootstrap` Rust tool. The existing `signoz.bootstrap()` entry point is a
thin launcher; Rust executes the ordered image preparation, local ClickHouse
helper build, filesystem check, base services, PostgreSQL/Keeper readiness,
named schema migrator, app/collector readiness, effective-role inspection and
terminal diagnostics. Both native and existing persistent-queue profiles retain
their explicit project and Compose override. Workload, ACK/readback, stop and
destruction policies remain in their existing controllers.

Native commands use the fixed checkout's Compose file/project directory and an
empty env file, anonymous Docker configuration, retained bounded output and the
existing process-group fence. Commands have 660-second deadlines (logs 30
seconds). Readiness polls check a 120-second budget before each probe; a running
probe keeps its per-command deadline. There is no overall bootstrap deadline.
The locally built ClickHouse
role accepts only its fixed local tag, and its immutable container image must
match the currently inspected build tag; upstream images remain digest-pinned.
New SigNoz volumes carry a checkout label; unlabeled historical volumes require
an exact attachment to an already inspected container owned by this checkout.
Unproven detached data is refused and preserved. Passing status is written after
diagnostics; setup/diagnostic errors retain a failing status and raw command
outputs without removing native state or the failed migrator.

`make check-signoz-bootstrap` runs the offline checks. Four genuine
retained attempts replayed 86 stage artifacts exactly against the frozen Python
bootstrap, with all 87 original files unchanged: three native-only setup passes
and the original collector DNS/readiness timeout after migration/app health.
The cohort contains two native and two persistent-queue attempts. The original
Python traceback remains available. The checks covered offline replays and fake
CLI controls. API/ownership inspection envelopes, image-cache presence, omitted poll repetitions and a
missing `pg_isready` response are explicitly projected. This migration did not
run Docker or establish new workload, recovery or performance qualification.

### ClickStack bootstrap admission

`PLATFORM=clickstack make bootstrap-case` builds and runs this example's
`scripts/platform-bootstrap` Rust tool through `platform_bootstrap.py`.
`clickstack.py` retains its public commands and separate workload/readback and
lifecycle operations. The native bootstrap owns pinned image preparation,
effective role budgets, ClickHouse/Mongo startup, native registration/login,
authenticated metadata APIs and empty collector authentication probes. It
publishes the same metadata-only status; workload qualification remains false.

Both native ingress and `INGRESS_MODE=persistent-queue` retain their explicit
project names. The queue variant also pins its checkout-owned Compose override.
Every command uses the selected local Unix endpoint, anonymous registry config,
explicit Compose files/project directory and `--env-file /dev/null`. The shared
transport keeps the Grafana 660-second per-command deadline and 4 MiB retained
stdout/stderr bounds. Native HTTP requests have a five-second deadline and a
1 MiB response-byte limit enforced while streaming. These are individual-call
bounds, not an overall bootstrap deadline.

Each attempt keeps private command output and source/configuration observations.
Diagnostics run before a passing terminal status is published; failures preserve
partial evidence. New ClickStack volumes carry the exact checkout label. An
unlabeled historical volume is admitted only through its exact attachment to an
already-inspected owned role; detached unproven volumes are preserved and refused.

`make check-clickstack-bootstrap` exercises fake Docker/API commands without a
daemon. Offline replay covers ten genuine saved attempts and 182 unchanged raw
files: three complete metadata successes (including persistent queue), five
failed statuses and two attempts without terminal status. The pre-edit Python
and native workflow emit 166 matching saved artifacts on available responses.
Missing responses remain unavailable prefix cutpoints. Ownership envelopes,
image-cache availability, log stream separation and command timing are projected;
this does not replay historical Docker mutations or establish why older partial
attempts failed. The original failed/interrupted dispositions and all reports
remain unchanged. No fresh Docker bootstrap or performance run was made.

### Grafana bootstrap admission

`PLATFORM=grafana make bootstrap-case` builds and runs the source-bound Rust
`scripts/platform-bootstrap` tool. `scripts/grafana.py` keeps the existing public
commands; startup and active-profile checks delegate through `platform_bootstrap.py`.
The source directory was renamed from `grafana-bootstrap` when ClickStack reused
the same local transport; historical archived paths and source hashes stay intact.
The tool checks checkout labels before initialization, pinned images, available
space, the five roles' image/CPU/memory settings and whole-profile health. It
uses an anonymous Docker configuration and an explicit local Unix endpoint;
installed system/Desktop Compose plugins remain available without registry
credential discovery. Every native Compose invocation pins this checkout's
`compose.yaml`, project directory and `--env-file /dev/null`; override files and
automatic `.env` discovery cannot redirect it. Each attempt keeps bounded raw command output, tooling,
source/configuration observations and failure evidence. Native readiness still
sets `source_qualified: false`: the subsequent witnessed workload owns that gate.

`make check-grafana-bootstrap` is a host-only check with fake Docker processes,
including refusal before mutations, partial initialization, pull/space failures,
stale source and a live-child deadline. Calls have a 660-second deadline and
4 MiB retained-output limits per stdout/stderr stream (bounded pipes fence the
command on overflow). The health poll retains the original 180-second polling
budget, which can be exceeded by an in-flight bounded call. Every completion path
fences the original process group while its leader remains waitable, then reaps
the leader without changing its original exit status. This also covers wrappers
whose leader exits before a background writer with closed output pipes.
On macOS, signaling a zombie-only group returns `EPERM`; that exception is accepted
only when the native group inventory contains exactly the same waitable leader.
Unknown or additional group members keep the failure closed.
Reaping has a one-second cleanup margin and only waits after confirming leader
exit. A denied group signal falls back to the directly owned child; if neither
signal can terminate it, the command fails without an unbounded wait and blocks
further native calls.
Descendants that deliberately leave the original process group remain outside
this transport's qualification. No fresh Compose bootstrap was run for this migration.

Offline replay preserved eight genuine archived startup envelopes: three
complete and five partial, with 56 exact produced artifacts and all 87 raw/report
hashes unchanged. Mutated genuine attempts with failed initialization, filesystem
probe or image pull are refused. The saved configuration, source manifest, filesystem values,
role observations and logs are authentic. Missing Config/State details, command
exit/cache state, exclusivity, time and unavailable-stage errors are explicitly
projected replay inputs; they do not establish why a partial attempt failed.
New Grafana volumes carry the creating checkout label. Existing unlabeled volumes
are admitted only when attached at the exact data mount to an already-owned
role container; detached unproven volumes are preserved and refused before any
workload/tool or initializer runs. These new ownership and bounded-output guards
have offline fake-command controls; archived envelopes do not qualify them live.
The ancillary `tempo-first-start.log` remains preserved. Historical reports and
original failed workload verdicts are unchanged.

### Tempo bounded and unbounded lookup

`PLATFORM=grafana make tempo-routing-probe CASE=<case-id> REQUEST=9000` compares
the native v1 and v2 APIs with and without time bounds. The source-bound Rust
checker decodes both response envelopes, requires three distinct spans from the
expected trace and compares their identities, names, parents and timestamps.
All four response bodies and headers remain under ignored `results/`, including
responses that disagree or fail.

Offline replay matched the four saved lookups and preserved all ten input hashes.
The baseline and unbounded v2 lookup each returned three spans. Bounded v1
returned HTTP 404 and bounded v2 returned HTTP 200 with zero spans. The original
equivalence check remains failed. A control with a duplicate span repeated three
times now fails. The replay used saved elapsed times and made no live queries.

### Replay retained reports

`make report CASE=<case-id> RESOURCES='results/resources-<run>.jsonl'` uses Cargo
and the Rust resource reducer. Supply the capture from that case, or
omit `RESOURCES` for a replay without resource observations. The offline result
goes to ignored `results/reports/<case-id>.json`. The report checks shared fixture
identity, fenced journals and independent readback before preserving a passing
verdict. `make check-report` runs the Rust checks.

The native gate checks old and recent visibility for all three signals and
requires newer ACKs after a fault. It ignores a still-incomplete final reader
record. It also hashes the stopped histories and validates existing fences.
Offline replay matched 60 readiness checks across 15 reader journals and 22
fences. All 103 input hashes stayed unchanged. A fresh Compose run remains unrun.

The observed Make targets now build and invoke `scripts/resource-observer/`, a
Rust controller using `curl` over an explicit local Unix socket. `DOCKER_HOST`
takes precedence; when absent, bounded Docker context discovery supplies it. The
observer pins that socket into its child Make environment and clears
`DOCKER_CONTEXT`; each local controller honors the same endpoint.
It preserves raw Docker resource frames, phase labels, initial environment,
co-tenancy and observed command exit codes. `make check-resource-observer` runs
self-contained Unix HTTP and child-process fixtures; those fixtures require
permission to bind a temporary Unix socket. `curl` must support `--fail-with-body`
and `--unix-socket`. The observer no longer invokes Python.

The [offline migration audit](reports/NATIVE_RESOURCE_OBSERVER.json) replayed
5,997 retained resource frames from 66 journals by reconstructing their saved API
fields. This checks the collection projection, with exception wording normalized;
it is not a fresh API capture or live lifecycle. All 96 raw/curated inputs kept
their hashes. Fresh full-platform lifecycle validation remains unrun. Request transport
has a 15-second overall deadline; interruption may wait for the current request
before fencing the observed child process group. Configuration remains emitted
once per container ID, so same-ID restarts do not produce new configuration
epochs. Counter resets still require the reducer's timestamp/counter rules.
Spawning curl per API call changes observer overhead; no timing equivalence or
performance winner follows from these checks. Observer failures retain the
journal and persist `results/resource-observer-failure-*.json` diagnostics. The
controller reserves its child's PID until an owned-group SIGKILL is accepted,
then reaps the leader with a deadline. This fences further userspace execution
in that group; it does not prove completed kernel I/O, reap every descendant,
or contain a process that leaves the group with `setsid`. Signal failures return
nonzero and are recorded. Backend state is never reset.

`make resource-report WINDOW=results/resources-<run>.jsonl` prints just Docker
counter summaries. Pass `PHASE_PREFIX` for comma-separated phase prefixes. The
same reducer source serves the ClickStack replica, Pinot delivery, SlateDB
fencing, GreptimeDB/Victoria and three-signal examples. Each builds it locally
through a tracked source link. `make check-resource-reducer` checks it directly.

The reducer requires one initial environment row. It counts Docker's zero-time
responses and repeated or backwards per-container timestamps as rejected samples.
Frames with only rejected samples do not count toward sampled aggregate memory.
Partial frames sum the advancing observations and can undercount whole-stack
memory. Counter decreases in advancing observations still count as resets.
The corrected offline replay matched an independent reference across 97 retained
resource streams and 21 phase-filtered invocations. It corrected 22 negative
actor durations across those outputs. Raw streams and curated reports are preserved.

The replay matched all 16 current Python reports, including four failed cases
and a driver control without a final verdict. The historical reports retain their
original verdicts, reader samples and readbacks. Later readbacks and reader
summaries appear in the corresponding ignored replays.

Use `OPENOBSERVE_SERVICE=openobserve` on **every** command to select the retained
[buffered configuration](deploy/openobserve/default-buffered/). Its failed
recovery is separate from the [synchronous reference](deploy/openobserve/synchronous-wal/).
Never run both together: they share a lab DNS alias, not storage. The controller
rejects a wrong-volume case, competing variant and nonlocal Docker endpoint.

## Source, layout and evidence

`incident-workload/` is a tracked link to `../incident-workload/`; that source in
turn links the tracked deterministic corpus, acknowledgement reader and read-only
storage observer. `scripts/prepare.py` validates the link targets and materializes
hard links/copies into ignored `.build/incident-workload/` before Docker builds.
Neither generated context nor raw `results/` belongs in Git. No sibling Makefile,
container state, host Go toolchain or machine-local credential is required.

- `deploy/openobserve/`: shared pinned native image plus distinct WAL profiles.
- `deploy/openobserve-contract.json`: supported logical projection and limits.
- `scripts/`: lifecycle, independent case controller and resource/report tools.
- `tests/`: teardown safety checks; `python3 -m unittest discover -s tests -v`.
- `reports/`: compact curated good and bad evidence; raw bodies remain ignored.
- Parent [findings](../docs/FINDINGS.md) and [design](../docs/DESIGN.md).

The runtime network is internal, has no host-published ports and uses only static
lab credentials. Public OCI pulls use an empty example-owned Docker credential
configuration and explicit local socket. No AWS configuration/SDK, account or
real bucket is inspected or used. OpenObserve local disk is not its HA/object-
store architecture. All runs share one Docker VM and cannot prove independent
host/disk failure, power-loss safety, replication or production readiness.

Resource observation records CPU core-seconds/utilization, memory, network and
Docker disk bytes. Read-only volume sampling records logical/allocated bytes and
filesystem headroom. Source gzip bytes differ from native codec compression;
physical device IOPS/latency and native codec ratios remain unavailable where not
exposed. These paced correctness/fault runs are diagnostics, not capacity tests.

## Measured reference — 2026-11-28

Native ARM64 on an Apple M4 Pro host, Docker Desktop VM **11 CPU / 24.42 GiB**,
Linux **6.12.76-linuxkit**, Docker **29.5.3**, overlayfs over the local VM disk.
Backend image: OpenObserve OSS **1.2.0**, digest
`896361d533cac56ef346d940b1ddd6664e04d5f9606bd80b4a2e28069a33020e`.
One local SQLite/filesystem copy; profiles run sequentially. Source batches are
1,000 metric/log records or ten requests × three spans, gzip protobuf, no retry,
200 ms closed-loop delay after each batch. These are **single diagnostic runs**,
not repeated comparative throughput benchmarks.

| Healthy reference | Metric ACKs present | Log ACKs present | Span ACKs present |
|---|---:|---:|---:|
| Native buffered WAL | 1,000,000 / 1,000,000 | 1,000,000 / 1,000,000 | 30,000 / 30,000 |
| Synchronous WAL | 1,000,000 / 1,000,000 | 1,000,000 / 1,000,000 | 30,000 / 30,000 |

The synchronous healthy reference used **701,440,877 raw protobuf bytes** including
589,238,578 log bytes. The deterministic corpus has 100 tenants, tenant-0 owns
half the requests, 1% of log payloads are 4 KiB pseudorandom hex and other payloads
are repeated cart text; 250 incident requests generate 25,000 error logs, 500 error
spans and 1,250 elevated metric points. The fixture seed, exact timestamps, source
hashes and image references are in the [curated report](reports/bd209e76f1ee4eacb0cdfb16d8d1381c.json).

| Synchronous source admission | Samples | HTTP batch p50 | HTTP batch p99 | Raw/gzip source bytes |
|---|---:|---:|---:|---:|
| Metrics | 1,000 batches | 3.607 ms | 13.391 ms | 23.047× |
| Logs | 1,000 batches | 7.705 ms | 17.377 ms | 17.027× |
| Traces | 1,000 batches | 3.782 ms | 12.206 ms | 5.122× |

HTTP duration excludes encoding and journal fsync and does not measure per-record
latency, query visibility or physical durability. Timing uses Go monotonic elapsed
time; nanosecond representation does not establish nanosecond accuracy. Mean,
p95/p99.9 and raw byte totals remain in the report.

During the healthy synchronous **publication phase**, sampled backend CPU was
**59.077 core-seconds**, average **26.656% of one core**; publisher/reader added
**19.823 core-seconds**. Mean/peak aggregate memory was **1,279.114 / 1,936.730 MiB**.
Backend Docker block counters reported **0 read bytes** and **221,921,280 write
bytes** during the sampled window; this does not establish physical-cold
reads. Device IOPS, I/O latency and queue depth were unavailable through these
Docker counters. Volume allocation grew **8,818,688 → 143,015,936 bytes**, while
logical regular-file length was **2,691,239,488 → 2,707,834,540 bytes**, including
prior control/metadata and sparse/preallocated files. This is neither a codec
compression ratio nor a continuous transient-space peak. Native codec compression
remains unavailable; gzip above measures only source transport.

The buffered crash is a failed result: **30 / 17,310 span ACKs missing**; all
577,000 metric and 548,000 log ACKs survived. It is retained separately, not
qualified by the synchronous reference. See [findings](../docs/FINDINGS.md).

## Remaining limits and future tests

This level-3 native local path does not cover HA/operator scaling, quorum or disk
loss, partitions, rolling upgrades, independent restore, retention/TTL reclamation
or sustained compaction/pressure. No cluster topology is claimed from a single
monolith. Trace scope/state/type losses remain documented even when selected
logical values pass. The [four-platform matched-input comparison](../docs/COMPARISON.md) records all healthy and failed outcomes; no winner follows from these one-off paced runs.

The synchronous crash case preserved **941,000 / 941,000 metric ACKs**,
**966,000 / 966,000 log ACKs** and **28,230 / 28,230 span ACKs**. The remaining
59,000 metric, 34,000 log and 1,770 span records had ambiguous/unacknowledged
requests and were absent at the verification cut; no replay occurred. Old/new
visibility recovered in **14.625 seconds**, including the ten-second outage.
This configuration's result does not erase the default-buffered omission.

A short [native incident-query screen](reports/OPENOBSERVE_QUERIES.json) after both
healthy/recovery gates returned the correct counts in all **99 queries**. Each
query had three fresh-worker first executions and 30 warm executions. SQL result
cache was disabled; engine and OS caches were retained. These are within-profile
diagnostics, **not physical-cold queries or a cross-platform winner**.

| Incident query | Correct result | Median fresh-worker first | Median warm |
|---|---:|---:|---:|
| Tenant-0 error logs | 25,000 logs | 21.178 ms | 9.292 ms |
| Tenant-0 error spans | 500 spans | 6.906 ms | 6.294 ms |
| Tenant-0 slow metric points | 1,250 points | 72.082 ms | 51.521 ms |

Timings cover HTTP request/response body, excluding source encoding and result
parsing. Per-trial observations, source hashes and sampled CPU/memory/disk/network
counters remain in the report; short-lived worker intervals have incomplete
utilization deltas. Dataset, stored fixtures and warmed server state remain the
same across these trials. Native storage compression and device I/O latency are
still unavailable. Repeated alternating cross-platform performance trials are outside this completed bounded level-3 screen and remain unrun.

## Final whole-platform Grafana result

The [native Grafana profile](deploy/grafana/) reconciled the same healthy
1,000,000 metrics / 1,000,000 logs / 30,000 spans. The ten-second collector
crash recovered selected old/new reads in 12.026 seconds, but full trace audits
first omitted 6,693, then 20,370 ACK spans. A later retained-history audit found
all 947,000 metric / 949,000 log / 28,410 span ACKs, without replay or reset.
The original availability failure remains failed. Historical Loki query-window
recovery and a negative time-filtered Tempo lookup are documented separately.
All native profiles are stopped with their data retained; no destructive teardown
is qualified. See the [comparison and remaining boundaries](../docs/COMPARISON.md).

### Native observer activation — 2026-12-05

The whole 161-line Python observer and its three borrowed source links are retired.
The tracked Rust source also serves ClickStack multi-instance, Pinot delivery and
SlateDB fencing through explicit local source links. Each borrower materializes
regular copies and builds in its own ignored `.build/`; no sibling generated files
or Makefile is used. Actual controller routing fixtures verify that the selected
Unix socket reaches both observation and child commands, including when the current
Docker context points elsewhere.

All four local builds passed fmt, Clippy, Unix HTTP/process fixtures and controller
endpoint checks. Each final Docker capture recorded six frames and five samples
from its exact owned fixture actor, verified at 64 MiB / 250 mCPU. Intentional
SIGTERM returned 1 and preserved its failure receipt. These captures shared the
Docker VM with Garage recovery and establish observer correctness only. All
139 frozen original raw/curated inputs across the four examples retained their
hashes. The [activation audit](reports/NATIVE_RESOURCE_OBSERVER.json) preserves
per-caller raw paths/hashes, prior binary captures, review fixes and remaining limits.

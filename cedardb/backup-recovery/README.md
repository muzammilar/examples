# CedarDB backup and process recovery versus PostgreSQL

## Quick start

1. `make docker-up` — build the local Go workload and start the two isolated database services.
2. `make up` — seed one million deterministic orders per backend, then verify every body.
3. `make test` — run controller checks and full retained-data reconciliation.
4. `make down` — stop the example, retaining its volumes and witness histories.
5. `make docker-down` — remove owned infrastructure/state, preserving ignored result journals.

Docker Compose, a local Unix Docker API and the repository's `nix develop` C++
toolchain are required. Run `EXAMPLES_LOAD_DOTENV=0 nix develop` from the repository
root before entering this directory. No host Go compiler is needed. No host ports
are exposed. The example contains
its own Go source, Dockerfile, module pins, deployment, oracle and controllers.
Both backends have 4 CPUs / 6 GiB from startup. Each independent writer/reader
has 1 CPU / 512 MiB. They share a Docker VM; this is not independent-host HA.

The five commands were also run separately against a fresh fixture on
2026-11-21: **2,000,000 seeded rows** passed complete body verification and native
duplicate/missing-key controls. Setup took **61.30 s**, tests **95.32 s**, and
both cleanup steps exited successfully. No example containers or volumes remained;
unrelated resources were retained. See [LIFECYCLE_RESULTS.json](reports/LIFECYCLE_RESULTS.json).
Use `make cli SQL='SELECT count(*) FROM orders'` for a bounded, captured CedarDB
query through the managed workload service. It is not an interactive SQL terminal.

[Analytical contention under concurrent appends](projects/analytical-contention/docs/HTAP.md) extends this same
infrastructure with `make benchmark-htap`: a fixed million-row aggregate, alone
and alongside independent live writers/readers. Its qualification/results are
tracked separately from the recovery cohort below. The completed 12-cell cohort
retained all **109,580 historical ACKs**. For this fixed aggregate, median query
throughput was **3.33×** PostgreSQL alone and **2.69×** under live traffic;
PostgreSQL used less charged memory. See the trial spread, resource costs and
UTC/monotonic timing audit in that report.

[Transactional updates and delete/reinsert](projects/transactional-mutations/docs/MUTABLE.md) add a separate Go
workload over data that analytical queries actually read. Four **million-row**
healthy/SIGKILL cases verify **2,972 ACKed transactions** with zero loss or
wrong/partial rows. The [sustained 12-cell comparison](projects/transactional-mutations/docs/MUTABLE_BENCHMARK.md)
verifies another **108,440 ACKs** and 83,243 complete analytical results. CedarDB
median query throughput is **3.29×** PostgreSQL alone and **3.03×** under live
mutations; PostgreSQL uses less charged memory. See the automatic-statistics
preparation and warm-cache limitations, per-trial distributions and complete
CPU/memory/compression/disk/I/O costs. These are separate from the append-only
results above.

Run operational cases before cleanup, one command at a time:

```sh
make graceful
make crash
make backup
# Or run all three serially against both backends:
make test-production
```

`ROWS=1000000` and `RATE=50` are overridable. These are bounded live operational
observations, not saturation or sustained-capacity measurements. Read/write
actors run independently through the outage or native online backup. A stopped
single instance is expected to be unavailable. The final verifier checks every
old/new body against an independent controller oracle and the durable Go witness,
not just counts.
New histories never reuse IDs. Verified CSV exports are removed only after proof
metadata is fsynced; failed exports and histories remain evidence.

## Project directories

Each project keeps its own controllers, tests, guides and reports together.
The root owns common deployment, builds and raw evidence.

| Project | Directory | Parent Make target |
|---|---|---|
| [Analytical contention](projects/analytical-contention/README.md) | `projects/analytical-contention/` | `benchmark-htap` |
| [Transactional mutations](projects/transactional-mutations/README.md) | `projects/transactional-mutations/` | `test-mutable` |

`make report-mutable-functional` curates four selected mutable recovery cases and
a separate short diagnostic into that project's `CPP_MUTABLE_RESULTS.json`.
Its [report workflow](projects/transactional-mutations/README.md#curate-functional-recovery-and-short-diagnostics)
retains original reports and explicitly identifies different fixture generations;
it does not publish a new performance comparison.

### Native controller migration

The parent-owned [C++ controller](deployment-controller/) links the common
lifecycle, resource sampler, append oracle and the two project-local controllers.
Go remains the application/workload language. The 15 original Python files
(5,264 lines) were verified against their baseline hashes and removed from the
checkout. They remain available in the [Git baseline at `29ee99f`](https://github.com/muzammilar/examples/tree/29ee99f/cedardb/backup-recovery);
original published reports and raw evidence remain unchanged. The Make lifecycle
uses C++ without a Python shim. Three fresh non-author reviews,
strict LLVM 22 builds and ASan/UBSan checks preceded native validation. The
10,000-row fixture passed the five-command lifecycle, separate retained-state
setup/test and repeated cleanup, six append recovery cases and four transactional
mutation cases. Those first-cycle results remain bound to their tested source at
`29ee99f`. The restored functional-report CLI also passed a second fresh
10,000-row lifecycle: four healthy/crash cases verified **3,164 acknowledged
transactions**, and the four short diagnostic cells verified another **1,361**,
with zero acknowledged loss or wrong/partial bodies. The
[separate native report](projects/transactional-mutations/reports/CPP_MUTABLE_RESULTS.json)
preserves both historical failed/invalidated cases. Each diagnostic cell used
2 seconds of warmup and 10 seconds of measurement; this is harness validation,
not a sustained performance comparison. Final offline checks passed after Python
removal, including ASan/UBSan (**18.35 s**). Teardown and repeated teardown passed;
independent native listings found no owned containers, volumes or network and
confirmed both unrelated kind control-plane containers remained. These second-cycle results are separate
from the first-cycle numbers below.

The [new C++ recovery results](reports/CPP_VERIFIED_RESULTS.json) record **5,675
acknowledged appends with zero missing required ACKs** across six cases. The four
[mutation cases](reports/CPP_MUTATION_SMOKE_PASS1.json) verified **3,129
acknowledged transactions with zero acknowledged loss**. These are bounded
correctness/recovery checks, not new throughput rankings.

| Backend | Case | Writer ACKs | Longest writer success gap (s) | Observed DB CPU (core-s) | Sampled charged memory max (MiB) | DB allocated after (MiB) |
|---|---|---:|---:|---:|---:|---:|
| CedarDB | Graceful stop | 688 | 5.565 | 1.740 | 143.55 | 1540.38 |
| CedarDB | Crash | 701 | 5.563 | 1.811 | 123.36 | 1541.45 |
| CedarDB | Backup/restore | 1428 | 0.040 | 4.269 | 155.54 | 1541.45 |
| PostgreSQL | Graceful stop | 691 | 5.483 | 0.561 | 129.25 | 42.02 |
| PostgreSQL | Crash | 698 | 5.565 | 0.610 | 79.18 | 42.24 |
| PostgreSQL | Backup/restore | 1469 | 0.045 | 1.353 | 98.03 | 58.72 |

Success gaps include pacing/reconnect and the deliberate five-second outage;
they are not precise failover times. CPU covers sampled intervals, memory includes
charged cache, and allocated bytes include catalog/index/WAL/ballast files. Native
compression, per-device disk read/write bytes and operations, network counters,
sampling gaps and backup RPO remain separately scoped in the JSON. Initial exports
from both backends matched at **2,726,499 CSV bytes**, **589,691 gzip bytes**
(**4.624× CSV compressibility**, not engine compression). Host-controller and
whole-VM costs are not fully measured; a sanitizer rebuild overlapped the bounded
mutation checks. The second-cycle functional checks also overlapped a sanitizer
build; that build finished before the short diagnostic cells. Two unrelated kind
control-plane containers remained running. No uncontended performance comparison
is claimed.

The CSV dependency is the 289 KB single-header `csv-parser` 2.3.0, pinned to commit
`105b44d819a37d9329df16ca4417c3b3f6c2ad98` and verified by SHA-256 in CMake.
It is downloaded only into ignored `.build/controller/dependencies/`. JSON, hashes,
compression, HTTP and process handling use nlohmann JSON, Boost and zlib; no cloud
SDK or credentials are needed. CSV verification streams rows and checks every
declared non-null field; counts are not the oracle.
The filename API uses bounded moving memory-map windows. The rejected stream API
corrupted fields at a 10 MB boundary; the [migration findings and regression](docs/CONTROLLER_MIGRATION.md)
retain that failure separately from database results.

Each canonical checkout receives its own hashed Compose project, local image
names, volumes, network and task names. Docker's endpoint must be an explicit
local Unix socket and is pinned before mutations. Images are recorded by immutable
ID after a source-input-checked build. The binary also embeds its own controller
source manifest and refuses to attribute a different source tree to that build.
Raw CLI captures, pending task identities, histories and failed outcomes stay in
ignored `results/`; generated binaries/dependencies stay in `.build/`.

An interrupted infrastructure creation or task launch may leave a durable
`bootstrap-intent.json` or a `tasks/*.json` receipt marked `launching`.
Inspect the recorded project, endpoint, exact task name and native container ID,
then inspect that task's logs, mounts and database state before recovery. A failed
CLI/deadline does not establish that the task did nothing. Do not delete receipts
to rerun setup or replay an ambiguous seed/mutation. Unreceipted or replaced native
resources require manual inspection; the controller deliberately refuses adoption.
Interrupted storage teardown uses a durable intent and archive reservation;
retry `make docker-down` against the same owned resources and evidence. Missing
witnesses or replacement resource identities block deletion.
Recorded reader or writer mismatches block later reconciliation and teardown.
The offline checks cover both `make down` and `make docker-down` with a cached
shutdown proof. A mismatch leaves the journals intact and blocks workload export,
database stop and storage deletion.

`make check-controls` builds and runs offline oracles, report gates and native-tool
fakes, without starting Docker. The explicit read-only replay commands are:

```sh
.build/controller/cedar-controller analytical-replay results/htap/<cohort>
.build/controller/cedar-controller mutable-cohort-replay results/mutable-benchmark/<cohort>
.build/controller/cedar-controller mutable-replay results/mutable/<case>
.build/controller/cedar-controller mutable-replay results/mutable/<case> --archive
```

Historical replay keeps original source hashes and qualifications, marks unverified
resource epochs, and cannot establish current-source qualification or a new
performance winner. New recovery publication uses `reports/CPP_VERIFIED_RESULTS.json`
so that the original `VERIFIED_RESULTS.json` remains unchanged.
`--archive` requires the recorded pre-teardown archive receipt and verifies those
exported bodies/receipts against it; it does not requalify historical readers.


## Durability and backup boundaries

CedarDB Community Edition **v2026-11-18** supports `BACKUP ALL TO` without an
Enterprise key: the capability probe created a native backup containing its
database and WAL files and one known row. The million-row Go COPY probe also
completed. The [measured cohort below](#measured-operational-results) now covers
six live graceful/crash/backup cases, restored read-only transactions, full body
readback, and native duplicate/missing-key controls. Seven host controller tests
and the Go descendant-cancellation test pass.

The driver forces and verifies `async_commit=off` on every CedarDB connection.
The default may be asynchronous on consumer disks. PostgreSQL uses synchronous
commits, fsync and full-page writes. Neither Docker process-crash testing nor
one-host copies establishes physical power-loss durability.

Backups run under traffic, then are copied into new, example-owned restore
volumes. The original backup is mounted read-only during cloning. All seed rows
and pre-backup ACKs must survive; later ACKs are counted separately as snapshot
RPO. A fresh process is not a fresh dataset: repeat `make up` to verify retained
state, without reloading it. Keep failed native storage until it is reconciled.

The resource recorder saves native CPU/memory/block-I/O samples at about 1 s,
including unavailable samples. CPU reset intervals remain explicit gaps. Native
cgroup peak/counter snapshots, database disk usage, driver process CPU/RSS,
full-output bytes and off-path CSV gzip costs supplement the series. Export gzip
measures corpus compressibility, not native engine compression.

## Operational gotchas

- The database/backup volumes are separate Docker volumes on **one physical host**.
  These copies do not qualify host loss, independent-disk failure or site recovery.
- CedarDB CE allows table ownership but gates `GRANT` behind Enterprise (observed
  SQLSTATE `0A000`). Its actors use a non-superuser `orders_owner`; reader and writer
  cannot have separately granted table privileges in this free edition. PostgreSQL
  uses separate limited reader/writer roles and a replication-only `backup_agent`.
- Restored connections use explicit `BEGIN READ ONLY`; negative writes must fail
  with SQLSTATE `25006` or `42501`, followed by complete unchanged-body verification.
- `pg_basebackup` needs an authenticated **replication** HBA rule, not only a normal
  database login. The checked-in init script and repeatable configuration path
  install/reload that rule and inspect `pg_hba_file_rules`. The original rejected
  attempt is preserved as a failed case; its source data was fully reconciled.
- Setup/clone/backup utilities have 1 CPU / 512 MiB caps and report native
  CPU/RSS/cgroup counters. Helper cancellation kills its own process group so
  descendants cannot keep a timed-out copy alive. No unrelated process is signaled.
- Failed fixtures are not reseeded. Fix and reconcile retained state before
  deleting storage. A successful `docker-down` marks an intentionally destroyed
  fixture; a subsequent lifecycle gets a new generation while older journals remain.
- `make report` validates recorded source hashes, budgets and a common workload
  image. Run it after `make test-production` and before infrastructure cleanup.

## Research and limits

- [CedarDB release notes](https://cedardb.com/docs/releases/) introduce native backups in the pinned November release.
- [Backup API](https://staging.cedardb.com/docs/references/utility/backup/) specifies online backup and same-version restore; the current stable documentation URL was unavailable during research, so the API is also checked against the actual pinned image.
- [Write caching](https://cedardb.com/docs/references/writecache/) documents hardware-dependent defaults and `async_commit=off`.
- [Configuration](https://cedardb.com/docs/references/configuration/) describes startup worker and memory budgets.
- [Feature roadmap](https://cedardb.com/docs/roadmap/) still lists read replication/automatic failover as planned; no invented CedarDB cluster is deployed.
- [CedarDB SQL compatibility](https://cedardb.com/docs/compatibility/sql_features/) identifies Enterprise privileges and supported read-only transactions.
- [PostgreSQL base backups](https://www.postgresql.org/docs/17/app-pgbasebackup.html) and [HBA rules](https://www.postgresql.org/docs/17/auth-pg-hba-conf.html) describe the replication connection and reload/inspection behavior.
- [Pinned pgx source](https://github.com/jackc/pgx/blob/v5.7.6/pgconn/pgconn.go) implements native COPY/cancellation. CedarDB's engine is closed source; its shipped entrypoint was inspected and executes the native process as PID 1.

This initial scope does not qualify disk replacement, network partitions,
resource exhaustion, upgrades, backup interruption, arbitrary SQL isolation
anomalies, cold-cache queries or performance winners. Native CedarDB physical
backups and PostgreSQL streamed base backups have different implementation and
recovery boundaries; compare measured outcomes, not backup file counts.


<!-- verified-results -->

## Measured operational results

**2026-11-21**, generation `0302eb85e7db4c379f476523b444c8b4`: **1,000,000 seeded orders per backend**, 10,000 customers, 256-byte synthetic payloads. Six serial cases at equal **4 CPU / 6 GiB** database caps; independent **1 CPU / 512 MiB** actors, maximum 50 requests/s each. These are short operational observations, not capacity benchmarks or repeated-trial latency rankings.

The input stream contains **274,666,790 CSV bytes per backend**, reconstructed from the deterministic encoder (without header/protocol framing). Each row has 256 payload bytes; persisted size and allocated space are measured separately.

The fixture also preserves **6 earlier successful histories** from qualification refinements. The table selects the newest case per backend/action; runtime source hashes, workload image and resource budgets match across those six cells.

All six cases passed complete seeded/live body reconciliation and offline latest-read lower-bound checks. Graceful stops exited 0; SIGKILL targets exited 137 and restarted with retained volumes. The unrelated backend did not restart. Counts below include connection and shutdown errors; ACK totals are cumulative within each backend's fixture. Ambiguous writes remain separate from ACKs, including when their bodies appear after recovery.

| Backend | Case | Historical live ACKs | Write fail | Write ambiguous | Read fail | Longest write/read success gap s |
|---|---|---|---|---|---|---|
| cedar | backup | 8598 | 0 | 0 | 0 | 0.065 / 0.042 |
| cedar | crash | 5674 | 181 | 1 | 182 | 5.646 / 5.710 |
| cedar | graceful | 5005 | 184 | 1 | 186 | 5.707 / 5.799 |
| postgres | backup | 8507 | 0 | 0 | 0 | 0.145 / 0.031 |
| postgres | crash | 5569 | 276 | 1 | 178 | 5.564 / 5.566 |
| postgres | graceful | 4895 | 176 | 1 | 177 | 5.545 / 5.546 |

The restart cases deliberately hold the only instance down for **5 seconds**. Success gaps include that hold, pacing and reconnection; they are not leader-election time or independent-host failover. Successful and failed request latency remain separate in the JSON.

| Backend | Case | Actor | Baseline n; p50/p99 ms | Recovered n; p50/p99 ms |
|---|---|---|---|---|
| cedar | backup | writer | 252; 4.692 / 7.426 | 264; 4.784 / 8.931 |
| cedar | backup | reader | 252; 5.326 / 6.542 | 265; 5.353 / 6.564 |
| cedar | crash | writer | 265; 4.197 / 7.985 | 250; 4.111 / 7.966 |
| cedar | crash | reader | 265; 5.483 / 10.009 | 250; 5.548 / 6.383 |
| cedar | graceful | writer | 264; 4.147 / 11.726 | 264; 4.160 / 4.753 |
| cedar | graceful | reader | 263; 5.388 / 11.230 | 264; 5.339 / 9.033 |
| postgres | backup | writer | 259; 0.676 / 5.960 | 257; 0.589 / 3.106 |
| postgres | backup | reader | 259; 0.434 / 2.310 | 257; 0.438 / 1.681 |
| postgres | crash | writer | 256; 0.512 / 2.387 | 260; 0.644 / 2.161 |
| postgres | crash | reader | 256; 0.446 / 1.859 | 259; 0.655 / 2.407 |
| postgres | graceful | writer | 257; 0.535 / 2.827 | 262; 0.824 / 2.371 |
| postgres | graceful | reader | 257; 0.401 / 1.924 | 262; 0.599 / 2.143 |

Request clocks bracket connection/configuration when needed, SQL and body validation. Writer intent fsync occurs before the request timer; final ACK journal sync is outside it. Phase rates include pacing/witness costs. Paired reads fetch one rotating seeded key and the newest key; these fit in memory and do not qualify cold storage.

| Backend | Case | Observed CPU core-s | Mean CPU (1 core=100%) | Charged memory mean/max MiB | Native peak since last start MiB | DB allocated MiB |
|---|---|---|---|---|---|---|
| cedar | backup | 51.366 | 61.4% | 788.0 / 799.3 | 805.8 | 1604.8 |
| cedar | crash | 13.428 | 31.6% | 633.8 / 712.4 | 719.2 | 1604.8 |
| cedar | graceful | 15.678 | 37.0% | 632.5 / 900.2 | 710.2 | 1603.9 |
| postgres | backup | 3.889 | 4.6% | 401.3 / 402.8 | 886.9 | 651.3 |
| postgres | crash | 2.078 | 4.9% | 244.6 / 400.6 | 401.4 | 666.4 |
| postgres | graceful | 2.011 | 4.7% | 242.6 / 402.4 | 401.3 | 666.1 |

| Backend | Case | Observed read MiB / MiB/s | Observed write MiB / MiB/s |
|---|---|---|---|
| cedar | backup | 24.746 / 0.296 | 108.199 / 1.294 |
| cedar | crash | 35.879 / 0.972 | 7.180 / 0.194 |
| cedar | graceful | 35.840 / 0.944 | 11.059 / 0.291 |
| postgres | backup | 0.000 / 0.000 | 0.789 / 0.009 |
| postgres | crash | 0.000 / 0.000 | 0.184 / 0.005 |
| postgres | graceful | 0.000 / 0.000 | 0.000 / 0.000 |

Per-device kernel block counters, not logical query bytes or proof of physical host traffic. Docker Desktop sharing/cache can move I/O outside a container. Native io.stat operation counters remain in snapshots; Docker API IOPS/latency/queue fields are unavailable on this cgroup-v2 runtime rather than zero.

CPU values cover observed counter intervals, not complete CPU totals across crashes. **Historical measurement limitation:** the Python sampler excluded decreasing counters but did not bind samples to a native process-start identity. If a restarted process's counter had already exceeded the previous sample, it could include an invalid cross-restart delta. The historical reports' claim that all restart intervals were excluded is therefore unproven; retain their numbers as recorded, but do not use affected intervals to rank systems. Initial/final partial intervals are also absent. Native memory peaks are lifetime-since-start counters, not per-phase peaks; sampled means/maxima cover the case. Database bytes include catalog/index/WAL data. Shared backups are counted once in the disk series; restore copies, actor peaks, native client CPU/RSS, controller costs, per-device I/O bytes/rates and phase summaries are retained in [VERIFIED_RESULTS.json](reports/VERIFIED_RESULTS.json). Raw samples/history remain ignored under `results/`.

**Historical gzip CPU limitation:** the Python verifier measured process CPU while
its sampler thread could also run. Those recorded gzip CPU values may therefore
include observer work; they are not isolated codec CPU and remain unchanged.
The C++ verifier uses the calling thread's CPU clock and records the zlib runtime
version separately. This does not retroactively correct or requalify old numbers.


**cedar restore:** 1,000,000 baseline rows and **5,951 pre-backup ACKs** verified, **0 required missing**. **2,609 later source ACKs** were outside the restored snapshot at case end: measured snapshot RPO, not source data loss. Writes to the restore session were rejected and its complete body remained valid. The archive is mounted read-only for cloning; the database opens a separate verified copy on fresh owned storage.

**postgres restore:** 1,000,000 baseline rows and **5,854 pre-backup ACKs** verified, **0 required missing**. **2,591 later source ACKs** were outside the restored snapshot at case end: measured snapshot RPO, not source data loss. Writes to the restore session were rejected and its complete body remained valid. The archive is mounted read-only for cloning; the database opens a separate verified copy on fresh owned storage.

**Native CedarDB visible-column cold statistics after load:** 287,925,840 uncompressed / 272,416,544 encoded / 50,933,760 compressed bytes, combined **5.653×** at that layer; codecs/encodings and per-column values are in the JSON. Internal transaction columns are excluded. These are native reported bytes, not the CSV or complete database directory.

**PostgreSQL payload storage after load:** 1,000,000 cells, 260,000,000 pg_column_size bytes, codec NULL (not compressed). This includes value headers and is a different layer from CedarDB's cold-column statistics.

A post-case file audit explains the larger CedarDB whole-store footprint: `db.ballast` occupied about **1 GiB**, two `db.wal.*` files about **256 MiB each**, and `db.0_0` about **49 MiB**. PostgreSQL's `base` directory was about **347 MiB** and `pg_wal` about **288 MiB**. These are allocated-file observations at audit time, not compression ratios or claims about the purpose/reclamation of undocumented files. Raw paths/bytes are retained in the JSON.

One final verified source export in this cohort contained **277,057,657 bytes**; its streamed gzip level 1 output was **61,241,492 bytes**, ratio **4.524×**. This is CSV compressibility, not engine compression. Native CedarDB cold-column codec/byte statistics and PostgreSQL payload compression/storage statistics are separately recorded; their layers and coverage differ. Gzip CPU/wall costs are timed without file/hash work; native automatic-compression CPU remains mixed into whole-container costs.

Development evidence remains separate: the original remote-replication authentication failure stays failed; all source ACKs were independently reconciled afterward. Enterprise-only GRANT and the unrelated host-variable routing probe remain documented limitations/failures. Setup's null-IOPS postprocessor error was repaired from preserved raw samples without reloading data; its original failure is retained. Earlier development CLI CPU percentages used incompatible timing boundaries and are excluded from this qualification; final clients use matched main-window CPU/wall deltas.

Remaining: disk loss/EIO/full-disk, partitions, pressure, upgrade/rollback, interrupted backup, schema/transaction anomaly workloads, sustained repeated benchmarks and genuine cold-cache behavior. A correctness/recovery pass does not establish complete production readiness.

<!-- /verified-results -->

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Capture explicitly prepared planner statistics and query plans for both backends before further comparisons.
- [ ] If performance work is selected, compare single/batch/bulk ingestion and separately prepared cold/warm queries at the agreed depth.
- [ ] Test bounded storage/IO/memory pressure, including db.ballast/WAL growth, interrupted backup and supported upgrade paths.
- [ ] Keep these single-node deployment/recovery observations distinct from unsupported native clustering/HA claims.

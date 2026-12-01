# DuckDB Iceberg maintenance

Native compaction, snapshots, conflict handling and rejected operations.

This is a project within the [parent lab](../../README.md). The parent owns
the Docker infrastructure, workload image builds, lifecycle guards and ignored
raw evidence. This directory groups this project's controllers, offline tests,
guides and compact reports; it does not create a second independent cluster.

## Quick start

Run these commands from this directory. They delegate to the parent lab's
lifecycle and preserve its ownership and failed-evidence guards. Experiments
are currently paused; these commands document the existing workflows.

1. `make docker-up` — prepare the parent lab infrastructure.
2. `make up` — build/configure the lab workload.
3. `make test` — run this project's selected scenario.
4. `make down` — stop/remove the workload as documented by the parent.
5. `make docker-down` — remove the parent lab's owned infrastructure.

## Files

- `scripts/`: project controllers and report generation.
- `tests/`: offline tests, when present; run the parent lab's controller checks.
- `docs/`: detailed procedures and limitations, when present.
- `reports/`: compact tracked measurements, when present.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Offline audit corrections

The native CLI controller now inspects its returned immutable container ID after
creation. A reused name cannot redirect later inspection or failure cleanup to
a replacement container. A collision found before any launch attempt also cannot
authorize stopping that existing actor. Resource shutdown and survivor checks
still run after either failure. Focused offline controls cover these boundaries;
the historical reports and failed attempts are unchanged, and no live run was
repeated for this correction.
The offline maintenance probe also checks every result-path ancestor before
creating its run directory, so a linked `maintenance-current` parent cannot
redirect evidence writes or bind mounts outside the owned results tree.
The probe's complete-row, version and compaction checks now raise explicit
failures instead of relying on Python assertions. Optimized Python cannot
disable the correctness oracle. This is a harness correction, not a claim that
the recorded historical runs used optimization or returned wrong data.

## Guides

- [Duckdb Conflicts](docs/DUCKDB_CONFLICTS.md)
- [Duckdb Maintenance](docs/DUCKDB_MAINTENANCE.md)
- [Duckdb Rejections](docs/DUCKDB_REJECTIONS.md)
- [Duckdb Versions](docs/DUCKDB_VERSIONS.md)

## Native body and version oracle

`make build-body-oracle` builds the project's C++20 read-only checker under
`.build/body-oracle/`. `make check-body-oracle` runs focused controls offline.
It requires CMake 3.25+, nlohmann JSON 3.12, OpenSSL 3 and Python 3.11+.
`duckdb_maintenance.check_rows`, `live_files` and `verify` keep their Python APIs
and delegate to this source-bound executable. The executable and its library
carry separate compiled receipts. The adapter checks all four production inputs
and the binary before and after validation. The checker bounds evidence file
sizes, rejects linked ancestry and rechecks the hashes of the parsed bytes.

The same executable renders the maintenance SQL plan (`maintenance-plan`).
Counts must be JSON integers, with
`1 <= customers <= rows <= 10000000` and `1 <= batch <= rows // 5`; table names
must match `duck_compact_` followed by 32 lowercase hex digits. The plan preserves
the pinned engine/extensions, local endpoints, batches and ACK files, rollback,
committed/no-op rewrites, retained snapshot read and negative-body rollback.
The controller retains its input errors and owns execution and evidence writes.
The composable `oracle_query` helper stays in Python for HTTP table expressions
and the conflict/rejection plans. Independent ClickHouse readback SQL and its
body verdict remain unchanged.

Offline replay matched the exact 15,553-byte plans from three successful native
maintenance runs and the complete current Python/native plan for partial final
batches and the upper row boundary. Two older failed plans retain their original
syntax/alias differences and failed reports. Conflict/rejection plan bytes also
match the original query helper. This qualifies rendering only; it adds no fresh
DuckDB, Docker or performance result. The existing row/batch limits can still
produce a large SQL plan when the batch is tiny; they are not a memory bound.

The checker evaluates the saved native SQL body aggregates and maintenance
artifacts. The existing SQL drives the body checks. The checker verifies rollback,
commit, retained/no-op snapshot identities, file and row counts, rewrite counters
and the pinned engine and extension records. It keeps snapshot IDs and counters
integral and rejects duplicate extensions, incomplete no-op counters and empty
table identities.

The same oracle now checks the conflict and rejection runs. It binds the stale
rewrite error to the exact competing snapshot IDs and checks both native rewrite
counters and all acknowledged seed and append intervals. Rejection checks verify
the native exit/error, unchanged v2 and v3 metadata, restored schema and exact
row bodies. Python still queries and saves the live REST catalog response. The
oracle checks that the published v2 table has the exact committed snapshot and
expected replacement file count.

Offline replay preserved the three successful maintenance verifier outputs and
two failed verifier outcomes across all five retained directories. Replay of 15
retained HTTP and scanner checks also matched 12 passing results and three wrong
answers. All original reports kept their recorded verdicts and bytes. A decoded
SQL row that violates the deterministic body contract raises `BodyMismatchError`.
Reporter, request, framing and transport errors stop the check with their own
diagnostics. Fresh Docker and performance runs remain pending for this port.

The conflict and rejection replay matched **2 conflict passes**, **4 rejection
passes** and **2 failed seed exits**. The baseline replay matched **3 authoritative
catalog receipts**, with **9 independent ClickHouse body captures** verified across
the three scenarios. All **295 original evidence files** kept their hashes.

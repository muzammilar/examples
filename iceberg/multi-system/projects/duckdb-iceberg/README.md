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

# Iceberg across DuckDB, ClickHouse and object storage

Each data path below has its own guide. This example uses isolated local Docker
Compose services; no cloud credentials or real AWS resources are needed.

| Data path | Guide | Entry point |
|---|---|---|
| DuckDB SQL → ClickHouse ↔ Iceberg | [HTTP application](projects/duckdb-clickhouse/http/docs/DUCKDB_HTTP.md) | `make duckdb-clickhouse` |
| DuckDB → Iceberg → DuckDB/ClickHouse | [Native DuckDB maintenance](projects/duckdb-iceberg/docs/DUCKDB_MAINTENANCE.md) | `make duckdb-maintenance` |
| ClickHouse → Iceberg; hot/cold archive handoff | [Architecture guide](docs/ARCHITECTURES.md) | `make test ARCH=ch-archive` |
| DuckDB → Iceberg archive | [Architecture guide](docs/ARCHITECTURES.md) | `make test ARCH=duck-archive` |
| Three ClickHouse shards, three copies per shard, backed by Iceberg | [Architecture guide](docs/ARCHITECTURES.md) | `make test ARCH=ch-sharded` |
| Storage, compactor and cold recovery | [Recovery notes](projects/cold-storage-recovery/docs/COLD_STORAGE.md) | See the guide's individual targets |
| Previous native ClickHouse connector failures | [Preserved findings](projects/duckdb-clickhouse/clickhouse-scanner/docs/DUCKDB_CLICKHOUSE_FINDINGS.md) | `make duckdb-clickhouse-native` |

We replaced `clickhouse_scanner` after successful native-connector queries returned
wrong answers on a two-million-row fixture. The [rejection, measured counts and
replacement results](projects/duckdb-clickhouse/README.md#why-we-replaced-clickhouse_scanner)
are preserved together; the default route now uses HTTP.

## Quick start

Run from this directory with Docker Compose v2, Make and Python 3.11+.
Allow at least 20 GiB Docker RAM and 12 GiB free disk for the complete lab.
For the HTTP-only isolated variant, first run `export LAB_VARIANT=http`.

1. `make docker-up` — create the example's storage infrastructure.
2. `make up` — build the local workloads and start the selected services.
3. `make test` — run the selected example's correctness checks.
4. `make down` — remove the application containers; retain infrastructure/state as documented.
5. `make docker-down` — delete only this lab's infrastructure and owned volumes.

Existing failed fixtures have preservation gates. Do not reset them or bypass
cleanup guards. Raw evidence stays under ignored `results/`; builds stay under
ignored `.build/`. No new performance experiments are being run during cleanup.

## Project directories

Each project keeps its own controllers, tests, guides and reports together.
The root owns common deployment, builds and raw evidence.

| Project | Directory | Parent Make target |
|---|---|---|
| [DuckDB → ClickHouse ↔ Iceberg](projects/duckdb-clickhouse/README.md) | `projects/duckdb-clickhouse/` | `duckdb-clickhouse` |
| [DuckDB Iceberg maintenance](projects/duckdb-iceberg/README.md) | `projects/duckdb-iceberg/` | `duckdb-maintenance` |
| [Cold storage recovery](projects/cold-storage-recovery/README.md) | `projects/cold-storage-recovery/` | `cold-storage` |
| [Iceberg manifest interoperability](projects/manifest-interop/README.md) | `projects/manifest-interop/` | `manifest-io` |
| [Compactor recovery](projects/compactor-recovery/README.md) | `projects/compactor-recovery/` | `compactor-crash` |


## Directory map

```text
projects/
  duckdb-clickhouse/       HTTP and native-connector paths
  duckdb-iceberg/          Maintenance, conflicts and snapshots
  cold-storage-recovery/  Archive and storage recovery
  manifest-interop/       Cross-engine manifest checks
  compactor-recovery/     Compactor crash and recovery
  # Each contains its own scripts/, tests/, docs/ and reports/ as applicable.
app/                      Docker-built workload and native DuckDB runner
config/                   Database settings and contracts
   contracts/
deploy/                   Compose files and network-fault helper
   compose/
scripts/                  Common lifecycle, preservation and build helpers
tests/                    Common ownership and recovery-unit tests
docs/                     Lab architecture and unfinished-work plan
reports/architectures/    Compact architecture summaries
workloads/                Tracked source links and compactor upload gate
```

Read [the architecture guide](docs/ARCHITECTURES.md) for ports, resource limits,
measured results, limitations and scenario commands. The
[plan](docs/PLAN.md) records unfinished work. The root README is an index, not a
running log of every investigation.

The [C++ recovery reporter](scripts/recovery-operation-report/README.md) publishes
operation summaries for `make storage-crash` and `make compactor-crash` and can
replay retained journals offline. Those two fault targets require the reporter's
native build dependencies.

The native cleanup gate checks the fixture index, case metadata hashes and
complete case inventory before grouping cases by storage volume. Offline replay
matched four historical cases across two volumes and three current cases on
one volume. The C++ fingerprint and freshness checks reproduced both historical
volume receipts. Nine index and case hashes stayed unchanged. The current
compactor fixture still cannot qualify for cleanup because its required evidence
is missing. No live teardown ran during the migration.

The C++ lifecycle checks also bind full discovered container and network IDs,
catalog mounts and the retained storage identities. `docker-down` checks for
configured volume names outside the admitted inventory before removal. Eleven
historical before/after pairs and all 22 input hashes matched in offline replay.
The saved inspections were authentic. Discovery lists and the five historical
removal declarations were reconstructed for replay. The normal host controls
also refuse a missing closure record, a different catalog mount or a foreign
volume with the configured name.

The C++ gate selects the latest reverification and binds it to the recorded
case, storage volume and base result. Missing or failed latest attempts and
tied start times block cleanup. It also checks teardown receipts against the
exact intent and case manifest for each destroyed volume. Offline replay matched
four saved reverifications, including two whose original experiments remain
failed, and eleven teardown receipt pairs. All 42 input hashes stayed unchanged.
The replay used stored fixture stamps and case manifests. It ran without
rerunning catalog queries, body readbacks or live cleanup.

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Keep HTTP fault/recovery, ambiguous writes and additional data types as deferred work after the healthy two-million-row round trip.
- [ ] Extend native DuckDB compaction to continuous writers and process/catalog/S3 interruptions; verify committed snapshot state and retained source before cleanup.
- [ ] Qualify retention cleanup, committed deletes, partition evolution and independent reader observations during shard/replica operations.
- [ ] Preserve scanner wrong answers, manifest compatibility and cold-read memory failures in their existing projects; further diagnosis is optional and must not erase failed verdicts.

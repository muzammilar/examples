# Recent native controller review

2026-11-29. Three independent static reviews each made five passes. The correctness
review traced entry points and ownership, normal execution, interruption and retries,
test oracles, and counterexamples. The performance review covered hot paths, resource
bounds, observer overhead, benchmark accounting, and retained evidence. The code
quality review traced source ownership, duplication, language tooling, tests, and
whether proposed simplifications preserve behavior.

The reviewed paths were DuckDB/ZFS native boot and archive replay, Garage and the
shared Rust S3 workload, Iceberg maintenance and cold storage, and the completed
CedarDB, SlateDB, Pinot and Ozone migration paths. The review followed affected callers
and selected benchmark and failure paths. Planned migrations and other repository
examples still need review.

## Correctness and evidence

| Finding | Evidence and action |
|---|---|
| Garage cross-driver ownership | The Python teardown path could reach volume deletion when a Rust fixture used a different results path. The Rust-only Compose overlay now labels containers, volumes and the default network. The Python guard also checks older same-daemon ownership intents and bound completion receipts. [Controller](../../garage/s3-cluster/scripts/control.py) |
| DuckDB archive coverage | The earlier native binary accepted a two-row legacy disk export and header-only primary and standby exports with missing journals. The checker now requires independently witnessed replica coverage. The full 7,453,000-body retained replay still passes with the original 30,000-row fault RPO. [Archive checks](../../duckdb/zfs-recovery/docs/archive-replay.md) |
| Ozone process-group fencing | The minimal controller could reap its direct child before signaling the process group, releasing the PID reservation. The new runner keeps the leader waitable through fencing and bounds captured output. All 27 controls passed on ARM64 Linux and macOS. [Command runner](../../ozone/single-node/deployment-controller/src/command.rs) |
| Iceberg unsealed launch | DuckDB maintenance previously fell back to mutable name discovery after a detached Compose launch lost its response. It now records the unsealed observation and leaves the candidate gated. All 262 recovery unit tests passed. The historical scanner compactor's separate callback still needs a check. [Maintenance controller](../../iceberg/multi-system/projects/duckdb-iceberg/scripts/duckdb_maintenance.py) |
| Rust S3 fault evidence | A second staged `churn` invocation used to truncate its ACK journal. An exclusive journal claim now rejects retries before requests and preserves prior bytes. All 42 offline Cargo tests passed. Optional attempt records can still overwrite a required manifest value on key collision. Address that before exposing Rust fault targets. [Churn](../../object-storage/s3-workload/src/workload.rs) · [Reconciliation](../../object-storage/s3-workload/src/evidence.rs) |
| Native VM preflight | The native controller now validates the copied Ed25519 key with OpenSSH before disk creation. Each ARM64 suite passed four CTests, and the Linux regression rejects an invalid encoding that matched the former text check. The live smoke verified shutdown with Docker's stop timeout set to 25 s. [Handoff and key-preflight evidence](../../duckdb/zfs-recovery/reports/NATIVE_VM_LEGACY_LOCK.json) |

The final correctness pass withdrew a suspected DuckDB restart-name finding after
following the caller to Compose's container IDs.

## Performance bounds and measurement

These are source-derived bounds and evidence investigations. The review ran no new
performance measurements and does not revise published benchmark results.

| Finding | Evidence and action |
|---|---|
| SlateDB Kubernetes input envelope | The old 1,000,000-key batch could hold 976.6 MiB of values against a 768 MiB container limit. The workload now caps a writer at 250,000 rows, checks a 32 MiB batch estimate, sets a 64 MiB unflushed-write limit, and streams witness records. The bound still needs peak-memory validation on a live cluster. [Input guards](../../slatedb/writer-fencing/kv-workload/src/limits.rs) · [Workload](../../slatedb/writer-fencing/kv-workload/src/engine.rs) |
| Pinot Kubernetes full-read response | The original million-row corpus exceeded the 256 MiB client response cap. The new range reader verified 1,000,000 rows through a synthetic HTTP broker in 62 pages, with a maximum response of 5,176,331 bytes. The host verifier checks each journal body and retains three version-count bytes per order plus the active batch. It reuses the verified journal hash at sealing. Reports keep paged sweep latency separate from historical single-query latency. Real broker overhead and sweep cadence remain unmeasured. [Range reader](../../pinot/delivery-status/delivery-workload/readback.go) · [Helm example](../../pinot/kubernetes-helm/README.md) |
| CedarDB HTAP observer overhead | Repeated full-log capture during the timed workload grew with the accumulated query history. The controller now collects the analytics log once into a bounded 64 MiB spool after observation. A 32 MiB fixture passed capture and parse. Final parsing still builds an in-memory JSON document within that cap. [Observer](../../cedardb/backup-recovery/projects/analytical-contention/deployment-controller/src/analytics.cpp) |
| CedarDB CPU cost comparison | The former per-query ranks combined partially sampled CPU seconds with all completed queries. New reports disclose the counter window and query window and suppress rankings without matching coverage. All 24 historical contention and mutation cells replayed unchanged. [Reducer](../../cedardb/backup-recovery/deployment-controller/src/resources.cpp) · [Report](../../cedardb/backup-recovery/projects/analytical-contention/deployment-controller/src/report.cpp) |
| SlateDB future matrix grouping | Qualified groups now bind recorded environment, resource settings, storage, source and backend process epoch. Writer counts must agree with actor-specific verified journal ACKs. All 26 historical trials and six groups replayed unchanged. A start-of-trial environment capture cannot rule out every mid-run change. [Report reducer](../../slatedb/kubernetes-application/deployment-controller/src/report.rs) |

## Code quality

- The Garage offline target now includes the Rust lifecycle controls as well as the
  standalone preflight controls. [Makefile](../../garage/s3-cluster/Makefile)
- Consolidate S3 command dispatch and usage text. Accepted commands have already
  drifted from the usage string. [CLI](../../object-storage/s3-workload/src/main.rs)
- Document the test-only DuckDB ACK cursor and ARC parser as staged until a live
  caller uses them. Preserve source-hash binding for the active archive oracle.
  [ACK cursor](../../duckdb/zfs-recovery/recovery-audit/journal.cpp) · [ARC parser](../../duckdb/zfs-recovery/recovery-audit/history.cpp)
- Remove the duplicated Compose `--project-directory` argument and replace the
  Python version `assert` used by the recovery-unit target. [Readback controller](../../iceberg/multi-system/projects/cold-storage-recovery/scripts/cold_readback.py) · [Makefile](../../iceberg/multi-system/Makefile)

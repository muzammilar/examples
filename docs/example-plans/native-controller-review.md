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
| Native VM preflight | Ed25519 text matching checks form only. Qualify decoding a valid SSH public key before creating disks. The native shutdown grace is 10 s, so Docker needs a longer stop timeout to record its exit proof. [Boot controller](../../duckdb/zfs-recovery/vm-boot/boot.cpp) |

The final correctness pass withdrew a suspected DuckDB restart-name finding after
following the caller to Compose's container IDs.

## Performance bounds and measurement

These are source-derived bounds and evidence investigations. The review ran no new
performance measurements and does not revise published benchmark results.

| Finding | Evidence and action |
|---|---|
| SlateDB Kubernetes input envelope | A permitted 1,000,000-key batch holds 976.6 MiB of values before overhead, against a 768 MiB workload limit. At 5,000,000 keys the verifier's strings alone require at least 939 MiB. Bound admitted sizes by effective budgets or stream verification. [Trial controller](../../slatedb/kubernetes-application/deployment-controller/src/scenarios.rs) · [Workload](../../slatedb/writer-fencing/kv-workload/src/engine.rs) |
| Pinot Kubernetes full-read response | The admitted million-row corpus exceeds the 256 MiB client response cap. Body strings and minimal JSON framing require more than 273 MB before the other columns. Use bounded range readback with independent coverage checks or lower the verified limit. [Trial controller](../../pinot/kubernetes-helm/deployment-controller/src/scenarios.rs) · [Query client](../../pinot/delivery-status/delivery-workload/query.go) |
| CedarDB HTAP observer overhead | Periodically re-reading the complete analytics log makes observer work grow quadratically with poll count. A retained 360 s run logged 2.91 MB. At that byte rate the allowed 3,600 s trial would exceed the 16 MiB command capture cap. Use bounded incremental capture. [Observer](../../cedardb/backup-recovery/projects/analytical-contention/deployment-controller/src/analytics.cpp) |
| CedarDB CPU cost comparison | Some per-query ranks divide partially sampled CPU seconds by every completed query. Require comparable counter coverage and a matching query denominator before ranking. Keep earlier measured trial evidence. [Reducer](../../cedardb/backup-recovery/deployment-controller/src/resources.cpp) · [Report](../../cedardb/backup-recovery/projects/analytical-contention/deployment-controller/src/report.cpp) |
| SlateDB future matrix grouping | The matrix reducer can group matching source and size across different environments. The retained eligible groups each used one backend UID. Bind future groups to effective budgets and environment. [Report reducer](../../slatedb/kubernetes-application/deployment-controller/src/report.rs) |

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

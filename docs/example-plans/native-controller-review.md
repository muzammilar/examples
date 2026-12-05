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
| Iceberg unsealed launch | DuckDB maintenance and the historical scanner compactor now require a returned immutable ID before cleanup. They record any named candidate after a lost or invalid Compose response and leave it gated. The scanner tests cover name collision and response loss. All 263 recovery unit tests passed. [Maintenance controller](../../iceberg/multi-system/projects/duckdb-iceberg/scripts/duckdb_maintenance.py) · [Scanner compactor](../../iceberg/multi-system/projects/duckdb-clickhouse/clickhouse-scanner/scripts/connector_compactor_probe.py) |
| Rust S3 fault evidence | The churn owner rejects repeated launch before requests and preserves the ACK journal. The reconciler rejects conflicting same-key records across manifests, benchmark attempts, fault history and churn. All 43 offline Cargo tests passed. Across 105 retained evidence directories, all 83,072 repeated records agreed. Live Rust fault recovery remains unrun. [Churn](../../object-storage/s3-workload/src/workload.rs) · [Reconciliation](../../object-storage/s3-workload/src/evidence.rs) |
| Native VM preflight | The native controller now validates the copied Ed25519 key with OpenSSH before disk creation. Each ARM64 suite passed four CTests, and the Linux regression rejects an invalid encoding that matched the former text check. The live smoke verified shutdown with Docker's stop timeout set to 25 s. [Handoff and key-preflight evidence](../../duckdb/zfs-recovery/reports/NATIVE_VM_LEGACY_LOCK.json) |
| Pinot verification receipts | Fresh seals bind native full-readback capture names and hashes. A replaced or missing capture after `down` blocks destruction before any runtime call. Legacy archive receipt digests still replay in their original format. All 89 offline checks passed. [Teardown controls](../../pinot/kubernetes-helm/deployment-controller/src/teardown.rs) |

The final correctness pass withdrew a suspected DuckDB restart-name finding after
following the caller to Compose's container IDs.

## November 30 follow-up

These findings came from targeted offline reviews of the active migration. The
replays preserved historical verdicts and used projected runtime responses where
the original tool output was unavailable.

| Finding | Fix and verification |
|---|---|
| Typesense checkout ownership | A matching Compose project and server roster could accept containers from another checkout. The Rust admission checks the exact working directory label. All 29 saved inventories still pass. The reviewer verified 58 missing- or wrong-label refusals. |
| Strimzi incomplete ownership and Make overrides | A partial owner record skipped worker checks. CLI overrides could also redirect Make commands after the Python ownership guard passed. The C++ guard requires all four node IDs and Make pins the physical checkout and private context. Fifty controller controls passed. |
| Doris operator publication | The active publisher could overwrite the tracked result and Python optimization could disable recovery assertions. The new target publishes to an ignored file atomically. Fourteen controls passed and the tracked result hash stayed unchanged. |
| Iceberg storage command | Scanning for required strings could accept protected flags after `--` or a positional argument, or accept a conflicting duplicate. The C++ check requires an explicit `weed mini` argument list. Four retained settings reports still match and malformed arguments reject. |
| Citus router group | The JSON comparison treated the largest unsigned integer as the router's signed `-1` group. The checker now compares signed and unsigned groups explicitly. All 48 retained reports still match and the overflow control rejects. |
| Kafka Connect retained startup | An owner receipt skipped validation of the current runtime and let Compose start before detecting a foreign checkout. The native ownership check now runs first. A transport stub confirms the conflicting checkout triggers no Compose calls. |
| Ceph S3 shared reporter | Updating the shared RustFS journal reader broke the Ceph build because one file guard was missing. Ceph now supplies the guard and uses the shared capture path. Both native build suites passed and all four Ceph prefixes replay exactly. |
| ZFS stream and runner identity | The archive path could be replaced after `zstream dump`, causing the published digest to describe unchecked bytes. The controller hashes the same open file and guards its identity. Same-size replacement and in-place mutation preserve a failure receipt. A runner with matching Rust but stale Python now refuses archival before volume deletion. |
| PostgreSQL CDC offset fence | Empty broker replies and partial zero-lag consumer reports could authorize publishing a fence. The native verifier requires all five configured partitions and exact agreement with the captured broker cut in both ClickHouse and each consumer group. Modified versions of five saved runs reproduced all three false-success cases. Direct-process controls also reject malformed request framing and offsets outside Kafka's signed range. |
| PostgreSQL CDC witness custody | The old check accepted repeated replicas and unwitnessed source receipts. The new verifier binds the three distinct replicas, current case inventory and exact ACK bodies, and rejects duplicate JSON keys. Controls reproduced appends during readback and native verification and verified both block publication. |
| DuckDB SQL caller coverage | The first draft rejected the HTTP driver's composable SQL table expression. The maintained helper remains available to all callers. Full parent tests and retained HTTP, conflict and rejection controls passed after that correction. |
| Iceberg compound archive identity | The Python archive pin and native artifact digest could describe different file versions. The native verifier compares the archive digest directly with the expected pin and rejects replaced bytes. The retained archive replays unchanged. |
| Garage bootstrap ownership | Duplicate IDs could be assigned across layout roles, and a Compose project name alone could select another checkout. The planner requires a complete distinct peer roster. The controller binds running immutable container IDs to the checkout, excludes simultaneous initialization and refuses an invalid marker. |
| Tempo duplicate spans | Three copies of one span could satisfy the original count and equivalence checks. The new projection requires distinct span IDs. The original four-query routing failure remains preserved. |
| JuiceFS logical copy identity | Replaced metadata could be attributed to an archive verified against different bytes. The verifier binds the export plan and checks the same opened archive and journal files. A regular tar member with a trailing directory separator also refuses. The original successful archive and earlier failed status remained unchanged. |
| StarRocks initial placement | Three arbitrary worker names and a foreign Pod ordinal satisfied the earlier readiness gate. The initial check now requires the example's exact worker and Pod roster. Scale-out membership retains its separate rules. |
| HDFS teardown witnesses | Removing the fixture index or case identity could hide a recorded run from the archive check. Missing fixture metadata now requires a completed archive covering each registered witness, and a nonempty case without an identity blocks teardown. |
| PostgreSQL CDC report durability | An empty target roster, a missing host or repeated tables could pass the publisher's settings check. The publisher verifies all three hosts and their exact table roster and writes only to the ignored build directory. |
| HDFS/Spark/Doris topology | Numeric replica counts admitted blocks repeated in fsck and tablet copies on unregistered backends. The native checker reconciles the reported block count with distinct IDs and matches each tablet roster to live backend membership. |
| pgvector phase and invocation clocks | A zero success threshold or negative duration could manufacture recovery progress. An overflowing window could publish unusable rates. The checker rejects those cases and reversed phase markers. Eight archived cases matched across 43 windows and 86 progress decisions. |
| DuckDB recovery publication | An extreme sample interval produced infinite CPU rates serialized as null. An 8 MiB request limit also rejected histories within the controller's supported run duration. The reducer now rejects nonfinite arithmetic, and the publisher projects timing fields from the original hashed histories. The 70,000-operation control and all five archived replays passed. |
| Garage and SeaweedFS reducer build | Shared resource code imported a helper from the Garage recovery module, which SeaweedFS does not compile. The helper now lives with the resource reducer, and both builds pass. Sealed native summaries include the completion receipt hash. All six SeaweedFS and nine Garage archived windows retained their results. |
| SigNoz bootstrap terminal status | The controller could record success before a diagnostic failed. Native bootstrap publishes its verdict after diagnostics and preserves the failed output. Offline controls caught this case, and four archived attempts retained three setup passes and one collector readiness timeout. |
| Rayforce and DuckDB body proof | The former oracle accepted duplicate seed IDs and matching wrong schemas. The native verifier checks the complete body roster and hashes the same opened export it parses. Review reproduced a raw NUL hiding trailing witness records and found that a tool rebuild could change the verifier mid-workflow. The verifier now rejects both cases and records its admitted hashes. Six archived proofs matched across 12,000,000 seed bodies and 14,096 ACKs. |
| Kafka Connect disk allocation | Duplicate `du` rows could replace an earlier count, and negative sizes passed. The native parser rejects those values and checks the same container ID, start time and mounts after each capture. The old failures reproduce offline and all 55 archived snapshots match. |
| ZFS fio publication and replication | The former fio benchmark accepted a report with no jobs. An interrupted copy could claim completion after a short source stream. Both failures reproduce with offline fixtures. The native gates require a valid byte count, and the transfer controller closes pipes and reaps local children on failure. All archived results stayed unchanged. |
| Doris operator report qualification | The old report accepted a wrong body count, mismatched revision, stale backend host or mixed frontend cluster IDs. The native curator checks each Job and its output, then binds topology to the saved Pod roster. Equal newest modification times require an unambiguous cohort. All 34 offline controls passed. |
| Greptime and MirrorMaker kind selection | Make command-line overrides could replace kubectl or Helm with commands lacking the private context. Both examples pin the checkout, kubeconfig, namespace and full context. The old override behavior reproduced in dry runs. The corrected dry runs and both offline suites passed. |

## December 5 follow-up

DuckDB/ZFS Make commands accepted an overridden `CURDIR`, directing Compose to
a different checkout after the Python guard checked the actual example. The
Make and host-controller paths now pin the same project, physical checkout and
explicit Compose files. Both preserve the documented owned legacy profile and
reject other `COMPOSE_FILE` values. They use an explicit empty environment file;
the controller also rejects linked configuration and source ancestry before
importing its history helper. Fifteen lifecycle
dry runs covered three supported file selections under command-line overrides,
and all 60 existing host-controller checks passed on Python 3.13.15. This was
offline validation and adds no migrated-line credit or fresh recovery result.

The new DuckDB host archive supervisor initially released its admission marker
after a locally fenced Docker command even when remote launch or stop remained
unresolved. Two independent reviews reproduced this gap. The production entry
point now uses the same lease handoff as the controls: every error after launch
intent retains the marker, and both Rust and Python successors refuse it before
transport. Controls check the still-running remote fixture as well as the marker;
a separate successful handoff verifies release. Eleven Rust, 64 host and 24
application controls pass, with two C++ archive checks. Historical replay preserves
three successful full-body archives and one failed export; all 68 input hashes
are unchanged. These are offline checks, not a fresh QEMU/ZFS recovery result.

The new host supervisor also persisted full Docker inspection output before
rejecting a foreign checkout. Inspection now projects only the ownership,
process and resource fields before capture. A fake foreign primary exercises the
actual session and verifies five private sentinels never reach its recordings.
Live template checks cover both owned VMs and the healthless controller; the
initial optional-health lookup failure remains recorded separately. The final
template safely produces a null status for a controller without a health check.

GreptimeDB's first live native recovery invocation failed during admission:
Docker's template projection accessed a volume-only `Name` field on a bind mount.
The failure preceded workload actors and fault injection; its command captures
remain preserved. The corrected projection emits an empty name for non-volume
mounts and retains strict named-volume validation. Running the exact source
template against all 30 owned containers verified 18 non-volume mounts and 34
named volumes. The small fixture's initial independent readback verified 20,000
metric samples and 10,000 logs per backend with no missing, duplicate or wrong
values. The retry reached the real fault and failed the full-data gate: 270
acknowledged baseline log rows remained missing through both frontends, despite
35,300 live metric ACK rows reconciling without loss. The affected WAL topic's
offset-zero record contains application data, metadata logged failed WAL
activation, and replay started at offset one. The known bootstrap boundary was
not guarded in this Compose startup. Subsequent destructive cases were stopped;
the failed fixture and original evidence remain preserved. This is a failed
backend durability result, not another passing recovery measurement.

Qdrant's native controller completed its focused live qualification with three
1-CPU/2-GiB peers and 10,000 baseline vectors per collection. The actual fault
receipts record stopped exit-137 incarnations, permanent q2 volume loss and a new
peer identity. Final full-body verification checked all 36 physical shard copies
and 17,866 acknowledged recovery points without missing or wrong data. The 234
unacknowledged attempted points remain ambiguous. Retained setup preserved both
seed witnesses; separate normal teardown commands removed all owned runtime
resources, while all 67 original evidence hashes stayed unchanged. The resource
summary discloses shared-host contention, counter gaps, unavailable IOPS and
unequal post-recovery cardinalities; it establishes no new performance or
compression winner. [Curated evidence](../../qdrant/turboquant/reports/NATIVE_CONTROLLER_RECOVERY.json)

The installed DuckDB supervisor checks exposed six tests that depended on ignored
draft evidence, an unwired dedicated tools-image tag and a stale SSH mock. The
fixtures are now self-contained, both local images have explicit build ownership,
and tracked raw-capture/catalogue controls execute the actual helper definitions.
The real archive passed independent raw capture, GUID/clone/catalogue and complete
four-CSV reconciliation. Finalization then crashed in a C++ JSON temporary's
iteration proxy. Keeping that JSON alive fixes the path; a regression calls the
actual snapshot helper and verifies appended ACKs change its hash. The original
validator binary, failed receipts and management marker remain preserved. Manual
session closure followed fresh actor-absence, unchanged-fixture and inactive-guest
proofs; it did not authorize data deletion. Corrected finalization and normal
freshly guarded teardown subsequently passed. The original full-suite preflight
failure remains failed, and the standby's 200 acknowledged-row gap remains in the
report alongside its complete fenced-source export. No new performance comparison
or fixed sanitizer pass is claimed. [Curated results](../../duckdb/zfs-recovery/reports/NATIVE_HOST_SUPERVISION.json)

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
- The S3 CLI uses one command table for dispatch and usage. Executable tests check
  all 20 command labels and the existing argument diagnostics. [CLI](../../object-storage/s3-workload/src/main.rs)
- Strimzi's retired Python histogram and its unused MirrorMaker export were removed.
  The three Kafka offline suites passed with the native reporter.
  [Reporter](../../kafka/strimzi-jbod/scripts/report.py)
- The DuckDB native ACK cursor and ARC parser remain staged and test-only. The
  live archive checker keeps its source-hash binding. [Archive replay](../../duckdb/zfs-recovery/docs/archive-replay.md)
- Cold-storage readback now supplies one Compose `--project-directory`. The
  recovery-unit target rejects unsupported Python versions with optimization
  enabled. [Readback controller](../../iceberg/multi-system/projects/cold-storage-recovery/scripts/cold_readback.py) · [Makefile](../../iceberg/multi-system/Makefile)

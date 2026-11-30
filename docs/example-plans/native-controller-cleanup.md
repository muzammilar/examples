# Recent-example cleanup and native-language migration

User-selected scope: examples changed during the last month, followed by a
Rust/C++ migration measured by **original Python source lines**, approximately
one third Rust, one third C++, one third retained Python. This is a staged cleanup,
not a claim that the migration or a repository-wide review is complete.

## Frozen baseline

Base commit: `e5a0324` (completed Ozone level-3 recovery). Select tracked regular
`.py` files touched in Git history from `2026-10-30T00:00:00-07:00` through
`2026-11-29T23:59:59-08:00`, counting their contents at that base commit.
Exclude generated/vendor directories (`.build`, `results`, `vendor`,
`node_modules`, `target`, `.venv`, `venv`, `third_party`, `__pycache__`,
`site-packages`). Count physical source lines including blank lines and tests;
also record nonblank lines. Symlink aliases do not count again.

The baseline contains **734 files, 140,752 physical lines and 131,281 nonblank
lines**, grouped into **91 source owners** in the [baseline ledger](native-controller-baseline.csv).
An owner is the nearest lexical ancestor containing both README and Makefile;
explicit shared workload/controller directories remain separately identified.
These are source groups, not 91 independent deployments.

| Provisional destination | Original Python lines | Share |
|---|---:|---:|
| Rust | 46,373 | 32.95% |
| C++ | 48,783 | 34.66% |
| Retained Python | 45,596 | 32.39% |

The ledger records a proposed allocation, not completed work. Start Rust with
Pinot and Ozone minimal controllers; the minimal SlateDB controller starts C++.
Keep each example's Make lifecycle and ownership boundaries. Rebalance allocations
when a language binding or integration requires Python: retain PySpark, native
Python comparison workloads and binding-specific failed reproducers, including
`clickhouse_scanner`. Do not erase experiments to reach a percentage.

## Completion and quality gates

1. Read the complete example and its callers, reports and raw evidence. Identify
   dead code, false-success paths, broken recovery and duplicated result dumps.
   Separate cleanup from a behavioral change and preserve historical failures.
   Audit incoming tracked symlinks/imports before deleting source. Keep active
   canonical targets until their dependents migrate; do not credit retained code.
2. Port a coherent responsibility using Cargo or CMake, standard libraries and
   small maintained dependencies. Preserve independent correctness checks,
   deadlines, ambiguity handling, ownership guards and resumable cleanup.
3. Have three or four independent agents review actual implementation and
   evidence. Reproduce confirmed bugs, fix them and rerun affected checks.
4. Run offline checks and the example's live five-command lifecycle, retained-state
   setup and affected recovery cases. Compare semantic outputs and original result
   metrics. Record exactly what ran; do not rerun broad performance campaigns just
   to change a controller language.

Count original Python lines once the old implementation is removed and the
replacement passes relevant replay and offline checks. A complete example must
also pass its live lifecycle and affected recovery cases. Existing Rust/C++ does not count.
Track dead-code deletion separately from migrated code. Replacement line counts
are not a target: simplify rather than pad code to match the original size.
Partial and blocked projects remain explicit in the ledger. Commit completed
examples separately, with source, tests, concise results and remaining limitations.

For reports, retain every verdict, numeric measurement, unit and provenance needed
to assess the experiment. Deduplicate repeated environment/configuration records
with explicit references; prove old-to-new metric parity before replacing a report.
Raw histories, caches, builds and full inspections stay ignored. Preserve negative
results and the only usable recovery copy throughout cleanup.

Validated removed source totals **25,249 original Python lines**, with **13,597 to
Rust** and **11,652 to C++**. The ledger keeps the provisional owner allocation.
Actual C++ totals include 966 CephFS lines and 436 SeaweedFS filesystem lines.
Pinot's migration retired its two shared-source aliases and the final 113 SlateDB
helper lines they referenced.

After the CedarDB family, the completed controller ports covered SlateDB
Kubernetes, Ozone S3 recovery and Pinot Kubernetes. The next partial ports use C++
for DuckDB/ZFS archive replay and Rust for the shared S3 workload. Count retirement
only after the relevant original Python files can be removed.

| Source owner | Destination | Original Python lines | Validation/status |
|---|---|---:|---|
| Ozone S3 recovery | Rust | 1,702 | Complete controller migration: three independent reviews, 54 offline checks, historical replay, control/OM/DataNode recovery, retained setup and verified repeated cleanup. 456 ACK bodies plus two visible ambiguous bodies reconciled; both native replica checks fail 184/458 keys and aggregate production qualification remains failed. |
| Ozone minimal | Rust | 352 | Independent review, 25 offline controls, live lifecycle/retained setup, repeated cleanup |
| Pinot minimal | Rust | 270 | Independent review, 16 offline controls, live lifecycle/retained setup, verified cleanup |
| SlateDB minimal | C++ | 239 | Independent review, strict compiler/format/CTest checks, live lifecycle/retained setup and repeated cleanup; native Rust application unchanged |
| CedarDB recovery and both projects | C++ | 5,264 | Complete: three independent reviews, strict LLVM 22 and ASan/UBSan, historical numeric replay, two fresh 10,000-row lifecycles, six append recovery cases, healthy/crash mutations and short four-cell reporting diagnostic; Go application unchanged |
| SlateDB Kubernetes | Rust | 2,456 | 88 offline tests, three independent reviews, 115,736 exact ACK keys, native fencing and PVC/PV-bound restart, retained setup and repeated cleanup. The last shared helpers were removed with the Pinot port. |
| SlateDB writer fencing | Rust | 303 | The default curator reproduced all report values from eight retained cases and ten resource windows, including the failed case. Eight offline Rust checks and three independent reviews passed. The checked-in report stays unchanged. The shared resource reducer now runs in Rust. |
| Pinot Kubernetes | Rust | 2,112 | Three independent reviews, 83 offline tests, native lifecycle and repeated cleanup. 40,000 control ACKs and 400,000 fault-case ACKs with exact latest-state reconciliation. Three live queries timed out during the worker pause. Historical trials replayed separately. |
| Pinot delivery status | Rust | 660 | The retained-evidence publisher retired 189 original Python lines. Replay matched four cases, including two failed setups, four resource observation groups and both gzip corpus ratios for 440,000 aggregate ACKs. All 222 existing inputs were unchanged. Docker was unnecessary for this replay. |
| GreptimeDB single-node | Rust | 105 | Complete build-context and archive migration. Two canonical Go 1.25.4 lifecycles verified 64 metrics and 72 logs per backend. The Python and Rust archive paths matched six ownership-bound files and 18 historical files. Wrong-project attempts and a retained reseed were rejected. The Rust archiver is now the default. |
| GreptimeDB Compose cluster and Kubernetes operator | Rust | 766 + 2,588 | The context and archival work retired 213 original Python lines. Offline archive checks matched 43 Compose and 214 Kubernetes paths. The shared fault-observation reducer retired another 188 lines. Both default adapters reproduced 69 phases from 23 retained cases with 6,271 write ACKs and 6,888 read outcomes. Live fault execution with this reporter remains unrun. |
| GreptimeDB operator readiness | Rust | 2,588 | The role and generation guard retired 53 original Python lines. It passed 21 local fixture checks. All 23 retained production reports stayed intact. A fresh Kubernetes rollout with the guard remains unrun. |
| GreptimeDB WAL admission | Rust | 2,588 | The native guard retired 67 original Python lines. Replay matched all three retained checks, including the unsafe initialization, with 36 offset-zero records and unchanged receipt bytes. Sixteen offline controls passed. A fresh rollout remains unrun. |
| GreptimeDB operator region placement | Rust | 2,588 | The scale planner replaced 30 original Python lines. It reproduced both saved moves and all 12 region owners after drain. Duplicate peer registrations and wrong Pod ordinals reject the plan. The Go SQL CLI preserves full-width IDs. Fresh kind execution remains unrun. |
| GreptimeDB operator disruption admission | Rust | 2,588 | The guards replaced 139 original Python lines. Replay matched 48 checks across nine cases, preserved three original failures and kept all 537 hashes. New controls reject stale and sidecar-only OOM, incomplete drain inventory and deletion of a replacement Pod UID. Live disruption and rollback remain unrun. |
| GreptimeDB WAL bootstrap reproducer | Rust | 194 | Default Rust controller passed two pinned native lifecycles. The unsafe restart lost 100 acknowledged rows and remained failed after manual repair. The healthy restart retained all 100. Python remains available for existing legacy fixtures, so no Python lines were retired. |
| Rayforce journal publication | C++ | 3,663 | The offline publisher migrated 217 original reducer lines. It matched Python calculations in three synthetic fault and storage cases and passed 16 focused controls. All nine archived reports were preserved. Retained raw engine histories were unavailable. |
| Rayforce journal fault planning and repair | C++ | 3,663 | The native planner and exact tail guard replaced 133 original lines. A pinned native fixture matched four one-byte edits and seven engine outcomes. Unsafe truncation lost five IDs and a well-formed mutation returned one wrong body. Exact tail repair recovered all 11 frames. ACKs were projected and no Docker run was performed. |
| Rayforce AOF recovery | C++ | 1,182 | The native proof and publisher replaced 90 original lines. A pinned Rayforce 3.0.2 source build produced 11 independent body reports and 14 process outcomes with 62 unchanged file hashes. Replay retained all five fault outcomes, including the silent ACK losses and the CRC rejection. Docker and performance reruns remain unrun. |
| Rayforce/DuckDB benchmark JSON | C++ | 1,816 | The publisher retired 55 original Python lines. Both publishers matched the archived report across two profiles, 36 process summaries and 60 query cells using reconstructed publication inputs. Raw query, load and first-query timings remain unavailable. The new Make target writes fresh ignored results. |
| Rayforce/DuckDB saved snapshots | C++ | 516 | The C++ publisher reproduces both historical seven-file profiles and matched a fresh two-million-trade, 10,000-customer pair. New results bind the imported body verifier in an eight-file receipt. The original source publisher was retired, crediting 103 Python lines. The live controller still uses Python. |
| Rayforce saved snapshot headers | C++ | 516 | The physical header oracle replaced 33 original Python lines and matched nine retained column headers spanning 13,031,304 bytes. Earlier receipts still replay exactly. New receipts preserve the hash-verified native verifier. A fresh engine run with the new receipt remains unrun. |
| Iceberg manifest interoperability | C++ | 774 | Active C++ assessment retired 77 Python lines and reproduced all four recorded lanes on a 2,790,000-row snapshot. The DuckDB 1.5.5 abort remains failed. The DuckDB 2.0.1 SQL error passes the declared interruption contract. The normal target verifies the compiled assessor before starting the lab. Live fault execution remains unrun for this port. |
| Iceberg manifest source fixtures | C++ | 774 | The selector replaced 100 original Python lines. Eight saved selections and 13 refusals matched, including exact 64-bit snapshot IDs and all 108 unchanged input hashes. Selector and replay now enforce the same metadata paths. Both original DuckDB lane outcomes remained unchanged. |
| Iceberg storage and compactor recovery | C++ | 7,803 | Both fault controllers now require the [C++ operation reporter](../../iceberg/multi-system/scripts/recovery-operation-report/README.md). Retired 315 Python lines, including replaced test coverage. The active finalizer matched the legacy reducer across seven retained histories, including four failures. An invalid timeline preserved resource evidence and blocked the operation summary. Fresh fault execution remains unrun. |
| Iceberg native resources | C++ | 7,803 | The resource reducer retired another 107 Python lines. Its live adapter reproduced 125 retained windows and 7,531 samples, preserving CPU and I/O gaps and exact integral memory means. Python still samples raw counters. |
| Iceberg compactor evidence | C++ | 2,109 | The normal history verifier retired 546 original Python lines. It reproduced all 72 attestations from the retained interrupted-compaction case, verified exact snapshot IDs above 2^53 and rejected rounded floating-point IDs. Verification and cleanup build the checker before touching lab state. No fresh compactor fault was run for this port. |
| Iceberg compactor hold | C++ | 7,803 | The native pre-kill guard replaced five original Python lines. It matched two retained hold receipts and their durable records, then rejected 11 malformed, stale or misbound fixtures. The original archive kept all 72 hashes. Live fault injection remains unrun. |
| Iceberg cold-storage compound evidence | C++ | 4,863 | The checker retired 138 original Python lines and reproduced 333 artifact hashes and 17 process identities. It rejected changed parsed evidence, extra actors and invalid fences. The preserved original operational result remains failed. No fresh fault or teardown ran. |
| Iceberg cold-storage pre-fault evidence | C++ | 4,863 | The sealed evidence checker retired another 90 Python lines. The normal offline target matched 181 artifact hashes and eight process fences while preserving the earlier `failed-but-archived` receipt. The live storage inspection, body verifier and archive publication remain Python. |
| Iceberg failed compactor preservation | C++ | 7,803 | The checker migrated 112 original Python lines and verified 343 exact artifact hashes, 16 stopped process records and the original failed receipt alongside the 3.8-million-row restored proof. The preserved receipt still carries the failed verdict. |
| Iceberg cold cleanup fencing | C++ | 4,863 | The gate replaced 80 original Python lines. Replay matched nine saved before/after pairs and 17 stopped identities, including the failed checkpoint utility. All 117 hashes stayed unchanged. Malformed state, privileged helpers and mismatched mounts reject cleanup. A fresh teardown remains unrun. |
| Iceberg cold-storage body and version proofs | C++ | 7,803 | The verifier retired 218 original Python lines. Nine retained cases verified 184 exact artifact hashes and four diagnostic cases rejected. The 3.8-million-row receipt retained its failed verdict. |
| Iceberg archived client fences | C++ | 7,803 | The native checker retired 74 original lines. Four retained histories matched 412 client artifact hashes, including the full and cutoff views of the preserved failed case. The complete retirement receipt still reproduces 252 artifact hashes with the original failed verdict. |
| Iceberg original retirement evidence | C++ | 7,803 | The checker replaced 137 Python lines. Replay matched all 205 original artifact hashes and 193 at the retirement cutoff. Both exports cover 2,480,000 acknowledged rows. The exact integer snapshot ID and original failed retirement receipt were preserved. |
| DuckDB-native Iceberg maintenance | C++ | 1,966 | The project-local oracle retired 113 original Python lines. Three successful and two failed maintenance cases reproduced their original outcomes across 295 unchanged artifacts. The shared HTTP and scanner body checks matched 15 archived results, including three scanner wrong answers. Fresh Docker execution remains unrun. |
| Retained DuckDB ClickHouse scanner | C++ | 2,776 | The journal and readback verifier replaced 99 original Python lines. Replay matched 19 decisions over nine cases and kept 979 artifact hashes. The incomplete history still rejects and the original 19/51 cold-reader availability case remains failed. |
| DuckDB Iceberg conflicts and rejection | C++ | 1,966 | The oracle replaced 146 original Python lines and reproduced nine successful checks, four original failures and three native catalog receipts. The nine separate ClickHouse readback captures and all 295 input hashes were preserved. Fresh conflict and recovery runs remain unrun. |
| DuckDB/ClickHouse HTTP | C++ | 297 + 414 | The default HTTP mutation verifier retired 87 original Python lines, including 39 shared test lines. It matched both retained two-million-row invocations and all 40 acknowledgment intervals. The offline cases preserve the live controller's verdict format. A fresh Docker lifecycle with this verifier remains unrun. |
| DuckDB/ZFS recovery | C++ | 4,260 | The default [C++ boot profile](../../duckdb/zfs-recovery/reports/NATIVE_VM_PACKAGED_RECOVERY.json) passed the two-guest recovery lifecycle and verified 1,038,000 rows. The [opt-in C++ archive controller](../../duckdb/zfs-recovery/guest-archive/runtime-bundle.md) uses the fenced unprivileged exporter. Its built image installed and verified the runtime in an isolated Linux control, cleaned two verified uploads and preserved one failed upload. The host cgroup reducer retired 106 Python lines and matched all 12 retained streams and 23,372 samples. The full opt-in two-guest lifecycle and a fresh recovery run with the new reducer remain unrun. |
| DuckDB/ZFS live case archives | C++ | 4,260 | The archive gate replaced 40 original Python lines. Eight saved cases reproduced 15,177,000 export rows and two prior-case exports. Two archived cases with configuration drift still fail publication. A fresh two-guest run remains unrun. |
| DuckDB/ZFS publication | C++ | 4,260 | The native publisher replaced 78 original Python lines. Four archived reports and four refusals matched, and all 186 artifacts stayed unchanged. Current publication requires matching tested sources and replaces the report atomically. |
| DuckDB/ZFS availability | C++ | 4,260 | The availability reducer migrated 39 original lines and matched eight saved windows covering 30,901 records. It rejects duplicate phase boundaries, missing reader outage observations and completion before invocation. |
| DuckDB/ZFS failed-suite retirement | C++ | 4,260 | The archive gate migrated 108 original Python lines. It reproduced the failed receipt, verified 43 unchanged evidence hashes and compared 266,602,657 bytes across two partial exports with the replacement archive. Live fencing and teardown authorization remain with the controller. |
| DuckDB/ZFS runtime admission | C++ | 4,260 | The native ownership gate replaced 27 frozen Python lines. It verified four saved volume projections and rejected mismatched Compose ownership, mounts and linked state inputs. Twelve projected launch cases exercised the older receipt shapes. Live teardown remains unrun. |
| Garage and shared S3 workload | Rust | 2,710 + 1,800 | Partial. Rust retired 139 Python lines from context preparation and saved reporting. It reproduced all 22 Docker inputs and all report fields across four retained fixtures. The tools image passed 26 offline checks. The [disk replacement diagnostic](../../garage/s3-cluster/reports/RUST_DISK_REPLACEMENT.json) verified 556 new write ACKs and 2,211 required copies. An earlier API suite failed when LIST returned an acknowledged deleted key. Python supplies the default workload, independent reader, physical audit, fault controller and benchmarks. |
| Garage Docker metrics | Rust | 2,710 | The resource reducer migrated 173 original Python lines, including replaced controls. Nine saved windows were replayed. Twelve zero-time Docker observations were excluded without changing aggregate CPU core-seconds, memory peaks or disk totals. Archived reports were preserved. |
| Garage recovery and placement | Rust | 2,710 | The native verifier replaced 54 Python lines and matched 39 placement captures, 29 health captures and 28 metadata inventories. It rejects reuse of stale audit output and preserved 13 failed reports and all 353 input hashes. Native block and layout bytes were unavailable. |
| Garage runtime admission | Rust | 2,710 | The runtime guard replaced 60 frozen original Python lines. Replay matched 1,548 decisions, including 52 complete container captures and both retained cold failures, with 1,613 hashes unchanged. Historical volume labels were reconstructed. Fresh Docker recovery remains unrun. |
| Ceph S3 cluster | Rust | 2,699 | The default saved report retired 189 original Python lines, including its freshness test. It reproduced both retained fixtures and tightened PG count, scrub and OSD placement checks. |
| Ceph S3 native identity | Rust | 2,699 | The shared live and saved guard replaced 172 original Python lines, including tests. It matched 12 identities, all five retained transitions and both saved reports. A fresh Docker/QEMU lifecycle remains unrun. |
| Ceph RGW live fault history | Rust | 2,699 | The shared native gate replaced 63 original lines and matched 10,823 attempts across 24 phase windows, including 10,319 ACKs and 504 ambiguous outcomes. The Linux ARM64 replay verified all 20 input hashes. Fresh fault execution remains unrun. |
| RustFS S3 cluster | Rust | 2,346 | The default saved report retired 122 original Python lines and matched three retained fixtures. It preserved two failures in the eight-fault archive and verifies witness freshness and physical deployment identity. |
| RustFS physical audit | Rust | 2,346 | The active read-only auditor retired 83 original Python lines from slot checks, part hashes and recovery comparison. Nine Rust and four Python controls passed, with 96 retained artifact hashes unchanged. Historical shard bytes are unavailable. The tools image build and live lifecycle remain unrun. |
| RustFS health receipts | Rust | 2,346 | The live and saved validators replaced 150 original Python lines. The Linux ARM64 checker matched 475 evaluations from 66 retained inputs, including the original pending membership and failed heal. The three saved reports also matched. A fresh tools image and storage lifecycle remain unrun. |
| RustFS fault traffic | Rust | 2,346 | The live reducer replaced 63 original Python lines. All 12 reports and 66 phase intervals matched across 23,102 attempts, including 22,137 ACKs and 965 ambiguous outcomes. The host now records teardown failure even when journal reconciliation fails. All 58 input hashes matched. |
| SeaweedFS S3 cluster | Rust | 2,072 | The default saved report retired 126 Python lines and reproduced five retained fixtures. It preserves the failed production fault and the multipart publication without a client ACK. New guards reject stale journals, invalid crash evidence and incomplete reader proof. |
| SeaweedFS S3 resource windows | Rust | 2,072 | The shared Garage reducer retired 110 Python lines. Six SeaweedFS and nine Garage windows matched after excluding five invalid SeaweedFS timestamps. All 12 curated reports stayed unchanged. |
| SeaweedFS S3 metadata audit | Rust | 2,072 | The verifier replaced 19 Python lines. Eleven complete native etcd receipts matched. Seven older hash-only receipts retain their historical scope and all 18 input hashes stayed unchanged. |
| SeaweedFS S3 fault measurements | Rust | 2,072 | The active reducer and its control replaced 51 original Python lines. Replay matched 51 phase windows from ten cases, including 8,433 write ACKs and 15,357 successful GETs. All five existing saved-report outputs matched. A fresh Compose fault remains unrun. |
| SeaweedFS S3 fault targets | Rust | 2,072 | Native admission replaced 25 original Python lines. Both saved leader replies and 23 data placement captures matched. Duplicate etcd members, contradictory master state and foreign volume nodes reject. No fresh fault was injected. |
| SeaweedFS HTTP access paths | C++ | 1,985 | The paired FUSE/HTTP report and active metric reductions replaced 149 original Python lines. All 12 timed cells and existing report fields matched. The earlier 1,000-file failure remains rejected. No new performance trial ran. |
| Kafka Strimzi, MirrorMaker and Connect | C++ | 2,684 + 3,005 + 2,867 | The shared C++ reducer retired 409 original Python lines across the two canonical reporters. Each example builds locally. The active adapters matched stored source and enriched reports with 1,001,024 ACKs and zero loss apiece, including Connect wire-byte totals. The same-log policy rejected shifted destination offsets. Fresh live migration qualification remains unrun. |
| Kafka Strimzi and MirrorMaker CRI | C++ | 2,684 + 3,005 | The shared C++ resource reducer retired 140 original Python lines. Both default adapters matched all 16 retained streams and 2,812 samples, including unavailable counters and per-container memory maxima. It rejects a decreasing counter or a container ID found on multiple nodes. |
| Kafka MirrorMaker topology | C++ | 3,005 | The evaluator migrated 113 original parser and health-check lines. Replay matched 30 retained views, including two unhealthy views, and 138 native command outputs. Negative controls cover contradictory quorum, replica placement and duplicate workers. Fresh lab recovery remains pending. |
| Kafka MirrorMaker checkpoint inspection | C++ | 3,005 | The shared reporter retired 29 original parser and diagnostic-check lines. All 29 saved attempts preserved their outcomes, including 14 incomplete samples. The expected idle timeout requires the matching exception, and new proofs pin the reporter identity. Fresh cutover remains unrun. |
| Kafka MirrorMaker failure receipts | C++ | 3,005 | The reporter replaced 29 original Python lines. It matched four saved zero-offset commands and the two-cluster recovery receipt with 2,001,024 ACKs per cluster. The actual archive still fails full admission because the producer gzip is missing. |
| Kafka Strimzi JBOD topology | C++ | 2,684 | The shared topology evaluator retired 59 lines. All 65 retained native snapshots matched, including the unhealthy view. Malformed rosters, duplicate records and wrong worker placement reject qualification. Both Strimzi and MirrorMaker controller suites passed offline. |
| Kafka Strimzi JBOD disk faults | C++ | 2,684 | The guards replaced 61 original Python lines. Replay matched two move plans, eight movement and three offline checks, three leadership captures and a 72-partition repair plan. All 28 artifact hashes stayed unchanged. Metadata and permission receipts use reconstructed text. All three Kafka offline suites passed. A live disk fault remains unrun. |
| Kafka Strimzi failed physical capture | C++ | 2,684 | The checker replaced 27 Python lines and independently revalidated 593,266 records and 87,517,418 bytes across six saved partitions. The original run remains failed and the historical durable-intent journal is unavailable. The live capture still requires that journal. |
| Kafka Connect Docker metrics | C++ | 2,867 | The cgroup reducer retired 118 Python lines and matched 12 saved streams covering 9,070 samples. It separates container epochs, preserves unavailable counters and rejects counter regressions and role changes. All 16 Strimzi and MirrorMaker CRI replays remained exact. |
| Kafka Connect retained histories | C++ | 2,867 | The C++ gate retired 130 Python lines. Replay validated 12 retained SQL histories across 24 compressed journals and 116 phase groups. All nine available failure artifacts stayed unchanged. Live SQL and broker checks remain in the controllers. |
| Kafka Connect readiness | C++ | 2,867 | The native checker replaced 57 original Python lines and matched 41 saved readiness snapshots with 8,473 partition observations. Liveness and partition/log CLI inputs were reconstructed from saved projections. A fresh cluster and CDC run remain unrun. |
| Kafka Connect segment inspection | C++ | 2,867 | The native inspector replaced 83 original Python lines and matched 24 segments totaling 179,014,625 bytes and 6,004,096 physical header records. It preserves the original compression maps, including extra or aborted records. No live Kafka run was needed for this replay. |
| Kafka Connect process shutdown | C++ | 2,867 | The native gate replaced 19 original lines and matched all 24 archived shutdown decisions over 38 retained files. Older logs lacked outer Docker timestamps and were projected for the live adapter check. The original obsolete-marker failure stays failed. A fresh Compose teardown remains unrun. |
| JuiceFS dependency recovery | Rust | 1,716 | The curator retired 278 Python lines and matched all 20 saved phases, including three failures. The active observer retired another 147 lines. Nine Unix-socket controls exercised the Make path, exit propagation, missed counter epochs and recovery after capture interruption. A fresh Docker recovery run remains unrun. |
| JuiceFS native readback plan | Rust | 1,716 | The verifier replaced 101 original Python lines. Replay matched 15 receipts, 12,619 ACK observations and 53 ambiguous attempts across both fixtures. Simulated volume responses exercised the handoff, and 42 original input hashes stayed unchanged. |
| JuiceFS recovery admission | Rust | 1,716 | The native guards replaced 39 original Python lines. Replay matched five cold reads, 15 settings logs, 21 mount captures, four crashes and three restarts. Older cold exit codes were inferred. Synthetic controls also exercised stale and interrupted teardown. Fresh Compose recovery and deletion remain unrun. |
| CephFS backup and restore | C++ | 4,619 | The restore publisher retired 147 Python lines from proof validation, device-epoch accounting and report construction. The normal replay matched all 119,214,080 archived bytes and the legacy reducer's current metrics. A fresh output preserved the historical allocation measurement. |
| CephFS archive and witness validation | C++ | 4,619 | The active validators replaced 92 original Python lines. Three retained TARs matched 1,788 ACKs. The journal checker matched 72 exports across 11 runs and recorded the exact SHA and file identity used in guest-readback checks. Frozen archives and reports were unchanged. Fresh guest validation remains unrun. |
| CephFS resource and fault reports | C++ | 4,619 | The shared C++ reducer retired another 324 Python lines. It reproduced 42 resource windows, two base fault reports, both kernel reports and one backup report. Both publishers reject two older MDS inputs that lack guest boot IDs. The historical reports stayed byte-identical. |
| CephFS kernel access and recovery reports | C++ | 4,619 | The C++ kernel report port replaced 364 original Python lines, including the superseded disk and MDS controls. Both normal Make targets matched old outputs while verifying 89 retained hashes. The recovery case preserved 512 ACKs and four namespace proofs. Negative controls now reject misattributed observations, incomplete disk rosters and malformed ACK or namespace evidence. |
| CephFS placement and failed mount evidence | C++ | 4,619 | The gates replaced 39 original Python lines. Replay matched 19 saved placements and 371 PG observations, preserved one failed mount and verified 22 artifact hashes. Older status/pool envelopes were reconstructed. A fresh live fault remains unrun. |
| Three-signal incident lab | Rust | 2,010 | The report reader retired 131 Python lines. It matched five saved cases with 16,811 responses, six retained readbacks and nine verified fences. The shared Docker reducer retired another 144 lines and matched 24 summaries from 16 windows. |
| Three-signal retained admission | Rust | 2,010 | The native gates replaced 118 original Python lines. Replay matched 58 readback decisions, nine fences and both Loki cuts with all 813 original hashes unchanged. Negative controls caught misbound runs, missing case metadata and incomplete retirement receipts. Fresh backend readback and destruction remain unrun. |
| ZFS lifecycle resource accounting | Rust | 2,581 | The reducer and its controls replaced 181 original Python lines. All 12 saved streams, 10,357 samples and 25 phase windows matched. The five-run historical report stayed semantically identical. A new Docker/QEMU lifecycle remains unrun. |
| ZFS guest observer | Rust | 2,581 | The guest observer replaced 84 original lines. Linux ARM64 verified four complete 64 MiB reads and detected three corrupt reads. Action controls checked shared-clock overlap, failure status, inherited stdin and unwritable output. The five-run report replay preserved the archived observations. QEMU provisioning was tested with mocks. |
| ClickStack multi-instance | Rust | 1,584 | The retained case reporter retired 204 Python lines. The default replay matched six cases, including two failed collector recoveries, with all 181 original files preserved. Passed fixtures require a stopped source fence and a successful independent readback. |
| ClickStack case qualification | Rust | 1,584 | The native gate replaced 87 original Python lines. It reproduced six publication and fence outcomes, 42 witness hashes and five baseline selections. The two failed collector cases still block destructive cleanup. A fresh Compose lifecycle remains unrun. |
| Kubernetes incident platforms | Rust | 2,106 | One shared curator retired 285 Python lines, including replaced tests. Each of the four platforms builds locally. All 12 current replays matched Python, covering 12,240 responses and 41 readbacks. Later captures and metadata fallback explain differences from the original tracked reports. Those reports and their failed verdicts remain preserved. |
| Kubernetes incident evidence | Rust | 2,106 | The shared native verifier replaced 88 original Python lines. Replay matched 22 storage snapshots, 12 source manifests, 12 fences and 12 case reports with 303 input hashes unchanged. Kubernetes response envelopes were reconstructed from saved projections. All four platforms passed the offline Make checks. |
| Kubernetes incident workload phases | Rust | 2,106 | Job, readiness, publication and original-verdict gates replaced 72 original lines. All four platform checks passed. Replay matched 74 phase decisions, 12 full reports and 734 original hashes. Older Job creation envelopes were projected from their terminal receipts. Both recorded failures remain failed. |
| Compose incident platforms | Rust | 3,637 | The curator retired 170 Python lines and reproduced 16 saved cases, including four failed cases and one driver control without a verdict. The active path retained 27 readbacks and all 15 named resource captures. The shared Docker reducer retired another 144 Python lines, with 118 exact results across 97 captures. Compose, ClickStack, Pinot and SlateDB now use it. All 66 archived report hashes verified. |
| Compose incident visibility and fences | Rust | 3,637 | The live evidence guard replaced 31 original Python lines. Replay matched 60 readiness checks and 22 stopped fences across 103 unchanged inputs. The parser ignores an incomplete live tail and tests the cutoff against each signal's recent ACK records. |
| Greptime/Victoria comparison | Rust | 2,767 | Offline replay retired 378 Python lines and matched four batch screens, three measured cells and 558 query executions. The shared Docker reducer retired another 138 lines, matched 34 resource windows and slices and reproduced all three retained publisher outputs byte for byte. |
| Greptime/Victoria baseline and recovery | Rust | 2,767 | The two curators retired another 416 Python lines. The default replays matched 11 baseline controls and four recovery cases, each with one failed case. The original three published reports retained their bytes. |
| Greptime/Victoria live witnesses | Rust | 2,767 | The gate replaced 80 original lines for visibility, independent readback and teardown. It matched 224 witness maps, seven teardown receipt pairs and 311 original inputs. The original three rejected ACK-loss cases stayed failed. A fresh comparison remains unrun. |
| SeaweedFS filesystem cluster | C++ | 1,985 | The active publisher retired 123 lines and reproduced the original report with eight exact raw input hashes and three failed attempts. A further 128 lines migrated to the shared CephFS reducer. Replay covered 81 windows across both systems. Corrected replay excluded 11 stale samples while preserving the archived reports. |
| SeaweedFS filesystem journal proof | C++ | 1,985 | The journal oracle replaced another 36 original Python lines. It matched three archived fixture rosters and 16 journals with 3,038 ACKs, 32 ambiguous attempts and one unfinished intent. The original missing journal still fails. Live replica reads with the new handoff remain unrun. |
| ZFS storage lab | Rust | 2,581 | The active replay retired 503 Python lines. It verified 297 complete reads, five runtime source rosters and all four native streams totaling 2,556,621,936 bytes. A Git-reconstructed source tree restored the old-layout replay without changing prior results. The default still requires matching current sources. |

The CedarDB survey found coupled controller/report imports, a broken fresh mutable
cohort contract path, late local-Docker enforcement, shared checkout namespaces,
unbound cleanup, counter-reset inference without restart identities and historical
source-layout inconsistencies. Fixes must preserve original reports and replay
available CSV witnesses without relabeling old source identities. The roughly
5.6 GB of retained mutable CSVs remain evidence, not cleanup candidates. The native
revalidation used the existing 10,000-row functional fixture and bounded
recovery/diagnostic paths. Both fresh lifecycles and repeated cleanup passed;
independent native listings confirmed removal of the owned containers, volumes
and network. Original Python files are preserved in Git at `29ee99f` and removed
from the checkout. First-cycle reports remain bound to that source; the final
standalone reporter replays four fresh functional cases and four short diagnostic
cells, retaining both historical negative outcomes. No new sustained comparison
was authorized or run by this port.

## Independent follow-up audit

See the [five-pass correctness, performance and code quality review](native-controller-review.md)
for the latest findings and their validation scope.

After migration, audit each example through its Make entry points, native
ownership checks, correctness oracle, archive and cleanup. Cross-check the
README against the retained witnesses before changing a reported result.

| Example | Confirmed defect and verification |
|---|---|
| Ozone S3 recovery | A Docker CLI interruption could leave an unnamed image-source probe without an ownership receipt. Both probe paths now reserve a task before launch and seal its exact ID. The 56 offline checks and fresh 32-object lifecycle passed. Docker confirmed both probes and all owned resources were removed. The earlier replica-check failures remain recorded. |
| Pinot minimal | Cleanup could follow a linked archive parent, verification could accept changed fixture files, and generated cleanup output replaced the historical report. Path and source checks now reject both drift cases. All 18 offline checks and a fresh three-row lifecycle with retained setup passed. The new output stays ignored and the historical report hash is preserved. |
| SlateDB minimal | Linked archive parents could redirect evidence writes, and interruption between archive creation and the cleanup intent could strand a reservation. The intent now precedes archive creation. Offline cutpoint checks and a fresh 100-key lifecycle with retained setup and repeated cleanup passed. New smoke reports stay ignored. |
| Ozone minimal | Routine cleanup replaced the tracked smoke report. A fresh ten-object lifecycle and repeated cleanup verified the ignored report and preserved the original hash. |
| CedarDB transactional mutations | Independently reconstructed final bodies from the seed formula, write intents and commit receipts. Across the four 10,000-row cases, all 3,164 acknowledged transactions had commit receipts and all 40,000 rows matched. One additional transaction committed without an ACK. Verified both completed cleanup intent hashes. This audit covered the short functional cohort. |
| CedarDB append recovery | Later reconciliation could overlook a recorded mismatch. Successful old shutdown proofs could then authorize deletion. Offline tests now verify that reader and writer mismatches block export and both cleanup paths, including cached proof retries. Earlier journals and reports remain intact. |
| SlateDB Kubernetes | Both workers could agree on stale workload code, name-based Pod operations could accept replacements, and missing archive metadata could be discovered after storage deletion. Source, Pod UID/spec and reserved archive members now have separate checks. All 102 offline tests, a local 10,000-key lifecycle and repeat cleanup passed. Immutable runtime-image qualification remains open. |
| Garage Rust workload | The standalone fixture's first cleanup failed on Python 3.9; cleanup and a fresh run passed on Python 3.12. The [opt-in five-command lifecycle](../../garage/s3-cluster/README.md#opt-in-rust-lifecycle) now passes twice, including retained setup, repeated teardown and results-path reuse. Each run verified 146 objects, 159 mutation ACKs and 543 native block copies. Python remains the default and still provides the physical audit and fault controls. No Python source was retired. |
| Iceberg cold storage | Temporary query-volume cleanup now repeats its identity check before removal. Readback stop operations use recorded container IDs and leave unsealed launches for inspection. The offline controls passed. All 49 retained cold-restore report references matched their hashes, including the failed operational case with a successful diagnostic restore. |
| DuckDB on Iceberg | Cleanup no longer stops a replacement using its name, and maintenance rejects linked result ancestry. Row, version and compaction checks still run under Python optimization. The 261-test parent suite passed offline and all 141 audited retained hashes matched. Earlier failed cases keep their original verdicts. |

# Doris replicated mutable orders

Three voting frontends and three backends, with three tablet replicas per table.
The workload verifies every body in one million deterministic orders and then
applies a higher sequence revision without increasing the logical row count.

## Quick start

1. `make docker-up` builds and starts six example-owned Doris roles.
2. `make up` waits for native disk-capacity reports and creates the RF3 table.
3. `make test` seeds one million orders and reads every body independently.
4. `make down` removes the example database.
5. `make docker-down` removes all owned roles, volumes, network and built images.

## Offline resource report

`make report` builds the host C++20 reducer and runs `scripts/report.py`; use
CMake 3.25+, nlohmann-json 3.12+ and the repository's pinned compiler shell.
`make check-resource-report` builds with one job and checks resource arithmetic,
source identity, topology and outage evidence offline. The test, mutation,
topology and bounded recovery targets build the checker before using Docker.
Generated compiler outputs stay in `.build/`.

`resource-report/` owns the resource delta and final storage/cgroup arithmetic.
The Python publisher retains evidence selection, measured failures, table display
and the original report/wrapper shape. It checks the compiled source digest at startup and pins source/binary identity
around each reduction, with regular-file identity checks around each owned input. Resource JSONL records and native role receipts are bounded to 4 MiB;
linked/foreign inputs, incomplete records, invalid counters and missing final
role/config receipts refuse publication.

Doris's original accounting remains deliberately different from the CDC reducer:
only positive observed counter differences accumulate. Decreases contribute zero;
the new lifetime counter is not added after a reset. First samples contribute no
delta, memory includes page cache, final I/O counts retain their lifetime scope,
and absent native disk counters retain the original zero/default behavior. These
are the historical diagnostics, not a stronger measurement or a new benchmark.

Offline qualification matched all five genuine resource windows with exact JSON
values and types. Detached original/native full publication and the small stdout
wrapper match exactly, including 286,957,568 allocated storage bytes. All original
input and report hashes remain unchanged, including failed immediate-read and
initial-topology evidence. No Docker fault, workload or performance run was added.

## Data path and operations

`orders-workload/` is a local Go program using the maintained MySQL driver.
`docker/` contains version/digest-pinned service images. `scripts/observe.py`
records CPU, memory and device-byte/I/O counters during a selected Make target.
Native topology and tablet observations live under ignored `results/`.

The C++ checker validates the three joined voting FEs and three live BEs at
their Compose addresses, one leader, and eight tablets with 24 distinct replica
records on the expected backends. A replica with a failed or inconsistent
version refuses qualification. The normal topology command retains the SQL
observations before validating them.

Use `make backend-restart` after the initial revision-1 baseline. It verifies all
rows, SIGKILLs one BE, verifies while that BE is absent, restarts retained storage
and checks the full result again. This is one retained-backend outage, not permanent
disk loss or an independent restore. Use `make mutate` afterwards to write revision
2 and verify all expected amounts and sequence values. The seed and mutation are
one native bulk SQL statement each, not one million external write acknowledgements.

`make backend-recovery` preserves each fresh-read attempt before the host
checker accepts or rejects it. It checks the Compose checkout label, then
targets the full running container ID. An accepted read must match the
one-million-row revision-1 oracle within 90 seconds. The pre- and post-read
Docker snapshots must identify the same stopped BE incarnation and show a
non-OOM exit 137.
Offline replay matched the recorded retry and successful read and both saved
topology snapshots. The original wrong-column and immediate-read failures
remain recorded. Replay reconstructed the SQL transport, Docker identity
envelope, pre-kill process state and final stopped observation from the saved
evidence. No new backend fault ran for this migration.

This lab has no published host ports and uses an internal network. It shares one
physical host/failure domain. Each FE has 0.5 CPU / 2 GiB and a 1 GiB heap; each BE
has 1 CPU / 4 GiB, a 2 GiB native memory limit and one configured native core.
Combined service memory caps are 18 GiB, plus a 256 MiB workload role. Do not run
another heavy lab concurrently. These are lab budgets, not production sizing.

## Qualification

The initial million-row full-body readbacks passed through each native fixed
replica selection (indices 0, 1 and 2). The controller disables query/SQL caches,
missing-version skips and fallback to a different fixed replica. Source confirms
the index sorts replicas by ID for every tablet. Native observations show three
live voting FEs, one leader, three BEs and eight tablets with 24 NORMAL replica
records whose versions agree. The revision-2 update and bounded recovery follow-up also passed. All three
fixed selections returned exactly 1,000,000 rows and 1,599,500,000 cents after
updating every order. The logical row count did not double.

An initial topology assertion used the wrong column name, `LastFailedVersion`;
the released interface returns `LstFailedVersion`. That controller failed after
all three body checks had passed. Its observations are preserved, and only the
corrected topology gate was rerun against the retained dataset.

Live external writers/readers with durable ACK histories, FE leader loss, empty
BE replacement, compaction interruption, scale-out/in, partitions/quorum loss,
backup/restore, operator deployment and matched level-3 comparison remain pending.
No throughput winner is claimed.

[Native FE bootstrap](https://github.com/apache/doris/blob/4.0.8/docker/runtime/fe/resource/init_fe.sh)
· [Sequence columns](https://doris.apache.org/docs/4.x/data-operate/update/sequence-column-manual/)

[Native fixed-replica selection implementation](https://github.com/apache/doris/blob/4.0.8/fe/fe-core/src/main/java/org/apache/doris/planner/OlapScanNode.java).

## Measured recovery and limitations

| Observation | Result |
|---|---|
| Immediate first read after BE crash | **Failed**, native RPC retries still targeted the dead BE |
| First failed read in follow-up | 40.75 seconds |
| Fresh exact read with BE still down | 42.57 seconds after fault; 0 wrong/missing rows |
| Restored fixed-replica reads | All three passed |
| Native table display after update | 10.490 MB across 24 replica records |
| Allocated storage across six role data directories | 286,957,568 bytes |
| Native BE core / memory readback | 1 / 2 GiB on each BE |

[Curated outcomes, CPU/memory, disk-byte rates and I/O counters](reports/INITIAL_RESULTS.json).
The larger directory footprint includes native/internal files, obsolete versions
and temporary data at this observation point. It is not settled compaction usage
or a compression ratio. Native compressed/uncompressed byte accounting is
unavailable. Raw Docker counters cover CPU, memory, disk bytes and network;
final cgroup snapshots supply lifetime I/O-operation counts. Per-phase IOPS,
device latency and complete short-lived actor accounting remain incomplete.

`make backend-restart` remains a strict immediate-read case with a recorded failed
result. `make backend-recovery` is a separate characterization: it permits RPC
failures but requires a fresh exact-body read within a predeclared 90-second
budget while the BE remains stopped, then three-copy verification after restart.
The successful follow-up does not erase the failed first query. These are
quiesced-data checks; live-write recovery and acknowledged-write loss are unrun.
Both fault commands expect revision 1 and should precede `make mutate`.

[Declared contract and reference client configuration](config/contract.json).

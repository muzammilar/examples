# Neon: branching and storage/compute recovery

Three durable WAL safekeepers, one pageserver, a storage broker and compute, backed by Garage S3; compare the same orders with PostgreSQL primary + two synchronous candidates.

The Go application uses pgx COPY and deterministic payloads. Python controllers use
native Neon APIs and psycopg server cursors for independent full-data verification.
The pinned self-hosted snapshot uses PostgreSQL **17.5**; the plain baseline is
**17.6**. This is a version-specific learning lab, not a current patched deployment
recommendation. Its emergency control-plane mode and single pageserver are explicit
availability limits; there is no production storage controller or automatic pageserver failover.

## Quick start

Prerequisites: Docker Compose, Make and Python 3. Native ARM64 images were tested.
Allow 16 GiB Docker RAM / 8 GiB free disk.

1. `make docker-up` — build the Go workload/Python controller image and start storage services.
2. `make up` — create the tenant/timeline, start compute and COPY one million orders per backend.
3. `make test` — read every row/body; verify native durability settings and both PostgreSQL standbys.
4. `make down` — remove workload tables and the baseline branch database.
5. `make docker-down` — remove only this project’s containers, volumes, network and built client image.

`ROWS=1000000` is a Make variable. Ten thousand customers own deterministic orders;
each payload is a distinct SHA-256 of its order ID. COPY batches contain 10,000 rows.
After destructive teardown, archive the old `results/` before a fresh run; the
controller refuses to substitute a new tenant for a missing recorded tenant or
overwrite an existing seed/journal. This preserves failed experiments.

## Setup and durability

| Role | Configuration / limits |
|---|---|
| Compute | Native `compute_ctl`, PostgreSQL 17.5, 2 CPUs / 2 GiB, 128 MiB shared buffers; ephemeral `/tmp` |
| Pageserver | Pinned Neon storage binary, 2 CPUs / 2 GiB; 1 instance |
| Safekeepers | 3 members; majority WAL acknowledgements; each 1 CPU / 512 MiB |
| Broker | Native storage broker, 0.5 CPU / 256 MiB |
| Plain PostgreSQL | 17.6; primary 2 CPUs / 2 GiB; two replicas each 1 CPU / 1 GiB, `ANY 1 (pg1,pg2)`, persistent replication slots |
| Workload/controller | Go 1.25.4 / pgx 5.7.6; Python / psycopg 3.2.12; 2 CPUs / 2 GiB |
| S3 | Garage 2.5.0: nine peers / three logical zones / three copies; separate from compute/WAL disks |
| Optional branch compute | Extra 2 CPUs / 2 GiB while the native branch endpoint runs |

Both servers must report `fsync=on` and `synchronous_commit=on`. Neon uses native
`synchronous_standby_names=walproposer`; PostgreSQL requires one of two streaming quorum candidates.
Commit acknowledgement, pageserver ingestion and S3/local archive upload are
different stages. Checkpoint/archive completion is not independently timed here.
All copies share the same physical Docker host; there is no host-power-loss proof.
Whole-stack resource/dependency costs differ, so this is not an equal-cost ranking.

## Measured results

2026-11-16, Apple M4 Pro, shared Docker VM aarch64 (11 CPUs / 24.42 GiB).
One run per baseline/query; limits are above. Each backend retained and verified
**1,000,000 rows and 32,000,000 SHA-256 payload bytes**, with **0 missing, duplicate
or incorrect rows**. Both PostgreSQL replicas were also fully read after replay reached the primary LSN.

COPY batch latency includes row generation, encoding, transfer and commit response;
it excludes the subsequent witness fsync. Total elapsed/throughput includes the
fsynced witness. This is a short backfill with warm caches, not steady-state capacity.

| Backend | COPY elapsed (s) | Rows/s | 10,000-row batch p50 / p99 (ms) |
|---|---:|---:|---:|
| neon | 3.312 | 301,935 | 27.010 / 108.644 |
| postgres | 2.663 | 375,534 | 18.861 / 107.208 |

Plain PostgreSQL’s observed COPY rate was 1.24× Neon’s in this run; the stacks have different resource budgets and durability paths. COPY p99 uses the nearest-rank 99th percentile of 100 batches.

Queries were measured after the recovery matrix, including empty compute-cache
replacement. One warmup + 20 measured queries; every count/sum is checked independently.
The reported p99 is the largest of only 20 observations.

| Query | Neon p50 / p99 (ms) | PostgreSQL p50 / p99 (ms) | Neon/PostgreSQL p99 ratio |
|---|---:|---:|---:|
| customer-orders | 0.094 / 0.312 | 0.097 / 0.132 | 2.37× |
| all-orders | 124.609 / 176.158 | 13.387 / 53.097 | 3.32× |

## What Neon demonstrates: native copy-on-write branching

`make branch` creates a timeline at the parent’s flushed LSN and starts a separate
compute. All million parent rows are verified in the branch; a branch-only update
must leave the parent unchanged. A plain PostgreSQL `pg_dump` + `pg_restore` into
another database provides a full logical-copy baseline; it is not copy-on-write.

| Operation | Measured |
|---|---:|
| Neon timeline-create API only | 118.083 ms |
| Native branch through first verified SQL row, including compute startup | 6.601 s |
| PostgreSQL full logical dump + restore, database creation excluded | 4.064 s |
| Logical dump bytes | 46,663,913 bytes |

Metadata creation was cheap, but startup dominated usable-branch time; this run
does **not** show a faster ready-to-query branch than the full-copy baseline.
The native ancestor timeline/LSN and isolation checks demonstrate the branching
mechanism. Shared-layer storage savings and large-dataset branch scaling were not measured.

## Independent failure and recovery tests

Run `make test-production` on a fresh seeded fixture, or run individual cases.
The aggregate includes the branch experiment once; it deliberately refuses an
already-created branch. It runs tests serially and propagates failures.

| Command | Fault / native recovery |
|---|---|
| `make failover` | SIGKILL sk0, retain its disk, keep writes running for a 30-second outage, restore and wait for all three WAL copies |
| `make disk-failure` | Fence sk0, delete only its label-verified owned volume, start empty, enable native peer recovery and invoke native `pull_timeline`; require all three flush/commit LSNs to reach witnessed WAL |
| `make failover FAULT_SERVICE=sk1` | Fail a different member after disk repair; continued acknowledgements demonstrate the rebuilt sk0 participates in quorum |
| `make chaos-compute` | SIGKILL compute with its volume retained; reconnect and reconcile complete state after restart |
| `make compute-replacement` | Delete the owned compute volume; bootstrap fresh from pageserver/WAL and verify all baseline and recovery data |

The Go producer attempts 100-row COPY transactions with a 100 ms pause, bounded
connection/statement timeouts and unique IDs. It does not blindly replay ambiguous
mutations. An external fsynced journal records attempts, ACKs, errors and flush LSNs.
Post-recovery progress requires three new acknowledged batches before stopping.

The four fault entry points build the shared Rust phase reporter with Cargo
before touching Compose. The tracked source links point to the common
GreptimeDB reporter and the Neon host bridge. This example builds its own
binary under `.build/observation-report` and pins it across the fault.
`make check-observation-report` runs offline checks. The Rust reporter matched
all five retained reports covering 133,600 acknowledged rows and 1,874 live
reads. All 21 retained artifact hashes matched, including the previous failed
compute attempt. No Compose fault was rerun for the reporter migration.

Fault targets also build the shared Neon storage checker locally. It finds the
largest acknowledged LSN and requires flush and commit progress on exactly
`sk0`, `sk1` and `sk2`. `make check-storage-evidence` runs offline controls.
Replay matched ten retained before/recovery decisions across the five runs.
The journal prefixes were reconstructed from the recorded cutoffs. All 11
selected input hashes matched, including the earlier failed compute record.
Independent verification checks every payload and historical ACK and rejects partial
COPY transactions, including partially visible ambiguous transactions. This bounded
fault load is not a throughput benchmark.

| Latest case | Recovery incl. 30 s hold (s) | ACK rows | Ambiguous transactions | Read errors | Missing/wrong known reads |
|---|---:|---:|---:|---:|---:|
| process / sk0 | 37.624 | 37,900 | 0 | 0 | 0 |
| disk / sk0 | 38.981 | 38,700 | 0 | 0 | 0 |
| process / sk1 | 37.496 | 37,500 | 0 | 0 | 0 |
| compute / compute | 37.590 | 9,700 | 244 | 244 | 0 |
| cache / compute | 37.712 | 9,800 | 244 | 244 | 0 |

Full historical verification checked **133,600 acknowledged rows across five
journals**, with **zero missing ACKs, wrong/duplicate rows or partial COPY
transactions**. All attempted ambiguous compute transactions were absent in this
run; this is an observation, not a guarantee that failed responses never commit.
Independent readers remained live throughout outages and native recovery. Each
case also proved **19 unrelated containers** retained their IDs and start times.

Before and after injection, all three safekeepers had to pass a frozen externally
witnessed ACK LSN barrier, including native flush and commit positions. Read-only
polling tolerates a not-yet-ready timeline until its bounded deadline while the
load remains live. The Go writer has an explicit ten-second COPY/LSN deadline.
The disk case invoked native `pull_timeline`; a null response can mean native
peer recovery had already created the timeline, not a measured manual download.
The subsequent sk1 outage demonstrates the repaired sk0 is usable.

The full million-row branch was independently read again after all five recovery
cases without creating another logical copy. Original failed restart evidence
remains in archived earlier results; it is not counted as a passing case here.

## Gotchas and limits

- This pinned self-hosted image contains PostgreSQL 17.5. It uses the upstream
  emergency control-plane path and one pageserver; managed Neon’s HA, autoscaling,
  production security and upgrades are not qualified by these results.
- Runtime `/tmp` is tmpfs. A fresh clustered SIGKILL/restart run failed on a stale
  Unix-socket lock in Docker’s persistent writable layer. It was recovered with
  the database volumes retained, then compute-crash and empty-cache tests passed.
  The failed journal/diagnostics remain in the clustered results.
- PostgreSQL initialization uses SQL/HBA files, avoiding execution of a bind-mounted
  shell script. Standbys need mode 0700. Persistent slots prevent required WAL from
  disappearing; fast basebackup checkpoints avoid the default spread-checkpoint
  wait. Fast checkpoints trade extra I/O burst for shorter bootstrap.
- An empty command-line `synchronous_standby_names` overrides `ALTER SYSTEM` and
  would make the comparison asynchronous. It is omitted; native quorum state is
  checked before seeding. A Ready PostgreSQL container alone is insufficient.
- The native compute JSON requires `vartype` on every setting; the original
  appended `synchronous_commit` entry failed schema parsing until corrected.
- Not tested: pageserver loss/rebuild, S3 outage, quorum loss, storage-controller
  failover, network partition, TLS/authentication, upgrades, resource exhaustion,
  sustained load or recovery from an independent backup. One failed multi-component host is outside this lab’s redundancy boundary.

The final five-command lifecycle and cleanup passed. Raw reports and previous
completed/failed runs remain under ignored `results/`. No owned containers or
volumes remained. Local credentials/plaintext endpoints are lab configuration,
not a security qualification.

## Sources

- [Pinned upstream self-hosted topology](https://github.com/neondatabase/neon/blob/77e22e4bf09d88b70b4a83a38c2f6de6301816b4/docs/docker.md).
- [Pinned pageserver timeline/branch APIs](https://github.com/neondatabase/neon/blob/77e22e4bf09d88b70b4a83a38c2f6de6301816b4/pageserver/src/http/routes.rs).
- [Pinned safekeeper recovery/status APIs](https://github.com/neondatabase/neon/blob/77e22e4bf09d88b70b4a83a38c2f6de6301816b4/safekeeper/src/http/routes.rs).
- [Pinned local/S3 storage configuration](https://github.com/neondatabase/neon/blob/77e22e4bf09d88b70b4a83a38c2f6de6301816b4/libs/remote_storage/src/config.rs).
- [PostgreSQL basebackup/slot/checkpoint options](https://www.postgresql.org/docs/17/app-pgbasebackup.html).
- [pgx native COPY implementation](https://github.com/jackc/pgx/blob/v5.7.6/copy_from.go).

## Source and build

The first lifecycle command uses the same tracked Rust tool's archive feature
before preparing a new context. `make archive-lifecycle-rust` retries a reserved
archive after interruption; pending archives block workload, fault and teardown
commands. The helper requires an exact successful cleanup flag and successful
runtime listings before moving evidence. Previously recorded failures keep their
original bytes and verdicts. This is process-interruption recovery, not a claim
of power-loss-safe archive publication.

Offline replay used the actual retained result tree with fake Docker runtime
inventories, comparing every body with the old archiver. No new Docker lifecycle,
recovery experiment or benchmark ran for this migration.


`orders-workload/` links to this system’s tracked workload source. The first
lifecycle command builds the Rust helper through the tracked
`context-preparer/` link and materializes the local Docker context at
`.build/orders-workload/`. `make check-prepare-rust` runs offline controls.
Replay matched all **9** workload files, including modes and hard-link identity.
The application runs as this example’s Compose service and owns its state.

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Bring supported pageserver/S3 outage, WAL-quorum-loss and restore cases from the Kubernetes scenario into this Compose deployment.
- [ ] Test peer partitions, supported rolling changes and bounded resource pressure; verify frozen LSNs and every historical acknowledgement.
- [ ] Qualify independent physical backup/control-plane recovery and layer-GC/retention behavior; a branch alone remains insufficient backup evidence.

## File organization

- [`scripts/`](scripts/): lifecycle, fault and report controllers.
- [`config/`](config/): contracts and configuration.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.


## Garage bootstrap admission

The tracked `garage-bootstrap/` planner source and bootstrap-facade links build
into this example's own `.build/garage-bootstrap/`. `make garage-bootstrap`
checks nine distinct native peers, their fixed service addresses and the owning
project/checkout before running the original ordered initialization; all native
commands use the admitted immutable container IDs. `make check-garage-bootstrap`
runs Rust and fake-Docker host controls. The bootstrap lock serializes separate
invocations; a present malformed marker is refused rather than treated as fresh.

The marker proves prior initialization, not current layout or storage health.
The stale-marker/layout-0 failure stays failed. Eight real retained rosters and
nine original hashes were replayed with projected Docker observations; no live
bootstrap/reopen ran. This support lab retains Garage 2.5.0. See the
[shared bootstrap contract](../../../garage/s3-cluster/README.md#garage-bootstrap-admission)
for credential, publication and interruption limits.

### Fault custody and retained evidence

The four fault commands build the local Rust storage checker before any Docker
contact. Its Compose policy admits the selected immutable container ID, exact
project/checkout labels and named writable data mount, checks every recorded
survivor's unchanged incarnation, requires a new target process start after recovery,
and distinguishes retained-container restarts
from new-container/new-volume replacement. Python collects the narrow runtime
fields and executes the fault/recovery commands; kill/remove use the admitted
container ID. The outage progress cut is sampled after successful kill and any
volume removal, before the hold and explicit restart; earlier ACKs cannot qualify
as surviving writes. Before, immediately before injection, and after recovery, exclusive
`results/<case>-custody-*.json` captures retain the checker binary/source digests and the
sanitized input. Volume removal uses a final name/creation/label/driver check;
Docker offers no atomic name-plus-creation precondition, so concurrent lifecycle
operations against this project remain unsupported.

The checker also pairs writer attempts with ACK/ambiguous outcomes before progress
can qualify, rejects duplicate/overlapping ranges and malformed complete frames,
and assembles the existing result only after full reconciliation and three-copy
WAL barriers. A partial final frame is pending while the writer is live; completed
reports require all frames and outcomes. `make check-storage-evidence` exercises
these controls without a daemon. Offline replay exactly matched the five retained
reports and 133,600 acknowledged rows; all original journal/result bytes and the
older failed compute receipt remain unchanged. Original Docker inspections were
not retained: admission/replacement tests reconstruct those envelopes and are
synthetic, while the writer journals, survivor IDs/start times and report values
are genuine. No new Docker fault or performance trial ran for this change.

The compiled storage source digest covers its Cargo manifest/lock, build script
and both Rust modules. Direct controllers compare that digest with current local
source and retain the binary pin before and after each check; stale builds stop
before runtime inspection. Python retains process supervision and always attempts
writer drain, diagnostics and log closure even if reader cleanup fails, preserving
the primary fault error.

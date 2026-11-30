# Minimal Apache Ozone S3

One SCM, one OM, one DataNode and one S3 gateway, using **Ozone 2.2.2**.
This is the smallest useful deployment of these roles, not a single process or
a highly available cluster. Buckets use `OBJECT_STORE` layout and `RATIS/ONE`.

## Quick start

Requires Docker Compose and Rust/Cargo 1.98 or newer on Linux or macOS. From the
repository root, `EXAMPLES_LOAD_DOTENV=0 nix develop` supplies the pinned toolchain;
then change into this directory. Make builds the native Rust deployment controller
with its committed Cargo lockfile. The Rust S3 workload builds inside Docker.

1. `make docker-up` — build the workload and start the four native roles.
2. `make up` — create the local bucket and write ten deterministic objects.
3. `make test` — independently list and verify every acknowledged object body.
4. `make down` — verify retained data and seal the cleanup witness.
5. `make docker-down` — verify again and remove this example's infrastructure and volumes.

Run commands separately when repeating setup: `make up` verifies existing data
instead of reseeding it. `make status` shows the owned containers.

## Files and isolation

| Path | Role |
|---|---|
| `compose.yaml`, `deploy/ozone.env` | Pinned native images, persistent volumes and single-copy settings |
| `object-workload/` | Symlink to the repository-tracked Rust S3 workload in `../s3-recovery/object-workload` |
| `deployment-controller/src/source.rs` | Materialize source as hard links/copies into ignored `.build/object-workload` and verify every embedded build-input hash |
| `deployment-controller/src/{lab,checks}.rs` | Native lifecycle, complete-writer gate and exact ten-object readback |
| `deployment-controller/src/{ownership,teardown,state}.rs` | Resource identity receipts, serial advisory lock and recoverable teardown/archive |
| `deployment-controller/src/command.rs` | Bounded native subprocesses, cancellation and ambiguous-tool receipts |
| `reports/SMOKE.json` | Compact executed result |
| `results/` | Ignored journals, logs and retired witnesses |

No sibling lab needs to run. Containers use an internal Compose network and an
explicit local endpoint, `http://object-store:8333`. There are no published ports,
host AWS configuration mounts or real cloud credentials. The Compose project is
`ozone-single-node-<checkout-hash>`; its workload tag and one-shot names use the same
canonical-path suffix, isolating concurrent checkouts. Cleanup is limited to the
exact container IDs, four volume creation identities and network ID recorded by
this example. The generated Docker context, Cargo caches/builds and raw results
remain ignored; neither a sibling lifecycle nor a host Python interpreter is used.
Materialization rejects a symlinked/non-directory `.build` parent and any overlap
with tracked workload source before removing an old generated context. Make also
checks the Cargo cache and target paths before the compiler writes. Atomic
manifest replacement unlinks a pre-existing output symlink without writing
through it. Isolated sentinel regressions reproduce both former source-damage
paths. Cleanup also rejects linked/non-regular witnesses in active and archived
locations before deleting infrastructure; regular hardlinks remain supported.

`make check` runs offline Rust tests, formatting and strict Clippy checks. The
regressions cover incomplete/ambiguous writers, incorrect readback summaries,
source-cache invalidation, serial locking, changed resource identities, archive
collisions and every source-move interruption boundary. Subprocess tests exercise
output limits, deadlines and SIGINT/SIGTERM with a descendant process. The leader
stays waitable until the controller fences the owned CLI/plugin process group.
Descendants remaining after CLI exit are fenced and reported as ambiguous even
if they redirected their output streams. The controller uses macOS process-group
inspection or readable Linux procfs in its own PID namespace to check that the
group has stopped. In a container, use that container's private procfs. The
two-second fencing and reap timeout bounds asynchronous waiting. Synchronous OS
observations cannot be cancelled independently. An accepted Docker-daemon
operation can still complete after its CLI exits.

The updated runner passed all 27 controls on ARM64 macOS and Linux, including
process-group fencing, signal interruption and a synthetic procfs record for a
zombie leader with live sibling threads. The Linux run used a disposable
container and its own `/proc`.

Teardown seals a fresh source/readback proof and reserves an exclusively owned
archive before deleting anything. `make docker-down` can resume after partial
native removal or partially moved evidence, checking exact surviving resources
and the unchanged original ACK journal. Repeating completed cleanup verifies the
archive and absence of owned resources. Completion is recorded only after the
archive's immutable result is atomically published to ignored `results/SMOKE.json`.
A retry repairs interrupted publication. A fresh ten-object lifecycle and repeat
cleanup verified exact bodies, generated a new ignored report and preserved the
tracked `reports/SMOKE.json` byte for byte. Unexpected resources or changed evidence
block cleanup rather than being adopted or deleted. Raw evidence is retained in
`results/retired/`.
Interrupted publication may leave regular files with reserved staging names in
that owned archive. Retries retain and ignore them; partial bytes never become
published evidence. Unknown names and linked/non-regular staging still fail closed.

An interrupted setup/tool command leaves `setup-pending.json` or
`pending-tool.json`. Further lifecycle work fails closed: inspect the recorded
native task, its full operation effects and the ACK journal before manually
reconciling that receipt. Do not remove a receipt merely to retry a mutation or
delete surviving data. Automatic recovery of an interrupted initial setup or an
ambiguous writer is not claimed.

## Executed result

On 2026-11-28, **10/10 PUTs acknowledged**, each with **1,024 value bytes**:
**10,240 logical value bytes** total. Fresh-process verification listed all ten
objects, checked exact bodies and reported **zero missing or mismatched objects**.
Retained-state `make up`, repeat verification and the complete five-command
lifecycle passed. All four owned data volumes were removed after final readback.

Review regression checks now reject incomplete or ambiguous writer completion,
even when a partial acknowledged set reads back correctly. The full lifecycle and
separate retained-state setup passed again with this gate. `make check` exercises
truncated-corpus cases. Cached workload reuse requires an exact embedded source
manifest matching this example's materialized Docker context; otherwise it builds
and verifies the image locally.

This minimal example was **not benchmarked**. Its operation timings are diagnostic
smoke-test measurements, not throughput, compression or storage-efficiency claims.
A fresh process does not establish physical cold storage.

The Rust controller's full five-command lifecycle passed on **2026-11-29**:
**10/10 ACK objects, 10,240 value bytes, zero missing or wrong bodies**. A separate
retained-state `make up` verified the same corpus without reseeding. Repeated
cleanup passed, including completed-archive retries after the publication and
no-follow witness fixes; independent Docker listings confirmed no owned containers,
volumes or networks remained. **25 offline tests**, formatting and
strict Clippy passed; the signal helper runs in subprocesses for both signals.
The Python controller and its replaced tests/preparation script were removed.
The [smoke report](reports/SMOKE.json) links the archived case and source-witness
hash; raw lifecycle logs remain ignored under the repository's `.build/migration/`.

Resource coverage remains incomplete: native Rust workload cgroup captures are
retained with the case, but this minimal lifecycle did not collect per-role Ozone
CPU/memory series, backend disk-I/O/space growth or a native compression ratio.
Those values are unmeasured here; resource limits are not substitutes. The
correctness pass does not qualify a holistic performance comparison. The replicated
examples have their own separately scoped measurements.

## Limits and next steps

`RATIS/ONE` provides no redundant data copy. Losing this DataNode's disk can lose
all objects; single OM/SCM outages stop their roles. Disabled security, one Docker
VM and small resource limits do not establish production readiness. This example
does not claim failover, independent backup/restore or Kubernetes coverage. Use
the separate [replicated recovery lab](../s3-recovery/) for measured metadata
election, DataNode repair and its documented failed outcomes.

Configuration follows the tagged [single-node Compose example](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/compose/ozone).
See the [Ozone release downloads](https://ozone.hadoop.apache.org/download/) for release artifacts.

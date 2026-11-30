# Ozone local S3 recovery

## Quick start

Prerequisites: Docker Compose v2, the repository’s pinned Rust/Cargo toolchain
(`EXAMPLES_LOAD_DOTENV=0 nix develop`), `curl`, about 14 GiB of available
container memory and disk headroom for native images, Rust builds and data.
The workload builds/runs in Docker; the host Rust toolchain builds only its
example-owned controller. No host JVM toolchain is needed.

1. `make docker-up` — start the owned OM/SCM/DataNode/S3 topology.
2. `make up` — build Rust, provision RATIS/THREE and verify a healthy control.
3. `make test` — read every acknowledged body and reconcile ambiguous writes.
4. `make down` — verify histories and remove workload actors.
5. `make docker-down` — verify again, delete owned infrastructure/state and archive ignored histories.

Executed **2026-11-28 Pacific / 2026-11-29 UTC**, performance **level 3**.
Retained `docker-up`, repeated `up`, fresh `test` and verified teardown ran.
Teardown initially failed after all volumes were removed because an old image
was already absent. Corrected resumable cleanup passed; the original error is
retained. This does not mean every fault target passes.

## Native controller migration

The Make targets now build the self-contained Rust controller. Three independent
reviews and 54 offline checks passed. Native startup, the control workload,
OM failover, DataNode repair and retained setup passed. The aggregate
`test-production` **failed** its final native replica check. Verified teardown,
repeated cleanup and offline report replay passed. The original evaluation tables
later in this README remain historical measurements.
The existing Rust S3 workload and its locked dependencies are unchanged.

The first native `docker-up` attempt failed before resource or data creation:
the anonymous Docker config hid Docker Desktop's installed Compose plugin, so
`docker compose --env-file` was rejected. A controlled version probe found
Compose v5.1.4 using Desktop's bundled plugin directory. The controller now
exposes only fixed Desktop/system plugin installation paths in its lab-owned
config, without auth entries, credential helpers or user plugin directories,
and checks Compose before recording bootstrap intent or creating resources.
Linux's standard system plugin paths remain available. The original failure
captures are preserved. The retry refused the first attempt's incomplete intent;
manual reconciliation found no owned containers, volumes or networks and preserved
that intent before retrying. The next attempt exposed an unquoted interpolation
in the Compose volume list. Quoting the complete scalar fixed parsing; a new
`compose config --quiet` gate now rejects invalid configuration before recording
intent. Its failed intent was likewise preserved after empty native inventory
checks. Corrected startup passed. The following `make up` refused an unchanged
init container because Docker returned its eleven mounts in a different order.
The captured IDs and mount fields agree. Normalizing both mount lists fixed the
comparison without changing the ownership receipt; changed fields and duplicate
destinations still fail. The retained-state retry passed with **34 objects,
39,845,888 acknowledged bytes, zero missing bodies and zero mismatches**. All
failed invocations remain failed.

| Native recovery case | ACK objects | ACK bytes | ACKs during outage | Ambiguous writes | Full-body verification |
|---|---:|---:|---:|---:|---|
| Healthy, including multipart | 34 | 39,845,888 | n/a | 0 | Passed |
| OM leader crash | 147 | 38,535,168 | 132 | 0 | Passed |
| DataNode crash and repair | 275 | 72,089,600 | 141 | 2 | Passed; both ambiguous bodies also present and exact |

The OM replacement leader was observed after **9.277 s**. Three healthy closed
copies on a replacement holder were observed **66.185 s** after the DataNode
crash, before restarting that node. These include polling overhead. Intentional
first-write gates are excluded from claims about failover downtime; successful
latency histograms exclude the two approximately 10-second ambiguous PUTs.

Final native replica verification checked **458 keys** and failed **184**:
34 healthy, 147 OM-case and 3 DataNode-case keys. Across 462 blocks it reported
188 missing-container replica references, each with two other passing replicas.
All 456 acknowledged bodies and both visible ambiguous bodies remained readable.
The failed native check resembles the original missing-container/location symptom;
these records do not establish its cause or physical data loss. Logical readback
and protected-container repair do not override that failed qualification.
One separate post-recovery check failed the same 184 keys. The original
aggregate result remains failed.

The [native migration report](reports/RUST_CONTROLLER_VALIDATION.json) records
every case, both failed replica checks, source identities, resource reductions
and independently checked cleanup. Native diagnostics below are paced recovery
observations, not an isolated capacity comparison:

| Case | Successful PUT p50 / p99 (ms) | Sampled aggregate memory peak (MiB) | Highest actor mean CPU (% of one core) | Last allocated data bytes |
|---|---:|---:|---:|---:|
| Healthy | 35.679 / 1,224.703 | 4,202.8 | 37.63 | 2,172,854,272 |
| OM failover | 24.447 / 61.759 | 4,366.4 | 20.90 | 2,290,728,960 |
| DataNode recovery | 20.815 / 124.543 | 4,951.0 | 50.38 | 2,849,525,760 |

Memory and directory observations are serial samples, not simultaneous native
high-water marks; directory bytes include metadata and logs. CPU values describe
observed actor intervals, not the whole stack. The report retains per-device disk
read/write bytes and operations, interface traffic, counter gaps and limits.
Source gzip-6 samples are **695 / 262,207 bytes** for two **262,144-byte** bodies;
these measure input compressibility, not Ozone's storage compression or CPU cost.
Host controller resources and physical disk latency/queue depth remain unmeasured.

Each checkout gets a deterministic `ozone-s3-recovery-<checkout-hash>` Compose
namespace. Native data journals live in `results/native-state/cases/`, bound to a
separate expected-case inventory, per-case source seals and immutable workload
image IDs. `results/native-retired/<generation>/` preserves completed generations;
the original `results/retired/` and `reports/QUALIFICATION.json` are unchanged.

`make check` performs offline formatting, regression tests and strict Clippy.
`make historical-replay` independently reduces the retained five cases, ten
resource captures, replica checks, rolling restart and final I/O counters. Counts,
verdicts, hashes and source identities match exactly; floating-only comparisons
allow at most four ULP for JSON decimal round trips. Replay is not a new run or
historical process-epoch qualification. Explicit replay fails when its ignored raw
corpus is unavailable. `make report` writes only ignored
`results/native-report.json`. Any historical raw footprint requires complete
strict replay. Without old raw files, a validated native generation references
the tracked historical report by path and SHA and marks its raw evidence
unavailable/not replayed. Native evidence and per-device epoch-qualified
diagnostics remain separate from the original measurements.

`make cli` runs a managed, bounded native OM-role query. It no longer opens an
unmanaged interactive shell. For another native Ozone query, use argv directly:

```sh
.build/controller-target/debug/ozone-recovery-controller cli -- admin scm roles --service-id scmservice --json
```

Interrupted processes retain their task receipts and captured streams under
`results/native-tasks/`. The controller never blindly replays an ambiguous mutation
or adopts a task by its name. Inspect the recorded local endpoint, immutable ID,
actual task and journals first. `make finish-tasks` captures/removes only tasks with
sealed immutable IDs which have already stopped; failed original exits remain
failed. A launch receipt without an ID needs explicit manual inspection and
reconciliation. A failed case containing ACKs blocks destructive cleanup until its
original witnesses and effects have been explicitly reconciled.

Image-source probes during bootstrap and retained setup also use these managed
tasks, with no network and an immutable image ID. Their launch receipts survive a
Docker-client interruption. The regression suite passed **56 tests**. A fresh
local lifecycle reconciled **32 acknowledged objects** and retained receipts for
both successful probes. A separate Docker check found both probe IDs and all
**12 service containers, 11 volumes and one network** absent after teardown.
The earlier replica-check failures remain part of the recovery results above.

The diagnostic controller actions `recover-direct-memory` and
`reconfigure-before-input` retain the old correction capabilities, restricted to
zero-ACK precondition cases and exact persistent-volume identities. They retain
original failed statuses and independently read any published ambiguous bodies;
they do not automatically replay obsolete sizing changes. An interrupted
bootstrap or configuration correction fails closed with its intent retained.
Inspect before manually reconciling it; automatic adoption is not supported.

Fault injection seals its immutable target and local endpoint before sending the
kill request. Even an ambiguous kill or controller interruption runs bounded
restoration against that exact container ID; successful restoration never changes
the original failed outcome. Native command groups are fenced before reaping their
reserved leader, including on capture errors. This does not claim containment of
programs that deliberately escape into another process session.

Repeated cleanup revalidates the archived expected-case inventory and original
source proof. Historical report publication also replays the retained corpus
before replacing the native report, so missing historical cases cannot disappear
silently from a later publication.

The native resource sampler brackets counters with container identity and native
`StartedAt` epochs, and excludes changing/decreasing or nonpositive-time intervals.
New disk-I/O reductions retain device major/minor identities and require matching
field/device sets; unavailable fields or changed sets create gaps. Stacked devices
are never summed into an alleged physical total. Historical arithmetic is preserved
only for replay.
Samples and serial disk observations remain diagnostics. Host controller CPU and
memory, isolated compression CPU cost, physical device latency/queue depth and
independent-host failures remain unmeasured; this migration adds no sustained
comparison or performance winner.

## Architecture and files

Apache Ozone **2.2.2**, revision
`01e1be11f064b770dec1c0452f3e669e1125563f`, digest-pinned in `compose.yaml`.
Three OMs and three SCMs replicate metadata; four DataNodes hold **three Ratis
copies plus spare repair capacity**; one S3 gateway exposes the private endpoint.
All members share one Docker VM/default rack, not independent hosts/disks/zones.
The single gateway is a service failure point. OBJECT_STORE/RATIS/THREE is read
back from the effective bucket, not inferred from YAML.

| Path | Responsibility |
|---|---|
| `compose.yaml`, `deploy/ozone.env` | Owned network/volumes, limits and lab timers |
| `config/backend-contract.json` | Operations, retry/deadline rules, fault expectations and omissions |
| `object-workload/` | Rust source, locked dependencies and multi-stage Dockerfile |
| `deployment-controller/` | Native Rust lifecycle, task ownership, source/history checks, topology, recovery, resource sampling and offline tests |
| `scripts/`, `tests/` | Original Python implementation and tests, retained during native migration validation; observer aliases retain their original repository targets |
| `tests/` | Reject dead/stale copies and failed native JSON verdicts |
| `docs/` | Failed configurations and source-backed verifier investigation |
| `reports/QUALIFICATION.json` | Numeric outcomes, resource samples and evidence identifiers |
| `results/`, `.build/` | Ignored journals, native logs, receipts and build artifacts |

`observe.py` and `resource_report.py` are tracked symlinks to stateless measurement
scripts under `observability/incident-platforms/docker-compose/`. They execute
directly; no sibling Makefile, generated data or lab state is required. The Rust
Docker context is local. Image source hashes reject a stale cached executable.

Services use an internal network, **no published ports**, fake signing credentials
and **disabled native security/ACL enforcement**. Real AWS configuration,
credentials, accounts and buckets are never loaded/mounted. The SDK refuses any
endpoint except `http://object-store:8333`. This is not security qualification.
Daemons run as UID/GID 1000:1000; an init container assigns only owned volumes.

## Workload and benchmark

Rust `object_store` **0.14.2**, deterministic seed **20261128**, unique keys,
exact SHA-256 body witnesses, one in-flight PUT, **5 s connect / 10 s request /
15 s outer PUT deadline**, **zero retries**. Source records are fsynced before
request and after ACK. Errors/timeouts remain ambiguous until reconciled.

Objects are **262,144 B**, alternating compressible/high-entropy bodies. Healthy
control adds **two 15 MiB multipart objects**, each three 5 MiB parts, ACKed only
after completion. Fresh readers verify full bodies and LIST membership, including
visible ambiguous keys. Live readers alternate old/recent ACK keys. Previously
written/cached data are **not physical cold reads**. Multipart under faults,
overwrite/delete/versioning and TTL remain unrun.

Fault writers pause **250 ms** after each operation. Make knobs: `OBJECTS=512`
is a safety ceiling, `CONTROL_OBJECTS=32`, `PAYLOAD_BYTES=262144`. The controller
stops the live writer after recovery; actual counts vary. Single paced trials
measure recovery, not sustained capacity or a performance winner.

| Case | Attempted / ACKed | Final readback | Successful PUT p50 / p99 |
|---|---:|---|---:|
| Healthy | 32/32 + 2 completed multipart | 34 objects, 39,845,888 B | 25.343 / 257.791 ms |
| Elected OM loss | 153/153 | 153 exact bodies | 25.007 / 51.551 ms |
| Actual DataNode loss | 231/229 | 229 exact ACK bodies + 2 exact ambiguous bodies | 17.711 / 60.607 ms |

Total: **416 ACK objects / 139,984,896 B**, zero missing/wrong bodies. Another
**three ambiguous writes** eventually appeared exactly: two from DataNode loss,
one from a failed sizing case. Final native inventory: **419 keys**.

Successful-only histograms exclude failures: the two DN timeouts were about
**10 s each**, maximum ACK gap **40.095 s**. Successful PUT maxima were **6.070 s**
(OM) and **6.533 s** (DN); p99 alone hides those stalls.

Actual OM leader **om3** was killed; **om2** led after approximately **7.046 s**,
including CLI observation cost. **142 ACKs** occurred while the original was down.
All **192 live GETs** passed, but an old-key GET took **6.086 s**. Three metadata
members returned before source shutdown.

**dn4** held both the protected closed container and an active write pipeline.
After killing it, the controller required native DEAD state and repair onto
surviving spare capacity **before restarting it**. Protected container **2** had
**22,282,240 B, 47 blocks, sequence 369** on all three healthy CLOSED copies.
A new holder was proved **57.778 s** after injection; the original later rejoined
and excess copies were pruned. **115 ACKs** occurred while it was down and all
**406 live GETs** passed. This is retained-node process loss, not permanent disk
loss or whole-host survival.

### CPU, memory, disk and compression

Docker Desktop ARM64: **11 CPUs, 26,216,296,448 B RAM**, Linux
`6.12.76-linuxkit`, Docker **29.5.3**, one ext4-backed VM. Other experiments were
stopped. Most native roles: 0.5 CPU/1 GiB; gateway 1 CPU/1 GiB; DNs 0.5 CPU/
1.5 GiB, **384 MiB heap + 384 MiB direct memory**. Workloads: 1 CPU/512 MiB;
separate admin actor: 0.5 CPU/512 MiB.

| Observation window | Aggregate sampled peak memory | Measured CPU core-seconds, summed |
|---|---:|---:|
| OM loss | 4.434 GiB | 47.340 |
| DN loss | 4.896 GiB | 92.370 |

The report includes per-actor CPU utilization (percent of one core), memory,
disk read/write bytes, network bytes and counter resets. The DN trial's sum of
per-role allocated-directory maxima was **2,882,899,968 B**, including logs,
metadata, Ratis and copies. This is an upper bound from different sample times,
not a synchronized peak or compressed payload size.

Final verification cgroup deltas across native roles: **0 physical read B /
0 read I/Os**, **2,031,616 write B / 303 write I/Os**. Cache can serve GETs without
physical reads. Per-role elapsed windows and bytes/s/IOPS are recorded. Fault-
window device IOPS, I/O latency and queue depth were unavailable.

Gzip-6 input samples: **262,144 → 695 B** (repeated), **262,144 → 262,207 B**
(high entropy). This measures source compressibility; **native codec compression
was not isolated**. Replicas/WAL/metadata prevent treating directory/source bytes
as a codec ratio. Matched SeaweedFS/Garage/Ceph trials remain unrun; no winner.

## Fault commands and negative results

- `make om-failover`: live writer/reader, actual elected leader loss/return.
- `make datanode-loss`: actual holder loss, DEAD/repair proof before rejoin.
- `make replica-check`: complete inventory and three native per-replica checks;
  inspect the JSON verdict even when the native process exits zero.
- `make rolling-restart`: retained OM followers then leader under fresh read-only
  probes. **Failed strict availability: 18/19 passed**, one timed out; later data
  verification passed. No live-writer upgrade claim.
- `make test-production`: serial readback, OM loss, DN loss, readback and native
  replica checks. The final check may reproduce the stale-location failure;
  fail rather than silently restart metadata to obtain a pass.
- `make report`: offline reduction of retained raw evidence to curated JSON.

The report curator indexes active cases and every retired lifecycle, including
failed cases, and rejects duplicate case identities or paths. Its archive
regression test covers multiple retired lifecycles. Re-reduction after this fix
left all previously published result values unchanged; it is not a new live run.

Preserved findings:

1. [128 MiB container versus 256 MiB block](docs/failed-small-container/): PUT
   HTTP 500, zero ACKs and no published key. Corrected to upstream's 1 GiB
   container without formatting state.
2. [128 MiB direct-memory starvation](docs/failed-direct-memory/): Ratis allocation
   failed while containers ran/appeared HEALTHY. A timed-out PUT published later
   with its expected hash. Rolled DNs to 384 MiB direct memory, retained volumes
   and repeatedly verified the original object.
3. [Replica verifier used former locations](docs/replica-verifier-cache/): native
   exit 0 but **191/419 keys failed** after placement changed; S3 bodies and
   current SCM placement were correct. Retained OM restarts yielded **419/419
   passing three native checks**, but one read timed out during the sequence.
   Both outcomes remain reported.

`make preserve-stop` stops owned roles while preserving state. Diagnose native
logs, ACK/ambiguity journals and SCM/OM placement, then verify exact bodies after
recovery. Never reset/reseed to hide failure. `docker-down` is destructive and
requires verification; pending receipts allow partial teardown to resume.

## Remaining coverage and sources

[Minimal single-copy](../single-node/) and [Kubernetes](../kubernetes-statefulset/)
deployments have separate results, including a failed Kubernetes OM availability
case. SCM/gateway loss, empty-disk replacement, quorum loss,
partitions, scaling/drain, upgrades, independent backup/restore, retention,
erasure coding, multipart during faults and matched S3 competitors are later
work. No power-loss durability, production security, independent failure domains
or general linearizability proof follows from this local exercise.

Inspected: [tagged HA deployment](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/compose/ozone-ha),
[replication manager](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-hdds/server-scm/src/main/java/org/apache/hadoop/hdds/scm/container/replication/ReplicationManager.java),
native CLI help for OM roles, buckets, container inspection and replica checks.
The manager's default **300 s post-safe-mode delay** can defer repair on a fresh
startup; the measured fault ran after warmup. Short lab heartbeat/dead intervals
are not recommended production defaults.

# Ozone local S3 recovery

## Quick start

Prerequisites: Docker Compose v2, Python 3.13 on PATH, about 14 GiB of available
container memory and disk headroom for native images, Rust builds and data.
The workload builds/runs in Docker; no host Rust or JVM toolchain is needed.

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
| `scripts/` | Thin Make dispatcher plus focused lifecycle, topology, evidence, scenario, diagnostic and teardown modules |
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

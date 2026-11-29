# Apache Ozone S3 on Kubernetes

Three OM members, three SCM members, four DataNodes and one S3 gateway on an
example-owned kind cluster. Executed with **Ozone 2.2.2** on 2026-11-29:
healthy control and DataNode repair passed; **OM-outage availability failed**.
Post-recovery data readback passed. This is not a qualified HA deployment.

## Quick start

Requires local Docker, kind and Go 1.26 or later for the standard-library
controller. Rust application compilation and checks run inside Docker. Matching
kubectl 1.37.0 is downloaded to `.build/bin/` and SHA-256 verified.

1. `make kind-up` — build the Rust workload and create the private three-worker cluster.
2. `make up` — deploy the native roles, verify RATIS/THREE and seed the control corpus.
3. `make test` — read and verify every completed case's acknowledged object bodies.
4. `make down` — verify again and remove the owned namespace and its PVCs.
5. `make kind-down` — remove owned kind nodes/volumes and the private kubeconfig.

Initial creation requires at least 20 GiB free Docker disk; never delete retained
data to bypass the check. The cluster is `ozone-statefulset`, its context is
**`kind-ozone-statefulset`**, and its kubeconfig is `results/kubeconfig`. Every
kubectl invocation explicitly includes that context; the user's default is unused.

## Architecture and source

Ozone is pinned to stable **2.2.2**, using architecture-specific immutable image
digests. Each OM/SCM member and DataNode has a separate StatefulSet and retained
PVC. Members 1/2/3 occupy workers 1/2/3; the fourth DataNode shares worker 1.
All roles still share one physical Docker VM and default rack: this does not prove
host/AZ independence or production readiness. Security and ACLs are disabled.

Headless Services publish stable names before readiness so HA bootstrap does not
depend on already-ready members. Native DataNodes advertise their stable Service
names rather than stale Pod IPs. TCP readiness is only a preliminary signal;
the controller additionally checks native membership and the bucket contract.

| Path | Responsibility |
|---|---|
| `controller/` | Go lifecycle, native membership interpretation, exact workload invocation, fault coordination and resource observation |
| `deploy/` | Native environment and readable JSON templates for role/workload Pods |
| `object-workload/` | Tracked symlink to the Rust S3 workload in `../s3-recovery/object-workload` |
| `.build/` | Ignored Go binary/cache, matching kubectl and locally materialized Docker context |
| `results/` | Ignored external fsynced source witnesses, native observations, logs and retired cases |
| `reports/` | Curated qualification, failed outcomes and recovery measurements |

The controller hard-links/copies the tracked Rust source into this example's own
build context. No sibling lifecycle, generated state or host Rust installation is
required. The source's exact endpoint allowlist is `http://object-store:8333`;
credentials are static lab values and AWS file/provider discovery is disabled.
There are no host AWS mounts or public cloud resources.

## Bounded level-3 tests

- `make benchmark`: three repeats of 128 single PUTs at 1 KiB and 256 KiB, exact
  fresh-body verification and healthy multipart publication. Override `OBJECTS`
  and `REPEATS`. Sequential calls establish practical latency, not saturation.
- `make om-failover`: sustained outage of the actual OM leader while writer/reader
  Pods continue; require a different native leader, at least 95% PUT ACKs and
  complete exact ACK readback. Override `FAULT_OBJECTS`, default 256.
- `make datanode-loss`: identify a native holder of both a closed control container
  and the live write pipeline. Hold its StatefulSet at zero replicas for at least
  45 seconds; require native DEAD state and three healthy, equal-sequence closed
  copies on surviving capacity before returning the original member.
- `make test-production`: serial test → OM outage → DataNode outage → test.

These faults are **controlled process outages using scale-to-zero with retained
PVCs**, not SIGKILL, permanent disk loss or whole-worker crashes. The live source
is finite; do not claim continuous writes throughout every rejoin. A failed case
blocks normal qualification and benchmarks. Error paths request role restoration,
release finite writers and stop readers without deleting their evidence. If the
controller itself is killed, inspect the fault record and explicitly restore the
recorded StatefulSet to one replica using this example's full context.

After finite actors have stopped, `make recover` independently verifies every
acknowledged object and any present ambiguous objects, then seals a recovery
receipt against the preserved source history. It never changes failed verdicts.
An independent fault or cleanup may proceed only with that matching receipt and
fresh readback. New source history invalidates the receipt; run `make recover`
again. `make test` and `make benchmark` still reject a failed original case.

## Executed outcomes

| Case | Measured outcome |
|---|---|
| Healthy control | 16/16 single PUTs of 1 KiB, plus two 15 MiB multipart objects, exact independent readback |
| OM leader outage | New native leader elected, but the gateway continued retrying the absent leader; old control GET timed out after 10 s. Failed availability gate. Writer eventually completed 251 ACKs and 5 ambiguous outcomes from 256 attempts. |
| OM recovery | Original member restored without resetting storage. All 251 ACK bodies verified, zero missing/mismatch. Two ambiguous writes were present with correct bodies; three were not observed at verification time, which does not prove they never committed. |
| DataNode outage | Removed a holder of the closed control container and live pipeline. Native DEAD detection and three matching surviving copies passed before return. 107 source ACKs occurred during 57.33 s of confirmed absence. |
| DataNode publication | 254 ACKs and two ambiguous outcomes from 256 attempts; final exact readback and restored four-member health passed. |
| Performance matrix | Blocked by the preserved failed OM case. No six-trial throughput qualification or performance winner is claimed. |

The OM failure is an observed S3-path availability problem in this configuration,
not evidence that the quorum lost acknowledged data. Gateway logs show old-leader
connection retries and stale leader suggestions during the outage; the exact
contribution of native retry/election/DNS timing is not isolated. The client has
no automatic retries and a 10 s request deadline, so internal recovery taking
longer is visible as an ambiguous application result. Do not increase deadlines
or replay inputs merely to relabel this run as passing.

Diagnostic PUT p50/p99 were **26.127/42.687 ms** in the failed OM case and
**19.103/84.415 ms** during DataNode loss, for successful requests only; the
10-second ambiguous outcomes remain separately counted. Maximum sampled
per-container working set was **475.9 MiB** across these cases. During the
DataNode case, `dn1` used **5.922 core-seconds** and wrote **178,311,168 bytes /
2,537 I/Os**, averaging **1.46 MB/s / 20.72 write IOPS** over the wider
122.43-second observation window. Its observed block reads were zero in this
cached workload; this is not a cold-disk result. Maximum sampled utilization of
an individual actor was **100.22% of one core**, not whole-stack CPU.

Allocated `/data` after the healthy control was **33,360–360,828 KiB per
DataNode** and **249,952–249,984 KiB per OM**. These contain metadata/logs and
replicated data, not just the source payload. Representative 256 KiB source
samples compressed with gzip-6 to **695** and **262,207 bytes**; these describe
synthetic input compressibility, not native Ozone compression. The
[curated report](reports/QUALIFICATION.json) retains per-role CPU, memory,
allocation, device read/write bytes/IOPS, network counter ranges, client settings,
image digest, environment and the failed verdict. Device latency and queue depth
were unavailable. These timings are recovery diagnostics, not repeated capacity
benchmarks.

Final recovery readback covered **523 acknowledged objects** across all three
cases (including two multipart objects), with zero missing/mismatched ACK bodies.
All four owned kind nodes and their volumes, the namespace/PVCs and private
kubeconfig were removed after verification. A separate repeated `make kind-down`
passed. Raw success/failure histories remain under ignored `results/retired/`;
fresh recreation after this lifecycle has not been rerun.

Before/after native cgroup counters and allocated `/data` directories accompany
kubelet CPU, memory, network and storage samples. Source PUT/GET latency and sample
compressibility come from the Rust workload. Retained logs, metadata, historical
cases and three copies must not be called an isolated compression ratio. Resource
observation includes setup/catch-up/verification; source timings have a different
window. Missing device counters/latency are unavailable, not zero. Existing data
in a new process does not establish physical cold storage.

## Gaps

The performance matrix remains blocked by the OM availability finding. Native
per-object replica-verifier coverage,
power loss, permanent disk replacement, quorum loss, scaling/rebalance, upgrades,
independent restore, retention and matched competing S3 systems remain unrun.
The independent [Compose recovery lab](../s3-recovery/) retains both its passing
results and stale-placement/restart-availability failures; they do not qualify
this Kubernetes deployment.

[Tagged deployment examples](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/k8s),
[tagged hostname resolution](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-hdds/common/src/main/java/org/apache/hadoop/hdds/HddsUtils.java).

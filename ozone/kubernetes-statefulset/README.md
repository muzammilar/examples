# Apache Ozone S3 on Kubernetes

Three OM members, three SCM members, four DataNodes and one S3 gateway on an
example-owned kind cluster. Executed with **Ozone 2.2.2** on 2026-11-29:
**the tuned gateway passes the bounded level-3 control, OM/DataNode recovery
and six-trial baseline**. The original stock-RPC availability failure remains
[documented separately](docs/stock-rpc-failure/). This local lab does not establish
production HA or physical power-loss durability.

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

`QUALIFICATION.json` uses schema 2: each run has one canonical case record and
`trials` indexes completed trial IDs. Repeated environments and full native
configurations are stored once with explicit references. Original raw evidence
paths, byte counts and SHA-256 hashes remain recorded. The cleanup preserved all
12 cases and 11 trials, including the original failed OM run and every published
measurement. Timestamped native replica observations prove only the sampled
container's replica state, not whole-dataset durability or independent restore.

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

Only the gateway changes its native RPC connection behavior: **1,000 ms TCP
connect timeout and zero extra same-address connect-timeout retries**. Native
`ozone getconf` confirms both values after startup. The client still uses its
10-second request deadline, no mutation retries and the original error budget.
The [failure analysis](docs/stock-rpc-failure/) explains the tagged implementation,
upstream fix and cache/restart requirements. These are local-lab settings, not
universal production defaults.

| Case | Tuned-profile outcome |
|---|---|
| Healthy control | 16/16 1 KiB PUTs plus two 15 MiB multipart objects; exact readback |
| OM leader outage | Different native leader while the original Pod was absent; 119 ACKs during 48.81 s absence; control GET passed during outage |
| OM publication/recovery | 255 ACKs and one ambiguous timeout from 256 attempts; all ACK bodies and the present ambiguous object correct; restored Pod had a new UID |
| DataNode outage | Native DEAD detection and three equal-sequence closed copies on surviving capacity before return; 94 ACKs during 54.30 s absence |
| DataNode publication/recovery | 254 ACKs and two ambiguous timeouts from 256 attempts; all ACK and present ambiguous bodies correct; original member returned with retained storage/new Pod UID |
| Retained setup and cleanup | Separate `make up` and final tests read 1,307 acknowledged objects, including multipart objects, without reseeding; three ambiguous objects were also present and correct. Namespace/PVCs, four kind nodes/volumes and private kubeconfig removed; repeated cleanup passed. |

The stock-RPC run remains a failed **251-ACK / five-ambiguous** OM-availability
case; successful data recovery never changes that verdict. A fresh tuned lifecycle
has a separately captured configuration/source identity. Reporting requires its
own healthy control, OM and DataNode gates and three trials per payload; it cannot
borrow passing gates from the old profile or invent missing historical identities.
Native Pod startup environments are checked against the ConfigMap so an update
cannot relabel unchanged Pods. Configuration changes require explicit safe rolling
maintenance; ConfigMap reapply alone does not restart a JVM.

The report also checks the source fixture against each trial, complete writer
and multipart counts, exact readback counters and the recorded fault/restoration
receipts. A passing case status alone is insufficient. Missing or contradictory
evidence, a failed latest captured verifier, or a stale readback cannot qualify a
profile. These checks preserve the original scenario verdict and expose a separate
evidence gap rather than rewriting a historical pass as observed data corruption.

## Focused baseline numbers

Three repeats per cell, with **128 sequential unique-key PUTs**, a live reader,
exact final body/LIST checks and two additional healthy multipart objects.
No concurrency sweep, soak or cross-system winner is claimed.

| Value size | Median PUT/s (min–max) | Successful PUT p50 range | p99 range |
|---|---:|---:|---:|
| 1 KiB | 50.33 (42.71–52.59) | 13.663–18.015 ms | 24.111–33.247 ms |
| 256 KiB | 45.66 (38.32–49.37) | 14.071–18.063 ms | 22.927–36.351 ms |

Across the wider healthy-case windows, all 11 native roles together consumed
**13.62–17.77 core-seconds**. Maximum sampled per-container working set was
**443.21 MiB**; maximum sampled per-actor CPU was **19.71% of one core**, not a
whole-VM peak. Host controllers and Kubernetes control-plane costs are outside
these native-role totals. Native source/verifier CPU/memory captures and per-role
sample ranges remain in the [curated report](reports/QUALIFICATION.json).

On device **254:0**, summed native-role write accounting was:

| Case payload | Native write bytes | Write I/Os | Observation window | Write rate / IOPS |
|---|---:|---:|---:|---:|
| 1 KiB | 109,608,960–109,948,928 | 5,343–5,402 | 17.44–18.64 s | 5.88–6.29 MB/s / 286.58–309.63 |
| 256 KiB | 208,596,992–208,666,624 | 5,201–5,261 | 17.93–19.91 s | 10.48–11.63 MB/s / 264.24–293.17 |

These windows include multipart, metadata, verification and background work,
not just timed PUTs. Read bytes ranged **0–2,969,600** in cached trials; zero does
not establish disk-free or physically cold reads. Devices remain separate;
container restarts make counter differences unavailable. Device latency/queue
depth were not exposed. Sampled network lifetime-counter ranges are retained.

Whole-role allocated `/data` reached **3,441,988 KiB** after the matrix, including
metadata, Ratis logs, replication and earlier cases. Representative 256 KiB
source samples gzip-6 compressed to **695** and **262,207 bytes**. This measures
input compressibility, not an isolated native Ozone compression ratio. Source
PUT timing and resource windows differ; do not derive per-PUT resource costs from
those whole-case totals.

## Gaps

The original stock-RPC failure remains failed; the tuned profile passes only
the bounded cases above. Repeated leader failovers after multiple Pod IP changes,
native per-object replica-verifier coverage,
power loss, permanent disk replacement, quorum loss, scaling/rebalance, upgrades,
independent restore, retention and matched competing S3 systems remain unrun.
The independent [Compose recovery lab](../s3-recovery/) retains both its passing
results and stale-placement/restart-availability failures; they do not qualify
this Kubernetes deployment.

[Tagged deployment examples](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/k8s),
[tagged hostname resolution](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-hdds/common/src/main/java/org/apache/hadoop/hdds/HddsUtils.java).

# SlateDB application Pods on kind

## Quick start

Executed on **2026-11-28 Pacific / 2026-11-29 UTC** at performance **level 3**.
All five lifecycle commands, exact readback, the corrected benchmark matrix,
writer fencing and retained-PVC backend replacement ran. Owned kind nodes,
anonymous node volumes and the private kubeconfig were verified removed.

1. `make kind-up` — build local Rust and create `kind-slatedb-application`.
2. `make up` — install the local backend/PVC and verify the 10,000-key control.
3. `make test` — independently read every completed source case.
4. `make down` — verify and remove the example namespace/PVCs.
5. `make kind-down` — delete only its receipted kind cluster and private kubeconfig.

SlateDB **0.18.1**, SeaweedFS **4.55**, Kubernetes **1.37.0**, digest-pinned native
images. SlateDB is embedded: Rust application Pods use native single-writer
ownership, WAL/manifests and independent readers; there is no invented database
operator or replicated SlateDB server. The backend is a **single** local reference
S3 service, not AWS/Tigris or an HA object store.

One control-plane and two worker containers isolate workload placement. The
backend's StatefulSet/PVC is pinned to worker one; the original writer runs on
worker two and its successor/reader on worker one. Both workers mount this
example's external witness directory. The mount is a local test-harness journal,
not a production distributed filesystem. All nodes share the Docker VM's physical
CPU/memory/disk and cannot demonstrate independent-host or zone durability.

Make exports its own `results/kubeconfig`. Every kubectl call explicitly selects
`kind-slatedb-application`; the user's current/default context is untouched.
`kv-workload` links tracked source; `scripts/prepare.py` materializes regular files
under ignored `.build/` before building. No sibling generated artifacts are used.
`deploy/` owns Kubernetes resources; `scripts/` separates Pods/lifecycle, scenarios
and sampling; `config/` records the native contract; `reports/` holds curated results.

Level **3** approved: a bounded same-input 1-key versus 128-key batch comparison
(1,000 keys each, three trials), plus three 100,000-key bulk trials. Report native
durable batch latency, exact readback, first/repeated point reads, CPU utilization,
memory, disk I/O, object/logical bytes and physical allocation. These are local
comparisons within SlateDB, not a cross-database ranking. First/repeated point
passes follow a full scan and do not establish physical cold reads.

Independent targets: `make benchmark`, `make failover` (pause the actual writer
worker, open a successor and prove native fencing on resumption),
`make backend-restart` (quiescent Pod replacement with retained PVC), and serial
`make test-production`. Incomplete/failed source cases block qualification.
Never reset storage or reload the source to hide errors. The aggregate
`test-production` target was not rerun as one pipeline; its individual test,
fencing and backend-restart cases ran separately. See measured outcomes below.

## Executed level-3 results

The **10,000-key** control, all nine corrected benchmark trials and the
paused-worker handoff passed exact body verification. The successor's **100,000**
keys plus **3,456** original-writer ACKs yielded **103,456/103,456** exact bodies;
the resumed old writer returned native **`Closed(Fenced)`**. A separate quiescent
backend Pod replacement changed its UID and retained all data on the same PVC.
Across completed cases, **623,456 keys / 638,418,944 logical value bytes** were
independently checked, including the earlier partial matrix's completed trials.

| Workload | Repeats | Durable keys/s, median (min–max) |
|---|---:|---:|
| 1,000 keys, one-key batches | 3 | 44.66 (44.66–44.70) |
| 1,000 keys, 128-key batches | 3 | 5,475 (5,402–5,574) |
| 100,000 keys, 128-key batches | 3 | 5,590 (5,475–5,619) |

The configured **20 ms WAL flush** makes awaiting each individual key expensive;
batching amortizes that durable acknowledgement. These are fixed-profile results,
not SlateDB's saturation ceiling. Writer timing excludes open/close and later
verification; an independent live reader runs throughout. Prior prefixes remain
on the backend. No system/Compose performance winner follows from these numbers.

For the three 100,000-key trials, durable batch p99 was **29.055–32.799 ms**.
The writer used **1.829–1.850 CPU-core-seconds**, with native cgroup memory peaks
**155.40–165.47 MiB**. Backend sampled CPU ranged up to **38.08% of one core**;
its maximum observed working set was **751.16 MiB**, while total usage including
reclaimable cache reached **1,012.11 MiB** within a 1 GiB limit. No backend restart
occurred within those trials; larger workloads are not qualified by this budget.

Backend disk-write deltas were **153,309,184–153,341,952 B** and **3,602–3,621
write I/Os**, over **36.81–38.08 s** observation windows including verification:
approximately **3.84–3.97 MiB/s** and **94.7–97.8 write IOPS**. Two trials read
zero physical bytes; the third read **4,096 B / one I/O**. This is cached storage,
not proof that reads require no disk. Workload `io.stat` was empty, so its IOPS
are unavailable. Device I/O latency/queue depth were not exposed.

Per 100,000-key database, **102,400,000 logical value B** occupied approximately
**142.30 MB of objects**, including WAL/manifests/checkpoints/SST/GC backlog.
Native **LZ4 is enabled**, but that **1.39 object-bytes/value-byte ratio is storage
accounting, not an isolated compression-codec ratio**. Whole-backend allocation
reached **897,552,384 B** after handoff across retained cases. First/repeated
point-read distributions and complete actor/backend counters are in the
[curated report](reports/QUALIFICATION.json); full scans precondition those reads.

The initial small **16-volume-slot** backend configuration exhausted slots and
returned HTTP 500 before the next database opened: zero invoked user writes and
zero ACKs. [The failure and retained-PVC recovery](docs/backend-volume-capacity.md)
remain documented. The corrected matrix uses **48 slots** and is never pooled
with that interrupted run. Other setup findings: the Kubernetes Service must
include SeaweedFS's native gRPC/volume ports, and multi-architecture image indexes
must be imported for the actual platform rather than all foreign architectures.

The host kubectl was 1.34, outside supported skew against this 1.37 cluster.
Initial orchestration is reported with that limitation; timed data traffic always
used native Rust/S3. The example now downloads checksum-verified **kubectl 1.37.0**
into ignored `.build/bin`, without changing the host installation. Final checks
use that compatible client. Global environment details were captured during the
matrix; future runs additionally write a per-trial pre-workload header. These
bounded baselines are not publication-grade distributed performance qualification.

Source/limitations: [SlateDB 0.18.1](https://github.com/slatedb/slatedb/tree/v0.18.1/slatedb/src).
Backend loss during live writes, independent restore, permanent disk loss,
replicated object storage and interrupted compaction remain later work.

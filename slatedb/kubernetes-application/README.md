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

Actor measurements cover the native backend and Rust workload Pods. Host-side
controller and kind/Kubernetes control-plane overhead are not included in those
per-actor totals; they do not establish a whole-VM CPU or memory cost.

Independent targets: `make benchmark`, `make failover` (pause the actual writer
worker, open a successor and prove native fencing on resumption),
`make backend-restart` (quiescent Pod replacement with retained PVC), and serial
`make test-production`. Incomplete/failed source cases block qualification.
Never reset storage or reload the source to hide errors. The aggregate
`test-production` target was not rerun as one pipeline; its individual test,
fencing and backend-restart cases ran separately. See measured outcomes below.

## Review revalidation (2026-11-29)

The rebuilt Rust workload passed formatting, release tests and Clippy. All
**30 controller/report regressions** passed. The 10,000-key control and native
writer fencing passed again: **3,456 original-writer + 100,000 successor ACKs**
were read back exactly, and the resumed original writer returned native
`Closed(Fenced)` with **587.442 ms** recorded failed-operation latency. A quiescent backend Pod replacement changed
its UID, retained its PVC and passed complete **113,456-key** readback.

Both workers reported the same embedded source-manifest hash, `8c7bb571…`, before
each measured case. The nine new healthy trials passed exact readback and verified
matching backend counter epochs. These results are separate from the historical
matrix below.

| Input / batch | Repeats | Median keys/s (min–max) |
|---|---:|---:|
| 1,000 keys / 1 | 3 | 46.08 (45.33–46.19) |
| 1,000 keys / 128 | 3 | 5,636 (5,553–6,300) |
| 100,000 keys / 128 | 3 | 5,467 (5,338–5,551) |

In the three 100,000-key trials, durable-batch p99 was **28.319–31.071 ms**.
Writer CPU was **1.781–1.827 core-seconds**, with **161.14–189.52 MiB** native
memory peaks. Backend sampled CPU reached **55.98% of one core**; sampled working
set peaked at **642.96 MiB** and usage including reclaimable cache at
**933.40 MiB**, under its 1 GiB limit.

Verified device `254:0` counters recorded **153,251,840–153,374,720 write bytes**
and **3,582–3,620 write I/Os** over wider **37.50–39.98 s** case windows:
**3.66–3.90 MiB/s / 90.54–96.33 write IOPS**. Observed block reads were zero in
these cached trials. Application I/O counters were empty and remain unavailable;
device latency/queue depth were not exposed. First/repeated point-pass p50 was
**9.463–9.751 / 4.375–4.543 µs**, after the full scan, not physical cold reads.

Each 100,000-key prefix used **142.29–142.30 MB** of objects for **102.4 MB** of
logical values. Native LZ4 is enabled; WAL/SST/manifests/checkpoints/GC overhead
make the **1.39×** ratio storage accounting, not a codec-compression measurement.
Whole-backend allocation reached **614,789,120 B** across retained cases.
New verifier invocations have distinct native resource captures; captures from
the same container remain lifetime snapshots and must not be summed.

Separate retained-state `make up` verified every **419,456 current ACK keys**
without reseeding. Final readback, namespace/PVC deletion, removal of all three
owned kind nodes/volumes and the private kubeconfig passed. Repeated
`make kind-down` passed. Histories remain in ignored `results/retired/`; the
curated report includes both lifecycle archives and their cleanup receipts.
`make check` runs the 30 offline controller/report regressions without a cluster.

## Historical results (2026-11-28)

The numbers in this section describe the **2026-11-28 historical run**. Its
embedded workload-source identity was not recorded and is not inferred from the
current checkout. New trials compare the embedded source manifests on both
workers before input/timing and record their canonical SHA-256. The report groups
known hashes separately; unknown historical revisions are isolated by lifecycle,
so rerunning a lab does not silently pool old and new implementations. Matching
source hashes alone do not establish matching resource budgets or environments.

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
was injected in those trials; larger workloads are not qualified by this budget.

Backend disk-write deltas were **153,309,184–153,341,952 B** and **3,602–3,621
write I/Os**, over **36.81–38.08 s** observation windows including verification:
approximately **3.84–3.97 MiB/s** and **94.7–97.8 write IOPS**. Two trials read
zero physical bytes; the third read **4,096 B / one I/O**. This is cached storage,
not proof that reads require no disk. Workload `io.stat` was empty, so its IOPS
are unavailable. Device I/O latency/queue depth were not exposed.

Those old arithmetic I/O differences lack captured container counter epochs and
remain **unverified historical diagnostics**, not qualified disk-rate/IOPS
measurements. Their raw snapshots are preserved. New reductions require matching
Pod/container/start/restart identity and unchanged CPU/I/O counter field sets.
I/O deltas/rates retain each **major:minor device** separately; stacked devices
are never summed. Missing/empty data or changing device/field sets are explicitly
unavailable and never substituted with zeros.

Per 100,000-key database, **102,400,000 logical value B** occupied approximately
**142.30 MB of objects**, including WAL/manifests/checkpoints/SST/GC backlog.
Native **LZ4 is enabled**, but that **1.39 object-bytes/value-byte ratio is storage
accounting, not an isolated compression-codec ratio**. Whole-backend allocation
reached **897,552,384 B** after handoff across retained cases. First/repeated
point-read distributions and available actor/backend counters are in the
[curated report](reports/QUALIFICATION.json); full scans precondition those reads.
Historical full-verifier exit counters were not captured. New timestamped
captures retain invocation/container-lifetime snapshots separately; they are not
summed as per-operation costs or reconstructed for old runs.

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

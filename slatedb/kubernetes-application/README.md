# SlateDB application Pods on kind

## Quick start

1. `make kind-up` — build local Rust and create `kind-slatedb-application`.
2. `make up` — install the local backend/PVC and verify the 10,000-key control.
3. `make test` — independently read every completed source case.
4. `make down` — verify and remove the example namespace/PVCs.
5. `make kind-down` — delete only its receipted kind cluster and private kubeconfig.

Requires a local Unix Docker endpoint, kind, Rust 1.98+ and Cargo. From the
repository root, `EXAMPLES_LOAD_DOTENV=0 nix develop` supplies pinned tools without
loading the repository dotenv file. Matching kubectl is installed only in `.build/`.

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
`kv-workload` links tracked source; the Rust controller materializes regular files
under ignored `.build/` before building. No sibling generated artifacts are used.
`deploy/` owns Kubernetes resources; `deployment-controller/` owns lifecycle,
Pod tasks, sampling and report reduction. `config/` records the contract and
`reports/` holds curated measurements. Two original `scripts/` helpers remain
only as tracked targets for Pinot; Slate Make does not invoke Python.

Level **3** approved: a bounded same-input 1-key versus 128-key batch comparison
(1,000 keys each, three trials), plus three 100,000-key bulk trials. Report native
durable batch latency, exact readback, first/repeated point reads, CPU utilization,
memory, disk I/O, object/logical bytes and physical allocation. These are local
comparisons within SlateDB, not a cross-database ranking. First/repeated point
passes follow a full scan and do not establish physical cold reads.

The default bulk case remains `ROWS=100000 BATCH_SIZE=128`, with 1 KiB values.
New inputs allow at most 250,000 rows per writer and 21,845 keys per batch at
that value size. This reserves memory for verification of both writers' keys
and keeps native batch assembly within a 32 MiB allowance for values and
estimated bookkeeping. The writer uses SlateDB's 64 MiB unflushed-data
backpressure threshold. The controller rejects oversized cases before writing
data and keeps the requested native batch size. Storage capacity and the
existing actor deadlines still apply.

The memory, source and matrix-report changes passed 109 offline controller checks
and four shared-workload checks, plus formatting and strict Clippy on Rust 1.98.1.
The controller rejects a binary built against different shared limits. Replay
rejects out-of-range or noncanonical witness keys, and benchmark rates use the
verified ACK count.
Historical replay reproduced all 26 original trials and six matrix groups.

Actor measurements cover the native backend and Rust workload Pods. Host-side
controller and kind/Kubernetes control-plane overhead are not included in those
per-actor totals; they do not establish a whole-VM CPU or memory cost.

Independent targets: `make benchmark`, `make failover` (pause the actual writer
worker, open a successor and prove native fencing on resumption),
`make backend-restart` (quiescent Pod replacement with retained PVC), and serial
`make test-production`. Incomplete/failed source cases block qualification.
Never reset storage or reload the source to hide errors. The historical Python
revalidation ran individual cases rather than the aggregate; the native aggregate
attempt and its corrected restart are recorded separately below.

## Native controller validation (2026-11-29)

The application and controller use Rust. `make check` passed formatting, strict
Clippy and **88 offline tests**. Three independent agents reviewed the controller,
with targeted re-reviews after corrections. Historical replay preserves all
**26 original trials / six matrix groups**; float reductions allow the documented
1e-12 relative/absolute rounding bound, while counts, verdicts, identities, source
hashes and array order remain exact. No old report was overwritten.

[Native migration measurements](reports/RUST_CONTROLLER_VALIDATION.json) record:

| Check | Verified ACK keys | Outcome |
|---|---:|---|
| Control | 10,000 | Complete body readback |
| One diagnostic, batch 128 | 1,000 | Passed; excluded from performance matrices |
| Writer fencing | 4,736 original + 100,000 successor | Native `Closed(Fenced)`; exact readback |
| Retained backend restart/setup | 115,736 total | Zero missing ACKs; same PVC/PV identities |

The fenced operation returned in **229 µs**; that is its failed-operation latency,
not complete handoff time. Native writer/reader CPU and memory, backend device
read/write bytes and I/O, object bytes and storage overhead are in the JSON.
Object bytes include WAL/SST/manifests/checkpoints/GC; they are not a codec-only
compression ratio. First/repeated point reads follow a full scan. These checks
establish no new performance winner, and the nine-cell benchmark was not rerun.

Two controller failures remain documented. Initial image import used `/tmp`:
`docker cp` returned zero while `ctr` could not see the archive. A separate probe
confirmed tmpfs and a visible **280,170,496-byte** `/var/lib` transfer, consistent
with [Docker's copy corner cases](https://docs.docker.com/reference/cli/docker/container/cp/#corner-cases).
Imports now use unique private staging, immutable node IDs and size/SHA checks;
the normal `kind-up` retry passed before any application input.

The first `test-production` invocation passed fencing, then rejected a normal
change in the admission-generated service-account volume name. Independent
readback after that real Pod replacement verified every key. The corrected guard
compares the `/data` mount, PVC UID and bound PV name/UID; canonical
`backend-restart` passed on preserved data. The failed aggregate is not relabelled
as passed. Retained `up`, final readback, `down`, `kind-down`, repeated cleanup and
independent native resource-absence checks passed. Both unrelated kind control
planes remained untouched; the private kubeconfig was removed.

The controller materializes the tracked workload link into ignored `.build/` and
owns durable bootstrap, task, fault and teardown receipts. It never replays an
ambiguous mutation to hide a failure. `make report` writes the full replay snapshot
under ignored `results/native-report.json`; the tracked migration report references
historical results instead of duplicating their environment dumps.

Fresh setup, retained verification and new trials now compare both workers'
source-mode output with the exact local Dockerfile manifest, including its Cargo,
Docker and Rust inputs. Agreement between two stale images is insufficient.
Each successful check leaves a distinct ignored `source-validation-*.json`
receipt alongside the historical runs.

New workload Pods are now created once with a sealed request token, requested
specification, namespace identity and returned native UID under ignored
`results/pod-tasks/`. Polling rejects UID/token/spec/node drift, and deletion uses
an API UID precondition. Unresolved creation or deletion blocks new work and
cleanup until explicitly reconciled; a name is never adopted or replayed. These
receipts move with the verified generation's archive. Every declared archive
member is reserved with its regular-file or complete-tree digest, and must exist
in exactly one active or archived location before infrastructure deletion.
Completed legacy archives remain read-only verifiable; incomplete legacy intents
without reserved metadata proofs require explicit reconciliation. Admission-generated
service-account mounts are allowed separately from the fixed journal mount.
This ownership correction does not establish immutable OCI image qualification;
the workload still requests the local mutable image tag.

The final change passed **102 offline tests** and the five-command local kind
lifecycle. The verifier matched all **10,000 acknowledged keys** and **10,240,000
value bytes**. Cleanup archived eight reserved members, including 15 Pod task
receipts, and passed a separate repeat. Docker confirmed the three owned nodes
and their three volumes were gone, and the private kubeconfig was absent.

The migration retired **2,456 original Python lines** after hash verification.
The final 113 lines in `measure.py` and `tools.py` were removed after the Pinot
Kubernetes controller stopped using its symlinks to them. The original source
remains in Git at `36a9e1c`. The results below apply to their recorded versions.

## Historical Python-controller revalidation (2026-11-29)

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
At that historical revision, `make check` ran 30 offline controller/report
regressions without a cluster.

## Historical results (2026-11-28)

The numbers in this section describe the **2026-11-28 historical run**. Its
embedded workload-source identity was not recorded and is not inferred from the
current checkout. New trials compare the embedded source manifests on both
workers before input/timing and record their canonical SHA-256. The report groups
known hashes separately; unknown historical revisions are isolated by lifecycle,
so rerunning a lab does not silently pool old and new implementations. Current
matrix groups also require the same backend Pod and matching recorded execution
configuration, including topology, VM and Pod budgets, images, storage bindings
and observed Docker co-tenants where recorded. An unavailable environment
isolates a source-identified run, and a detected backend epoch change excludes
the affected run from the matrix. The original historical rows without an
environment receipt still replay by lifecycle and backend identity.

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

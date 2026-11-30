# Minimal SlateDB writer and reader

## Quick start

Requires Docker Compose v2, CMake, a C++20 compiler, Boost 1.91 and nlohmannJSON 3.12.
Use `EXAMPLES_LOAD_DOTENV=0 nix develop` from the repository root for the pinned
Clang/CMake/library toolchain. The SlateDB Rust workload still builds inside Docker.

1. `make docker-up` — build the workload and start one local object store.
2. `make up` — create a lab bucket and durably write 100 keys.
3. `make test` — open a fresh reader and compare all 100 complete values.
4. `make down` — verify again and seal the unchanged durable witness.
5. `make docker-down` — verify, remove only owned resources and archive ignored histories.

Executed: **100 keys × 1,024 B = 102,400 acknowledged value bytes**, zero missing
or wrong values. Retained `make up` and all five lifecycle commands passed.
[Smoke result](reports/SMOKE.json). This minimal example is not benchmarked.

The earlier Python-controller review rebuilt the Rust workload with formatting, release tests and
Clippy, then reran all five lifecycle commands and separate retained-state setup.
All 100 keys still matched, and six verification invocations each produced their
own timestamped native resource capture. These are container-lifetime counters;
do not sum overlapping snapshots. `make check` rejects partial completion (even
when the smaller acknowledged set is durable). Setup also rejects unreceipted
containers, volumes and networks; a sentinel-volume regression preserved its data.

SlateDB **0.18.1** is an embedded Rust library, not a server. One writer runs over
one local SeaweedFS **4.55** backend; the reader runs afterward in a fresh process.
There is no replicated SlateDB cluster, simultaneous multi-writer claim or backend
HA. See [writer fencing](../writer-fencing/) for the failure/ownership experiment.

`kv-workload` is a tracked symlink to `../writer-fencing/kv-workload`. The local
C++ source preparation hard-links files (copies if unsupported) into ignored
`.build/kv-workload` before Docker builds. No sibling lifecycle/state is used.
`compose.yaml` owns infrastructure and the one-shot verifier service; `deploy/`
holds lab-only credentials/configuration; `deployment-controller/` owns setup,
verification and cleanup; `reports/` holds curated results. The replaced Python
controllers were removed after native validation. Source witnesses remain ignored in
`results/`. The full workload supports more scenarios than this minimal workflow
invokes. Native durable handles precede ACKs; independent exact hashes verify data.

Only an internal Compose network is used, with no host ports or host AWS mounts.
Static fake credentials and the exact local endpoint disable cloud discovery.
This is a development deployment, not production authentication or power-loss
qualification. Later failure, compaction and storage comparisons live in the
separate workload/Kubernetes examples.

[SlateDB 0.18.1](https://github.com/slatedb/slatedb/releases/tag/v0.18.1) and
[SeaweedFS 4.55](https://github.com/seaweedfs/seaweedfs/releases/tag/4.55)
were rechecked as latest stable on 2026-11-29.

## Native controller migration and recovery limits

The [historical Python-controller result](reports/PYTHON_CONTROLLER_SMOKE.json)
remains separate. The C++ controller passed its full five-command Docker lifecycle
on **2026-11-29**, plus a separate retained-state `make up` and repeated cleanup.
All **100 distinct ACK keys / 102,400 value bytes** passed exact readback, with
zero missing or wrong values. A separate host oracle independently regenerated all
100 payload hashes. Healthy Docker listings confirmed no owned containers, volumes
or networks remained. Strict all-target Clang checks, clang-format and the CTest
suite also passed. No new performance campaign ran; the embedded database and
workload remain Rust.

The [current report](reports/SMOKE.json) records the immutable workload image and
manifest, archive and six retained invocation captures: **one writer and five
verifiers**, with zero missing/ambiguous captures. Their hashes were independently
checked. They expose **19 available and five unavailable native fields**; these
are coverage counts, not summed CPU/I/O costs. Backend resource gaps remain below.

The controller uses Boost.Process v2 for native commands, Boost.Hash2 for SHA-256
and nlohmannJSON for parsing. Source preparation verifies the tracked workload
symlink, excludes build products and compares the cached image's embedded manifest
against every Docker build input before reuse. It seals the verified immutable
image ID in `workload-image.json`; every subsequent writer/verifier uses that ID,
so retagging the mutable local build tag cannot switch the executed workload.
Source changes during a retained
lifecycle are rejected. No Python interpreter is used by Make.

Each checkout owns `slatedb-single-node-<12-hex SHA256 of canonical path>` as its
Compose project and workload image prefix. `make project` prints the actual name
without contacting Docker. Do not use bare `docker compose`, whose historical
default project lacks that suffix. Complete cleanup before moving a checkout.
The advisory file lock is released by the OS. Commands have external deadlines,
regular-file output captures, output-size limits and SIGINT/SIGTERM handling.
Compose runtime commands have an external 180-second limit; builds have 900 seconds
and isolated source probes have 30 seconds. Their
owned process groups are fenced before the lock is released. Already accepted
Docker/backend work is separate and can remain ambiguous.

Named one-off tasks leave `results/pending-tool.json` before starting. A failed,
timed-out or interrupted tool blocks subsequent lifecycle commands; inspect the
recorded task, daemon state and durable journals before manually reconciling it.
Never remove a receipt merely to replay an ambiguous writer. Interrupted initial
infrastructure creation similarly leaves `setup-pending.json`: ownership must be
established manually; the controller does not fabricate receipts. Incomplete
writers remain failed even if their smaller acknowledged set is durable.

Cleanup records the exact backend ID, volume creation identity and network ID.
Global name checks reject unlabelled collisions/replacements. Deletion targets
only the frozen identities, with immediate volume identity revalidation; Docker
has no atomic compare-and-delete for volume names, so external administrators
must not replace resources during cleanup. Before deletion, cleanup reserves an
exclusively owned archive and binds every case evidence file/hash. Partial resource
removal and each evidence-move boundary can resume without a new backend or new
readback claim. All source witnesses, verification results and per-invocation
native resource captures remain under `results/retired/`. Native command captures
remain in `results/process-evidence/`.

The full cleanup intent is now fsynced before archive creation or owner
publication; retries resume the same reservation at either cutpoint. Evidence,
locks and captures reject symlinked ancestors, including a linked archive parent,
and Make checks build ancestry before CMake writes. The cutpoint and foreign
sentinel controls passed. A fresh local lifecycle and retained `make up` verified
all **100 keys**. Repeated cleanup passed and preserved the tracked report hash.

The generated `results/SMOKE.json` report is replaced atomically and fsynced before
cleanup completion is sealed; the tracked historical `reports/SMOKE.json` stays
unchanged. An identical-byte retry still completes publication durability. Repeating
completed cleanup validates retained source and absence of owned resources; a new
lifecycle preserves the prior archive. Raw results and materialized contexts stay
ignored.

## Resource coverage

This 100-key smoke is correctness-only; holistic benchmark evidence is incomplete.
The unchanged Rust workload attempts timestamped per-invocation `cpu.stat`,
`memory.peak`, `memory.events` and per-device `io.stat` captures. Unsupported native
counters retain explicit unavailable markers. The C++ controller independently
records the fresh artifact count and available/unavailable fields for every
successful writer/verifier invocation; missing captures are reported as missing,
not silently credited as measurements. These lifetime observations must
not be summed across overlapping captures. Writer/readback receipts retain their
original diagnostic latency distributions and scope.

Backend CPU/memory, backend disk read/write bytes and IOPS, backend allocated disk
usage, network traffic and compression ratio are **unmeasured** here. The small
migration validation did not add a resource sampler or compression experiment.
Configured limits, logical 102,400 value bytes and the workload's Lz4 setting do
not establish utilization, physical storage use or compression efficiency. A
future benchmark must collect these measurements before making performance claims.

Source preparation rejects symlinks in `.build` and its generated context before
any removal, verifies the canonical destination stays inside this example and
cannot overlap tracked workload source. Evidence hashing rejects directory
symlinks, including the case root; cleanup never treats linked external state as
an empty archive. Network preflight checks every matching global name/ID and
rejects duplicate unlabelled same-name networks before removing any resource.

Before cleanup reads or moves a reserved top-level source, it requires a real
`cases` directory and real regular files for the case pointer, owner, workload
manifest/image receipt and teardown witness. Matching-content links and dangling
links are rejected for both active and archived sources, before native deletion.
The final resource summary rechecks each invocation's original capture SHA256
against the frozen inventory and actual retained file. A capture removed or changed
before reservation is unavailable resource evidence even when exact data readback
still passes; an earlier observation cannot manufacture retained measurements.

After archive ownership/intent validation, interrupted private publication files
named exactly `.controller-<digits>-<digits>-<digits>` may remain as regular files.
Cleanup preserves and ignores those bytes; they are never read as evidence,
published or counted as measurements. Symlinks, directories and unknown spellings
are rejected. A retry publishes the actual verified report atomically before
completing cleanup; immutable publication also fsyncs after temporary unlink.

# Cold storage recovery

Archive, retained cold reads, object-store recovery and resource boundaries.

This is a project within the [parent lab](../../README.md). The parent owns
the Docker infrastructure, workload image builds, lifecycle guards and ignored
raw evidence. This directory groups this project's controllers, offline tests,
guides and compact reports; it does not create a second independent cluster.

## Quick start

Run these commands from this directory. They delegate to the parent lab's
lifecycle and preserve its ownership and failed-evidence guards. Experiments
are currently paused; these commands document the existing workflows.

1. `make docker-up` — prepare the parent lab infrastructure.
2. `make up` — build/configure the lab workload.
3. `make test` — run this project's selected scenario.
4. `make down` — stop/remove the workload as documented by the parent.
5. `make docker-down` — remove the parent lab's owned infrastructure.

## Files

- `scripts/`: project controllers and report generation.
- `tests/`: offline tests, when present; run the parent lab's controller checks.
- `docs/`: detailed procedures and limitations, when present.
- `reports/`: compact tracked measurements, when present.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Guides

- [Cold Storage](docs/COLD_STORAGE.md)
- [Failed Preservation](docs/FAILED_PRESERVATION.md)
- [Memory Diagnostics](docs/MEMORY_DIAGNOSTICS.md)

## Replay preserved failure evidence

`make build-original-evidence` builds the C++20 proof checker with CMake 3.25+,
nlohmann JSON 3.12, OpenSSL 3 and Python 3.11+. `make check-original-evidence` runs its native
seal, inventory and stopped-client controls plus the existing prefault/compound
Python controls without Docker. Replay the identified saved failure with:

```sh
make replay-original-evidence PYTHON=python3.13 \
  CASE=results/compactor-20261122/witnessed/production/2b463a19-1a8c-43bf-b84d-5a0fa03f5836
```

The parent lab owns that results path. This target prints JSON to stdout and sends
build diagnostics to stderr. It neither publishes a report nor authorizes teardown.
The unchanged Python `original_evidence(case)` API now checks the native binary's
compiled/current source identity and delegates its inventory, pinned source/original
seals, exact 13+4 process registry, reader abort, storage OOM and retained restart
proofs. The returned metadata, 333 artifact hashes, client records, latest operation
bound and failure fingerprint match the saved Python reduction exactly. Source seals
remain tied to the originally executed source, not the current checker source.

The checker pins the build inputs and production source in `original-evidence/`.
Content-named build inputs and matching library/executable receipts reject stale or
mixed objects. Parsed metadata, client/fault records and event-time bytes must match the same
inventory before decoding. Native identity counters require integral types; special
files are rejected before opening. JSON proof inputs are bounded at 32 MiB; large artifact hashes stream
in 64 KiB blocks. Its own `compound-archives/` receipts remain excluded from the
original fingerprint. The checked-in reports and raw history are never rewritten.

Cold readback uses the same checker for its Docker process and network admission.
It requires full container IDs, the expected checkout and Compose role, one internal
network with the matching ID, and an unchanged process start time and restart count
across a stop. A completed verifier must exit 0 for a normal restore or 1 for a
diagnostic restore, with no OOM or runtime error. Python still owns the Docker
commands and saves their evidence.

Offline replay matched **15 process outcomes** across five retained runs, including
one verifier that exited 137. Two earlier-format runs and all **48 saved input
hashes** were preserved. Replay used the original process state and Compose network
configuration, with reconstructed Docker identity and label envelopes. Fresh
network inspection, process stops and restore are unrun for this migration.

The latest compound preservation receipt also uses the C++ checker. It binds the
exact invocation and receipt bytes, verifies all 17 stopped or absent actors,
and compares the full-width snapshot ID, storage identity and fixture stamp.
Offline replay matched the completed preservation summary for **3,390,000 ACK
rows** and all **391** retained hashes. The earlier failed preservation attempt
still rejects. The recorded reader abort and storage OOM remain a failed live
experiment. This check ran without a new fault or teardown.

The compound preservation projection also runs in this checker. Python retains
checkpoint, registered baseline and cleanup-plan selection; their existing native
checks remain authoritative. The closure binds the saved result to the exact
pinned `verified.json`, requires native archive bytes to match the original archive
pin after Python selection, reuses native restored-proof and engine/version checks,
and rechecks the witness, metrics and external artifact hashes before returning.
It requires the original diagnostic/failed actor verdict and all 3,390,000 bodies;
a preservation result never changes the original operational failure into a pass.
Offline replay matched all 54 external artifact references and the prior typed
projection. The completed and earlier failed preservation receipts remain intact.
Fresh archival, Docker operations and recovery experiments were not run.

The separate reviewed-plan protocol in `scripts/failed_preservation.py` also
uses the same executable. `planned_preservation.cpp` owns bounded receipt reads,
latest-attempt selection and the saved source/fence/readback closure. Python keeps
registered checkpoint/baseline/cleanup selection and live archival/publication;
the existing native readback and version checks remain authoritative. Replay
requires typed failed/diagnostic flags and `teardown_authorized: false`, rejects a
newer incomplete or tied attempt, and rechecks the selected attempt after the
external proof. The 4 MiB receipt bound also applies to the actual opened regular
file, including nonblocking rejection of FIFOs and links. Archive hashes stream
without copying or loading the checkpoint into memory.

Offline old/native replay matched the full latest reviewed-plan receipt and its
3,800,000 ACK rows in 380 batches, with 343 original and 63 external artifact
references. All 661 frozen hashes, including the 1.19 GB checkpoint and the three
attempt records, stayed unchanged. Isolated bounded receipt-selection controls
matched the two completed preservation attempts and the failed attempt; neither
completed receipt authorizes teardown. The prior fixed compound replay also
remained exact, including its failed receipt. No live archival or cleanup ran.

The shared recovery controller also uses the checker to verify the running
workload's source manifest and pinned storage settings. It refuses duplicate
manifest entries, malformed binary hashes and conflicting cache settings.
Offline replay reproduced **4** saved settings reports and **81** build-proof
decisions against the current checkout. Fourteen matched and 67 identified an
older source build. All **85** original receipts retained their hashes. Docker
command output for the hash manifests was reconstructed from the saved receipts.

The separate prefault mode replaces the original prefault seal, actor-registry and
audit-artifact reduction while retaining the Python `archived_base`, `evidence`,
`clients` and `audit_artifacts` interfaces. Replay the already archived baseline with:

```sh
make replay-prefault-evidence PYTHON=python3.13 \
  CASE=../../results/compactor-20261122/witnessed/production/f1b2af24-f6c2-4bd2-8e44-a35392666f23
```

This read-only replay preserves the original receipt and exactly reproduces its
181 current evidence hashes and eight stopped-client records. The original archive
receipt contains 168 artifacts; later read-only history evidence remains outside
that frozen receipt. Prefault and compound actor rosters and failure claims remain
separate. The prefault checker inventories regular paths first, hashes only requested
source, actor and audit evidence, and rechecks every used hash before returning.
Unrelated future archives are not read. The dedicated controls retain all eleven
original prefault negative cases and test native bridge failures and unrelated files.

The C++ verifier checks witness and export hashes, native engine versions,
snapshot identity and storage measurements against the saved full-body proofs.
The Python controller checks independent restored readback and fresh native
fencing, then publishes preservation receipts. Replay matched nine qualifying
verifications and all 184 of their artifact references. Four diagnostic
verifications retained their rejection. The parent Make targets build the
checker before history verification, compound archival or fixture teardown.

The checker also verifies archived client identities, terminal states, build
sources and artifact cutoffs. Four retained histories matched all 412 client
artifact hashes. The full retirement replay also checked 252 artifacts and
preserved the original failed verdict. Live fencing remains part of the
controller's recovery workflow.

The saved snapshot-instrumentation failure also replays through the C++ checker.
It verified 205 original artifact hashes and 193 at the retirement cutoff,
including both complete exports covering 2,480,000 acknowledged rows. The native
snapshot ID `2696719651453291395` survives as an integer. The retirement receipt
remains `failed-but-archived`. No new fault or teardown ran for this change.


## Corrected retirement qualification

The same native checker now validates corrected verifier identity/build/clean
exit, exact original and later fence rosters, catalog snapshot identity,
completed collector references and sampled identities/times, and the selected
read-only artifact inventory. Eight original Python functions span 238 lines;
Python keeps the actual current Docker inspections, existing source-bound
resource reduction, locks and publication. Original failed collectors remain in
the selected artifact roster; later attempts stay outside an older cutoff.

`make check-original-evidence` runs the existing retirement controls and nine
focused read-only controls through the default Python callers. Raw NUL JSON,
rounded snapshot/restart numbers, missing native start identities, non-v4 UUIDs,
aliased container IDs, ambiguous build-source names and backend/helper role
collisions fail closed. A completed resource journal must have complete framing;
it is parsed natively within its 32 MiB file bound, rechecked, and returned
for the existing resource reducer, without a 4 MiB request-size bottleneck.

From this project, replay the saved snapshot-instrumentation failure with:

```sh
make replay-retirement-readonly PYTHON=python3.13 \
  CASE=results/qualification-20261122/recovery/production/36e77aab-4a09-4bf8-8192-2b4ed20a7696
```

The offline replay exactly matches the original Python receipt/230-artifact map
and the completed export's reference, saved native fence, resource metrics and
start cutoff. All 257 pinned case-file hashes remain unchanged. For completed
export replay, the current-inspection envelope was explicitly projected from its
saved immutable fence; no fresh Docker observation or lifecycle is claimed.
The original `failed-but-archived` / `passed: false` verdict remains unchanged.

## Cold cleanup checks

`make check-original-evidence` also runs the cleanup controls. The C++ checker
compares saved and current process identities, exit states, mounts and execution
limits before the Python controller can remove temporary resources. A privileged
helper fails the isolation check even when its configured capabilities match. The
controller retains source and checkpoint volumes and owns all Docker calls.

Offline replay matched 17 stopped native processes across nine saved cleanup
before/after pairs, including the exit-123 backup utility from the failed
checkpoint. All 117 checked input hashes stayed unchanged. No fresh teardown
ran with this checker.

The same checker now derives the cleanup plan from the saved invocation,
verification and process records. It hashes the exact JSON bytes it parses,
verifies both full-body CSV exports, and requires disjoint temporary and retained
volume names. Python validates the parent archive and registered storage upgrade,
then uses the existing Docker inspection and removal sequence. The cleanup
controls reject linked artifacts, raw NUL in JSON and rounded snapshot IDs.
Replay matched all **11** eligible plans in the historical and current profiles,
including the cleanup plan for the failed checkpoint. All **3** previously
refused readbacks still failed admission. The **221** pinned files retained
their hashes, and the failed checkpoint still records exit 123 and `passed: false`.
Planning uses the saved records and requires no current Docker inspection.

The readback gate checks archive and manifest hashes against the selected
checkpoint, then binds the baseline's acknowledged history and both complete
body exports. Restored snapshot IDs and verdicts must match exactly. Offline
replay matched three checkpoints, five baselines and seven restored proofs,
including two diagnostic baselines whose qualification remains failed. All 159
selected input hashes stayed unchanged. The checks used saved artifacts without
starting a new restore.

The storage selection check uses the exact transition marker bytes and the
recorded restored volume identity. All five admitted image selections matched
offline, and three requests against a reserved historical checkpoint still
refused an implicit downgrade or unknown transition.

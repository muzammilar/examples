# Host archive replay through C++

`scripts/production.py:replay_archive` delegates its ordered CSV, complete-body,
intent/ACK and historical proof checks to `recovery-audit/ducklab-history`.
The duplicate Python archive iteration is removed. Python still runs guest actors
and native exports. The Rust host supervisor owns the archive session's CLI and
VM-start operations; Python retains the other lifecycle entry points. Native
ownership, body and fencing checks continue to gate teardown. C++ also checks the saved evidence for retiring a
failed full suite. Teardown requires the separate live authorization checks.

`Acknowledgements::poll` in `journal.cpp` and `verify_arc` in `history.cpp`
currently run in native controls only. The live controller still uses its Python
ACK cursor and effective ARC check. These staged helpers do not change live
behavior. The source digest still covers the active C++ archive checker.

## Build and commands

Use the repository's pinned LLVM 22 dev shell with CMake and Python 3.11+ on PATH:

```sh
EXAMPLES_LOAD_DOTENV=0 nix develop
cd duckdb/zfs-recovery
make native-check
make check-controls
make native-replay ARCHIVE=results/<run>/archive-verification-<id>
make native-replay-retirement FAILED_SUITE=results/<run>/full-suite-<id>
```

The lock pins LLVM 22.1.8, nlohmann JSON 3.12.0 and Boost 1.91 headers. macOS SHA256 uses the system
CommonCrypto SDK. Linux requires OpenSSL 3 development files. The tools-image
build exercised the earlier checker on Linux; the final lifetime fix was tested
on macOS, and a fresh fixed Linux build remains unrun. All build output stays in this example's ignored `.build/recovery-audit/`.
No guest binary is built or copied by this host integration.

`native-replay` calls the real `production.py replay-archive` command. Make also
builds the checker before `check-controls`, `crash-test`, `report-production`,
`retire-failed-suite` and `docker-down`.
Thus a clean checkout, or cleanup after removing `.build/`, needs the C++
toolchain before deletion authorization can run. An unavailable/failed build
blocks cleanup; there is no fallback to the former Python archive implementation.

## Contract and evidence

Before CMake writes, Make rejects symlinked `.build`/checker directories and
verifies the canonical destination is the example's owned build space. Direct
controller replay also rejects linked build parents or a linked runner, as well
as a missing/non-executable native binary. Mtimes are not a source-authenticity check. It executes explicit argv with
`subprocess.run(check=True, timeout=120)`. Success requires unique JSON fields,
exact `passed`/`scope`/`source_sha256` keys, a strict boolean true, the native
offline-replay scope and empty stderr. CMake embeds a digest of the exact
production C++/header/CMake bytes; before accepting success, Python recomputes
and compares that digest. The ordered inputs are `CMakeLists.txt`,
`availability.cpp`, `history.cpp`, `history.hpp`, `journal.cpp`, `journal.hpp`,
`main.cpp`, `resource_summary.cpp`, `retirement.cpp`, `runtime_admission.cpp`,
`suite_completion.cpp`, `prelaunch.cpp`, `prelaunch.hpp`, `prelaunch-case.json`
and `prelaunch-case.hpp.in`.
CMake hashes each file and then hashes the ordered file names and digests.
Content-named build inputs and a receipt from each compiled source file prevent
mixed objects when patched files retain older or equal timestamps.
Nonzero exits include at most 3,000 stderr characters and keep
the original subprocess exception chained. Timeout, malformed/duplicate JSON and
wrong success contracts fail closed, without retries or resetting evidence.
Future source inventories include the native oracle's C++/header/CMake files.

The native checker requires exact body/seed/batch/reader and ACK agreement,
preserved witness hashes, and the expected asynchronous source/destination RPO.
Its case/CSV roster must exactly match the independent live configuration and
generation manifests plus legacy disk journals. Dropping a case and its CSV
cannot bypass that inventory. Failed archives, changed proofs and CSV paths
escaping the archive are rejected.

Archive creation and replay require contiguous seed, live and promoted ACK
ranges and a bounded, nonoverlapping fault range. The replica-run record binds
the expected row count, batch size and fault ACK loss. Only the destination's
recorded fault tail may be missing. Previously, intact legacy disk evidence
could qualify header-only source and destination exports with missing journals.
The regression now rejects that archive.

Verified offline on ARM64 macOS with LLVM 22.1.8 and Python 3.12.13:

- Native CTest controls passed; original history and host/controller checks pass
  (12 + 16 Python tests).
- A small archive using independent Python-generated proofs passes through the
  actual bridge. Corruption, omitted UUID export, failure marker and path escape
  are rejected; protocol controls cover missing/stale builds, nonzero exit,
  timeout and invalid JSON/boolean/scope/stderr. Edited C++, header and CMake
  bytes with both equal and older mtimes are rejected against a copied real
  checker. Fixtures no longer require checkout `results/`; guarded private
  fixture parents reject symlinks.
- The preserved `qualification-20261122-native-copy` archive passes through
  `make native-replay` → Python controller → C++: 7,453,000 bodies across live,
  legacy disk, fenced source and promoted destination exports. Its historical
  result includes the same 30,000 acknowledged fault-tail rows missing from the
  destination, with the original reports, CSVs and witnesses retained.

These are offline integration results. No new Docker/guest recovery lifecycle,
production qualification or benchmark is claimed; all earlier good/bad outcomes
and unrun limits remain in the main README and original reports.


## Cgroup resource reduction

The crash and full-test controllers collect the same native samples and delegate
counter reduction to `ducklab-history resource-summary`. They verify the source
and executable digest around reduction. The C++ path reproduced the Python
output field for field across 12 retained streams and 23,372 samples on macOS,
including CPU intervals, process resets, memory and virtual-disk measurements.
CTest covers unavailable samples, resets, exact integer counters and malformed
inputs. Live VM execution with this reducer remains unrun.

## Client availability replay

The crash controller and report publisher use the same C++ reducer for writer
and reader availability. It counts failed and ambiguous attempts by their start
time and measures the first successful completion at or after native recovery.
The operation gap includes reconnects, pacing and request duration.
Replay matched all eight retained windows and 30,901 records. Controls reject
duplicate phase markers, completion before invocation and missing reader
outage observations. This change was checked offline.

## Host live-case validation

The host checker verifies the controller receipt, recorded source map and every
exported row before those results can support publication or teardown. When
available, it checks the configuration digest recorded before the run. It hashes
the CSV bytes in the same pass that checks their bodies.

Offline replay matched eight saved case directories and two prior-case exports.
The eight main exports contain 15,177,000 rows, including repeated archives.
All 76 input hashes stayed unchanged. The two recorded configuration-drift
failures still block publication. Their retained bodies pass independent replay.

## Failed full-suite retirement

`make retire-failed-suite` uses C++ to check the original failure stage, select
the complete replacement archive, compare both partial export prefixes and
hash the frozen source and failure artifacts. A saved receipt must cover the
full evidence inventory and match its pre-mutation fixture registration and
recorded fencing state. Preparation and replay reject linked evidence paths.
A failed sibling archive started after the receipt's timestamp is outside the
receipt's scope. Replay still checks every file in each covered archive and
requires evidence of the start time before excluding any later failure.
The Python controller still verifies the replacement archive's full bodies,
checks current Docker ownership and obtains live fencing before retirement.

`make native-replay-retirement` replays the receipt and replacement archive
offline. Its output preserves the original `failed-but-archived` status and
`passed: false` verdict. The retained November 22 receipt binds 43 files and
two partial CSV prefixes totaling 266,602,657 bytes. The offline retirement
checks exercise changed prefixes, omitted evidence and a rewritten verdict.

## Full-suite completion receipts

The host `full_test` entry point now asks `ducklab-history suite-completion` to
qualify its final result after the resource collector stops. The reducer requires
the exact four declared targets, matching successful target receipts with positive
integral durations, nonempty regular logs, unchanged source hashes and complete
active-role resource observations. It recomputes the saved resource summary from
its raw journal and rejects torn records, linked evidence and duplicate JSON
fields. An existing failure or finalization-failure artifact prevents success.
Python still runs Make, supervises processes, collects resources and publishes the
exclusive result. Failed target and cleanup paths keep their original artifacts.

The live CLI accepts `suite-completion OWNER SUITE` with the original typed
`config`, host-observed `steps` and current `source_sha256` on stdin. It compares
saved configuration and receipts exactly, including numeric types, to those
in-memory observations. Changing rows, runtime mode or a receipt cannot substitute
for the work the host requested and observed.

Historical replay uses the separate read-only `suite-replay OWNER SUITE` action
with `{"source_sha256": {...}}` from the historical source freeze. It requires an
existing recorded result and cannot produce a new live completion receipt.
The replay harness also checks all frozen input hashes. This is a completion-receipt check: individual
target oracles still establish data correctness, archive coverage and fencing.
It does not infer those guarantees from exit codes or authorize deletion.

Offline replay matched all three retained passing suite results exactly and
refused the original failed final archive attempt, including its later retirement
receipt. All 49 frozen input hashes remain unchanged. Focused controls exercise
target/source drift, failed steps, missing logs, linked parents, duplicate fields,
torn resource journals and absent roles. The actual Python `full_test` entry path
is also exercised with fake Make receipts and a fake collector while using the
real native bridge. No new live suite or performance run is claimed.

Suite failure recording now begins immediately after its owned directory exists,
before config creation, guest admission or collector construction. If recording
failure evidence or finishing the collector also fails, the original exception
is retained with a diagnostic note. Early failures cannot leave an apparent
config-only successful attempt. Offline controls cover stopped guests, inspect
and collector exceptions, evidence-write failures and original typed config /
observed receipt drift on a disconnected copy of the genuine retained suite.

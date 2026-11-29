# C++ controller migration findings

These are controller/dependency findings, separate from database qualification.
The unchanged Go workload remains in the checkout. The 15 original Python files
(5,264 lines) were hash-verified before removal and remain available in the
[Git baseline at `29ee99f`](https://github.com/muzammilar/examples/tree/29ee99f/cedardb/backup-recovery).
Original database results, source hashes and failed evidence remain unchanged.

The standalone C++ `report-mutable-functional` entry point now preserves the
original `--cases`, `--diagnostic-cohort` and optional `--failures` workflow. Its
[usage and output scope](../projects/transactional-mutations/README.md#curate-functional-recovery-and-short-diagnostics)
are documented separately. Offline checks pass; the fresh native cycle exercising
this CLI remains pending. First-cycle native results belong to the tested
`29ee99f` source and do not establish that second-cycle result.

## CSV stream corruption at a chunk boundary

The pinned `csv-parser` 2.3.0 header is commit
`105b44d819a37d9329df16ca4417c3b3f6c2ad98`, SHA-256
`c7eff1ae9436e36f732e7004b4a5361e022bfca3d6ce0bcff47c1c9c40eea65e`.
The initial C++ port constructed `csv::CSVReader` with a `std::ifstream`.
Retained-cohort replay failed after about **0.39 seconds**: data record **36,305**
in `fe6fce1f1e844a00905f02a24e4a5064/rows.csv` returned a **9,999,983-byte**
`id` beginning with the preceding record's customer payload. The unchanged CSV,
read independently with Python's CSV parser, has **five fields**, ID
`36304`, customer `6304`, amount `17168`, a 256-byte payload and revision `0`.
This is a rejected harness result, not evidence of a CedarDB wrong answer.

The [tagged stream implementation](https://github.com/vincentlaucsb/csv-parser/blob/105b44d819a37d9329df16ca4417c3b3f6c2ad98/single_include/csv.hpp#L6159-L6195)
replaces its input buffer without resetting the field offsets at each 10,000,000-byte
chunk. The [filename implementation](https://github.com/vincentlaucsb/csv-parser/blob/105b44d819a37d9329df16ca4417c3b3f6c2ad98/single_include/csv.hpp#L7174-L7201)
resets those fields and uses row-aligned moving memory-map windows. The controller
uses that maintained public filename API; it does not patch the dependency or
load the whole CSV into a string.

`csv_chunk_boundary` in the offline controller tests checks 80,000 exact rows,
quoted commas, escaped quotes and embedded newlines across two parser chunk
boundaries. A separate header-only fixture checks that empty receipt exports
produce zero data rows; that was investigated and was not the observed cause.
CSV errors now identify the path and logical data record, with integer field
names and bounded quoted values. Raw failed replay logs remain ignored under
`.build/`; successful replay does not erase them or change historical source hashes.

## Docker absence proofs

The first native C++ `docker-up` stopped before creating resources or a bootstrap
intent. Its preflight incorrectly reported a volume-name collision because it
searched for case-sensitive `No such`, while the daemon returned
`get cedardb-backup-recovery-8ed2612746f9_cedar-data: no such volume`.
The original stderr remains in
`results/process-evidence/77fe9617a0ed4d5ebf7998fc7e53de43.stderr`.

Inspect failures no longer prove absence by their wording. A successful, bounded
native enumeration must contain no matching name or immutable ID. Container and
network lists request full IDs and reject malformed/truncated or repeated IDs;
volume names must be unique. Permission/daemon/list failures fail closed.
Unrelated networks may legitimately share a name when their IDs differ.
Offline fakes cover the real resource-specific error messages, unlabelled
replacements, malformed listings and these evidence rules. Corrected absence
checks were exercised in the first completed native lifecycle. The initial failed
startup log also remains ignored as `.build/migration/cedar-native-docker-up.log`
at repository root.

## macOS sanitizer startup

The Nix Clang 21.1.8 ASan runtime hung before `main`, including outside the
filesystem sandbox. A bounded stack sample showed malloc initialization entering
`AsanInitInternal`, the Swift dyld shared-cache iterator and `_Block_copy`, then
re-entering ASan initialization and spinning on its initialization lock. The first
offline test attempt timed out at 120 seconds; the second was stopped after this
diagnosis. These attempts did not execute controller tests or database operations.

[Doris's upstream macOS toolchain guidance](https://github.com/apache/doris/blob/master/env.sh)
documents this runtime problem and the LLVM 22.1.8 correction. With that compiler
from the same locked Nix input, a trivial sanitizer program reached `main` and
the controller's ASan/UBSan suite passed in **15.13 seconds**. Leak detection was
disabled on macOS. The repository development shell now selects matching Clang
and formatter 22.1.8. Failed logs and the stack sample remain ignored under
`.build/migration/` at repository root; they are toolchain diagnostics, not a
database failure or an application sanitizer finding.

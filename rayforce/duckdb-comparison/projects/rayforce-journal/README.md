# Rayforce journal recovery

Live recovery, writer exclusion, restore and corruption boundaries. Failed integrity findings remain failures.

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
- `journal-report/`: host C++ proof for report publication, fault placement and exact tail admission.
- `tests/`: offline tests, when present; run the parent lab's controller checks.
- `docs/`: detailed procedures and limitations, when present.
- `reports/`: compact tracked measurements, when present.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Guides

- [Corruption](docs/CORRUPTION.md)
- [Fencing](docs/FENCING.md)
- [Header Corruption](docs/HEADER_CORRUPTION.md)
- [Journal](docs/JOURNAL.md)
- [Tail Recovery](docs/TAIL_RECOVERY.md)

## Replay a saved journal run

Run `make report-journal JOURNAL_RESULT=results/journal-live/<case>` from the
comparison directory. It builds the C++20 publisher with CMake 3.25+, nlohmann
JSON 3.12+ and OpenSSL 3. The publication adapter requires Python 3.11+.
Use `JOURNAL_REPORT_OUTPUT` to select a fresh file or use the default
`results/reports/<case>-journal.json`. A repeat with identical data preserves the
existing file. Publication refuses a conflicting destination.

The publisher verifies source and fixture hashes, effective resource budgets,
server generations, cleanup, and the scenario's kill or lock proof. It checks
all four actor roles, validates individual operation times, and attributes
CPU intervals to a single phase and generation. Volume mode checks the saved
export inventory against the retained file names and sizes. Missing I/O
measurements stay unavailable.

`make check-journal-report` ran 16 offline controls. Bind-mount crash,
volume crash and volume lock fixtures matched the previous Python calculations.
The archived bind-mount crash run also replayed from its original inputs. Eight
source files were reconstructed byte-for-byte from Git and verified against the
run's source manifest. The native reporter now preserves the integer zero for
four idle peak CPU values, matching the original Python result. All measured
fields and the saved verdict match. Fresh engine validation remains unrun and
the nine checked-in reports retain their original results.

## Offline fault and tail controls

`make check-controls` runs the native fault-planning and tail-admission checks.
The tail verifier checks the known prefix and exact three-byte trailer on the
damaged original and the new copy before truncating the copy. The interior
fault planner finds a matching acknowledged insert and reports the predicted
suffix loss. Rayforce still validates and replays the files, and the existing
body oracle still checks full CSV exports.

A nonnetworked Rayforce 3.0.2 arm64 fixture produced 11 frames and ten exported
rows. The external ACKs in this fixture are projected. Framing accepted the
invalid type, and replay rejected it. A valid literal change replayed with one
incorrect body. Both header edits rejected replay. The truncated copy replayed
and lost five acknowledged IDs. Repair of the torn trailer restored all
11 frames. These checks used the local library and isolated copies. The Docker
recovery cases and earlier failed reports stay as recorded.

Host controller wall time includes the verifier. Parent-process CPU and memory
counters exclude the verifier subprocess, so those values have a narrower
scope than before this port. No fresh performance trial ran.

## Persisted body reconciliation

The existing `journal-report` executable also verifies the complete persisted
trade export for journal, restore, tail/corruption and DuckDB recovery callers.
`live_journal.reconcile` delegates to `--reconcile-bodies SEED EXPORT` with the
complete typed witness on stdin. Normal test targets build the checker before
mutation; direct controllers preflight its compiled source receipt first.
`report-duckdb-recovery` builds both native helpers before reading the selected
saved result. The body verifier runs on the host.

This is the native exporters' fixed six signed-BIGINT schema
`id,customer,symbol,day,qty,price`, with canonical decimal fields and unique,
ascending seed IDs. The seed must match the beginning of the export exactly.
Live IDs cannot overlap the seed. Each exported live body must match one unique
preceding intent. Every write completion must be unique, and every ACK must be
present. An applied intent without an ACK remains explicitly unacknowledged.
The proof fields retain their prior meanings and integer types.

Both files are regular, unlinked physical paths. The checker streams each
opened descriptor's initial length, rejects changed inode/size/mtime/ctime, and
hashes the exact export bytes from that same descriptor, including original line
endings. The fixed row buffer admits six canonical BIGINT fields. The witness is
limited to 64 MiB and 64 JSON levels. Memory scales with the witness, while both
CSV files stream through fixed-size buffers. Each workflow records the admitted
verifier source and executable hashes. A changed verifier refuses reconciliation.
SQL, engine replay, customer readback, cleanup and server/fault proof stay in their
existing controllers.

The original and native checks matched six saved body proofs covering
12,000,000 seed records and 14,096 ACKs, with 13 original raw input hashes
unchanged. Offline replay used the original histories, including recorded faults.
Existing published good
and failed results remain unchanged. New negative controls reject malformed or
misbound witnesses, missing ACK bodies, corrupt/duplicate/unknown rows, duplicate
seed IDs, seed/live overlap, wrong schema, unsafe paths and oversized witnesses.

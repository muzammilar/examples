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
The native report records its own compiled source identity. Historical raw
inputs were unavailable, so replay against those runs and fresh engine
validation remain pending. All nine existing reports retain their results.

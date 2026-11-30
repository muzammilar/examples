# Iceberg manifest interoperability

Cross-engine manifest inspection and I/O diagnostics; inspect the guide for required source-case arguments.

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
- `probe-replay/`: opt-in C++ replay of completed manifest-I/O cases.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Offline manifest-I/O replay

Run `make check-probe-replay` with a C++20 compiler, CMake 3.25 or newer and
nlohmann JSON 3.12. Then set `CASE` to the saved manifest-I/O case directory
containing `invocation.json` and run `make replay-probe CASE="$CASE"`.
The replay reads the native result, request journal and matching process
observation for each lane, recalculates the decisions, and checks them against
the archived verdict. It writes the replay to stdout. Exit 0 indicates agreement
with the archive, including an archived `"passed": false`. Exit 2 indicates
incomplete or inconsistent evidence.

Both retained DuckDB cases matched the Python outcome checker for all four
lanes on the same 2,790,000-row snapshot. Both healthy reads passed the count
and checksum checks. DuckDB 1.5.5 aborted after the data-manifest connection was
closed and failed the backend contract. DuckDB 2.0.1 returned the expected SQL
error and passed the error-handling contract. Eight modified copies with
inconsistent or missing evidence were rejected. These are saved-result checks.
Live fault orchestration and source-case validation use the Python controller.
The [ClickHouse manifest-format failure](reports/CURRENT_INTEROP_RESULTS.json)
was a separate experiment and remains documented below.

The same executable can score one observation with `--assess` and a JSON
document on stdin. Supply `mode`, `state`, `report` (or null), `journal`
(the raw JSONL text), `stderr`, `rows` and `metadata_prefix`. The command
accepts up to 8 MiB and returns the lane decision. A valid native abort
produces `"passed": false` with exit 0. Invalid or unpublishable observations
exit 2. All four captured lanes matched their archived verdicts, and eight
mutated inputs were rejected. The running controller still scores in Python.

## Guides

- [Clickhouse Manifest Issue](docs/CLICKHOUSE_MANIFEST_ISSUE.md)

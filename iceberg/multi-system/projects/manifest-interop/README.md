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
- `probe-replay/`: C++ source fixture verifier, lane assessor and read-only replay.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Offline manifest-I/O replay

Run `make check-probe-replay` with a C++20 compiler, CMake 3.25 or newer,
nlohmann JSON 3.12 and OpenSSL 3 Crypto. Then set `CASE` to the saved manifest-I/O case directory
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
The Python controller orchestrates live faults and uses the same native assessor.
The [ClickHouse manifest-format failure](reports/CURRENT_INTEROP_RESULTS.json)
was a separate experiment and remains documented below.

The native source gate binds the selected snapshot and row count to the exact
configuration and before-inspection or verification bytes. Both the source
gate and replay require a flat metadata JSON filename under the exact table
prefix. The controller checks fixture registration and requires the shared
full verification for a completed-export source. Offline replay matched eight
accepted selections and 13 rejections across four recovery cases. Both full
DuckDB result pairs retained
their original lane decisions and all 108 historical input hashes matched. No
fresh fault or benchmark ran.

The same executable can score one observation with `--assess` and a JSON
document on stdin. Supply `mode`, `state`, `report` (or null), `journal`
(the raw JSONL text), `stderr`, `rows` and `metadata_prefix`. The command
accepts up to 8 MiB and returns the lane decision. A valid native abort
produces `"passed": false` with exit 0. Invalid or unpublishable observations
exit 2. All four captured lanes matched their archived verdicts, and eight
mutated inputs were rejected. The running controller now delegates its original
seven-argument `outcome` API to the native assessor. Its typed `requests` array is
an alternative to raw `journal` text; supplying both is rejected. Healthy empty
lists retain the pure API's original semantics. Live and archived raw journals
still require nonempty, newline-complete evidence before scoring.

The parent `manifest-io` target builds the assessor before configuration or any
Docker access. Direct controller invocation checks source and binary identity
before Docker preflight. `make check-probe-replay` runs the native source and
outcome tests plus mocked bridge controls. The general parent suite runs the
Python-only controls. This project's `make check-controls` runs both.

The invocation retains the binary and compiled source identities. Each native
probe's `assessment/` directory records its normalized input and hash, started
identity, exact stdout/stderr and completion status; timeout failures retain
partial streams. A reproduced DuckDB abort still returns a failed decision with
exit zero from the scorer, is saved as a failed backend result, and makes the
controller exit nonzero. Source/binary drift also prevents qualification. The
executable and replay library compare their compiled source identities.
Content-named build inputs avoid coarse Make timestamp reuse. No archived
verdict or raw file is rewritten.

## Guides

- [Clickhouse Manifest Issue](docs/CLICKHOUSE_MANIFEST_ISSUE.md)

# Compactor recovery

Compactor process failures and native recovery while the application continues.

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

## Offline compactor proof gate

`make build-evidence-check` builds the C++20 checker with CMake 3.25+,
nlohmann JSON 3.12 and OpenSSL 3. `make check-evidence-check` runs the existing
synthetic cleanup/inspection/fault controls against that executable, including
changed references, malformed JSON, missing/stale binaries and missing JVM
resource evidence. The general Python suite keeps unrelated controller controls
available without a host C++ build; this dedicated target runs the native cases.

The Python `check_compactor_case(case, metadata, result, manifest)` entry point
now delegates its complete offline proof validation to `evidence-check/`. It
returns the original evidence JSON and merges case-relative artifact hashes only
after a successful check. The checker never invokes Docker or modifies evidence.
References are hashed and decoded from the same bounded JSON bytes; large log
artifacts are hashed incrementally. The library and executable carry matching
source receipts built from content-named inputs. Missing, stale or changed
binaries fail closed. The parent builds this gate before compactor execution,
history verification and history-gated teardown; unrelated direct Python paths
remain independent of it.

The same checker now admits the held upload immediately before `SIGKILL`. The
fresh status must still contain the inspected request, and the immutable
backend-complete journal and gate configuration must match that exact
invocation. A missing or changed journal blocks the signal. The controller
records status before delivering the signal and treats the two operations as
separate observations. Gate polling and signal delivery stay in Python.

The retained `566da3e3-9683-47db-81e7-13d66657df2d` current-profile case is the
offline parity reference. Both retained gate observations pass admission, and
the original case result and all 72 artifact hashes remain exact. The offline
controls exercise cancelled and substituted holds, missing or changed journals,
and foreign invocations. Their signal checks use a mock. The original live run
remains the source for fault, recovery and performance evidence.

The live controller also uses the C++ gate for helper source manifests,
process exits, survivor identity, exact replacement snapshot IDs and Spark
completion. Saved inspections and receipts reproduced 20 decisions. The five
source manifests were reconstructed from saved image-source receipts. All 34
original input hashes and the full 72-artifact case proof matched. Three
retained failed helper exits still reject. No fresh Docker compactor fault or
benchmark ran for this port.

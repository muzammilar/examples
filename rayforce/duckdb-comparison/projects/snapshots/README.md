# Persisted snapshots

Native snapshot capability and complete cold-reopen verification.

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
- `persistence-report/`: opt-in C++ reducer for the saved-snapshot reports.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Native report check

With the repository's pinned development shell and OpenSSL 3 development files,
`make check-native-report` builds the C++20 reducer and runs its offline checks.
Then run
`make --no-print-directory -s report-native RAY_RESULT=results/persistence/<ray-id>/result.json DUCK_RESULT=results/persistence/<duck-id>/result.json`
to print JSON. Result paths are relative to the parent lab. The reducer checks
source digests, both saved/reopened bodies, stage order, workload budgets and
matched input and environment. It keeps the raw case fields and computes the
peak native file footprint from storage samples.

Offline checks reconstruct the two curated profiles and exercise 15 invalid
inputs, including matched pairs with the same missing source file. A separate
replay also matched all recorded case fields using the seven source files
named in the original evidence, including 2,000,000 trade and 10,000 customer
checks per engine. That recorded roster omits the imported Python body verifier.
The C++ path still needs parity on a fresh native pair before the Python
publisher can be retired.

## Guides

- [Persistence](docs/PERSISTENCE.md)

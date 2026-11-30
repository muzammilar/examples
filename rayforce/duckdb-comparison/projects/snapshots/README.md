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

- `scripts/`: snapshot controller and source receipts.
- `tests/`: offline tests, when present; run the parent lab's controller checks.
- `docs/`: detailed procedures and limitations, when present.
- `reports/`: compact tracked measurements, when present.
- `persistence-report/`: C++ reducer for the saved-snapshot reports.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Native report check

With the repository's pinned development shell and OpenSSL 3 development files,
`make check-native-report` builds the C++20 reducer and runs its offline checks.
Run `make report-persistence` from the parent lab, or `make report-native` here,
with `RAY_RESULT=results/persistence/<ray-id>/result.json` and
`DUCK_RESULT=results/persistence/<duck-id>/result.json`. The command builds the
reducer and prints JSON. The tracked report stays intact. Result paths are
relative to the parent lab. The reducer checks
source digests, both saved/reopened bodies, stage order, workload budgets and
matched input and environment. It keeps the raw case fields and computes the
peak native file footprint from storage samples.

Offline checks reconstruct the two curated profiles and exercise the 15 legacy
invalid inputs plus missing, changed and unbound version-2 verifier evidence,
including matched pairs with the same missing source file. A separate
replay also matched all recorded case fields using the seven source files
named in the original evidence, including 2,000,000 trade and 10,000 customer
checks per engine. That recorded roster omits the imported Python body verifier.
Future probes record a version-2 eight-file source manifest before actors start,
including the actual imported `ingestion.verify_export` source path and SHA-256.
An fsynced `source-manifest.json` is saved before the first native command and
remains available on failure; version-2 results must agree with this receipt.
They reject a shadowed verifier import and recheck the complete source manifest
before saving success. The C++ publisher validates that binding for version-2 runs;
missing or changed verifier evidence fails. Historical unversioned seven-file
cases replay unchanged and do not gain an inferred verifier identity.

On 2026-11-29, a fresh native ARM64 run verified **2,000,000 trades and 10,000
customers per engine** after close and reopen. The Python and C++ publishers
matched every case field and the measured peak native storage of **13,031,576
bytes for Rayforce and 14,954,496 bytes for DuckDB**. Both cases validated the
eight-file source receipt, and teardown passed. The C++ publisher is now the
default. This was one matched correctness pair.

## Guides

- [Persistence](docs/PERSISTENCE.md)

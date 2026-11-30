# Analytical contention

A fixed aggregate, alone and alongside independently witnessed appends.

This is a project within the [parent lab](../../README.md). The parent owns
the Docker infrastructure, workload image builds, lifecycle guards and ignored
raw evidence. This directory groups this project's controllers, offline tests,
guides and compact reports; it does not create a second independent cluster.

## Quick start

Run these commands from this directory. They delegate to the parent lab's
lifecycle and preserve its ownership and failed-evidence guards.

1. `make docker-up` — prepare the parent lab infrastructure.
2. `make up` — seed and verify the parent fixture.
3. `make test` — run the offline controller checks.
4. `make down` — stop/remove the workload as documented by the parent.
5. `make docker-down` — remove the parent lab's owned infrastructure.

## Files

- `deployment-controller/src/`: C++ analytical scenario, evidence reducer and
  offline regressions, linked into the parent's single controller executable.
- `deployment-controller/src/tests.cpp`: offline analytical and report regressions;
  run the parent lab's `make check-controls`.
- [Parent controller](../../deployment-controller/): common lifecycle, ownership,
  process handling and resource collection.
- [Go workload](../../orders-workload/): unchanged containerized application actors;
  deployment remains owned by the parent lab.
- `docs/`: detailed procedures and limitations.
- `reports/`: compact tracked measurements.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Guides

- [Htap](docs/HTAP.md)

`make benchmark` selects the existing analytical experiment. Ask for performance
depth before running it; cleanup does not authorize another experiment.

The original Python controllers/tests are no longer in the checkout; their
hash-verified sources remain in the [Git baseline at `29ee99f`](https://github.com/muzammilar/examples/tree/29ee99f/cedardb/backup-recovery/projects/analytical-contention).

## Migration evidence

The C++ reducer was replayed offline against all 12 archived sustained cells.
Every original metric, status, configuration/source hash and comparison field
matched the published report. This is numerical replay, not a new deployment or
benchmark. Historical source identity is not assigned to the current checkout.

Historical resource samples lack native container epochs. Positive counter deltas
alone cannot exclude a restart, so their published arithmetic remains available
but does not newly qualify a resource-efficiency ranking. New qualification
requires native resource epochs, exact raw-cell agreement, fresh database process
identity per cell, unchanged process identity within a cell and bounded owned
evidence paths. The read-only replay reports these historical limitations without
changing the original files or erasing failed evidence.

An explicitly requested future C++ qualification writes
`reports/CPP_HTAP_RESULTS.json` and `docs/CPP_HTAP.md`. It preserves the original
`reports/HTAP_RESULTS.json` and `docs/HTAP.md`; migration checks do not generate
a new performance result.

During a timed run the controller checks workload liveness without fetching past
query logs. After the client exits, it spools stdout to an owned file and parses
complete JSONL records within a 64 MiB limit. Stderr retains the 16 MiB
command-output limit. Phase markers in that file define
the reporting windows. New reports give each trial's sampled CPU interval time
and full measurement time. CPU/query rankings are omitted because the query count
covers the full window while CPU deltas only cover usable sampled intervals.

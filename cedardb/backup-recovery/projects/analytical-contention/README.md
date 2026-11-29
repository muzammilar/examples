# Analytical contention

A fixed aggregate, alone and alongside independently witnessed appends.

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
3. `make test` — run the offline controller checks.
4. `make down` — stop/remove the workload as documented by the parent.
5. `make docker-down` — remove the parent lab's owned infrastructure.

## Files

- `deployment-controller/src/`: C++ analytical scenario, evidence reducer and
  offline regressions, linked into the parent's single controller executable.
- `scripts/`: original Python implementation, retained during migration until
  the replacement completes independent review and native lifecycle validation.
- `tests/`: offline tests, when present; run the parent lab's controller checks.
- `docs/`: detailed procedures and limitations, when present.
- `reports/`: compact tracked measurements, when present.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

## Guides

- [Htap](docs/HTAP.md)

`make benchmark` selects the existing analytical experiment. Ask for performance
depth before running it; cleanup does not authorize another experiment.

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

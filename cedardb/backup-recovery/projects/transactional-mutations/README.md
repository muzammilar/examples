# Transactional mutations

Updates and delete/reinsert chains with analytical readers; separate crash and benchmark targets.

This is a project within the [parent lab](../../README.md). The parent owns
the Docker infrastructure, workload image builds, lifecycle guards and ignored
raw evidence. This directory groups this project's controllers, offline tests,
guides and compact reports; it does not create a second independent cluster.

## Quick start

Run these commands from this directory. They delegate to the parent lab's
lifecycle and preserve its ownership and failed-evidence guards.

1. `make docker-up` — prepare the parent lab infrastructure.
2. `make up` — seed and verify the parent fixture.
3. `make test` — run this project's selected scenario.
4. `make down` — stop/remove the workload as documented by the parent.
5. `make docker-down` — remove the parent lab's owned infrastructure.

## Files

- `deployment-controller/src/`: C++ scenario, independent body/receipt oracle,
  benchmark and report controllers, including the standalone report CLI.
- `deployment-controller/src/tests.cpp`: offline regressions; run the parent
  lab's `make check-controls`.
- [Parent controller](../../deployment-controller/): common lifecycle, ownership,
  process handling and resource collection.
- [Go workload](../../orders-workload/): unchanged containerized application actors;
  deployment remains owned by the parent lab.
- `docs/`: detailed procedures and limitations.
- `reports/`: compact tracked measurements.
- Raw run histories remain in the parent's ignored `results/`, at their original paths.

New C++ benchmark qualification publishes `reports/CPP_MUTABLE_BENCHMARK_RESULTS.json`
and `docs/CPP_MUTABLE_BENCHMARK.md`. Historical reports and their source manifests
remain unchanged; read-only historical replay does not publish new qualification.
New reports give sampled CPU interval time and full query measurement time per
trial. They omit CPU/query rankings because those windows differ. The completed
analytics JSONL is spooled to an owned file and parsed once per run within the
64 MiB stdout limit. Historical CPU/query arithmetic remains available through
read-only replay.

The original Python controllers/tests are no longer in the checkout; their
hash-verified sources remain in the [Git baseline at `29ee99f`](https://github.com/muzammilar/examples/tree/29ee99f/cedardb/backup-recovery/projects/transactional-mutations).

## Curate functional recovery and short diagnostics

From the parent lab directory, select the four completed cases explicitly: one
healthy and one crash case per backend. Select a finalized four-cell short
diagnostic separately. The report command reads preserved evidence and starts no
services:

```sh
.build/controller/cedar-controller report-mutable-functional \
  --cases results/mutable/<cedar-healthy> results/mutable/<postgres-healthy> \
          results/mutable/<cedar-crash> results/mutable/<postgres-crash> \
  --diagnostic-cohort results/mutable-benchmark/<diagnostic>
```

Append `--failures` followed by zero or more owned failed/invalidated case paths to
retain their original status. Duplicate or unknown options are rejected. The
equivalent Make entry is:

```sh
make report-mutable-functional \
  MUTABLE_CASES='results/mutable/<case1> results/mutable/<case2> results/mutable/<case3> results/mutable/<case4>' \
  MUTABLE_DIAGNOSTIC_DIR=results/mutable-benchmark/<diagnostic>
```

`MUTABLE_FAILURES` supplies optional space-separated failure paths to Make; use the
CLI's quoted arguments for paths containing spaces. This project's `make report`
forwards the same Make variables to the parent.

The command writes only `reports/CPP_MUTABLE_RESULTS.json` in this project. It
replays complete bodies, native receipts, read histories, diagnostic resources and
clocks; both groups must agree on source, seed size and workload/database image
identities. Functional cases require one declared fixture generation. A fresh
diagnostic generation is allowed and explicitly labelled; it does not establish
whole-base equality, fixture continuity, comparative performance or same-generation
prerequisites for a sustained benchmark. Original reports remain unchanged.

## Guides

- [Mutable](docs/MUTABLE.md)
- [Mutable Benchmark](docs/MUTABLE_BENCHMARK.md)

## Native migration validation

The restored C++ reporting command replayed four fresh 10,000-row cases:
**641 / 625** healthy and **944 / 954** crash-recovery ACKs (CedarDB / PostgreSQL),
with **zero acknowledged loss or wrong/partial bodies**. Four short diagnostic
cells (alone/live per backend, 2 s warmup + 10 s measurement) added **1,361**
verified live ACKs. [CPP_MUTABLE_RESULTS.json](reports/CPP_MUTABLE_RESULTS.json)
retains both historical failed/invalidated cases. This validates the migrated
controller/report path; it does not replace the historical sustained comparison.

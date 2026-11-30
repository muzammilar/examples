# Ingestion comparison

Single-record and batched ingestion with identical input and independent output checks.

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

## JSON publication

`make build-report-json` builds the local C++20 publisher using CMake,
nlohmann JSON 3.12, OpenSSL 3 and one compilation job. Use the repository dev
shell for these dependencies. `make check-report-json` runs offline admission
and saved-summary controls without Docker. The original Python CLI is now a
thin source-bound facade; it emits JSON and does not rewrite Markdown.

For a future complete pair of runs already produced by this lab:

```sh
mkdir -p results
make report-json BENCHMARK_RUN=<32-hex-id> CORRECTNESS_RUN=<32-hex-id> > results/ingestion-report.json
```

The publisher reads only the explicit canonical owner's
`results/ingestion/<id>/{setup,result}.json` and refuses linked input paths,
failed case artifacts, missing/duplicate matrix cells, mismatched fixture/image/
CPU/memory budgets, uncovered correctness languages and inconsistent snapshot
bytes/rows/ACK receipts. Each cell must retain its four method-appropriate
argument rejections, three point probes and one export. Effective CPU quota is
independent of engine thread count; both axes must match across the two runs.
Both runs must match their own expected exports. The
measured run requires at least three trials. `REPORT_OWNER` defaults to the
parent lab; an explicit alternate canonical owner is useful for isolated offline
fixtures and must contain the same source-bound project inputs. Build output goes
to stderr; report stdout contains only JSON. The two tracked reports and the
parent README are never automatically replaced.

The raw ingestion run directories are absent in this checkout. The authentic
tracked reports retain **288 timed cell records** and **96 summaries**. Offline
replay reconstructs only `{setup,cases}` from those reports and calls the native
`--summarize OWNER` mode; every summary value and numeric type matches the
original Python reducer. This is saved timed-record reduction, not replay of raw
requests, full-body CSV exports or the correctness runs. Their retained
correctness aggregates remain historical receipts. Full admission/publication
and rejected incomplete, failed, mismatched-budget, stale-source and oracle
inputs are tested separately using explicitly synthetic run fixtures. No new
workload, recovery or performance result is established.

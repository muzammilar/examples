# JSON publication without a new benchmark

`make report-json JSON_RUN_ONE=<owned-run-path> JSON_RUN_TWO=<owned-run-path>`
builds the C++20 JSON fold and writes a fresh UUID-named JSON under ignored
`results/benchmark-publications/`. `JSON_OUTPUT=results/<fresh-name>.json` selects
a new file under the example's `results/`. This target preserves the tracked
benchmark report and README. Build with CMake 3.25+, nlohmann JSON 3.12 and
OpenSSL 3.
`make check-benchmark-report` runs focused offline controls.

Run paths must be explicit directories under this example's `results/` or
`.build/`, with no linked ancestry. Setup, cases, summary and controller inputs
are read as bounded regular files. The publisher rechecks their hashes and the
case inventory before writing output. Native library and executable receipts and the Python
adapter's pre/post source checks reject stale or mixed builds.

The JSON comparison requires two complete profiles with 2–10 process trials per
cell, all six language/engine combinations and five query summaries. It checks
identical fixture hashes and executable image, matching CPU/thread and 4 GiB
memory caps, matching Docker environment fields, available resource sampling,
complete unique trial IDs and the reported summary median against per-trial p50s.
Use the underlying run results for one-trial diagnostics. IQR requires at least
two samples. Other trial, repeat and row counts retain
their declared values and use per-profile scope wording.

Historical validation reconstructs only fields retained in the tracked JSON
report under ignored `.build/benchmark-publication-replay/`. Its receipt labels
these as **reconstructed publication inputs**. The two profiles retain 36 case
summaries and 60 query cells. Raw `records`, load times and first-query times are
unavailable. The Python and C++ publishers both reproduced the tracked report
from these inputs. That validates only the publication step.

`render()` stays Python because Markdown tables need those missing raw records.
The legacy two-run-ID CLI requires real `results/runs/` histories. It computes
the Markdown and publishes JSON before editing README.
JSON-only callers should use the Make target or `write_results.py --json-only`
with two explicit owned paths. Case metadata added by current experiments is
preserved. The compact output omits the raw `records` member.

The published Docker fields describe the VM. Historical workload co-tenancy
and physical-host identity are unavailable in the retained inputs.

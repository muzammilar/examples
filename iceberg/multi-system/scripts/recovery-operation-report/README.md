# Recovery operation reporting

Run from the [Iceberg example root](../../README.md) with a C++20 compiler,
CMake 3.25+, nlohmann JSON 3.12+ and OpenSSL 3. If CMake cannot discover the
dependencies, set `CMAKE_PREFIX_PATH` to their installation prefixes.

1. `make check-recovery-operation-report` builds the reducer and runs its offline controls.
2. `make replay-recovery-operations RECOVERY_CASE=<saved-case-directory>` prints a JSON summary to stdout.

Select a case directory containing `phases.jsonl` and its `recovery-<case-id>/`
directory. The reducer reads the two writer and two reader journals used by the
existing controller. It distinguishes missing journals from incomplete final
records, keeps start and completion phases separate, and reports exact
nearest-rank latencies by operation and outcome. It checks storage measurement
hashes and snapshot identities and reports CSV sizes separately from compression.
It reads one journal record at a time and retains durations for exact percentiles.

Offline qualification used Clang 22.1.8, nlohmann JSON 3.12.0 and OpenSSL 3.6.5.
The C++ output matched the current Python summary for all **seven** retained raw
cases, including **four** failed cases. Bounded-retry case
`566da3e3-9683-47db-81e7-13d66657df2d` also matched every field in its
original saved summary. In the other six directories, later independent
readbacks added CSV export and compression measurements. Both implementations
report those additions while reproducing the other fields in each saved summary.

Replay writes to stdout and leaves raw evidence and historical verdicts intact.
`make storage-crash` and `make compactor-crash` build this reporter before either
controller starts. For direct controller invocation, first run
`make build-recovery-operation-report`. Both controllers check the executable's
embedded build-input digest before contacting Docker. New cases record that digest
and the executable's SHA-256. Attribution uses the source and executable observed
before the fault; finalization checks those pins again before publishing.
The executable and library each embed the source digest. A same-size edit with
the original modification time rebuilt both objects. The executable rejected a
stale linked library before it read a case or printed a source digest.

The controllers still stop and join the resource sampler before collecting the
operation summary. If the reporter rejects evidence, resource results and the
original failure remain available. Offline controls exercise that ordering and
the missing, stale and replaced reporter cases. The activation has not been
rerun through either live fault.

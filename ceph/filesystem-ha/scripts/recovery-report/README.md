# Offline resource and fault reports

One C++20 library owns the former shared 128-line resource reducer and complete
196-line base fault publisher. `resource_report.py` retains its one-path command
and JSON output for the fault, backup and two kernel publishers. The kernel
publishers keep their original scoring; their only changes are an optional
`--output` and atomic preservation of existing reports.

Run `make check-recovery-report` for counter/reset/timestamp and identity controls.
`make resource-report REPORT_RESOURCE=...` prints one resource summary.
`make report-fault REPORT_CASE=... REPORT_RESOURCE=... REPORT_NATIVE=...
REPORT_OUTPUT=...` publishes a base diagnostic. Backup and kernel report Make
commands build this shared dependency too. Live lifecycle, workloads and fault
controllers have no new compiler dependency.

The reducer preserves first-seen actor order, last configuration, sampled memory,
per-counter resets, missing disk-counter keys, strict positive-duration CPU
intervals and zero-duration omission. Docker RFC3339 fractions are truncated to
microseconds before epoch-double arithmetic, including explicit timezone offsets.
A CPU reset contributes the new lifetime counter but excludes that interval from
CPU utilization. Counter-reset counts remain per metric. The original limits
remain in every report. Text records accept CR, LF and CRLF; an individual record
is bounded to 32 MiB. All declared inputs are example-owned regular files.

The fault fold retains phase labels, exact nearest-rank samples, sorted completion
gaps, whole-SCSI accounting and the guest-network double-count exclusion. Before
publication it rehashes mandatory inputs and checks the presence/hash of optional
reboot, replacement, degraded and health observations. Empty/missing guest boot
identity and malformed disk major/minor integers are rejected. This does not add
an independent physical replica, latency or compression qualification.

All 42 retained resource windows matched the original reducer's decoded JSON.
The current process-failure and disk-replacement reports matched the original
publisher. The two older MDS failover snapshots lack guest boot IDs: the pre-migration
Python publisher already raised `KeyError('boot_id')`; native replay deliberately
rejects those snapshots with `missing guest boot identity`. Their curated reports
remain intact. Do not fill in boot IDs from another observation or silently omit
this rejection. The earlier curated application-source hashes also refer to their
historical source, whereas the current publisher hashes the current checkout;
replay cannot establish new provenance for those failed recurations.

The six explicit native production inputs form one compiled identity. Main,
resource and fault translation units each carry it and reject mixed objects
before a source receipt or input read. Content-named build inputs prevent coarse
Make timestamps from reusing a prior compiled unit after explicit configure;
normal Make always explicitly configures. Python checks current native source
and executable hashes across execution. CMake 3.25+, nlohmann JSON 3.12+, OpenSSL 3
and host Python 3.11+ are required; use `CMAKE_PREFIX_PATH` for nonstandard prefixes.

The publishers reuse this example's existing `backup_report.publish`: identical
existing JSON is preserved byte-for-byte, different content is refused, and fresh
output is fsynced to a private sibling then linked without replacement. Select a
fresh ignored output when replaying. The native tools never invoke Docker, SSH,
Ceph or cloud APIs, and never modify retained input, curated output or archives.

The retained integration check also ran both kernel publisher Make commands and
the native backup publisher with fresh ignored outputs. Their decoded results
matched captured pre-migration/current recomputations exactly. All historical
curator bytes and 42 raw resource hashes remained unchanged. All 33 filesystem
unit controls passed. A same-mtime source edit followed by explicit configure
matched independent `shasum`; deliberate old-library, old-resource-object and
old-fault-object links each refused a source receipt before reading evidence.

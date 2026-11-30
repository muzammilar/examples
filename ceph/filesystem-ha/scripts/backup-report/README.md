# Independent file restore report

`make report-backup` builds this C++20 publisher and invokes the small
`backup_report.py` transport. Set `BACKUP_MANIFEST`, `BACKUP_CREATE` and
`BACKUP_RESTORE` to retained example-owned results; set `BACKUP_REPORT_OUTPUT`
to a fresh output for independent replay. An existing report is preserved when
its decoded content is identical, and differing content fails without overwrite.
Fresh output is written and fsynced to a private temporary sibling, then linked
without replacement and directory-synced; an interrupted write never occupies
the final report path. Concurrent publication accepts only identical content.
`make check-backup-report` runs native epoch/I/O controls and disposable-copy
publication/proof negatives. Build dependencies are CMake 3.25+, nlohmann JSON
3.12+ and OpenSSL 3; use `CMAKE_PREFIX_PATH` for nonstandard dependency prefixes.

The executable reads manifests, status/cleanup receipts, archive bytes and both
resource windows. It requires a quiescent file-only manifest, different source
and destination FSIDs, the destination's exact backup identity, zero reported
ACK loss, no regenerated bodies, matching totals and unique checksum/size-bound
archives under the manifest directory. Cleanup must identify both exact fixture
IDs with containers and volume absent. Symlinked evidence and ambiguous resource
or destination matches fail closed. No live topology or new restore is inferred.

The original ten output fields and limitations remain unchanged. Whole-device
I/O excludes partitions/device-mapper aliases; a reboot, new disk or counter
regression yields a null delta. Archive size, allocated blocks, replicated pool
bytes, Docker counters and guest I/O retain separate scopes. Existing failure
receipts and all archive bodies remain under their original paths.

The transport continues invoking the stable shared `resource_report.py` command,
which now delegates to the local native recovery-report reducer and also serves
the other reports. The backup Make route builds that dependency first. Native `--inputs ROOT MANIFEST CREATE RESTORE`
selects exactly one observation for each window using the original 60-second
start/header-command rule and hashes its raw bytes. The transport obtains the
shared summary, checking the raw hash before and after, then supplies the bounded
JSON envelope on stdin to `--report` with the same four paths. Native code repeats
selection and checks exact path/hash/summary-evidence binding before constructing
the complete report. External untrusted summaries are not an alternate public
publication path. Both executable and library must carry the same compiled source
aggregate, and the transport compares it with the current four production inputs.

Only the small JSON resource envelope is materialized by the transport; archives
are streamed through SHA-256 in 64-KiB blocks. This is a read-only report of an
already completed restore and cleanup, not a live Ceph validation or qualification
of the unrun ACL/xattr, online snapshot, full-metadata or off-site cases.

Actual retained replay of manifest `bc19798d5a88422796e56e7b14c94638` and
create/restore windows `1795841187379934000`/`1795842366688340000` matched the
original Python publisher's current recomputation exactly. The curated report
remains unchanged. Its recorded archive allocation was 134,955,008 bytes; the
current files occupy 119,218,176 allocated bytes. Both implementations observe
the latter through current `st_blocks`; replay cannot reconstruct historical
physical allocation. All other curated fields matched. No new restore was run.

The source receipt covers the explicit CMake/main/report/header production inputs.
Each aggregate uses distinct build-only compiler input paths, avoiding coarse
Make timestamp reuse; both main and the library carry and compare the aggregate
before reading inputs or emitting a receipt. Offline controls changed source
bytes while preserving mtime, explicitly reconfigured, compared the emitted
aggregate with independent `shasum`, and deliberately linked a stale library.
The fresh binary matched current sources and the mixed binary refused even
`--source-sha256`. Build-only automatic reconfigure still follows CMake's mtime
dependencies; the normal Make route always explicitly reconfigures.

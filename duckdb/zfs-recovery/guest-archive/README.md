# Staged native guest clone exporter

This C++20 counterpart to `app/archive_guest.py` and `app/export_csv.py` uses
DuckDB 1.5.5's C API. It is opt-in: the example's five-command lifecycle, Python
callers, guest packages and historical reports remain unchanged.

From this directory, `make check` builds with the repository's pinned LLVM 22,
DuckDB 1.5.5 development/library outputs and nlohmann JSON, then runs tiny offline
native fixtures. Set `CMAKE_ARGS` to explicit `DUCKDB_INCLUDE_DIR`,
`DUCKDB_LIBRARY` and `nlohmann_json_DIR` cache options if outside the dev shell.
Build products and diagnostic logs belong in `../.build/guest-archive/`.

The staged guest CLI is:

```
ducklab-archive recover /srv/ducklab/verify-<32hex>/events.duckdb /tmp/ducklab-export-<same32hex>
ducklab-archive export /srv/ducklab/verify-<32hex>/events.duckdb /tmp/ducklab-export-<same32hex> events [live_<32hex> ...]
```

Recovery opens an existing clone read/write and runs `CHECKPOINT`. Export opens
read-only. Both use two threads and set DuckDB's buffer-manager limit to 512 MB.
Automatic extension installation and loading are disabled. Database and output
paths require real directories. The caller owns ZFS clone identity, original
writer fencing and teardown.
The output token must match the clone token. Export reserves a fresh mode-0700
directory and accepts only `events` and `live_<32hex>` tables. Native `COPY`
retains the legacy header, event ID order, default CSV quoting/null rules and
explicit CRLF record separators. Files stage at exclusively reserved mode-0600
paths, are fsynced, and publish using a no-replace hard link. Existing final or
partial files are refused. Failures preserve the directory and partial bytes.

On ARM64 macOS, the native fixture passed `CHECKPOINT`, exact CSV output for
quotes, embedded newlines, NULL, empty strings and UTF-8, read-only DB checks,
and missing, linked or preexisting path rejection. It preserved an export that
failed partway. A separate writer committed a fifth row and exited without
closing DuckDB. The test observed a nonempty WAL, checkpointed it and verified
exact CSV bytes for all five rows. The CLI measures process CPU and peak RSS
after connection close. Linux converts RSS from KiB and includes guest-process
`/proc/self/io`.

Guest integration needs a Linux build, actual ZFS clone and outstanding-WAL
recovery, an export that spills with the dataset read-only, and matching source
and runtime receipts. DuckDB's default spill directory is beside the database.

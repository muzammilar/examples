# Staged native guest clone exporter

This C++20 counterpart to `app/archive_guest.py` and `app/export_csv.py` uses
DuckDB 1.5.5's C API. It is opt-in: the example's five-command lifecycle, Python
callers, guest packages and historical reports remain unchanged.

From this directory, `make check` builds with the repository's pinned LLVM 22,
DuckDB 1.5.5 development/library outputs and nlohmann JSON, then runs tiny offline
native fixtures. Set `CMAKE_ARGS` to explicit `DUCKDB_INCLUDE_DIR`,
`DUCKDB_LIBRARY` and `nlohmann_json_DIR` cache options if outside the dev shell.
Build products and diagnostic logs belong in `../.build/guest-archive/`.

On ARM64 Linux, `nix-build linux-build.nix` builds the helper, runs the native
controls and packages the runtime closure with the official DuckDB 1.5.5 C
library. The recipe pins the library checksum and LLVM 22 toolchain.
[DuckDB 1.5.5 release](https://github.com/duckdb/duckdb/releases/tag/v1.5.5)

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
directory and accepts only `events` and `live_<32hex>` tables, or an empty
request for an empty database inventory. The private output directory holds
DuckDB's `.spill`, with a 1 GB limit. Native `COPY`
retains the legacy header, event ID order, default CSV quoting/null rules and
explicit CRLF record separators. Files stage at exclusively reserved mode-0600
paths, are fsynced, and publish using a no-replace hard link. Existing final or
partial files are refused. Failures preserve the directory and partial bytes.

On ARM64 macOS and Linux, the native fixture passed `CHECKPOINT`, exact CSV output for
quotes, embedded newlines, NULL, empty strings and UTF-8, read-only DB checks,
and missing, linked or preexisting path rejection. It preserved an export that
failed partway. A separate writer committed a fifth row and exited without
closing DuckDB. The test observed a nonempty WAL, checkpointed it and verified
exact CSV bytes for all five rows. Both hosts also forced a read-only export to
spill and independently checked all **300,000 sorted CSV rows**. The Linux CLI
verified an empty inventory, an exact two-row export, a refused duplicate output
path and a nonzero exit when stdout could not accept its JSON receipt. The CLI
measures process CPU and peak RSS after connection close. Linux converts RSS
from KiB and includes guest-process `/proc/self/io`.

The CLI reports SHA-256 digests of its four compiled production source files.
It compares the executable and archive library receipts before opening any
database. A host test relinked the executable with a library from a different
build and verified that it exited without producing an observation. CMake
recomputes the digests on configure. Build-only regeneration follows file
timestamps, so a receiver must compare the emitted digests with its expected
source manifest.

An isolated Linux process test verified that the guest controller recognizes
both helper command lines and stops an exact match through pidfd. Duplicate
matches and a near-miss path received no signal. The test also checked empty
arguments and a process name containing a closing parenthesis.

The [runtime bundle](runtime-bundle.md) ran in a separate ARM64 Ubuntu container
and recovered the same three committed rows on two real QEMU/ZFS clones,
including one recovered and exported by the unprivileged guest user.
`make verify-archives ARCHIVE_RUNTIME=cpp` selects this helper after promotion.
The runtime bundle notes describe the installation controls and remaining
end-to-end verification.

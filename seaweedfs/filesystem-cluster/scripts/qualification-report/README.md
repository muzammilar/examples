# Filesystem qualification publisher

`make report-qualification` builds this C++20 publisher and passes the four
retained evidence paths through `scripts/report.py`. It performs no Docker,
filesystem-mount or live backend operation. Dependencies are CMake 3.25+,
nlohmann JSON 3.12+, OpenSSL 3 and host Python 3.11+. Set `CMAKE_PREFIX_PATH`
when dependencies are outside the toolchain search path.

The native code owns complete operation reduction, original application-source
and seed-fixture selection, role/volume assembly, all eight raw evidence hashes,
retired-fixture teardown identity and historical failure enumeration. It requires
one executed source hash and one original fixture for the first verified reader
seed; current source files never substitute for executed-source evidence. Failed
final results and every failed trial remain failures in the report. A missing
teardown remains explicitly incomplete.

The retained report parser preserves the original journal semantics: only newline-complete
lines starting with `{` are parsed; native diagnostic lines and a final incomplete
line are ignored. Complete malformed JSON fails. Counts describe complete recorded
events; they do not enumerate every potentially interrupted attempt. JSON records
are limited to 1 MiB. Journals and eight-input SHA-256 calculations are streamed.

The same executable reduces Docker resource windows using the
`docker-counter-source` link to the tracked CephFS C++ source. CMake copies the
three required files into the local build directory. Run
`make resource-report QUALIFICATION_RESOURCES=results/<window>.jsonl` for a
standalone replay. The FUSE and HTTP curators use that reducer through the
existing Python entry point. Run `make build-qualification-report` before
invoking either curator directly. The existing Python `native_cgroup` function
covers native volume snapshots. The main publisher verifies the resource
observations and all eight primary input hashes.

Source identity includes seven explicit production inputs. The compiled units
carry the aggregate and refuse a mismatched link before reporting a receipt or
reading inputs. Content-named build-only compiler inputs prevent coarse Make
mtimes from reusing old objects after explicit configure. The Python entrypoint
checks current source and binary identity across reduction.

Choose a fresh `QUALIFICATION_OUTPUT` for replay. With no override, the historical
`reports/QUALIFICATION.json` is reused only when its decoded content matches.
Different existing content is never overwritten. Fresh output is fsynced in a
private sibling, linked without replacement and directory-synced. A failed write
cannot leave incomplete JSON at the final path; concurrent publication accepts
only equal content. Raw evidence, retired fixtures and prior reports are untouched.

`make check-qualification-report` runs native and Python controls. The shared
reducer matched all 39 SeaweedFS and 42 CephFS resource windows field for field.
The FUSE qualification matched its published measurements and retained three
failed trials. The HTTP and FUSE stall curators matched their old reducers.
The FUSE stall archive also retains its separately recorded cleanup receipt.
The timestamp correction excludes three Docker zero-time samples across three
SeaweedFS windows. In the native HTTP filer-failure window, the corrected disk
read delta is 544,768 bytes. The original calculation reported 192,512 bytes.
Saved journals and published reports retain their original bytes.

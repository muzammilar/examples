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

The original `production.rows` semantics are preserved: only newline-complete
lines starting with `{` are parsed; native diagnostic lines and a final incomplete
line are ignored. Complete malformed JSON fails. Counts describe complete recorded
events; they do not enumerate every potentially interrupted attempt. JSON records
are limited to 1 MiB. Journals and eight-input SHA-256 calculations are streamed.

Python retains the exact shared `native_cgroup` function used by other filesystem
projects and invokes the unchanged `resource_report.py`. Their reductions enter
through a bounded 8-MiB envelope with original raw hashes and resource-evidence
path. Native code validates path/hash/role bindings and rehashes all eight primary
inputs before returning. The shared reducer's statistics and limitations are
carried through unchanged; no second implementation of Docker counters is added.
The envelope is transport between these local tools, not an untrusted alternate
publication API.

Source identity includes four explicit production inputs. Both compiled units
carry the aggregate and refuse a mismatched link before reporting a receipt or
reading inputs. Content-named build-only compiler inputs prevent coarse Make
mtimes from reusing old objects after explicit configure. The Python entrypoint
checks current source, binary and resource-helper identity across reduction.

Choose a fresh `QUALIFICATION_OUTPUT` for replay. With no override, the historical
`reports/QUALIFICATION.json` is reused only when its decoded content matches.
Different existing content is never overwritten. Fresh output is fsynced in a
private sibling, linked without replacement and directory-synced. A failed write
cannot leave incomplete JSON at the final path; concurrent publication accepts
only equal content. Raw evidence, retired fixtures and prior reports are untouched.

`make check-qualification-report` runs native parser/reduction controls and Python
controls on disposable inputs. The saved FUSE trial reproduced the original
publisher and curated JSON exactly, including all three failed trials. This is
saved-input qualification of the publisher, not a new failure/recovery experiment
or comparative performance result.

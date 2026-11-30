# Rayforce AOF integrity

Opaque-event journal integrity and multi-segment rotation/restore; strict integrity probes retain known failures.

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

## Guides

- [Aof](docs/AOF.md)
- [Aof Segments](docs/AOF_SEGMENTS.md)

## AOF verification

`make check-controls` builds the local C++20 verifier with CMake, OpenSSL,
zlib and nlohmann JSON. The verifier checks record boundaries and CRCs before
planning the edits, reads native result codes and checks each exported body
against the external ACK witness. The controller makes each edit on its own copy.

An offline control built the pinned Rayforce 3.0.2 source on arm64 macOS. It
verified 300 single-segment bodies and 1,200 bodies across 22 rotated segments.
The C++ checker reproduced the Python verdicts and all 62 checked input hashes
stayed unchanged. The persisted Linux reports retain their original results.
Deleting the last rotated segment made exactly LSNs 1176–1199 unreadable, which
the complete readback identified as 24 lost acknowledged bodies.

The C++ segment verifier also matched the nine saved open and scan decisions
from that local 1,200-record control, with all 28 selected source and result
hashes unchanged. On the sealed CRC edit, open returned next LSN 1,200 while
the full scan rejected the file after 616 records. On the three-byte trailer,
open restored the original segment hashes and the read-only scan left the
trailer intact. The intact backup returned every acknowledged body. The
controller still isolates the file edits and runs the engine. The verifier
checks segment names, inventory, file hashes, outcomes and witness counts.
The existing and updated controllers also matched all ten jobs on fresh local
engine runs with the Docker transport mocked. Publication replays the complete
job roster and refuses changed edit metadata, scan decisions or per-job metrics.

| Edit on the 300-row fixture | Native open | Missing acknowledged bodies |
|---|---|---:|
| Payload bit | CRC rejection, code 10 | No successful reopen |
| Record length bit | Succeeded | 200 |
| Middle commit marker bit | Succeeded | 200 |
| Final commit marker bit | Succeeded | 100 |
| Three-byte uncommitted suffix | Succeeded | 0 |

This control used isolated local files. A fresh Compose lifecycle and
comparative performance measurements remain unrun for this port. The host
controller's wall time includes its verifier child processes. Its process CPU
and peak RSS exclude those children, so the controller costs are measured over
a different scope than the earlier in-process Python verifier.

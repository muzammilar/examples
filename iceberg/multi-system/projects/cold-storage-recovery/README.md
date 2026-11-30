# Cold storage recovery

Archive, retained cold reads, object-store recovery and resource boundaries.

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

- [Cold Storage](docs/COLD_STORAGE.md)
- [Failed Preservation](docs/FAILED_PRESERVATION.md)
- [Memory Diagnostics](docs/MEMORY_DIAGNOSTICS.md)

## Replay the original compound failure

`make build-original-evidence` builds the C++20 proof checker with CMake 3.25+,
nlohmann JSON 3.12, OpenSSL 3 and Python 3.11+. `make check-original-evidence` runs its native
seal, inventory and stopped-client controls plus the existing prefault/compound
Python controls without Docker. Replay the identified saved failure with:

```sh
make replay-original-evidence PYTHON=python3.13 \
  CASE=results/compactor-20261122/witnessed/production/2b463a19-1a8c-43bf-b84d-5a0fa03f5836
```

The parent lab owns that results path. This target prints JSON to stdout and sends
build diagnostics to stderr. It neither publishes a report nor authorizes teardown.
The unchanged Python `original_evidence(case)` API now checks the native binary's
compiled/current source identity and delegates its inventory, pinned source/original
seals, exact 13+4 process registry, reader abort, storage OOM and retained restart
proofs. The returned metadata, 333 artifact hashes, client records, latest operation
bound and failure fingerprint match the saved Python reduction exactly. Source seals
remain tied to the originally executed source, not the current checker source.

The native source boundary is the four production files in `original-evidence/`.
Content-named build inputs and matching library/executable receipts reject stale or
mixed objects. Parsed metadata, client/fault records and event-time bytes must match the same
inventory before decoding. Native identity counters require integral types; special
files are rejected before opening. JSON proof inputs are bounded at 32 MiB; large artifact hashes stream
in 64 KiB blocks. Its own `compound-archives/` receipts remain excluded from the
original fingerprint. The checked-in reports and raw history are never rewritten.

Python continues to validate independent restored readback, native versions and
storage proofs, enforce fresh native fencing and publish preservation receipts.
`prefault_archive.py` is unchanged. Original operational failures remain failed;
passing this offline checker establishes neither recovery availability nor a new
performance or durability result. The parent Make targets build the checker
before history verification, compound archival or fixture teardown.

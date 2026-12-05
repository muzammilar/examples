# Host archive controller

`make verify-archives` builds and invokes this local Rust controller. Python keeps
the command entry point; Rust owns one host archive session, bounded CLI processes,
launch reconciliation, stopped-controller evidence and failure preservation.
`ARCHIVE_RUNTIME=python|cpp` still selects the guest archive implementation;
`boot_profile=native|legacy` selects the existing Compose files independently.

Build offline with Rust/Cargo 1.98.1 and the dependencies in `Cargo.lock`:

```sh
make host-archive-build
make check-host-archive
```

The second target also builds the existing C++ archive authority. It runs only
small fake-Docker workflows and local process controls, including descendant
heartbeats, timeout/output flood, interruption, contradictory launch IDs, lost
launch responses, changed container incarnations, invalid log paths and corrupt
body exports. No Docker daemon, QEMU or guest is started by these controls.

The normal session resolves one local Unix Docker endpoint, creates an anonymous
case-owned Docker config, strips inherited context/TLS/Compose overrides, and uses
explicit Compose files and immutable container IDs. Container inspection uses a
Docker Go-template projection before capture: only ID/name/image, the three owned
Compose labels, CPU/memory limits, closure state and health status are retained.
Environment values, command arrays, arbitrary labels, state errors and health
probe logs are excluded even when an unexpected foreign ID is rejected. Missing
health metadata is represented by a null health status. Installed Docker Desktop's
canonical Compose plugin directory is admitted explicitly. Source and binary
hashes bind the Rust controller, Python adapter and C++ checker before
and after commands. A controller's image and StartedAt must remain unchanged;
an unexpected restart is retained for diagnosis, rather than stopped as the
original incarnation.

Accepted group signals alone do not prove local CLI cleanup. The supervisor keeps
the original leader unreaped while observing that its process group has no live
members, then drains bounded captures. Uncertain fencing blocks subsequent CLI
commands. Before its first child, each session exclusively creates private
`results/host-archive-session.json`, binding its case, PID, nonce and source/binary
hashes. A crash, uncertain local CLI stop, or any error after remote launch intent
retains this durable marker; normal lifecycle
successors refuse it before Docker calls. Only the matching supervised preflight
child can use an active session. Do not delete a residual marker automatically:
inspect its case and command captures and independently establish stop first. Local CLI group closure alone never establishes remote Docker
launch/stop completion. A successful session releases the marker only after
controller closure, body proof and removal; failed post-intent sessions retain it
conservatively even when some closure observations succeeded.
Pure historical replay and report reads remain available. This does not prove containment of a child that deliberately escapes
its process group; a lingering capture writer is an error. Interruptions request
owned cleanup and remain failures, including ambiguous launches.

Fresh success additionally requires the original C++ `replay-archive` verdict on
the newly named archive, after capturing raw controller logs and proving a stopped
incarnation. No existing body/fencing policy is reimplemented here. Files are
created exclusively and synced; existing case seals are never rewritten. Failure
recording errors do not bypass cleanup or replace the original failure.

For historical host evidence only:

```sh
.build/host-archive/release/ducklab-host-archive --replay-host "$PWD" "$PWD/results/<run>/archive-controller-<id>"
```

This read-only command reports the stored host disposition and same-incarnation
closure. It neither authorizes teardown nor retroactively requires the new
`archive-replay.json` sidecar. Independently replay body evidence with the existing
`make native-replay ARCHIVE=results/<run>/archive-verification-<id>` command.

Offline migration evidence retains four genuine host cohorts (three passed, one
export timeout) and independently replays all three successful body archives.
Docker/API envelopes in unit controls are projected; they do not qualify a new
live archive run by themselves. Historical reports and failed recordings retain
their original verdicts. The default Python SSH path now preserves actual raw
responses before parsing, and the clone helper records persisted catalogue
metadata. Application workload SQL remains unchanged.

## Executed retained-fixture qualification

The [2026-12-05 report](../reports/NATIVE_HOST_SUPERVISION.json) records real native
VM setup, disk replacement, continued crash/replication tests, supervised archive,
graceful shutdown and guarded resource removal. All four CSV bodies were checked
independently, including 171,000 crash-case rows and the source copy of the 200
ACK rows absent on the promoted standby. The original full-suite invocation stays
failed because host configuration recording stopped before launching its crash
workload. It is not an uninterrupted five-command qualification of this final
revision.

The tools image has its own `duckdb-zfs-recovery-tools:dev` tag and controller
build. Clean `make docker-up` builds both images; rebuilding only the controller
does not retag or recreate retained VMs. The controller resolves and source-probes
an immutable tools image before the exceptional pre-launch management path.
`make check-controls` passes 18 Rust, 28 application and 64 host controls. Three
native CTests and four pinned-image catalogue controls pass. Capture controls are
tracked in `app/test_archive_capture.py`; catalogue controls run through
`make check-native-export`. Both execute the actual helper definitions.

Only the exact preserved config-only case has an exceptional disposition path.
`make prepare-prelaunch SOURCE_ARCHIVE=<original-source-snapshot>` creates a
non-authorizing candidate. The same archive replay must prove complete source
GUID/clone lineage, actual helper responses, catalogue and every ordinary ACK/body.
After `make down`, `make finalize-prelaunch ARCHIVE=<verified-archive>` additionally
requires fresh fixture identity and inactive owners. Its final receipt remains
`passed:false`; teardown replays and revalidates it. Other orphan/ambiguous-launch
cases still fail closed and require diagnosis.

Finalization itself exposed a C++ JSON temporary-lifetime bug. The fixed checker
keeps the witness JSON alive and tests the actual nonempty snapshot path and an
appended ACK. The failed local validator session was closed manually only after
its two probes were independently reconciled, fresh actor absence and inactive
guests were proved, and the original marker/evidence were durably preserved.
Never delete a residual marker merely because its controller PID disappeared.
The fixed finalization and normal teardown then passed. A fixed sanitizer run
was not completed; no sanitizer pass is claimed.

Resource/timing observations are functional diagnostics, including build,
supervision and verification overhead where stated. No comparative performance
winner or new native C++ guest-archive qualification is claimed.

# Kubernetes incident controller source

The four sibling platform examples expose this tracked source through their
`scripts/`, `tests/` and `report-tool` links. This directory owns no cluster or
shared runtime state. Run each platform's documented Make lifecycle independently.

`case-report/` is the existing source-bound Rust report and evidence executable.
`health.py`, `jobs.py` and `workload.py` capture API envelopes and invoke its phase
admissions: exact backend target/container identity, immutable Job status, recent
visibility of all three signals, complete publication, retained-container restart,
and the original case verdict. Python retains Kubernetes commands, deadlines,
actor fencing, claim capture/comparison and receipt publication. A not-ready
backend remains a polling result. Log capture requires the same Job UID and
terminal status on both sides of the command. A failed capture from the same Job
leaves diagnostic output and fails the case.

Normal platform `up`, `down`, `test`, `full`, `failover` and `reconcile` already run
`build-evidence`; `check` runs the native and Python controls without a cluster.
The source digest includes every compiled module, including
`src/phases.rs` and the ClickStack-only `src/bootstrap.rs`.
Publication requires one typed summary per signal and emitted and planned counts
equal to the case fixture. Healthy cases reject ambiguous requests while failover
cases preserve them for the independent ACK audit. The original verdict requires
an explicit JSON Boolean.

The offline phase replay used original publication logs, stopped/completed Jobs,
before/after backend Pods, reader journals and original statuses across all four
platforms. An absent original Job creation receipt is an explicitly identity-
stable projection of its recorded completion, not proof of its creation. Existing
failed Grafana/SigNoz outcomes and all raw/curated files remain unchanged. Synthetic
negative controls cover replacement identity, malformed counters, false verdicts,
partial journals and corrupted publication; no new live fault was run. Saved case
reports remain byte-semantically equivalent to the previous native reporter.

Evidence requests and captured logs are bounded at 32 MiB. Live recent-read
admission reads a bounded captured prefix and considers only newline-terminated
records. Recent records must belong to the current case. Replacement or truncation
fails closed. The controller checks that workload Jobs are still running before
injecting a fault. The final frozen ACK audit runs after this visibility check.

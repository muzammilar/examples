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
`src/phases.rs`, the two native bootstrap modules and their common
`src/bootstrap_command.rs` transport.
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

The ClickStack and SigNoz bootstraps reuse this example-local command transport;
platform workflows and endpoints remain separate. Deadline/error cleanup fences
an active command group. A disposable fake wrapper that exits its leader while
leaving a background descendant can outlive a successful command; that broader
wrapper supervision is not qualified. A narrow WNOWAIT-before-reap experiment
returned macOS EPERM for a sole exited leader both inside and outside the coding
sandbox, so it was not substituted for the existing trusted-tool path. Native
kubectl uses a certificate-only private config with credential plugins rejected;
custom wrapper/plugin processes are outside the tested bootstrap contract.

The native checker validates the private kind context, workload build receipt
and verified teardown. Python sends the context bindings, loopback endpoint and
credential presence flags. Certificate and key bytes stay in the private
kubeconfig. Extra contexts, proxies, external files, TLS overrides and credential
plugins block admission. Make derives the context and kubeconfig from the physical
example directory. The direct controller requires the same working directory.
Kind creation and deletion use that example's explicit kubeconfig path.

Teardown requires the exact container ID, context, a Boolean `verified: true`,
and the current case witness hashes. Offline replay accepted two retained
teardown receipts and correctly refused the stale SigNoz witness set. Both
retained workload build receipts matched and all 70 saved input hashes stayed
unchanged. Image and container observations were projected from those receipts.
Synthetic private configurations exercised the context guard without API access.

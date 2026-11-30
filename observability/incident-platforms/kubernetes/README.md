# Native incident platforms on Kubernetes

Each example owns a separate kind cluster, private kubeconfig, workload, state and
result history. Accepted performance depth is **level 3**: bounded deployment and
one retained-storage recovery, not a full HA or performance matrix.

- [OpenObserve](openobserve/): executed native Helm deployment, synchronous WAL,
  small control, million-record live crash, retained reapply and verified cleanup.
- [ClickStack](clickstack/): native Helm/external-backend mode passed control, live
  collector crash, retained reapply, verified cleanup and clean-recreation control.
- [SigNoz](signoz/): native Helm deployment passed its million-record collector
  crash/reapply and original teardown. Separate fresh startup exposed migration
  lock and ingress-readiness failures; retained-state fixes/small diagnostic passed,
  but the original failed control and node remain preserved.
- [Grafana stack](grafana/): executed native StatefulSets; collector crash exposed
  4,410 unreadable acknowledged spans at the first cut, all present on a later
  read-only cut. Original availability verdict failed; node/data retained.

`deployment-tools/` is tracked controller source for this four-platform comparison,
exposed through local links. It owns no shared cluster, state or generated files.
Each example builds independently. Completed deployments get their own README,
curated reports and commit; unfinished skeletons are not execution evidence.

## Replay a saved case

From the platform directory, run `make report CASE=<case-id>` with Rust 1.98+ and
Cargo. It prints JSON to stdout. The reports under `reports/` are the original
qualification artifacts. The replay reads present journals and reports, which
can include later captures. `make check-report` runs the same offline controls
as `make check`.

The Rust command reproduced all 12 current Python replays and kept every saved
case verdict. Four case summaries match the historical report before lab-level
metadata fallback notes are included. SigNoz `39e7b431` and `6008e6d7` match in
full. Grafana `757bad44` and `824abdc9` only gain metadata fallback notes.

| Platform | Other historical case differences on replay |
|---|---|
| ClickStack | `711ea148`, `7bb22df4` and `a0ef9e2f` include 1, 2 and 3 additional readbacks. The latter two add metadata fallback notes. |
| OpenObserve | `4ee5362b`, `8224a074` and `ce14ba6c` compact the first readback with its path and hash and include 2, 1 and 5 later readbacks. The original readback moves to the second cut for `8224a074` and the fourth for `ce14ba6c` under the current file timestamps. All add fallback notes. `4ee5362b` and `ce14ba6c` also read newer lab-level environment fields. |
| SigNoz | `8d33bbfa` and `ffc1287e` each include 2 additional readbacks. |

## Evidence validation

The existing Rust `deployment-tools/case-report` tool also validates generation
selection, case ownership, frozen request-history hashes, the loaded Go source
manifest, PVC/PV claim binding and native storage captures. Python retains cluster
commands, Job lifecycle, the decision that actors have stopped, and receipt
publication. Each platform's `make up`, `down`, `test`, `full`, `failover` and
`reconcile` first builds and checks its own `.build/case-report` executable against
the current Rust source digest. `make build-evidence` builds this prerequisite
without contacting Kubernetes. `make check` runs Rust and controller controls.

The offline migration replay matched all **22** saved storage snapshots, **12**
source manifests, **12** frozen histories and **12** prior case-report replays
across the four examples; all **303** pinned raw/curated input hashes stayed
unchanged. Volume logs, manifests and request journals are original captures.
PVC/PV API envelopes and kubelet summaries were reconstructed from their saved
claim/volume projections, and native SQL rows from saved tables with only the
derived ratio removed. Those reconstructions prove reducer parity, not a fresh
Kubernetes API capture or live lifecycle. Failed Grafana/SigNoz cases and unfinished
attempts retain their original status and files. No new cluster run was performed.

The checker requires regular, unlinked case/tool files and rejects changed input
files during reads. Workload source permits only its declared tracked links.
Existing fences must say `actors_stopped: true` and retain all three history
hashes; duplicate manifest entries, missing volume measurements and different
claim UIDs fail closed. JSON requests and individual evidence captures are bounded
at 32 MiB; request-history hashing streams the original bytes without that limit.

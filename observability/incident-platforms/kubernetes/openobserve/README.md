# OpenObserve incident workload on Kubernetes

OpenObserve **1.2.0**, official standalone Helm chart **1.1.8**, synchronous WAL
and one persistent Pod on kind **0.33.0 / Kubernetes 1.37.0**. Executed at level
**3**: deployment, retained-state reapply and a live container-crash recovery.
This is a single-host Kubernetes deployment, not full HA qualification.

## Quick start

Requires local Docker Desktop, kind 0.33.0, kubectl, Helm, Python 3.13 and
Rust 1.98+ with Cargo for live evidence validation and saved case reports.

1. `make kind-up` — build local workload and create owned kind cluster/context.
2. `make up` — install the pinned deployment and seed a small control once.
3. `make test` — recheck preserved acknowledged values without reseeding.
4. `make down` — reconcile histories, uninstall only this deployment.
5. `make kind-down` — delete the owned cluster/private context after verification.

Cluster/context: `openobserve-incident` / `kind-openobserve-incident`. Private kubeconfig:
`results/kubeconfig`; every kubectl/Helm call specifies that context explicitly.
Other examples never share this cluster or its state. Run heavyweight labs serially.

`make failover` runs a bounded live million-record workload and one retained-
storage container recovery; `make test-production` includes the control before/
after. Measured outcomes are below. Failed data
blocks destructive teardown; `make preserve-stop` retains the owned kind node.

`incident-workload/` exposes tracked Go/protobuf source; preparation materializes
regular files into ignored `.build/`. Tracked controller-source links in `scripts/`
point to this four-platform comparison's `deployment-tools/`; controllers use the explicit Make-exported `INCIDENT_LAB_DIR`, this
example's directory, private context and results, never sibling generated state or
Makefiles. `deploy/` owns installation values; `reports/` contains curated outcomes;
raw `results/` and `.build/` remain ignored.

Local single-host kind storage is not independent-host HA. Operator-only tests,
node/disk/quorum loss, partitions, upgrades, independent restore and sustained
performance remain unrun unless explicitly recorded. No real cloud/AWS credentials
or resources are used. Services remain ClusterIP with lab-only credentials.

## Architecture and measured results

`deploy/values.yaml` owns the native chart values; `deploy/lab.json` pins its archive
SHA256 and container image digest. Helm creates StatefulSet `openobserve`, ClusterIP
Service `openobserve:5080` and one 8 GiB PVC. `ZO_WAL_FSYNC_DISABLED=false` is explicit;
MinIO, enterprise features and telemetry reporting are disabled. Read-only-root
workload Jobs use the Go/official-protobuf source linked under `incident-workload/`.
Only this example's results directory is mounted into its owned kind node.

The Docker VM exposed 11 CPUs and 24.4 GiB RAM on ARM64; backend limits were
8 CPUs / 12 GiB. Workload and independent reader had separate limits and remained
live through the fault. All rows below are logical-value correctness checks,
not lossless OTLP round-trip or uncontended capacity benchmarks.

| Check | Metrics | Logs | Spans | Outcome |
|---|---:|---:|---:|---|
| Small control | 10,000 | 10,000 | 300 | All acknowledged values present |
| Crash workload attempted | 1,000,000 | 1,000,000 | 30,000 | Native container SIGKILL, exit 137 |
| Acknowledged and independently present | 995,000 | 992,000 | 29,850 | Zero missing ACKs, duplicates or unexpected IDs |
| Ambiguous, absent at final cut | 5,000 | 8,000 | 150 | Preserved as ambiguous; no automatic input replay |

Recovery to native readiness took **11.586 s**. This is not full-data query visibility
latency. The Pod UID and PVC UID/PV binding stayed unchanged, and the container ID
changed. The old control was independently verified after the crash and after a
separate `make up` invocation. See the [control report](reports/ce14ba6ceafa42459748253ba3f45a3d.json)
and [crash report](reports/4ee5362bf3eb4e91a2c8919e6d4b778c.json).

During the crash case, sampled namespace containers consumed **96.482 CPU core-s**;
maximum aggregate sampled memory was **2,698,145,792 B**. Same-container device-counter
deltas recorded **227,639,296 B written**, **6,166 write I/Os**, and **0 B / 0 read I/Os**.
These are bounded cgroup observations, including workload/oracle actors, not physical
media totals; first/last-sample and container-restart gaps are excluded. Missing
attribution is explicit in the report, never substituted with zero. Native PVC
allocation grew from **68,702,208 B to 205,324,288 B**. Sparse/preallocated logical file
length differs from allocated storage; neither is a native codec compression ratio.

HTTP admission p50 / p99 was **2.644 / 14.866 ms** for metrics,
**7.340 / 16.285 ms** for logs, **3.318 / 15.688 ms** for traces. Each request contains
1,000 metric points, 1,000 logs or 30 spans; these are batch request timings, not
individual-record latency or durable visibility. Raw-to-gzip request ratios were
**23.048× / 17.024× / 5.121×** respectively. Live recent/old query latencies and errors
are recorded separately in the crash report. No repeated throughput ranking was run.

## Failures and recovery limits

The initial import exported ARM64 blobs but omitted the registry-index reference.
Kubernetes first reported `ErrImageNeverPull`; a subsequent containerd synthetic-name
lookup failed. The importer now verifies and registers the **original pinned index
bytes** and adds canonical aliases to the same content. It never replaces a digest
with an unpinned tag. Those startup failures happened before workload input.

The first control verifier also failed because its report parent directory was
absent. After correcting the harness, read-only reconciliation found every original
ACK without reseeding. The original failed status/logs remain in ignored results;
the curated control report includes that first-attempt failure and explicit repair.
A full five-command lifecycle and a second clean creation/control also passed;
startup used the corrected importer without manual intervention. Its initial CPU/memory samples were unavailable because kind nests cgroups under
`kubelet.slice`; the sampler was fixed before the crash run. Do not use that control
for performance claims. Transient exited-container sampling gaps remain disclosed.

Single-Pod outage is expected during restart. This does not test permanent PVC loss,
physical power loss, independent backup/restore, partitions, upgrades, scale-out,
HA role transitions or bounded disk-full. These are future passes, not hidden
requirements of this level-3 deployment. Retained storage is not an independent backup.

Upstream: [standalone chart source](https://github.com/openobserve/openobserve-helm-chart/tree/main/charts/openobserve-standalone),
[OpenObserve source](https://github.com/openobserve/openobserve/tree/v1.2.0),
[kind 0.33.0](https://github.com/kubernetes-sigs/kind/releases/tag/v0.33.0).

The checked-in [contract](deploy/contract.json) records this bounded protocol/failure
scope. Old/recent probes describe data age, not controlled cold/warm cache trials.

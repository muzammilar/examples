# SigNoz incident workload on Kubernetes

Performance level **3**: the million-record collector crash/recovery passed,
but a separate fresh-start control failed source admission. That original failure
and its state remain preserved. This is not full HA or clean-bootstrap qualification.

## Quick start

Requires local Docker Desktop, kind 0.33.0, kubectl, Helm, Python 3.13 and
Rust 1.98+ with Cargo for live evidence validation and saved case reports.

1. `make kind-up` — build local workload and create owned kind cluster/context.
2. `make up` — install the pinned deployment and seed a small control once.
3. `make test` — recheck preserved acknowledged values without reseeding.
4. `make down` — reconcile histories, uninstall only this deployment.
5. `make kind-down` — delete the owned cluster/private context after verification.

Cluster/context: `signoz-incident` / `kind-signoz-incident`. Private kubeconfig:
`results/kubeconfig`; every kubectl/Helm call specifies that context explicitly.
Other examples never share this cluster or its state. Run heavyweight labs serially.

`make failover` runs a bounded live million-record workload and one retained-
storage container recovery; `make test-production` includes the control before/
after. Each case retains its original independent oracle verdict. Failed data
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

## Architecture and source map

The official **SigNoz Helm chart 0.151.0** deploys the native **0.152.0 app**,
**0.144.19 collector**, PostgreSQL metadata and telemetry-store migrator. Its
supported external-ClickHouse mode points to this example's own native
[ClickHouse and Keeper StatefulSets](deploy/). This is not ClickHouse operator
coverage. [lab.json](deploy/lab.json) pins the chart archive checksum, image
identities and budgets; [values.yaml](deploy/values.yaml) and
[contract.json](deploy/contract.json) state the effective configuration and scope.

Primary logs, metrics and traces retain the native schemas and processors. Their
buffering moves behind fsynced exporter queues on a retained PVC: **1,000 queue
requests, two consumers, 10,000–20,000 item batches, 5 s flush target**, without a
volatile primary batch processor. This follows [native ClickHouse insert batching
guidance](https://clickhouse.com/docs/best-practices/bulk-inserts). Derived meter,
metadata and span aggregation are not qualified as lossless OTLP round trips.
The [live configuration proof](reports/EFFECTIVE_CONFIG.json) records the actual
pipeline, queue and storage settings. The **10 s** post-publication observation
keeps the reader live while queues drain; it is not a query-visibility SLA.

Role limits total **8 CPUs / 12 GiB**: ClickHouse 4/7 GiB, Keeper 0.5/512 MiB,
PostgreSQL 0.5/512 MiB, app 1.5/2 GiB, collector 1.5/2 GiB. The transient native
migrator has a separate **1.5 CPU / 2 GiB** limit; workload/oracle Jobs are also
bounded separately. Heavy labs run serially. Application service accounts do not
mount Kubernetes API tokens. Workload Jobs mount only case evidence, excluding
the private kubeconfig and controller ownership receipts.

## Deployment gotchas observed before source input

The chart expects collector `strategy: Recreate` as a **string**. An initial map
rendered an invalid Deployment strategy and Kubernetes rejected it. No collector
was created by that attempt and no corpus was sent. The corrected scalar installs
normally. Recreate keeps two collector processes from sharing one queue PVC.

The native ClickHouse distributed-DDL cluster must identify its own member as
local. A normal ClusterIP Service resolved to a virtual IP; `system.clusters`
reported **is_local=0** and initial migration tasks stayed **Inactive**. A headless
Service with `publishNotReadyAddresses: true`, followed by the owned ClickHouse
rollout, resolved the member's Pod IP and reported **is_local=1**; preserved native
DDL then progressed. The correction did not erase tables, Keeper state or PVCs.
Selected status, DDL and logs remain in ignored `results/setup-failures/`.
This was a pre-input deployment error, not evidence of lost acknowledged data.

Kubernetes PVC mounts do not populate themselves from the image's directory as
Docker named volumes can. A small init container copies the digest/checksum-pinned
native ARM64 histogram helper into ClickHouse's data PVC using a temporary file
and atomic rename; reapply must work even when the previous helper is read-only.
The installed helper SHA-256 is
`a52455dc7f2b1894d7c4e45d43112d12558e7191e6023d2b20ea8442fec77562`.
This Dockerfile deliberately fails on unsupported architectures. Initial app
restarts occurred before source input; they did not establish reliable bootstrap.

A fresh recreation exposed a **migration-order/liveness failure**. The app's SQL
migration queried a not-yet-created ClickHouse trace table. Its default liveness
probe subsequently restarted the app, and PostgreSQL retained one abandoned
`migration_lock` row; later app starts reported duplicate-lock errors. The native
telemetry migrator eventually completed, but the stale lock still blocked the app.
This failed setup remains preserved separately from the passing crash workload.

Recovery fenced the only app at **zero replicas**, saved a native PostgreSQL dump,
verified **zero other metadata connections**, waited for native telemetry migration
completion and deleted **only the one proven abandoned lock**. No migration rows,
tables, user data or PVCs were reset. This is a narrowly scoped manual intervention,
not an automatic startup cleanup; never remove a lock while a migrator can run.
Pinned [SigNoz migration source](https://github.com/SigNoz/signoz/blob/v0.152.0/pkg/sqlmigrator/migrator.go)
and [its Bun 1.2.9 unlock implementation](https://github.com/uptrace/bun/blob/v1.2.9/migrate/migrator.go)
were inspected before repair. Raw dump, app/events and recovery proof remain in
`results/setup-failures/fresh-start/`.

The final [bootstrap](scripts/bootstrap.py) defers app replicas **only for an
absent Helm release**, waits for the native telemetry migration Job to complete,
then applies the final one-app Helm values and waits for readiness. Existing
releases retain their desired app count during reapply. This orders native
components rather than replacing their migration implementation; it does not
qualify upgrades or general migration-crash recovery.

These examples use the existing focused Python controllers and Go/protobuf
workload rather than rewriting them in another language. Native configuration,
health and schema migrations remain upstream implementations.

Upstream: [official chart](https://github.com/SigNoz/charts/tree/signoz-0.151.0/charts/signoz),
[native app source](https://github.com/SigNoz/signoz/tree/v0.152.0),
[native collector source](https://github.com/SigNoz/signoz-otel-collector/tree/v0.144.19).

## Measured results

Docker VM **11 CPUs / 24.4 GiB**, ARM64; kind **0.33.0**, Kubernetes **1.37.0**.
Native readback confirms **ClickHouse 26.11.4.11 / PostgreSQL 16.16**.
App/collector versions above refer to digest-pinned images, not older chart labels.

| Case | Metrics | Logs | Spans | Result |
|---|---:|---:|---:|---|
| Small control | 10,000 | 10,000 | 300 | All acknowledged values present |
| Crash workload attempted | 1,000,000 | 1,000,000 | 30,000 | Live collector SIGKILL, exit 137 |
| Acknowledged and independently present | 994,000 | 994,000 | 29,790 | Zero missing ACKs, returned duplicates or unexpected IDs |
| Ambiguous, absent at audit cut | 6,000 | 6,000 | 210 | No source retry; kept separate from known failures |

Native readiness recovered in **11.485 s**, same Pod UID and unchanged PVC/PV
bindings. This is readiness observation, not exact query-recovery latency.
[Control](reports/ffc1287e7ec14f1084f4f2d4dcbfdb04.json) and
[crash report](reports/8d33bbfa3c9240d79c182709e6a54fdc.json) preserve the exact logical
projection, live old/recent queries and ACK/ambiguous classification. These do not
qualify lossless OTLP round trips. Old/recent describes age, not controlled caches.

Sampled namespace actors consumed **275.921 CPU core-s**, with maximum sampled
aggregate memory **3,918,499,840 B**. Same-container device deltas were
**352,256 B / 86 read I/Os** and **13,183,037,440 B / 176,741 write I/Os**.
Owned PVC allocation grew **260,726,784 → 1,272,532,992 B**. Active native MergeTree
parts after the case contained **1,983,419,273 uncompressed / 107,894,674 compressed
bytes (18.383×)** and **119,831,527 B** on disk. This native ratio includes retained
control/self-telemetry and excludes collector queues, PostgreSQL, Keeper, WAL and
temporary files; it is not whole-platform compression or source-byte amplification.

Batch HTTP admission p50/p99: metrics **1.982/12.836 ms**, logs **8.959/38.506 ms**,
traces **1.047/11.015 ms**. Maxima were **5,001/3,113/3,830 ms** across the fault.
Batches contain 1,000 metrics/logs or 30 spans; timings are not per-record durable
commit latency. Source raw/gzip ratios: **23.041× / 17.024× / 5.119×**. CPU/memory
samples include producer/oracle roles, omit host overhead and restart/first/last
sampling gaps; some container/device attribution was unavailable. Device I/O
latency/queue depth and physical-media traffic are unmeasured. These are bounded
recovery diagnostics, not a repeated capacity benchmark or cross-platform winner.

## Fresh-start admission failure and final readiness check

After the manual migration-lock recovery, a fresh small control
[failed admission](reports/6008e6d7610c485086710b9459649967.json): the native collector
was marked Ready but its Service briefly refused OTLP connections. Only **2/10
batches per signal** were acknowledged: **2,000 metrics, 2,000 logs and 60 spans**.
Independent readback found all those ACKs, with **8,000 / 8,000 / 240** ambiguous
records absent at the cut and no returned duplicates. Source retries were disabled.
The source-admission verdict remains **failed**; later ACK readback does not fix it.

Final bootstrap now sends empty JSON OTLP requests through the actual collector
Service for **all three signals** before starting any source workload. Its bounded
readiness retry does not retry real application writes. `make readiness-control`
audits retained ACKs, checks this path and starts one **new small diagnostic** with
its own identity; it never replays or clears an old failed case. This is separate
from full qualification: `make test`, `make down` and destructive teardown continue
to reject the original failed control. Use `make preserve-stop` to retain its node,
PVCs, journals, dump and failure evidence. The first deployment's verified teardown
passed before this separate failed recreation.

The native large crash results predate the final bootstrap ordering/readiness
changes; collector queues, schemas, images and budgets are unchanged. Do not read
those earlier passing numbers as proof that final bootstrap passed a fresh-cluster
cycle. A clean cold start of the final migration-first path remains a follow-up.

The [post-readiness-fix diagnostic](reports/39e7b431fd9b4e45b2d70a952b5d2975.json)
passed **10,000 / 10,000 / 300** acknowledged values, zero missing ACKs or returned
duplicates. It used the same retained state after the failed control, with a new
run identity. The node was then stopped with all failed state retained. This
validates the readiness path on retained state, not a new cold-cluster cycle.

## Native bootstrap admission

`make up` and `make readiness-control` build the same source-bound Rust tool.
`case-report/src/signoz_bootstrap.rs` waits for telemetry migration, reads the
app's replica count, and upgrades the pinned release only when that count is zero.
It then waits for both rollouts and requires all three empty OTLP Service probes
to succeed in one round. The Python wrapper retains the optional
`--admission-control` sequence: audit every retained case first, then publish a
separate small control. A bootstrap pass cannot repair or relabel the original
failed source-admission/ACK histories documented above.

The normal installation prepares `.build/charts/signoz.tgz` with the existing
pinned download/checksum gate. A zero-replica bootstrap requires that cache;
missing or changed bytes fail before Helm mutation. Rust copies the verified
archive and current regular `deploy/values.yaml` into the private attempt and
records both hashes before invoking Helm with those exact copies. Retained
nonzero app replicas require no Helm command or chart download. Re-run normal
`make up` to prepare an absent cache; the bootstrap does not discover credentials
or fetch an alternative chart.

ClickStack and SigNoz share only bounded command/attempt handling and the
certificate/ownership launch gate. Every native kubectl/Helm command uses the
explicit private config, `kind-signoz-incident` context and `incident-lab` namespace;
Kubernetes and Helm caches/config/plugin paths stay under the owned attempt.
Temporary client-key configuration is removed before publishing passing status.
Responses, migration/startup logs, failure receipts and old attempts are retained.
SigNoz has a **640 second internal total command budget**, preserving each phase's
allowance up to the remaining budget; the host launch allows 650 seconds under
the existing 660 second outer installation fence. Empty probes retain their
60 second polling budget and per-call bound. Timeout-edge behavior is not proven
by the historical receipts.

Offline replay preserves three genuine migration logs and two completed
three-signal probe arrays. Four original-versus-native branch controls reuse those
two arrays with explicitly synthetic zero/nonzero replica and Helm/rollout/exit
observations. The first partial attempt remains partial; missing API/exit records
cannot establish why it stopped. All ten frozen raw/report hashes remain unchanged.
Fake commands cover missing/changed chart cache before Helm, changed private config,
exact contexts and copied inputs, cleanup/status order, malformed setup and failed
or incomplete probes. No new live bootstrap or migration-crash recovery was run.

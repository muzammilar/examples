# Clickstack incident workload on Kubernetes

Executed at **level 3**: native Helm deployment, small control, one live
collector crash and retained-state reapply. All acknowledged logical values
survived the tested crash. Verified teardown and a clean-recreation control
also passed. This is not full HA or operator qualification.

## Quick start

Requires local Docker Desktop, kind 0.33.0, kubectl, Helm, Python 3.13 and
Rust 1.98+ with Cargo for live evidence validation and saved case reports.

1. `make kind-up` — build local workload and create owned kind cluster/context.
2. `make up` — install the pinned deployment and seed a small control once.
3. `make test` — recheck preserved acknowledged values without reseeding.
4. `make down` — reconcile histories, uninstall only this deployment.
5. `make kind-down` — delete the owned cluster/private context after verification.

Cluster/context: `clickstack-incident` / `kind-clickstack-incident`. Private kubeconfig:
`results/kubeconfig`; every kubectl/Helm call specifies that context explicitly.
Other examples never share this cluster or its state. Run heavyweight labs serially.

`make failover` runs a bounded live million-record workload and one retained-
storage container recovery; `make test-production` includes the control before/
after. Measured evidence is below. Failed data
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

The official **ClickStack Helm chart 3.8.0** deploys the native **2.47.0 app and
collector**. Its supported external-MongoDB/ClickHouse mode points to this example's
own local [MongoDB](deploy/clickstack-mongo/) and [ClickHouse](deploy/clickstack-clickhouse/)
StatefulSets; nothing is hosted remotely. [values.yaml](deploy/values.yaml) overrides
the chart's older defaults with pinned image digests. [Kustomize](deploy/kustomization.yaml)
owns backend configuration and PVCs, including the collector supervisor/queue PVC.
[lab.json](deploy/lab.json) pins the archive checksum, role budgets and identities;
[contract.json](deploy/contract.json) states the bounded protocol/failure contract.

The app uses native Mongo metadata, login, default connections/sources and OpAMP.
The native collector retains its routing/transforms/schema. Its log-routing
connector feeds persistent-exporter branches. Primary signal pipelines have no
volatile batch processor; fsynced exporter queues batch **10,000–20,000 items**
with a **5 s** flush target. The [applied configuration proof](reports/EFFECTIVE_CONFIG.json)
records the native pipeline topology, queue settings and actual backend versions.
This derived buffering choice follows the native supported custom-config path and
[ClickHouse bulk-insert guidance](https://clickhouse.com/docs/best-practices/bulk-inserts);
it does not establish exactly-once or physical power-loss durability.

All services are ClusterIP. Application service accounts have no Kubernetes API
tokens; workload Pods mount only `results/cases`, excluding the controller's private
kubeconfig and ownership/destruction receipts. Source is materialized into local
`.build/`; an unchanged owned workload image is reusable only when both its image
ID and complete source/Dockerfile input hash match its build receipt.

This configuration runs one native instance per role on one kind worker. It keeps
the Compose-native storage/schema path for this comparison; it does **not** exercise
the separate ClickHouse/Mongo operators, replicated storage or app horizontal HA.
The separate [multi-instance Compose example](../../../clickstack-multi-instance/)
covers multiple app/collector instances and three metadata members.

## Measured results

Versions read back: **ClickHouse 26.11.4.11 / MongoDB 9.0.8**, app/collector images
**2.47.0**, kind **0.33.0 / Kubernetes 1.37.0**, ARM64. Docker VM: **11 CPUs / 24.4 GiB**.
Backend limits total **8 CPUs / 12 GiB**; producer/reader Jobs have separate limits.
Each signal uses 1,000 batches for a full publication with 200 ms pacing. A declared
**10 s post-publication observation** lets exporter-side batches drain while the
reader remains live; this is not a query-visibility SLA or a paused producer during
the fault. Old/recent probes describe data age, not controlled cold/warm caches.

| Check | Metrics | Logs | Spans | Outcome |
|---|---:|---:|---:|---|
| Small control | 10,000 | 10,000 | 300 | Every acknowledged logical value present |
| Crash workload attempted | 1,000,000 | 1,000,000 | 30,000 | Live collector SIGKILL, exit 137 |
| Acknowledged and independently present | 995,000 | 996,000 | 29,880 | Zero missing ACKs, duplicate returned copies or unexpected IDs |
| Ambiguous, absent at final cut | 5,000 | 4,000 | 120 | Kept ambiguous; no automatic publisher replay |

Native readiness recovered in **3.639 s**, with the same Pod UID and unchanged
PVC/PV bindings. This includes Kubernetes probes/controller observation, not full
query recovery. The old control also passed after the crash and after a separate
Helm reapply. [Control](reports/a0ef9e2f553b439ebbb88c1141e8c058.json) and
[crash report](reports/7bb22df4b2e14d39a992db79e28b5a53.json) retain the full logical
projection scope, ACK/ambiguous counts and old/recent query outcomes. These checks
are not lossless OTLP round-trip qualification.

Sampled namespace actors consumed **396.103 CPU core-s**, with maximum aggregate
sampled memory **3,014,807,552 B**. Device-counter deltas were **0 B / 0 read I/Os**
and **10,648,047,616 B / 91,277 write I/Os**. Aggregate native PVC allocation grew
from **278,585,344 B to 854,454,272 B**. Counters include workload/oracle actors,
exclude first/last and restart sampling gaps, and are not physical-media totals.
The write activity is substantial; this run does not isolate queue-only or physical
write amplification. Zero attributed reads does not imply zero read cost.

HTTP admission p50 / p99 was **1.506 / 5.633 ms** for metrics,
**10.640 / 19.950 ms** for logs, **0.932 / 4.483 ms** for traces. Maximum request
times were **1,007 / 2,015 / 2,087 ms**. Batches contain 1,000 metric points,
1,000 logs or 30 spans; these are request timings including fault-phase attempts,
not individual-record or durable-visibility latencies. Raw-to-gzip payload ratios
were **23.050× / 17.025× / 5.121×**. A combined native codec ratio has no common whole-platform denominator;
ClickHouse per-table codec statistics were not collected before this run's verified
teardown. Future lifecycle snapshots now collect them separately. Physical-device
latency/queue depth were unavailable. This is one bounded correctness/recovery
trial, not a sustained throughput or cross-platform performance ranking.

## Setup failures and operational limits

Before any corpus was sent, a copied Compose subnet ACL (`172.30.91.0/24`) rejected
kind Pods. ClickHouse reported generic authentication error **516** although the
password was correct. The final configuration permits the owned kind pod subnet
`10.244.0.0/16`; authenticated collector startup/control then passed. A healthy
`/ping` endpoint alone had not established client access.

The app must initialize native metadata before the OpAMP collector's final readiness
check. Bootstrap waits for the app, logs in/registers once, verifies metadata APIs,
then waits for the collector and checks denied/accepted empty ingress requests.
Helm therefore installs without waiting on that metadata-dependent collector first.
A startup probe permits bounded initialization; `Recreate` prevents two collector
processes from opening the same queue PVC during reapply. During pre-input setup,
Helm 4 server-side apply also rejected a change from RollingUpdate to Recreate while
an old defaulted `rollingUpdate` field remained. Clearing that field on the owned,
unseeded Deployment repaired that setup; fresh manifests start with Recreate.
The corrected metadata-first path also passed from a fresh cluster without manual
repairs. Selected pre-input configuration/Helm evidence remains in ignored
`results/setup-failures/`; the first attempt's complete collector log was not captured.

Disk guards stopped setup before input below the **8 GiB** reserve. Only authorized
unused build cache and unused, publicly retrievable repository image caches were
removed; no containers, volumes, failed evidence or Doris images were removed.
Separate input-hash/image-ID build receipts prevent unnecessary rebuilds on retry.
Install logs now retain a separate attempt directory rather than overwriting failures.

The tested fault retains storage. Permanent disk/node loss, replicas/quorum,
partitions, upgrades, independent restore, saturation and soaks remain unrun.
App/metadata/collector access is lab-only with static credentials; this does not
establish production security or independent-host HA. Original failed native
[Compose collector results](../../docker-compose/deploy/clickstack/) remain separate.

Upstream: [official Helm chart](https://github.com/ClickHouse/ClickStack-helm-charts),
[native ClickStack 2.47.0 source](https://github.com/ClickHouse/ClickStack/tree/%40hyperdx/app%402.47.0).

The [fresh-cluster control](reports/711ea148f5ab4bc5a243e5ece2d5738a.json)
records the corrected bootstrap. Native SQL readback independently checks stored
values; this does not qualify every dashboard query or product feature.

## Native bootstrap controller

`make up` retains its existing ownership/context preflight, then runs the
source-bound Rust bootstrap in `report-tool/src/bootstrap.rs`. Its small Python
launcher rejects stale tooling and credential plugins before any native API
request. Rust owns rollout/Pod selection, registration or retained login, metadata
API checks, collector polling and denied/accepted empty ingress probes. It uses
only fixed lab credentials and internal endpoints; these probes do not establish
workload correctness or deployment HA.

Each new attempt keeps the original nine response/status filenames plus private
command stdout/stderr, compiled source/adapter and private kubeconfig
hashes and an explicit failure receipt when bootstrap fails. Every command uses
the explicit `kind-clickstack-incident` context and `incident-lab` namespace.
The temporary bound kubeconfig copy is removed on success/failure, while the
original private lab configuration remains intact. Discovery caches stay in the
owned attempt via an explicit `--cache-dir`. Calls have process-group deadlines (190 seconds for rollout, 20 seconds otherwise)
and 4 MiB command output limits. The embedded fetch reader cancels a response
stream once its byte count exceeds 1 MiB, before decoding/accumulating that chunk;
empty and split UTF-8 responses retain the native text semantics. An optional host
Node mock-stream control exercises that exact script without network access.
Collector readiness has a 90 second polling budget, with
an in-flight call allowed to finish within its own bound. Signals fence an active
command before the controller exits. Old attempt directories remain unchanged.

Offline replay uses four genuine archived attempts: three completed registrations/
logins reproduce all nine saved objects, and one incomplete attempt reproduces
its six saved objects. Its missing collector response is simulated as unavailable
for replay; that does not establish the original interruption's cause. Pod discovery
and clock inputs are synthetic because those raw observations were not retained.
The 40 selected raw/setup/report hashes remain unchanged. `make check` includes
fake kubectl, missing/stale helper, foreign owner, credential-plugin, malformed
response, partial bootstrap, deadline and changed-config controls. No fresh live
bootstrap was run for this migration; the historical results above retain their
original scope and source attribution.

# Grafana incident workload on Kubernetes

Executed at **level 3**: native Kubernetes deployment, small control, one live
collector crash and one read-only reconciliation. **The first post-crash trace
visibility cut failed.** A later full readback found every ACK without replay;
the original failure remains failed. This is not full HA qualification.

## Quick start

Requires local Docker Desktop, kind 0.33.0, kubectl (with Kustomize), Python 3.13
and Rust 1.98+ with Cargo for live evidence validation and saved case reports.

1. `make kind-up` — build local workload and create owned kind cluster/context.
2. `make up` — install the pinned deployment and seed a small control once.
3. `make test` — recheck preserved acknowledged values without reseeding.
4. `make down` — reconcile histories, uninstall only this deployment.
5. `make kind-down` — delete the owned cluster/private context after verification.

Cluster/context: `grafana-incident` / `kind-grafana-incident`. Private kubeconfig:
`results/kubeconfig`; every kubectl/Helm call specifies that context explicitly.
Other examples never share this cluster or its state. Run heavyweight labs serially.

`make failover` runs a bounded live million-record workload and one retained-
storage container recovery; `make test-production` includes the control before/
after. Published evidence is below. Failed data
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

## Architecture and files

Each native role has its own StatefulSet and PVC: [Prometheus](deploy/prometheus/),
[Loki](deploy/loki/), [Tempo](deploy/tempo/), [Grafana](deploy/grafana/) and the
[persistent collector](deploy/grafana-collector/). [Kustomize](deploy/kustomization.yaml)
creates ClusterIP services and versioned ConfigMaps; configuration changes alter
Pod templates. [lab.json](deploy/lab.json) pins image digests, owned identities and
resource budgets. These native StatefulSets preserve the tested Compose settings;
they do not exercise the products' separate operators or distributed Helm shapes.

Versions: **Grafana 13.3.2, Prometheus 3.16.0, Loki 3.7.11, Tempo 3.1.1,
OpenTelemetry Collector 0.166.0**, kind 0.33.0 / Kubernetes 1.37.0, ARM64.
The Docker VM exposes 11 CPUs / 24.4 GiB RAM. Backend limits total **8 CPUs /
12 GiB**; live producer/reader and independent oracle Jobs have separate limits.
All data is local. No cloud endpoint, AWS credential, MinIO or hosted export is used.
The collector uses fsynced file-backed queues without a volatile pre-export batch.
Loki's two historical-query bounds are explicitly 168 hours; Tempo uses native
local WAL/blocks under `/var/tempo`. Grafana verifies its three datasource UIDs.

## Measured outcomes

| Check | Metrics | Logs | Spans | Outcome |
|---|---:|---:|---:|---|
| Small control | 10,000 | 10,000 | 300 | All ACKs independently present |
| Crash workload attempted | 1,000,000 | 1,000,000 | 30,000 | Collector SIGKILL, exit 137 |
| Acknowledged records | 995,000 | 995,000 | 29,850 | Other attempts remain ambiguous |
| First post-crash readback present | 995,000 | 995,000 | 25,440 | **4,410 acknowledged spans unreadable** |
| Later read-only readback present | 995,000 | 995,000 | 29,850 | All ACKs found, no replay or duplicate returned copies |

The collector became natively ready in **2.507 s**, with the same Pod UID and
unchanged PVC/PV bindings. This is not full query recovery. The second full audit
completed **203.563 s after the first audit completed**; it establishes a later
successful visibility cut, not the exact moment visibility recovered. Ambiguous
**5,000 metrics / 5,000 logs / 150 spans** remained absent at both cuts. No duplicate
or unexpected logical IDs were returned. Retained-state `make up` and the older
control passed separately. See the [control report](reports/824abdc924454d21b592996669bf204d.json)
and [failed-first / successful-later cuts](reports/757bad44dcbc4be6b90881e12e47b260.json).

Sampled namespace actors consumed **260.675 CPU core-s**, with maximum aggregate
sampled memory **4,971,495,424 B**. Same-container device-counter deltas recorded
**12,873,728 B read / 162 read I/Os**, **2,284,310,528 B written / 43,548 write I/Os**.
Persistent volume allocation was **11,714,560 B before / 162,619,392 B after**.
The post-failure storage scan was read-only and occurred after the original failed
cut. Sampling excludes gaps before/after samples and exited-container gaps; device
counters are not physical-media totals or a measured amplification ratio.

HTTP admission p50 / p99 was **1.560 / 3.927 ms** for metric batches,
**2.689 / 6.108 ms** for logs and **0.985 / 3.745 ms** for traces. A batch has 1,000
metric points, 1,000 logs or 30 spans. These include fault-phase attempts and do
not measure individual-record or durable query-visibility latency. Maximum request
times were **891 / 1,008 / 904 ms**. Raw-to-gzip payload ratios were
**23.050× / 17.025× / 5.122×**. Native combined-codec ratio and physical I/O latency
were unavailable. Old/recent query timings and outcomes are separate in the report.
These are correctness/recovery diagnostics, not a repeated throughput comparison.

## Failures, recovery and remaining limits

The failed first cut resembles the earlier Compose trace-visibility symptom; a
shared cause is **not isolated**. All ACKs later reconciled, so this run does not
establish irreversible loss. Do not infer application query readiness from collector
health or a successful OTLP response. No configuration or data reset was used to
make the later audit pass. The first verdict and complete raw histories remain
unchanged. Curated reports retain numeric missing counts and bounded ID samples;
complete ID lists remain under ignored `results/` with report/history hashes.

`make reconcile` adds a read-only cut without changing the original verdict.
`make test`/destructive teardown continue to reject a failed original case. The
current lab is stopped with `make preserve-stop`, retaining its node, PVCs and
private kubeconfig. **Do not force `down` or `kind-down` to erase failed evidence.**
The five-command quick start is the small-control lifecycle; a deliberately failed
fault case must be preserved separately. Destructive cleanup after this fault and
clean recreation of this retained lab were intentionally not run.

Before input, the disk guard stopped setup below 8 GiB free. Authorized unused
build-cache cleanup reclaimed **5.236 GB**; containers, tagged images (including
Doris) and all volumes were preserved. Docker Hub native imports also required
canonical `docker.io/` names for the original index digests; the importer and its
regression tests now cover this. Those were harness/setup failures before seeding,
not evidence of Grafana data corruption.

This single-host, local-PVC deployment does not qualify distributed HA, node/disk
loss, quorum, upgrades, scaling, independent restore, pressure or long soaks.
Original Loki history and the filtered/unfiltered Tempo reproducer are separate
investigations; this bounded test does not resolve them.

Upstream: [Tempo configuration](https://grafana.com/docs/tempo/latest/configuration/),
[Loki configuration](https://grafana.com/docs/loki/latest/configure/),
[collector persistent queues](https://opentelemetry.io/docs/collector/resiliency/).

The checked-in [contract](deploy/contract.json) records this bounded protocol/failure
scope. Old/recent probes describe data age, not controlled cold/warm cache trials.

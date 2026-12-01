# GreptimeDB: official Kubernetes operator and recovery

Three datanodes own three regions per workload table. Three Kafka-compatible WAL
brokers and replicated S3 retain durable data independently of those datanodes.
This lab exercises the official operator, region movement, rolling resource
changes and failure/recovery while a separately journaled SQL producer runs.

## Quick start

Prerequisites: Docker, Make, Python 3, Rust 1.98+ with Cargo, kind, kubectl and Helm
(`nix develop`).
Allow 20 GiB Docker RAM and 10 GiB free disk for this example alone. Versions are
pinned; all database/workload images used here run natively on ARM64.

1. `make kind-up` — build the client, start owned durable dependencies and create the private kind cluster.
2. `make up` — install the operator/cluster, create the client pod and load the corpus.
3. `make test` — verify every metric value/timestamp and log body/timestamp in both systems, plus recovery histories.
4. `make down` — delete workload tables/pipeline, Helm releases and the example namespace.
5. `make kind-down` — delete the owned kind cluster/context/config and support services, volumes and local images.

The cluster is `greptime-operator`, its explicit context is
`kind-greptime-operator`, and its private kubeconfig is `results/kubeconfig`.
The Makefile exports that file before kind creation and passes it explicitly
with the context to kubectl and Helm. Helm keeps its local state under
`results/helm`. The offline Make check verifies those command arguments even
with conflicting command-line overrides.

`make check-controls` checks the Rust write-journal gates on the host. The
recovery tests use them to count live acknowledged batches, check the WAL
quorum-loss grace window and reconcile final counts with independent readback.
Replay matched 94 progress windows and 25 operation reports covering 8,442
acknowledged batches. All 97 selected input hashes, including three failed
records, stayed unchanged. Archived injection clocks were reconstructed from
recorded ACK times and delays. The new controller records the operation and WAL
stop clocks directly. No fresh kind fault ran for this port.

## Topology and resources

| Component | Version / configuration | Per-container limits |
|---|---|---|
| kind | 1 control plane + 3 workers, Kubernetes v1.34.0 | Shared Docker VM; no independent host failures |
| Official operator | 1.3.0; cluster chart 1.3.3 | 500m CPU / 256 MiB |
| GreptimeDB | 1.3.1; 3 Metasrv, 3 datanodes, 2 frontends | Metasrv 1 CPU / 512 MiB; datanode 1 CPU / 1 GiB; frontend 1 CPU / 768 MiB |
| Durable remote WAL | Redpanda 26.2.3; 3 brokers, RF=3, 12 WAL topics; write cache disabled | See support Compose config |
| Metadata | etcd 3.6.16; 3 members | See support Compose config |
| Object storage | Garage 2.5.0; 9 peers, 3 logical zones, RF=3, fsync | See support Compose config |
| Metrics baseline | VictoriaMetrics 1.156.0; 3 vmstorage + vminsert/vmselect | See support Compose config |
| Logs baseline | VictoriaLogs 1.54.0; single instance | See support Compose config |
| Workload pod | Go client, official Prometheus protobuf/Snappy libraries | 2 CPUs / 2 GiB |

Durable dependencies and Victoria baselines run in the **owned** Compose project
`greptime-kind-support`. Generated Services/EndpointSlices bridge its label-verified
Docker addresses into Kubernetes. Only GreptimeDB and its operator are deployed
through the official Kubernetes operator. This is not a test of an etcd, Redpanda
or S3 Kubernetes operator. Aggregate service CPU limits oversubscribe the shared
11-CPU VM; the baseline stacks have different durability and dependency costs.

`SERIES=10000 POINTS=100 LOGS=1000000` gives **1,000,000 metric samples and
1,000,000 logs per backend**. The deterministic historical backfill uses real event
timestamps; every value/body is read back. Metrics use three host ranges, logs three tenant ranges, and recovery rows
three customer ranges as native GreptimeDB regions. A datanode is a region owner, not one of three hot replicas;
WAL and object-storage replication provide distinct durable copies.

## Independent operational tests

Run after `make up`; `make test-production` runs the implemented cases serially.
Each case uses a new journal name and preserves previous acknowledged histories.
The fault targets build the Rust observation reducer into this example's own
ignored `.build/` from the tracked source link. The offline replay matched all
19 saved Kubernetes phase summaries. Run `make check-observation-report` for
its interval and correctness controls. `make check-controls` also builds and tests
the Rust operator-readiness guard used by `runtime.py`. The guard compares the
actual `greptime/greptimedb` Pod image/resources/annotations, all three workload controllers, rollout
counts/revisions and CR ready counts. Collection, polling, native region checks
and baseline visibility queries remain in the Python controller. A stale CR
`observedGeneration` alone remains permitted for operator 1.3.0; observed child
state must still match the desired fields.

Readiness validation currently uses independently frozen **synthetic** API
objects matching this example's pinned values. Missing or duplicate workload
controllers, wrong controller kinds, missing StatefulSet revisions, extra total
replicas, duplicate Pods and contradictory Ready conditions now fail closed.
Meta/frontend must be Deployments and datanodes a StatefulSet, matching the PDB
selectors in `scripts/resilience.py`; only the datanode fixture uses revisions.
The image guard accepts the configured repository with an optional `docker.io/`
prefix, not a foreign repository sharing the version tag.

The retained `controller-precheck-generation-failure.json` contains a real CR;
OOM and partition results retain image and Deployment Pod-name fragments. They
corroborate the fixture schema, but no complete matching historical
CR/Pod/controller tuple is retained, so historical live readiness replay remains
unavailable; fresh live validation of this guard is pending. The existing saved phase summaries
and their failed outcomes remain unchanged. `make lint-observation-report` checks
formatting and all-target Clippy without a cluster.

The run needs aligned host and Pod clocks
to assign completions and rates to the recorded phases.

| Command | Injection and recovery |
|---|---|
| `make scale-out` / `make scale-in` | CR changes 3 → 5 → 3 datanodes; native `ADMIN migrate_region` places regions on added nodes and drains **all** regions before removal. |
| `make scale-up` / `make scale-down` | CR rolls datanode limits from 1 CPU / 1 GiB to 1.5 CPUs / 1.5 GiB, then back; verify actual running resources. |
| `make rolling-restart` | Change the datanode template annotation through the CR; require all three replacement Pod UIDs and native convergence. Same-version maintenance, not an upgrade test. |
| `make failover` | Delete the owning datanode pod; verify the old runtime container exited, a new UID is Ready and subsequent writes succeed. |
| `make disk-failure` | Scale to two datanodes, fence the stopped member, delete its exact owned local PVC, wait for native region failover, restore three and move existing data onto the new empty cache. Remote WAL/S3 remain intact. |
| `make chaos-node` | Stop the owned third kind worker, observe Node NotReady and acknowledged writes while unavailable, then restart its retained container and verify all data. The client remains on another worker. |
| `make chaos-operator` | Scale the operator deployment to zero; submit a frontend template change through the CR. Require continued data-plane writes and no reconciliation until the operator returns; then require the pending rollout. |
| `make chaos-wal-quorum` | Stop two of three WAL brokers for 30 seconds. After a 10-second allowance for pre-fault completions, require no new write acknowledgements. Restore brokers, wait for native WAL health, then require new writes and full reconciliation. |

The scale controller matches native peer registrations to Ready Pod addresses
and uses Pod ordinals to identify the two members to drain. The Rust verifier
checks each region's owner before scale-in and again after convergence. The SQL
CLI preserves the unsigned region IDs in [REGION_PEERS](https://docs.greptime.com/reference/sql/information-schema/region-peers/).
Offline replay reproduced the two recorded moves and all 12 placements after
scale-in. The replay used saved peer IDs. A fresh kind scale cycle remains unrun.

`make test-resilience` independently runs these additional cases and full verification;
`test-production` includes it after the existing ten cases. Upgrade is a separate
fresh-old-version workflow, so ordinary tests never downgrade populated storage.

| Command | Injection and recovery |
|---|---|
| `make drain` | Normal eviction of one owned worker with workload witness elsewhere. Datanode/Metasrv/frontend PDBs retain minima 2/2/1; require actual rejection of an unsafe second datanode eviction, uncordon and verify native recovery. Local-PV data cannot reschedule while its worker is cordoned. |
| `make chaos-network` | Discover a real region owner and drop its peer TCP traffic (Metasrv 3002 / datanode 4001) using an owned worker chain for 60 seconds. Require nonzero DROP counters, heal and verify native regions/data. WAL/S3 and HTTP health are not isolated. |
| `make chaos-oom` | Roll datanodes to 32 MiB request / 64 MiB limit, require native OOMKilled, restore original CR limits, then recreate only proven OOM victims if StatefulSet rollback retains an unready bad-revision Pod. PVCs remain intact. |
| `make chaos-cpu` | Roll to 100m CPU, run bounded high-cardinality analytical queries alongside live writers/readers, prove effective cgroup `cpu.max` and increased throttling, restore resources and verify full data. |

For a pinned forward patch upgrade, start a fresh lifecycle with
`make kind-up DB_VERSION=v1.3.0`, `make up DB_VERSION=v1.3.0`, then `make upgrade`.
This changes `spec.base.main.image` to v1.3.1 through the operator, waits for all
3 metadata + 3 data + 2 frontend Pods at the new image and reconciles original data.
Do not run this after upgrading: it refuses a no-op. `make up DB_VERSION=v1.3.0`
also rejects an existing v1.3.1 fixture before Helm; rollback/downgrade is unqualified.

Every producer logs fsynced attempts/ACKs outside database PVCs, uses unique IDs,
and keeps ambiguous batches separate. At least three new batches must be
acknowledged after recovery before stopping it. Full readback reconciles all
historical journals, including earlier experiments; reads from a survivor alone
do not count as recovery. The fault workload sleeps 100 ms between 100-row batches;
its offered rate is deliberately bounded and is not a capacity benchmark.

## Failures found and recovery

The fresh fixture passed bootstrap, full baseline readback, benchmarks and
horizontal scale-out/in. Vertical scale-up then failed full readback. The old
message `missing 666600` identified the **first missing sample index**, not a
missing count. Subsequent queries through both frontends found **996,600 / 1,000,000
samples**: hosts `h006666` through `h006699` were absent (3,400 samples). Logs
remained complete. Ready pods and ALIVE region metadata did not detect this loss.

The affected region's restart log replayed 330,000 rows; its prior in-memory
sequence represented 333,400. Kafka topic `kind_telemetry_wal_4` had that region's
136,082-byte application entry at **offset zero**. The pinned opener replays from
`flushed_entry_id + 1`; the empty manifest starts at zero. Source topic preparation
normally reserves offset zero with a no-op. The metadata leader logged `Failed to notify listener: WalProvider` after its
three-second partition-client deadline expired with `LeaderNotAvailable` during
topic preparation. It then continued serving requests without a successful topic
pool activation. The new [minimal WAL bootstrap reproducer](../wal-bootstrap-reproducer/)
is independently executed: the unsafe fixture loses 100/100 ACK rows after SIGKILL,
while a separately initialized healthy control retains 100/100. It isolates missing-topic
bootstrap ordering, rather than claiming the original LeaderNotAvailable trigger
is identical.

Bootstrap now precreates the 12 owned topics and waits for broker health before
Helm installation, gives metadata WAL connections a 30-second timeout, and rejects
ingestion unless every topic has the native no-op at offset zero. `make up` builds
and runs the Rust guard in `scripts/wal-bootstrap/`. It verifies the local broker's
Compose labels, then addresses that broker by its immutable Docker ID. Complete
checks publish `results/wal-bootstrap-check.json` before returning the verdict.
Previous receipts retain their original bytes under dated names.

`make check-wal-bootstrap` runs offline fixture checks. To reproduce a saved
verdict, run `make replay-wal-bootstrap WAL_CHECK=results/wal-bootstrap-check.json`.
The Rust replay matched all **three retained checks** across **36 offset-zero
records**, accepting the two healthy runs and rejecting the failed initialization.
A fresh deployment with the Rust guard remains unrun. Existing unsafe entries
still require separate recovery, and the upstream listener behavior is unchanged.

`python3 scripts/repair_boundary_batch.py` explicitly replayed only the 34 absent hosts
from the external deterministic fixture, without dropping tables or resetting
storage. It refuses a different fixture/count, a populated target range or a
previous repair attempt. Its fsynced report is separate from the original failed
case. Full readback then passed all four million baseline records plus **29,400
historical ACK rows across three journals**. This is manual application repair,
not proof of automatic recovery or survival of those original 3,400 ACKed samples.
Do not run this fixture-specific repair automatically in production tests.

The worker restart also exposed a dual-network kind gotcha: its entrypoint
rediscovered the secondary Docker address and rewrote kubelet's `--node-ip`.
The worker became Ready with the wrong InternalIP; two database members could not
reconnect. `python3 scripts/pin_node_ips.py greptime-operator-worker3` restored its kind
address and restarted kubelet, with volumes retained. That case is **manually
recovered**, not an automatic node-recovery pass. The next clean setup connects
the support network with Docker `--gw-priority -1`, retaining kind as the primary
network. An earlier fresh worker restart retained the correct kind InternalIP,
but the later expanded suite reproduced the wrong-address failure despite
`--gw-priority -1`. Gateway priority controls routes, not which hostname DNS answer
kind chooses during restart. The pinned kind entrypoint reads `getent ahostsv4`
and rewrites `kubeadm-flags.env`; either bridge address can be returned first.

Setup now installs an explicit final `--node-ip` in the supported
`/etc/default/kubelet` extra-argument file, preserving the runtime-cgroup argument.
The entrypoint does not rewrite this file. `pin_node_ips.py` validates exact kind
ownership/address, checks effective process arguments and preserves a dated report.
This is an explicit lab networking workaround, not database-native recovery. The
failed worker attempt remains failed; its repair retained all database volumes.

The recovery controllers now wait for full baseline counts through both
frontends while readers/writers remain live, then perform complete body/value
reconciliation. A clean recreated fixture passed every implemented case without
manual data repair. Its WAL initialization guard accepted all 12 native no-ops.
The guard separately rejected the earlier unsafe fixture.

Operator 1.3.0 updates CR `observedGeneration` only when its phase changes. A fast
scale-in left that field stale despite converged children. The first resize
precheck was interrupted without injection; both actual resize directions were
then run explicitly. Readiness now checks desired counts/resources/annotations,
child-controller generations/rollouts, native regions and complete frontend
visibility. A resize already at its target limits is rejected as a no-op.

Original failed/manual-recovery evidence is preserved in
`results/archive-20261116T000220.294680/`, including the affected original WAL
entry, metadata startup error and explicit application-repair journal.

## Expanded qualification: November 16 follow-up

A fresh fixture initialized on **v1.3.0** was upgraded to **v1.3.1** while live
writers/readers continued. All ten existing production cases and four additional
resilience cases ultimately passed, plus the separate patch upgrade: **15 distinct
cases**. The aggregate stopped at the node-address failure described above; after
retained-state repair, its node/operator/WAL targets and the four resilience cases
were resumed individually. This is not a claim that the original aggregate exited
successfully. No data reset concealed the failed upgrade/CPU/node attempts.

Latest additional-case runs on the same stated 11-CPU / 24.42 GiB ARM64 VM:

| Case | Transition + full verification s | ACK rows | Ambiguous write requests | Read errors |
|---|---:|---:|---:|---:|
| Forward database patch upgrade | 77.549 | 43,100 | 2 | 6 |
| Worker drain and unsafe second-eviction rejection | 27.626 | 13,800 | 0 | 0 |
| Real peer partition, 60-second hold | 77.167 | 59,700 | 0 | 2 |
| Bounded OOM and explicit retained-PVC recovery | 28.783 | 15,000 | 0 | 0 |
| 100m CPU limit with two analytical readers | 88.855 | 40,000 | 2 | 11 |

The partition recorded **51 dropped packets** across its two rules. The CPU test
completed **43/43** validated high-cardinality queries and measured **65 and 300**
additional throttled periods on two active datanodes, with stable container IDs and
native `cpu.max=10000 100000`. All three limits were restored afterward. OOM was
proven by native `OOMKilled`; rollback explicitly recreated the stuck bad-revision
Pod after restoring its CR resources. These are bounded fault experiments, not
capacity benchmarks. Phase reports retain separate successes, errors and latency
percentiles; the independent watcher observes immutable known metric values.

Final verification read **all four million baseline records** and reconciled
**627,200 ACK rows across 23 journals**: **0 missing ACKs, 0 wrong values and 0
unexpected/duplicate rows**. The journals include four failed attempts and repeated
resilience runs; neither counts as additional distinct passing cases. The corrected
worker restart retained its kind IP and data without a post-fault manual repair.
The downgrade guard accepted existing v1.3.1 and rejected v1.3.0 before Helm.

Recovered-state benchmark: one warmup, **20 validated requests per query/backend**,
**120/120 successful requests**, p99 is the largest sample. Original resource limits
were restored. This is a single shared-host run, not saturation or an equal-budget
capacity ranking.

| PromQL | Greptime p50 / p99 ms | VictoriaMetrics p50 / p99 ms |
|---|---:|---:|
| `sum(fleet_load)` | 45.034 / 50.533 | 26.346 / 35.942 |
| `sum by (tenant) (fleet_load)` | 50.105 / 57.951 | 26.862 / 38.763 |
| `max_over_time(fleet_load[60s])` | 112.405 / 119.480 | 47.563 / 49.002 |

Raw native/controller/reader reports and original failures remain in ignored
`results/`. The earlier qualification below is retained as dated history.

## Measured results

2026-11-16, Apple M4 Pro, shared aarch64 Docker VM, 11 CPUs / 24.42 GiB.
The final fixture verified 1,000,000 metric samples and 1,000,000 logs per backend
(all four million records), with zero missing, duplicate or wrong values.
Budgets are listed above; unrelated host workloads were not isolated. Resize tests
change datanodes to 1.5 CPUs / 1.5 GiB and restore 1 CPU / 1 GiB before benchmarking.

Ingestion rates use **active API-request time**, excluding generation, encoding
and witness fsync. They measure bounded synthetic backfill admission, not sustained
capacity or equivalent durable-commit latency. All 2,200 requests succeeded.

| Backend / signal | Records | API-active records/s | Batch p50 / p99 ms |
|---|---:|---:|---:|
| greptime/logs | 1,000,000 | 286,734 | 3.373 / 6.045 |
| greptime/metrics | 1,000,000 | 902,867 | 10.748 / 17.500 |
| victoria/logs | 1,000,000 | 527,035 | 0.838 / 20.791 |
| victoria/metrics | 1,000,000 | 5,334,672 | 0.644 / 13.279 |

One warmup precedes 20 measured serial queries per backend. Every returned vector
is checked against an independent oracle; p99 is the maximum of this small sample.

| PromQL | Greptime p50 / p99 ms | VictoriaMetrics p50 / p99 ms |
|---|---:|---:|
| `sum(fleet_load)` | 55.666 / 58.905 | 26.306 / 32.445 |
| `sum by (tenant) (fleet_load)` | 61.776 / 67.250 | 27.592 / 33.149 |
| `max_over_time(fleet_load[60s])` | 152.601 / 169.400 | 49.816 / 51.954 |

| Case | Native transition/recovery s | ACK rows | Ambiguous write requests | Read errors | Missing/wrong known reads |
|---|---:|---:|---:|---:|---:|
| scale-out | 13.271 | 15,600 | 0 | 0 | 0 |
| scale-in | 3.779 | 6,700 | 0 | 0 | 0 |
| scale-up | 22.393 | 14,100 | 1 | 4 | 0 |
| scale-down | 22.314 | 14,200 | 1 | 3 | 0 |
| rolling | 22.432 | 14,200 | 1 | 5 | 0 |
| process | 6.365 | 9,200 | 0 | 3 | 0 |
| disk | 41.166 | 32,100 | 1 | 13 | 0 |
| node | 108.746 | 42,000 | 8 | 52 | 0 |
| operator | 43.313 | 40,900 | 1 | 0 | 0 |
| wal-quorum | 48.756 | 14,600 | 3 | 0 | 0 |

These include deliberate 30-second holds where configured, native catch-up and
polling; they are not exact election timestamps or capacity benchmarks. Native
WAL minority loss produced **zero ACKs after the ten-second grace window**.
Readers sample immutable known baseline values, not newly written row freshness.
Raw phase reports separate successful/failed read and write latencies.

Full reconciliation retained **207,000 ACK rows across 11 journals**, with zero
missing ACKs, wrong values or unexpected/duplicate rows. Of these, 3,400 rows came
from the initial no-op scale-down attempt; that attempt is not a qualifying resize.
The table uses the subsequent actual downsize. An additional 67 attempted but
unacknowledged rows were present; failed responses do not imply absent writes.
`fresh-matrix-validation.json` records all ten completed case reports and no manual
data repair. The final benchmark and full five-command teardown passed. No owned kind nodes,
support containers/volumes, generated identities or private kubeconfig remained.

## Gotchas and remaining coverage

- Native `cluster_info` retains drained historical peers. Scaling intersects native
  RPC addresses with currently Ready datanode pod IPs instead of counting old rows.
- Set `meta.enableRegionFailover: true` as well as the database's native failover
  configuration. The operator uses the CR field to manage maintenance during
  datanode rolling updates; a database-only setting misses that operator path.
- An early pod-crash attempt stopped the producer after pod readiness, before a
  post-recovery write succeeded. That attempt is retained but does not establish
  live write recovery; corrected runs require fresh acknowledgements.
- Local-PVC replacement is **cache loss**, not loss of all durable S3/WAL copies,
  a Linux EIO injection or a physical disk/power failure. Worker restart retains
  local storage. All logical zones share one physical machine.
- The first two-broker crash/restart attempt failed automatic recovery. Docker
  reassigned broker addresses; stale bridge endpoints and wrong-target-node RPC
  replies were observed. Recovery required `python3 scripts/config.py endpoints` using the
  private kubeconfig and restarting the retained `greptime-kind-support-wal0-1`
  broker, then native health and full readback. No volumes/data were reset. The
  test now refreshes endpoints and clears the survivor peer connections when its
  recorded broker addresses change. This is a lab discovery/configuration limit,
  not evidence of a Redpanda data-loss bug. Direct Python controllers also select
  the private kubeconfig, independent of shell defaults.
- The WAL-quorum case intentionally makes writes unavailable; that is the expected
  durability boundary, not an availability pass for a minority.
- Operator 1.3.0 derives `spec.version` from `spec.base.main.image` during
  defaulting. Changing only version was overwritten and correctly failed the test;
  no database Pod upgraded in that attempt. The corrected forward upgrade changes
  the image too. All its existing ACK data is retained in subsequent checks.
- Normal drain proved the unsafe second datanode eviction was rejected. An empty
  replacement remains pinned to its local PVC's node until uncordon; adding a Pod
  elsewhere does not migrate the underlying local disk.
- The OOM experiment required recreating the proven bad-revision Pod after restoring
  its CR memory limits: StatefulSet rollback alone can wait on an unready Pod.
  This intervention is explicit in its report; it is not automatic OOM recovery.
- The first CPU probe assumed a `/kubepods.slice` hierarchy, while this kind image
  nests it under `/kubelet.slice`. The probe now validates the actual Pod UID and
  container ID. A second light-load run applied 100m but produced no additional
  throttling and remains failed; the pressure workload adds bounded real queries.
- Not run here: permanent worker loss/local-PV rescheduling, operator crash during
  maintenance, invalid CR admission, operator/CRD upgrades, backup restore,
  disk-full pressure, multi-host power failure and sustained saturation/soak tests. These remain production-test
  gaps, not unsupported features or passing claims.
- Pipeline deletion uses explicit versions and the pinned server's exact absence
  response. Full VictoriaLogs readback uses bounded event-time windows to avoid
  an implicit million-row sort exceeding its query-memory cap.
- Plaintext endpoints and committed local-only lab credentials are not a production
  security configuration. No authentication/TLS qualification is claimed.

## Sources

- [Official operator configuration](https://docs.greptime.com/user-guide/deployments-administration/deploy-on-kubernetes/common-helm-chart-configurations/).
- [Pinned operator API](https://github.com/GreptimeTeam/greptimedb-operator/blob/v1.3.0/apis/v1alpha1/greptimedbcluster_types.go).
- [Pinned image-to-version defaulting](https://github.com/GreptimeTeam/greptimedb-operator/blob/v1.3.0/apis/v1alpha1/defaulting.go).
- [Pinned controller phase/generation updates](https://github.com/GreptimeTeam/greptimedb-operator/blob/v1.3.0/controllers/greptimedbcluster/controller.go).
- [Docker gateway priorities](https://docs.docker.com/engine/network/#connecting-to-multiple-networks).
- [Pinned datanode reconciliation and maintenance](https://github.com/GreptimeTeam/greptimedb-operator/blob/v1.3.0/controllers/greptimedbcluster/deployers/datanode.go).
- [Pinned WAL replay opener](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/mito2/src/region/opener.rs), [topic initialization](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/common/meta/src/wal_provider/topic_creator.rs) and [Kafka offset mapping](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/log-store/src/kafka/log_store.rs).
- [Pinned database configuration](https://github.com/GreptimeTeam/greptimedb/tree/v1.3.1/config).

## Source and build

`telemetry-workload/` is a tracked symlink to this system’s workload source.
`make kind-up` runs `make prepare-rust` to materialize regular files in the
ignored `.build/telemetry-workload/` context. The Rust tool hard-links files when
supported and copies them otherwise. The Go application runs as this example's
Compose service or Kubernetes workload Pod. Its lifecycle needs only tracked
source and example-owned state. The native and legacy preparers produced the
same nine files with matching modes and hashes, and both support image builds
resolved that context in Compose configuration. No cluster was started for
this build-context check.

After `make down` and `make kind-down`, the next `make kind-up` uses the Rust
lifecycle archiver before provisioning. It requires a cleanup receipt and checks
for the named kind cluster and its support Compose containers and volumes. If
`config/generated/` still exists, it moves into the results archive as
`support-generated-config/`. Keep these directories on the same filesystem.
Run lifecycle commands serially. Resume after interrupting the archiver with
`make archive-lifecycle-rust` under the same kind cluster name, support Compose
project and Docker daemon. Reseeding on retained
infrastructure still uses the Go workload's file-by-file rotation.

On copies of the preserved results with simulated Docker and kind listings, the
Rust and Python archive commands matched all 214 archive paths and file
checksums, including a generated support-config fixture. The migration was
qualified offline.

Kubelet override reference: [kubeadm kubelet integration](https://kubernetes.io/docs/setup/production-environment/tools/kubeadm/kubelet-integration/).

## Future work / TODO

Deferred checks for supported configurations; these are **not executed coverage**.
Keep recorded passes, failures and limitations above. Performance work requires
a separately selected depth; this list does not restart paused experiments.

- [ ] Test permanent worker loss/local-PV rescheduling and operator crash during active maintenance.
- [ ] Exercise invalid CR admission and supported operator/CRD upgrades; retain the completed database upgrade/drain/partition/pressure results as separate evidence.
- [ ] Qualify bounded disk-full pressure and independent backup/restore with historical acknowledged-row reconciliation.
- [ ] Use this deployment in the planned GreptimeDB versus Victoria comparison only with equivalent topology, durability and complete-stack resource accounting.

## File organization

- [`scripts/`](scripts/): lifecycle, fault and report controllers.
- [`config/`](config/): contracts and configuration.
- [`context-preparer/`](context-preparer/): tracked link to the Rust context
  preparer and archive controller, built into this example's ignored `.build/`.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.

## Native disruption-evidence guards

Rust checks drain placement, PDB refusal, partition counters, OOM identity, CPU
throttling and the upgrade roster. Drain requires the full three-datanode,
three-metapod and two-frontend topology plus the workload witness. CPU admission
matches the exact Pod UID and container ID in systemd cgroup v2. Other layouts
remain unqualified. Python collects facts and runs the operations.

OOM admission requires a replacement Pod UID, the injected limits and an OOM
record for the resource-bound `datanode` container. Rollback deletes the admitted
UID and waits for it to disappear. A replacement conflict or timeout fails the
case. The request, outcome and Pod snapshots remain in the case evidence.
[Kubernetes 1.34 DeleteOptions](https://kubernetes.io/docs/reference/generated/kubernetes-api/v1.34/#deleteoptions-v1-meta).

`make check-disruption-state` runs **13 offline controls**. Replay matched
**48 checks across nine retained cases** and preserved all **537 file hashes**.
The original zero-throttling failure still rejects, and the missing-cgroup and
incomplete-upgrade failures remain recorded. Some API envelopes and CPU file
text were reconstructed from saved fields. Synthetic controls cover the new OOM
freshness and UID deletion gates. Fresh kind faults and rollback remain unrun.


## Garage bootstrap admission

The tracked `garage-bootstrap/` planner source and bootstrap-facade links build
into this example's own `.build/garage-bootstrap/`. `make garage-bootstrap`
checks nine distinct native peers, their fixed service addresses and the owning
project/checkout before running the original ordered initialization; all native
commands use the admitted immutable container IDs. `make check-garage-bootstrap`
runs Rust and fake-Docker host controls. The bootstrap lock serializes separate
invocations; a present malformed marker is refused rather than treated as fresh.

The marker proves prior initialization, not current layout or storage health.
The stale-marker/layout-0 failure stays failed. Eight real retained rosters and
nine original hashes were replayed with projected Docker observations; no live
bootstrap/reopen ran. This support lab retains Garage 2.5.0. See the
[shared bootstrap contract](../../garage/s3-cluster/README.md#garage-bootstrap-admission)
for credential, publication and interruption limits.

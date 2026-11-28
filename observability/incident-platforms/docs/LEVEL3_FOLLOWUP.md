# Focused durability and Kubernetes follow-up

Accepted scope: **performance level 3**, four local Kubernetes deployments,
and focused investigation of existing failures. No level 4/5 campaign, soak,
full HA matrix or new performance ranking. Keep the original failed paths.

| Work | Bounded outcome to establish | Status |
|---|---|---|
| ClickStack persistent ingress | Native collector, no volatile pre-export batch, fsynced exporter queues; small control, million-record healthy input and one ten-second collector crash with exact ACK reconciliation | Compose healthy/crash passed; separate native failures retained |
| SigNoz persistent ingress | Preserve native schemas/processors; move primary signal buffering behind persistent queues; same bounded control/healthy/crash checks | Compose healthy/crash passed; separate native failures retained |
| OpenObserve synchronous WAL | Existing separate native synchronous-WAL configuration already passed its bounded crash/readback gate; reuse this configuration for Kubernetes | Executed in Compose |
| Tempo visibility/query reproducer | Separate filtered/unfiltered trace-ID queries from live-store/block discovery; preserve any wrong/empty successful response and unresolved attribution | Executed four-query retained-data probe: both unfiltered APIs return 3 spans inside the bounds; bounded v1 404 / v2 empty 200. Failed equivalence preserved. Store/live-store isolation and tiny fresh-ingestion fixture remain unrun |
| Original Loki history | Recheck the original 44,274 unreadable ACKs; inspect query windows and effective storage/query state, without replay/reset | Executed: native cut still missed 7,000 logs; explicit 168h windows plus restart recovered all 1M log ACKs, metrics and spans. Source hashes unchanged; original failed cuts retained, one-setting causality unisolated |
| ClickStack operational follow-up | One metadata-primary failover with live application/telemetry reads and retained ACK verification | Executed: mongo3 → mongo2 election, all 1M/1M/30k ACKs present, native 1-primary/2-secondary state restored; one timeout/three 503s during handoff |
| Kubernetes: ClickStack, SigNoz, OpenObserve, Grafana stack | Each owns a separate kind cluster/private kubeconfig/context, local workload image, persistent state, lifecycle and results. Verify bootstrap/reapply, representative workload, one retained-state process/Pod recovery and cleanup | OpenObserve control/crash/reapply, cleanup and clean-recreation control passed. Grafana control/reapply passed; first fault cut missed 4,410 ACK spans, later all ACKs reconciled without replay; failed node retained. ClickStack control/crash/reapply, verified cleanup and fresh control passed. SigNoz large crash/reapply and original teardown passed; separate cold start exposed migration/ingress failures. Retained-state repairs and a new small control passed; original failed node retained. Final cold-bootstrap cycle remains unqualified |

Run heavyweight labs serially within the Docker VM budget. Record effective
images, CPU/memory limits, CPU utilization, memory, source/native compression
scope, allocated storage, disk read/write bytes and available I/O counters,
operation latency and ACK/ambiguous/mismatch histories. Unavailable metrics stay
explicit. Correctness/recovery diagnostics are not capacity benchmarks.

Kubernetes deployment is not full HA qualification. Document single-host/local-PV
failure domains and any unsupported operator behavior. Scaling matrices, disk/
node/quorum loss, partitions, upgrades, independent restore and equal-durability
clustered performance comparisons remain future passes.

Persistent variants use separately named Compose projects and volumes. Native
failed projects are retained; no replacement may replay or erase their history.

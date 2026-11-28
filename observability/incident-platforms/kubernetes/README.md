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

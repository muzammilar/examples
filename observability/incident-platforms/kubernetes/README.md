# Native incident platforms on Kubernetes

Each example owns a separate kind cluster, private kubeconfig, workload, state and
result history. Accepted performance depth is **level 3**: bounded deployment and
one retained-storage recovery, not a full HA or performance matrix.

- [OpenObserve](openobserve/): executed native Helm deployment, synchronous WAL,
  small control, million-record live crash, retained reapply and verified cleanup.
- ClickStack: official operator-backed Helm deployment in progress.
- SigNoz: native Kubernetes deployment in progress.
- Grafana stack: native StatefulSet deployment in progress.

`deployment-tools/` is tracked controller source for this four-platform comparison,
exposed through local links. It owns no shared cluster, state or generated files.
Each example builds independently. Completed deployments get their own README,
curated reports and commit; unfinished skeletons are not execution evidence.

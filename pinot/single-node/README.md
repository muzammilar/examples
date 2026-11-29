# Minimal single-server Pinot ingestion

## Quick start

Requires Docker Compose v2 and Python 3.13. No host Java/Go compiler is needed.

1. `make docker-up` — start one server, controller, broker and ZooKeeper.
2. `make up` — create the offline table and ingest the three source orders.
3. `make test` — compare every projected field with the tracked CSV input.
4. `make down` — verify, then remove the example table.
5. `make docker-down` — remove the owned containers, volumes and network.

Executed on **2026-11-28 Pacific / 2026-11-29 UTC**, latest stable Pinot **1.6.0**.
**Three orders × three fields** were independently compared with source values,
including after a separate retained-state `make up`. All five lifecycle commands
ran; corrected resumable cleanup verified that no owned resources remained.
[Smoke result](reports/SMOKE.json). No performance benchmark is intended here.

The review follow-up reran the lifecycle and retained-state setup with a serial
controller lock. Setup also rejects unreceipted containers, volumes and networks;
an orphan-volume test confirmed rejection without changing its sentinel data.

This is one **Pinot data server**, not one process: Pinot also needs its control
and query services. Each runs in its own small container; replication is **one**.
There is no Kafka dependency, cluster HA or power-loss qualification. The
[delivery-status cluster](../delivery-status/) demonstrates streaming upserts;
The [Kubernetes example](../kubernetes-helm/) has separate measured results.

`compose.yaml` owns the services and one-shot native admin tool. `deploy/` holds
the CSV, schema, table and local batch-ingestion job; `scripts/` drives the native
CLI/HTTP APIs; `reports/` holds curated outcomes. Raw logs remain ignored in
`results/`. The admin service builds/uploads segments using Pinot's own tools;
no custom Java application is introduced. Its profile must be included during
teardown or the generated-segment volume remains; the initial cleanup caught
that omission and its log is retained.

All endpoints and data stay on the example's internal Compose network; no ports
or host cloud credentials are exposed. Explicit native host flags avoid outbound
host discovery. Authentication/TLS, replicas and production lifecycle failures
are not demonstrated by this minimal configuration.

The rejected native all-in-one QuickStart is retained under
[docs/failed-quickstart](docs/failed-quickstart/): it exited before ingestion
because route-based host discovery failed on the internal network. This is a
startup finding, not a failed SQL/data-correctness result.

[Current stable download](https://pinot.apache.org/download/) ·
[Tagged native startup source](https://github.com/apache/pinot/blob/release-1.6.0/pinot-tools/src/main/java/org/apache/pinot/tools/admin/command/StartControllerCommand.java)

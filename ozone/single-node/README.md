# Minimal Apache Ozone S3

One SCM, one OM, one DataNode and one S3 gateway, using **Ozone 2.2.2**.
This is the smallest useful deployment of these roles, not a single process or
a highly available cluster. Buckets use `OBJECT_STORE` layout and `RATIS/ONE`.

## Quick start

Requires Docker Compose and Python 3.13. The Rust workload builds inside Docker.

1. `make docker-up` — build the workload and start the four native roles.
2. `make up` — create the local bucket and write ten deterministic objects.
3. `make test` — independently list and verify every acknowledged object body.
4. `make down` — verify retained data and seal the cleanup witness.
5. `make docker-down` — verify again and remove this example's infrastructure and volumes.

Run commands separately when repeating setup: `make up` verifies existing data
instead of reseeding it. `make status` shows the owned containers.

## Files and isolation

| Path | Role |
|---|---|
| `compose.yaml`, `deploy/ozone.env` | Pinned native images, persistent volumes and single-copy settings |
| `object-workload/` | Symlink to the repository-tracked Rust S3 workload in `../s3-recovery/object-workload` |
| `scripts/prepare.py` | Materialize that source as hard links/copies into ignored `.build/object-workload` before building |
| `scripts/lab.py` | Ownership checks, setup, exact verification and guarded teardown |
| `reports/SMOKE.json` | Compact executed result |
| `results/` | Ignored journals, logs and retired witnesses |

No sibling lab needs to run. Containers use an internal Compose network and an
explicit local endpoint, `http://object-store:8333`. There are no published ports,
host AWS configuration mounts or real cloud credentials. The Compose project is
`ozone-single-node`; cleanup is limited to its owned resources.

## Executed result

On 2026-11-28, **10/10 PUTs acknowledged**, each with **1,024 value bytes**:
**10,240 logical value bytes** total. Fresh-process verification listed all ten
objects, checked exact bodies and reported **zero missing or mismatched objects**.
Retained-state `make up`, repeat verification and the complete five-command
lifecycle passed. All four owned data volumes were removed after final readback.

Review regression checks now reject incomplete or ambiguous writer completion,
even when a partial acknowledged set reads back correctly. The full lifecycle and
separate retained-state setup passed again with this gate. `make check` exercises
truncated-corpus cases. Cached workload reuse requires an exact embedded source
manifest matching this example's materialized Docker context; otherwise it builds
and verifies the image locally.

This minimal example was **not benchmarked**. Its operation timings are diagnostic
smoke-test measurements, not throughput, compression or storage-efficiency claims.
A fresh process does not establish physical cold storage. The Python controller
reuses the existing Compose orchestration style; the application is Rust with Cargo.

## Limits and next steps

`RATIS/ONE` provides no redundant data copy. Losing this DataNode's disk can lose
all objects; single OM/SCM outages stop their roles. Disabled security, one Docker
VM and small resource limits do not establish production readiness. This example
does not claim failover, independent backup/restore or Kubernetes coverage. Use
the separate [replicated recovery lab](../s3-recovery/) for measured metadata
election, DataNode repair and its documented failed outcomes.

Configuration follows the tagged [single-node Compose example](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/compose/ozone).
See the [Ozone release downloads](https://ozone.hadoop.apache.org/download/) for release artifacts.

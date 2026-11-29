# Pinot, local Ozone S3 and SlateDB — accepted level-3 batch

User-selected scope: **level 3** on 2026-11-28. MongoDB remains deferred, not
removed. Temporal is not part of this batch. Everything runs in local isolated
Docker/Compose, later supported kind deployments with private contexts. No real
AWS configuration, credentials, accounts or buckets; no MinIO.

The [independent code-review record](pinot-ozone-slatedb-review.md) tracks confirmed
application, oracle, lifecycle and measurement bugs, their fixes and validation
limits. Review findings are separate from database-engine failures and from live
qualification; no author or reviewer success claim substitutes for evidence.

## First pass: establish the three workload boundaries

| System | Initial runnable project | Representative correctness/recovery question |
|---|---|---|
| Pinot 1.6.0 | `pinot/delivery-status/` | Partition delivery events by order ID, include explicit versions, duplicates and late updates; verify the latest exact row through server loss/segment recovery. Use three server replicas and strict replica-group routing. Star-tree belongs to a separate append-only table, never the upsert table. |
| Ozone 2.2.2 | `ozone/s3-recovery/` | Local S3 gateway over three OM/SCM metadata members and four DataNodes, three data copies with spare capacity. Separate native OM-leader loss from loss of a DataNode that actually holds objects. Keep multipart traffic and independent full-body verification live; prove native placement/repaired redundancy. |
| SlateDB 0.18.1 | `slatedb/writer-fencing/` | Rust processes share one example-owned local object-store prefix. Verify conditional-create/update prerequisites, pause the current writer, open a successor, then resume and observe actual fencing. Reconcile only writes whose native handles reached durable storage; distinguish writer-local and independently refreshed-reader visibility. |

Release candidates/nightlies are excluded. Tagged upstream source and image
architecture/digests must be verified before setup. Current research is in ignored
`.build/pinot-ozone-slatedb-research/`; research alone is not execution evidence.

## Bounded execution and later deployment coverage

Survey all three first, then run Compose correctness and one healthy reference
before the independent fault cases. Heavy labs and performance trials run serially
within the actual Docker VM CPU/memory/disk budget. Preserve old failed labs.
Five lifecycle commands, local Dockerfile-built workloads, external fsynced witness
histories, exact independent oracles and guarded cleanup are required.

Level 3 means a small practical set: one deterministic representative data shape,
normal writes/reads, explicit batch/cache semantics and bounded recovery. Record
CPU utilization/core-seconds, memory, compression/accounting scope, allocated disk,
read/write bytes and available I/O/network counters plus operation latency.
No saturation sweeps, long soaks, broad upgrade/partition matrix or level 5.
Comparative claims require equivalent contracts/resources and independent repeated
trials; until then timings are diagnostics, not a winner.

Supported single-node and Kubernetes deployment shapes remain part of system
coverage, implemented in subsequent passes without duplicating workload source.
Pinot has an upstream Helm chart; Ozone has upstream StatefulSet examples. SlateDB
is embedded, not a replicated database server: demonstrate its supported Rust
process/Job and object-store topology instead of inventing a SlateDB cluster or
operator. Each system README must distinguish completed, failed and unrun modes.

Potential bounded comparisons after correctness: Pinot latest-state delivery
queries versus a matched analytical baseline; Ozone versus the existing local
S3 object corpus/semantics; SlateDB batched KV storage versus direct per-key object
operations on the same local backend. Differences in semantics/durability must
remain explicit; no whole-system winner follows from mismatched operations.

## Executed first-pass evidence

Deployment follow-up approved on 2026-11-28: add minimal examples without a
performance campaign and benchmark separate Kubernetes deployments at **level 3**,
using the latest stable system versions. SlateDB's two deployment examples now
ran; Pinot's minimal one-server ingestion and Ozone's minimal ten-object
single-copy deployment also passed. Pinot Helm passed worker recovery, nine
bounded trials, retained setup, fresh recreation and cleanup. Ozone Kubernetes
retains its failed stock-RPC OM availability result. A fresh gateway-tuned profile
passed control, OM/DataNode recovery, six bounded trials, 1,307 ACK-object readback,
retained setup and verified cleanup. SlateDB's review-fix revalidation passed the minimal lifecycle, fresh
Kubernetes control/fencing/backend replacement, nine bounded trials, retained
setup and cleanup, plus a new Compose control/provenance lifecycle. Each kind example
owns its context and lifecycle; no real AWS resources are allowed.

- SlateDB: [writer-fencing README and measured report](../../slatedb/writer-fencing/)
  record the 10,000-key healthy control, two successor handoffs (100,000 keys
  each), native predecessor fencing and 103,200/103,200 exact acknowledged-body
  readbacks per handoff. The final run includes native end-of-process CPU/memory
  counters. The five-command lifecycle and retained-state reapply passed.
- Pinot: [delivery-status](../../pinot/delivery-status/) passed the healthy control,
  100,000-delivery / 400,000-event server-loss case, live/fresh exact reconciliation,
  restored three-copy placement and focused customer-filter queries. The missing
  Kafka 4 plugin and transient query failures remain documented. Five-command
  cleanup passed; the separate Helm deployment above subsequently ran. Broader
  deployment/lifecycle cases remain follow-ups.
- Ozone: [S3 recovery](../../ozone/s3-recovery/) passed the healthy multipart
  control, actual OM leader loss, DataNode loss/repair/rejoin and exact ACK
  readback. Final native three-replica checks passed on 419 keys; 416 were ACKed
  objects and three were reconciled ambiguous writes. Preserve failed sizing,
  stale verifier placement and the strict rolling-restart availability failure
  (18/19 fresh read probes passed). Retained setup and corrected resumable
  teardown ran. Multipart under faults, other deployment shapes and matched S3
  competitors remain unrun; no performance winner is claimed.

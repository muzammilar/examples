# Apache Ozone

Ozone separates replicated OM/SCM metadata, DataNode storage and an S3 gateway.
These examples examine that operational split with exact object-body witnesses.

| Example | Shape | Executed result |
|---|---|---|
| [Minimal S3](single-node/) | Compose: one SCM, OM, DataNode and gateway; RATIS/ONE | 10 acknowledged 1 KiB objects, exact readback, retained setup and owned-volume cleanup passed; no benchmark. |
| [S3 recovery](s3-recovery/) | Compose: 3 OM, 3 SCM, 4 DataNodes, RATIS/THREE, 1 gateway | 416 ACK bodies retained through OM/DN loss; 419 total published keys passed final native three-replica checks. Failed sizing, stale verifier placement and restart availability remain documented. |
| [Kubernetes S3](kubernetes-statefulset/) | Private kind: 3 OM, 3 SCM, 4 DataNodes, RATIS/THREE, 1 gateway | Healthy control and DataNode repair passed; 107 writes ACKed during a 57.33 s DataNode outage. OM outage failed S3 availability; all 251 OM-case ACK bodies recovered. Benchmarks remain blocked by that failed case. |

## Benchmark

Initial level-3 trial: 256 KiB objects and two 15 MiB multipart objects. During
DataNode loss **229/231 PUTs acknowledged**; both ambiguous writes later published
exact bodies. Successful PUT p50/p99: **17.711/60.607 ms**, with approximately
10-second timeouts and a **40.095 s maximum ACK gap** reported separately.
These paced diagnostics are not capacity comparisons. See
[measurements and limitations](s3-recovery/README.md#workload-and-benchmark).

## Deployment coverage and TODO

Completed: minimal single-copy setup, initial replicated Compose workload, retained setup, OM election,
DataNode repair/rejoin, exact readback and guarded cleanup. One physical VM and
disabled security cannot qualify production. Kubernetes deployment/recovery ran
with the failed availability result above. Permanent
disk loss, quorum failures, upgrades, scaling and independent restore remain
unrun. Compare the same object corpus with SeaweedFS, Garage and Ceph at matched
resources in a later pass; no cross-system winner has been measured.

[Upstream](https://ozone.apache.org/) ·
[Tagged HA deployment](https://github.com/apache/ozone/tree/ozone-2.2.2/hadoop-ozone/dist/src/main/compose/ozone-ha)

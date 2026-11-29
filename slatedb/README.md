# SlateDB

SlateDB is an embedded Rust LSM tree backed by object storage. It is useful for
applications that want durable ordered key/value state without running a separate
database server. It does **not** provide a cluster of independently writable
replicas: an opened writer fences its predecessor; readers refresh asynchronously.

| Example | Purpose | Deployment |
|---|---|---|
| [Minimal writer/reader](single-node/) | 100 durable keys and fresh exact readback; no benchmark | One writer and one local S3 backend |
| [Writer fencing](writer-fencing/) | Durable batch acknowledgements, independent readers and paused-writer handoff | Containerized Rust processes and one local SeaweedFS S3 backend |
| [Kubernetes applications](kubernetes-application/) | Focused batch benchmarks, whole-writer-worker pause/takeover, native fencing and retained-PVC replacement | Dedicated three-node kind cluster, Rust Pods and one local S3 backend |

Pinned native library: latest stable **0.18.1**, rechecked for this deployment
batch. The reviewed Kubernetes rerun measured **5,467 keys/s
median (5,338–5,551)** in 128-key durable batches across three 100,000-key trials.
The historical 5,590 keys/s result remains separately reported. A paused-writer handoff preserved
**103,456/103,456 ACK keys**, and backend Pod replacement preserved every completed
case. Source/backend sizing failures remain recorded. These local diagnostics
do not establish an overall performance winner. Replicated object storage,
independent restore and deeper compaction/failure cases remain follow-ups; a
single backend is not an HA deployment. SlateDB has no database-server operator
to install: the Kubernetes example deploys the embedded library's applications.

Production boundaries: object-store conditional updates must actually work,
writer-local read-your-writes differs from independently refreshed reader
visibility, and object storage plus checkpoints/compaction/GC requires capacity
headroom. A completed durable write handle is the acknowledgement boundary; API
submission alone is insufficient. Backend fsync does not prove power-loss safety.

Upstream: [architecture and usage](https://github.com/slatedb/slatedb),
[pinned source](https://github.com/slatedb/slatedb/tree/v0.18.1/slatedb/src),
[release](https://github.com/slatedb/slatedb/releases/tag/v0.18.1).

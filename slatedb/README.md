# SlateDB

SlateDB is an embedded Rust LSM tree backed by object storage. It is useful for
applications that want durable ordered key/value state without running a separate
database server. It does **not** provide a cluster of independently writable
replicas: an opened writer fences its predecessor; readers refresh asynchronously.

| Example | Purpose | Deployment |
|---|---|---|
| [Writer fencing](writer-fencing/) | Durable batch acknowledgements, independent readers and paused-writer handoff | Containerized Rust processes and one local SeaweedFS S3 backend |

Pinned native library: **0.18.1**. This first pass implements the representative
workload rather than inventing a SlateDB operator. Single-process behavior is
covered by the healthy control. Kubernetes application Jobs/Pods and a replicated
object backend remain unrun follow-ups; a single backend is not an HA deployment.

Production boundaries: object-store conditional updates must actually work,
writer-local read-your-writes differs from independently refreshed reader
visibility, and object storage plus checkpoints/compaction/GC requires capacity
headroom. A completed durable write handle is the acknowledgement boundary; API
submission alone is insufficient. Backend fsync does not prove power-loss safety.

Upstream: [architecture and usage](https://github.com/slatedb/slatedb),
[pinned source](https://github.com/slatedb/slatedb/tree/v0.18.1/slatedb/src),
[release](https://github.com/slatedb/slatedb/releases/tag/v0.18.1).

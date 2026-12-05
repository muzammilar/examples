# Native S3 workload

Rust source for the isolated S3 labs. The [opt-in Garage fixture](../../garage/s3-cluster/README.md#opt-in-rust-driver-correctness)
builds this crate in Docker and checks complete bodies, operation receipts and
cleanup. Garage's [five-command Rust lifecycle](../../garage/s3-cluster/README.md#opt-in-rust-lifecycle)
adds full-bucket validation, retained setup and independently checked native
replica placement. Python remains the default and owns fault and benchmark
interfaces.

The crate owns the SDK workload, external ACK/evidence reconciliation and native
physical audits. It uses AWS's maintained Rust S3 SDK and SigV4 signer, not a
custom authentication or storage implementation. It has no managed Tigris path.

## Offline development

From the repository root, run `make -C object-storage/s3-workload check` or `test`.
These use the repository's pinned Nix shell, disable dotenv loading, cap builds at
one job and retain artifacts in `object-storage/.build/`. Unit HTTP fixtures bind
only loopback; they never contact an S3 service. Fetching pinned public Cargo
packages is a separate preparation step if the local registry cache is empty.

## Interfaces

| Command | Existing source contract |
|---|---|
| `correctness-smoke` | Opt-in Garage 140-small/one-large API/readback and evidence-preserving cleanup; requires explicit fixture settings |
| `create`, `probe`, `seed`, `test`, `verify`, `benchmark`, `churn`, `drop` | `client/workload.py`, JSON manifests, complete body SHA-256 and metadata/version oracle |
| `churn-writer` | Independent PUT actor for Garage fault tests, with the existing reader's JSONL and stop-file contract |
| `verify-healthy`, `confirm-absent` | Healthy manifests including complete publication journals; read-only HEAD requires exactly 404 to prove bucket absence |
| `archive`, `expected` | `client/run_state.py`, retained histories and optional unacknowledged attempts |
| `garage-audit snapshot\|wait` | `client/garage_audit.py`, three-zone raw block hashes |
| `rustfs-audit snapshot\|wait` | `client/rustfs_audit.py`, four metadata paths and raw reconstructed shard fingerprints |
| `seaweed-audit snapshot\|wait` | `client/seaweed_audit.py`, native volume IDs and zone placement |
| `seaweed-bytes` | `client/seaweed_bytes.py`, filer metadata and every direct zone copy, non-owner negative control |
| `proxy-audit BACKEND GATEWAY...` | `client/proxy_audit.py`, native routed/used counters |
| `rustfs-heal` | `client/rustfs_admin.py`, maintained SigV4-signed native deep heal and complete coverage gate |
| `publication-inventory` | Durable seed/case attempts, ACKs, rejected requests and unresolved outcomes |

Container commands use `/results` and physical audits use `/disks`. This candidate
has no host Docker controller command. The port of `benchmark.py` is deferred
until its engine endpoint/configuration and owned-project guards are defined;
removing the unsafe draft also removes its log-truncation path. No candidate
command launches Docker or owns a database deployment.

## Isolation and semantics

- Production S3 routes are exactly `http://s3:9000`, `http://garage0:3900` and
  `http://s3api0:8333`. Unexpected routes and bucket names fail closed.
- Credentials are compiled lab-only values. Environment AWS credentials, files,
  profiles and IMDS are never loaded. Region is explicitly `us-east-1`;
  path-style routing and SDK checksums when required are explicit. Custom
  credential overrides supported by the old example are not accepted here.
- The SDK uses one total attempt, a 3-second connection timeout, a 15-second
  response-header timeout and a 15-second total SDK operation deadline (including
  mutation/error response parsing). Reads stream the complete body through SHA-256;
  no ETag checksum shortcuts. Every GET body has one 15-second total deadline and rejects a chunk
  before hashing if it would exceed the witnessed size. Streaming GET bodies use
  their separate deadline after headers, so 15 seconds is not a whole-GET bound.
  Actual connection-timeout and live-backend parity remain unverified. The explicit
  HTTP-only native transport disables proxy discovery and keeps at most 32 idle
  connections per host; workload concurrency remains bounded separately.
- A PUT error is ambiguous; attempted bytes and successful ACKs are separate.
  Mutations are not blindly replayed. Churn uses the Linux monotonic clock shared
  with existing fault controllers and fsyncs each history record. A successful
  GET with incorrect body or metadata is recorded as wrong and fails the run.
- The standalone fault writer takes the case ID from `case.json`, claims
  `churn.jsonl` exclusively and writes one attempt plus one keyed outcome.
  It records Unix completion timestamps for Garage phase boundaries and
  monotonic durations per PUT. It leaves all GETs to the independent reader.
- Seed/case mutations fsync an exclusive per-run `publication-history/*.jsonl`
  attempt before sending and an ACK/outcome immediately after the SDK result.
  Multipart IDs/ETags, overwrite versions, copy, delete, abort and expected MD5
  rejection are retained too. First-worker failure stops admission and drains
  other issued workers. Cancellation leaves unresolved attempts ambiguous.
- `publication-inventory` preserves every operation/version and exposes truncated
  final lines without trusting them or editing raw files. It is an evidence
  inventory, not an automatic replay or a completed namespace manifest. Final
  seed/case manifests are published only after their complete readback checks.
  A phase completion seal binds the exact durable manifest hash. Native manifests
  carry an additive `publication_run_id` in their first record: copy their whole
  `publication-history/` directory alongside them. Verification and native
  manifest-based audits fail closed for missing/incomplete history, changed
  sealed manifests, pending outcomes or truncated journals. Legacy untagged
  manifests remain readable as historical evidence.
  Seed `seconds` now includes verification; historical measurements are unchanged.
- Ranged reads retain HTTP 206 and Content-Range checks, stream exactly 100 bytes
  through a fixed buffer, and enforce a 15-second total body deadline. Loopback
  controls cover healthy, oversized, chunked-excess and stalled responses.
- Atomic JSON reports and previous-run archives preserve old witnesses. No
  historical timing values are recalculated. Physical audits reject symlinked
  paths; HAProxy audit rejects quoted CSV rather than guessing its dialect.
- A healthy native placement census is separate from complete body verification
  and native repair. These commands do not claim production qualification.

## Workload image

The local-context `Dockerfile` runs the locked unit suite before producing the
`s3-workload` binary. The ARM64 Garage build and live correctness run passed.
Each consumer materializes Cargo files, source and tests as regular local files
before building the image.

## Integration gates

Each new consumer must materialize this tracked source into its own
ignored `.build/` context, build/test it there, update explicit audit commands and
run that lab's five-command lifecycle. Do not switch all backends based on one
backend's result. The Python `unit` dispatcher is not a Rust runtime command;
run `cargo test --locked` during the candidate image build and update consumer
unit targets explicitly. Validate effective signed payloads, deadline behavior,
all declared S3 operations, retained setup, independent ACK readback and existing
fault-controller/audit JSON consumers before retiring source. Do not modify or
relabel historical results during activation.

`fault.py` still dynamically imports the old per-example Python adapter contract;
that controller requires a separate caller-aware decision. Multipart transport
source/tests are also still active until their native candidate is validated.
No remaining Python is claimed retired by this candidate.

The [frozen-source inventory](docs/migration-inventory.json) maps the 13 original
Python files (1,800 LOC) to this candidate. It covers 1,163 original LOC, retires
zero LOC, and leaves 637 original LOC explicitly partial. All original Python
hashes still match the approved frozen baseline.

Incomplete native publication phases intentionally block qualification. The
inventory command preserves diagnostics; an automatic recovery/reconciliation
command for closing these phases is not implemented. Do not edit a completion
marker, discard history, or rerun writes to turn an incomplete phase into a pass.

The staged `churn` command requires fresh evidence. It reserves `churn.jsonl`
before publishing the run ID or sending S3 requests. A retry against existing
churn artifacts fails and preserves their contents. An empty journal left by an
interrupted setup still reserves the directory. This guard passed 42 offline
Cargo controls across the crate, including a no-request retry regression.

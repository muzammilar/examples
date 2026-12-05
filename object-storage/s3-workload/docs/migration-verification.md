# Native candidate verification

On 2026-12-05, the offline suite passed with installed Rust 1.98.1, one build job,
incremental compilation disabled and debug information disabled. Following the
SDK operation deadline change, all 50 checks passed serially: 35 library tests,
two CLI tests and 13 evidence tests (the earlier unchanged suite passed 47).
Fixtures used local loopback HTTP and temporary files. The repository's
Nix shell could not be realized offline, so this run invoked the installed
compiler and Cargo directly. Consumer activation, Python retirement and live
backend recovery qualification remain pending.

2026-11-29, repository-pinned Nix shell, `EXAMPLES_LOAD_DOTENV=0`, one Cargo build
job, debug information disabled, target directory `object-storage/.build/target`.

| Check | Result |
|---|---|
| `cargo fmt -- --check` | Passed |
| `cargo clippy --locked --offline --all-targets -- -D warnings` | Passed |
| `cargo test --locked --offline` | 39 passed, 0 failed; 27 unit and 12 integration controls |
| Frozen original Python hashes | All 13 match `e5a0324` baseline |
| Live store operations, faults and benchmarks | Unrun |
| Candidate Dockerfile and pinned image availability | Unrun |
| Python retirement / consumer activation | None |

The HTTP fixtures bind only loopback. They verify SHAKE-256 byte compatibility,
full signed PUT payloads, MD5/metadata headers, complete GET bytes and versions,
HTTP 206 for ranges, HTTP 503 versus absence, pagination cycles, missing ACKs,
historical churn readback and partial batch deletion. Filesystem controls preserve
old witnesses, retain optional ambiguous attempts, reject orphan ACKs and malformed
journals, preserve multipart witness fields, catch changed reconstructed shard
bytes and missing metadata paths, and reject symlinked archives/traversal.

The native SeaweedFS parser accepts both JSON numbers and protobuf integer strings.
Native heal completion still requires zero unknown/failed/skipped counters,
`overflowed=false`, and complete coverage. Tests do not establish that an actual
server accepts the SDK requests or that a fault controller's recovery procedure
works with this binary.

## Incoming interfaces audited

- Garage, SeaweedFS, RustFS and Ceph each expose `s3-workload` symlinks to the
  existing `object-storage/client` owner and benchmark/witness-archive symlinks.
- Garage and SeaweedFS additionally expose the multipart source and protocol
  tests through tracked symlinks.
- ClickHouse's tiered-storage Dockerfile copies `client/run_state.py` and its
  Python application imports `archive_oracles`. Retiring that original file
  requires the ClickHouse caller to change too.
- Existing backend Makefiles/controllers invoke Python audit filenames and the
  Python `unit` dispatcher. No caller was retargeted here.
- `fault.py` dynamically imports `scripts/adapter.py`. Modern inspected backend
  controllers own backend-specific recovery logic instead; no incoming link to this
  old controller was found. This is an audit observation, not a retirement action.

## Remaining boundaries

The host benchmark controller (43 original LOC), old fault controller (223 original
LOC), multipart transport (293 original LOC) and multipart protocol tests
(78 original LOC) remain unported. The modeled
Rust S3 SDK does not expose a completion presigner; any future raw transport port
must keep maintained AWS signing and prove partial-body interruption, discarded
completion responses, XML errors inside HTTP 200, same-upload-ID recovery and
abort semantics before replacing that path.

The SDK's explicit HTTP-only transport disables environment proxy discovery,
uses the static lab credentials, and caps idle pool size at 32. One request attempt
is configured. A loopback PUT control verifies complete payload signing. GET body
deadlines and size ceilings now have adversarial chunked-stream fixtures.
Connection establishment and live-backend timeout/readback qualification remain
required before claiming complete timeout equivalence. The later SDK deadline
controls below cover response headers and selected mutation/error bodies. Range bodies now have a bounded
100-byte streaming oracle and one total body deadline, with healthy, stalled and
oversized/chunked-excess HTTP 206 fixtures. Native admin authentication, all healthy S3
cases, retained state, fault integration and consumer-specific materialization
remain live-test gates. The candidate is not performance or recovery evidence.

## First independent review corrections

- Removed the host benchmark controller command and implementation. The draft
  inherited Docker engine/context/configuration and could truncate an existing
  log before validating its target. No candidate Rust command now invokes Docker;
  a safe controller port is deferred, and original `benchmark.py` stays active.
- Ranged GET keeps its HTTP 206 and exact Content-Range gates, accepts only 100
  body bytes through a fixed buffer, and runs all body reads under one 15-second
  deadline. A missing Content-Length does not bypass the bound.
- Seed/case publication histories use exclusive per-run files and fsync attempts
  before sends and outcomes immediately after responses. Every seed/case PUT,
  copy, multipart create/part/complete, abort and delete is witnessed; rejected
  bad-MD5 requests retain their expected HTTP 400 outcome. Native multipart IDs,
  ETags, key versions, byte hashes and invocation/outcome UTC timestamps are retained. An incomplete append is never
  trusted or rewritten, and earlier complete ACKs remain readable.
- An error stops new seed admission and drains already issued workers. External
  cancellation leaves durable pending attempts ambiguous. Final seed manifests
  require full independent readback of every written object; seed elapsed time
  now includes this verification. Case manifests still require complete case
  verification. Historical numeric results are unchanged.
- Loopback controls demonstrate ACK retention after later seed/case failures,
  worker draining, in-flight cancellation, withheld manifests after failed
  readback, and preservation/archiving of incomplete-phase witnesses.

`publication-inventory` reports every operation and version for operator
reconciliation. It does not flatten partial overwrite/delete histories into a
completed namespace manifest or retry ambiguous mutations. The later
[Garage run](../../../garage/s3-cluster/README.md#opt-in-rust-driver-correctness)
validated the healthy API and cleanup paths. Fault and timeout parity still need
per-consumer validation.

## GET and publication-oracle review corrections

GET now validates any declared Content-Length up front, enforces the witnessed
size before hashing each chunk, and wraps the entire body stream in a 15-second
absolute deadline. Chunked responses can omit Content-Length only when their
complete bytes, size and metadata match the independent witness. Local fixtures
trickle chunks below an individual-read timeout and send excess bytes without
EOF; neither can hold verification or worker draining indefinitely.

A native phase starts with a durable begin record and ends with a completion
seal only after full readback and durable manifest publication. The seal binds
the exact manifest SHA-256. The first native manifest record adds
`publication_run_id`, so a manifest copied without its publication history is
rejected. Existing untagged historical manifests remain readable; their reports
are unchanged. Incomplete/pending/ambiguous/truncated journals, missing completion
seals and modified sealed manifests fail before listing or byte qualification.
This gate also applies to the shared manifest loader used by physical audits.

Atomic JSON publication now fsyncs the containing directory after rename.
Journal creation requires the already-owned evidence root and fsyncs the file,
history directory and evidence root before requests. Verified-empty archival
fsyncs both source and destination directory updates. These are implementation
checks and local filesystem fixtures, not a physical power-loss qualification.

Copy `publication-history/` together with native manifests into each independently
owned fault case. A separate operator reconciliation workflow for safely closing
failed native publication phases remains unimplemented; inspection is available,
automatic replay/clearing is not.

Repeated successful case runs retain their earlier completed journals. The
current manifest selects its own run seal; older completed run hashes are not
incorrectly compared against a later mutable manifest. A local repeated-run
control verifies this behavior while retaining both ACK histories.

## SDK operation deadline controls

The SDK now has a 15-second total operation deadline in addition to its existing
3-second connect and 15-second response-header timeouts, with one request attempt.
This bounds SDK request execution and response parsing. Streaming GET bodies retain
their separate 15-second absolute deadline after headers; this is not a claim that
a complete GET takes at most 15 seconds.

The loopback controls shorten only the SDK operation deadline to 200 ms, retaining
the 15-second header limit. Six cases withhold or trickle response headers,
HTTP 200 CopyObject bodies and HTTP 503 error bodies without completing them.
Each must produce an SDK timeout within one second, preserve an ambiguous mutation
receipt, close the connection within the fixture's two-second observation window,
and permit a healthy PUT on the same SDK client. Request paths distinguish that
PUT from an unintended retry. These controls exercise response parsing and local
cancellation cleanup; they do not inject connection-establishment delay.

A separate control invokes the actual seed worker path at concurrency one. A PUT
whose headers never arrive must finish with a retained ambiguous attempt, prevent
the next entry from being admitted, and withhold the seed manifest/report. A later
healthy operation must still succeed. This does not replace the existing
multi-worker draining or external-cancellation controls.

Actual connection timeout, upload backpressure, platform-specific cleanup behavior
and per-backend fault/deadline parity remain live-test gates. These asynchronous
SDK timers do not establish preemption of synchronous parser or finalizer CPU work.
No consumer was
activated, Python source retired or historical benchmark changed by this patch.

Verification command: `cargo test --locked --offline --manifest-path
object-storage/s3-workload/Cargo.toml -- --test-threads=1`, using the installed
toolchain and existing `object-storage/.build/target` with the build settings
above. The raw local log is retained at
`object-storage/.build/migration/sdk-operation-deadline-tests.log` (ignored).
`cargo fmt -- --check` and offline `cargo clippy --all-targets -- -D warnings`
also passed for this source, with logs beside the test log. These checks establish
the bounded native candidate behavior above, not consumer or network qualification.

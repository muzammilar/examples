# Minimal single-server Pinot ingestion

## Quick start

Requires Docker Compose v2 and Rust 1.89 or newer. The repository's `nix develop`
shell provides the pinned Rust toolchain; enter it with
`EXAMPLES_LOAD_DOTENV=0 nix develop`. No host Java compiler is needed.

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

This minimal smoke has incomplete resource evidence: backend/admin CPU and memory,
disk bytes/I/O and compression were not collected by its lifecycle controller.
Treat these as unmeasured, not zero or values inferred from container limits. The
three-row correctness result does not qualify a holistic performance comparison;
the cluster examples retain their separately scoped measurements.

The Python-controller review follow-up reran the lifecycle and retained-state setup with a serial
controller lock. Setup also rejects unreceipted containers, volumes and networks;
an orphan-volume test confirmed rejection without changing its sentinel data.
Those measurements predate the Rust controller migration. The Rust controller's
full fixed-name lifecycle and separate retained-state `up` subsequently passed;
its [fixed-namespace smoke result](reports/FIXED_NAMESPACE_SMOKE.json) is preserved.
The final checkout-scoped Rust lifecycle also passed on **2026-11-29**: all five
commands and a separate retained-state `make up`, with **three exact rows × three
fields**. Four immutable query-response captures and their hashes remain in the
owned archive. Independent Docker listings confirmed no owned containers, volumes
or networks remained. The reporting binary's source hashes match the checked-in
Cargo files and all three Rust modules. **16 offline regressions**, formatting and
strict Clippy passed; the original Python controller was removed.

This is one **Pinot data server**, not one process: Pinot also needs its control
and query services. Each runs in its own small container; replication is **one**.
There is no Kafka dependency, cluster HA or power-loss qualification. The
[delivery-status cluster](../delivery-status/) demonstrates streaming upserts;
the [Kubernetes example](../kubernetes-helm/) has separate measured results.

`compose.yaml` owns the services and one-shot native admin tool. `deploy/` holds
the CSV, schema, table and local batch-ingestion job; `deployment-controller/`
contains the Rust native CLI/HTTP controller; `reports/` holds curated outcomes. Raw logs remain ignored in
`results/`. The admin service builds/uploads segments using Pinot's own tools;
no custom Java application is introduced. Its profile must be included during
teardown or the generated-segment volume remains; the initial cleanup caught
that omission and its log is retained.

The controller uses an OS-released file lock, externally bounded native commands,
an exact three-row CSV oracle and immutable ownership receipts. It creates the
admin service stopped so its generated volume is owned before ingestion starts.
Receipts bind all five service container IDs, five volume creation identities and
the network ID to this checkout. `down` seals teardown intent before deleting the
table; setup is blocked until `docker-down` completes cleanup. An interrupted
cleanup may resume only against the surviving subset of those exact resources.
Evidence is archived under `results/retired/`; no automatic data reset occurs.
Old Python-format active receipts are intentionally not adopted; preserve their
evidence and finish that lifecycle with its original controller before migration.

`make check` runs formatting, offline regressions and Clippy. Cargo dependencies
are locked; its shared download cache and this example's build outputs remain
under ignored `.build/` paths. The controller does not contact application cloud
endpoints or read cloud credentials. Native command failures retain stdout/stderr
captures under `.build/controller-captures/`.

Each `up` binds a setup intent to the input/configuration hashes and owned
containers. If table creation succeeded before ingestion started, the next `up`
can continue with ingestion. Once `ingestion-started.json` exists, a missing
completion receipt allows only exact readback reconciliation: ingestion is never
silently replayed. A correct complete table seals completion; a mismatch remains
failed and requires diagnosis. Every successful verification retains its own
`results/verified-<timestamp>.json`; `verified.json` is only the latest copy.
Standalone verification also checks the original setup's input/configuration and
ownership hashes before querying Pinot, so changing the CSV cannot redefine an
existing ingestion's correctness oracle.

For an interrupted ingestion, inspect `.build/controller-captures/`, native table
and segment state, and `docker inspect "$(make -s project)-ingestion"`. An extra
native admin task blocks ownership verification until it has exited; killing the
controller's CLI does not cancel work already accepted by Docker or Pinot. The
controller handles SIGINT/SIGTERM by reaping its native CLI process group before
releasing its lock. If exact readback still fails, preserve the receipts and
diagnose/recover through Pinot's native tools; there is no automatic retry/reset
target or claim of idempotent batch replay. `down` still requires correct data.

Cleanup reserves an archive with a matching immutable ownership/intent and
per-file hashes before removing infrastructure or moving evidence. Existing
unowned directories, changed contents and destination collisions are rejected.
Evidence, lock and capture access rejects symlinks throughout each path's
ancestry, including a linked `results/retired` parent. Make performs the same
check for configured Cargo cache/build directories before starting Cargo.
The audit passed **18 offline checks** and a fresh local run of the five commands,
including a separate retained `make up`. Readback matched **three rows with three
fields each**. Cleanup wrote a new ignored report, and the tracked report hash stayed
the same.
Evidence moves use no-clobber hard links followed by unlink, so an interrupted
move can resume without overwriting a previous file.
Cleanup also checks every expected resource name/ID globally, independently of
Compose labels, so an unlabelled same-name replacement is refused. Containers and
the network are removed by recorded immutable IDs. Docker volumes expose only
name-based removal: the controller revalidates their creation identity immediately
before deletion, but cannot offer an atomic compare-and-delete against an external
administrator racing that API call. Do not replace resources during cleanup.
The controller fences remaining native CLI process-group descendants even after
the CLI itself exits successfully; accepted Docker/Pinot server work is separate.
Fresh setup performs the same global expected-name preflight before creating or
mounting resources, including collisions without Compose labels. Interrupting
readiness terminates that invocation instead of consuming its full retry window.

Bootstrap interrupted between Compose resource creation and its ownership receipt
is deliberately not resumable: setup refuses unreceipted resources. Inspect their
Compose labels, exact checkout working directory and IDs, preserve the captures,
then remove only resources independently established to belong to that failed
bootstrap. Do not fabricate an ownership receipt or treat this as a passing run.
The controller passes an explicit Compose project of
`pinot-single-node-<12-hex SHA256 prefix of canonical example path>` to every
Compose operation. Native task names, container-label checks, volume names and
network names use that same project. `make -s project` prints it without contacting
Docker. Canonical symlink aliases select the same checkout; separate checkout
paths select separate namespaces and ownership receipts. Moving the checkout
requires completing cleanup first, because its canonical path is part of its
identity. Never use bare `docker compose` here: the file's historical default name
does not include this override.

The ignored `results/smoke-<generation>.json` generated during cleanup records the
actual Compose project, input hash, immutable verification-response hashes, archive path
and `reporting_controller_source_sha256` hashes embedded at compilation. Those
hashes identify the publishing binary only; if rebuilt mid-lifecycle they do not
establish which revision ran earlier commands. No Git revision is inferred.
The tracked `reports/SMOKE.json` preserves the original result.
Cleanup consumes the active teardown receipt. A second `make docker-down`
without a new lifecycle is rejected because that receipt has been archived.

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

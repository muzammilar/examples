# GreptimeDB: failed WAL initialization and offset-zero replay

A minimal upstream reproducer for the failure found in the operator example.
It intentionally starts metadata before a required remote-WAL topic exists with
`auto_create_topics=false`. This is an invalid bootstrap ordering: the question
is whether the server fails closed, or accepts writes after its WAL initialization
listener fails. It is not a production topology or a capacity benchmark.

## Quick start

Requires Docker Compose, Make and Rust 1.98+ with Cargo. Allow 5 GiB Docker RAM. Images are
pinned: GreptimeDB 1.3.1, Redpanda 26.2.3 and etcd 3.6.16. No ports are published.
The Go application uses only the standard library and is built by its Dockerfile.

1. `make docker-up` — start owned WAL/metadata dependencies and capture the intentional initialization failure.
2. `make up` — create the previously unavailable empty topic; start data/query services and acknowledge `ROWS=100` deterministic records.
3. `make test` — verify every acknowledged ID, SHA-256 body and timestamp before restart.
4. `make down` — stop the database services while preserving evidence and volumes.
5. `make docker-down` — remove only this project's containers, volumes, network and workload image.

Run the following between steps 3 and 4:

- `make reproduce`: SIGKILL the datanode, prove exit 137, restart with the same
  volume, wait for native WAL replay and read every acknowledged record again.
  **Data loss remains a nonzero test failure**, with `restart-result.json` and the
  original ACK journal retained. A failed command is not a passing durability test.
- `make bootstrap-check`: require a native no-op at Kafka offset zero. It rejects
  an application entry at that offset, including after manual repair.
- `make repair`: explicitly replay absent deterministic records from the external
  fixture, then verify complete data. It never drops tables or resets storage.
  The original loss report and pre-repair readback remain separate evidence.

## Healthy control

After the full cleanup, move the previous ignored `results/` directory aside.
Run the same lifecycle with `CONTROL=1` on each command. This creates the topic
before metadata starts and requires successful native topic-pool activation.
`make reproduce CONTROL=1` then checks retained data after the same process crash.
The workload, configuration and fault are otherwise identical. Use independent
clean volumes; never change bootstrap ordering on a populated failed fixture to
conceal its loss.

## Results

Executed 2026-11-16, native ARM64 Docker, shared 11-CPU / 24.42 GiB VM.
The unhealthy metadata service logged a `WalProvider` initialization failure but
continued serving. The application then wrote 100 records in one acknowledged
batch. Every record was verified before SIGKILL; the same retained-volume restart
replayed zero rows and lost all 100 acknowledged records.

| Case | ACKed before restart | Verified before | Verified after | Lost ACK rows | Guard |
|---|---:|---:|---:|---:|---|
| Required topic missing during metadata initialization, created afterward | 100 | 100 | 0 | 100 | Rejected application entry at offset zero |
| Same failed fixture after explicit application repair | Original 100 | 0 before repair | 100 after repair | Original loss remains recorded | Still rejected unsafe bootstrap |
| Topic exists before metadata starts; native no-op preparation succeeds | 100 | 100 | 100 | 0 | Accepted no-op at offset zero |

Both crash cases proved exit 137 and waited for native replay. No tables or
volumes were reset to obtain recovery: the failed fixture was repaired explicitly
from its external deterministic witness, verified, then removed through the full
cleanup before the independent control was created. The failed run, original
readback and repair journal are preserved under
`results/archive-unsafe-1794793432221502000/`. The healthy control's full lifecycle and
cleanup passed too. This is a 100-row correctness reproducer, not a benchmark.
`results/` is ignored. The owning Compose project is `greptime-wal-bootstrap`.

## Source trail and limits

The original operator run failed `WalProvider` initialization with
`LeaderNotAvailable`. This reproducer substitutes a deterministic unavailable
partition/topic at the same preparation stage; it does not claim the two bootstrap
triggers are identical. There is one copy of each component to isolate the path;
no HA, independent-host durability, S3 recovery or live-throughput claim is made.

- [Pinned topic activation](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/common/meta/src/wal_provider/topic_pool.rs).
- [Pinned no-op preparation](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/common/meta/src/wal_provider/topic_creator.rs).
- [Pinned WAL replay starts after the flushed entry](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/mito2/src/region/opener.rs).
- [Pinned Kafka offset-to-entry mapping](https://github.com/GreptimeTeam/greptimedb/blob/v1.3.1/src/log-store/src/kafka/log_store.rs).

## File organization

- [`scripts/`](scripts/): Python controller for existing legacy fixtures.
- [`config/`](config/): contracts and configuration.
- [`controller/`](controller/): Rust lifecycle controller and fake-Docker checks.

The Makefile is the entry point. Generated builds and raw evidence stay in
ignored directories; the tracked reports do not replace those raw histories.

## Rust controller

The Makefile uses Rust for the five lifecycle commands and for `make reproduce`,
`make bootstrap-check` and `make repair`. Use `WAL_CONTROLLER=python` with an
existing fixture created by the Python controller. For a fresh copied fixture,
choose an empty Compose project with
`WAL_PROJECT=greptime-wal-bootstrap-<case>`. The default project name remains
`greptime-wal-bootstrap`. `WAL_DOCKER_HOST` selects an absolute local Unix socket
and defaults to `unix:///var/run/docker.sock`. Set `WAL_DOCKER_CONFIG` to a
private Docker CLI config if required. Use the same `CONTROL` and `ROWS` on each
command.

The controller records bootstrap, seed and restart intent before each operation.
Restart uses the exact inspected datanode ID, verifies exit 137 and restarts that
ID with the same mounted volume. It checks replay timestamps against the new
container start and obtains each verification result from a new workload process.
`make test` creates separate `verify-*.json` receipts. The restart report keeps
the original fields and returns nonzero for acknowledged-row loss. Manual repair
preserves the loss report and original ACK journal. A retry after an interrupted
restart refuses another injection while the intent exists. Preserve that fixture
and inspect its recorded ID, volume and exit evidence before further recovery.

Six fake-Docker checks passed through `make check-controller`, covering both
outcomes, changed `ROWS`, old replay/readback, replaced storage, an ambiguous kill
reply, exact-name collisions and process-group interruption. Process-group
interruption stops the local CLI and its subprocesses while its leader remains
owned. A daemon operation already accepted may continue.

On 2026-11-29, both Rust fixtures used the pinned native ARM64 images and
verified 100 acknowledged rows before stopping the datanode. Both proved exit
137, reused the same container and volume, and observed fresh WAL replay. The
unsafe fixture recovered zero rows and exited nonzero. Manual repair restored
all 100 rows with the four original loss evidence hashes intact. The healthy
fixture recovered all 100 rows and verified the offset-zero no-op. Both
rejected a verification attempt with `ROWS=1` and removed every owned resource.

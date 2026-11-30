# HTTP replacement: healthy round trip passed

The default uses core DuckDB `httpfs` reads and signed `http_client` writes.
The measured healthy hot/cold/restored round trip passed; fault/recovery and
production qualification remain separate, uncompleted work.

This route belongs to the [DuckDB–ClickHouse project](../README.md) within the
[multi-system lab](../../../README.md). The enclosing lab owns its infrastructure,
builds and original ignored raw evidence. Experiments remain stopped.

## Quick start

Run these separately from this directory when experiments are authorized:

1. `make docker-up` — prepare the route's lab infrastructure.
2. `make up` — build/configure the workload.
3. `make test` — run this route's round-trip checks.
4. `make down` — remove the workload with preservation guards.
5. `make docker-down` — remove only owned infrastructure and state.

Read the [interface and limitations](docs/DUCKDB_HTTP.md) and
[full healthy-run results](reports/DUCKDB_HTTP_FULL_RESULTS.json).

## Mutation evidence checks

`make check-verifier` builds the C++20 receipt verifier and runs its offline
controls. It requires CMake 3.25+ and nlohmann JSON 3.12+. The hot and full HTTP
mutation targets run this check before contacting Docker. The Python controller
uses the verifier to check pinned extensions, 10,000 customers, 100,000-row
batches, each stage's body counters, and the exact response and ACK sets. It
checks the binary digest recorded in new runs before launch. A success receipt
requires syncing the accepted ACK files and their directory.

Offline replay through the normal Python entry point matched the former
verifier and saved results for the two-million-row hot and full runs. Each
replay checked all 20 ACK intervals. Disposable receipt copies rejected
missing and extra ACKs, altered body counters, wrong workload settings,
changed extension versions or binary digests, and unsuccessful responses.
The retained witness bytes matched their pre-replay hashes.

A fresh hot-case attempt brought the local storage and ClickHouse services
to healthy. The 8 GiB Docker disk gate stopped the run before mutation. Docker
had 3.35 GiB free before startup. The normal teardown removed the new lab.

## Files

- `scripts/`: this route's controllers and report helpers.
- `scripts/http-verifier/`: the C++ verifier and its focused controls.
- `docs/`: its findings, procedures and limitations.
- `reports/`: its compact, tracked results.
- [Shared regression tests](../tests/test_duckdb_clickhouse.py) cover both routes.
- Raw run directories remain unchanged under the enclosing lab's ignored `results/`.

# Minimal SlateDB writer and reader

## Quick start

Requires Docker Compose v2 and Python 3.13. Rust builds inside Docker.

1. `make docker-up` — build the workload and start one local object store.
2. `make up` — create a lab bucket and durably write 100 keys.
3. `make test` — open a fresh reader and compare all 100 complete values.
4. `make down` — verify again and remove stopped workload containers.
5. `make docker-down` — verify, remove only owned resources and archive ignored histories.

Executed: **100 keys × 1,024 B = 102,400 acknowledged value bytes**, zero missing
or wrong values. Retained `make up` and all five lifecycle commands passed.
[Smoke result](reports/SMOKE.json). This minimal example is not benchmarked.

The review follow-up rebuilt the Rust workload with formatting, release tests and
Clippy, then reran all five lifecycle commands and separate retained-state setup.
All 100 keys still matched, and six verification invocations each produced their
own timestamped native resource capture. These are container-lifetime counters;
do not sum overlapping snapshots. `make check` rejects partial completion (even
when the smaller acknowledged set is durable). Setup also rejects unreceipted
containers, volumes and networks; a sentinel-volume regression preserved its data.

SlateDB **0.18.1** is an embedded Rust library, not a server. One writer runs over
one local SeaweedFS **4.55** backend; the reader runs afterward in a fresh process.
There is no replicated SlateDB cluster, simultaneous multi-writer claim or backend
HA. See [writer fencing](../writer-fencing/) for the failure/ownership experiment.

`kv-workload` is a tracked symlink to `../writer-fencing/kv-workload`. The local
`scripts/prepare.py` hard-links files (copies if unsupported) into ignored
`.build/kv-workload` before Docker builds. No sibling lifecycle/state is used.
`compose.yaml` owns infrastructure and the one-shot verifier service; `deploy/`
holds lab-only credentials/configuration; `scripts/` owns setup/verification and
cleanup; `reports/` holds curated results. Source witnesses remain ignored in
`results/`. The full workload supports more scenarios than this minimal workflow
invokes. Native durable handles precede ACKs; independent exact hashes verify data.

Only an internal Compose network is used, with no host ports or host AWS mounts.
Static fake credentials and the exact local endpoint disable cloud discovery.
This is a development deployment, not production authentication or power-loss
qualification. Later failure, compaction and storage comparisons live in the
separate workload/Kubernetes examples.

[Stable release](https://github.com/slatedb/slatedb/releases/tag/v0.18.1)
was rechecked for this batch; release candidates/nightlies are excluded.

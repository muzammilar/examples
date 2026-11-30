# Order history reconciliation

This C++20 reducer implements the complete `reconcile(root, plan, phases)`
oracle used by Strimzi's controller. It reads saved journals and emits the report
independently of Kafka and deployment tooling.

From the Strimzi example root, run `make check-order-history-report` with CMake
3.25+, nlohmann JSON 3.11+, zlib, Boost 1.87+ headers and OpenSSL 3. Set `CMAKE_PREFIX_PATH`
when dependencies are outside the toolchain's search path. Generated build files
and controls live in `.build/order-history-report`.
`--source-sha256` prints the compiled source identifier. The controller checks
it and records the executable hash before starting a live workload.
Both the executable and its library embed that identifier. A same-size source
edit with the original modification time rebuilt both. A deliberately mixed
build rejected the stale library before reading any journals.

`order-history-report` reads one JSON request of up to 1 MiB from stdin.

```json
{"root":"/absolute/witness/directory","plan":{"minimum_messages":1000000,"run_id":"actual-run","mirrored":false},"phases":[{"phase":"baseline","time":1},{"phase":"complete","time":2}],"mode":"same-log"}
```

It reads `producer.jsonl.gz` and `reader.jsonl.gz` in that directory and emits
the existing JSON report on stdout. Errors, including corrupt/truncated gzip,
invalid records, missing ACK bodies and inconsistent physical positions, exit 2
without a report. JSON records are limited to 1 MiB; the producer's supported
minimum-message range is 1–2,000,000, with its four-times safety bound. Journal
reading is streamed. ID/body/position state is bounded by that safety bound;
microsecond histogram bins retain distinct observed latency buckets.

`same-log` requires a known producer ACK offset to equal the reader offset.
`replication` requires the explicit Boolean `plan.mirrored`; when true, only ACK
partition identity is shared with the destination. Destination offsets still
must increase in partition order, and repeated observations of one logical ID
must retain exactly the same destination offset. Unknown-offset persisted ACKs
require `offset_known:false` and native `persistence_status:2`. Ambiguous writes
and visible unacknowledged bodies remain distinct from ACKs. Repeated phase names,
first success following each fault marker, and failed latency samples retain
the existing report meanings.

The Python event iterator and histogram remain available to controller code.
Independent Kafka readback still qualifies the surviving messages. Earlier raw
journals and report artifacts remain at their original paths.

The same executable accepts `--cri-resources PATH` for a saved
`resources.jsonl.gz`. Strimzi and MirrorMaker use it to reduce node samples from
the stopped recorder. The replay matched all 16 retained streams and 2,812
samples. CPU deltas preserve the original per-node baseline, unavailable CPU
counts and sampled memory maxima. A decreasing counter or a container identity
shared by multiple nodes rejects the report. This replay used stored journals.

`--docker-resources PATH` separately reduces Connect's saved Docker-cgroup gzip
schema. It preserves container start epochs, initial CPU baselines and unavailable
counters. The header-only Boost.Multiprecision dependency keeps memory sums exact.
Both resource modes use the existing strict streaming gzip reader. Connect checks
the locally built executable's source and binary identities before and after replay.


`--native-topology` accepts one bounded JSON request (16 MiB) for MirrorMaker's
`healthy`, `partitions` or `embedded-json` mode. Health requests carry a saved
`snapshot`, explicit `topics` array and example-owned `cluster` name; parser
requests carry the CLI `text`. No cluster commands run in this reducer.
`topology.cpp` embeds its own source receipt, checked alongside the history
library before any request. The five production inputs are `CMakeLists.txt`,
`main.cpp`, `report.cpp`, `report.hpp` and `topology.cpp`; all linked Kafka
examples build and verify that same source inventory in their own build space.

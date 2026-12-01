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

The explicit `connect` mode uses the same replication reconciliation and also
sums `wire_bytes` from each reader `message` whose Boolean `duplicate` flag is
false. Accounting occurs in that same streamed decode, preserving the witness
flag semantics even when repeated logical deliveries disagree with that flag.
Other modes do not read these fields or add an output field. Counters must be
nonnegative JSON integers and their sum must fit unsigned 64 bits; unsupported
values refuse the whole report rather than round or wrap. Corrupt histories
cannot publish a partial byte total.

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
The `jbod-disk-*` modes inspect typed topology evidence, metadata-log placement,
directory modes and reassignment plans. `disk.cpp`, `topology.cpp` and
`physical.cpp` embed source receipts, checked with the history library. The
ten production inputs are `CMakeLists.txt`, `main.cpp`, `report.cpp`,
`report.hpp`, `topology.cpp`, `physical.cpp`, `disk.cpp`, `process.cpp`,
`job.cpp` and `mirror_process.cpp`. Each linked Kafka
example verifies the same source inventory in its own build space.

The `mirror-process-*` modes validate MirrorMaker fault selection, CRI fencing,
Pod/EmptyDir ownership, survivors and retained/replaced data volumes. They do not
run Kubernetes or Docker commands. The MirrorMaker controller checks the same
compiled source and binary pin before each decision, while retaining mutation
and kubelet restoration in Python. Its separate `test_process` controls cover
transitional observations, malformed identities, path traversal, task-ID signals,
UID-precondition conflicts and interrupted kubelet-stop recovery.

The `jbod-job-manifest` and `jbod-job-identity` modes construct Strimzi's
producer, reader and verifier Jobs and check their startup identity. Python
retains Kubernetes transport, private output creation and the filesystem gate.
The create response pins the Job UID; the Pod must have that exact controller
owner and the requested command, environment, mounts, limits and security settings.
Effective Job defaults must select exactly one worker and completion, without
suspension or indexed completion. Mount access must match the requested default
as well as explicit read-only mounts. Existing start files are refused before
creating a Job; terminal Job conditions cannot authorize the final gate.
After the name-addressed wait and binary hash read, both objects are read again
and their original UIDs and executable specification must still match before the
gate is created. Native source and executable hashes are checked on each call.

Offline replay matched all 171 retained requested manifests byte-for-byte after
JSON parsing, with their input hashes unchanged. `make check-controls` includes
synthetic Kubernetes responses for UID replacement, altered execution inputs,
default Pod tolerations, stale binaries and gate ordering. Those controls do not
establish a fresh Kubernetes deployment or immutable OCI image qualification.

The JBOD metadata guard recognizes the Java Properties whitespace, `=`/`:`
separators and CR/LF/CRLF natural lines documented by the
[official Properties API](https://docs.oracle.com/en/java/javase/26/docs/api/java.base/java/util/Properties.html#load(java.io.Reader)).
It refuses escaped keys, logical-line continuations and escapes in the metadata
path, rather than interpret a spelling differently from Kafka. Duplicate metadata
keys are rejected across all recognized separator/leading-whitespace forms.
Focused negatives cover Unicode-escaped `..` and hidden volume-1 overrides before
the permission fault; single unescaped metadata paths on volume 0 still pass.
This is a bounded safety guard, not a general Properties implementation. Retained
`metadata_log_dir` and directory-mode receipts supply reconstructed formatter text
for replay; they do not establish that a complete historical properties file was
retained. The original failed JBOD case remains failed.

The `jbod-kind-node` and `jbod-owner-*` modes validate typed responses for this
example's fixed kind cluster: complete saved node roster, exact inspected IDs,
roles/running state, local published API endpoint, kube-system UID, witness marker
and namespace label. `jbod-kind-admission` rejects adoption without an owner record
and recreation while ownership, ACK history or an orphan witness marker remains.
These are pure decisions; Python keeps all transport and lifecycle mutations.
Ownership code is part of the existing `topology.cpp` source receipt, preserving
the ten-input inventory used by both symlink consumers.

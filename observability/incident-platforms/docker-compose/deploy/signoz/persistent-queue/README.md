# Signoz persistent-ingress reference

This component belongs to the [parent native-platform lab](../../../README.md).
It is a separately named project/volume set, not a change to the retained native
failed deployment. Run from the parent `docker-compose/` directory, first setting:

```sh
export PLATFORM=signoz
export INGRESS_MODE=persistent-queue
```

1. `make docker-up` — build/validate and start this isolated reference.
2. `make up` — publish a small control once and independently verify values.
3. `make test` — verify that preserved control without reseeding.
4. `make down` — reconcile owned histories, then stop services.
5. `make docker-down` — destruction requires a verified supported teardown;
   failed/native histories remain preserved and can block this operation.

`make preserve-stop` always retains storage and evidence. Run variants serially.
Project: `obs-incident-platforms-signoz-persistent-queue`. No host ports, cloud
credentials or external service endpoints. The parent owns source, lifecycle and
results; it must be run from a clean repository checkout.

## Configuration and qualification boundary

**Derived:** Remove volatile batch processors ahead of primary signal exporters;
use native exporter-helper persistent queues with fsynced file storage and
exporter-side batching. Queue capacity is 1,000 incoming requests, two consumers;
exporter batches target 10,000 items, maximum 20,000, with a five-second flush.
Disk queues do not establish power-loss, independent-host or exactly-once safety.
A response lost after export can still create an ambiguous/replayed operation.
The strict existing oracle reports and fails duplicate deliveries as well as
missing ACKs; passing this test is not an exactly-once guarantee.

Keep native schemas and synchronous transforms. Native secondary metadata,
usage-meter/derived-span-metric buffering is not qualified as lossless by the
primary three-signal oracle. Do not advertise a successful primary fixture as a
lossless whole-product export guarantee. Native product configuration mechanisms
remain active; effective applied configuration must show the queue and removed
pre-export batch before qualifying a run.

Per `insert-batch-size` and `decision-ingestion-strategy`, batching belongs after
the protected acceptance boundary here; reducing batch sizes to hide the fault
would not demonstrate durable buffering. Source OTLP batch size is not the actual
ClickHouse insert batch size. [Exporter helper](https://github.com/open-telemetry/opentelemetry-collector/tree/main/exporter/exporterhelper),
[file storage](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/main/extension/storage/filestorage).

## Results and limitations

Performance depth **3**: small control, one million-record healthy fixture and
one held ten-second collector crash with live readers/writers and exact ACK
reconciliation. The bounded healthy and collector-crash cases **passed**, with measured
results below. Record CPU, memory, compression scope, disk allocation/read/
write bytes and available I/O, operation admission latency and recovery alongside
correctness. No saturation/soak, full HA, upgrades or independent restore campaign.
The original failed [native configuration](../) remains separate.


Small native control **89fbabd44ebc410cb96785d2a718a1a3** passed exact readback:
**10,000 metrics / 10,000 logs / 300 spans**. Native copied/applied configuration
showed fsynced file storage and exporter-side queues. Full healthy/crash qualification subsequently passed as recorded below. Initial setup
rejected a duplicate `processors` YAML key before any workload data; the key was
corrected on the same migrated volumes and the original error logs retained.
Strict `yamllint 1.38.0` duplicate-key/syntax checks now cover the variant YAML.


## Measured healthy and recovery results — 2026-11-28

Same pinned native SigNoz **0.152.0**, collector **0.144.19**, ClickHouse/Keeper
**26.11.4.11** and PostgreSQL **16.16** as the original path. Native ARM64 Docker
Desktop VM: 11 CPU / 24.4 GiB. Whole backend **8 CPU / 12 GiB**, plus common
publisher/reader **1 CPU / 512 MiB**. Separate project/volumes, original native
failed data untouched. [Healthy full input](../../../reports/7ee030dc07a34e12ba00cacd081ea3ef.json)
reconciled all **1,000,000 metrics / 1,000,000 logs / 30,000 spans**.

[Collector-crash case](../../../reports/66360f8727ed4b3a834d17eef19f1319.json):
**948,000 metric / 949,000 log / 28,410 span ACKs all present**; zero missing ACKs,
no returned duplicates or measurement errors. Ambiguous/unacknowledged records
(**52,000 metrics / 51,000 logs / 1,590 spans**) were absent at the cut and are
not classified as lost ACKs. Same-container/storage recovery, a held ten-second
SIGKILL without OOM, live readers/writers and older-fixture checks passed.
Selected old/recent ACK visibility returned in **21.694 seconds**, including hold.
No source replay/reset or claim of physical power-loss/exactly-once qualification.

Healthy publication: **224.027 backend CPU core-seconds**, aggregate sampled RAM
**3,237.4 MiB mean / 4,366.5 MiB peak**, backend disk counters
**10,739,712 read / 13,423,579,136 write bytes**. Fault/publication window:
**238.645 core-seconds**, RAM **4,655.7 / 5,768.3 MiB**, and
**4,702,208 read / 12,841,164,800 write bytes**. High write activity is an
operational cost to investigate, not proof of queue-only amplification or
physical-device traffic. Reports also retain source gzip, allocated storage,
batch p50/p95/p99/p99.9 and live query timings. These paced diagnostic windows
are not a capacity/performance winner. Combined native codec ratio and physical
IOPS/latency remain unavailable where not exposed. Derived metadata/meter lossless
delivery remains outside the primary-signal qualification. All state is retained.

# Clickstack persistent-ingress reference

This component belongs to the [parent native-platform lab](../../../README.md).
It is a separately named project/volume set, not a change to the retained native
failed deployment. Run from the parent `docker-compose/` directory, first setting:

```sh
export PLATFORM=clickstack
export INGRESS_MODE=persistent-queue
```

1. `make docker-up` — build/validate and start this isolated reference.
2. `make up` — publish a small control once and independently verify values.
3. `make test` — verify that preserved control without reseeding.
4. `make down` — reconcile owned histories, then stop services.
5. `make docker-down` — destruction requires a verified supported teardown;
   failed/native histories remain preserved and can block this operation.

`make preserve-stop` always retains storage and evidence. Run variants serially.
Project: `obs-incident-platforms-clickstack-persistent-queue`. No host ports, cloud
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
reconciliation. The bounded healthy and collector-crash cases **passed**; see the measured
results below. Record CPU, memory, compression scope, disk allocation/read/
write bytes and available I/O, operation admission latency and recovery alongside
correctness. No saturation/soak, full HA, upgrades or independent restore campaign.
The original failed [native configuration](../) remains separate.


## Measured result — 2026-11-28

Pinned ClickStack/collector **2.47.0**, ClickHouse **26.11.4.11**, MongoDB **9.0.8**,
native ARM64 Docker Desktop (11 CPU / 24.4 GiB VM). Effective backend allocation
**8 CPU / 12 GiB**, plus the common 1 CPU / 512 MiB workload budget. Small
control `97486c19c52842279aa9c93ad908c62d` passed. The
[healthy full fixture](../../../reports/d1cd242a66a64d009b6a97216396567f.json)
returned all **1,000,000 metrics / 1,000,000 logs / 30,000 spans**.

The [ten-second collector-crash case](../../../reports/4730f0a7b33240bb9f58243f2014dd83.json)
passed with **946,000 metric / 946,000 log / 28,350 span ACKs all present**,
**zero missing ACKs**, no returned duplicates and no measurement errors.
Selected old/recent ACK visibility recovered in **21.750 seconds**, including
the ten-second hold. The
54,000 metric / 54,000 log / 1,650 span ambiguous or unacknowledged records were
absent at the bounded cut; they are separate from successful ACKs. Readers and
writers stayed live, the same collector/container storage restarted, and the
older small/full fixtures reconciled before and after. No source replay/reset.

The applied OpAMP configuration was read back and contained fsynced file queues
for all primary signals, exporter-side batching and no upstream batch processor.
Native queue files existed in the owned supervisor volume. This is a successful
bounded remedy for the tested collector-process ACK-survival case, **not** a
physical power-loss, permanent-volume-loss or exactly-once guarantee. The
[original native failure](../) and [multi-instance failure](../../../../../clickstack-multi-instance/)
remain failed evidence on their separate original volumes.

Initial startup rejected the file-storage compactor's default directory outside
the writable volume. Setting its explicit compaction directory under the owned
queue volume corrected setup before workload publication; original error logs
are retained. Application readiness also preceded collector readiness, so the
controller now waits up to 90 seconds for the separate native health endpoint.

Measured healthy publication used **118.955 backend CPU core-seconds**, sampled
aggregate RAM **3,216.2 MiB mean / 3,679.9 MiB peak**, and backend disk counters
**5,066,752 read / 10,678,345,728 write bytes**. The fault/publication window used
**145.307 core-seconds**, RAM **3,952.3 / 4,356.6 MiB**, and
**5,115,904 read / 10,311,606,272 write bytes**. These counters show substantial
write activity in this durable-buffered configuration; they do not isolate queue
write amplification or establish physical-device bytes. Queue durability has
operational costs that a success-only result would conceal.

Reports include source/gzip bytes, native-image/source hashes, CPU utilization,
core-seconds, sampled mean/peak RAM, disk read/write counters, volume allocation,
HTTP batch p50/p95/p99/p99.9 and live point-query observations. These are paced
correctness/recovery diagnostics, not a capacity or equal-durability performance
winner. Device IOPS/latency and a combined native codec ratio remain unavailable
where counters/denominators do not expose them. Both reference runs remain
preserved; the original failed native projects were not modified.

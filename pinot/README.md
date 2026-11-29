# Apache Pinot

Pinot serves low-latency analytical queries over streaming data. Its upsert tables
are useful for latest-state delivery/order views with explicit primary-key versions;
an independent event history remains important for replay and reconciliation.

| Example | Purpose | Topology |
|---|---|---|
| [Minimal offline ingestion](single-node/) | Three source rows, exact field readback and retained setup; no benchmark | One Pinot server plus controller, broker and ZooKeeper |
| [Delivery status](delivery-status/) | Duplicate/late Kafka events, exact latest-state reconciliation and server crash/recovery | Three Pinot server replicas in isolated Compose |

Pinned release: **1.6.0**. The first pass is the representative cluster workload.
A minimal one-server deployment now passed its five-command lifecycle; native
QuickStart's internal-network startup failure remains documented. The upstream
Helm deployment in its own kind cluster is in progress and not yet qualified.
The Compose lab's Kafka and metadata/control roles
are single instances; it qualifies a bounded Pinot server failure, not complete
production HA, independent failure domains or permanent disk loss.

Upsert requires stable partitioning of each primary key and strict replica-group
routing. Star-tree is incompatible with an upsert table; put append-only aggregate
experiments in a separate table. Check the actual image's packaged plugins as well
as tagged source: the Kafka 4 plugin is absent from this pinned published image.
The [failed configuration](delivery-status/docs/failed-kafka40/) remains documented.

Future production cases: Kafka dependency failure, controller/ZooKeeper quorum
and independent restore, permanent server disk replacement, interrupted rebalance,
scaling, upgrades and retention/compaction pressure. These are separate follow-ups,
not implied by three configured replicas or a process restart.

[Upstream documentation](https://docs.pinot.apache.org/),
[tagged source](https://github.com/apache/pinot/tree/release-1.6.0),
[upsert guidance](https://docs.pinot.apache.org/build-with-pinot/ingestion/upsert-dedup/upsert).

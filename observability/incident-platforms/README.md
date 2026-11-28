# Shared incident: ClickStack, OpenObserve, SigNoz and Grafana

Bounded **performance level 3** controls and ingress-crash cases have run for all
four native platforms; no cross-platform winner is qualified. See the
[matched-input comparison](docs/COMPARISON.md). The earlier [three-signal lab](../three-signal-incident/) qualifies
a different set of backend paths and does not qualify these products.

Use the same deterministic checkout corpus: **10,000 requests, 1 million gauge
points, 1 million correlated logs and 30,000 spans**. Investigate the same payment
incident: 250 failed requests, 500 error spans and 25,000 error logs, with tenant
skew, trace trees, typed attributes, events and links checked independently.

The local Compose comparison ran one platform at a time. Each profile must
include its native collector, metadata, coordination, storage and API/UI services
within the same **8 CPU / 12 GiB** backend budget; workload actors get another
1 CPU / 512 MiB. These are local single-host deployments, not HA qualification.
No real AWS configuration, hosted exports, MinIO or external accounts are used.

- `docs/DESIGN.md`: native deployment choices, correctness boundaries and bounded
  failure/query plan.
- [`docker-compose/`](docker-compose/): example-owned lifecycle, native WAL
  variants, workload, isolated network, data and curated results.
- [`docs/FINDINGS.md`](docs/FINDINGS.md): measured healthy and failed outcomes,
  including the buffered configuration's **30 missing acknowledged spans**.

Only compact curated evidence will be committed. Raw evidence and materialized
build contexts remain ignored. The Compose README documents the five
lifecycle commands and failed-data preservation guards. ClickStack
[healthy/full and failed collector results](docker-compose/deploy/clickstack/)
are recorded. SigNoz healthy full projection passes, but its collector crash loses acknowledged records; see the [native SigNoz results](docker-compose/deploy/signoz/). The [whole-platform Grafana profile](docker-compose/deploy/grafana/) passes the healthy full corpus. Its fault exposed nonmonotonic trace visibility; all ACKs eventually reconciled without replay, while the original availability verdict remains failed. Labs are stopped with state preserved.


[Post-cleanup retries](docs/COMPARISON.md#post-cleanup-retained-history-rechecks--2026-11-28)
rechecked every native failed history without replay: ClickStack/SigNoz/default-
buffered OpenObserve omissions persisted. The separate multi-instance ClickStack
collector fault failed again with 12.75 GiB free. A fresh Grafana collector-fault
repeat passed, including every older fixture before and after; its original failed
availability cuts and rejected time-filtered query remain documented. Labs are
stopped with all data retained. No disk-cleanup causality or performance winner
is established by these observations.


[Focused level-3 follow-up](docs/LEVEL3_FOLLOWUP.md) now includes separate native
[persistent-queue ClickStack](docker-compose/deploy/clickstack/persistent-queue/)
and [persistent-queue SigNoz](docker-compose/deploy/signoz/persistent-queue/)
references. ClickStack passed its healthy million-record and collector-crash
ACK-survival checks; SigNoz also passed its healthy million-record and collector-crash primary-signal
checks. Original failed native projects remain unchanged. All four Kubernetes platforms are in scope. [OpenObserve on kind](kubernetes/openobserve/)
passed its bounded live crash and retained-state reapply. The [Grafana kind
deployment](kubernetes/grafana/) also ran: its first post-crash trace cut missed
4,410 acknowledged spans, while a later read-only cut found all ACKs.
[ClickStack on kind](kubernetes/clickstack/) passed its bounded crash, reapply and
clean-recreation checks. [SigNoz on kind](kubernetes/signoz/) passed its large
collector recovery; separate fresh-start migration/ingress failures and a passing
post-fix retained-state control are documented, with failed state preserved.
The [retained Tempo probe](docker-compose/reports/TEMPO_ROUTING_RECHECK.json) still
fails filtered/unfiltered equivalence. A separate [original Loki history recheck](../three-signal-incident/docker-compose/reports/LOKI_RETAINED_RECHECK.json)
recovered every log ACK with an explicit query-window-plus-restart variant, while
preserving both failed native cuts. Further mechanism isolation remains unrun.
These deployments do not establish full HA qualification.

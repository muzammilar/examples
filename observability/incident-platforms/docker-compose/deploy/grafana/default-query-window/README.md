# Preserved rejected historical-query settings

Configuration components of the parent-owned Grafana lab; no separate lifecycle
or infrastructure. `loki.yaml` preserves the native default query window;
`querier-only.yaml` preserves the intermediate attempt changing only
`querier.query_ingesters_within` to zero.

Both returned **zero of 10,000 acknowledged logs** from the retained small corpus
`2e24b79b9d5c464b875321ea46fe2421`, while metrics and traces reconciled. Native
Loki counters reported **10,000 lines received and four in-memory chunks**.
Events were almost five hours old. The default querier window was **3h**, but the
filesystem/TSDB profile derived an ingester/store lookback of **2h41m** that takes
precedence. Changing only the querier setting did not fix the query.

The selected parent configuration sets both windows to **168h**, matching its
seven-day retention. After a retained-state Loki restart, the **same original
10,000 logs** reconciled exactly without replay/reset; all three signals passed.
This is a query-visibility/configuration failure and demonstrated recovery, not
evidence that these log bytes were erased. Preserve the failed readbacks and
settings rather than presenting the original profile as passing.

Pinned source: [querier precedence](https://github.com/grafana/loki/blob/v3.7.11/pkg/querier/querier.go),
[filesystem lookback calculation and assignment](https://github.com/grafana/loki/blob/v3.7.11/pkg/loki/modules.go),
[ingester setting](https://github.com/grafana/loki/blob/v3.7.11/pkg/ingester/ingester.go).
The [configuration reference](https://grafana.com/docs/loki/latest/configure/)
also describes the query window; use the pinned implementation when defaults
interact. Wider windows can increase ingester work for historical queries.

This explains this new small control. It does **not** yet resolve the older
separate lab's 44,274 unreadable ACKs after restart; that run needs its own
preserved-history recheck before attribution or verdict changes.

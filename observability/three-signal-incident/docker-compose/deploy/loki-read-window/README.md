# Loki retained-history read-window recovery

This is a named configuration variant of the [three-signal lab](../../README.md),
not independently owned infrastructure. `compose.yaml` overlays **only** Loki's
native read-window flags; image, resource budget, project and data volume remain
owned by that lab. Original `config/loki.yaml` and failed reports are preserved.

Run `make loki-window-recheck` from the example root. It selects native services,
restarts only Loki with 168h windows, waits for readiness, and reads the original
frozen source history without publishing or replaying it. `CASE=<fenced-case-id>`
selects a different existing history. `make preserve-stop` retains all state.
Ordinary setup restores native settings; this variant does not silently become
its default. The root five-command lifecycle remains the normal entry point.

[Executed evidence](../../reports/LOKI_RETAINED_RECHECK.json): the native cut still
missed **7,000/1,000,000** log ACKs. The query-window-plus-restart variant recovered
**all 1,000,000**, with unchanged source hashes and no duplicates. A restart is part
of this intervention, so one-setting causality and durability through another
outage are unqualified. No new ingestion benchmark or production-HA claim.

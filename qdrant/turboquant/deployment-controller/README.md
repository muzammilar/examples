# Native recovery controller

The normal Make fault/recovery targets use this Rust controller. The original
fault and observer scripts are retired; frozen copies and all old evidence stay
in the ignored migration archive. The 2026-12-05 functional fixture passed four
native recovery cases and final full-body/routing verification: 17,866
acknowledged recovery points, zero missing or incorrect values across 36 physical
shard copies. See the [parent README](../README.md) and
[curated report](../reports/NATIVE_CONTROLLER_RECOVERY.json). This was not a new
comparative performance benchmark.

`make check-deployment-controller` builds the local shard-policy and phase-report
helpers, then checks this controller. Source responsibilities are separate:

- `transport.rs`: anonymous local Docker endpoint, minimal custody projections and
  native API transport through the unchanged Go probe in an owned running peer.
- `actors.rs`: detached writer/reader/verifier invocation identities and closure.
- `oracles.rs`: existing native policy, independent phase reports and ACK barrier.
- `storage.rs`: permanent disk loss, same-image empty-peer factory and native
  snapshot replication.
- `workflow.rs`: serial fault phases and failure preservation.
- `records.rs`: bounded reads, exclusive reports and controller-owned markers.
- `projected.rs`: test-only Docker CLI fixtures; no Docker daemon is contacted.

The two tracked `source-links/` entries point to the reviewed process supervisor
and path/fence helpers in GreptimeDB's controller. Cargo checks their exact targets
and materializes regular hard links (copies only across devices or unsupported
filesystems) into this example's ignored `.build/` Cargo
output directory. It never runs GreptimeDB's Makefile or uses its generated state.
The source digest covers both targets; source drift refuses further commands.
The copied files and Cargo output must never be committed.

Controller API requests use `/probe api` from a fixed full container ID. That
binary is the existing Go workload copied into each server image. This changes
the controller request's network origin from a one-shot workload container to a
peer on the same local Compose network; application workload actors and the full
vector/payload verifier remain separate and unchanged. Native HTTP operations
retain the Go client's 120-second bound. Phase deadlines also cap nested CLI
budgets and reject responses completing after their deadline. Bounded supervisor
cleanup can extend the time before a failed command returns.

An outage progress cutoff follows the verified stopped incarnation (and verified
disk removal for disk tests), plus the live client's 10-second operation timeout
and a two-second margin. A slow kill invocation cannot substitute healthy
pre-fence writes for progress during the outage. The report's original phase
clock remains separate from this fault-establishment proof.

Recovery admits only version-2 native markers bound to the checkout, project,
endpoint, daemon, controller source, deployment digest, original mounted volume,
peer and active case. It refuses unknown replacement volumes or containers.
Legacy Python pending markers require their original recovery path; this port
does not upgrade them. A failure before a disk-loss intent, abrupt controller
death without proved workload closure, unresolved local/remote cleanup or changed
configuration requires manual diagnosis. Preserve all markers and histories.
Every verifier launch must have a matching stopped receipt before another
recovery attempt. A missing receipt fails closed even if writing the separate
remote-fence marker also failed. These receipts preserve ambiguity rather than
inferring remote closure from a locally stopped Docker CLI.

The live run exercised normal fault targets, actual Docker template rendering,
retained-state setup and a crash after native disk rebuild. Abrupt controller
death at every destructive cutpoint remains unrun. Projected controls exercise
specific production admission paths; they are not substitutes for runtime
evidence. Earlier positive and negative result summaries and all original raw
histories remain unchanged.

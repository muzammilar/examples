# Independent review: Pinot, Ozone and SlateDB

Scope: each system's minimal, replicated Compose and Kubernetes example, including
the tracked workload source reused by those examples. Three independent review
agents inspected application/oracle code, lifecycle/fault code and measurement/
reporting code. They then cross-reviewed the fixes; the parent reviewed patches
and runs the live labs. README statements and prior exit codes were not accepted
as sufficient evidence.

The reviewed fixes have the executed validation recorded below. Passing source
checks do not override Ozone's original failed live availability result. The accepted performance
depth remains **level 3**; code review is not permission to add a deeper benchmark.

## Revalidation by example

| Example | Evidence after review fixes |
|---|---|
| Pinot minimal | Rust controller migration: 16 offline regressions, checkout-isolated lifecycle, retained setup and exact three-row/all-field readback passed. Four immutable response captures and source/evidence hashes verified; independent runtime listings prove cleanup. Original Python removed. |
| Pinot Compose delivery status | Shared Go SDK/unit regressions passed; original 90 successful reads checked for incomplete native responses (zero). Full Compose performance campaign not repeated; shared workload exercised live in Kubernetes. |
| Pinot Kubernetes Helm | Worker outage, nine bounded trials, retained setup, fresh recreation and both cleanups passed. |
| Ozone minimal | Rust controller migration: 25 offline regressions, full lifecycle, retained setup and exact ten-object readback passed. Identity-bound cleanup, repeated cleanup and retryable report publication passed; replaced Python source removed. |
| Ozone Compose S3 recovery | Archive-index regressions and offline reduction passed; all published numeric values unchanged. Historical failed native-verifier/restart findings remain. |
| Ozone Kubernetes StatefulSets | Original stock-RPC OM availability failed; all 523 ACK bodies recovered. A fresh gateway-tuned profile passed control, OM/DataNode recovery, six bounded trials, 1,307 ACK-object readback, retained setup and cleanup. Historical failure remains failed. |
| SlateDB minimal | C++ controller passed strict compiler/format/CTest, five-command lifecycle, retained setup and repeated cleanup. All 100 ACK bodies independently checked; six writer/verifier captures retained with matching hashes. Historical Python-controller results remain separate; native Rust workload unchanged. |
| SlateDB Compose fencing | Five provenance/capture regressions, build/hash check and new 10,000-key healthy control/lifecycle passed. Historical handoff performance campaign not repeated; native shared-workload fencing reran in Kubernetes. |
| SlateDB Kubernetes applications | All 30 controller/report regressions, control, native fencing, retained-PVC replacement, nine bounded trials, retained setup, verified cleanup and repeat cleanup passed. Bulk median 5,467 keys/s; full current readback covered 419,456 ACK keys. |

## Confirmed defects

The native-controller follow-up also fixed interrupted ingestion, orphaned
subprocesses, unlabelled replacement-resource deletion and report publication
ordering. Ozone's report had trusted case status and the presence of an older
readback: it now validates the fixture, the latest captured verifier and its
receipt lifetime, fault/restoration records and outage ACKs against the journal.
Negative controls cover missing/corrupt evidence and recognizable unsupported Pod
shapes. All 12 original cases and 11 trials remain, including the failed case;
the original 119/94 ACK outage counts were independently replayed, not rerun.
The parent's final Pinot checks also exposed timestamp collisions between parallel
test fixtures on macOS; an atomic sequence now separates same-clock-tick paths.
The failed test log is preserved under ignored `.build/migration/`.
Source preparation also had unsafe symlink paths: a redirected `.build` parent
could delete tracked workload source, and Ozone's manifest output leaf could
overwrite it. Isolated fake-source sentinels reproduced both failures; no real
source was touched. Real/disjoint build-path checks and atomic manifest publication
now protect Ozone; its 25 offline controls also reject witness/archive aliases
before destructive removal. SlateDB's corresponding C++ guards passed review and
its native lifecycle. Additional fixes freeze the workload image ID, reject linked
archive witnesses and duplicate network IDs before removal, and reconcile resource
retention against original/frozen/actual hashes. Both controllers retain private
partial-publication files without ever treating their bytes as a valid report.

| Area | Defect and impact | Correction / evidence |
|---|---|---|
| Pinot producer, Compose/Kubernetes | `ProduceSync` returns callback-ordered results. Pairing `result[i]` with input `batch[i]` could journal the wrong event as acknowledged when partitions had mixed outcomes. | Map `result.Record` identity to its actual event; reordered mixed-success regression. Pinned SDK tests passed in Docker. Prior all-success corpora still contained every event; this does not retroactively show data loss. |
| Pinot live oracle | A lower version was treated as lag without validating its body; impossible newer versions could be counted as successful live reads. Transient corruption could disappear before final reconciliation. | Validate observed key/version domain and all known-version fields before classifying staleness. Reproduced corrupt stale and impossible-newer rows; regressions now pass. Final exact readback remains a separate gate. |
| Pinot native response accounting | HTTP 200 with no exceptions could count as a successful read despite missing server responses. | Require positive queried-server count and equality with responding servers. Preserved histories contain **0 incomplete responses among 90 reported successful reads**; those old counts remain supported. |
| Pinot HTTP isolation | The initial URL allowlist did not prevent the HTTP client's default redirect following from reaching another endpoint. | Reject redirects; regression uses a fake transport and proves no second request is sent. No external endpoint was contacted by that test. |
| Pinot Kubernetes Pod rendering | Producer environment overrides were accidentally nested under a command override. Ordinary producer Pods dropped batch/pause settings, so planned batch-1 measurements would actually use batch 128 and 10 ms pacing. | Render extra environment independently of command overrides; inspect the rendered Pod in an offline regression. Caught before the Kubernetes matrix ran. |
| Pinot Kubernetes outage test | Small row overrides could finish all input before injection; the minimum hold clock started before pause completed. A case could pass without source writes during the actual outage. | Require more than the initial batch, confirm native paused state, start the hold clock afterward, and count complete ACK records strictly inside the outage. The live 100,000-entity case passed, with **399,488 events ACKed while paused**. |
| Ozone Kubernetes outage test | A good aggregate ACK ratio could hide zero source progress while the member was absent. | Require timestamped ACK progress after actual Pod deletion and before requesting its return. Offline tests exclude pre-fault, post-return and partial-tail records. DataNode live test passed with 107 ACKs during 57.33 s absence; OM availability failed and remains failed. |
| Minimal SlateDB/Ozone completion | Exact readback of a nonempty partial ACK set was not proof that the requested 100/10-item corpus finished. Cleanup reports used fixed full-corpus counts. | Require native writer completion and exact full expected count before qualification/cleanup. Offline truncated/ambiguous-corpus regressions pass. Original saved writers did complete **100** and **10** items respectively; the historical successful runs are not reclassified as partial. |
| Minimal Pinot/SlateDB ownership | Without a receipt, setup rejected existing containers but could adopt project-labeled retained volumes and later delete them. | Check containers, volumes and networks before setup. Real isolated sentinel-volume tests proved rejection before setup and preserved the marker; the tests then removed only their own newly created volumes. |
| Minimal Pinot/SlateDB controllers | Separate Make processes were not serialized, allowing setup/teardown or case-receipt races. | Add an example-owned controller lock. A stale lock requires diagnosis, not silent removal. |
| SlateDB verifier resource coverage | Full verification did not instantiate the native final-resource guard; short-lived verifier CPU/memory could escape sampling. | Add per-invocation native capture with timestamped filenames and retain both historical and new capture forms. Rust build/Clippy/tests and live minimal, Compose and Kubernetes readback passed; native verifier captures were checked. These are container-lifetime counters, including when several verifications share one process. |
| Kubernetes resource epochs | Pod UID alone does not identify a container's counter lifetime. Restarts during/between snapshots can yield plausible positive but invalid CPU/I/O differences. | Bracket snapshots with container ID/start-time/restart-count checks; refuse differences across changed/missing epochs. Historical unbracketed counters stay preserved and explicitly unverified. |
| SlateDB Kubernetes / Ozone Compose reports | Curators selected current/latest archived cases while aggregating all historical trial/resource files. A second lifecycle could omit old failures or break reporting. | Index all active and retired cases, reject duplicate identities/paths, and test multiple lifecycle archives including failed cases. |
| Kubernetes interrupted cleanup | Namespace/PVC deletion preceded the cleanup proof; interruptions could make both repeat verification and final deletion impossible. Further interruptions after kind deletion or during archival also wedged cleanup. | Persist durable source/ownership intents before mutation, resume exact surviving resources and partial archival, and test the crash boundaries. Live final lifecycle validation remains part of each deployment run. |
| Kubernetes namespace replacement | Checking a namespace UID and then deleting by name can delete a replacement namespace. Helm uninstall introduced an additional unfenced interval. | Use native DELETE UID preconditions. Pinot's pinned chart is namespaced-only, so delete its verified namespace directly and let Kubernetes collect the release resources; do not run an unfenced uninstall. Replacement-at-delete regressions preserve foreign namespaces. |
| Ozone Kubernetes replacement volumes/archive | Name-only volume receipts could delete a newly created same-name volume on retry; an unreserved archive path could adopt an unrelated directory. | Persist creation identities and check holders before non-force volume removal; reserve/mark the archive before deleting the cluster and reject replacement markers/directories. |
| Kubernetes pending cleanup | New setup or workload operations could recreate state between namespace deletion and completed cluster cleanup. | Reject state-creating operations while deletion intents are pending; support a separately verified fresh lifecycle after completion. |
| New Kubernetes capacity guards | Initial pre-import disk checks did not budget later retained trials. Large legal Ozone inputs could fill the shared Docker VM. | Check actual current free disk before each source fixture, budgeting replicated/transient bytes and an 8 GiB reserve. This is not a declared disk-full chaos experiment. |
| Ozone recovery after a failed case | Strict qualification correctly blocked failed cases, but also made post-recovery verification and verified cleanup unreachable. | Add explicit operational recovery, requiring stopped actors, complete source accounting and exact ACK/present-ambiguous-body readback. Seal matching before/after source proofs without changing failed verdicts. Native recovery and cleanup passed; benchmark refusal was executed and preserved. |
| Ozone archive source proof | Adding completion files to live source hashing without the archive hash would make completed-case cleanup fail even though empty offline fixtures passed. | Share one evidence-file predicate; regression includes writer/multipart completion through archival. Live namespace/cluster/volume cleanup and repeat cleanup passed. |
| Ozone failed-outage evidence | Failing the control read before recording progress lost the ACK interval/native diagnostic cut. | Save outage progress and bounded gateway/OM logs before failure-path restoration; retain the primary error and require a different restored Pod UID. Offline error-path tests and both live tuned-profile faults passed. |
| Ozone configuration provenance | A ConfigMap update could be hashed as new configuration while existing Pods retained old startup environments. | Compare every configured key with each running container's startup environment, plus native gateway RPC readback. Regression rejects stale/missing keys; retained setup passed the live check. |
| Ozone preflight reporting | A preserved failure before environment capture had no header, causing all report generation to abort. | Record unavailable identity for missing headers and retain failed/incomplete cases; reject malformed existing headers. The actual report regression covers both missing and corrupt headers. |
| Ozone qualification across profiles | A preserved historical failure prevented separately tuned fresh executions from ever qualifying. | Require each captured configuration/source profile's own control, OM/DataNode gates and three repeats per payload. Never borrow gates or reconstruct old identities. The original failed case remains failed while the tuned profile passes. |
| SlateDB archive ownership | A reserved archive name alone could accept an unrelated directory created there before cleanup resumed. | Exclusively reserve and mark the archive before destruction; validate the complete ownership marker on retries. Collision/interruption regressions, live cleanup and repeated cleanup passed. |
| SlateDB I/O accounting | Summing major:minor device counters could double-count stacked devices; treating missing fields as zero could fabricate a positive delta. | Keep devices separate and require unchanged device/field sets. Missing/empty data is unavailable. Offline stacked-device and changed-counter regressions pass. |
| SlateDB source provenance | A mutable latest build manifest could be attributed to older retained trials, and repeated matrices could pool different revisions. | Preserve the original aggregate manifest as a documentary artifact, label current build output separately, seal new case preflight artifacts and compare both Kubernetes workers before input/timing. Missing historical per-case identity remains unavailable; matrices separate known source hashes and unknown historical lifecycles. |

One review claim was corrected during cross-review: SlateDB did **not** already
capture every verification and then lose later files to `AlreadyExists`; the
verifier guard was absent. The real defect is missing capture, as recorded above.
Reviewer claims require the same source-path verification as author claims.

## Runtime startup findings

The new Pinot Kubernetes deployment first encountered **pre-input harness
failures**, not measured Kafka/Pinot data loss:

- Importing digest-only OCI archives without `ctr images import --base-name`
  created autogenerated image names. Kubernetes `Never` pulls then failed; merely
  adding the expected alias also exposed stale CRI checkpoint-image references.
  The importer now uses the documented native base-name option. The owned workers'
  pre-input image metadata was repaired and containerd restarted; native PVCs were
  retained. The failed logs remain ignored under that example's `results/`.
- Kafka advertised its controller through a Service that withheld endpoints until
  broker readiness. Broker readiness itself needed that controller connection.
  Publishing the native endpoint before readiness broke the bootstrap cycle.

The preserved minimal Pinot QuickStart route-discovery failure, Ozone native
replica-verifier/restart failures and SlateDB backend-volume-slot failure remain
in their original example documentation. These review fixes do not erase those
outcomes or establish an unrun performance winner.

Ozone Kubernetes's OM outage elected a new leader but failed gateway read
availability. All 251 ACK bodies recovered, with two of five ambiguous objects
present and correct. Its independent DataNode case repaired three matching
copies and passed readback of 254 ACKs plus two present ambiguous writes. The
failed OM verdict remains in the curated report. The subsequent fresh gateway-tuned
profile qualifies independently after passing its own recovery gates and six-trial
matrix; it does not change the original failure.
Cleanup archived all cases and removed the four owned kind nodes/volumes and
private kubeconfig; repeat cleanup passed.

## Review boundaries

The reviewers read the nine examples' source, controllers, manifests, Dockerfiles,
Make entry points, tests and relevant compact/raw evidence. They did not audit
every upstream engine implementation, every raw operation or container image byte.
Offline mock tests establish controller decisions; only executed live tests prove
that this version of the lab actually injected a fault and recovered its data.

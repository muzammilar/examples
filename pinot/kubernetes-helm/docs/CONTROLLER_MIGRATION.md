# Native controller review record

The Rust controller replaces orchestration only. The existing Go delivery
application, its eight tests, backend version/image pins and original measured
report are unchanged. The original Python controller and tests remain in Git at
`492a0d5`. The 2,112 original Pinot lines exclude two symlinks. Their 113 lines
of shared helpers count toward the SlateDB migration.

The native source is split by responsibility: cluster identity/transport,
source/tools, chart deployment, UID-bound tasks, source history, faults,
resources, evidence-first cleanup, state/process primitives and report reduction.
There is no repository-wide controller framework.

## Offline evidence

The small suite covers the original failure-wiring/cleanup expectations through
native helpers and fake native tools, plus source and report negative controls:

| Boundary | Controls |
|---|---|
| Fault wiring | Producer environment without entrypoint override; insufficient input rejected before native calls; half-open ACK window and truncated journal rejection |
| Namespace deletion | Retry after namespace absence; changed source/replacement UID refusal; API UID precondition and no Helm uninstall; unknown bare Pod ownership refusal |
| Node/storage deletion | Immutable node identities; retry after daemon reports deletion failure with nodes already gone; volume creation identity and foreign-holder refusal |
| Archive cutpoints | Intent before private archive creation; interrupted copies/missing active copies; complete archived source revalidation; extra hidden files and missing reserved evidence block deletion |
| Repeated lifecycle | Completion receipt before active evidence removal; interrupted removal retries; completed cleanup verification and next-generation preparation |
| Source/endpoint isolation | Symlinked build parent sentinel; exact expected case inventory; orphan state refuses creation; daemon/root bindings before pending cleanup calls |
| Process/tasks | Reserved leader before process-group fence; timeout/interruption/capture-error cleanup; final oversized output rejection; Pod UID/token/image/argument checks |
| Metrics/reporting | Per-device counter identities, explicit missing/reset epochs and real capture-window bounds; native-only/strict-partial historical report modes; exact counts and float-only four-ULP parity controls |

`make check` is the ordinary offline entry point. The large historical streaming
replay is deliberately excluded from ordinary tests. One explicit replay passed
for the original twelve trials: **1,704,000 acknowledged events**, unchanged
source/gzip/verdict/image declarations, **399,488 outage ACKs** and the original
**four reader failures**. This replays retained data; it is not a new experiment
or independent authentication of historical image/source declarations.

The native cluster run verified bootstrap recovery and OCI imports, Helm
installation, retained application setup and worker recovery. The chart and
image preflight failures below occurred before application data was loaded.
The [validation report](../reports/RUST_CONTROLLER_VALIDATION.json) records live
outage results and resources. These runs qualify the controller migration and
provide diagnostic timings.

## Deliberate limits

Interrupted creation with no immutable native identity remains fail-closed for
manual diagnosis. The controller never adopts an unknown Pod, namespace, node,
volume or bootstrap. Killing a CLI cannot cancel all daemon-side work, so durable
launch/target receipts remain necessary. Process groups fence ordinary children,
not deliberately detached sessions. Native diagnostic resource measurements are
component/window scoped; host Rust-controller CPU/memory is unmeasured. Historical
metrics retain their original limitations and are never relabelled as epoch-safe.

## First native invocation: preflight rejection

The first parent-run `make kind-up` with controller manifest `ac66601a…` stopped
before resource creation. Its orphan-generation guard rejected the existing
`results/native-import-recovery.log`, a regular diagnostic from the historical
Python-era OCI import investigation. No native owner, intent or journal generation
existed. The log remains unchanged at its original ignored path. The correction
exempts only that exact regular filename; unknown native JSON, state directories,
other logs, symlinks and special files remain rejected. Offline regression verifies
this distinction and that the historical bytes are preserved. The next invocation progressed to node creation.

## Second native invocation: unstable mount enumeration

The next parent-run `make kind-up` created the four owned nodes and sealed their
owner receipt, then stopped before image imports with an identity mismatch.
Read-only native inspection showed two workers differed **only in `Mounts` array
order**: full IDs, images, labels, ports and the complete mount multiset matched.
The failed invocation remains in repository-root
`.build/migration/pinot-native-kind-up-log-fixed.log`; the original owner/intent
and journal are retained. Comparisons now normalize copies of the full mount
records while rejecting duplicate destinations/records and every actual field
change. Stored receipts are never rewritten.

`make finish-bootstrap` is the explicit recovery path for this retained state. It
requires complete original ownership, unchanged inputs/image, the private API
identity, no unresolved helpers, and no application namespace/data. Native image
imports may repeat content-addressed layers; completion requires fresh per-node
CRI image/configuration proofs. A distinct completion receipt records the recovery
controller's source while retaining the original phase's source declaration.
The explicit recovery command later completed on the same four nodes. Normal
`make kind-up` refuses a pending intent.

## OCI import failure: Docker target versus configuration identity

The first explicit bootstrap-completion attempt stopped before importing Kafka:
the controller incorrectly assumed Docker image `.Id` was the image configuration
digest. Actual Docker 29.5.3 inspection identified Kafka's **manifest** as
`sha256:46381c24a695b004d4f0a3a1ca7e5f5de20b3e406b95ab31c05d33327f21339e`;
its saved OCI manifest references configuration
`sha256:c141d1403eaab57f2415f67b0406c86ecfc1d52c1949ac8853fd51da0b5faa5e`.
The owned built workload also exposed a manifest identity rather than a config
identity. This was a controller identity-model defect, not a database result.
No workload data existed; original owner/intent and failed export remain retained.

Current upstream [Moby image inspection source](https://github.com/moby/moby/blob/master/daemon/containerd/image_inspect.go)
returns the target descriptor digest as `.Id`; `--platform` selects a platform
manifest target. This is **current upstream source, not version-matched 29.5.3
source verification**. OCI distinguishes
[indexes](https://github.com/opencontainers/image-spec/blob/main/image-index.md),
[manifests](https://github.com/opencontainers/image-spec/blob/main/manifest.md) and
[content descriptors](https://github.com/opencontainers/image-spec/blob/main/descriptor.md).

The correction uses locked `oci-spec` 0.10.0 image-only models, maintained `tar`
reading and SHA-256 verification. It preserves the original opaque Docker ID,
requests native `--platform linux/<arch>` inspection **by that immutable ID**, and
separately records selected runnable-manifest and image-configuration digests.
CRI's configuration ID is checked against the latter. OS/architecture, native
rootfs/variant agreement, metadata digest/size, supported schema/media types,
unique source binding and configured platform-manifest pins are checked.
Artifacts/attestations never substitute for a runnable image. Imports and CRI
queries address original node IDs, not mutable worker names.

Only bounded metadata is independently hashed here; native containerd import
validates layer content. Verified metadata is retained compactly in the ignored
import receipt and replayed during verification. When a filtered export omits an
original parent index, membership relies explicitly on native platform inspection
of the original immutable Docker ID; it is not claimed as an independently
archived parent-index proof. When the parent exists, its selected descriptor chain
is verified too. Unknown, mismatched or ambiguous targets fail closed.

The original saved Kafka export remains at
`.build/image-1795993575602557000-98194-33.tar` (about 238 MB). Repository-root
`.build/migration/pinot-{kafka,workload}-{image,platform}-inspect.json` retains the
native observations (image records are scalar, platform records are arrays).
The opt-in retained-export test reads metadata by seeking across layer bodies.
The next bootstrap attempt imported Kafka,
Pinot and ZooKeeper before reaching the workload alias issue below.

## Built-workload manifest alias after import

The next parent-run completion attempt imported Kafka, Pinot and ZooKeeper, then
failed the workload's canonical `repo@manifest` CRI lookup. Native readback showed
the original workload source tag correctly targeted runnable manifest
`sha256:fda517b8f1e6ac2588999e648a60234510f643daa17b332a1d8aa2e6e15e124d`.
However, `ctr images import --digests` registered a digest alias for wrapper index
`sha256:a92bac1335169ab27686d31b596b27aaa0e97ef249a0e0c3c86030ad6768da0c`,
not the requested runnable-manifest alias. The configuration remained
`sha256:dacccf17f15258c697f1dd9f704421d5e5e4f9f88b203b2f0c5e99d97b295682`.
No application input was seeded; the bootstrap intent and failed evidence remain.
Read-only native observations are in repository-root
`.build/migration/pinot-workload-{ctr-images.txt,cri-images.json}`.

The controller now exact-filters native image references and verifies the first
three supported `ctr images ls` columns: reference, media type and target digest.
A changed table header, unexpected row or duplicate match fails closed. The
source tag must target the independently verified runnable manifest. An existing
canonical alias must already match; a wrong existing alias is preserved and
rejected. If absent, the controller uses `ctr images tag --local` **without
`--force`** on the original immutable node ID, then rereads source and target.
A creation race is an error, never permission to overwrite another reference.
Per-attempt request/outcome evidence is retained under
`results/native-image-aliases/`; failed or ambiguous requests retain the enclosing
bootstrap intent. CRI visibility has bounded read-only retries; a successful
response with a different configuration digest fails immediately.

The observed native help supports `--local`. Current upstream
[containerd tag implementation](https://github.com/containerd/containerd/blob/main/cmd/ctr/commands/images/tag.go)
uses create-only image-service operations in that branch unless `--force` is
explicitly set. The [image-list implementation](https://github.com/containerd/containerd/blob/main/cmd/ctr/commands/images/images.go)
identifies the checked columns. These links describe current upstream code, not
a claim of exact version-matched source. Offline controls cover missing/correct
aliases, wrong sources, bad existing aliases, creation collisions, immutable node
addressing, table drift and transient CRI visibility. The live retry verified
native alias creation, completed bootstrap and passed a separate retained
`make kind-up`.

## Chart client dry-run emits a JSON stream

The parent completed native bootstrap and a separate retained `make kind-up`.
The next `make up` retained its original namespace UID, delivery ConfigMap and
ready Kafka, then failed before Helm installation: `trailing characters at line
17 column 1`. Native `kubectl create --dry-run=client -f <multi-YAML> -o json`
returned successive pretty-printed JSON objects rather than a single List.
The full failed stdout remains at
`results/process-evidence/1795995305830960000-29659-56.stdout`; no application input
was seeded or reset.

Chart preflight now consumes the entire output with serde_json's stream decoder.
Standalone objects, nonempty v1 Lists and mixed JSON streams normalize to one
resource sequence. Every document/item passes the same namespaced-kind and
namespace checks before Helm can run. Empty/malformed Lists, invalid metadata,
trailing non-JSON, unsupported cluster-scoped resources and a foreign namespace
anywhere in the stream all fail. The next `make up` reuses the receipted namespace
and existing Kafka configuration. The next attempt reached workload launch and
exposed the runtime image reference issue below.

## Pod runtime image reference can report an authenticated index

Before another data-bearing setup attempt, the parent ran a source-only Pod with
the requested `repo@fda517…` manifest. It exited **0** with the exact embedded Go
source manifest, while Kubernetes reported `imageID=repo@a92bac…` (the verified
archive wrapper index). Native CRI container inspection independently reported
configuration `dacccf…`. This demonstrated that the old suffix check would reject
the correct running image. It did not demonstrate a wrong application binary.
The deleted-by-UID diagnostic Pod and its observations remain documented in
repository-root `.build/migration/pinot-source-probe-{receipt,result,cri-container}.json`
and its retained stdout. No application data was seeded.

Current upstream [containerd container status source](https://github.com/containerd/containerd/blob/main/internal/cri/server/container_status.go)
separates configuration `ImageId` from the repository digest used as `ImageRef`,
which can be an index. This is source/context evidence, not an exact deployed
version-source claim.

Each managed task now derives candidate runtime references from the existing
bounded OCI replay: the selected runnable manifest and only authenticated archived
index ancestors containing that manifest. It intersects those candidates with
exact same-repository native alias descriptors and matching CRI configuration on
the original node ID. The resulting launch proof is sealed beside the task
receipt; its immutable file hash and unchanged import-receipt hash are checked
when observing or completing the task. The requested Pod image, UID, launch token,
arguments and node remain checked. Runtime status must match an exact proven
reference; another repository with the same suffix, unknown/omitted index, a bare
configuration ID, wrong native configuration or expanded mutable allow-list is
rejected. Existing `SelectedImage` and import records are not rewritten or given
new required serialized fields.

After chart/topology readiness and before first case initialization, `up` now runs
the existing Go `source` mode through this same managed Pod path and compares its
complete output with the sealed built image. Retained `up` repeats that read-only
check and existing history verification; it never reseeds cases. Compact source
checks remain in ignored `results/native-source-check-*.json`. This runtime gate
passed on initial setup and on a separate retained `make up`.

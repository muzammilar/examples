# Optional guest runtime transport

`runtime-bundle.nix` produces a standalone transport artifact with the Linux
ARM64 helper and its complete Nix runtime closure. The helper runs its native
CTest suite during the package build. The QEMU guest and its Python caller are
separate from this build.

From an ARM64 Linux Nix builder, the explicit optional build is:

```
nix-build guest-archive/runtime-bundle.nix --no-out-link --max-jobs 1 --option cores 1
```

Run this from the example root. The printed immutable output contains:

- `runtime.tar.gz`: all closure store paths, preserving ELF interpreters, RPATHs,
  modes and symlinks under `nix/store/`;
- `runtime-closure.txt`: the exact store roots obtained from Nix `closureInfo`;
- `manifest.json`: current expected production source hashes, actual helper and
  DuckDB library SHA-256 values, runtime archive SHA-256 and executable path;
- `runtime.sha256`: a relative checksum for checking the transported archive.

The manifest records `activation: none`. Its expected source map must match a
real helper observation. Verify the archive digest against a trusted expected
manifest before extracting it.

The optional VM image target puts these four files and `install-runtime.sh` in
`/opt/lab/guest-archive/`.

```bash
docker build --platform linux/arm64 -f vm/Dockerfile --target native-archive-runtime .
```

All four file hashes in the built image matched the independently qualified
bundle. The image also passed the native VM boot plan check offline.

## Initial runtime installation

Run `install-runtime.sh` as root inside an owned Linux guest with no existing
`/nix`. Pass the absolute guest bundle directory followed by the trusted manifest,
archive and closure-list SHA-256 digests, the helper store root, and the helper
and library SHA-256 digests. Take these pins from the trusted build before copying
the package. The staged package requires root-owned, non-writable ancestry.

The installer verifies all seven roots and the helper and library in private OS
staging. It publishes the staged runtime with a same-filesystem rename and
checks the published inode. The pinned Ubuntu coreutils supports `mv --no-copy`,
so a failed rename preserves the private stage. In a disposable Ubuntu
container, a fresh install ran the helper. Wrong binary pins, writable ancestry,
and repeat installation were rejected. Two bind mounts on the same device
returned a cross-device error and preserved the source. The packaged installer
also refused the existing boot runtime in the VM image itself.

For a retained runtime, pass `--verify` before the same trusted arguments.
Verification binds the original installation seal and checks every path in
`/nix/store` against the archive, including file contents, permissions, ownership
and symlink targets. The isolated Ubuntu test rejected a changed seal, an extra
path and a library byte change with the original size and timestamp. The
retained runtime verified again after the test fixture restored those bytes.

## Isolated Linux proof

The pinned ARM64 bundle was **37,985,065 bytes** and contained **seven Nix store
roots**. It extracted into a separate network-disabled Ubuntu container that
started without `/nix`. The archive checksum, extracted store roster, helper and
DuckDB library digests matched the manifest. The ELF loader resolved its libraries
from the extracted closure. The helper returned its expected usage error for an
invalid invocation, verified two inventories and exported an exact two-row CSV.
All four successful recovery and export receipts matched the expected compiled
source digests.

## QEMU and ZFS proof

An isolated ARM64 Ubuntu 24.04.5 QEMU guest used Linux 6.8.0-147 and ZFS 2.2.2.
The guest started without `/nix` and with two owned virtual disks in a ZFS
mirror. After a two-row checkpoint, the writer committed a third row and exited
without closing DuckDB. The source database and nonempty WAL were hashed before
cloning.

Two fresh ZFS clones each recovered and exported all **three rows** with the
same exact **61-byte CSV**. Both read-only clones rejected writes with
`Read-only file system`. On the first clone, the guest's `lab` user could
read the private CSV after ownership transferred with modes 0700/0600 preserved.
On the second, `lab` owned only the fresh clone and ran recovery and export
directly. It retrieved the CSV by SCP with those same private modes. All four
native receipts matched the installed package. The original database and WAL
hashes and ownership matched before and after both trials.

The first 180-second boot wait expired. The same VM later reached readiness.
The first CLI check expected a stderr prefix the helper did not emit. The
corrected check verified the installed bundle before creating either clone.
The final mirror reported zero read, write or checksum errors. The trial's
container, volume, image tag and generated SSH key were removed.
A second isolated QEMU guest ran the installer from the optional image and
verified the existing runtime with `--verify`. The install command rejected a
repeat. The unprivileged helper then exported the same three rows from a fresh
read-only ZFS clone. The original database and WAL digests and ownership
matched afterward.

The opt-in clone dispatcher ran against this installed guest. A wrong boot ID
and an active primary service both failed before creating a snapshot or clone.
The first export gate tried an unprivileged `zfs get`, which Ubuntu rejected.
The corrected gate checks the effective mount with `findmnt` in the same SSH
session before running the helper. It then recovered and exported **three
rows** as `lab`. The original database and WAL bytes and modes matched, and no
archive helper was left running. The default archive controller still uses the
Python helper.

## Optional archive controller

After promotion, use `make verify-archives ARCHIVE_RUNTIME=cpp` with the same
`RESULTS_DIR` and workload settings. The controller launches the checked local
image by ID. It binds the root-side install or verification and subsequent pool
import to the fenced guest boot. It transfers the bundle over SSH to a root-only
directory, with all five file digests checked in the guest before the installer
runs. The guest keeps the sealed installed runtime for the next verification.
After verifying, the controller removes only its checked temporary upload and
retains the receipts. A failed verification keeps the upload for diagnosis.

The Compose-built image installed the **37,985,065-byte** bundle once and
verified it on two consecutive transfers in a network-disabled Ubuntu control.
The control used the real installer and shell commands, with SSH and the
service check substituted locally. Both successful uploads were removed. An
active service rejected preparation before upload, and an unrelated `/nix`
store blocked installation and preserved the failed upload. The independent
QEMU clone and process-fencing checks above exercised the native guest path.

The complete two-guest lifecycle with this opt-in route remains unrun. The
original full lifecycle, quoted in the example README, used the Python exporter.

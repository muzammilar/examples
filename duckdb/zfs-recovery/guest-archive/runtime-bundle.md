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

The optional VM image target puts these four files in `/opt/lab/guest-archive/`.

```bash
docker build --platform linux/arm64 -f vm/Dockerfile --target native-archive-runtime .
```

All four file hashes in the built image matched the independently qualified
bundle. The image also passed the native VM boot plan check offline.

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
The normal archive controller still needs a no-replace installation and retained
runtime verification policy before enabling the helper.

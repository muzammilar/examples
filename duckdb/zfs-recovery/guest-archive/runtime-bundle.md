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

## Isolated Linux proof

The pinned ARM64 bundle was **37,985,065 bytes** and contained **seven Nix store
roots**. It extracted into a separate network-disabled Ubuntu container that
started without `/nix`. The archive checksum, extracted store roster, helper and
DuckDB library digests matched the manifest. The ELF loader resolved its libraries
from the extracted closure. The helper returned its expected usage error for an
invalid invocation, verified two inventories and exported an exact two-row CSV.
All four successful recovery and export receipts matched the expected compiled
source digests.

The remaining gate is installation and readback in the actual QEMU/ZFS guest.
That gate needs a guest-owned install location, verification of any preexisting
runtime paths, caller checks against the installed binary and source digests, and
readback across an actual read-only ZFS clone under the lab's normal ownership.

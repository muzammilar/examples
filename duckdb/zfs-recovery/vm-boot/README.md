# Staged native VM boot controller

This component ports `../vm/boot.py` to C++20. The active Dockerfile and Python
entry point remain unchanged. No QEMU, Docker image or VM has been started for
this component; its runtime is **unqualified** and earns zero retired Python
lines. The original boot script's frozen size is 127 lines.

From the repository root:

```sh
EXAMPLES_LOAD_DOTENV=0 nix develop --command make -C duckdb/zfs-recovery native-boot-check
```

This builds with LLVM 22.1.8 and runs only local files, synthetic metadata and
owned helper processes. Generated files stay under this example's `.build/`.

| Source | Responsibility |
|---|---|
| `boot.hpp`, `boot.cpp` | Configuration/argv, regular-file state inventory, image metadata validation, exclusive ownership and Linux boot preparation; reuse host console supervision |
| `main.cpp` | Fixed container paths, `NODE`/`DISK_GIB` parsing, read-only `--plan`, Linux-only `--run` |
| `boot_test.cpp` | Invalid config/path/retained-state tests, lock contention and local helper shutdown fencing |
| `CMakeLists.txt` | CMake target and CTest; reuse the same example's frozen host process/journal libraries |
| `linux-build.nix` | Pinned LLVM 22 ARM64 Linux package definition, limited source inventory |
| `docker-build.md` | Future integration into the existing Dockerfile; runtime closure and qualification gates |

## Behavior and ownership

The pure plan preserves the original four `qemu-img create` commands and QEMU
argv: TCG, two vCPUs, 1536 MiB guest RAM, 12 GiB OS overlay, three 8–64 GiB data
images, stable virtio serials, existing private-network SSH/Quack/QMP listeners
and `cache=none`. Offline AST-expression comparison against the preserved Python
source confirms exact disk-create and QEMU argv parity. Cloud-init retains the
same lab user, authorized public key, guest-local ZFS load and readiness marker.
No host ZFS/module/device access is introduced.

The runtime only accepts `ducklab-primary` and `ducklab-standby`; its CLI paths
are fixed to `/state`, `/keys/id_ed25519.pub`, `/opt/base.qcow2` and the existing
QEMU firmware. It requires an owned state directory that is not writable by other
users/groups. A separate supervisor holds an exclusive `flock` through the
QEMU process lifetime; the lock descriptor closes in the spawned QEMU child.
This avoids relying on QEMU preserving an unrelated inherited lock descriptor.

Named disks, seed and metadata must be nonempty regular files owned by the
runtime uid, without extra hard links. Symlinks, including parent symlinks,
are rejected. Native image-info verification requires qcow2, the declared
virtual sizes, the expected OS backing file/format and no data backing chains.
It never uses `qemu-img -U`, repair, resize, convert, destructive cleanup, host
devices or privileged operations. [QEMU documents that image tools must not modify
an active image](https://www.qemu.org/docs/master/tools/qemu-img.html).

Fresh initialization publishes the original `{version:2,disk_gib:...}` layout
only after all artifacts exist and are synced. Any partial setup fails closed;
files and command evidence remain intact. Retained setup verifies every required
artifact, layout, node and cloud-init/public-key identity, then reuses every disk
without recreate or resize. Native command stdout/stderr/results and boot
`before.json`, `prepared.json`, `vm-exit.json` or `failure.json` remain under a
fresh `/state/native-boot-<id>/` directory. `prepared.json` describes file/argv
preparation, not guest health. Earlier failure state is never reset into a pass.

The shared host controller observes SIGTERM/SIGINT continuously across
preparation and console supervision. Either requests SIGTERM for the owned QEMU
process group, followed by SIGKILL after the shutdown grace, and returns status
130. It also fences surviving descendants on normal or nonzero leader exit.
The leader remains unreaped until the group has no live members; ownership stays
locked throughout. Kernel-uninterruptible waits or unverifiable group membership
can therefore hold shutdown indefinitely. Normal QMP exit remains the ordinary
container exit path. No separate VM signal handler or group-fencing copy exists.

## Executed controls and remaining gaps

Offline LLVM 22.1.8 builds and all four CTests passed on ARM64 macOS. Controls
cover 8/64 GiB boundaries, invalid/overflowing sizes, role/path rejection, partial
retained state, layout/node/key drift, hard links, symlinks to files/devices and
symlinked parents, unsafe state permissions, changed image format/size/backing,
exclusive lock contention and reacquisition. A generated local helper's growing
heartbeat proves it ran; termination proves its ignoring descendant stops even
when the leader exits first. Original QEMU and create argv parity also passes.

These are local ownership/configuration controls. Linux package construction,
qemu-img output compatibility, actual sparse allocation, cloud-localds output,
fresh/retained boots, repeated setup, container PID1/signal/QMP behavior and
real cross-process disk fencing are unrun. An old Python/QEMU owner does not
participate in the new advisory lock; native locking alone cannot fence it.
Integration must preserve Compose ownership checks and independently stop/verify
that owner before migration. QEMU native image locking also needs live proof;
this component never bypasses it.

The staged Linux `--run` branch has compiled as C++ source but has not executed.
macOS binaries refuse `--run` before inspecting state. Source hashes, binary and
runtime closure provenance, CPU/memory/I/O observations and the original complete
recovery/archive/teardown tests are required before changing the live entry point.
No benchmark, recovery pass, data-loss guarantee or Python retirement is claimed.

The opt-in host check now includes normal/nonzero leader exits with live ignoring
descendants, SIGINT/SIGTERM shutdown and preparation-to-console interruption
handoff. Each signal control runs in its own subprocess because the shared
controller interruption flag intentionally cannot be cleared. Linux packaging
still disables tests; a separate Linux builder check must configure with
`-DBUILD_TESTING=ON` and run CTest before any runtime integration.

Boot preparation uses `GroupStop::required` for bounded qemu-img/cloud-localds
execution: a timeout still terminates the command, but return and exception
unwinding wait for proven group stop before releasing disk ownership. This can
wait indefinitely and does not establish remote/guest cancellation. The ordinary
host command path keeps its existing bounded policy. Retained seed.img is checked
as an owned nonempty regular file; its contents are not cryptographically bound
to the checked user-data/meta-data sidecars. That remains a qualification gap.

After safe state ownership and fresh per-run evidence creation, base/firmware and
retained-inventory failures are recorded in `failure.json`. Configuration, lock
or evidence-directory failures before that safe boundary appear on stderr only.
`vm-exit.json` records `supervisor_exit_status` after process-group stop/direct
child reap; it does not describe a later controller interruption or guest outcome.

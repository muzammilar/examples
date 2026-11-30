# Staged native VM boot controller

This component ports `../vm/boot.py` to C++20. The active Dockerfile and Python
entry point remain unchanged. The compiled Linux binary passed offline checks
and `--plan`. The pinned runtime pilot passed fresh and retained QEMU boot,
then the two-guest functional recovery matrix. The original Python boot script
remains the default. [Two-guest pilot results](../reports/NATIVE_VM_TWO_GUEST_RECOVERY.json)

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
| `linux-check.sh` | Disposable Docker builder, targeted CTest run and binary provenance |
| `docker-build.md` | Build usage and remaining runtime integration |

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
runtime uid, without extra hard links. The runtime rejects symlinks, including
parent symlinks. The argument-only `--plan` validates path syntax without
opening or inspecting the target files. On boot, OpenSSH `ssh-keygen` validates
the copied Ed25519 public key before creating disks. Native image-info
verification requires qcow2, the declared virtual sizes, the expected OS
backing file and format, and no data backing chains.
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

The one-guest runtime smoke exercised qemu-img output, cloud-localds, fresh
and retained boot, native ownership fencing, QMP and PID 1 signals. The legacy
Python owner does not participate in the advisory lock. In a separate isolated
handoff probe, QEMU's
image lock blocked the native contender while the legacy guest was running.
Once QMP stopped the legacy guest, the native boot opened the same four disks
and reached QMP readiness. Integration must verify the old owner is stopped
before migration. [Handoff and key-preflight evidence](../reports/NATIVE_VM_LEGACY_LOCK.json)

The Linux suite exercises both invalid-key syntax and a text-shaped Ed25519
key with invalid encoded bytes. Both fail before disk creation. macOS binaries
refuse `--run` before inspecting state. The two-guest pilot used the earlier
boot binary recorded in its report. The current single-snapshot key change
passed offline tests. Qualify that revision in the packaged runtime before
switching the default entry point.

The opt-in host check now includes normal/nonzero leader exits with live ignoring
descendants, SIGINT/SIGTERM shutdown and preparation-to-console interruption
handoff. Each signal control runs in its own subprocess because the shared
controller interruption flag intentionally cannot be cleared.

The pinned ARM64 Linux builder recorded four passing CTests and an ELF64 AArch64
binary with eight runtime closure paths, including the binary's package. The
first run failed one test when argument planning checked the builder's `/usr/share`
symlink. The rerun separates argument planning from runtime filesystem checks and
confirms invalid keys are rejected before disk creation. [Build instructions](docker-build.md) · [Validation report](../reports/NATIVE_VM_BOOT_LINUX.json)

The network-disabled Ubuntu smoke used two container CPUs, a 3 GiB container
limit and one 1,536 MiB QEMU guest. A concurrent native contender exited `1`
without obtaining the volume lock. QMP stopped the original container with
exit `0`. Its restart retained all four disk identities and read back the synced
guest marker. SIGTERM exited `130` with a reaped-child receipt, using a 25 s
Docker stop timeout. The pilot containers, dedicated volume, generated key and
temporary image tags were removed after evidence capture. [Runtime report](../reports/NATIVE_VM_BOOT_RUNTIME_SMOKE.json)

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

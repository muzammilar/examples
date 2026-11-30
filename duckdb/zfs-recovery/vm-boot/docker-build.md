# ARM64 Linux build and runtime integration

Keep one runtime Dockerfile: `../vm/Dockerfile`. Its original Ubuntu image,
cloud-image checksum, ZFS packages, DuckDB/Quack extension checksums and Python
entry point remain unchanged until separate review and live qualification.
The build check runs in a separate, disposable Linux container.

`linux-build.nix` pins the same nixpkgs revision and NAR hash as the repository's
lock, selects `llvmPackages_22.stdenv`, and declares CMake, nlohmann JSON,
OpenSSL 3 and OpenSSH. It builds the ARM64 Linux binary and the four CTest
targets with one compiler job, runs the tests, then installs the boot binary.
Its [Nix fileset](https://nixos.org/manual/nixpkgs/unstable/#sec-fileset-toSource)
contains `vm-boot/`, `host-control/` and `recovery-audit/` from this example;
no sibling lab, host `.build/`, VM disk, witness or user configuration is input.
From the example directory, use the Unix socket for the local Docker daemon.

```sh
make native-boot-linux-check
```

Set `VM_BOOT_DOCKER_HOST=unix:///absolute/path/to/docker.sock` if the daemon
uses a different socket. The target uses the [official Nix Docker
image](https://nix.dev/manual/nix/2.34/installation/installing-docker), pinned by
ARM64 registry digest in `linux-check.sh`. It mounts the three source directories
read-only and uses an empty Docker CLI config. Nix's nested sandbox is disabled
inside this isolated builder. The target prints the ELF header, interpreter and
dynamic dependencies, the output derivation and binary SHA-256, and the runtime
closure. It also runs the installed binary's read-only `--plan` command.

The local smoke built the existing Ubuntu recipe, verified the eight-path
closure archive and added it in a separate child image with `/nix/store` paths
preserved. The child inherited the Python entry point. Only the isolated
one-guest pilot selected `/opt/lab/ducklab-vm-boot --run`. The export initially
failed because the minimal Nix image lacked `sed`. POSIX path conversion and
pinned GNU tar produced the verified bundle on retry. [Smoke report](../reports/NATIVE_VM_BOOT_RUNTIME_SMOKE.json)

Future integration of the native path should preserve the existing Dockerfile's
default build behavior.

1. Use the pinned ARM64 builder and the same test-enabled Nix derivation.
2. Export the executable's complete Nix runtime closure (the result and
   `nix-store --query --requisites`), preserving its `/nix/store/...` paths.
   Copy that closure and executable into the existing Ubuntu runtime image.
   The executable's interpreter and RUNPATH rely on those paths. Keep the
   existing QEMU, ZFS and DuckDB artifacts. Record the licenses and source
   availability for the exact runtime closure before distributing an image.
3. Exercise the full two-guest recovery path on isolated volumes. The separate
   legacy-owner probe confirmed that QEMU refuses the native contender while
   the Python owner is active and reopens all four disks after that owner stops.
   Keep the original externally witnessed data.
4. Change the entry point to `/opt/lab/ducklab-vm-boot --run` only after review,
   fresh and retained boot validation, effective resource/config readback and the
   full recovery/archive/teardown workflow. Keep the former Python source and
   historical source hashes until the parent's explicit retirement step.

## Two-guest pilot

The pilot loaded the native child image locally and applied a Compose override
to `primary` and `standby`. Both used
`entrypoint: ["/opt/lab/ducklab-vm-boot", "--run"]` and `stop_grace_period: 25s`.
The lab network was internal. The tools image came from the original Dockerfile
with `--build-arg LOCAL_UID="$(id -u)"`. The first tools build used the default
UID and SSH refused to run. Rebuilding the tools image at the host UID fixed
provisioning with the same two guests and volumes.

The pilot started its prebuilt guest image with
`docker compose up -d --wait primary standby`. The default `make docker-up`
would rebuild the guest tag from the Python-entrypoint Dockerfile.
The same `COMPOSE_FILE` override went into every nested command. The pilot ran
`make up` and `make test` with `ROWS=200000 BATCH_ROWS=2000 BATCH_DELAY_MS=2000
CLIENTS=4 DISK_GIB=8`. It replayed the archive, verified both owners stopped
after `make down`, and passed the teardown guard before removing the pilot's
project resources and key. [Pilot provenance and results](../reports/NATIVE_VM_TWO_GUEST_RECOVERY.json)

The native supervisor remains container-side. Only the existing cloud-init
configuration and Python DuckDB artifacts enter guests; no host Mach-O executable
or host credentials are copied. No additional privilege, device mount, Docker
socket, host ZFS/module loading or cloud endpoint is required.

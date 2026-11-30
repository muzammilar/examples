# Linux Docker build design — pending integration

Keep one runtime Dockerfile: `../vm/Dockerfile`. Its original Ubuntu image,
cloud-image checksum, ZFS packages, DuckDB/Quack extension checksums and Python
entry point remain unchanged until separate review and live qualification.
This document is a build design, not an executed Docker build.

`linux-build.nix` pins the same nixpkgs revision and NAR hash as the repository's
lock, selects `llvmPackages_22.stdenv`, and declares CMake, nlohmann JSON and
OpenSSL 3. It compiles only `ducklab-vm-boot` for `aarch64-linux`, with one job.
Its [Nix fileset](https://nixos.org/manual/nixpkgs/unstable/#sec-fileset-toSource)
contains `vm-boot/`, `host-control/` and `recovery-audit/` from this example;
no sibling lab, host `.build/`, VM disk, witness or user configuration is input.
The derivation has been syntax-checked and evaluated successfully for ARM64 Linux;
a Linux build remains unrun.

Future integration should add a builder stage to the **existing** Dockerfile:

1. Select and checksum-pin a maintained ARM64 Linux Nix builder image. Do not
   invent a digest or accept a floating image. This builder-image pin remains
   unresolved; no Docker image was pulled for this change.
2. Copy only these three source components into that stage and run
   `nix-build vm-boot/linux-build.nix --no-out-link`. The default target is
   ARM64 Linux; a macOS build is not a substitute.
3. Inspect the executable with native `file`/`readelf`; require ARM64 ELF.
   Record the derivation, compiler, executable SHA256 and runtime closure.
4. Export the executable's complete Nix runtime closure (the result and
   `nix-store --query --requisites`), preserving its `/nix/store/...` paths.
   Copy that closure and executable into the existing Ubuntu runtime image.
   Copying only the ELF is insufficient because its interpreter/RPATH refer to
   that closure. Do not replace the runtime's existing QEMU/ZFS/DuckDB artifacts.
5. Leave the existing Python entry point active first. Build and run the native
   offline tests inside the Linux builder; then qualify native `--plan` and the
   runtime/retained/fencing cases against isolated new volumes. Preserve both
   native boot failures and the original externally witnessed data.
6. Change the entry point to `/opt/lab/ducklab-vm-boot --run` only after review,
   fresh and retained boot validation, effective resource/config readback and the
   full recovery/archive/teardown workflow. Keep the former Python source and
   historical source hashes until the parent's explicit retirement step.

The native supervisor remains container-side. Only the existing cloud-init
configuration and Python DuckDB artifacts enter guests; no host Mach-O executable
or host credentials are copied. No additional privilege, device mount, Docker
socket, host ZFS/module loading or cloud endpoint is required.

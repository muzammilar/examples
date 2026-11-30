#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
socket=${VM_BOOT_DOCKER_HOST:-unix:///var/run/docker.sock}
case "$socket" in
    unix:///*) test -S "${socket#unix://}" ;;
    *) echo 'VM_BOOT_DOCKER_HOST must name a local Unix Docker socket' >&2; exit 1 ;;
esac

build="$root/.build/vm-boot-linux"
for directory in "$root/.build" "$build" "$root/vm-boot" "$root/host-control" "$root/recovery-audit"; do
    if [ -L "$directory" ]; then
        echo "Refusing linked VM boot source or build directory: $directory" >&2
        exit 1
    fi
done
mkdir -p "$build"
docker_config=$(mktemp -d "$build/docker-config.XXXXXXXX")
trap 'rmdir "$docker_config"' 0

image=nixos/nix:2.34.9-arm64@sha256:70f0c963e96e9ea584c0bc29584c6daacd0d1f762a2e36a00bab5a8ddb146aff
env -i PATH="$PATH" docker --config "$docker_config" --host "$socket" run \
    --rm --platform linux/arm64 --cpus 2 --memory 5g \
    --label com.muzammilar.example=duckdb-zfs-vm-boot-linux \
    --mount "type=bind,src=$root/vm-boot,dst=/source/vm-boot,readonly" \
    --mount "type=bind,src=$root/host-control,dst=/source/host-control,readonly" \
    --mount "type=bind,src=$root/recovery-audit,dst=/source/recovery-audit,readonly" \
    --env AWS_EC2_METADATA_DISABLED=true --entrypoint /bin/sh "$image" -ec '
        uname -m
        nix --version
        output=$(nix-build /source/vm-boot/linux-build.nix --no-out-link \
            --option sandbox false --max-jobs 1 --option cores 1)
        printf "Output %s\n" "$output"
        nix-store --query --deriver "$output"
        sha256sum "$output/bin/ducklab-vm-boot"
        nix-store --query --requisites "$output"
        NODE=ducklab-primary DISK_GIB=16 "$output/bin/ducklab-vm-boot" --plan
    '

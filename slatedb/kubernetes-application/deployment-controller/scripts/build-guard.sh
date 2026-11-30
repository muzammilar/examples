#!/bin/sh
# Cargo writes before controller startup; validate its standard write ancestry.
set -eu
root=$(pwd -P)
cargo_home_path=${CARGO_HOME:-$root/.build/cargo-home}
cargo_target_path=${CARGO_TARGET_DIR:-$root/.build/controller}
guard_directory() {
    candidate=$1
    case "$candidate" in /*) ;; *) echo "Cargo paths must be absolute: $candidate" >&2; exit 1;; esac
    while :; do
        if [ -L "$candidate" ] || { [ -e "$candidate" ] && [ ! -d "$candidate" ]; }; then
            echo "Refuse linked or non-directory Cargo ancestry: $candidate" >&2
            exit 1
        fi
        [ "$candidate" = / ] && break
        candidate=$(dirname "$candidate")
    done
}
for suffix in registry registry/index registry/cache registry/src git git/db git/checkouts; do
    guard_directory "$cargo_home_path/$suffix"
done
for profile in debug release; do
    guard_directory "$cargo_target_path/$profile"
    for suffix in build deps examples incremental .fingerprint; do
        guard_directory "$cargo_target_path/$profile/$suffix"
    done
done

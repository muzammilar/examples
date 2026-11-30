#!/bin/sh
# Cargo writes before controller startup, so validate its configured ancestry here.
set -eu
root=$(pwd -P)
repo=$(cd ../.. && pwd -P)
guard_directory() {
    path=$1
    case "$path" in /*) ;; *) echo "Cargo paths must be absolute: $path" >&2; exit 1;; esac
    while :; do
        if [ -L "$path" ] || { [ -e "$path" ] && [ ! -d "$path" ]; }; then
            echo "Refuse linked or non-directory Cargo ancestry: $path" >&2
            exit 1
        fi
        [ "$path" = / ] && break
        path=$(dirname "$path")
    done
}
guard_directory "${CARGO_HOME:-$repo/.build/cargo-home}/registry"
guard_directory "${CARGO_HOME:-$repo/.build/cargo-home}/git"
guard_directory "${CARGO_TARGET_DIR:-$root/.build/controller-target}/debug"

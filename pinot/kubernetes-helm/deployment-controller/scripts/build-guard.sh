#!/bin/sh
# Cargo writes before controller startup: guard the complete configured ancestry.
set -eu
root=$(pwd -P)
repo=$(cd ../.. && pwd -P)
if [ "${CARGO_HOME:-$repo/.build/cargo-home}" != "$repo/.build/cargo-home" ] || [ "${CARGO_TARGET_DIR:-$root/.build/controller-target}" != "$root/.build/controller-target" ]; then
  echo "Cargo cache/target must stay in the declared example/repository build space" >&2
  exit 1
fi
for path in "$repo/.build" "$repo/.build/cargo-home" "$repo/.build/cargo-home/registry" "$repo/.build/cargo-home/git" "$root/.build" "$root/.build/controller-target" "$root/.build/controller-target/debug" "$root/deployment-controller" "$root/deployment-controller/src"; do
  if [ -L "$path" ]; then
    echo "Refuse symlink in Cargo build/cache ancestry: $path" >&2
    exit 1
  fi
  if [ -e "$path" ] && [ ! -d "$path" ]; then
    echo "Cargo build/cache ancestor is not a directory: $path" >&2
    exit 1
  fi
done

#!/bin/sh
# Materialize only this tracked Rust source link into this lab's build space.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
repository=$(CDPATH= cd -- "$root/../.." && pwd -P)
source=$root/rust-s3-workload
[ -L "$source" ] && [ "$(readlink "$source")" = ../../object-storage/s3-workload ] || {
    echo 'Rust source must be the tracked in-repository link' >&2; exit 1;
}
source=$(CDPATH= cd -- "$source" && pwd -P)
[ "$source" = "$repository/object-storage/s3-workload" ] || exit 1
[ ! -L "$root/.build" ] || { echo 'Refusing symlinked build parent' >&2; exit 1; }
mkdir -p "$root/.build"
build=$(CDPATH= cd -- "$root/.build" && pwd -P)
[ "$build" = "$root/.build" ] || exit 1
target=$build/rust-s3-workload
# All ancestors are canonical and the only generated child is disjoint from source.
case "$source/" in "$target/"*) echo 'Build overlaps tracked source' >&2; exit 1;; esac
case "$target/" in "$source/"*) echo 'Build overlaps tracked source' >&2; exit 1;; esac
if [ -e "$target" ] || [ -L "$target" ]; then
    [ -d "$target" ] && [ ! -L "$target" ] && [ "$(CDPATH= cd -- "$target" && pwd -P)" = "$target" ] || {
        echo 'Refusing unexpected generated context' >&2; exit 1;
    }
    rm -rf -- "$target"
fi
mkdir "$target"
if [ -n "$(find "$source/src" "$source/tests" -type l -print)" ]; then
    echo 'Unexpected symlink inside Rust source' >&2; exit 1
fi
(
    cd "$source"
    { printf '%s\n' Cargo.toml Cargo.lock Dockerfile .dockerignore; find src tests -type f -print; } |
    while IFS= read -r file; do
        [ -f "$source/$file" ] && [ ! -L "$source/$file" ] || { echo 'Unexpected Rust source type' >&2; exit 1; }
        mkdir -p "$target/$(dirname -- "$file")"
        ln "$source/$file" "$target/$file" 2>/dev/null || cp -p "$source/$file" "$target/$file"
    done
)
config=$build/rust-docker-config
[ ! -L "$config" ] || { echo 'Refusing symlinked private Docker config' >&2; exit 1; }
mkdir -p "$config"
if [ -e "$config/config.json" ]; then
    [ -f "$config/config.json" ] && [ ! -L "$config/config.json" ] && [ "$(cat "$config/config.json")" = '{}' ] || {
        echo 'Unexpected private Docker configuration' >&2; exit 1;
    }
else
    (set -C; printf '{}\n' > "$config/config.json")
fi
# Docker Desktop may install Compose only as a user CLI plugin. Expose that
# executable alone, never the user's auth/context configuration.
plugins=$config/cli-plugins
[ ! -L "$plugins" ] || { echo 'Refusing symlinked plugin directory' >&2; exit 1; }
mkdir -p "$plugins"
plugin=$(command -v docker-compose || true)
if [ -n "$plugin" ]; then
    case "$plugin" in /*) ;; *) echo 'Compose executable must have an absolute path' >&2; exit 1;; esac
    [ -x "$plugin" ] || exit 1
    if [ -e "$plugins/docker-compose" ] || [ -L "$plugins/docker-compose" ]; then
        [ -L "$plugins/docker-compose" ] && [ "$(readlink "$plugins/docker-compose")" = "$plugin" ] || { echo 'Unexpected private Compose plugin' >&2; exit 1; }
    else
        ln -s "$plugin" "$plugins/docker-compose"
    fi
fi
for entry in "$config"/* "$config"/.[!.]* "$config"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    case "$entry" in "$config/config.json"|"$plugins") ;; *) echo 'Unexpected private Docker config entry' >&2; exit 1;; esac
done
for entry in "$plugins"/* "$plugins"/.[!.]* "$plugins"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    [ "$entry" = "$plugins/docker-compose" ] || { echo 'Unexpected private Docker plugin' >&2; exit 1; }
done
[ ! -L "$build/rust-s3-workload.sha256" ] || { echo 'Refusing symlinked build inventory' >&2; exit 1; }
[ ! -e "$build/rust-s3-workload.sha256" ] || [ -f "$build/rust-s3-workload.sha256" ] || exit 1
inventory=$(mktemp "$build/rust-source.XXXXXX")
(
    cd "$target"
    find . -type f -print | LC_ALL=C sort |
    while IFS= read -r file; do
        if command -v sha256sum >/dev/null 2>&1; then sha256sum "$file"; else shasum -a 256 "$file"; fi
    done
) > "$inventory"
mv -f -- "$inventory" "$build/rust-s3-workload.sha256"
printf 'Prepared %s\n' "$target"

#!/usr/bin/env bash
# Optional initial install only. The caller owns the guest and pins every digest.
set -euo pipefail
umask 077
export LC_ALL=C

fail() { echo "guest archive install: $*" >&2; exit 1; }
sha() { sha256sum "$1" | cut -d ' ' -f 1; }
check_sha() { [[ ${#2} == 64 && $2 != *[!0-9a-f]* && $(sha "$1") == "$2" ]] || fail "digest mismatch: $1"; }
no_links() {
    local path=$1
    [[ $path == /* ]] || fail "expected absolute path"
    while [[ $path != / ]]; do
        [[ ! -L $path ]] || fail "linked path: $path"
        path=${path%/*}; [[ -n $path ]] || path=/
    done
}
root_owned() {
    local path=$1 mode canonical
    canonical=$(realpath -e -- "$path")
    [[ $path == "$canonical" ]] || fail "expected a canonical, unlinked input: $path"
    while :; do
        [[ $(stat -c %u -- "$path") == 0 ]] || fail "input is not root-owned: $path"
        mode=$(stat -c %a -- "$path")
        (( (8#$mode & 0022) == 0 )) || fail "writable input: $path"
        [[ $path != / ]] || break
        path=${path%/*}
        path=${path:-/}
    done
}

# Read-only content validation is separate so it can be exercised offline.
verify_bundle() {
    local bundle=$1 manifest_sha=$2 archive_sha=$3 roots_sha=$4 helper=$5
    local roots archive_roots root name
    no_links "$bundle"
    [[ -d $bundle ]] || fail "missing bundle directory"
    for name in manifest.json runtime.tar.gz runtime-closure.txt; do
        [[ -f $bundle/$name && ! -L $bundle/$name ]] || fail "nonregular bundle input"
    done
    check_sha "$bundle/manifest.json" "$manifest_sha"
    check_sha "$bundle/runtime.tar.gz" "$archive_sha"
    check_sha "$bundle/runtime-closure.txt" "$roots_sha"
    [[ $helper =~ ^/nix/store/[a-z0-9]{32}-ducklab-guest-archive-[a-zA-Z0-9.+_-]+$ ]] || fail "invalid helper root"
    roots=$(cat "$bundle/runtime-closure.txt")
    [[ $(printf '%s\n' "$roots" | wc -l | tr -d ' ') == 7 ]] || fail "expected seven runtime roots"
    while IFS= read -r root; do
        [[ $root =~ ^/nix/store/[a-z0-9]{32}-[a-zA-Z0-9.+_-]+$ ]] || fail "invalid runtime root"
    done <<< "$roots"
    [[ $(printf '%s\n' "$roots" | LC_ALL=C sort -u) == "$roots" ]] || fail "duplicate or unsorted runtime roots"
    grep -Fxq "$helper" "$bundle/runtime-closure.txt" || fail "helper absent from closure"
    archive_roots=$(tar --list --gzip --file "$bundle/runtime.tar.gz" | awk -F/ '
        NF < 3 || $1 != "nix" || $2 != "store" || $3 == "" {exit 1}
        {for (i=3;i<=NF;i++) if ($i == "." || $i == "..") exit 1;
         print "/nix/store/" $3}' | LC_ALL=C sort -u)
    [[ $archive_roots == "$roots" ]] || fail "archive roots differ from pinned closure"
}

verify_installed() {
    local bundle=$1 helper=$5 seal=/nix/.ducklab-archive-runtime
    local expected_paths installed_paths path
    for path in /nix /nix/store "$seal" "$seal/manifest.json" "$seal/runtime-closure.txt" "$seal/expected.txt"; do
        root_owned "$path"
    done
    [[ -d /nix/store && -d $seal ]] || fail "missing runtime seal"
    for path in "$seal/manifest.json" "$seal/runtime-closure.txt" "$seal/expected.txt"; do
        [[ -f $path && $(stat -c %a "$path") == 444 ]] || fail "invalid runtime seal file: $path"
    done
    check_sha "$seal/manifest.json" "$2"
    check_sha "$seal/runtime-closure.txt" "$4"
    cmp "$seal/expected.txt" <(printf '%s\n' "$2" "$3" "$4" "$helper" "$6" "$7") || fail "installed runtime pins differ"
    expected_paths=$(tar --list --gzip --file "$bundle/runtime.tar.gz" | sed -e 's|^|/|' -e 's|/$||' | LC_ALL=C sort)
    installed_paths=$(find /nix/store -mindepth 1 -print | LC_ALL=C sort)
    [[ $installed_paths == "$expected_paths" ]] || fail "installed runtime inventory differs"
    tar --compare --gzip --file "$bundle/runtime.tar.gz" --directory /
    check_sha "$helper/bin/ducklab-archive" "$6"
    check_sha "$helper/lib/libduckdb.so" "$7"
    printf 'Verified retained guest archive runtime\n'
}

# Source and target must share a filesystem. Never copy over an existing root.
publish_nix() {
    local source=$1 target=$2 identity
    [[ ! -e $target && ! -L $target ]] || fail "existing runtime root; preserve it"
    identity=$(stat -c '%d:%i' -- "$source")
    [[ ${identity%:*} == "$(stat -c %d -- "$(dirname "$target")")" ]] || fail "cross-filesystem publication refused"
    mv --no-copy --no-clobber --no-target-directory "$source" "$target"
    [[ ! -e $source && -d $target && ! -L $target && $(stat -c '%d:%i' -- "$target") == "$identity" ]] || fail "runtime publication did not occur"
}

main() {
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    local verify=false
    if [[ ${1:-} == --verify ]]; then verify=true; shift; fi
    [[ $# == 7 ]] || fail "usage: [--verify] BUNDLE MANIFEST_SHA ARCHIVE_SHA ROOTS_SHA HELPER_ROOT BINARY_SHA LIB_SHA"
    [[ $(uname -s) == Linux && $(id -u) == 0 ]] || fail "requires the owned Linux guest root"
    local bundle=$1 helper=$5 base=/var/lib/ducklab-archive-runtime stage actual_roots name
    if ! $verify; then
        [[ ! -e /nix && ! -L /nix ]] || fail "existing /nix; initial installer never replaces or repairs it"
    fi
    root_owned "$bundle"
    for name in manifest.json runtime.tar.gz runtime-closure.txt; do root_owned "$bundle/$name"; done
    verify_bundle "$@"
    if $verify; then
        verify_installed "$@"
        return
    fi
    no_links "$base"
    if [[ ! -e $base ]]; then mkdir -m 0700 "$base"; fi
    [[ -d $base && $(stat -c %a "$base") == 700 ]] || fail "expected private install evidence directory"
    root_owned "$base"
    stage=$(mktemp -d "$base/install.XXXXXXXX")
    # No cleanup trap: partial installation evidence remains on every failure.
    printf '%s\n' "$2" "$3" "$4" "$helper" "$6" "$7" > "$stage/expected.txt"
    tar --extract --gzip --file "$bundle/runtime.tar.gz" --directory "$stage" --same-owner --same-permissions
    actual_roots=$(find "$stage/nix/store" -mindepth 1 -maxdepth 1 -printf '/nix/store/%f\n' | LC_ALL=C sort)
    [[ $actual_roots == "$(cat "$bundle/runtime-closure.txt")" ]] || fail "extracted runtime root roster differs"
    [[ -f $stage$helper/bin/ducklab-archive && ! -L $stage$helper/bin/ducklab-archive ]] || fail "nonregular installed helper"
    [[ -f $stage$helper/lib/libduckdb.so && ! -L $stage$helper/lib/libduckdb.so ]] || fail "nonregular installed library"
    check_sha "$stage$helper/bin/ducklab-archive" "$6"
    check_sha "$stage$helper/lib/libduckdb.so" "$7"
    mkdir -m 0755 "$stage/nix/.ducklab-archive-runtime"
    cp "$bundle/manifest.json" "$bundle/runtime-closure.txt" "$stage/expected.txt" "$stage/nix/.ducklab-archive-runtime/"
    chmod 0444 "$stage/nix/.ducklab-archive-runtime/"*
    chmod 0755 "$stage/nix" "$stage/nix/store"
    sync -f "$stage"
    publish_nix "$stage/nix" /nix
    sync -f /
    printf 'Installed initial guest archive runtime; evidence: %s\n' "$stage"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then main "$@"; fi

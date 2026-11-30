#!/bin/sh
# CMake writes before the controller can validate its generated paths.
set -eu
path=$1
case "$path" in /*) ;; *) echo "Build path must be absolute" >&2; exit 1;; esac
while :; do
    if [ -L "$path" ] || { [ -e "$path" ] && [ ! -d "$path" ]; }; then
        echo "Refuse linked or non-directory build ancestry: $path" >&2
        exit 1
    fi
    [ "$path" = / ] && break
    path=$(dirname "$path")
done

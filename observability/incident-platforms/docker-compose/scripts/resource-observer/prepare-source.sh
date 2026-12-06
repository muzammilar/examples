#!/bin/sh
# Materialize this tracked controller into a borrower's owned Cargo source tree.
# Copies isolate tracked source from edits/tools operating in the generated tree.
set -eu
expected_link=${1:?expected tracked link target required}
root=$(pwd -P)
repository=$(git rev-parse --show-toplevel)
source=$root/scripts/resource-observer
canonical=$repository/observability/incident-platforms/docker-compose/scripts/resource-observer
[ ! -L "$root/scripts" ] && [ -L "$source" ] && [ "$(readlink "$source")" = "$expected_link" ] || { echo 'Unexpected resource observer source link' >&2; exit 1; }
[ "$(cd "$source" && pwd -P)" = "$canonical" ] || { echo 'Resource observer source escaped its tracked path' >&2; exit 1; }
for path in "$canonical" "$canonical/src" "$canonical/tests"; do
  [ -d "$path" ] && [ ! -L "$path" ] || { echo 'Invalid resource observer source directory' >&2; exit 1; }
done
for directory in .build .build/resource-observer-source .build/resource-observer-source/src .build/resource-observer-source/tests .build/resource-observer; do
  path=$root/$directory
  [ ! -L "$path" ] || { echo 'Linked resource observer build ancestry' >&2; exit 1; }
  if [ -e "$path" ]; then [ -d "$path" ] || exit 1; else mkdir "$path"; fi
done
links=$(find "$root/.build/resource-observer-source" "$root/.build/resource-observer" -type l -print -quit)
[ -z "$links" ] || { echo 'Linked resource observer build contents' >&2; exit 1; }
files='Cargo.toml Cargo.lock src/lib.rs src/main.rs src/process.rs src/tests.rs tests/lifecycle.rs'
for file in $files; do
  original=$canonical/$file
  destination=$root/.build/resource-observer-source/$file
  [ -f "$original" ] && [ ! -L "$original" ] || { echo 'Missing regular resource observer source' >&2; exit 1; }
  [ ! -e "$destination" ] || [ -f "$destination" ] || { echo 'Unexpected materialized observer file type' >&2; exit 1; }
  temporary=$(mktemp "${destination}.next.XXXXXX")
  cat "$original" > "$temporary"
  mv "$temporary" "$destination"
done
# No generated tree is deleted. Refuse stale/foreign source rather than hiding it.
find "$root/.build/resource-observer-source" -type f | while IFS= read -r path; do
  relative=${path#"$root/.build/resource-observer-source/"}
  case " $files " in *" $relative "*) ;; *) echo "Unexpected observer source file: $relative" >&2; exit 1;; esac
done

#!/bin/sh
# Opt-in fresh Garage lifecycle; failure leaves the owned case and lab for inspection.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$root"
project=garage-s3-cluster
[ "${COMPOSE_PROJECT_NAME:-$project}" = "$project" ] || { echo 'Requires the Garage example project' >&2; exit 1; }
endpoint=${RUST_DOCKER_HOST:-unix:///var/run/docker.sock}
case "$endpoint" in unix:///*) ;; *) echo 'Requires an explicit local Unix Docker socket' >&2; exit 1;; esac
case_dir=${RUST_RESULTS_DIR:-results/rust-correctness}
suffix=${case_dir#results/rust-correctness}
case "$suffix" in ''|-*) ;; *) echo 'Case must be results/rust-correctness[-NAME]' >&2; exit 1;; esac
case "$suffix" in *[!A-Za-z0-9_-]*) echo 'Invalid case suffix' >&2; exit 1;; esac
[ "$case_dir" = "results/rust-correctness$suffix" ] || exit 1
python3 -I -S -c 'import sys; sys.exit(sys.version_info < (3, 11))' || {
    echo 'Rust correctness requires Python 3.11+ on PATH before any setup' >&2; exit 1;
}
for directory in config config/generated; do
    [ ! -L "$directory" ] || { echo 'Refusing symlinked Garage configuration' >&2; exit 1; }
done
[ ! -e config/generated ] && [ ! -L config/generated ] || {
    echo 'Requires config/generated to be absent; existing generated state is preserved' >&2; exit 1;
}
[ ! -L results ] || { echo 'Refusing symlinked results parent' >&2; exit 1; }
mkdir -p results
[ "$(CDPATH= cd -- results && pwd -P)" = "$root/results" ] || exit 1
[ ! -L .build ] || { echo 'Refusing symlinked build parent' >&2; exit 1; }
mkdir -p .build
lock=$root/.build/rust-correctness.lock
mkdir "$lock" || { echo 'Another or interrupted Rust case owns this lab; inspect before recovery' >&2; exit 1; }
trap 'rmdir "$lock"' EXIT
sh scripts/prepare_rust_workload.sh
# Every Docker invocation, including existing lifecycle helpers, receives only
# this explicit local endpoint, owned Compose file and private auth-free config.
exec env -i PATH="$PATH" DOCKER_HOST="$endpoint" DOCKER_CONFIG="$root/.build/rust-docker-config" \
    COMPOSE_FILE="$root/docker-compose.yml" COMPOSE_PROJECT_NAME="$project" \
    GARAGE_RUST_ROOT="$root" RUST_RESULTS_DIR="$case_dir" \
    S3_ACCESS_KEY=GK0123456789abcdef01234567 S3_SECRET_KEY=local-only-object-storage-secret-key \
    EXAMPLES_LOAD_DOTENV=0 COMPOSE_DISABLE_ENV_FILE=1 sh -eu <<'LOCAL_RUN'
run() {
cd "$GARAGE_RUST_ROOT"
project=garage-s3-cluster
case_dir=$RUST_RESULTS_DIR
trap 'rmdir "$GARAGE_RUST_ROOT/.build/rust-correctness.lock"' EXIT
compose() { docker compose --project-name "$project" "$@"; }
# Read-only checks precede the first Docker mutation. Never reuse an old lab/image.
label=com.docker.compose.project=$project
containers=$(docker ps -aq --filter "label=$label")
volumes=$(docker volume ls -q --filter "label=$label")
networks=$(docker network ls -q --filter "label=$label")
[ -z "$containers$volumes$networks" ] || { echo 'Garage resources already exist; refusing reuse' >&2; exit 1; }
# Labels can be absent on a colliding name. Inspect globals without mutating them.
container_names=$(docker ps -a --format '{{.Names}}')
volume_names=$(docker volume ls --format '{{.Name}}')
network_names=$(docker network ls --format '{{.Name}}')
set -f
for name in $container_names $volume_names $network_names; do
    case "$name" in "$project"|"$project-"*|"$project"_*) echo "Existing Garage resource name preserved: $name" >&2; exit 1;; esac
done
for tag in "$project-tools:dev" "$project-rust-s3-workload:dev"; do
    image=$(docker image ls -q "$tag")
    [ -z "$image" ] || { echo "Existing build tag preserved: $tag" >&2; exit 1; }
done
mkdir "$case_dir"  # Exclusive: existing evidence is never truncated or reused.
mkdir "$case_dir/evidence"
set -C
trap 'rmdir "$GARAGE_RUST_ROOT/.build/rust-correctness.lock"; echo "Case retained at $case_dir (failure does not reset the lab)" >&2' EXIT
cp .build/rust-s3-workload.sha256 "$case_dir/source.sha256"
compose --profile rust-correctness config --format json > "$case_dir/compose.json"
compose build rust-s3-workload > "$case_dir/build.log" 2>&1
(cd .build/rust-s3-workload; if command -v sha256sum >/dev/null 2>&1; then sha256sum -c ../rust-s3-workload.sha256; else shasum -a 256 -c ../rust-s3-workload.sha256; fi) > "$case_dir/source-check.log"
docker image inspect "$project-rust-s3-workload:dev" > "$case_dir/image.json"
make docker-up > "$case_dir/infra-up.log" 2>&1
{ python3 scripts/bootstrap.py; python3 scripts/config.py; python3 scripts/runtime_config.py; } > "$case_dir/bootstrap.log" 2>&1
compose run --rm -T --no-deps --user "$(id -u):$(id -g)" rust-s3-workload correctness-smoke > "$case_dir/run.log" 2>&1
docker image rm "$project-rust-s3-workload:dev" > "$case_dir/image-cleanup.log" 2>&1
remaining_image=$(docker image ls -q "$project-rust-s3-workload:dev")
[ -z "$remaining_image" ] || exit 1
make docker-down RESULTS_DIR="$case_dir" > "$case_dir/infra-down.log" 2>&1
printf 'Healthy API/readback, witness preservation and scoped cleanup passed.\n' > "$case_dir/PASSED"
}
run < /dev/null
LOCAL_RUN

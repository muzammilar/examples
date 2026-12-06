#!/bin/bash
set -euo pipefail
LAB_ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$LAB_ROOT"
PROJECT=slatedb-writer-fencing
export COMPOSE_PROJECT_NAME=$PROJECT
export LAB_UID=${LAB_UID:-$(id -u)}
if [[ ${DOCKER_HOST+x} ]]; then endpoint=$DOCKER_HOST; else
  endpoint=$(docker context inspect --format '{{(index .Endpoints "docker").Host}}')
fi
endpoint="${endpoint#"${endpoint%%[![:space:]]*}"}"
endpoint="${endpoint%"${endpoint##*[![:space:]]}"}"
case "$endpoint" in unix:///*) ;; *) echo 'Local absolute Unix Docker endpoint required' >&2; exit 1;; esac
[[ $endpoint != *$'\n'* && $endpoint != *$'\r'* ]] || { echo 'Invalid Docker endpoint' >&2; exit 1; }
unset DOCKER_CONTEXT
export DOCKER_HOST=$endpoint
DC=(docker compose --project-name "$PROJECT" --project-directory "$LAB_ROOT" --file "$LAB_ROOT/compose.yaml")
mkdir -p results .build
current_run= paused= sampler= a= b= reader=

owner() {
  local cid
  cid=$("${DC[@]}" ps --all --quiet object-store)
  [[ -n "$cid" && -f results/backend-id && "$cid" == "$(cat results/backend-id)" ]] || { echo 'Backend differs from owned receipt' >&2; exit 1; }
  [[ $(docker inspect --format '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$cid") == "$LAB_ROOT" ]] || exit 1
}
no_actors() {
  local service
  for service in writer-a writer-b live-reader; do
    [[ -z $(docker ps --filter "label=com.docker.compose.project=$PROJECT" --filter "label=com.docker.compose.service=$service" --quiet) ]] || { echo "Live $service prevents another lifecycle operation" >&2; exit 1; }
  done
}
workload() { "${DC[@]}" run --rm --no-deps verifier "$@"; }
wait_file() {
  local file=$1 until=$((SECONDS+120))
  while [[ ! -f "$file" ]]; do
    [[ $SECONDS -lt $until ]] || { echo "Deadline waiting for $file" >&2; return 1; }
    sleep 0.2
  done
}
start_actor() {
  local role=$1; shift
  local cid
  cid=$("${DC[@]}" run --detach --no-deps --name "$PROJECT-$current_run-$role" "$role" "$@")
  printf '%s\n' "$cid" > "results/cases/$current_run/$role.id"
  printf '%s\n' "$cid"
}
seal_source() {
  local name="$PROJECT-$current_run-source"
  (set -o noclobber; "${DC[@]}" run --no-deps --name "$name" verifier source > "results/cases/$current_run/image-source.sha256")
  (set -o noclobber; docker inspect --format '{"container_id":{{json .Id}},"image_id":{{json .Image}}}' "$name" > "results/cases/$current_run/source-image.json")
  docker rm "$name" > /dev/null
}
wait_actor() {
  local cid=$1 role=$2 until=$((SECONDS+180))
  while [[ $(docker inspect --format '{{.State.Running}}' "$cid") == true ]]; do
    [[ $SECONDS -lt $until ]] || { echo "Actor $role exceeded deadline; preserve ambiguous outcomes" >&2; return 1; }
    sleep 0.2
  done
  docker logs "$cid" > "results/cases/$current_run/$role.log" 2>&1
  docker inspect --format '{{json .State}}' "$cid" > "results/cases/$current_run/$role-exit.json"
  [[ $(docker inspect --format '{{.State.ExitCode}}' "$cid") == 0 ]] || { echo "Actor $role failed; container retained" >&2; return 1; }
  docker rm "$cid" > /dev/null
}
finish() {
  local code=$?
  trap - EXIT
  if [[ -n "$sampler" ]]; then kill "$sampler" 2>/dev/null || true; wait "$sampler" 2>/dev/null || true; fi
  if [[ $code != 0 && -n "$current_run" ]]; then
    if [[ -n "$paused" ]]; then docker unpause "$paused" > /dev/null 2>&1 || true; fi
    touch "results/cases/$current_run/stop-a" "results/cases/$current_run/stop-b" "results/cases/$current_run/stop-reader"
    for cid in "$a" "$b" "$reader"; do
      if [[ -n "$cid" ]]; then docker stop --time 3 "$cid" > /dev/null 2>&1 || true; fi
    done
    workload fail "$current_run" > /dev/null 2>&1 || true
    echo "Failed case retained: results/cases/$current_run" >&2
  fi
  rmdir results/controller-lock 2>/dev/null || true
  exit "$code"
}
mkdir results/controller-lock || { echo 'Another/stale controller owns this lab; inspect before unlocking' >&2; exit 1; }
trap finish EXIT

scenario() {
  local kind=$1 rows=$2 available_kib required_kib
  owner; no_actors
  available_kib=$("${DC[@]}" exec -T object-store df -Pk /data | awk 'NR==2 {print $4}')
  required_kib=$((4*1024*1024 + 3*rows*${PAYLOAD_BYTES:-1024}/1024))
  [[ "$available_kib" -ge "$required_kib" ]] || { echo 'Insufficient Docker disk reserve; no source input started' >&2; return 1; }
  current_run=$(workload init "$rows" "${PAYLOAD_BYTES:-1024}" "${BATCH_SIZE:-128}")
  seal_source
  printf '%s\n' "$kind" > "results/cases/$current_run/scenario"
  printf '%s\n' "$kind:publish" > results/phase
  (
    while true; do
      printf '%s ' "$(date -u +%s)"
      "${DC[@]}" exec -T object-store du -sk /data
      sleep 2
    done
  ) > "results/cases/$current_run/disk-samples.tsv" 2> "results/cases/$current_run/disk-sampler.log" & sampler=$!
  a=$(start_actor writer-a writer "$current_run" a stay)
  wait_file "results/cases/$current_run/opened-a.json"
  reader=$(start_actor live-reader watch "$current_run")
  wait_file "results/cases/$current_run/reader-visible.json"
  if [[ "$kind" == fencing ]]; then
    [[ ! -f "results/cases/$current_run/done-a.json" ]] || { echo 'Writer exhausted before fault; not injected' >&2; return 1; }
    printf '%s\n' 'fencing:pause-old-owner' > results/phase
    docker pause "$a" > /dev/null; paused=$a
    docker inspect --format '{{json .State}}' "$a" > "results/cases/$current_run/paused-a.json"
    [[ ! -f "results/cases/$current_run/done-a.json" ]] || return 1
    b=$(start_actor writer-b writer "$current_run" b stay)
    wait_file "results/cases/$current_run/opened-b.json"
    touch "results/cases/$current_run/expect-fenced-a"
    docker unpause "$a" > /dev/null; paused=
    printf '%s\n' 'fencing:successor-and-fencing' > results/phase
    wait_actor "$a" writer-a; a=
    wait_file "results/cases/$current_run/done-b.json"
    wait_file "results/cases/$current_run/reader-b-visible.json"
    touch "results/cases/$current_run/stop-b"; wait_actor "$b" writer-b; b=
  else
    wait_file "results/cases/$current_run/done-a.json"
    touch "results/cases/$current_run/stop-a"; wait_actor "$a" writer-a; a=
  fi
  touch "results/cases/$current_run/stop-reader"; wait_actor "$reader" live-reader; reader=
  printf '%s\n' "$kind:verify" > results/phase
  workload stats "$current_run" > "results/cases/$current_run/object-stats.json"
  workload finalize "$current_run" "$kind"
  kill "$sampler"; wait "$sampler" 2>/dev/null || true; sampler=
  printf '%s\n' "$current_run"
  if [[ "$kind" == healthy && ! -f results/control-case ]]; then printf '%s\n' "$current_run" > results/control-case; fi
  current_run=
}

case "${1:?command required}" in
check)
  "${DC[@]}" --profile tools config --quiet
  "${DC[@]}" build verifier
  (cd kv-workload && shasum -a 256 Cargo.toml Cargo.lock Dockerfile .dockerignore src/*.rs) > .build/expected-source.sha256
  docker run --rm --network none --entrypoint cat slatedb-fencing-workload:local /source.sha256 > .build/image-source.sha256
  cmp .build/expected-source.sha256 .build/image-source.sha256
  ;;
docker-up)
  if [[ ! -f results/backend-id ]]; then
    [[ -z $(docker ps --all --filter "label=com.docker.compose.project=$PROJECT" --quiet) ]] || { echo 'Existing project without ownership receipt' >&2; exit 1; }
    [[ -z $(docker volume ls --filter "label=com.docker.compose.project=$PROJECT" --quiet) ]] || { echo 'Existing volumes without ownership receipt' >&2; exit 1; }
  else owner; fi
  mkdir -p .build/anonymous-docker; printf '{}\n' > .build/anonymous-docker/config.json
  docker --config "$LAB_ROOT/.build/anonymous-docker" pull chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9
  "${DC[@]}" create object-store
  "${DC[@]}" ps --all --quiet object-store > results/backend-id
  owner
  "${DC[@]}" up --detach --wait --wait-timeout 120 object-store
  ;;
up)
  owner; no_actors
  printf '%s\n' 'fs.configure -locationPrefix=/buckets/slatedb-lab -replication=000 -fsync=true -volumeGrowthCount=1 -apply' | "${DC[@]}" exec -T object-store weed shell -master=object-store:9333 -filer=object-store:8888 > results/bucket-setup.log
  printf '%s\n' 's3.bucket.list' | "${DC[@]}" exec -T object-store weed shell -master=object-store:9333 -filer=object-store:8888 > results/bucket-inventory.log
  if ! awk '$1 == "slatedb-lab" {found=1} END {exit !found}' results/bucket-inventory.log; then
    printf '%s\n' 's3.bucket.create -name=slatedb-lab -owner=slatedb-lab' | "${DC[@]}" exec -T object-store weed shell -master=object-store:9333 -filer=object-store:8888 >> results/bucket-setup.log
  fi
  printf '%s\n' 'fs.configure' | "${DC[@]}" exec -T object-store weed shell -master=object-store:9333 -filer=object-store:8888 > results/effective-filer-rules.log
  if [[ -f results/control-case ]]; then workload check-all; else
    current_run=$(workload init 1 1024 1)
    workload contract "$current_run"; current_run=
    scenario healthy "${CONTROL_ROWS:-10000}"
  fi
  ;;
test)
  owner; no_actors; workload check-all
  ;;
failover)
  owner; no_actors
  [[ -f results/control-case ]] || { echo 'Establish healthy control first' >&2; exit 1; }
  workload check-all
  scenario fencing "${ROWS:-100000}"
  ;;
down)
  owner; no_actors
  workload check-all > results/verified-teardown
  cp results/backend-id results/verified-backend-id
  "${DC[@]}" rm --force writer-a writer-b live-reader verifier > /dev/null
  ;;
docker-down)
  owner; no_actors
  [[ -f results/verified-teardown && "$(cat results/backend-id)" == "$(cat results/verified-backend-id)" ]] || exit 1
  proof=$(workload check-all)
  [[ "$proof" == "$(cat results/verified-teardown)" ]] || { echo 'Witnesses changed after verified teardown' >&2; exit 1; }
  cid=$(cat results/backend-id)
  "${DC[@]}" --profile tools down --volumes --remove-orphans
  docker image rm slatedb-fencing-workload:local > results/image-cleanup.log
  [[ -z $(docker ps --all --filter "label=com.docker.compose.project=$PROJECT" --quiet) ]] || exit 1
  [[ -z $(docker volume ls --filter "label=com.docker.compose.project=$PROJECT" --quiet) ]] || exit 1
  [[ -z $(docker network ls --filter "label=com.docker.compose.project=$PROJECT" --quiet) ]] || exit 1
  mkdir -p "results/retired/$cid"
  mv results/cases "results/retired/$cid/cases"
  mv results/backend-id results/verified-backend-id results/verified-teardown results/control-case "results/retired/$cid/"
  ;;
preserve-stop)
  owner; no_actors; "${DC[@]}" stop object-store
  ;;
status)
  owner; "${DC[@]}" ps --all
  ;;
*) echo 'Unknown lifecycle command' >&2; exit 1;;
esac

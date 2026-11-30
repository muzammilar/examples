#!/bin/sh
set -eu

[ "$1" = --host ] && [ "$2" = unix:///tmp/fixture.sock ]
[ "$DOCKER_HOST" = unix:///tmp/fixture.sock ] && [ -z "${DOCKER_CONTEXT+x}" ]
shift 2
kind=docker
if [ "$1" = compose ]; then
    [ "$2" = --project-name ] && [ "$3" = "$WAL_PROJECT" ]
    [ "$4" = --project-directory ] && [ "$5" = "$(pwd -P)" ]
    [ "$6" = --file ] && [ "$7" = "$(pwd -P)/docker-compose.yml" ]
    [ "$ROWS" = 2 ] && [ "${COMPOSE_DISABLE_ENV_FILE:-}" = 1 ]
    kind=compose
    shift 7
fi
printf '%s %s\n' "$kind" "$*" >> fake/calls

phase=initial
[ ! -f fake/phase ] || phase=$(cat fake/phase)
case "$kind $*" in
    'docker info --format {{.ID}}') printf 'fixture-daemon\n' ;;
    'docker ps --all --quiet --no-trunc --filter label=com.docker.compose.project='*)
        if [ -f fake/meta ]; then printf '%s\n' "$META_ID"; fi
        if [ -f fake/data ]; then printf '%s\n' "$DATA_ID"; fi
        ;;
    'docker volume ls --quiet --filter label=com.docker.compose.project='*)
        if [ -f fake/meta ]; then printf '%s\n' "${WAL_PROJECT}_wal"; fi
        if [ -f fake/data ]; then printf '%s\n' "${WAL_PROJECT}_data"; fi
        ;;
    'docker volume ls --quiet --filter name='*)
        if [ "$SCENARIO" = foreign-volume ] || [ -f fake/data ]; then printf '%s\n' "${WAL_PROJECT}_data"; fi
        ;;
    'docker network ls --filter name='*'_default --format {{.Name}}')
        if [ "$SCENARIO" = foreign-network ] || [ -f fake/meta ]; then printf '%s\n' "${WAL_PROJECT}_default"; fi
        ;;
    "docker network inspect ${WAL_PROJECT}_default") cat fake/network.json ;;
    "docker volume inspect ${WAL_PROJECT}_wal") cat fake/wal-volume.json ;;
    "docker volume inspect ${WAL_PROJECT}_data")
        if [ "$SCENARIO" = foreign-volume ]; then cat fake/foreign-volume.json; else cat fake/data-volume.json; fi
        ;;
    "docker container inspect $META_ID") cat fake/meta.json ;;
    "docker container inspect $DATA_ID")
        if [ "$SCENARIO" = replacement-volume ] && [ "$phase" = started ]; then
            cat fake/data-replaced.json
        else
            cat "fake/data-$phase.json"
        fi
        ;;
    'compose build wal-workload'|'compose up -d --wait etcd wal') : ;;
    'compose exec -T wal rpk cluster config set write_caching_default false'|'compose exec -T wal rpk cluster config set auto_create_topics_enabled false') : ;;
    'compose exec -T wal rpk topic list --format=json')
        if [ -f fake/topic ]; then printf '[{"name":"bootstrap_repro_0"}]\n'; else printf '[]\n'; fi
        ;;
    'compose exec -T wal rpk topic create bootstrap_repro_0 --replicas 1 --partitions 1') touch fake/topic ;;
    'compose up -d --wait meta') touch fake/meta ;;
    'compose up -d --wait data front') touch fake/data ;;
    'compose ps --all --quiet --no-trunc meta') printf '%s\n' "$META_ID" ;;
    'compose ps --all --quiet --no-trunc data') printf '%s\n' "$DATA_ID" ;;
    'docker logs --timestamps --since 2026-11-16T01:00:00Z --tail 2000 '"$META_ID")
        if [ "$CONTROL" = 1 ]; then message='Activated topic pool with 1 topics'; else message='Failed to notify listener: WalProvider'; fi
        printf '%s %s\n' 2026-11-16T01:00:01Z "$message"
        ;;
    'compose run --rm -T wal-workload seed')
        printf '{"acked_rows":2}\n' > results/seed.json
        printf '%s\n' '{"stage":"attempt","rows":2,"at":"2026-11-16T01:01:00Z"}' '{"stage":"ack","rows":2,"at":"2026-11-16T01:01:01Z"}' > results/ack-journal.jsonl
        ;;
    'compose run --rm -T wal-workload verify-stdout')
        if [ "$phase" = started ] && [ "$SCENARIO" = stale-readback ]; then
            cp results/before-restart.json results/readback.json
            printf 'query disconnected\n' >&2
            exit 2
        fi
        if [ "$phase" = started ] && [ "$CONTROL" = 0 ] && [ ! -f fake/repaired ]; then
            cat fake/lost.json
            exit 1
        fi
        cat fake/visible.json
        ;;
    'compose run --rm -T wal-workload repair')
        printf '%s\n' '{"stage":"manual-repair-attempt","rows":2,"at":"2026-11-16T01:03:00Z"}' '{"stage":"manual-repair-ack","rows":2,"at":"2026-11-16T01:03:01Z"}' >> results/ack-journal.jsonl
        printf '{"replayed_rows":2}\n' > results/manual-repair.json
        touch fake/repaired
        ;;
    'compose exec -T wal rpk topic consume bootstrap_repro_0 --offset 0 --num 1 --format '*)
        if [ "$CONTROL" = 1 ]; then printf '0 key= value-bytes=0\n'; else printf '0 key={"entry_id":0} value-bytes=8449\n'; fi
        ;;
    "docker kill --signal SIGKILL $DATA_ID")
        printf 'killed' > fake/phase
        if [ "$SCENARIO" = lost-kill-reply ]; then exit 9; fi
        ;;
    "docker start $DATA_ID") [ "$phase" = killed ]; printf 'started' > fake/phase ;;
    'docker logs --timestamps --since 2026-11-16T01:02:00Z --tail 2000 '"$DATA_ID")
        stamp=2026-11-16T01:02:01Z
        if [ "$SCENARIO" = stale-log ] && [ ! -f fake/old-log ]; then
            touch fake/old-log
            stamp=2026-11-16T01:01:59Z
        fi
        printf '%s Replay WAL for region: 1, topic: "bootstrap_repro_0", rows recovered: 2\n' "$stamp"
        ;;
    'compose stop front data meta') : ;;
    'compose --profile tools down --volumes --remove-orphans') rm -f fake/data fake/meta ;;
    'docker image inspect --format {{json .Config.Labels}} '"${WAL_PROJECT}-workload:dev")
        printf '{"com.docker.compose.project":"%s","com.docker.compose.service":"wal-workload"}\n' "$WAL_PROJECT" ;;
    "docker image rm ${WAL_PROJECT}-workload:dev") : ;;
    'compose ps --all')
        if [ "$SCENARIO" = signal ]; then
            (sleep 2; touch fake/escaped-child) &
            touch fake/child-started
            wait
        fi
        ;;
    *) printf 'Unexpected fake command: %s %s\n' "$kind" "$*" >&2; exit 99 ;;
esac

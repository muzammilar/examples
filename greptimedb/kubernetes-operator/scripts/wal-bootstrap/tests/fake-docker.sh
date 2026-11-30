#!/bin/sh
set -eu

id=abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
if [ "$*" = 'context inspect --format {{.Endpoints.docker.Host}}' ]; then
    printf '%s\n' "${FAKE_CONTEXT_HOST:-unix:///fixture.sock}"
    exit 0
fi
[ "$1 $2" = '--host unix:///fixture.sock' ]
[ -z "${DOCKER_HOST:-}${DOCKER_CONTEXT:-}" ]
shift 2
if [ "$*" = 'inspect --type container greptime-kind-support-wal0-1' ]; then
    printf '[{"Id":"%s","State":{"Running":%s},"Config":{"Labels":{"com.docker.compose.project":"%s","com.docker.compose.service":"wal0"}}}]\n' \
        "$id" "${FAKE_BROKER_RUNNING:-true}" "${FAKE_BROKER_PROJECT:-greptime-kind-support}"
    exit 0
fi
[ "$1 $2 $3" = "exec $id rpk" ]
shift 3
case "$*" in
    'topic list --format=json')
        printf '['
        separator=
        for n in 0 1 2 3 4 5 6 7 8 9 10 11; do
            if [ "$n" != "${FAKE_MISSING_TOPIC:-}" ]; then
                printf '%s{"name":"kind_telemetry_wal_%s"}' "$separator" "$n"
                separator=,
            fi
        done
        printf ']\n'
        ;;
    'topic create kind_telemetry_wal_7 --replicas 3 --partitions 1')
        printf 'created one topic\n'
        ;;
    'cluster health --exit-when-healthy')
        printf 'healthy\n'
        ;;
    'topic consume kind_telemetry_wal_'*)
        [ "$#" -eq 9 ]
        [ "$4 $5 $6 $7 $8" = '--offset 0 --num 1 --format' ]
        [ "$9" = '%o key=%k value-bytes=%V
' ]
        number=${3#kind_telemetry_wal_}
        if [ "$number" = "${FAKE_UNREADABLE_TOPIC:-}" ]; then
            printf 'failed to consume topic\n' >&2
            exit 2
        fi
        if [ "$number" = "${FAKE_UNSAFE_TOPIC:-}" ]; then
            printf '0 key={"entry_id":0} value-bytes=399082\n'
        else
            printf '0 key= value-bytes=0\n'
        fi
        ;;
    *)
        printf 'unexpected rpk arguments: %s\n' "$*" >&2
        exit 2
        ;;
esac

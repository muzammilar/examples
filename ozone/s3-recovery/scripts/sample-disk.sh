#!/bin/bash
set -euo pipefail
trap 'exit 0' TERM INT
while true; do
  stamp=$(date -u +%s)
  for role in scm1 scm2 scm3 om1 om2 om3 dn1 dn2 dn3 dn4 gateway; do
    if value=$(docker compose --project-name ozone-s3-recovery --file compose.yaml exec -T "$role" du -sk /data 2>/dev/null); then
      printf '%s\t%s\t%s\n' "$stamp" "$role" "$value"
    else
      printf '%s\t%s\tunavailable\n' "$stamp" "$role"
    fi
  done
  sleep 2
done

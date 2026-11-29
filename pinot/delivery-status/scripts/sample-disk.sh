#!/bin/bash
set -euo pipefail
trap 'exit 0' TERM INT
while true; do
  stamp=$(date -u +%s)
  for role in server1 server2 server3 controller kafka; do
    case "$role" in kafka) path=/var/lib/kafka/data;; controller) path=/var/pinot/controller;; *) path=/var/pinot;; esac
    if value=$(docker compose --project-name pinot-delivery-status --file compose.yaml exec -T "$role" du -sk "$path" 2>/dev/null); then
      printf '%s\t%s\t%s\n' "$stamp" "$role" "$value"
    else
      printf '%s\t%s\tunavailable\n' "$stamp" "$role"
    fi
  done
  sleep 2
done

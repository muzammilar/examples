#!/bin/sh
set -eu
# Native API/UI commands from pinned entry.prod.sh; one separate alert scheduler.
export HYPERDX_IMAGE=hyperdx
export IS_LOCAL_APP_MODE=REQUIRED_AUTH
node /etc/local/refresh-env.js
exec ./node_modules/.bin/concurrently --kill-others --names=API,APP \
  'PORT=8000 ./packages/api/bin/hyperdx api' \
  'cd ./packages/app/packages/app && HOSTNAME=0.0.0.0 PORT=8080 node server.js'

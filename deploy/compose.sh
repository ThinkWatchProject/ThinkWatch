#!/usr/bin/env bash
# Refuse incompatible data before Compose can replace a running database.
set -euo pipefail
cd "$(dirname "$0")/.."
mode=${1:-}
case "$mode" in
  prod) compose=(docker compose -f deploy/docker-compose.yml --env-file .env.production) ;;
  dev)  compose=(docker compose -f deploy/docker-compose.dev.yml --env-file .env) ;;
  *) echo 'Usage: deploy/compose.sh prod|dev [compose arguments...]' >&2; exit 2 ;;
esac
shift
# Keep maintenance commands available while an old cluster is being migrated.
case "${1:-}" in
  exec|logs|ps|stop|down) ;;
  *)
    "${compose[@]}" run --rm --no-deps -T postgres --check-volume
    if [[ $mode == dev ]]; then
      "${compose[@]}" run --rm --no-deps -T zitadel_db --check-volume
    fi
    ;;
esac
exec "${compose[@]}" "$@"

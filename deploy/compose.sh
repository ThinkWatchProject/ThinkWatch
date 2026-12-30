#!/usr/bin/env bash
# Pick the image before `up` can replace an existing database container.
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
  prod) compose=(docker compose -f deploy/docker-compose.yml --env-file .env.production) ;;
  dev)  compose=(docker compose -f deploy/docker-compose.dev.yml --env-file .env) ;;
  *) echo 'Usage: deploy/compose.sh prod|dev [compose arguments...]' >&2; exit 2 ;;
esac
detect() {
  local version
  version=$("${compose[@]}" run --rm --no-deps -T "$1" --detect)
  case "$version" in
    18|19) echo "postgres:$version-alpine" ;;
    *) echo "Cannot identify $1 cluster" >&2; exit 1 ;;
  esac
}
POSTGRES_IMAGE=$(detect postgres)
export POSTGRES_IMAGE
if [[ $1 == dev ]]; then
  ZITADEL_POSTGRES_IMAGE=$(detect zitadel_db)
  export ZITADEL_POSTGRES_IMAGE
fi
shift
exec "${compose[@]}" "$@"

#!/usr/bin/env bash
# Isolated smoke test. No user env files, Compose projects, volumes or ports.
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/twpgXXXXXXXX")
export COMPOSE_PROJECT_NAME
COMPOSE_PROJECT_NAME="tw-pg-test-$(basename "$work" | tr '[:upper:]' '[:lower:]')"
image=${1:-thinkwatch-pg-upgrade:test}
mkdir -p "$work/deploy/postgres-upgrade"
cp deploy/docker-compose*.yml deploy/compose.sh "$work/deploy/"
cp deploy/postgres-upgrade/compose-entrypoint.sh "$work/deploy/postgres-upgrade/"
cd "$work"
export CORS_ORIGINS=https://example.test TRUSTED_PROXY_SECRET=fixture JWT_SECRET=fixture ENCRYPTION_KEY=fixture
export DB_PASSWORD=fixture REDIS_PASSWORD=fixture CLICKHOUSE_PASSWORD=fixture S3_ACCESS_KEY_ID=fixture S3_SECRET_ACCESS_KEY=fixture
export ZITADEL_PG_PASSWORD=fixture ZITADEL_MASTERKEY=0123456789abcdef0123456789abcdef
touch .env .env.production
mkdir -p deploy/data/postgres deploy/data-dev
unset POSTGRES_IMAGE ZITADEL_POSTGRES_IMAGE DB_USER DB_NAME
zitadel=''
prod() { docker compose -f deploy/docker-compose.yml "$@"; }
dev() { docker compose -f deploy/docker-compose.dev.yml "$@"; }
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  if (( $? != 0 )); then prod logs --tail 30 postgres; dev logs --tail 30 zitadel_db; fi
  if [[ -n ${zitadel:-} ]]; then docker stop "$zitadel" >/dev/null || true; fi
  prod down -v --remove-orphans
  dev down -v --remove-orphans
  # Only the private, throwaway project created above.
  docker run --rm -v "$work:/work" postgres:19-alpine sh -c 'find /work -mindepth 1 -delete'
  cd / && rmdir "$work"
}
trap cleanup EXIT
sql() { prod exec -T postgres psql -XAt -v ON_ERROR_STOP=1 -U thinkwatch -d think_watch -c "$1"; }
# Simulate a previous release, including real data.
cat > legacy.yml <<'YAML'
services:
  postgres:
    image: postgres:18-alpine
    entrypoint: ["docker-entrypoint.sh"]
YAML
prod -f legacy.yml up -d --wait --wait-timeout 90 postgres
sql 'create table marker(id int); insert into marker values (42)'
if deploy/compose.sh prod up -d --wait --wait-timeout 90 postgres; then
  echo 'Deployment should refuse the old cluster before replacement' >&2; exit 1
fi
[[ $(sql "select current_setting('server_version_num')::int / 10000, id from marker") == '18|42' ]]
prod stop postgres
if prod run --rm --no-deps -T postgres postgres --version; then
  echo 'PG19 should refuse an existing PG18 volume' >&2; exit 1
fi
docker run --rm -v "$work/deploy/data/postgres:/data" postgres:19-alpine mkdir /data/19
if deploy/compose.sh prod config --images; then
  echo 'Ambiguous volume should fail before Compose up' >&2; exit 1
fi
docker run --rm -v "$work/deploy/data/postgres:/data" postgres:19-alpine rmdir /data/19
mkdir -p deploy/target/19/docker deploy/logs
docker run --rm -v "$work/deploy:/fixture" postgres:19-alpine chown postgres:postgres /fixture/target/19/docker /fixture/logs
docker run --rm --user postgres -e OLD_DATA=/data/old -e NEW_DATA=/data/new -e PGUSER=thinkwatch \
  -v "$work/deploy/data/postgres/18/docker:/data/old" -v "$work/deploy/target/19/docker:/data/new" \
  -v "$work/deploy/logs:/var/lib/postgresql/pg_upgrade_18_to_19" "$image"
mv deploy/data/postgres deploy/retained
mv deploy/target deploy/data/postgres
deploy/compose.sh prod up -d --wait --wait-timeout 90 postgres
[[ $(sql "select current_setting('server_version_num')::int / 10000, id from marker") == '19|42' ]]
# Exercise the host authentication rule from a different container.
[[ $(prod run --rm --no-deps -T --entrypoint psql -e PGPASSWORD=fixture postgres -h postgres -U thinkwatch -d think_watch -Atc 'select id from marker') == 42 ]]
prod down
mv deploy/retained deploy/data-dev/postgres
# Both development clusters must be checked independently.
if deploy/compose.sh dev config --images; then
  echo 'Development should refuse an old application cluster' >&2; exit 1
fi
mv deploy/data-dev/postgres deploy/data-dev/zitadel_db
if deploy/compose.sh dev config --images; then
  echo 'Development should refuse an old Zitadel cluster' >&2; exit 1
fi
mv deploy/data-dev/zitadel_db deploy/retained
deploy/compose.sh dev up -d --wait --wait-timeout 90 zitadel_db
[[ $(dev exec -T zitadel_db psql -U postgres -Atc 'show server_version_num') == 19* ]]
zitadel=$(dev run --rm -d --no-deps zitadel)
for _ in {1..60}; do
  if docker exec -e ZITADEL_TLS_ENABLED=false "$zitadel" /app/zitadel ready >/dev/null 2>&1; then
    docker run --rm --network "container:$zitadel" postgres:19-alpine \
      wget -qO- --header='Host: localhost:8082' http://127.0.0.1:8080/.well-known/openid-configuration | grep -F '"issuer":"http://localhost:8082"' >/dev/null
    echo 'PostgreSQL 19 guards, migration, network login and Zitadel readiness passed'
    exit 0
  fi
  sleep 2
done
docker logs --tail 30 "$zitadel" >&2
exit 1

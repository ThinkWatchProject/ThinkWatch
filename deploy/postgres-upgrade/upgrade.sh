#!/usr/bin/env bash
# Upgrade one stopped PostgreSQL 18 cluster to PostgreSQL 19 with pg_upgrade.
# The caller must mount the actual PGDATA directories, not their parent volume.
set -Eeuo pipefail

fail() {
  printf 'postgres-upgrade: ERROR: %s\n' "$*" >&2
  exit 1
}

: "${OLD_DATA:?OLD_DATA must point at the stopped PostgreSQL 18 data directory}"
: "${NEW_DATA:?NEW_DATA must point at an empty PostgreSQL 19 data directory}"

OLD_BIN=${OLD_BIN:-/opt/postgresql/18/bin}
NEW_BIN=${NEW_BIN:-/usr/local/bin}
PGUSER=${PGUSER:-postgres}
UPGRADE_WORKDIR=${UPGRADE_WORKDIR:-/var/lib/postgresql/pg_upgrade_18_to_19}
PG_UPGRADE_JOBS=${PG_UPGRADE_JOBS:-1}

[[ $EUID -ne 0 ]] || fail 'run as the PostgreSQL data-directory owner, not root'
[[ -d "$OLD_DATA" ]] || fail "old data directory does not exist: $OLD_DATA"
[[ -f "$OLD_DATA/PG_VERSION" ]] || fail "old data directory has no PG_VERSION: $OLD_DATA"
[[ "$(<"$OLD_DATA/PG_VERSION")" == 18 ]] || fail "expected PostgreSQL 18 data, got $(<"$OLD_DATA/PG_VERSION")"
[[ "$OLD_DATA" != "$NEW_DATA" ]] || fail 'OLD_DATA and NEW_DATA must be different'
[[ ! -e "$NEW_DATA/PG_VERSION" ]] || fail "new data directory is not empty: $NEW_DATA"

for binary in pg_ctl pg_upgrade initdb pg_controldata; do
  [[ -x "$OLD_BIN/$binary" || "$binary" == pg_upgrade ]] || fail "missing old PostgreSQL binary: $OLD_BIN/$binary"
  [[ -x "$NEW_BIN/$binary" ]] || fail "missing new PostgreSQL binary: $NEW_BIN/$binary"
done

if "$OLD_BIN/pg_ctl" -D "$OLD_DATA" status >/dev/null 2>&1; then
  fail "PostgreSQL 18 is still running: $OLD_DATA"
fi

mkdir -p "$NEW_DATA" "$UPGRADE_WORKDIR"
[[ -z "$(find "$NEW_DATA" -mindepth 1 -maxdepth 1 -print -quit)" ]] || fail "new data directory is not empty: $NEW_DATA"
cd "$UPGRADE_WORKDIR"

initdb_args=(--username="$PGUSER")
if [[ -n "${INITDB_LOCALE:-}" ]]; then
  initdb_args+=(--locale="$INITDB_LOCALE")
fi
if [[ -n "${INITDB_ENCODING:-}" ]]; then
  initdb_args+=(--encoding="$INITDB_ENCODING")
fi

printf '%s\n' 'postgres-upgrade: initializing the PostgreSQL 19 cluster'
"$NEW_BIN/initdb" "${initdb_args[@]}" -D "$NEW_DATA" >/dev/null

# A failed check leaves an initialized but empty cluster. Never serve it.
touch "$NEW_DATA/.tw-upgrade-incomplete"
printf '%s\n' 'postgres-upgrade: running pg_upgrade --check'
"$NEW_BIN/pg_upgrade" \
  --check \
  --jobs="$PG_UPGRADE_JOBS" \
  --username="$PGUSER" \
  --old-bindir="$OLD_BIN" \
  --new-bindir="$NEW_BIN" \
  --old-datadir="$OLD_DATA" \
  --new-datadir="$NEW_DATA" \
  --retain \
  2>&1 | tee "$UPGRADE_WORKDIR/pg_upgrade_check.log"

printf '%s\n' 'postgres-upgrade: running pg_upgrade'
"$NEW_BIN/pg_upgrade" \
  --jobs="$PG_UPGRADE_JOBS" \
  --username="$PGUSER" \
  --old-bindir="$OLD_BIN" \
  --new-bindir="$NEW_BIN" \
  --old-datadir="$OLD_DATA" \
  --new-datadir="$NEW_DATA" \
  --retain \
  2>&1 | tee "$UPGRADE_WORKDIR/pg_upgrade.log"

# initdb does not include the Docker image's network authentication rule.
# Preserve the source cluster's policy before allowing application traffic.
cp "$OLD_DATA/pg_hba.conf" "$NEW_DATA/pg_hba.conf"
cp "$OLD_DATA/pg_ident.conf" "$NEW_DATA/pg_ident.conf"
unlink "$NEW_DATA/.tw-upgrade-incomplete"

printf '\n%s\n' 'postgres-upgrade: upgrade complete'
printf '%s\n' "postgres-upgrade: old cluster retained at $OLD_DATA"
printf '%s\n' "postgres-upgrade: new cluster is at $NEW_DATA"
printf '%s\n' "postgres-upgrade: logs are in $UPGRADE_WORKDIR"
printf '%s\n' 'postgres-upgrade: start PostgreSQL 19, then run vacuumdb --all --analyze-in-stages'
printf '%s\n' 'postgres-upgrade: do not run delete_old_cluster.sh until rollback is no longer required'

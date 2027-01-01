#!/bin/sh
# Check the volume before Compose replaces a container and again at startup.
set -eu
fail() { echo "postgres: $*; see deploy/postgres-upgrade/README.md" >&2; exit 1; }
[ "${PG_MAJOR:-}" = 19 ] || fail 'PostgreSQL 19 is required'
[ "$PGDATA" = /var/lib/postgresql/19/docker ] || fail "unexpected PGDATA: $PGDATA"
cd /var/lib/postgresql
for item in * .[!.]* ..?*; do
    [ -e "$item" ] || [ -L "$item" ] || continue
    case "$item" in
        18) fail 'PostgreSQL 18 data found; migrate to a separate PostgreSQL 19 volume first' ;;
        19) ;;
        *) fail "unexpected volume entry: $item" ;;
    esac
    dir=19/docker
    [ ! -e "$dir/.tw-upgrade-incomplete" ] || fail "incomplete pg_upgrade in $dir"
    [ ! -L "$item" ] && [ ! -L "$dir" ] && [ -s "$dir/global/pg_control" ] &&
        [ "$(cat "$dir/PG_VERSION")" = 19 ] || fail "invalid or incomplete cluster in $dir"
done
[ "${1:-}" != --check-volume ] || exit 0
exec docker-entrypoint.sh "$@"

#!/bin/sh
# Used both before Compose replaces a container and inside the actual container.
# Read as container root: the host user may not be able to traverse PGDATA.
set -eu
fail() { echo "postgres: $*; see deploy/postgres-upgrade/README.md" >&2; exit 1; }
cd /var/lib/postgresql
major=
for item in * .[!.]* ..?*; do
    [ -e "$item" ] || [ -L "$item" ] || continue
    case "$item" in
        18|19) ;;
        *) fail "unexpected volume entry: $item" ;;
    esac
    [ -z "$major" ] || fail 'multiple clusters; mount only the active volume'
    dir=$item/docker
    [ ! -e "$dir/.tw-upgrade-incomplete" ] || fail "incomplete pg_upgrade in $dir"
    [ ! -L "$item" ] && [ ! -L "$dir" ] && [ -s "$dir/global/pg_control" ] &&
        [ "$(cat "$dir/PG_VERSION")" = "$item" ] || fail "invalid or incomplete cluster in $dir"
    major=$item
done
if [ "${1:-}" = --detect ]; then
    echo "${major:-19}"
    exit 0
fi
[ "$PGDATA" = "/var/lib/postgresql/$PG_MAJOR/docker" ] || fail "unexpected PGDATA: $PGDATA"
[ -z "$major" ] || [ "$major" = "$PG_MAJOR" ] || fail "PG$major data with PG$PG_MAJOR image; use make deploy or make infra"
exec docker-entrypoint.sh "$@"

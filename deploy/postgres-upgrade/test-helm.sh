#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
chart=deploy/helm/think-watch
helm lint "$chart"
render() { helm template tw "$chart" -s templates/postgres.yaml "$@"; }
fresh=$(render)
grep -F 'image: "postgres:19-alpine"' <<<"$fresh"
if render --is-upgrade --set postgres.image=postgres:18-alpine >/dev/null 2>&1; then
  echo 'Upgrades must refuse PostgreSQL 18' >&2; exit 1
fi
upgrade=$(render --is-upgrade)
grep -F 'image: "postgres:19-alpine"' <<<"$upgrade"
grep -F 'name: check-postgres-data' <<<"$upgrade"
new=$(render --is-upgrade --set postgres.image=postgres:19-alpine --set postgres.existingClaim=verified-pg19)
grep -F 'claimName: "verified-pg19"' <<<"$new"
[[ $(grep -Fc 'name: migrated-data' <<<"$new") == 3 ]]
[[ ${new#*volumeClaimTemplates:} == "${upgrade#*volumeClaimTemplates:}" ]]
external=$(helm template tw "$chart" --is-upgrade --set postgres.bundled=false --set postgres.externalUrl=postgres://external/thinkwatch)
[[ $external != *'name: tw-postgres'* ]]

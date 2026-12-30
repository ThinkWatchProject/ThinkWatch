#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
chart=deploy/helm/think-watch
helm lint "$chart"
render() { helm template tw "$chart" -s templates/postgres.yaml "$@"; }
fresh=$(render)
grep -F 'image: "postgres:19-alpine"' <<<"$fresh"
if render --is-upgrade >/dev/null 2>&1; then
  echo 'Offline upgrade silently selected an image' >&2; exit 1
fi
old=$(render --is-upgrade --set postgres.image=postgres:18-alpine)
grep -F 'image: "postgres:18-alpine"' <<<"$old"
grep -F 'name: check-postgres-data' <<<"$old"
new=$(render --is-upgrade --set postgres.image=postgres:19-alpine --set postgres.existingClaim=verified-pg19)
grep -F 'claimName: "verified-pg19"' <<<"$new"
[[ $(grep -Fc 'name: migrated-data' <<<"$new") == 3 ]]
[[ ${new#*volumeClaimTemplates:} == "${old#*volumeClaimTemplates:}" ]]
external=$(helm template tw "$chart" --is-upgrade --set postgres.bundled=false --set postgres.externalUrl=postgres://external/thinkwatch)
[[ $external != *'name: tw-postgres'* ]]

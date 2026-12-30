# PostgreSQL 18 → 19 migration

New bundled installations use PostgreSQL 19. **No migration is required to
upgrade the application.** `make deploy` and `make infra` inspect each mounted
cluster before Compose replaces any service. They select 18 for existing PG18
data, 19 for PG19 or empty directories, and stop on ambiguous or incomplete
data. Use `deploy/compose.sh prod …` or `deploy/compose.sh dev …` for individual
Compose commands. Raw `docker compose up` cannot select an image dynamically:
set `POSTGRES_IMAGE=postgres:18-alpine` (and `ZITADEL_POSTGRES_IMAGE` separately
if needed) for old volumes or the startup guard refuses the mismatch.

[Helm upgrades](../helm/think-watch/README.md#postgresql-major-version-upgrades)
keep the live PostgreSQL image. External databases are not modified.

ThinkWatch uses one offline `pg_upgrade` procedure for Docker Compose and
Kubernetes. It requires a maintenance window, an empty PostgreSQL 19 data
directory, and an image containing both PostgreSQL 18 and 19 binaries.

This procedure deliberately does **not** use `--link`: the PostgreSQL 18 data
remains intact so the application can be pointed back to it before PostgreSQL
19 accepts new writes.

## Build the migration image

```bash
docker build -f deploy/postgres-upgrade/Dockerfile \
  -t ghcr.io/thinkwatchproject/postgres-upgrade:18-to-19 \
  deploy/postgres-upgrade
```

Push it to a registry reachable by the Kubernetes nodes before running the Job.

## Find the actual data directory

Pass the actual directory containing `PG_VERSION`, not the host directory that
contains it:

```bash
deploy/compose.sh prod exec postgres psql -U thinkwatch -d think_watch \
  -Atc 'show data_directory'

kubectl exec -n thinkwatch STATEFULSET_POD -- \
  psql -U thinkwatch -d think_watch -Atc 'show data_directory'
```

Do not assume that `/var/lib/postgresql` itself is the cluster directory.

## Docker Compose

1. Put the deployment in maintenance mode and stop every ThinkWatch writer.
2. Make a tested backup of the PostgreSQL 18 volume.
3. Stop the PostgreSQL 18 container.
4. Create an empty host directory for the target cluster.
5. Run the migration image with the two actual cluster directories mounted:

```bash
docker run --rm --user postgres \
  -e OLD_DATA=/data/pg18 \
  -e NEW_DATA=/data/pg19 \
  -e PGUSER=thinkwatch \
  -v /absolute/path/to/pg18-data:/data/pg18 \
  -v /absolute/path/to/empty-pg19-data:/data/pg19 \
  -v /absolute/path/to/upgrade-logs:/var/lib/postgresql/pg_upgrade_18_to_19 \
  ghcr.io/thinkwatchproject/postgres-upgrade:18-to-19
```

The host directories must be writable by the PostgreSQL container user. If the
old cluster uses a non-default locale or encoding, pass `INITDB_LOCALE` and
`INITDB_ENCODING` matching the old cluster.

For the stock production layout, the two cluster paths above are
`deploy/data/postgres/18/docker` and `deploy/data/postgres-next/19/docker`.
Use a separate parent for the new cluster. A failed upgrade target is not
usable; start over with a fresh empty target. On success, verify roles, data
and network access in a temporary PG19 container, then stop it. The helper
copies `pg_hba.conf` and `pg_ident.conf`; review any custom includes, TLS files,
extensions and other non-default configuration separately.

With all writers and both databases stopped, move `deploy/data/postgres` to
an unused backup name **outside** the active mount, then rename `postgres-next`
to `postgres`. Do not start anything between moves. Run
`deploy/compose.sh prod up -d --wait postgres`, verify the expected data,
run `deploy/compose.sh prod exec postgres vacuumdb -U thinkwatch --all --analyze-in-stages`,
then `make deploy` to restore the application.

The development Compose file has two independent PostgreSQL clusters:
`postgres` and `zitadel_db`. Upgrade each one separately if both are persistent;
never point Zitadel at the ThinkWatch database.

## Kubernetes

1. Stop ThinkWatch Deployments and all database writers.
2. Scale the PostgreSQL 18 StatefulSet to zero and wait for its pod to exit.
3. Create a new empty PVC with sufficient capacity.
4. Replace the PVC names in [`kubernetes/job.yaml.example`](kubernetes/job.yaml.example)
and run the Job:

```bash
kubectl apply -f deploy/postgres-upgrade/kubernetes/job.yaml.example
kubectl logs -n thinkwatch job/thinkwatch-postgres-upgrade-18-to-19 -f
```

5. Wait for Job completion. The example uses the Alpine owner (70:70) and
   the chart's `pgdata/` subdirectory on each PVC. Verify those against your
   deployment. Test the new PVC with a temporary isolated PG19 pod, run
   `vacuumdb -U thinkwatch --all --analyze-in-stages`, then stop that pod.
6. Set `postgres.image: postgres:19-alpine` and `postgres.existingClaim: <new-pvc>`
   in the release values. Upgrade with those values and verify service health
   before restoring traffic. Keep the old PVC throughout the rollback window.

Do not replace the old PVC by changing only the PostgreSQL image tag. Do not
reuse the old PVC as the target PVC.

## Rollback

Before PostgreSQL 19 receives application writes, stop the PG19 instance and
point ThinkWatch back to PG18. Once PG19 has accepted writes, do not switch
back blindly: freeze writes and reconcile the data first.

Run `delete_old_cluster.sh` only after the rollback window and backup
retention policy have ended.

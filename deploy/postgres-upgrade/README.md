# PostgreSQL 18 → 19 migration

New Docker Compose and Helm installs use PostgreSQL 19. Existing deployments
must keep using PostgreSQL 18 until this procedure has completed; a major
version image change alone cannot migrate a data directory.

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
docker compose exec postgres psql -U "$DB_USER" -d "$DB_NAME" \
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

Start a temporary PostgreSQL 19 container with `PGDATA` set to the new data
directory, verify the database, run the generated `analyze_new_cluster.sh`, and
only then start the ThinkWatch server and web containers.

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

5. Start a PostgreSQL 19 StatefulSet using the new PVC. Point ThinkWatch at its
Service, or temporarily use a separate PG19 Service for validation.
6. Run `analyze_new_cluster.sh`, perform the smoke tests, and restore traffic.
7. Keep the old StatefulSet and PVC until the rollback window expires.

Do not replace the old PVC by changing only the PostgreSQL image tag. Do not
reuse the old PVC as the target PVC.

## Rollback

Before PostgreSQL 19 receives application writes, stop the PG19 instance and
point ThinkWatch back to PG18. Once PG19 has accepted writes, do not switch
back blindly: freeze writes and reconcile the data first.

Delete `delete_old_cluster.sh` only after the rollback window and backup
retention policy have ended.

# The migration image carries both server versions. It is intentionally a
# separate image: the normal PostgreSQL runtime image must never inspect or
# rewrite an older cluster just because its tag changed.
FROM postgres:18-alpine AS postgres18
FROM postgres:19-alpine AS postgres19

FROM postgres19

# Keep the complete PostgreSQL 18 installation (binaries, libraries,
# extensions and share files) under a separate prefix for pg_upgrade.
COPY --from=postgres18 /usr/local /opt/postgresql/18
COPY upgrade.sh /usr/local/bin/postgres-upgrade
RUN chmod 0755 /usr/local/bin/postgres-upgrade

ENV OLD_BIN=/opt/postgresql/18/bin \
    NEW_BIN=/usr/local/bin

ENTRYPOINT ["/usr/local/bin/postgres-upgrade"]

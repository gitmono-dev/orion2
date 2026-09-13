# Database (PT-02)

`orion-db` owns the empty-database schema and runtime sqlx queries.
The SQL files under `crates/orion-db/migrations/` are the schema source of
truth. There is no production down migration.

## Apply

`orion_db::migrate` embeds `sqlx::migrate!("./migrations")` and applies
forward-only versions `0001_schema_v1.sql` then
`0002_forward_worker_protocol.sql`.

Callers pass a PostgreSQL URL into `orion_db::connect`. The library does not
read files and does not log the URL. Test hosts must be `127.0.0.1`;
passwords come from ignored `.env.test` via `InfraSession` and must not appear
in `Debug`/`Display` or evidence.

Do not seed a fixed `environment_id` in a migration. Insert `environments` first,
then child rows. `public` must be empty before the first migrate of a RUN_ID
(`scripts/test-infra/assert-empty-db.sh`).

`0002` adds `worker_sessions.protocol TEXT NOT NULL DEFAULT 'orion.v1'` and
`idx_lifecycle_events_type_created`. Forward-upgrade tests apply 0001, seed
frozen rows, then 0002 on an isolated database named `orion2fwd` plus the
hyphen-stripped `RUN_ID`.

Callers pass a PostgreSQL URL into `orion_db::connect`. The library does not
read files and does not log the URL. Test hosts must be `127.0.0.1`;
passwords come from ignored `.env.test` via `InfraSession` and must not appear
in `Debug`/`Display` or evidence.

Do not seed a fixed `environment_id` in a migration. Insert `environments` first,
then child rows. `public` must be empty before the first migrate of a RUN_ID
(`scripts/test-infra/assert-empty-db.sh`).

## Inspect

After ignored `migrate` tests:

```bash
scripts/test-infra/assert-schema.sh
```

The script checks the v1+v2 table set, forbids Mega table names
(`orion_tasks`, `build_events`, `build_targets`, `target_build_status`,
`target_state_histories`, `orion_vm_image`), rejects log-content columns
(`log_output`, `log_output_file`, `chunk`, `body`), requires the circular
lease FK `build_attempts_lease_fk`, `_sqlx_migrations` versions `{1,2}`,
`worker_sessions.protocol`, and `idx_lifecycle_events_type_created`.

## Logs

Build log bytes are not stored in PostgreSQL. `build_log_cursors` holds only
sequence and optional manifest object-key metadata. `orion-logs` never issues
SQL against `build_log_cursors`; chunk and manifest bytes live in object
storage only.

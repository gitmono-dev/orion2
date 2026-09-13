# Database (PT-02)

`orion-db` owns the empty-database schema and runtime sqlx queries.
The SQL files under `crates/orion-db/migrations/` are the schema source of
truth. There is no production down migration.

## Apply

`orion_db::migrate` embeds `sqlx::migrate!("./migrations")` and applies
forward-only versions. PT02-02 delivers `0001_schema_v1.sql` only.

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

The script checks the v1 table set, forbids Mega table names
(`orion_tasks`, `build_events`, `build_targets`, `target_build_status`,
`target_state_histories`, `orion_vm_image`), rejects log-content columns
(`log_output`, `log_output_file`, `chunk`, `body`), and requires the circular
lease FK `build_attempts_lease_fk`.

## Logs

Build log bytes are not stored in PostgreSQL. `build_log_cursors` holds only
sequence and optional manifest object-key metadata.

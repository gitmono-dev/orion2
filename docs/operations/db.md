# Database (PT-02)

`orion-db` owns the empty-database schema and runtime sqlx queries.
The SQL files under `crates/orion-db/migrations/` are the schema source of
truth. There is no production down migration.

## Apply

`orion_db::migrate` embeds `sqlx::migrate!("./migrations")` and applies
forward-only versions `0001_schema_v1.sql`, `0002_forward_worker_protocol.sql`,
and `0003_source_binding.sql`.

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

`0003_source_binding.sql` (schema v3, additive forward-only, no down migration;
rollback uses a new forward migration) adds nullable source coordinate columns
(`repo_path`, `commit_sha`, `cl_link`, `ref_name`) to `tasks` with the paired
non-null constraint `tasks_source_pair_check` (all NULL or both `repo_path` and
`commit_sha` non-NULL) plus per-field format CHECK constraints matching
`TaskSourceRef::validate()`, creates two composite query indexes
(`idx_tasks_env_cl_created` on `(environment_id, cl_link, created_at DESC)` and
`idx_tasks_env_repo_commit_created` on `(environment_id, repo_path, commit_sha,
created_at DESC)`), and extends `lifecycle_events_event_type_check` (`task.cancelled`)
and `audit_events_action_check` (`task.cancel`) for task cancellation auditability.
Forward-upgrade v2->v3 is verified on an isolated database (`orion2fwd3<run_id>`)
containing seeded v2 task rows (`crates/orion-db/tests/source_binding.rs`).

## Inspect

After ignored `migrate` tests:

```bash
scripts/test-infra/assert-schema.sh
```

The script checks the v1+v2+v3 table set, forbids Mega table names
(`orion_tasks`, `build_events`, `build_targets`, `target_build_status`,
`target_state_histories`, `orion_vm_image`), rejects log-content columns
(`log_output`, `log_output_file`, `chunk`, `body`), requires the circular
lease FK `build_attempts_lease_fk`, `_sqlx_migrations` versions `{1,2,3}`,
`worker_sessions.protocol`, `idx_lifecycle_events_type_created`, the four
`tasks` source binding columns, and `idx_tasks_env_cl_created` /
`idx_tasks_env_repo_commit_created`.

## Logs

Build log bytes are not stored in PostgreSQL. `build_log_cursors` holds only
sequence and optional manifest object-key metadata. `orion-logs` never issues
SQL against `build_log_cursors`; chunk and manifest bytes live in object
storage only.

## Row-Lock Partial Order and Task Cancellation

All multi-table write transactions in `orion-db` (and callers such as `orion-logs`
that share a transaction across `require_active_lease_in_txn` and
`lock_log_cursor_in_txn`) strictly obey a single global row-lock partial order:

```text
environments < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors
```

Multi-row batches (`expire_leases_in_txn`, `revoke_in_txn`, `heartbeat_in_txn`)
acquire locks in ascending primary-key order within each table rank after performing
lockless candidate lookups and re-validating row state under lock. This prevents
PostgreSQL `40P01` deadlocks across concurrent `cancel_task`, `complete_attempt`,
`upsert_target_status`, `validate_active_lease_for_output` / `require_active_lease`,
`finalize_log_cursor`, `claim_next_pending_attempt`, `ack_lease`, `revoke`,
`heartbeat`, and `expire_leases` transactions.

`cancel_task` uses `SELECT ... FROM tasks ... FOR UPDATE` as its unique
linearization point:

- Missing or cross-environment tasks return `NotFound`.
- Already-terminal tasks (`succeeded`, `failed`, `cancelled`) return `Conflict`
  without writing `lifecycle_events` or `audit_events`.
- Active (`accepted` or `running`) tasks atomically transition the task and its
  latest attempt to `cancelled`, release active `dispatch_leases` (returning
  `CancelledLeaseInfo { worker_id, attempt_id, lease_id }` for post-commit
  best-effort WS `Cancel` delivery), and append `task.cancelled` / `task.cancel`
  events.
- Once `cancel_task` commits, late or concurrent worker writes
  (`complete_attempt`, `upsert_target_status`, `validate_active_lease_for_output`,
  `finalize_log_cursor`, `ack_lease`) fail with `StaleLease`, and `expire_leases`
  skips the cancelled task without emitting `lease.expired`.

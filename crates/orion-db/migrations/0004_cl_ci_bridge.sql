-- Additive forward-only schema v4: CL CI bridge, watermarks, webhook replay events,
-- attempt idempotency / CI generation, and lease_epoch-fenced CI callback outbox.
-- Strictly scoped to orion2 PostgreSQL (GC-13). Does not seed rows.

ALTER TABLE tasks
    ADD COLUMN idempotency_namespace TEXT NOT NULL DEFAULT 'create_task',
    ADD COLUMN cl_head_revision BIGINT;

ALTER TABLE tasks
    DROP CONSTRAINT tasks_environment_idempotency_unique,
    DROP CONSTRAINT tasks_idempotency_key_check,
    ADD CONSTRAINT tasks_idempotency_namespace_check CHECK (
        idempotency_namespace IN ('create_task', 'mega2-webhook')
    ),
    ADD CONSTRAINT tasks_idempotency_key_check CHECK (
        (idempotency_namespace = 'create_task' AND orion_valid_id(idempotency_key))
        OR (
            idempotency_namespace = 'mega2-webhook'
            AND char_length(idempotency_key) BETWEEN 1 AND 192
            AND idempotency_key ~ '^mega2-cl:[A-Za-z0-9][A-Za-z0-9._-]{0,127}:rev:[1-9][0-9]*$'
            AND idempotency_key NOT LIKE '%..%'
        )
    ),
    ADD CONSTRAINT tasks_cl_head_revision_check CHECK (
        cl_head_revision IS NULL OR cl_head_revision >= 1
    ),
    ADD CONSTRAINT tasks_cl_head_revision_link_check CHECK (
        cl_head_revision IS NULL OR cl_link IS NOT NULL
    ),
    ADD CONSTRAINT tasks_environment_namespace_idempotency_unique
        UNIQUE (environment_id, idempotency_namespace, idempotency_key);

CREATE INDEX idx_tasks_env_cl_active_rev
    ON tasks (environment_id, cl_link, cl_head_revision)
    WHERE cl_link IS NOT NULL AND status IN ('accepted', 'running');

CREATE SEQUENCE build_attempts_ci_gen_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER TABLE build_attempts
    ADD COLUMN idempotency_key TEXT,
    ADD COLUMN ci_generation BIGINT NOT NULL DEFAULT nextval('build_attempts_ci_gen_seq');

ALTER SEQUENCE build_attempts_ci_gen_seq OWNED BY build_attempts.ci_generation;

ALTER TABLE build_attempts
    ADD CONSTRAINT build_attempts_idempotency_key_check CHECK (
        idempotency_key IS NULL OR orion_valid_id(idempotency_key)
    ),
    ADD CONSTRAINT build_attempts_ci_generation_check CHECK (ci_generation > 0);

CREATE UNIQUE INDEX idx_build_attempts_task_idempotency
    ON build_attempts (task_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE cl_head_watermarks (
    environment_id TEXT NOT NULL,
    cl_link TEXT NOT NULL,
    accepted_head_revision BIGINT NOT NULL,
    head_commit_sha TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (environment_id, cl_link),
    CONSTRAINT cl_head_watermarks_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT cl_head_watermarks_cl_link_check CHECK (orion_valid_id(cl_link)),
    CONSTRAINT cl_head_watermarks_accepted_head_revision_check CHECK (accepted_head_revision >= 1),
    CONSTRAINT cl_head_watermarks_head_commit_sha_check CHECK (
        head_commit_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'
    ),
    CONSTRAINT cl_head_watermarks_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id)
);

CREATE TABLE webhook_replay_events (
    environment_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    body_sha256 TEXT NOT NULL,
    task_id TEXT,
    attempt_id TEXT,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (environment_id, event_id),
    CONSTRAINT webhook_replay_events_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT webhook_replay_events_event_id_check CHECK (orion_valid_id(event_id)),
    CONSTRAINT webhook_replay_events_event_type_check CHECK (
        char_length(event_type) BETWEEN 1 AND 64 AND event_type NOT LIKE '%..%'
    ),
    CONSTRAINT webhook_replay_events_body_sha256_check CHECK (body_sha256 ~ '^[0-9a-f]{64}$'),
    CONSTRAINT webhook_replay_events_task_id_check CHECK (
        task_id IS NULL OR orion_valid_id(task_id)
    ),
    CONSTRAINT webhook_replay_events_attempt_id_check CHECK (
        attempt_id IS NULL OR orion_valid_id(attempt_id)
    ),
    CONSTRAINT webhook_replay_events_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id),
    CONSTRAINT webhook_replay_events_task_fk
        FOREIGN KEY (task_id, environment_id) REFERENCES tasks (task_id, environment_id),
    CONSTRAINT webhook_replay_events_attempt_fk
        FOREIGN KEY (attempt_id, environment_id) REFERENCES build_attempts (attempt_id, environment_id)
);

CREATE INDEX idx_webhook_replay_events_expires_at
    ON webhook_replay_events (expires_at);

CREATE TABLE ci_callback_outbox (
    id BIGSERIAL PRIMARY KEY,
    environment_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    cl_link TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    head_revision BIGINT NOT NULL,
    ci_generation BIGINT NOT NULL,
    status TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    nonce TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    lease_owner TEXT,
    lease_epoch BIGINT NOT NULL DEFAULT 0,
    lease_expires_at TIMESTAMPTZ,
    attempt_count INT NOT NULL DEFAULT 0,
    next_retry_at TIMESTAMPTZ NOT NULL,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT ci_callback_outbox_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT ci_callback_outbox_task_id_check CHECK (orion_valid_id(task_id)),
    CONSTRAINT ci_callback_outbox_attempt_id_check CHECK (orion_valid_id(attempt_id)),
    CONSTRAINT ci_callback_outbox_cl_link_check CHECK (orion_valid_id(cl_link)),
    CONSTRAINT ci_callback_outbox_commit_sha_check CHECK (
        commit_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'
    ),
    CONSTRAINT ci_callback_outbox_head_revision_check CHECK (head_revision >= 1),
    CONSTRAINT ci_callback_outbox_ci_generation_check CHECK (ci_generation > 0),
    CONSTRAINT ci_callback_outbox_status_check CHECK (
        status IN ('pending', 'running', 'passed', 'failed', 'cancelled')
    ),
    CONSTRAINT ci_callback_outbox_summary_check CHECK (octet_length(summary) <= 2048),
    CONSTRAINT ci_callback_outbox_nonce_check CHECK (orion_valid_id(nonce)),
    CONSTRAINT ci_callback_outbox_state_check CHECK (
        state IN ('pending', 'delivered', 'dead_letter')
    ),
    CONSTRAINT ci_callback_outbox_lease_owner_check CHECK (
        lease_owner IS NULL OR orion_valid_id(lease_owner)
    ),
    CONSTRAINT ci_callback_outbox_lease_epoch_check CHECK (lease_epoch >= 0),
    CONSTRAINT ci_callback_outbox_attempt_count_check CHECK (attempt_count >= 0),
    CONSTRAINT ci_callback_outbox_last_error_check CHECK (
        last_error IS NULL OR octet_length(last_error) <= 2048
    ),
    CONSTRAINT ci_callback_outbox_nonce_unique UNIQUE (nonce),
    CONSTRAINT ci_callback_outbox_attempt_status_unique UNIQUE (attempt_id, status),
    CONSTRAINT ci_callback_outbox_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id),
    CONSTRAINT ci_callback_outbox_attempt_fk
        FOREIGN KEY (attempt_id, task_id, environment_id)
        REFERENCES build_attempts (attempt_id, task_id, environment_id)
);

CREATE INDEX idx_ci_callback_outbox_due
    ON ci_callback_outbox (state, next_retry_at, id)
    WHERE state = 'pending';

CREATE INDEX idx_ci_callback_outbox_env_dead_letter
    ON ci_callback_outbox (environment_id, state, created_at, id)
    WHERE state = 'dead_letter';

ALTER TABLE audit_events
    DROP CONSTRAINT audit_events_action_check,
    ADD CONSTRAINT audit_events_action_check CHECK (action IN (
        'task.submit',
        'task.retry',
        'task.cancel',
        'attempt.complete',
        'worker.register',
        'worker.revoke',
        'image.register',
        'ci_outbox.redrive'
    ));

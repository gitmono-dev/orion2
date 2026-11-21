-- Additive forward-only schema v3: task source coordinate binding and cancel event actions.
-- Does not seed rows or rewrite existing v1/v2 data.

ALTER TABLE tasks
    ADD COLUMN repo_path TEXT,
    ADD COLUMN commit_sha TEXT,
    ADD COLUMN cl_link TEXT,
    ADD COLUMN ref_name TEXT;

ALTER TABLE tasks
    ADD CONSTRAINT tasks_source_pair_check CHECK (
        (repo_path IS NULL AND commit_sha IS NULL AND cl_link IS NULL AND ref_name IS NULL)
        OR (repo_path IS NOT NULL AND commit_sha IS NOT NULL)
    ),
    ADD CONSTRAINT tasks_repo_path_check CHECK (
        repo_path IS NULL
        OR (
            char_length(repo_path) BETWEEN 1 AND 512
            AND repo_path ~ '^/[A-Za-z0-9._/-]*$'
            AND repo_path NOT LIKE '%..%'
        )
    ),
    ADD CONSTRAINT tasks_commit_sha_check CHECK (
        commit_sha IS NULL
        OR commit_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'
    ),
    ADD CONSTRAINT tasks_cl_link_check CHECK (
        cl_link IS NULL
        OR orion_valid_id(cl_link)
    ),
    ADD CONSTRAINT tasks_ref_name_check CHECK (
        ref_name IS NULL
        OR (
            octet_length(ref_name) BETWEEN 1 AND 256
            AND left(ref_name, 1) <> '-'
            AND ref_name NOT LIKE '%..%'
            AND position(E'\\' in ref_name) = 0
            AND ref_name !~ (
                '['
                || chr(1) || '-' || chr(32)
                || chr(127) || '-' || chr(160)
                || chr(5760)
                || chr(8192) || '-' || chr(8202)
                || chr(8232) || chr(8233)
                || chr(8239) || chr(8287)
                || chr(12288) || chr(65279)
                || ']'
            )
        )
    );

CREATE INDEX idx_tasks_env_cl_created
    ON tasks (environment_id, cl_link, created_at DESC);

CREATE INDEX idx_tasks_env_repo_commit_created
    ON tasks (environment_id, repo_path, commit_sha, created_at DESC);

ALTER TABLE lifecycle_events
    DROP CONSTRAINT lifecycle_events_event_type_check,
    ADD CONSTRAINT lifecycle_events_event_type_check CHECK (event_type IN (
        'task.accepted',
        'task.retried',
        'task.cancelled',
        'attempt.leased',
        'attempt.completed',
        'lease.expired',
        'lease.rejected',
        'worker.revoked',
        'image.registered'
    ));

ALTER TABLE audit_events
    DROP CONSTRAINT audit_events_action_check,
    ADD CONSTRAINT audit_events_action_check CHECK (action IN (
        'task.submit',
        'task.retry',
        'task.cancel',
        'attempt.complete',
        'worker.register',
        'worker.revoke',
        'image.register'
    ));

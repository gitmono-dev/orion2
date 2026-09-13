-- orion2 schema v1. Forward-only. Does not seed environments.

CREATE FUNCTION orion_valid_id(value text)
RETURNS boolean
LANGUAGE sql
IMMUTABLE
STRICT
AS $$
  SELECT char_length(value) BETWEEN 1 AND 128
     AND value ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$'
     AND value NOT LIKE '%..%'
$$;

CREATE TABLE environments (
    environment_id TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT environments_environment_id_check CHECK (orion_valid_id(environment_id))
);

CREATE TABLE tasks (
    task_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    status TEXT NOT NULL,
    request_targets JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT tasks_task_id_check CHECK (orion_valid_id(task_id)),
    CONSTRAINT tasks_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT tasks_idempotency_key_check CHECK (orion_valid_id(idempotency_key)),
    CONSTRAINT tasks_status_check CHECK (status IN ('accepted', 'running', 'succeeded', 'failed', 'cancelled')),
    CONSTRAINT tasks_request_targets_size_check CHECK (octet_length(request_targets::text) <= 65536),
    CONSTRAINT tasks_task_environment_unique UNIQUE (task_id, environment_id),
    CONSTRAINT tasks_environment_idempotency_unique UNIQUE (environment_id, idempotency_key),
    CONSTRAINT tasks_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id)
);

CREATE INDEX idx_tasks_environment_created ON tasks (environment_id, created_at);

CREATE TABLE build_attempts (
    attempt_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    attempt_number INT NOT NULL,
    status TEXT NOT NULL,
    worker_id TEXT,
    lease_id TEXT,
    exit_code INT,
    created_at TIMESTAMPTZ NOT NULL,
    started_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT build_attempts_attempt_id_check CHECK (orion_valid_id(attempt_id)),
    CONSTRAINT build_attempts_task_id_check CHECK (orion_valid_id(task_id)),
    CONSTRAINT build_attempts_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT build_attempts_attempt_number_check CHECK (attempt_number > 0),
    CONSTRAINT build_attempts_status_check CHECK (status IN ('pending', 'leased', 'running', 'succeeded', 'failed', 'cancelled')),
    CONSTRAINT build_attempts_worker_id_check CHECK (worker_id IS NULL OR orion_valid_id(worker_id)),
    CONSTRAINT build_attempts_lease_id_check CHECK (lease_id IS NULL OR orion_valid_id(lease_id)),
    CONSTRAINT build_attempts_attempt_environment_unique UNIQUE (attempt_id, environment_id),
    CONSTRAINT build_attempts_attempt_task_environment_unique UNIQUE (attempt_id, task_id, environment_id),
    CONSTRAINT build_attempts_task_attempt_number_unique UNIQUE (task_id, attempt_number),
    CONSTRAINT build_attempts_task_fk
        FOREIGN KEY (task_id, environment_id) REFERENCES tasks (task_id, environment_id)
);

CREATE INDEX idx_build_attempts_environment_status_created
    ON build_attempts (environment_id, status, created_at);

CREATE TABLE dispatch_leases (
    lease_id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    generation INT NOT NULL,
    status TEXT NOT NULL,
    claimed_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    acked_at TIMESTAMPTZ,
    CONSTRAINT dispatch_leases_lease_id_check CHECK (orion_valid_id(lease_id)),
    CONSTRAINT dispatch_leases_attempt_id_check CHECK (orion_valid_id(attempt_id)),
    CONSTRAINT dispatch_leases_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT dispatch_leases_worker_id_check CHECK (orion_valid_id(worker_id)),
    CONSTRAINT dispatch_leases_generation_check CHECK (generation > 0),
    CONSTRAINT dispatch_leases_status_check CHECK (status IN ('claimed', 'acked', 'released', 'expired', 'superseded')),
    CONSTRAINT dispatch_leases_lease_environment_unique UNIQUE (lease_id, environment_id),
    CONSTRAINT dispatch_leases_lease_attempt_environment_unique UNIQUE (lease_id, attempt_id, environment_id),
    CONSTRAINT dispatch_leases_attempt_fk
        FOREIGN KEY (attempt_id, environment_id) REFERENCES build_attempts (attempt_id, environment_id)
);

CREATE UNIQUE INDEX dispatch_leases_one_active
    ON dispatch_leases (attempt_id)
    WHERE status IN ('claimed', 'acked');

ALTER TABLE build_attempts
    ADD CONSTRAINT build_attempts_lease_fk
    FOREIGN KEY (lease_id, attempt_id, environment_id)
    REFERENCES dispatch_leases (lease_id, attempt_id, environment_id);

CREATE TABLE worker_sessions (
    session_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    hostname TEXT NOT NULL,
    credential_id TEXT NOT NULL,
    status TEXT NOT NULL,
    last_seen_at TIMESTAMPTZ NOT NULL,
    connected_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT worker_sessions_session_id_check CHECK (orion_valid_id(session_id)),
    CONSTRAINT worker_sessions_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT worker_sessions_worker_id_check CHECK (orion_valid_id(worker_id)),
    CONSTRAINT worker_sessions_hostname_check CHECK (orion_valid_id(hostname)),
    CONSTRAINT worker_sessions_credential_id_check CHECK (orion_valid_id(credential_id)),
    CONSTRAINT worker_sessions_credential_id_not_jwt_check CHECK (credential_id NOT LIKE 'eyJ%'),
    CONSTRAINT worker_sessions_status_check CHECK (status IN ('connected', 'disconnected', 'revoked')),
    CONSTRAINT worker_sessions_session_environment_unique UNIQUE (session_id, environment_id),
    CONSTRAINT worker_sessions_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id)
);

CREATE UNIQUE INDEX worker_sessions_one_connected
    ON worker_sessions (environment_id, worker_id)
    WHERE status = 'connected';

CREATE TABLE targets (
    target_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    target_path TEXT NOT NULL,
    CONSTRAINT targets_target_id_check CHECK (orion_valid_id(target_id)),
    CONSTRAINT targets_task_id_check CHECK (orion_valid_id(task_id)),
    CONSTRAINT targets_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT targets_target_path_check CHECK (target_path LIKE '//%' AND target_path NOT LIKE '%..%' AND char_length(target_path) <= 256),
    CONSTRAINT targets_target_environment_unique UNIQUE (target_id, environment_id),
    CONSTRAINT targets_task_path_unique UNIQUE (task_id, target_path),
    CONSTRAINT targets_task_fk
        FOREIGN KEY (task_id, environment_id) REFERENCES tasks (task_id, environment_id)
);

CREATE TABLE target_statuses (
    status_id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_package TEXT NOT NULL,
    target_name TEXT NOT NULL,
    target_configuration TEXT NOT NULL,
    category TEXT NOT NULL,
    identifier TEXT NOT NULL,
    action TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT target_statuses_status_id_check CHECK (orion_valid_id(status_id)),
    CONSTRAINT target_statuses_attempt_id_check CHECK (orion_valid_id(attempt_id)),
    CONSTRAINT target_statuses_task_id_check CHECK (orion_valid_id(task_id)),
    CONSTRAINT target_statuses_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT target_statuses_target_path_check CHECK (target_path LIKE '//%' AND target_path NOT LIKE '%..%' AND char_length(target_path) <= 256),
    CONSTRAINT target_statuses_target_package_check CHECK (char_length(target_package) <= 256 AND target_package NOT LIKE '%..%'),
    CONSTRAINT target_statuses_target_name_check CHECK (char_length(target_name) BETWEEN 1 AND 256 AND target_name NOT LIKE '%..%'),
    CONSTRAINT target_statuses_target_configuration_check CHECK (char_length(target_configuration) <= 256 AND target_configuration NOT LIKE '%..%'),
    CONSTRAINT target_statuses_category_check CHECK (char_length(category) <= 256 AND category NOT LIKE '%..%'),
    CONSTRAINT target_statuses_identifier_check CHECK (char_length(identifier) <= 256 AND identifier NOT LIKE '%..%'),
    CONSTRAINT target_statuses_action_check CHECK (char_length(action) <= 256 AND action NOT LIKE '%..%'),
    CONSTRAINT target_statuses_status_check CHECK (status IN ('pending', 'running', 'success', 'failed')),
    CONSTRAINT target_statuses_identity_unique UNIQUE (attempt_id, target_path, category, identifier, action),
    CONSTRAINT target_statuses_attempt_fk
        FOREIGN KEY (attempt_id, task_id, environment_id)
        REFERENCES build_attempts (attempt_id, task_id, environment_id),
    CONSTRAINT target_statuses_target_fk
        FOREIGN KEY (task_id, target_path) REFERENCES targets (task_id, target_path)
);

CREATE INDEX idx_target_statuses_attempt ON target_statuses (attempt_id);

CREATE TABLE lifecycle_events (
    event_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    task_id TEXT,
    attempt_id TEXT,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT lifecycle_events_event_id_check CHECK (orion_valid_id(event_id)),
    CONSTRAINT lifecycle_events_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT lifecycle_events_task_id_check CHECK (task_id IS NULL OR orion_valid_id(task_id)),
    CONSTRAINT lifecycle_events_attempt_id_check CHECK (attempt_id IS NULL OR orion_valid_id(attempt_id)),
    CONSTRAINT lifecycle_events_event_type_check CHECK (event_type IN (
        'task.accepted',
        'task.retried',
        'attempt.leased',
        'attempt.completed',
        'lease.expired',
        'lease.rejected',
        'worker.revoked',
        'image.registered'
    )),
    CONSTRAINT lifecycle_events_payload_size_check CHECK (octet_length(payload::text) <= 16384),
    CONSTRAINT lifecycle_events_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id),
    CONSTRAINT lifecycle_events_task_fk
        FOREIGN KEY (task_id, environment_id) REFERENCES tasks (task_id, environment_id),
    CONSTRAINT lifecycle_events_attempt_fk
        FOREIGN KEY (attempt_id, environment_id) REFERENCES build_attempts (attempt_id, environment_id)
);

CREATE INDEX idx_lifecycle_events_environment_created ON lifecycle_events (environment_id, created_at);
CREATE INDEX idx_lifecycle_events_task_created ON lifecycle_events (task_id, created_at);

CREATE TABLE audit_events (
    audit_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT audit_events_audit_id_check CHECK (orion_valid_id(audit_id)),
    CONSTRAINT audit_events_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT audit_events_request_id_check CHECK (orion_valid_id(request_id)),
    CONSTRAINT audit_events_actor_check CHECK (orion_valid_id(actor)),
    CONSTRAINT audit_events_action_check CHECK (action IN (
        'task.submit',
        'task.retry',
        'attempt.complete',
        'worker.register',
        'worker.revoke',
        'image.register'
    )),
    CONSTRAINT audit_events_resource_type_check CHECK (char_length(resource_type) BETWEEN 1 AND 64 AND resource_type NOT LIKE '%..%'),
    CONSTRAINT audit_events_resource_id_check CHECK (orion_valid_id(resource_id)),
    CONSTRAINT audit_events_payload_size_check CHECK (octet_length(payload::text) <= 16384),
    CONSTRAINT audit_events_idempotency_unique UNIQUE (environment_id, request_id, action, resource_id),
    CONSTRAINT audit_events_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id)
);

CREATE INDEX idx_audit_events_environment_created ON audit_events (environment_id, created_at);

CREATE TABLE vm_images (
    image_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    object_key TEXT NOT NULL,
    size_bytes BIGINT,
    enabled BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT vm_images_image_id_check CHECK (orion_valid_id(image_id)),
    CONSTRAINT vm_images_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT vm_images_digest_check CHECK (digest ~ '^sha256:[0-9a-f]{64}$'),
    CONSTRAINT vm_images_object_key_check CHECK (
        object_key = 'environment/' || environment_id || '/image/' || image_id || '/sha256/' || substr(digest, 8)
    ),
    CONSTRAINT vm_images_size_bytes_check CHECK (size_bytes IS NULL OR size_bytes >= 0),
    CONSTRAINT vm_images_image_environment_unique UNIQUE (image_id, environment_id),
    CONSTRAINT vm_images_environment_digest_unique UNIQUE (environment_id, digest),
    CONSTRAINT vm_images_environment_object_key_unique UNIQUE (environment_id, object_key),
    CONSTRAINT vm_images_environment_fk
        FOREIGN KEY (environment_id) REFERENCES environments (environment_id)
);

CREATE TABLE build_log_cursors (
    attempt_id TEXT PRIMARY KEY,
    environment_id TEXT NOT NULL,
    latest_committed_sequence BIGINT NOT NULL DEFAULT 0,
    manifest_object_key TEXT,
    status TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT build_log_cursors_attempt_id_check CHECK (orion_valid_id(attempt_id)),
    CONSTRAINT build_log_cursors_environment_id_check CHECK (orion_valid_id(environment_id)),
    CONSTRAINT build_log_cursors_sequence_check CHECK (latest_committed_sequence >= 0),
    CONSTRAINT build_log_cursors_status_check CHECK (status IN ('pending', 'writing', 'complete', 'failed')),
    CONSTRAINT build_log_cursors_attempt_fk
        FOREIGN KEY (attempt_id, environment_id) REFERENCES build_attempts (attempt_id, environment_id)
);

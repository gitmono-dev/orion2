-- Additive forward upgrade. Does not seed rows or rewrite v1 data.

ALTER TABLE worker_sessions
    ADD COLUMN protocol TEXT NOT NULL DEFAULT 'orion.v1';

CREATE INDEX idx_lifecycle_events_type_created
    ON lifecycle_events (event_type, created_at);

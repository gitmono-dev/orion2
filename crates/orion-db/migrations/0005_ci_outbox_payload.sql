-- Additive forward-only schema v5: freeze serialized CI callback payload bytes per outbox row
-- so retries and redrives preserve byte-identical body_sha256 for the same X-Orion-Nonce even
-- across process restarts or ORION_MEGA2_DETAILS_URL_BASE configuration changes (ADR-CLB-02).
ALTER TABLE ci_callback_outbox
    ADD COLUMN payload_json TEXT,
    ADD CONSTRAINT ci_callback_outbox_payload_json_check CHECK (
        payload_json IS NULL OR octet_length(payload_json) <= 16384
    );

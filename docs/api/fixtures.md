# orion.v1 fixtures

JSON fixtures for `orion-contracts` live in `crates/orion-contracts/fixtures/`.
Tests load them with `CARGO_MANIFEST_DIR`; do not copy JSON into other crates.

## Layout

- `http/` — `POST /v1/tasks` and the control-plane HTTP DTOs
- `error/` — error envelope
- `ws/` — worker WebSocket frames, including `target_status`
- `sse/` — log SSE events and resume cursors
- `jwt/` — service JWT claims for `TEST_JWT_POLICY`, `SERVER_HTTP_JWT_POLICY`,
  and `SERVER_RUNNER_JWT_POLICY` (no compact JWS, no signing keys)
- `object-key/` — log, log-manifest, and image object key strings
- `log/` — compact log manifest JSON (no chunk key lists)

Success fixtures must deserialize and pass `validate()`. Rejection fixtures must
fail closed for the documented reason (unknown type, empty targets, expired
JWT, scheduler audience or foreign scope against a server policy, illegal
cursor, traversal, environment boundary, non-sha256 image key, unavailable
envelope, zero `last_sequence`).

The inventory in `orion_contracts::INVENTORY` is the authoritative list of
owner, version, fixture path, snapshot path, and owning test target.

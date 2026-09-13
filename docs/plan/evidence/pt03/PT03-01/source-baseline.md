# PT03-01 Mega log source baseline

Date: 2026-09-13 (rechecked 2026-09-14)
Owner: orion2 repository maintainer
Card: PT03-01

Mega has no Git metadata. SHA-256 is the content pin. These files are anti-patterns and are not path dependencies.

| 路徑 | SHA-256 | Bytes |
|---|---|---:|
| `/run/media/genedna/data/mega/orion-server/src/log/log_service.rs` | `dfbd6d64a035e0da597929345ff75410d923040d310d93e1d1ea984c47c8e807` | 18828 |
| `/run/media/genedna/data/mega/orion-server/src/log/store/local_log_store.rs` | `a1674f9f13d7cb142fb933c87aaf7a6c7b034eb9c27182ba9c611429e466bc5d` | 3487 |
| `/run/media/genedna/data/mega/orion-server/src/log/store/noop_log_store.rs` | `872edb41afc727f6c9fbd05da5eacb62713aa7bee08f69b5276e6c88e91bfbff` | 767 |

Recalculated with SHA-256 of the file bytes on 2026-09-14. Values match `docs/plan/plan-20260914.md`.

Must-avoid behaviors: local filesystem as log truth, whole-file upload at build complete, no per-chunk object key, no `lease_id`, no cursor metadata.

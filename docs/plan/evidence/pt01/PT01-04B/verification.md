# PT01-04B verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-04B
Compatible baseline: `bd8c7b676ef0d06a27d72ab339fbfaf7c31f62d8` (PT01-04V evidence commit)
Source SHAs: `47065ef819aac3e6d4a62b4041103f2ed31459f5`, `c78e635aaa32f9076996609f26d236dc616a2d84`, `de54c3ed31c76a496a134f18369d956b2ba63029`, `42c83152c38b8114f350f7828d843fe5192e3595`

## Commands

### `cargo test -p orion-test-support --test blackbox -- --nocapture`

```
running 6 tests
test hang_is_reaped ... ok
test http_error_envelope ... ok
test http_success ... ok
test secret_is_redacted ... ok
test sse_log_events ... ok
test ws_heartbeat ... ok
test result: ok. 6 passed; 0 failed; 0 ignored
```

Non-zero case count: 6. Binary path from `CARGO_BIN_EXE_pt01-blackbox-fixture`.

Per-case 30s bound covers LISTENING startup and HTTP/WS/SSE socket I/O (`connect_timeout` plus read/write timeouts). Fixture Drop/panic path SIGTERM, waits 5s, then SIGKILL the process group and asserts `/proc/<pid>` and `pgrep -g` are empty.

### `scripts/ci/run-blackbox.sh`

Overall 300s watchdog. On timeout, panic leftover, or EXIT, the wrapper SIGTERM cargo descendants and each fixture process group, waits 5s, SIGKILL remaining trees, reaps, and fails if any `pt01-blackbox-fixture` process remains. Server header is `pt01-blackbox-fixture`; this is not an Orion server.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09630-bd8b-74c2-b42b-0c13b89db5d5` (model gpt-5.6-terra) gave **PASS**. No open P0/P1 findings.

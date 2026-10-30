# orion2 基本控制面计划（2026-10-27）

## 文档职责

**执行版本：** 本文件是 PT-04 的唯一现行日期计划，模板为 `plan-template.md` `v2.14-orion`。`plan-20260915.md` 已关闭，不得再派工。

本文解决「库已经能保存任务和日志，但没有进程可供调用」的问题。交付一个 loopback `orion-server`：service JWT 可以提交 Buck target、查询、重试，并用 cursor 续读日志；worker 经 WebSocket 领取带 `lease_id` 的任务，把日志写入对象存储并完成 attempt。

本文只规划任务，不宣称实现完成。落地时每张卡先刷新源码锚点，再按任务卡验收。

### 适用范围

- 新 crate `crates/orion-server` 的 HTTP、WebSocket 与 SSE。
- `orion.v1` 上完成本闭环所需的 WS 字段、查询 DTO 和 server JWT policy。
- 现有 `orion-db` 与 `orion-logs` 的调用，以及 CI 对 ignored 集成测试的接入。

### 非目标

- 不实现真实 Buck2 runner、KVM、image catalog HTTP 或 MegaUI 页面。
- 不把 Orion 装回 mega2，不恢复 Bellatrix 或 `/v2/task`。
- 不把仓库路径、commit 或 CL 写入任务体。
- 不升级 PostgreSQL schema，不把日志字节写入数据库。

### 成功定义

- 测试 JWT `POST /v1/tasks` 得到 `accepted`。
- loopback worker 以 `runner.connect` 注册后收到带 `lease_id` 的 `task`，至少一条 `output` 进入 RustFS。
- SSE 按 cursor 补读，不重复、不遗漏。
- 未授权注册、重复 connected session、跨 environment、缺 `lease_id`、旧 lease 的 complete 全部 fail-closed。
- `cargo test --workspace` 不启动 Docker。需要服务的证明来自 ignored 测试和 `orion2 CI`。
- 全部非延后卡 `Lifecycle=done` 且 `Acceptance=complete` 后，才可把 `plan-long.md` 的 PT-04 写成已实现。

## 事实基线

核对日期 2026-10-27。行号在每张卡开工时按 ER-02 刷新。

| 类别 | 当前事实 | 证据 |
|---|---|---|
| workspace | members 为 `orion-contracts`、`orion-db`、`orion-logs`、`orion-test-support`。没有 `orion-server`。edition 2024，`rust-version` 1.98.0，`publish = false` | `Cargo.toml` |
| server 入口 | 无 axum 路由，无二进制 | 同上 |
| scheduler 入口 | 无 `orion-scheduler` crate | 同上 |
| 协议 | OpenAPI 只有 `POST /v1/tasks`。`TaskCreateRequest` 只有 namespace、version、environment_id、targets。`WsMessage` 的 Task/Ack/Output/Complete 没有 `lease_id`，没有 `target_status`。`TEST_JWT_POLICY` 的 aud 是 `orion.v1.scheduler`，scope 是 `runner.dispatch` | `crates/orion-contracts/src/openapi.rs`、`http.rs`、`ws.rs`、`jwt.rs` |
| 数据 | schema v1+v2。已有 `submit_task`、`get_task`、`retry_task`、`claim_next_pending_attempt`、`ack_lease`、`complete_attempt`、`upsert_target_status`、`init_log_cursor`、`expire_leases`、`require_active_lease`。`retry_task` 只在 task 与最新 attempt 都是 `failed` 时插入新 attempt。没有 `get_latest_attempt`、`get_active_lease`、启动 session fence、pending cap、target-status 列表 | `crates/orion-db/src/tasks.rs`、`leases.rs` |
| object storage | `LogService::append_chunk`、`finalize_logs`、`read_logs`、`LogHub` 已在库内。没有 TCP 入口 | `crates/orion-logs/src/lib.rs` |
| 配置 | `.env.test` 提供测试 PG 与 S3。没有 JWT HMAC secret 键 | `.env.test.example` |
| 测试 | `FakeWorker` 的内存 lease 只有 task_id 与 attempt_id。CI 在 teardown 前跑 orion-db 与 orion-logs 的 ignored 测试 | `crates/orion-test-support/src/fake_worker/mod.rs`、`scripts/ci/run-integration.sh` |
| 外部参照 | mega2 已删除 Orion 表和 `[build]` / `[orion_server]` 配置，`src/bellatrix/` 不存在。Buck 与 artifact 路由不是调度器。megaui adapter 没有 build 路由 | `mega2/src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs`、`mega2/src/config/validate.rs`、`megaui/apps/web/lib/adapter/handlers/`，2026-10-27 只读核对 |

### 当前缺口

| ID | 缺口 | 影响 | 证据 | 计划动作 |
|---|---|---|---|---|
| GAP-01 | 无 server 进程 | 无法提交或调度 | `Cargo.toml` | PT04-01 |
| GAP-02 | WS 无 lease_id，HTTP 无查询 DTO | 契约不完整 | `ws.rs`、`openapi.rs` | PT04-02、PT04-10 |
| GAP-03 | 无 cap、fence、latest attempt、active lease、target 列表 | 查询和重启会发明 SQL | `tasks.rs`、`leases.rs` | PT04-03、PT04-11 |
| GAP-04 | 无 HTTP 创建、查询、重试 | 调用方无法提交 | 无路由 | PT04-04、PT04-12 |
| GAP-05 | 无 worker register 与 dispatch | worker 拿不到任务 | 无路由 | PT04-05、PT04-14 |
| GAP-06 | ack、output、complete 没有接到库 | 日志不能成为事实 | `append.rs` | PT04-13、PT04-06 |
| GAP-07 | 无 SSE 与 target 查询 | 不能续读日志 | 无路由 | PT04-07 |
| GAP-08 | 无 janitor | 超时 lease 不释放 | `expire_leases` 无调用方 | PT04-08 |
| GAP-09 | CI 不跑 server ignored 测试 | 远端不能证明控制面 | `check-evidence.sh` | PT04-04 起逐个接入，PT04-09 收口 |

## 与其它计划的关系

| 计划/文档 | 关系 | 本计划处理 |
|---|---|---|
| `plan-long.md` PT-04 | 本能力的长期条目 | 状态为已排期，只链接本文件。CI 全绿后的文档提交才写已实现 |
| `plan-20260912.md` 至 `plan-20260914.md` | PT-01 至 PT-03 已实现 | 关闭为已交付。复用库，不重做 |
| `plan-20260915.md` | 未执行的旧 PT-04 日期计划 | 关闭并由本文件取代 |
| `plan-long.md` PT-05 至 PT-10 | 候选 | 不打开 |
| mega2 PT-06 / PT-07 / PT-08 | 移植进 mega2 | 不采纳。不改 mega2 |
| megaui OP-05 / OP-07 | 旧 trigger API | 不纳入本期。不改 megaui |

执行时只读本文件和当前源码。`plan-20260915.md` 不再是规范。

## 评审结论与修订记录

| 维度 | 结论 | 修订动作 |
|---|---|---|
| 合理性 | 库已交付，缺的是进程 | 只做控制面 |
| 可行性 | Postgres、RustFS、loopback 足够 | ignored 集成测试 |
| 任务卡粒度 | 每个开工卡一个行为轴 | 六十二张卡。错帧拒绝是 PT04-24。重启恢复是 PT04-26 |
| 依赖与顺序 | 全串行、无环 | 实施顺序 |
| 完整性 | 每个新 ignored target 由引入它的卡接入 CI | GC-06 |
| 安全性 | JWT、lease、environment 失败即拒绝 | ADR-BCP-04 |
| 功能正确性 | 空日志不能进入终态 | PT04-06 |
| 接口兼容 | breaking WS，version 仍为 1 | ADR-BCP-04 |
| 数据流与控制流 | 队列在 PostgreSQL | ADR-BCP-04 |
| 性能与容量 | body 65536，pending 100 | PT04-04、PT04-03 |
| 可靠性与容错 | fence、janitor、崩溃窗口、单 AppState、重启重送 | PT04-15、PT04-08、PT04-69、PT04-23、PT04-26 |
| 可维护性 | server 调用现有库函数 | `require_active_lease`、`init_log_cursor` |

### 修订历史

| 时间 | 触发 | 变更内容 | 原卡 → 新卡 | 受影响的引用 |
|---|---|---|---|---|
| 2026-10-27 06:13:27 UTC | 按 v2.14-orion 成稿 | 关闭 `plan-20260915.md` | 旧 PT04 卡 → 本文件 | `plan-long.md`、`plan-status.md` |
| 2026-10-27 06:40:39 UTC | Claude R1 FAIL | 补齐契约形状，拆出 PT04-10 | PT04-02 → PT04-02, PT04-10 | 审计表 |
| 2026-10-27 06:56:05 UTC | Claude R2 FAIL | 按谓词拆卡；补 OpenAPI 写集、游标、CI 同卡接入 | PT04-03 → PT04-03, PT04-11；PT04-04 → PT04-04, PT04-12；PT04-05 → PT04-05, PT04-14；另增 PT04-13 | 实施顺序、审计表、`plan-status.md` |
| 2026-10-27 07:10:12 UTC | Claude R3 FAIL | 补 DTO 快照与 lib.rs 写集、启动 fence、create audit、可复制的 evidence 命令 | 无新卡 | PT04-10、PT04-05、PT04-04、PT04-09、PT04-14 |
| 2026-10-27 08:42:14 UTC | Codex R5 FAIL | 按单一行为轴拆卡；补调度触发、断线、帧绑定、路由 scope、cap 锁、分页与 SSE 翻页；去掉 S3 region | PT04-03/04/07/08/11/13 拆出 PT04-15 至 PT04-23 | 实施顺序、审计表、`plan-status.md` |
| 2026-10-27 08:57:09 UTC | Codex R6 FAIL | 补 http 写集、lease 到期、四标识拒绝、路由分页、janitor 停止、HTTP actor、OpenAPI 安全声明；拆出重启卡 | PT04-06 的错帧 AC → PT04-24；PT04-23 的重启 → PT04-26 | 实施顺序、审计表、追溯表、`plan-status.md` |
| 2026-10-27 10:15:56 UTC | Codex R14 FAIL | finalize 成功但 complete 未落地时，janitor 把 attempt 标成 failed，不放回 pending | 新增 PT04-69 | 实施顺序、故障矩阵、`plan-status.md` |
| 2026-10-27 10:22:23 UTC | Codex R15 FAIL | 崩溃窗口改由 `expire_leases` 在同一事务内把 lease 标成 expired，并把 attempt 与 task 都标成 failed；并发 claim 拿不到该 attempt | PT04-69 写集扩到 `orion-db` | 审计表、追溯表、故障矩阵、`plan-status.md` |
| 2026-10-27 10:08:13 UTC | Codex R13 FAIL | TargetStatus 纳入 lease_id 集合；cursor 改到发帧前与 append 前；列表顺序单独验收 | 新增 PT04-68 | 实施顺序、`plan-status.md` |
| 2026-10-27 09:59:56 UTC | Codex R12 FAIL | 补 WS heartbeat 续租与错 worker 拒绝；PT04-65 补 environment、jti、nbf | 新增 PT04-67 | 实施顺序、`plan-status.md` |
| 2026-10-27 09:52:05 UTC | Codex R11 FAIL | 改正签名优先级；计划正文补终止链兜底；补 retry attempt_id、整项 target 映射、retry 404/503 与幂等 409 | 新增 PT04-66 | 模板、实施顺序、`plan-status.md` |
| 2026-10-27 09:44:32 UTC | Codex R10 FAIL | 去掉隐藏谓词；补错误 envelope、DTO validate、WS 升级拒绝、lease_id 集合、req 改私有生成；对齐终止链与 ER-07 | 新增 PT04-59 至 PT04-65 | 实施顺序、审计表、模板、`plan-status.md` |
| 2026-10-27 09:32:56 UTC | Codex R9 FAIL | canonical targets；配置从骨架拆出；补 workers security、Idempotency-Key、retry 凭证、到期 output/complete、target 行内容、PT04-09 双提交 revert | 新增 PT04-55 至 PT04-58 | 实施顺序、审计表、`plan-status.md` |
| 2026-10-27 09:25:12 UTC | Codex R8 FAIL | 改正 WS request_id；JWT 按失败种类同时验收响应与不写库；补配置、OpenAPI、过期 lease、列表 not_found、成功响应字段 | 新增 PT04-40、PT04-42、PT04-45 至 PT04-48、PT04-51 至 PT04-54 | 实施顺序、审计表、`plan-status.md` |
| 2026-10-27 09:12:15 UTC | Codex R7 FAIL | 按谓词拆开响应与不写库；拆出 fence、heartbeat、断线、DTO、JWT、Idempotency-Key、SSE 结束；S 卡改为 M | 新增 PT04-27 至 PT04-39 | 实施顺序、审计表、追溯表、`plan-status.md` |

## 已决议设计决策

### ADR-BCP-01: 控制面只属于 orion2

- **Status:** Accepted
- **Context:** mega2 已删除 Orion 表，并拒绝 `[build]` 与 `[orion_server]`。
- **Decision:** 本计划只改 orion2。
- **Alternatives considered:** 把控制面装回 mega2。拒绝。
- **Consequences:** Buck 上传和 artifact API 不承担调度。
- **Revisit when:** 另有日期计划要求 mega2 持有构建队列。

### ADR-BCP-02: MegaUI 本期不是调用方

- **Status:** Accepted
- **Context:** megaui 没有 build 路由。
- **Decision:** 本期不改 megaui。浏览器不持有 service JWT。
- **Alternatives considered:** 本期做构建页。拒绝。
- **Consequences:** 以后的 BFF 对接 `/v1`。
- **Revisit when:** 本计划完成后立项 PT-09。

### ADR-BCP-03: 任务体只有 environment 和 targets

- **Status:** Accepted
- **Context:** `TaskCreateRequest` 没有仓库、commit 或 CL。
- **Decision:** body 保持现有字段。幂等键和 request id 放 HTTP 头。
- **Alternatives considered:** 本期加列。拒绝。
- **Consequences:** 源坐标绑定是 `DEFER-BCP-01`。
- **Revisit when:** 有确定的源身份契约。

### ADR-BCP-04: 控制面协议

- **Status:** Accepted
- **Context:** 完成消息必须携带 `lease_id`。旧 Mega 的内存队列和 `/v2` 不能复制。
- **Decision:** 线上形状以本节为准。namespace 仍是 `orion.v1`，version 仍是 1。

  路径：`GET /v1/health`、`POST /v1/tasks`、`GET /v1/tasks/{task_id}`、`POST /v1/tasks/{task_id}/retry`、`GET /v1/attempts/{attempt_id}/logs`、`GET /v1/attempts/{attempt_id}/targets`、`GET /v1/workers`（WebSocket）。

  WebSocket。`Task`、`Ack`、`Output`、`Complete` 增加必填 `lease_id`。`Register` 与 `Heartbeat` 不加。新增：

  ```text
  TargetStatus {
    namespace, version, worker_id, task_id, attempt_id, lease_id,
    target_path, target_package, target_name, target_configuration,
    category, identifier, action, status
  }
  ```

  `status` 只允许 `pending`、`running`、`success`、`failed`。PT04-02 是唯一可以改 `ws.rs` 字段的卡。

  HTTP DTO，全部 `deny_unknown_fields`。时间是 RFC3339 纳秒字符串。不把 `chrono` 放进 `orion-contracts`。

  ```text
  HealthResponse { namespace, version, status: "ok" }
  TaskGetResponse { namespace, version, task_id, attempt_id, status, targets, created_at, updated_at }
  RetryRequest { namespace, version }
  RetryResponse { namespace, version, task_id, attempt_id, status: "accepted" }
  TargetStatusListResponse { namespace, version, items, next_cursor }
  TargetStatusItem {
    namespace, version, status_id, attempt_id, task_id,
    target_path, target_package, target_name, target_configuration,
    category, identifier, action, status, created_at, updated_at
  }
  ```

  `POST /v1/tasks` 的 body 仍是 `TaskCreateRequest`。`TaskGetResponse.status` 来自最新 attempt。列表 `limit` 默认 50，合法范围 1 到 100。超出该范围时返回 invalid_request。cursor 是 `updated_at|status_id`。无法解析时返回 invalid_request。其他 environment 的 attempt 返回 not_found。

  `GET /v1/health` 无 JWT。其它受保护 HTTP 要求 Bearer。`X-Request-Id` 必填。它写入 `ErrorEnvelope.error.request_id`，也写入 submit 与 retry 的 `request_id`。`Idempotency-Key` 只在 create 必填。

  JWT。保留 `TEST_JWT_POLICY`。两个新 policy 的 `iss` 是 `https://orion.test/issuer`，`aud` 是 `orion.v1.server`，`max_ttl_secs` 是 900。验签只用 HMAC-SHA256。库自带的 exp、nbf、aud 校验关闭，然后再跑 `JwtClaims::validate`。路由在 policy 通过之后还要检查本路由的 scope。`POST /v1/tasks` 与 retry 只接受 `task.write`。`GET /v1/tasks/{task_id}` 与 `GET .../targets` 只接受 `task.read`。`GET .../logs` 只接受 `log.read`。WebSocket 只接受 `runner.connect`。其它 scope 返回 401。`credential_id` 存 `worker_id`。

  受保护 HTTP 缺少 `X-Request-Id`，或该头不是合法 id 时，返回 400，并且不写数据库。头合法时，错误 envelope 的 `error.request_id` 等于该头。缺少或非法 `X-Request-Id` 时 `error.code` 是 `invalid_request`。JWT 或 scope 失败时 `error.code` 是 `invalid_jwt`。cap 映射的 `error.code` 是 `unavailable`。

  进程配置。二进制读取 `ORION_LISTEN`、`ORION_DATABASE_URL`、`ORION_JWT_HMAC_SECRET`、`ORION_S3_ENDPOINT`、`ORION_S3_BUCKET`、`ORION_S3_ACCESS_KEY_ID`、`ORION_S3_SECRET_ACCESS_KEY`。不读取 region。`AwsS3Config` 继续使用现有硬编码 region `us-east-1`。本计划不改 `crates/orion-logs/src/s3.rs`。`ORION_LISTEN` 必须是 `127.0.0.1:<port>`。测试 HMAC 键是 ignored `.env.test` 里的 `ORION_TEST_JWT_HMAC_SECRET`。example 里的测试字符串不是生产密钥。

  `TaskCreateRequest.environment_id` 必须等于 JWT 的 `environment_id`。不相等时返回 `not_found`。

  WebSocket 的 `actor` 是 JWT `sub`。`request_id` 由 server 在调用 `register_session` 之前自行生成。它不调用 `IdGenerator`，因此不必属于 `ID_PREFIXES`。它必须通过 `validate_id`。它不是 session id。session id 仍由 `register_session` 在函数内部生成，并作为 audit 的 target。register 的 audit action 是 `worker.register`。HTTP 的 `actor` 也是 JWT `sub`，但只有 `sub` 通过 `validate_id` 才调用 `submit_task` 或 `retry_task`。`sub` 含 `:` 时返回 401，不写 task。成功 create 与成功 retry 的 audit actor 等于 JWT `sub`。

  缺少 Bearer、Bearer 不是 compact JWS、ttl 大于 900、`environment_id` 未通过 `validate_id`、`jti` 未通过 `validate_id`，都返回 401，并且不写 task 或 attempt。`X-Request-Id` 不是合法 id 时返回 400，并且不写 task 或 attempt。logs GET 同样要求这个头合法。

  首次 create 返回 200。`TaskCreateResponse.status` 是 `accepted`。其中的 `task_id` 与 `attempt_id` 等于新插入的行。`TaskGetResponse.created_at` 取 tasks 行的 `created_at`。`updated_at` 取 tasks 行的 `updated_at`。`attempt_id` 与 `status` 取最新 attempt。`targets` 等于按首次出现顺序去重后的 canonical targets。重复项不恢复。

  ack、output、complete 与 target_status 在写库前调用 `require_active_lease`。lease 已到期时返回 `stale_lease`，不调用 `append_chunk`、`finalize_logs` 或 `complete_attempt`，也不修改 attempt、lease 或 target_statuses。列表函数对不存在的 attempt 返回 not_found。其他 environment 的 attempt 也返回 not_found。

  OpenAPI 错误状态集合：`POST /v1/tasks` 与 retry 是 400、401、404、409、503。`GET /v1/tasks/{task_id}`、logs GET、targets GET 是 400、401、404。

  调度。`try_dispatch` 在 register 成功、heartbeat、create 成功、retry 成功之后运行。已有活跃 lease 时重送同一个 `lease_id`，不再次 claim。否则 claim。accept 之前调用 `mark_connected_sessions_disconnected`。该函数只把 connected session 改成 disconnected，不改 lease，也不改 attempt。WebSocket 关闭时调用已有 `disconnect`。session 变为 disconnected。lease 保持原状态。之后同一 worker 可以再次 register，并重送未完成 lease。每个 environment 最多 100 个 pending attempt。计数之前对 `environments` 行 `SELECT ... FOR UPDATE`。超出时 message 为 `pending attempt queue is full`。retry 插入新 attempt 时使用同一把锁和同一个上限。

  写帧绑定。ack、output、complete、target_status 在调用数据库之前，把帧里的 `task_id`、`attempt_id`、`lease_id`、`worker_id` 与该连接缓存的 `ClaimResult` 逐项比较。任一不相等则返回 `stale_lease` 文本帧，并且不调用 `ack_lease`、`append_chunk`、`finalize_logs`、`complete_attempt` 或 `upsert_target_status`。

  列表顺序是 `updated_at` 升序，然后 `status_id` 升序。本页满额时 `next_cursor` 指向下一行。相邻两页的 `status_id` 不相交。按 `next_cursor` 翻到没有下一页之后，见到的 `status_id` 集合等于全量。

  SSE。历史条数大于 `LOG_READ_LIMIT_DEFAULT` 时按页循环，直到读完。subscribe 与历史读取之间出现的 chunk 只发送一次。`log.complete` 即使与最后一条 chunk 共用 sequence，也要发送一次。finalize 之后才连接的客户端仍收到 `log.complete`，然后流结束。

  发送 task 之前调用 `ensure_log_cursor`：游标不存在时 `init_log_cursor`，已存在时把 conflict 当作成功。append 之前再调用一次。

  output 调用 `append_chunk`。complete 先 `finalize_logs` 再 `complete_attempt`。若 `finalize_logs` 已成功而 `complete_attempt` 尚未落地，`expire_leases` 在同一事务里把 lease 标成 `expired`，并把 attempt 与 task 都标成 `failed`。不放回 `pending`。manifest 保留。事务提交前并发 claim 拿不到该 attempt。没有 output 时，`success=true` 与 `success=false` 都不进入终态。lease 不匹配时返回 `stale_lease` 文本帧。断线不把 lease 标过期。ack 的 true 和 false 调用已有 `ack_lease`。

  SSE 先 subscribe，再读历史，再接 live。`after` 与 `Last-Event-ID` 数值不同则 400。`Lagged` 写一条不进入 `SseEvent` 的 error 帧后结束。

  HTTP body 超过 65536 字节时拒绝，不插入 task。WebSocket 首帧必须在 5 秒内是合法 register。同一个 pool 上同时存在的第二个 `AppState` 在调用 fence 之前返回 `conflict`，不 listen，不修改已有 session。第一个监听端口仍然接受连接。第一个 server 停止并释放守卫之后，新的 `AppState` 可以 listen。通过守卫的 serve 在 accept 之前执行 fence。未过期 lease 重送原来的 `lease_id`。已过期 lease 不重送。

- **Alternatives considered:** 继续执行 `plan-20260915.md`。拒绝。允许空日志失败 complete。拒绝。
- **Consequences:** 旧 WS JSON 一律拒绝。字段只在 PT04-02 与 PT04-10 修改。
- **Revisit when:** PT-05 需要新帧。

### ADR-BCP-05: 证据与发布

- **Status:** Accepted
- **Context:** 新模板禁止另建 evidence 目录。仓库尚未发布容器。
- **Decision:** 证据只写入本文件。`Version increment` 为 `N/A`。D 组是 `orion2 CI`。
- **Alternatives considered:** 新建 `evidence/pt04/`。拒绝。每卡 patch bump。拒绝。
- **Consequences:** 历史 evidence 目录保持不动。
- **Revisit when:** 出现容器发布卡。

## 全局工程约束

本计划执行 `plan-template.md` 的 GC-01 至 GC-14、ER-01 至 ER-14，以及下面的 G-01 至 G-11。六十二张卡全串行。新增的 ignored `--test` target 由引入它的那张卡同时改 `run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` 和 `validate-workflow.py`。

## 执行检查必备需求（强制）

- D 组是 `.github/workflows/ci.yml` 的 job `pt01`。
- `artifacts/pt01/<RUN_ID>/` 是被忽略的 CI 产物。计数只摘进本文件。
- PT04-09 预登记终止链：代码提交后停在 `remote-pending`。CI 全绿后的文档提交把 PT-04 写成已实现。该文档提交的 CI 观察由下一次 `plan-status.md` 例行同步补记。若到下一工作日仍无例行同步，操作者写一笔只维护 `plan-status.md` 的补记提交。该提交不属于本计划终止链，也不重启终止链。

## 实施顺序

`PT04-01 -> PT04-40 -> PT04-55 -> PT04-02 -> PT04-33 -> PT04-10 -> PT04-42 -> PT04-45 -> PT04-46 -> PT04-03 -> PT04-15 -> PT04-11 -> PT04-16 -> PT04-31 -> PT04-17 -> PT04-68 -> PT04-18 -> PT04-04 -> PT04-59 -> PT04-60 -> PT04-51 -> PT04-48 -> PT04-53 -> PT04-34 -> PT04-35 -> PT04-36 -> PT04-19 -> PT04-52 -> PT04-12 -> PT04-62 -> PT04-61 -> PT04-37 -> PT04-38 -> PT04-54 -> PT04-56 -> PT04-66 -> PT04-05 -> PT04-64 -> PT04-65 -> PT04-30 -> PT04-14 -> PT04-67 -> PT04-13 -> PT04-27 -> PT04-21 -> PT04-28 -> PT04-58 -> PT04-06 -> PT04-57 -> PT04-32 -> PT04-24 -> PT04-29 -> PT04-47 -> PT04-07 -> PT04-39 -> PT04-22 -> PT04-63 -> PT04-08 -> PT04-69 -> PT04-23 -> PT04-26 -> PT04-09`

### 依赖登记表

| ID | 方向 | 类型 | 对象 | Owner | 可用判据 | 失败策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付库 | orion-contracts、orion-db、orion-logs | orion2 maintainer | `cargo test --workspace` 在开工时通过 | 先修库 |
| DEP-02 | incoming | 基础设施 | PostgreSQL + RustFS | orion2 maintainer | `scripts/test-infra/check-ready.sh` | ignored 测试 blocked |
| DEP-03 | incoming | 外部 | mega2、megaui | 各仓库 maintainer | 本计划不改这两个仓库 | 不阻塞 |

### 发布分组与并发窗口

无 `REL-*`。六十二张卡都是 `independent`，由 orion2 repository maintainer 串行推送。

### Phase 0: 文档切换

- 本文件已经取代 `plan-20260915.md`。

**退出条件:**

- 没有第二份可派工的 PT-04 日期计划。

### Phase 1: 契约与查询

- PT04-01、PT04-40、PT04-55、PT04-02、PT04-33、PT04-10、PT04-42、PT04-45、PT04-46、PT04-03、PT04-15、PT04-11、PT04-16、PT04-31、PT04-17、PT04-68。

**退出条件:**

- workspace 能编过 `orion-server`。WS 与 HTTP 契约测试通过。cap 与列表有库测试。

### Phase 2: 进程闭环

- PT04-18、PT04-04、PT04-59、PT04-60、PT04-51、PT04-48、PT04-53、PT04-34、PT04-35、PT04-36、PT04-19、PT04-52、PT04-12、PT04-62、PT04-61、PT04-37、PT04-38、PT04-54、PT04-56、PT04-66、PT04-05、PT04-64、PT04-65、PT04-30、PT04-14、PT04-67、PT04-13、PT04-27、PT04-21、PT04-28、PT04-58、PT04-06、PT04-57、PT04-32、PT04-24、PT04-29、PT04-47、PT04-07、PT04-39、PT04-22、PT04-63、PT04-08、PT04-69、PT04-23、PT04-26。

**退出条件:**

- fake client 能走完 submit、retry、dispatch、ack、output、complete、SSE、lease 过期和重启重送。

### Phase 3: CI 收口

- PT04-09。

**退出条件:**

- 远端 `orion2 CI` 全绿。`check-evidence.sh` 的退出码是 0。

## 任务卡

### 任务卡粒度规则（强制）

本计划不设 `EX-*`。下列规则与 `plan-template.md` 相同，这里照录，避免执行时只看本文件而漏掉。

- **G-01：** 一张卡只有一个可独立恢复的行为轴。
- **G-02：** 同一行为轴的实现、测试和必要文档在同一张卡。
- **G-03：** implementation 的 AC 与 Verification 各不超过 8 个独立谓词。
- **G-04：** 开工卡只允许 S 或 M。
- **G-05：** 不依赖「见上卡」。Verification 是可复制命令。
- **G-06：** 依赖无环，只引用任务 ID 或 `DEP-*`。
- **G-07：** 会改代码的卡默认 independent。
- **G-08：** 家族卡的发布点类型是 release。本计划不使用家族卡。
- **G-09：** 拆分时原编号留在主轴，新编号追加。
- **G-10：** 实现写集相交则禁止并发。本计划用顺序边解决。
- **G-11：** 每张卡声明 Task type。

### 字段全局默认与例外

- **Release boundary 默认:** `independent`
- **Task type 默认:** `implementation`
- **Rollback mode 默认:** `revert`
- **Migration and rollback 默认:** `N/A：无 schema 迁移`
- **Security and privacy 默认:** 继承 GC-07、GC-11、ER-11
- **Performance budget 默认:** 继承 GC-10
- **Version increment 默认:** `N/A`
- **Release write set 默认:** 仅 PT04-01 包含 `Cargo.lock`

无 `EX-*`。

#### 任务卡粒度审计表

| 任务 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| PT04-01 | implementation | server 骨架与依赖 | revert 该提交 | yes | yes | 7/8 | 4/8 | 2/4 | M | DEP-01 | 序列化于后续全部卡 | independent | N/A | N/A |
| PT04-40 | implementation | 进程配置 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/3 | M | PT04-01 | 序列化于 PT04-01 | independent | PT04-01 | N/A |
| PT04-55 | implementation | listen 地址 | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/2 | M | PT04-40 | 序列化于 PT04-40 | independent | PT04-40 | N/A |
| PT04-02 | implementation | WS 帧字段 | revert 该提交 | yes | yes | 7/8 | 4/8 | 2/4 | M | PT04-55 | 序列化于 PT04-55 | independent | N/A | N/A |
| PT04-33 | implementation | HTTP DTO 快照 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/2 | M | PT04-02 | 序列化于 PT04-02 | independent | PT04-10 | N/A |
| PT04-10 | implementation | 公开 HTTP 契约 | revert 该提交 | yes | yes | 8/8 | 3/8 | 1/4 | M | PT04-33 | 序列化于 PT04-33 | independent | PT04-02 | N/A |
| PT04-42 | implementation | OpenAPI security | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-10 | 序列化于 PT04-10 | independent | PT04-10 | N/A |
| PT04-45 | implementation | OpenAPI DTO 引用 | revert 该提交 | yes | yes | 7/8 | 1/8 | 1/1 | M | PT04-42 | 序列化于 PT04-42 | independent | PT04-10 | N/A |
| PT04-46 | implementation | OpenAPI 错误状态 | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/1 | M | PT04-45 | 序列化于 PT04-45 | independent | PT04-10 | N/A |
| PT04-03 | implementation | pending cap | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/4 | M | PT04-46, DEP-02 | 序列化于 PT04-46 | independent | N/A | N/A |
| PT04-15 | implementation | session fence | revert 该提交 | yes | yes | 3/8 | 1/8 | 1/2 | M | PT04-03, DEP-02 | 序列化于 PT04-03 | independent | PT04-03 | N/A |
| PT04-11 | implementation | 最新 attempt | revert 该提交 | yes | yes | 1/8 | 1/8 | 1/2 | M | PT04-15, DEP-02 | 序列化于 PT04-15 | independent | N/A | N/A |
| PT04-16 | implementation | 活跃 lease 查询 | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/2 | M | PT04-11, DEP-02 | 序列化于 PT04-11 | independent | PT04-11 | N/A |
| PT04-31 | implementation | heartbeat 到期 | revert 该提交 | yes | yes | 3/8 | 1/8 | 1/1 | M | PT04-16, DEP-02 | 序列化于 PT04-16 | independent | PT04-05 | N/A |
| PT04-17 | implementation | target status 列表 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/3 | M | PT04-31, DEP-02 | 序列化于 PT04-31 | independent | PT04-11 | N/A |
| PT04-68 | implementation | target 列表顺序 | revert 该提交 | yes | yes | 3/8 | 1/8 | 1/1 | M | PT04-17, DEP-02 | 序列化于 PT04-17 | independent | PT04-17 | N/A |
| PT04-18 | implementation | health | revert 该提交 | yes | yes | 3/8 | 1/8 | 1/2 | M | PT04-68, DEP-02 | 序列化于 PT04-68 | independent | PT04-04 | N/A |
| PT04-04 | implementation | HTTP 创建 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-18, DEP-02 | 序列化于 PT04-18 | independent | N/A | N/A |
| PT04-59 | implementation | 超限 body | revert 该提交 | yes | yes | 2/8 | 1/8 | 1/1 | M | PT04-04, DEP-02 | 序列化于 PT04-04 | independent | PT04-04 | N/A |
| PT04-60 | implementation | 错误 envelope | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/1 | M | PT04-59, DEP-02 | 序列化于 PT04-59 | independent | PT04-04 | N/A |
| PT04-51 | implementation | create 拒绝映射 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-60, DEP-02 | 序列化于 PT04-60 | independent | PT04-04 | N/A |
| PT04-48 | implementation | create 凭证与 header | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-51, DEP-02 | 序列化于 PT04-51 | independent | PT04-04 | N/A |
| PT04-53 | implementation | create 的 id 声明 | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/1 | M | PT04-48, DEP-02 | 序列化于 PT04-48 | independent | PT04-04 | N/A |
| PT04-34 | implementation | create 的声明失败 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-53, DEP-02 | 序列化于 PT04-53 | independent | PT04-04 | N/A |
| PT04-35 | implementation | create 的时间与 sub | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-34, DEP-02 | 序列化于 PT04-34 | independent | PT04-04 | N/A |
| PT04-36 | implementation | Idempotency-Key | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-35, DEP-02 | 序列化于 PT04-35 | independent | PT04-04 | N/A |
| PT04-19 | implementation | HTTP 查询任务 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-36, DEP-02 | 序列化于 PT04-36 | independent | PT04-04 | N/A |
| PT04-52 | implementation | 查询任务的拒绝 | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/1 | M | PT04-19, DEP-02 | 序列化于 PT04-19 | independent | PT04-19 | N/A |
| PT04-12 | implementation | HTTP retry | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-52, DEP-02 | 序列化于 PT04-52 | independent | PT04-04 | N/A |
| PT04-62 | implementation | retry 成功响应 | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/1 | M | PT04-12, DEP-02 | 序列化于 PT04-12 | independent | PT04-12 | N/A |
| PT04-61 | implementation | 运行时 DTO 校验 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-62, DEP-02 | 序列化于 PT04-62 | independent | PT04-04 | N/A |
| PT04-37 | implementation | retry 的声明失败 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-61, DEP-02 | 序列化于 PT04-61 | independent | PT04-12 | N/A |
| PT04-38 | implementation | retry 的时间与 sub | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-37, DEP-02 | 序列化于 PT04-37 | independent | PT04-12 | N/A |
| PT04-54 | implementation | retry 其余拒绝 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-38, DEP-02 | 序列化于 PT04-38 | independent | PT04-12 | N/A |
| PT04-56 | implementation | retry 的凭证 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-54, DEP-02 | 序列化于 PT04-54 | independent | PT04-12 | N/A |
| PT04-66 | implementation | retry 的 404 与 503 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-56, DEP-02 | 序列化于 PT04-56 | independent | PT04-12 | N/A |
| PT04-05 | implementation | WS 注册鉴权 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-66, DEP-02 | 序列化于 PT04-66 | independent | N/A | N/A |
| PT04-64 | implementation | WS 升级拒绝 | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/1 | M | PT04-05, DEP-02 | 序列化于 PT04-05 | independent | PT04-05 | N/A |
| PT04-65 | implementation | WS 声明拒绝 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-64, DEP-02 | 序列化于 PT04-64 | independent | PT04-05 | N/A |
| PT04-30 | implementation | accept 前调用 fence | revert 该提交 | yes | yes | 1/8 | 1/8 | 1/1 | M | PT04-65, DEP-02 | 序列化于 PT04-65 | independent | PT04-05 | N/A |
| PT04-14 | implementation | dispatch 触发 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/4 | M | PT04-30, DEP-02 | 序列化于 PT04-30 | independent | PT04-05 | N/A |
| PT04-67 | implementation | WS heartbeat | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/1 | M | PT04-14, DEP-02 | 序列化于 PT04-14 | independent | PT04-14 | N/A |
| PT04-13 | implementation | ack 成功 | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/2 | M | PT04-67, DEP-02 | 序列化于 PT04-67 | independent | N/A | N/A |
| PT04-27 | implementation | ack 错帧 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-13, DEP-02 | 序列化于 PT04-13 | independent | PT04-13 | N/A |
| PT04-21 | implementation | target status 成功 | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/2 | M | PT04-27, DEP-02 | 序列化于 PT04-27 | independent | PT04-13 | N/A |
| PT04-28 | implementation | target status 错帧 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-21, DEP-02 | 序列化于 PT04-21 | independent | PT04-21 | N/A |
| PT04-58 | implementation | target status 其余错帧 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-28, DEP-02 | 序列化于 PT04-28 | independent | PT04-28 | N/A |
| PT04-06 | implementation | output 与 complete | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-58, DEP-02 | 序列化于 PT04-58 | independent | N/A | N/A |
| PT04-57 | implementation | 到期 complete | revert 该提交 | yes | yes | 3/8 | 1/8 | 1/1 | M | PT04-06, DEP-02 | 序列化于 PT04-06 | independent | PT04-06 | N/A |
| PT04-32 | implementation | 连接关闭 | revert 该提交 | yes | yes | 2/8 | 1/8 | 1/1 | M | PT04-57, DEP-02 | 序列化于 PT04-57 | independent | PT04-06 | N/A |
| PT04-24 | implementation | output 错帧 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/1 | M | PT04-32, DEP-02 | 序列化于 PT04-32 | independent | PT04-06 | N/A |
| PT04-29 | implementation | complete 错帧 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-24, DEP-02 | 序列化于 PT04-24 | independent | PT04-24 | N/A |
| PT04-47 | implementation | complete 其余错帧 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-29, DEP-02 | 序列化于 PT04-29 | independent | PT04-29 | N/A |
| PT04-07 | implementation | SSE 日志 | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-47, DEP-02 | 序列化于 PT04-47 | independent | N/A | N/A |
| PT04-39 | implementation | SSE 结束 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-07, DEP-02 | 序列化于 PT04-07 | independent | PT04-07 | N/A |
| PT04-22 | implementation | HTTP 查询 target | revert 该提交 | yes | yes | 8/8 | 1/8 | 1/2 | M | PT04-39, DEP-02 | 序列化于 PT04-39 | independent | PT04-07 | N/A |
| PT04-63 | implementation | target 行字段 | revert 该提交 | yes | yes | 1/8 | 1/8 | 1/1 | M | PT04-22, DEP-02 | 序列化于 PT04-22 | independent | PT04-22 | N/A |
| PT04-08 | implementation | janitor | revert 该提交 | yes | yes | 5/8 | 1/8 | 1/2 | M | PT04-63, DEP-02 | 序列化于 PT04-63 | independent | N/A | N/A |
| PT04-69 | implementation | finalize 后的崩溃窗口 | revert 该提交 | yes | yes | 4/8 | 2/8 | 2/2 | M | PT04-08, DEP-02 | 序列化于 PT04-08 | independent | PT04-08 | N/A |
| PT04-23 | implementation | 单 AppState | revert 该提交 | yes | yes | 4/8 | 1/8 | 1/1 | M | PT04-69, DEP-02 | 序列化于 PT04-69 | independent | PT04-08 | N/A |
| PT04-26 | implementation | 重启后重送 | revert 该提交 | yes | yes | 6/8 | 1/8 | 1/1 | M | PT04-23, DEP-02 | 序列化于 PT04-23 | independent | PT04-23 | N/A |
| PT04-09 | implementation | CI 收口文档 | revert | yes | yes | 4/8 | 4/8 | 1/2 | M | PT04-26, DEP-02 | 序列化于 PT04-26 | independent | N/A | N/A |

### Task PT04-01: server 骨架、依赖与 HMAC helper

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 新增 `orion-server` 骨架。workspace 增加 `axum`、`jsonwebtoken`，并把 tokio 的 `net` feature 打开。`encode_test_jwt` 放在 `orion-test-support`。本卡不提供业务路由。

**Out of scope:** 路由由后续卡承接。`main.rs` 与 `config.rs` 由 PT04-40 与 PT04-55 承接。本卡不解析进程环境变量。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| workspace 没有 axum 或 jsonwebtoken | `Cargo.toml` |
| bootstrap 把成员固定为 4 个包 | `crates/orion-contracts/tests/bootstrap.rs`、`crates/orion-logs/tests/bootstrap.rs` |

**Acceptance criteria:**

- [x] `cargo metadata --no-deps` 的包名集合等于 `orion-contracts`、`orion-db`、`orion-logs`、`orion-server`、`orion-test-support`。
- [x] `encode_test_jwt` 的返回值是 HS256 compact JWS。
- [x] `crates/orion-server/Cargo.toml` 为 axum 启用 `ws` feature。
- [x] `InfraSession` 的 Debug 文本不含 HMAC 密钥。
- [x] workspace.dependencies 含 `axum`。
- [x] workspace.dependencies 含 `jsonwebtoken`。
- [x] tokio 的 workspace features 含 `net`。

**Verification:**

- [x] `cargo test -p orion-server --lib` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-contracts --test bootstrap` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-logs --test bootstrap` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-test-support --test jwt_helper` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: 修改 workspace Cargo.toml`

**Dependencies:** DEP-01

**Deliverables:** N/A

**Implementation write set:** `Cargo.toml`、`Cargo.lock`、`crates/orion-server/Cargo.toml`、`crates/orion-server/src/lib.rs`、`crates/orion-test-support/Cargo.toml`、`crates/orion-test-support/src/lib.rs`、`crates/orion-test-support/src/harness/infra.rs`、`crates/orion-test-support/tests/jwt_helper.rs`、`crates/orion-contracts/tests/bootstrap.rs`、`crates/orion-logs/tests/bootstrap.rs`、`.env.test.example`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `Cargo.lock`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/server.md` 只写 `ORION_LISTEN` 与 `ORION_*` 变量名。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=server 骨架与依赖; recovery=revert 该提交; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=2; prod-files=4; scope=M; deps=DEP-01; writeset=序列化于后续全部卡; release=independent; split-from=N/A; exception=N/A`

### Task PT04-02: 冻结 WS 帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 按 ADR-BCP-04 修改 `WsMessage`。FakeWorker 用现有事件表达 lease 不匹配。同时更新会被 `WsMessage` schema 嵌入的 OpenAPI 快照。

**Out of scope:** HTTP DTO 由 PT04-33 承接。JWT policy 由 PT04-10 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| OpenAPI 内嵌 WsMessage schema | `crates/orion-contracts/src/openapi.rs` |
| complete 的 lease 不匹配产生 StaleCompletionRejected | `crates/orion-test-support/src/fake_worker/mod.rs` |

**Acceptance criteria:**

- [x] `Task` 缺 `lease_id` 时 `decode_ws_message` 返回错误。
- [x] 字段齐全的 `target_status` 能被解码。
- [x] 未知 `type` 被拒绝。
- [x] 对其他 worker 的 `assign` 记录 `ForeignAssignmentRejected`。
- [x] complete 的 `lease_id` 与已分配任务不同时记录 `StaleCompletionRejected`。
- [x] `docs/api/orion-v1.md` 的 WS 节列出 TargetStatus 的字段名。
- [x] 必填 `lease_id` 的消息类型集合等于 `Task`、`Ack`、`Output`、`Complete`、`TargetStatus`。

**Verification:**

- [x] `cargo test -p orion-contracts --test wire_fixtures` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-contracts --test rejection_cases` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-test-support --test fake_worker` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: 公开 WS 类型变化`

**Dependencies:** PT04-55

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/ws.rs`、`crates/orion-contracts/src/inventory.rs`、`crates/orion-contracts/src/openapi.rs`、`crates/orion-contracts/fixtures/ws/**`、`crates/orion-contracts/snapshots/schema.ws-message.json`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`crates/orion-contracts/tests/wire_fixtures.rs`、`crates/orion-contracts/tests/schema_snapshot.rs`、`crates/orion-contracts/tests/rejection_cases.rs`、`crates/orion-test-support/src/fake_worker/mod.rs`、`crates/orion-test-support/tests/fake_worker.rs`、`docs/api/orion-v1.md`、`docs/api/fixtures.md`、`docs/operations/fake-worker.md`、`crates/orion-contracts/README.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md`、`docs/api/fixtures.md`、`docs/operations/fake-worker.md`、`crates/orion-contracts/README.md`。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 帧字段; recovery=revert 该提交; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=2; prod-files=4; scope=M; deps=PT04-55; writeset=序列化于 PT04-55; release=independent; split-from=N/A; exception=N/A`

### Task PT04-10: 公开 HTTP 契约

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 冻结两个 server JWT policy，并写 OpenAPI 的路径、401、必填 header 和 SSE content type。DTO 由 PT04-33 承接。security scheme 与 DTO 引用由 PT04-42、PT04-45 承接。错误状态集合由 PT04-46 承接。

**Out of scope:** HTTP DTO 快照由 PT04-33 承接。axum 路由由 PT04-04 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| JwtPolicy 含 iss、aud、allowed_scopes、max_ttl_secs | `crates/orion-contracts/src/jwt.rs` |

**Acceptance criteria:**

- [x] `SERVER_HTTP_JWT_POLICY` 等于 ADR-BCP-04 写出的那个值。
- [x] `SERVER_RUNNER_JWT_POLICY` 等于 ADR-BCP-04 写出的那个值。
- [x] OpenAPI 的 path 集合等于 ADR-BCP-04 的路径列表。
- [x] 受保护 operation 声明 401 响应。
- [x] 受保护 operation 声明必填 header `X-Request-Id`。
- [x] logs GET 的成功响应 content type 是 `text/event-stream`。
- [x] `TEST_JWT_POLICY.aud` 仍是 `orion.v1.scheduler`。
- [x] `POST /v1/tasks` 声明必填 header `Idempotency-Key`。

**Verification:**

- [x] `cargo test -p orion-contracts --test wire_fixtures` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-contracts --test rejection_cases` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: 公开 HTTP 与 JWT 类型变化`

**Dependencies:** PT04-33

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/jwt.rs`、`crates/orion-contracts/src/openapi.rs`、`crates/orion-contracts/src/inventory.rs`、`crates/orion-contracts/fixtures/jwt/**`、`crates/orion-contracts/src/lib.rs`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`crates/orion-contracts/tests/wire_fixtures.rs`、`crates/orion-contracts/tests/schema_snapshot.rs`、`crates/orion-contracts/tests/rejection_cases.rs`、`docs/api/orion-v1.md`、`docs/api/fixtures.md`、`crates/orion-contracts/README.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md` 的 HTTP、JWT、错误节。`docs/api/fixtures.md` 与 `crates/orion-contracts/README.md` 的 surface 清单。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=公开 HTTP 契约; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=4; scope=M; deps=PT04-33; writeset=序列化于 PT04-33; release=independent; split-from=PT04-02; exception=N/A`

### Task PT04-03: pending cap

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** submit 与 retry 在插入新 pending attempt 前，对 `environments` 行加锁并执行 cap。session fence 由 PT04-15 承接。

**Out of scope:** fence 由 PT04-15 承接。查询由 PT04-11、PT04-16、PT04-17 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| submit_task 尚无 pending 计数 | `crates/orion-db/src/tasks.rs` |

**Acceptance criteria:**

- [x] 同一 environment 已有 100 个 pending attempt 时，新的 submit 返回 unavailable。
- [x] 该错误的 message 等于 `pending attempt queue is full`。
- [x] 同一 idempotency key 的第二次 submit 不增加 pending 行数。
- [x] 已有 100 个 pending attempt 时，retry 返回 unavailable。
- [x] 已有 99 个 pending attempt 时，两个并发 submit 结束后 pending 行数不超过 100。

**Verification:**

- [x] `cargo test -p orion-db --test tasks -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: submit_task 与 retry_task 的容量行为变化`

**Dependencies:** PT04-46、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/tasks.rs`、`crates/orion-db/src/leases.rs`、`crates/orion-db/src/lib.rs`、`crates/orion-db/src/constants.rs`、`crates/orion-db/tests/tasks.rs`、`crates/orion-db/tests/leases.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。cap 的 message 已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=pending cap; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=4; scope=M; deps=PT04-46,DEP-02; writeset=序列化于 PT04-46; release=independent; split-from=N/A; exception=N/A`

### Task PT04-11: 最新 attempt

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只增加 `get_latest_attempt`。活跃 lease 由 PT04-16 承接。target 列表由 PT04-17 承接。

**Out of scope:** 不改 cap。不实现另外两个查询。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| retry 已按 attempt_number 取最新一行 | `crates/orion-db/src/tasks.rs` |

**Acceptance criteria:**

- [x] `get_latest_attempt` 返回 attempt_number 最大的那一行。

**Verification:**

- [x] `cargo test -p orion-db --test tasks -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: orion-db 新增公开查询`

**Dependencies:** PT04-15、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/tasks.rs`、`crates/orion-db/src/lib.rs`、`crates/orion-db/tests/tasks.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=最新 attempt; recovery=revert 该提交; complete=yes; self-contained=yes; AC=1/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-15,DEP-02; writeset=序列化于 PT04-15; release=independent; split-from=N/A; exception=N/A`

### Task PT04-04: HTTP 创建

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 `POST /v1/tasks`。health 由 PT04-18 承接。GET 由 PT04-19 承接。本卡复用 PT04-18 已注册的 `http` target。

**Out of scope:** 不实现 health。不实现 GET。retry 由 PT04-12 承接。scope、缺 header、environment 不匹配和 cap 的 HTTP 映射由 PT04-51 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 真实 loopback create 写入 task、attempt 与 audit；http 2 passed、0 failed | 本文件 PT04-04 执行证据；`RUN_ID=pt04-04-20261029-b` |

**Acceptance criteria:**

- [x] 首次 create 返回 200。
- [x] 响应 `status` 等于 `accepted`。
- [x] 响应 `task_id` 等于新插入的 task。
- [x] 响应 `attempt_id` 等于新插入的 attempt。
- [x] 响应 `namespace` 等于 `orion.v1` 的 namespace。
- [x] 响应 `version` 等于当前 schema version。
- [x] 成功 create 的 `audit_events.request_id` 等于该请求的 `X-Request-Id`。
- [x] 成功 create 的 `audit_events.actor` 等于 JWT `sub`。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-18、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/Cargo.toml`、`Cargo.lock`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。状态码已由 PT04-10 写入 `docs/api/orion-v1.md`。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited。65536 字节的拒绝和不插入由 PT04-59 验收，不计入本卡。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=HTTP 创建; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-18,DEP-02; writeset=序列化于 PT04-18; release=independent; split-from=N/A; exception=N/A`

### Task PT04-12: HTTP retry

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 实现 retry。复用 PT04-04 已注册的 `http` target，不新增 target 名。

**Out of scope:** 不新增 CI target 名。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 成功 retry、兩種 409、audit 與拒絕不新增 attempt 均通過；http 18 passed、0 failed | 本文件 PT04-12 執行證據；`RUN_ID=pt04-12-20261029-a` |

**Acceptance criteria:**

- [x] retry 返回成功时，响应中的 attempt id 不同于该 task 此前的最新 attempt id。
- [x] task status 不是 failed 时返回 409。
- [x] 最新 attempt status 不是 failed 时返回 409。
- [x] 成功 retry 的 `audit_events.request_id` 等于该请求的 `X-Request-Id`。
- [x] 成功 retry 的 `audit_events.actor` 等于 JWT `sub`。
- [x] scope 为 `log.read` 时 retry 返回 401。
- [x] 缺少 `X-Request-Id` 时 retry 返回 400。
- [x] 缺少 `X-Request-Id` 时 attempts 行数保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-52、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。retry 的 409 规则已在 API 文档。create 的 audit 行由 PT04-04 的 AC 覆盖。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=HTTP retry; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-52,DEP-02; writeset=序列化于 PT04-52; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-05: WebSocket 注册鉴权

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 register 鉴权。本卡新增 ignored target `ws` 并写入 CI 脚本。dispatch 由 PT04-14 承接。

**Out of scope:** 不发送 task 帧。heartbeat 到期语义由 PT04-31 承接。accept 前的 fence 调用由 PT04-30 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| runner 註冊、重複 session、首幀超時與 audit 均通過真實 WS 驗證；ws 4 passed、0 failed | 本文件 PT04-05 執行證據；`RUN_ID=pt04-05-20261029-b` |

**Acceptance criteria:**

- [x] scope 不是 `runner.connect` 时升级被拒绝。
- [x] `sub` 不等于 `worker_id` 时 register 被拒绝。
- [x] JWT environment 不等于 register environment 时被拒绝。
- [x] 第二个 connected session 被拒绝。
- [x] 5 秒内没有合法 register 时不插入 connected session。
- [x] register 成功的 audit `request_id` 通过 `validate_id`。
- [x] 该 `request_id` 不等于同一 audit 行的 session target id。
- [x] register 成功后，session 的 `credential_id` 等于 `worker_id`。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target ws`

**Dependencies:** PT04-66、DEP-02

**Deliverables:** N/A

**Implementation write set:** `Cargo.toml`、`Cargo.lock`、`crates/orion-server/Cargo.toml`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/ws.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/tests/ws.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/api/orion-v1.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md` 追加 5 秒首帧和重复 session。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** 首帧超时 5 秒。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 注册鉴权; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-66,DEP-02; writeset=序列化于 PT04-66; release=independent; split-from=N/A; exception=N/A`

### Task PT04-14: dispatch 触发

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** claim 或重送 task 之前调用 `ensure_log_cursor`。已有活跃 lease 时不再次 claim。复用 target `ws`。

**Out of scope:** output 字节由 PT04-06 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| register、heartbeat、create、retry 均向連線 worker 分派 task；活躍 lease 重送不新增 lease；發幀前已建 cursor；ws 9 passed、0 failed | 本文件 PT04-14 執行證據；`RUN_ID=pt04-14-20261030-a` |

**Acceptance criteria:**

- [x] 新 claim 发出的 task 帧里的 `lease_id` 等于数据库中的 lease。
- [x] 已有活跃 lease 时，重送帧里的 `lease_id` 等于该 lease。
- [x] 上一条件发生时，`dispatch_leases` 行数保持不变。
- [x] 发送 task 帧之前，该 attempt 已经有一行 `build_log_cursors`。
- [x] worker 已连接时，随后的 create 成功会向该连接发送 task 帧。
- [x] 存在 pending attempt 时，heartbeat 会发送 task 帧。
- [x] worker 已连接时，随后的 retry 成功会发送 task 帧。
- [x] 空闲 worker 在存在 pending attempt 时，register 成功会发送 task 帧。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-30、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/Cargo.toml`、`crates/orion-server/src/lib.rs`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/ws.rs`、`crates/orion-server/src/cursor.rs`、`crates/orion-server/tests/http.rs`、`crates/orion-server/tests/ws.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。游标规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=dispatch 触发; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=4; scope=M; deps=PT04-30,DEP-02; writeset=序列化于 PT04-30; release=independent; split-from=PT04-05; exception=N/A`

### Task PT04-13: ack

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只处理 ack。调用前比对 ClaimResult 的四个标识。target_status 由 PT04-21 承接。本卡新增 ignored target `ws_ack`。

**Out of scope:** 不处理 target_status。错帧由 PT04-27 承接。output 与 complete 由 PT04-06 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| accepted 將 attempt 設為 running；nack 釋放 lease 並重回 pending；過期 ack 回覆 `stale_lease` 且狀態不變；ws_ack 3 passed、0 failed | 本文件 PT04-13 執行證據；`RUN_ID=pt04-13-20261030-a` |

**Acceptance criteria:**

- [x] `accepted=true` 后 attempt status 等于 `running`。
- [x] `accepted=false` 后 lease status 等于 `released`。
- [x] `expires_at` 不大于 now 时，ack 的响应 code 等于 `stale_lease`。
- [x] 该 ack 不把 attempt 改成 `running`。
- [x] 该 ack 不修改 lease status。

**Verification:**

- [x] `cargo test -p orion-server --test ws_ack -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target ws_ack`

**Dependencies:** PT04-67、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_ack.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。帧字段已由 PT04-02 文档冻结。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=ack 成功; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-67,DEP-02; writeset=序列化于 PT04-67; release=independent; split-from=N/A; exception=N/A`

### Task PT04-06: output 与 complete

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** output 调用 `append_chunk`。complete 先 `finalize_logs`。本卡新增 ignored target `ws_output` 并写入 CI 脚本。

**Out of scope:** SSE 由 PT04-07 承接。output 错帧由 PT04-24 承接。complete 错帧由 PT04-29 承接。断线由 PT04-32 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| RustFS 可讀 chunk；成功／失敗 complete 先寫 manifest 再改終態；空日誌拒絕兩種 complete；過期 output 無新物件；ws_output 4 passed、0 failed | 本文件 PT04-06 執行證據；`RUN_ID=pt04-06-20261030-b` |

**Acceptance criteria:**

- [x] 一条 output 之后，对象存储里能读到该 chunk。
- [x] `success=true` 的 complete 在 manifest 写入之后才把 attempt 标成 succeeded。
- [x] 已有 output 时，`success=false` 的 complete 把 attempt 标成 `failed`。
- [x] 没有 output 时，`success=true` 的 complete 不把 attempt 标成终态。
- [x] 没有 output 时，`success=false` 的 complete 不把 attempt 标成终态。
- [x] `expires_at` 不大于 now 的 output 响应 code 等于 `stale_lease`。
- [x] 该 output 不增加对象数量。
- [x] append 之前，该 attempt 已经有一行 `build_log_cursors`。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target ws_output`

**Dependencies:** PT04-58、DEP-02

**Deliverables:** N/A

**Implementation write set:** `Cargo.lock`、`crates/orion-server/Cargo.toml`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。空日志规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** 测试对象随 RUN_ID teardown 删除。

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=output 与 complete; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-58,DEP-02; writeset=序列化于 PT04-58; release=independent; split-from=N/A; exception=N/A`

### Task PT04-24: output 错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只覆盖 output 的四个标识。每个标识分别验收响应 code 和不写对象。复用 `ws_output`。

**Out of scope:** 不覆盖 complete。complete 错帧由 PT04-29 承接。成功路径由 PT04-06 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 四個識別欄位錯配均回覆 `stale_lease`，無新 chunk，cursor 不變；ws_output 7 passed、0 failed | 本文件 PT04-24 執行證據；`RUN_ID=pt04-24-20261030-a` |

**Acceptance criteria:**

- [x] output 的 task_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] output 的 task_id 与 ClaimResult 不同时，对象数量保持不变。
- [x] output 的 attempt_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] output 的 attempt_id 与 ClaimResult 不同时，对象数量保持不变。
- [x] output 的 worker_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] output 的 worker_id 与 ClaimResult 不同时，对象数量保持不变。
- [x] output 的 lease_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] output 的 lease_id 与 ClaimResult 不同时，对象数量保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-32、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。拒绝码已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=output 错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-32,DEP-02; writeset=序列化于 PT04-32; release=independent; split-from=PT04-06; exception=N/A`

### Task PT04-07: SSE 日志

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 logs SSE。targets GET 由 PT04-22 承接。本卡新增 ignored target `sse`。

**Out of scope:** 不实现 targets GET。流结束与 `Lagged` 由 PT04-39 承接。MegaUI proxy 属于 DEFER-BCP-04。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 52 筆 chunk 跨頁且各一次；live 與 complete 同號各一次；續讀無重播；跨 environment 404、游標不符 400、scope 401；sse 2 passed、0 failed | 本文件 PT04-07 執行證據；`RUN_ID=pt04-07-20261030-g` |
| fmt、clippy、workspace 測試與 build 全數通過；lib 15 passed、0 failed；workflow validation、整合與 evidence 檢查通過；Codex review PASS，無 P0/P1 | `RUN_ID=pt04-07-20261030-h`；`evidence ok`；review `01a18ad6-3f6e-7f13-bbe3-9d535cdc3ac2` |

**Acceptance criteria:**

- [x] 历史 chunk 数大于 `LOG_READ_LIMIT_DEFAULT` 时，每个 sequence 仍恰好出现一次。
- [x] 历史读取期间追加的 chunk 在 SSE 里出现一次。
- [x] 用最后的 sequence 续读时，已发送的 sequence 不再出现。
- [x] 其他 environment 的 attempt 返回 404。
- [x] `after` 与 `Last-Event-ID` 的数值不同时返回 400。
- [x] `log.complete` 与最后一条 chunk 共用 sequence 时，complete 仍出现一次。
- [x] finalize 之后才连接的客户端收到 `log.complete`。
- [x] scope 为 `task.read` 时 logs 返回 401。

**Verification:**

- [x] `cargo test -p orion-server --test sse -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target sse`

**Dependencies:** PT04-47、DEP-02

**Deliverables:** N/A

**Implementation write set:** `Cargo.lock`、`crates/orion-server/Cargo.toml`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/src/sse.rs`、`crates/orion-server/tests/sse.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/api/orion-v1.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md` 的 SSE 节。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** 历史页使用 `LOG_READ_LIMIT_DEFAULT`。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=SSE 日志; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-47,DEP-02; writeset=序列化于 PT04-47; release=independent; split-from=N/A; exception=N/A`

### Task PT04-08: lease janitor

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 游标尚未 `complete` 的过期 lease 回到可调度。本卡新增 ignored target `janitor`。单 AppState 由 PT04-23 承接。重启恢复由 PT04-26 承接。游标已 `complete` 而 `complete_attempt` 未落地由 PT04-69 承接。

**Out of scope:** 不实现第二个 AppState 的拒绝。多副本选主不在本期。游标已 `complete` 的崩溃窗口不在本卡。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| pending cursor 的 lease 到期後回到 pending 且 complete 為 stale_lease；單次 tick 到期 101 條；readiness 後停止 server，新 lease 不再到期；janitor 2 passed、0 failed | 本文件 PT04-08 執行證據；`RUN_ID=pt04-08-20261030-c` |
| fmt、clippy、workspace 測試與 build、workflow、完整 integration 與 evidence 全數通過；Codex 複審 PASS，無 P0/P1 | `RUN_ID=pt04-08-20261030-d`；`evidence ok`；review `01a18b14-f3d8-7543-9596-a41785dd41a9` |

**Acceptance criteria:**

- [x] now 超过 `expires_at` 之后，lease status 等于 `expired`。
- [x] log cursor 尚未 `complete` 时，同一轮之后 attempt status 等于 `pending`。
- [x] 对该 lease 的 complete 返回 `stale_lease`。
- [x] 101 条已过期 lease 在一次 janitor tick 之后 status 都等于 `expired`。
- [x] server 停止之后 janitor 不再把新的过期 lease 改成 expired。

**Verification:**

- [x] `cargo test -p orion-server --test janitor -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target janitor`

**Dependencies:** PT04-63、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/janitor.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/tests/janitor.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=janitor; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-63,DEP-02; writeset=序列化于 PT04-63; release=independent; split-from=N/A; exception=N/A`

### Task PT04-09: CI 收口

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 确认 `http`、`ws`、`ws_ack`、`ws_output`、`sse`、`targets`、`janitor`、`app_state` 已在四份 CI 脚本里。代码提交不把 PT-04 写成已实现。CI 全绿后的文档提交才改 `plan-long.md`。

**Out of scope:** 不新增业务路由。不新建 evidence 目录。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 八個 server target 全部 passed 大於 0、failed 等於 0；closeout integration、隔離與 evidence 全數通過；遮罩測試通過 | 本文件 PT04-09 執行證據；`RUN_ID=pt04-closeout`；`evidence ok` |
| 遠端 CI `completed / success`，headSha `0b8680fd834d18d5073b6df26ebe509387e3cd4d`；plan-long 已標為已實現；Codex review PASS，無 P0/P1 | `gh run view 41011364559 -R gitmono-dev/orion2`；review `01a18b5b-4be9-7cf2-a6c2-70cb24e15070` |

**Acceptance criteria:**

- [x] `scripts/ci/validate-workflow.py` 的退出码是 0。
- [x] `scripts/ci/check-evidence.sh "artifacts/pt01/pt04-closeout"` 的退出码是 0。
- [x] 代码提交推送之后，本卡 Acceptance 等于 `remote-pending`。
- [x] CI 全绿之后的文档提交把 `plan-long.md` 的 PT-04 状态写成已实现。

**Verification:**

- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出码是 0。
- [x] `export RUN_ID=pt04-closeout` 之后，`scripts/ci/run-integration.sh` 退出码是 0。
- [x] `scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"` 退出码是 0。
- [x] `scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"` 退出码是 0。

**Full-suite trigger:** `T-5: 计划要求收口时核对全部 server target`

**Dependencies:** PT04-26、DEP-02

**Deliverables:** N/A

**Implementation write set:** `docs/operations/ci.md`、`scripts/ci/sanitize.py`、`docs/plan/plan-status.md`、本文件证据汇总。文档收口提交另加 `docs/plan/plan-long.md` 的 PT-04 状态行。

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/ci.md` 列出本计划新增的 ignored target 名。

**Rollback mode:** revert

**Migration and rollback:** 本卡有代码提交和之后的文档提交。两笔都 revert：先 revert 文档提交，再 revert 代码提交。不残留 `sanitize.py`。测试库和 bucket 由 teardown 删除。

**Security and privacy:** Inherited。`sanitize.py` 覆盖 example 里的测试 HMAC 字符串。若现有脚本已经从 example 收集该值，本卡只补测试证明，不重复实现。

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=CI 收口文档; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=4/8; landing=1; prod-files=2; scope=M; deps=PT04-26,DEP-02; writeset=序列化于 PT04-26; release=independent; split-from=N/A; exception=N/A`

### Task PT04-15: session fence

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只增加 `mark_connected_sessions_disconnected`。它把 connected session 改成 disconnected。

**Out of scope:** 不在本卡调用它。调用点是 PT04-30。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 已有 disconnect，没有启动 fence | `crates/orion-db/src/leases.rs` |

**Acceptance criteria:**

- [x] 函数把调用前 status 为 connected 的 session 改成 disconnected。
- [x] 函数不修改 `dispatch_leases.status`。
- [x] 函数不修改 `build_attempts.status`。

**Verification:**

- [x] `cargo test -p orion-db --test leases -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-03、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/leases.rs`、`crates/orion-db/src/lib.rs`、`crates/orion-db/tests/leases.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=session fence; recovery=revert 该提交; complete=yes; self-contained=yes; AC=3/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-03,DEP-02; writeset=序列化于 PT04-03; release=independent; split-from=PT04-03; exception=N/A`

### Task PT04-16: 活跃 lease 查询

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只增加 `get_active_lease`。

**Out of scope:** 不实现列表。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| require_active_lease 已存在 | `crates/orion-db/src/leases.rs` |

**Acceptance criteria:**

- [x] 存在 claimed lease 时返回该 lease。
- [x] 存在 acked lease 时返回该 lease。
- [x] 没有这两种 lease 时返回 not_found。
- [x] `expires_at` 不大于 now 的 claimed lease 返回 not_found。
- [x] `expires_at` 不大于 now 的 acked lease 返回 not_found。

**Verification:**

- [x] `cargo test -p orion-db --test leases -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-11、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/leases.rs`、`crates/orion-db/src/lib.rs`、`crates/orion-db/tests/leases.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=活跃 lease 查询; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-11,DEP-02; writeset=序列化于 PT04-11; release=independent; split-from=PT04-11; exception=N/A`

### Task PT04-17: target status 列表

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只增加 target-status 列表。顺序按 ADR-BCP-04。

**Out of scope:** 不实现 HTTP。HTTP 由 PT04-22 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| image 列表默认 50，范围 1 到 100 | `crates/orion-db/src/images.rs` |

**Acceptance criteria:**

- [x] 省略 limit 时返回至多 50 行。
- [x] limit 为 0 时返回 invalid_request。
- [x] limit 为 101 时返回 invalid_request。
- [x] cursor 无法解析时返回 invalid_request。
- [x] 第二页的 status_id 不出现在第一页。
- [x] 按 cursor 翻到没有下一页之后，见到的 status_id 集合等于全量。
- [x] 不存在的 attempt 让列表函数返回 not_found。
- [x] 其他 environment 的 attempt 让列表函数返回 not_found。

**Verification:**

- [x] `cargo test -p orion-db --test target_status -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-31、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/target_status.rs`、`crates/orion-db/src/store.rs`、`crates/orion-db/src/lib.rs`、`crates/orion-db/tests/target_status.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。顺序已写在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target status 列表; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=3; scope=M; deps=PT04-31,DEP-02; writeset=序列化于 PT04-31; release=independent; split-from=PT04-11; exception=N/A`

### Task PT04-18: health

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 `GET /v1/health`。本卡把 `http` ignored target 加入四份 CI 脚本。

**Out of scope:** 不实现 create。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 远端 CI 全绿，health 与 create 的 http 测试通过 | `gh run view 40948350193 -R gitmono-dev/orion2`；本文件 PT04-18、PT04-04 执行证据 |

**Acceptance criteria:**

- [x] 无 JWT 时响应 status 等于 `ok`。
- [x] 响应 namespace 等于 `orion.v1`。
- [x] 响应 version 等于当前 schema version。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target http`

**Dependencies:** PT04-68、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/Cargo.toml`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/tests/http.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。HealthResponse 已由 PT04-10 写入 API 文档。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=health; recovery=revert 该提交; complete=yes; self-contained=yes; AC=3/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-68,DEP-02; writeset=序列化于 PT04-68; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-19: HTTP 查询任务

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 `GET /v1/tasks/{task_id}`。复用 `http` target。

**Out of scope:** 不实现 create 与 retry。401、404 和非法 header 由 PT04-52 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 最新 attempt、canonical targets 與 task 時間均與資料庫相符；http 16 passed、0 failed | 本文件 PT04-19 執行證據；`RUN_ID=pt04-19-20261029-a` |

**Acceptance criteria:**

- [x] 响应 `task_id` 等于路径中的 task。
- [x] 响应 `attempt_id` 等于最新 attempt。
- [x] 响应 status 等于最新 attempt 的 status。
- [x] 响应 `targets` 等于按首次出现顺序去重后的 canonical targets。
- [x] 响应 `namespace` 等于 `orion.v1` 的 namespace。
- [x] 响应 `version` 等于当前 schema version。
- [x] 响应 `created_at` 等于 tasks 行的 `created_at`。
- [x] 响应 `updated_at` 等于 tasks 行的 `updated_at`。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-36、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=HTTP 查询任务; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-36,DEP-02; writeset=序列化于 PT04-36; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-21: target status 帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只处理四个标识都匹配的 `target_status`。错帧由 PT04-28 承接。复用 `ws_ack` target。

**Out of scope:** 不处理 ack。不处理错帧。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 合法 target status 可由列表讀回；過期回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 5 passed、0 failed | 本文件 PT04-21 執行證據；`RUN_ID=pt04-21-20261030-a` |

**Acceptance criteria:**

- [x] 四个标识都匹配时，列表能读到该 status。
- [x] `expires_at` 不大于 now 时，响应 code 等于 `stale_lease`。
- [x] 该帧不修改既有行的 status。
- [x] 该帧不修改既有行的 `updated_at`。

**Verification:**

- [x] `cargo test -p orion-server --test ws_ack -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-27、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_ack.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target status 成功; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-27,DEP-02; writeset=序列化于 PT04-27; release=independent; split-from=PT04-13; exception=N/A`

### Task PT04-22: HTTP 查询 target

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只实现 `GET /v1/attempts/{attempt_id}/targets`。本卡新增 ignored target `targets` 并写入四份 CI 脚本。

**Out of scope:** 不实现 SSE。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| task.read 可翻頁讀出兩列且不重不漏；log.read 401、缺 request id 400、跨 environment 404；targets 2 passed、0 failed | 本文件 PT04-22 執行證據；`RUN_ID=pt04-22-20261030-a` |
| fmt、clippy、workspace 測試與 build、workflow、完整 integration 與 evidence 全數通過；Codex review PASS，無 P0/P1 | `RUN_ID=pt04-22-20261030-b`；`evidence ok`；review `01a18b01-268f-72f3-b1a0-2ad80ab41b08` |

**Acceptance criteria:**

- [x] scope 为 `task.read` 时返回已写入的 status 行。
- [x] scope 为 `log.read` 时返回 401。
- [x] 缺少 `X-Request-Id` 时返回 400。
- [x] attempt 至少有两行 status 时，`limit=1` 的响应行数等于 1。
- [x] attempt 至少有两行 status 时，`limit=1` 的响应含有 `next_cursor`。
- [x] 用上一响应的 `next_cursor` 取到的页不包含上一页的 `status_id`。
- [x] 按 `next_cursor` 翻到没有下一页之后，见到的 `status_id` 集合等于该 attempt 的全部 `status_id`。
- [x] 其他 environment 的 attempt 返回 404。

**Verification:**

- [x] `cargo test -p orion-server --test targets -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target targets`

**Dependencies:** PT04-39、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/targets.rs`、`crates/orion-server/src/lib.rs`、`crates/orion-server/tests/targets.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=HTTP 查询 target; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-39,DEP-02; writeset=序列化于 PT04-39; release=independent; split-from=PT04-07; exception=N/A`

### Task PT04-23: 单 AppState

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 同一个 pool 不能有第二个 `AppState` 开始 listen。守卫检查发生在 fence 之前。重启后的重连由 PT04-26 承接。

**Out of scope:** 不实现 janitor。janitor 由 PT04-08 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 同 pool 第二個 AppState conflict 且不留 listener；connected session 不變，第一個服務持續健康；app_state 1 passed、0 failed | 本文件 PT04-23 執行證據；`RUN_ID=pt04-23-20261030-a` |
| fmt、clippy、workspace 測試與 build、workflow、完整 integration 與 evidence 全數通過；Codex review PASS，無 P0/P1 | `RUN_ID=pt04-23-20261030-b`；`evidence ok`；review `01a18b3a-340a-7dc3-abed-295994d4e58c` |

**Acceptance criteria:**

- [x] 第二个 `AppState` 返回 `conflict`。
- [x] 第二个 `AppState` 没有 bind 新端口。
- [x] 拒绝发生后，调用前 status 为 connected 的 session 仍是 connected。
- [x] 拒绝发生后，第一个 `AppState` 的监听端口仍然接受新连接。

**Verification:**

- [x] `cargo test -p orion-server --test app_state -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-4: 新增 ignored target app_state`

**Dependencies:** PT04-69、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/lib.rs`、`crates/orion-server/tests/app_state.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=单 AppState; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-69,DEP-02; writeset=序列化于 PT04-69; release=independent; split-from=PT04-08; exception=N/A`

### Task PT04-26: 重启后重送

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 第一个 server 停止并释放进程内守卫之后，新的 `AppState` 可以 listen。accept 之前的 fence 沿用 PT04-30 的调用点。未过期 lease 的重送沿用 PT04-14。本卡复用 `app_state` target，不新增 target 名。

**Out of scope:** 不实现并发第二个 `AppState` 的拒绝。那是 PT04-23。不实现 janitor。那是 PT04-08。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 同 pool 停止後可重啟；舊 connected session 在 accept 前斷開；同 worker 可再註冊；有效 lease 同 ID 重送且行數不變；時間過期 lease 不重送；app_state 2 passed、0 failed | 本文件 PT04-26 執行證據；`RUN_ID=pt04-26-20261030-c` |
| fmt、clippy、workspace 測試與 build 全數通過；Codex 複審 PASS，無 P0/P1 | 本文件 PT04-26 執行證據；review `01a18b47-671b-7ff0-ad17-c82535343567` |

**Acceptance criteria:**

- [x] 第一个 server 停止之后，新的 `AppState` 可以 listen。
- [x] 新 server 在 accept 之前把重启前的 connected session 改成 disconnected。
- [x] 同一 worker 可以再次 register 成功。
- [x] 重送帧里的 `lease_id` 等于重启前那条未过期 lease 的 `lease_id`。
- [x] 这次重送不增加 `dispatch_leases` 行数。
- [x] `expires_at` 已经不大于 now 的 lease 不出现在重送帧里。

**Verification:**

- [x] `cargo test -p orion-server --test app_state -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-23、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/lib.rs`、`crates/orion-server/tests/app_state.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。重启规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=重启后重送; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-23,DEP-02; writeset=序列化于 PT04-23; release=independent; split-from=PT04-23; exception=N/A`

### Task PT04-27: ack 错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只覆盖 ack 的四个标识。响应 code 与不写库分开验收。复用 `ws_ack`。

**Out of scope:** 成功路径由 PT04-13 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 四個識別欄位逐一錯配均回覆 `stale_lease`，attempt 保持 leased；ws_ack 4 passed、0 failed | 本文件 PT04-27 執行證據；`RUN_ID=pt04-27-20261030-a` |

**Acceptance criteria:**

- [x] ack 的 task_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] ack 的 task_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] ack 的 attempt_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] ack 的 attempt_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] ack 的 worker_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] ack 的 worker_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] ack 的 lease_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] ack 的 lease_id 与 ClaimResult 不同时，attempt status 保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_ack -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-13、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_ack.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。拒绝码已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=ack 错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-13,DEP-02; writeset=序列化于 PT04-13; release=independent; split-from=PT04-13; exception=N/A`

### Task PT04-28: target status 错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只覆盖 target_status 的 task_id 和 attempt_id。每个标识同时验收响应、既有行 status 不变和 `updated_at` 不变。worker_id 与 lease_id 由 PT04-58 承接。复用 `ws_ack`。

**Out of scope:** 成功路径由 PT04-21 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| task／attempt 錯配均回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 6 passed、0 failed | 本文件 PT04-28 執行證據；`RUN_ID=pt04-28-20261030-a` |

**Acceptance criteria:**

- [x] target_status 的 task_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] target_status 的 task_id 与 ClaimResult 不同时，既有行的 status 保持不变。
- [x] target_status 的 task_id 与 ClaimResult 不同时，既有行的 `updated_at` 保持不变。
- [x] target_status 的 attempt_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] target_status 的 attempt_id 与 ClaimResult 不同时，既有行的 status 保持不变。
- [x] target_status 的 attempt_id 与 ClaimResult 不同时，既有行的 `updated_at` 保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_ack -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-21、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_ack.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。拒绝码已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target status 错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-21,DEP-02; writeset=序列化于 PT04-21; release=independent; split-from=PT04-21; exception=N/A`

### Task PT04-29: complete 错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只覆盖 complete 的 task_id 和 attempt_id。每个标识同时验收响应、attempt 不变和 log cursor 不变。worker_id 与 lease_id 由 PT04-47 承接。复用 `ws_output`。

**Out of scope:** 成功路径由 PT04-06 承接。output 错帧由 PT04-24 承接。另外两个标识由 PT04-47 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| task／attempt 錯配均回覆 `stale_lease`，attempt 保持 leased，cursor 不變；ws_output 8 passed、0 failed | 本文件 PT04-29 執行證據；`RUN_ID=pt04-29-20261030-a` |

**Acceptance criteria:**

- [x] complete 的 task_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] complete 的 task_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] complete 的 task_id 与 ClaimResult 不同时，log cursor status 保持不变。
- [x] complete 的 attempt_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] complete 的 attempt_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] complete 的 attempt_id 与 ClaimResult 不同时，log cursor status 保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-24、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。拒绝码已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=complete 错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-24,DEP-02; writeset=序列化于 PT04-24; release=independent; split-from=PT04-24; exception=N/A`

### Task PT04-30: accept 前调用 fence

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 通过守卫的 `serve` 在 accept 之前调用 `mark_connected_sessions_disconnected`。复用 `ws`。

**Out of scope:** 不实现函数本身。函数由 PT04-15 承接。守卫失败时不调用，由 PT04-23 验收。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `serve` 在進入 `axum::serve` 前清理舊 connected session | `crates/orion-server/src/lib.rs`；本文件 PT04-30 執行證據 |

**Acceptance criteria:**

- [x] `serve` 在 accept 之前调用 `mark_connected_sessions_disconnected`。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-65、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/lib.rs`、`crates/orion-server/tests/ws.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。调用点已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=accept 前调用 fence; recovery=revert 该提交; complete=yes; self-contained=yes; AC=1/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-65,DEP-02; writeset=序列化于 PT04-65; release=independent; split-from=PT04-05; exception=N/A`

### Task PT04-31: heartbeat 不延长到期 lease

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只改 `heartbeat`。已经到期的 lease 不被延长。尚未到期的 claimed lease 与 acked lease 仍被延长。

**Out of scope:** 不实现 WebSocket。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| heartbeat 目前会更新全部 claimed 与 acked lease | `crates/orion-db/src/leases.rs` |

**Acceptance criteria:**

- [x] `expires_at` 已经不大于 now 的 lease，在 heartbeat 之后 `expires_at` 保持不变。
- [x] `expires_at` 大于 now 的 claimed lease，在 heartbeat 之后 `expires_at` 变大。
- [x] `expires_at` 大于 now 的 acked lease，在 heartbeat 之后 `expires_at` 变大。

**Verification:**

- [x] `cargo test -p orion-db --test leases -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: heartbeat 行为变化`

**Dependencies:** PT04-16、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/leases.rs`、`crates/orion-db/tests/leases.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。到期规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=heartbeat 到期; recovery=revert 该提交; complete=yes; self-contained=yes; AC=3/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-16,DEP-02; writeset=序列化于 PT04-16; release=independent; split-from=PT04-05; exception=N/A`

### Task PT04-32: 连接关闭

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** WebSocket 关闭时调用已有 `disconnect`。复用 `ws_output`。

**Out of scope:** 不改日志完成规则。那是 PT04-06。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 關閉後 session 為 disconnected，lease 不變；ws_output 6 passed、0 failed | 本文件 PT04-32 執行證據；`RUN_ID=pt04-32-20261030-a` |

**Acceptance criteria:**

- [x] WebSocket 关闭后，该 session status 等于 `disconnected`。
- [x] 上一关闭发生后，lease status 仍等于关闭前的值。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-57、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。断线规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=连接关闭; recovery=revert 该提交; complete=yes; self-contained=yes; AC=2/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-57,DEP-02; writeset=序列化于 PT04-57; release=independent; split-from=PT04-06; exception=N/A`

### Task PT04-33: HTTP DTO 快照

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 增加 ADR-BCP-04 的 HTTP DTO，并为每个 DTO 写一份 schema 快照。不改 JWT policy。

**Out of scope:** JWT 与 OpenAPI 安全声明由 PT04-10 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 现有 schema 快照测试比较字段集合 | `crates/orion-contracts/tests/schema_snapshot.rs` |

**Acceptance criteria:**

- [x] `schema.http.health-response.json` 的字段集合等于 ADR-BCP-04 的 HealthResponse。
- [x] `schema.http.task-get-response.json` 的字段集合等于 ADR-BCP-04 的 TaskGetResponse。
- [x] `schema.http.retry-request.json` 的字段集合等于 ADR-BCP-04 的 RetryRequest。
- [x] `schema.http.retry-response.json` 的字段集合等于 ADR-BCP-04 的 RetryResponse。
- [x] `schema.http.target-status-list-response.json` 的字段集合等于 ADR-BCP-04 的 TargetStatusListResponse。
- [x] `schema.http.target-status-item.json` 的字段集合等于 ADR-BCP-04 的 TargetStatusItem。

**Verification:**

- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: 公开 HTTP DTO`

**Dependencies:** PT04-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/http.rs`、`crates/orion-contracts/src/lib.rs`、`crates/orion-contracts/fixtures/http/**`、`crates/orion-contracts/snapshots/schema.http.health-response.json`、`crates/orion-contracts/snapshots/schema.http.task-get-response.json`、`crates/orion-contracts/snapshots/schema.http.retry-request.json`、`crates/orion-contracts/snapshots/schema.http.retry-response.json`、`crates/orion-contracts/snapshots/schema.http.target-status-list-response.json`、`crates/orion-contracts/snapshots/schema.http.target-status-item.json`、`crates/orion-contracts/tests/schema_snapshot.rs`、`docs/api/orion-v1.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md` 的 HTTP DTO 节。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=HTTP DTO 快照; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-02; writeset=序列化于 PT04-02; release=independent; split-from=PT04-10; exception=N/A`

### Task PT04-34: create 的 JWT 拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** create 对错误签名、错误 alg、错误 iss、错误 aud 同时验收 401 和不插入 task。exp、nbf 和冒号 sub 由 PT04-35 承接。缺 Bearer、ttl 和非法 header 由 PT04-48 承接。

**Out of scope:** 不覆盖 retry。retry 由 PT04-37 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 錯誤簽名、HS384、錯誤 iss/aud 均返回 401 且不寫庫；http 12 passed、0 failed | 本文件 PT04-34 執行證據；`RUN_ID=pt04-34-20261029-a` |

**Acceptance criteria:**

- [x] 错误签名的 create 返回 401。
- [x] 错误签名的 create 不增加 tasks 行数。
- [x] alg 不是 HS256 的 create 返回 401。
- [x] alg 不是 HS256 的 create 不增加 tasks 行数。
- [x] iss 不匹配的 create 返回 401。
- [x] iss 不匹配的 create 不增加 tasks 行数。
- [x] aud 不匹配的 create 返回 401。
- [x] aud 不匹配的 create 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-53、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。JWT 规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=create 的声明失败; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-53,DEP-02; writeset=序列化于 PT04-53; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-35: create 的 JWT 拒绝不写库

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** create 对 exp 不大于 now、nbf 大于 now、以及 sub 含冒号，同时验收 401 和不插入 task。复用 `http`。

**Out of scope:** 不重复 PT04-34 的四类签名和声明失败。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 過期、未生效及含冒號 sub 的已簽章 JWT 均返回 401 且不寫庫；http 13 passed、0 failed | 本文件 PT04-35 執行證據；`RUN_ID=pt04-35-20261029-a` |

**Acceptance criteria:**

- [x] exp 不大于 now 的 create 返回 401。
- [x] exp 不大于 now 的 create 不增加 tasks 行数。
- [x] nbf 大于 now 的 create 返回 401。
- [x] nbf 大于 now 的 create 不增加 tasks 行数。
- [x] `sub` 含冒号的 create 返回 401。
- [x] `sub` 含冒号的 create 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-34、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=create 的时间与 sub; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-34,DEP-02; writeset=序列化于 PT04-34; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-36: Idempotency-Key

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** create 要求合法的 `Idempotency-Key`。缺少或非法时返回 400，并且不插入 task。这两类结果分开验收。复用 `http`。

**Out of scope:** 不改变已成功的重放规则。重放由 PT04-04 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| key 缺失／非法拒絕、重放同回應與不同 body 409 均通過；http 15 passed、0 failed | 本文件 PT04-36 執行證據；`RUN_ID=pt04-36-20261029-a` |

**Acceptance criteria:**

- [x] 缺少 `Idempotency-Key` 的 create 返回 400。
- [x] `Idempotency-Key` 不是合法 id 的 create 返回 400。
- [x] 缺少 `Idempotency-Key` 时 tasks 行数保持不变。
- [x] `Idempotency-Key` 不是合法 id 时 tasks 行数保持不变。
- [x] 第二次使用同一 Idempotency-Key 时，响应 JSON 等于第一次。
- [x] 第二次不增加 tasks 行数。
- [x] 同一 Idempotency-Key 配上不同 body 时 create 返回 409。
- [x] 该 409 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-35、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。必填规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=Idempotency-Key; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-35,DEP-02; writeset=序列化于 PT04-35; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-37: retry 的 JWT 拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** retry 对错误签名、错误 alg、错误 iss、错误 aud 同时验收 401 和不增加 attempt。其余 JWT 失败由 PT04-38 承接。非法 header、非法 environment 和非法 jti 由 PT04-54 承接。

**Out of scope:** 不覆盖 create。create 由 PT04-34 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 錯誤簽名、HS384、錯誤 iss/aud 均為 401 且不新增 attempt；http 20 passed、0 failed | 本文件 PT04-37 執行證據；`RUN_ID=pt04-37-20261029-a` |

**Acceptance criteria:**

- [x] 错误签名的 retry 返回 401。
- [x] 错误签名的 retry 不增加 attempts 行数。
- [x] alg 不是 HS256 的 retry 返回 401。
- [x] alg 不是 HS256 的 retry 不增加 attempts 行数。
- [x] iss 不匹配的 retry 返回 401。
- [x] iss 不匹配的 retry 不增加 attempts 行数。
- [x] aud 不匹配的 retry 返回 401。
- [x] aud 不匹配的 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-61、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 的声明失败; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-61,DEP-02; writeset=序列化于 PT04-61; release=independent; split-from=PT04-12; exception=N/A`

### Task PT04-38: retry 的 JWT 拒绝不写库

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** retry 对 exp、nbf 和 sub 含冒号同时验收 401 和不增加 attempt。复用 `http`。

**Out of scope:** 不重复 PT04-37 的四类失败。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 過期、未生效與含冒號 sub 均為 401 且不新增 attempt；http 21 passed、0 failed | 本文件 PT04-38 執行證據；`RUN_ID=pt04-38-20261029-a` |

**Acceptance criteria:**

- [x] exp 不大于 now 的 retry 返回 401。
- [x] exp 不大于 now 的 retry 不增加 attempts 行数。
- [x] nbf 大于 now 的 retry 返回 401。
- [x] nbf 大于 now 的 retry 不增加 attempts 行数。
- [x] `sub` 含冒号的 retry 返回 401。
- [x] `sub` 含冒号的 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-37、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 的时间与 sub; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-37,DEP-02; writeset=序列化于 PT04-37; release=independent; split-from=PT04-12; exception=N/A`

### Task PT04-39: SSE 结束

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** finalize 之后的 `log.complete` 发出后结束流。`Lagged` 写一条不属于 `SseEvent` 的 error 帧，然后结束流。复用 `sse`。

**Out of scope:** 不改变历史分页。分页由 PT04-07 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| live 與歷史完成態均在 complete 後 EOF；complete 等待前序 chunk 且續讀不等待舊 chunk；Lagged 回傳非 SseEvent error 後 EOF；缺或非法 request id 為 400；sse 2 passed、0 failed；lib 20 passed、0 failed | 本文件 PT04-39 執行證據；`RUN_ID=pt04-39-20261030-e` |
| fmt、clippy、workspace 測試與 build 全數通過；Codex 複審 PASS，無 P0/P1 | 本文件 PT04-39 執行證據；review `01a18ae4-34cf-7653-8d71-9a2b2bde1b33` |

**Acceptance criteria:**

- [x] finalize 之后才连接的客户端收到 `log.complete` 之后，流结束。
- [x] `Lagged` 向客户端写入一条 error 帧。
- [x] 该 error 帧不是 `SseEvent`。
- [x] 该 error 帧之后流结束。
- [x] logs 缺少 `X-Request-Id` 时返回 400。
- [x] logs 的 `X-Request-Id` 不是合法 id 时返回 400。

**Verification:**

- [x] `cargo test -p orion-server --test sse -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-07、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/sse.rs`、`crates/orion-server/tests/sse.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。结束规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=SSE 结束; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-07,DEP-02; writeset=序列化于 PT04-07; release=independent; split-from=PT04-07; exception=N/A`

### Task PT04-40: 进程配置

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 解析 ADR 列出的进程环境变量。缺任一必填变量或 HMAC 短于 32 字节时不 bind。region 是否出现由 PT04-55 验收。

**Out of scope:** 不实现业务路由。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 配置字段在 ADR-BCP-04 | 本文件 ADR-BCP-04 |

**Acceptance criteria:**

- [x] 缺少 `ORION_DATABASE_URL` 时进程不 bind。
- [x] 缺少 `ORION_JWT_HMAC_SECRET` 时进程不 bind。
- [x] `ORION_JWT_HMAC_SECRET` 短于 32 字节时进程不 bind。
- [x] 缺少 `ORION_S3_ENDPOINT` 时进程不 bind。
- [x] 缺少 `ORION_S3_BUCKET` 时进程不 bind。
- [x] 缺少 `ORION_S3_ACCESS_KEY_ID` 时进程不 bind。
- [x] 缺少 `ORION_S3_SECRET_ACCESS_KEY` 时进程不 bind。
- [x] 缺少 `ORION_LISTEN` 时进程不 bind。

**Verification:**

- [x] `cargo test -p orion-server --lib` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`crates/orion-server/src/config.rs`、`crates/orion-server/src/lib.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。变量名单已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=进程配置; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=3; scope=M; deps=PT04-01; writeset=序列化于 PT04-01; release=independent; split-from=PT04-01; exception=N/A`

### Task PT04-42: OpenAPI security

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为受保护 operation 声明 bearer security scheme。health 不要求 security。

**Out of scope:** DTO 引用由 PT04-45 承接。错误状态由 PT04-46 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| OpenAPI 由 utoipa 或同类生成 | `crates/orion-contracts/src/openapi.rs` |

**Acceptance criteria:**

- [x] components 里存在 HTTP bearer security scheme。
- [x] `POST /v1/tasks` 的 security 引用该 scheme。
- [x] `GET /v1/tasks/{task_id}` 的 security 引用该 scheme。
- [x] retry operation 的 security 引用该 scheme。
- [x] logs GET 的 security 引用该 scheme。
- [x] targets GET 的 security 引用该 scheme。
- [x] health GET 不声明 security。
- [x] `GET /v1/workers` 的 security 引用 bearer scheme。

**Verification:**

- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** `T-1: OpenAPI security`

**Dependencies:** PT04-10

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/openapi.rs`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`crates/orion-contracts/tests/schema_snapshot.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/api/orion-v1.md` 不另改安全表。快照即契约。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=OpenAPI security; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-10; writeset=序列化于 PT04-10; release=independent; split-from=PT04-10; exception=N/A`

### Task PT04-45: OpenAPI DTO 引用

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 每个成功响应或请求体引用 ADR 中的 DTO。

**Out of scope:** 不改 security scheme。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| DTO 由 PT04-33 提供 | 本文件 PT04-33 |

**Acceptance criteria:**

- [x] health 的 200 响应引用 HealthResponse。
- [x] `POST /v1/tasks` 的请求体引用 TaskCreateRequest。
- [x] `POST /v1/tasks` 的 200 响应引用 TaskCreateResponse。
- [x] `GET /v1/tasks/{task_id}` 的 200 响应引用 TaskGetResponse。
- [x] retry 的请求体引用 RetryRequest。
- [x] retry 的 200 响应引用 RetryResponse。
- [x] targets GET 的 200 响应引用 TargetStatusListResponse。

**Verification:**

- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-42

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/openapi.rs`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`crates/orion-contracts/tests/schema_snapshot.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=OpenAPI DTO 引用; recovery=revert 该提交; complete=yes; self-contained=yes; AC=7/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-42; writeset=序列化于 PT04-42; release=independent; split-from=PT04-10; exception=N/A`

### Task PT04-46: OpenAPI 错误状态

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 每个 operation 的错误状态集合等于 ADR-BCP-04 为该路径列出的集合。一条验收是一次集合相等。

**Out of scope:** 不改 DTO 引用。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 错误状态集合写在 ADR-BCP-04 | 本文件 ADR-BCP-04 |

**Acceptance criteria:**

- [x] `POST /v1/tasks` 的错误状态集合等于 ADR 为该路径列出的集合。
- [x] `GET /v1/tasks/{task_id}` 的错误状态集合等于 ADR 为该路径列出的集合。
- [x] retry 的错误状态集合等于 ADR 为该路径列出的集合。
- [x] logs GET 的错误状态集合等于 ADR 为该路径列出的集合。
- [x] targets GET 的错误状态集合等于 ADR 为该路径列出的集合。

**Verification:**

- [x] `cargo test -p orion-contracts --test schema_snapshot` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-45

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/openapi.rs`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`crates/orion-contracts/tests/schema_snapshot.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=OpenAPI 错误状态; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-45; writeset=序列化于 PT04-45; release=independent; split-from=PT04-10; exception=N/A`

### Task PT04-47: complete 的其余错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 覆盖 complete 的 worker_id 和 lease_id。每个标识同时验收响应、attempt 不变和 log cursor 不变。

**Out of scope:** task_id 与 attempt_id 由 PT04-29 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| worker／lease 錯配均回覆 `stale_lease`，attempt 保持 leased，cursor 不變；ws_output 9 passed、0 failed | 本文件 PT04-47 執行證據；`RUN_ID=pt04-47-20261030-a` |

**Acceptance criteria:**

- [x] complete 的 worker_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] complete 的 worker_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] complete 的 worker_id 与 ClaimResult 不同时，log cursor status 保持不变。
- [x] complete 的 lease_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] complete 的 lease_id 与 ClaimResult 不同时，attempt status 保持不变。
- [x] complete 的 lease_id 与 ClaimResult 不同时，log cursor status 保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-29、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=complete 其余错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-29,DEP-02; writeset=序列化于 PT04-29; release=independent; split-from=PT04-29; exception=N/A`

### Task PT04-51: create 的拒绝映射

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** create 的 scope、缺 header、environment 不匹配和 cap 映射。每一种同时验收状态码和不插入 task。

**Out of scope:** 成功响应由 PT04-04 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 401、400、404、503 四類拒絕均不新增 task；http 8 passed、0 failed | 本文件 PT04-51 執行證據；`RUN_ID=pt04-51-20261029-a` |

**Acceptance criteria:**

- [x] scope 不是 `task.write` 时 create 返回 401。
- [x] scope 不是 `task.write` 的 create 不增加 tasks 行数。
- [x] 缺少 `X-Request-Id` 时 create 返回 400。
- [x] 缺少 `X-Request-Id` 的 create 不增加 tasks 行数。
- [x] body 的 environment_id 不等于 JWT environment 时 create 返回 404。
- [x] environment 不匹配的 create 不增加 tasks 行数。
- [x] cap 产生的 unavailable 映射为 503。
- [x] cap 的 503 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-60、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=create 拒绝映射; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-60,DEP-02; writeset=序列化于 PT04-60; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-48: create 的凭证与 header

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 缺少 Bearer、畸形 Bearer、ttl 大于 900、以及非法 `X-Request-Id`。每一种同时验收状态码和不插入 task。

**Out of scope:** 签名和标准声明由 PT04-34 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 缺 Bearer、畸形 Bearer、超長 TTL、非法 request id 均拒絕且不寫庫；http 10 passed、0 failed | 本文件 PT04-48 執行證據；`RUN_ID=pt04-48-20261029-a` |

**Acceptance criteria:**

- [x] 缺少 Bearer 的 create 返回 401。
- [x] 缺少 Bearer 的 create 不增加 tasks 行数。
- [x] Bearer 不是 compact JWS 的 create 返回 401。
- [x] Bearer 不是 compact JWS 的 create 不增加 tasks 行数。
- [x] ttl 大于 900 的 create 返回 401。
- [x] ttl 大于 900 的 create 不增加 tasks 行数。
- [x] `X-Request-Id` 不是合法 id 的 create 返回 400。
- [x] `X-Request-Id` 不是合法 id 的 create 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-51、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=create 凭证与 header; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-51,DEP-02; writeset=序列化于 PT04-51; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-53: create 的 id 声明

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** JWT 的 environment_id 或 jti 未通过 `validate_id` 时，create 返回 401 并且不插入 task。

**Out of scope:** 不覆盖 retry。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 非法 environment_id 與 jti 的已簽章 JWT 均返回 401 且不寫庫；http 11 passed、0 failed | 本文件 PT04-53 執行證據；`RUN_ID=pt04-53-20261029-a` |

**Acceptance criteria:**

- [x] environment_id 未通过 `validate_id` 的 create 返回 401。
- [x] environment_id 未通过 `validate_id` 的 create 不增加 tasks 行数。
- [x] jti 未通过 `validate_id` 的 create 返回 401。
- [x] jti 未通过 `validate_id` 的 create 不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-48、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=create 的 id 声明; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-48,DEP-02; writeset=序列化于 PT04-48; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-52: 查询任务的拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** `GET /v1/tasks/{task_id}` 的 scope、跨 environment、缺少 header 和非法 header。

**Out of scope:** 成功字段由 PT04-19 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| log.read、跨 environment、缺少或非法 request id 均按契約拒絕；http 17 passed、0 failed | 本文件 PT04-52 執行證據；`RUN_ID=pt04-52-20261029-a` |

**Acceptance criteria:**

- [x] scope 为 `log.read` 时返回 401。
- [x] task 属于其他 environment 时返回 404。
- [x] 缺少 `X-Request-Id` 时返回 400。
- [x] `X-Request-Id` 不是合法 id 时返回 400。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-19、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=查询任务的拒绝; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-19,DEP-02; writeset=序列化于 PT04-19; release=independent; split-from=PT04-19; exception=N/A`

### Task PT04-54: retry 的其余拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** retry 的非法 environment_id、非法 jti 和非法 `X-Request-Id`。每一种同时验收状态码和不增加 attempt。

**Out of scope:** 声明失败由 PT04-37 承接。时间与 sub 由 PT04-38 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 非法 environment/jti 為 401、非法 request id 為 400，均不新增 attempt；http 22 passed、0 failed | 本文件 PT04-54 執行證據；`RUN_ID=pt04-54-20261029-a` |

**Acceptance criteria:**

- [x] environment_id 未通过 `validate_id` 的 retry 返回 401。
- [x] environment_id 未通过 `validate_id` 的 retry 不增加 attempts 行数。
- [x] jti 未通过 `validate_id` 的 retry 返回 401。
- [x] jti 未通过 `validate_id` 的 retry 不增加 attempts 行数。
- [x] `X-Request-Id` 不是合法 id 的 retry 返回 400。
- [x] `X-Request-Id` 不是合法 id 的 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-38、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 其余拒绝; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-38,DEP-02; writeset=序列化于 PT04-38; release=independent; split-from=PT04-12; exception=N/A`


### Task PT04-55: listen 地址

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只验收 listen host。缺变量由 PT04-40 承接。

**Out of scope:** 不重复缺失变量验收。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| ORION_LISTEN 必须是 loopback | 本文件 ADR-BCP-04 |

**Acceptance criteria:**

- [x] 必填变量合法时，`load_config` 返回 Ok。
- [x] 返回的 listen host 是 `127.0.0.1`。
- [x] listen host 不是 `127.0.0.1` 时进程不 bind。
- [x] `load_config` 的 Ok 值没有 region 字段。

**Verification:**

- [x] `cargo test -p orion-server --lib` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-40

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`crates/orion-server/src/config.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=listen 地址; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=2; scope=M; deps=PT04-40; writeset=序列化于 PT04-40; release=independent; split-from=PT04-40; exception=N/A`

### Task PT04-56: retry 的凭证

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** retry 对缺少 Bearer、畸形 Bearer 和 ttl 大于 900 同时验收 401 和不增加 attempt。

**Out of scope:** 签名和声明由 PT04-37 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 缺 Bearer、畸形 Bearer、超長 TTL 均為 401 且不新增 attempt；http 23 passed、0 failed | 本文件 PT04-56 執行證據；`RUN_ID=pt04-56-20261029-a` |

**Acceptance criteria:**

- [x] 缺少 Bearer 的 retry 返回 401。
- [x] 缺少 Bearer 的 retry 不增加 attempts 行数。
- [x] Bearer 不是 compact JWS 的 retry 返回 401。
- [x] Bearer 不是 compact JWS 的 retry 不增加 attempts 行数。
- [x] ttl 大于 900 的 retry 返回 401。
- [x] ttl 大于 900 的 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-54、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 的凭证; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-54,DEP-02; writeset=序列化于 PT04-54; release=independent; split-from=PT04-12; exception=N/A`

### Task PT04-57: 到期 lease 的 complete

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** expires_at 不大于 now 时，complete 返回 stale_lease，不改 attempt，也不改 log cursor。

**Out of scope:** output 的到期拒绝由 PT04-06 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 到期 complete 回覆 `stale_lease`，attempt 保持 leased，cursor 保持原狀；ws_output 5 passed、0 failed | 本文件 PT04-57 執行證據；`RUN_ID=pt04-57-20261030-a` |

**Acceptance criteria:**

- [x] `expires_at` 不大于 now 的 complete 响应 code 等于 `stale_lease`。
- [x] 该 complete 不修改 attempt status。
- [x] 该 complete 不修改 log cursor status。

**Verification:**

- [x] `cargo test -p orion-server --test ws_output -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-06、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_output.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=到期 complete; recovery=revert 该提交; complete=yes; self-contained=yes; AC=3/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-06,DEP-02; writeset=序列化于 PT04-06; release=independent; split-from=PT04-06; exception=N/A`

### Task PT04-58: target status 其余错帧

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 覆盖 worker_id 和 lease_id。每个标识同时验收响应、既有行 status 不变和 updated_at 不变。

**Out of scope:** task_id 与 attempt_id 由 PT04-28 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| worker／lease 錯配均回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 7 passed、0 failed | 本文件 PT04-58 執行證據；`RUN_ID=pt04-58-20261030-a` |

**Acceptance criteria:**

- [x] target_status 的 worker_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] target_status 的 worker_id 与 ClaimResult 不同时，既有行的 status 保持不变。
- [x] target_status 的 worker_id 与 ClaimResult 不同时，既有行的 `updated_at` 保持不变。
- [x] target_status 的 lease_id 与 ClaimResult 不同时，响应 code 等于 `stale_lease`。
- [x] target_status 的 lease_id 与 ClaimResult 不同时，既有行的 status 保持不变。
- [x] target_status 的 lease_id 与 ClaimResult 不同时，既有行的 `updated_at` 保持不变。

**Verification:**

- [x] `cargo test -p orion-server --test ws_ack -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-28、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws_ack.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target status 其余错帧; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-28,DEP-02; writeset=序列化于 PT04-28; release=independent; split-from=PT04-28; exception=N/A`

### Task PT04-59: 超限 body

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** HTTP body 超过 65536 字节时拒绝，并且不插入 task。

**Out of scope:** 成功创建由 PT04-04 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 带合法 JWT 的超限 JSON 返回 400，且该 idempotency key 未写入 task；http 3 passed、0 failed | 本文件 PT04-59 执行证据；`RUN_ID=pt04-59-20261029-a` |

**Acceptance criteria:**

- [x] body 超过 65536 字节时 create 返回 400。
- [x] 该请求不增加 tasks 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-04、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=超限 body; recovery=revert 该提交; complete=yes; self-contained=yes; AC=2/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-04,DEP-02; writeset=序列化于 PT04-04; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-60: 错误 envelope

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 错误响应使用 ADR 规定的 error.code，并且在头合法时写入 error.request_id。

**Out of scope:** 不覆盖每一种业务拒绝的状态码。那些卡验收 HTTP 状态。本卡验收 envelope 字段。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 缺 request id、错 scope、cap 三类 envelope 均通过真实 HTTP 验证；http 6 passed、0 failed | 本文件 PT04-60 执行证据；`RUN_ID=pt04-60-20261029-a` |

**Acceptance criteria:**

- [x] 缺少 `X-Request-Id` 的 create，`error.code` 等于 `invalid_request`。
- [x] scope 不是 `task.write` 时，`error.code` 等于 `invalid_jwt`。
- [x] 该 `invalid_jwt` 响应的 `error.request_id` 等于请求里的 `X-Request-Id`。
- [x] cap 映射为 503 时，`error.code` 等于 `unavailable`。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-59、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=错误 envelope; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-59,DEP-02; writeset=序列化于 PT04-59; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-61: 运行时 DTO 校验

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** create 与 retry 在 handler 中调用 DTO 的 validate。错误 namespace 或 version 返回 400，并且不写库。

**Out of scope:** 成功字段由 PT04-04 与 PT04-62 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| create/retry 的錯誤 namespace/version 均為 400 且不寫庫；http 19 passed、0 failed | 本文件 PT04-61 執行證據；`RUN_ID=pt04-61-20261029-a` |

**Acceptance criteria:**

- [x] namespace 错误的 create 返回 400。
- [x] namespace 错误的 create 不增加 tasks 行数。
- [x] version 错误的 create 返回 400。
- [x] version 错误的 create 不增加 tasks 行数。
- [x] namespace 错误的 retry 返回 400。
- [x] namespace 错误的 retry 不增加 attempts 行数。
- [x] version 错误的 retry 返回 400。
- [x] version 错误的 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-62、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=运行时 DTO 校验; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-62,DEP-02; writeset=序列化于 PT04-62; release=independent; split-from=PT04-04; exception=N/A`

### Task PT04-62: retry 成功响应

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 成功 retry 的响应字段。

**Out of scope:** 409 与鉴权由其它卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定回應欄位與新插入 attempt 的關聯均通過；http 18 passed、0 failed | 本文件 PT04-62 執行證據；`RUN_ID=pt04-62-20261029-a` |

**Acceptance criteria:**

- [x] 响应 namespace 等于 `orion.v1` 的 namespace。
- [x] 响应 version 等于当前 schema version。
- [x] 响应 task_id 等于路径中的 task。
- [x] 响应 attempt_id 等于本次新插入的 attempt。
- [x] 响应 status 等于 `accepted`。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-12、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 成功响应; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-12,DEP-02; writeset=序列化于 PT04-12; release=independent; split-from=PT04-12; exception=N/A`

### Task PT04-63: target 行字段

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** HTTP target 列表项映射数据库行。

**Out of scope:** 分页由 PT04-22 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 兩頁的每個 HTTP item 均與資料庫原始列的 15 個 ADR 欄位完全相等，包含 created_at 與 updated_at；targets 2 passed、0 failed | 本文件 PT04-63 執行證據；`RUN_ID=pt04-63-20261030-a` |
| fmt、clippy、workspace 測試與 build 全數通過；Codex review PASS，無 P0/P1 | 本文件 PT04-63 執行證據；review `01a18b0a-f2d9-7642-922a-1767853269e6` |

**Acceptance criteria:**

- [x] 响应项等于该数据库行按 ADR TargetStatusItem 映射后的值。

**Verification:**

- [x] `cargo test -p orion-server --test targets -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-22、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/targets.rs`、`crates/orion-server/tests/targets.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target 行字段; recovery=revert 该提交; complete=yes; self-contained=yes; AC=1/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-22,DEP-02; writeset=序列化于 PT04-22; release=independent; split-from=PT04-22; exception=N/A`

### Task PT04-64: WS 升级拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** WebSocket 升级拒绝缺 Bearer、畸形 Bearer、错误签名、错误 alg，以及缺少 X-Request-Id。

**Out of scope:** iss、aud、exp 与 ttl 由 PT04-65 承接。注册成功由 PT04-05 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 缺 Bearer、畸形 Bearer、錯誤簽名/alg、缺 request id 均拒絕升級；ws 5 passed、0 failed | 本文件 PT04-64 執行證據；`RUN_ID=pt04-64-20261029-a` |

**Acceptance criteria:**

- [x] 缺少 Bearer 时升级被拒绝。
- [x] Bearer 不是 compact JWS 时升级被拒绝。
- [x] 错误签名时升级被拒绝。
- [x] alg 不是 HS256 时升级被拒绝。
- [x] 缺少 `X-Request-Id` 时升级被拒绝。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-05、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 升级拒绝; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-05,DEP-02; writeset=序列化于 PT04-05; release=independent; split-from=PT04-05; exception=N/A`

### Task PT04-65: WS 声明拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** WebSocket 升级拒绝错误 iss、错误 aud、过期 exp、ttl 大于 900，以及非法 X-Request-Id。

**Out of scope:** 签名类失败由 PT04-64 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 錯誤 iss/aud、過期、超長 TTL、非法 request/environment/jti、未生效均拒絕升級；ws 6 passed、0 failed | 本文件 PT04-65 執行證據；`RUN_ID=pt04-65-20261029-a` |

**Acceptance criteria:**

- [x] iss 不匹配时升级被拒绝。
- [x] aud 不匹配时升级被拒绝。
- [x] exp 不大于 now 时升级被拒绝。
- [x] ttl 大于 900 时升级被拒绝。
- [x] `X-Request-Id` 不是合法 id 时升级被拒绝。
- [x] environment_id 未通过 `validate_id` 时升级被拒绝。
- [x] jti 未通过 `validate_id` 时升级被拒绝。
- [x] nbf 大于 now 时升级被拒绝。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-64、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 声明拒绝; recovery=revert 该提交; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-64,DEP-02; writeset=序列化于 PT04-64; release=independent; split-from=PT04-05; exception=N/A`

### Task PT04-66: retry 的 404 与 503

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** retry 对不存在的 task、其他 environment 的 task 返回 404。pending 队列已满时返回 503。每种结果都不增加 attempt。

**Out of scope:** create 的 cap 映射由 PT04-51 承接。幂等 409 由 PT04-36 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 不存在 task、跨 environment、pending 滿載均拒絕且不新增 attempt；http 24 passed、0 failed | 本文件 PT04-66 執行證據；`RUN_ID=pt04-66-20261029-a` |

**Acceptance criteria:**

- [x] 不存在的 task 上 retry 返回 404。
- [x] 不存在的 task 上 retry 不增加 attempts 行数。
- [x] 其他 environment 的 task 上 retry 返回 404。
- [x] 其他 environment 的 task 上 retry 不增加 attempts 行数。
- [x] pending 队列已满时 retry 返回 503。
- [x] pending 队列已满时 retry 不增加 attempts 行数。

**Verification:**

- [x] `cargo test -p orion-server --test http -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-56、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`crates/orion-server/tests/http.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=retry 的 404 与 503; recovery=revert 该提交; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-56,DEP-02; writeset=序列化于 PT04-56; release=independent; split-from=PT04-12; exception=N/A`

### Task PT04-67: WS heartbeat

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** WebSocket heartbeat 更新已认证 session，并延长该 worker 未过期的 lease。帧内 worker_id 与 session 不同时拒绝。复用 `ws`。

**Out of scope:** 数据库函数的到期语义由 PT04-31 承接。调度帧由 PT04-14 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 合法 heartbeat 增加 session 與 lease 時間；錯誤 worker 回覆 `invalid_jwt` 且兩者不變；ws 9 passed、0 failed | 本文件 PT04-67 執行證據；`RUN_ID=pt04-67-20261030-a` |

**Acceptance criteria:**

- [x] 合法 heartbeat 之后，该 session 的 `last_seen_at` 变大。
- [x] 合法 heartbeat 之后，该 worker 未过期 lease 的 `expires_at` 变大。
- [x] heartbeat 帧的 worker_id 与已认证 session 不同时，该帧被拒绝。
- [x] 该拒绝不修改任何 session 的 `last_seen_at`。
- [x] 该拒绝不修改任何 lease 的 `expires_at`。

**Verification:**

- [x] `cargo test -p orion-server --test ws -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-14、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/ws.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS heartbeat; recovery=revert 该提交; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-14,DEP-02; writeset=序列化于 PT04-14; release=independent; split-from=PT04-14; exception=N/A`

### Task PT04-68: target 列表顺序

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** target status 列表按 `updated_at` 升序，相同时按 `status_id` 升序。满页的 `next_cursor` 等于下一行的 `updated_at|status_id`。

**Out of scope:** 不存在和其他 environment 的 not_found 由 PT04-17 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 顺序写在 ADR-BCP-04 | 本文件 ADR-BCP-04 |

**Acceptance criteria:**

- [x] 返回行的 `updated_at` 单调不降。
- [x] `updated_at` 相同时，`status_id` 单调不降。
- [x] 满页时 `next_cursor` 等于下一行的 `updated_at|status_id`。

**Verification:**

- [x] `cargo test -p orion-db --test target_status -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-17、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/target_status.rs`、`crates/orion-db/tests/target_status.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=target 列表顺序; recovery=revert 该提交; complete=yes; self-contained=yes; AC=3/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PT04-17,DEP-02; writeset=序列化于 PT04-17; release=independent; split-from=PT04-17; exception=N/A`

### Task PT04-69: finalize 后的崩溃窗口

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** `finalize_logs` 已成功而 `complete_attempt` 未落地时，`expire_leases` 在同一事务里把 lease 标成 `expired`，并把 attempt 与 task 都标成 `failed`。不出现可被 claim 的 pending 窗口。manifest 保留。判定只写在 `expire_leases`。`janitor` 只调用该函数。

**Out of scope:** 游标未 complete 时仍按 PT04-08 回到 pending。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| complete cursor 到期後 attempt/task 均 failed；第二 worker 提交前後均不可 claim；manifest 保留且有效；leases 23 passed、janitor 3 passed，均 0 failed | 本文件 PT04-69 執行證據；`RUN_ID=pt04-69-20261030-b`、`RUN_ID=pt04-69-20261030-a` |
| fmt、clippy、workspace 測試與 build、workflow、完整 integration 與 evidence 全數通過；Codex 複審 PASS，無 P0/P1 | `RUN_ID=pt04-69-20261030-c`；`evidence ok`；review `01a18b29-0992-7ad1-a27e-5710d41e3246` |

**Acceptance criteria:**

- [x] log cursor status 为 `complete` 时，同一事务结束后 attempt status 等于 `failed`。
- [x] 同一事务结束后 task status 等于 `failed`。
- [x] 该事务提交前，并发 claim 拿不到这个 attempt。
- [x] 该事务之后 manifest 对象仍然存在。

**Verification:**

- [x] `cargo test -p orion-db --test leases -- --ignored` 退出码是 0，摘要 passed 大于 0。
- [x] `cargo test -p orion-server --test janitor -- --ignored` 退出码是 0，摘要 passed 大于 0。

**Full-suite trigger:** none

**Dependencies:** PT04-08、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/leases.rs`、`crates/orion-db/tests/leases.rs`、`crates/orion-server/src/janitor.rs`、`crates/orion-server/tests/janitor.rs`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A。规则已在 ADR-BCP-04。

**Rollback mode:** revert

**Migration and rollback:** Inherited

**Security and privacy:** Inherited

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=finalize 后的崩溃窗口; recovery=revert 该提交; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PT04-08,DEP-02; writeset=序列化于 PT04-08; release=independent; split-from=PT04-08; exception=N/A`

## 测试矩阵

| 类别 | 必须覆盖 | Target / command |
|---|---|---|
| 契约 | lease_id、未知帧、JWT scope | `cargo test -p orion-contracts` |
| 数据 | cap、fence、活跃 lease、target 列表 | `cargo test -p orion-db --test tasks --test leases --test target_status -- --ignored` |
| 日志 | 由 server 调用现有 append 与 finalize | `cargo test -p orion-server --test ws_output -- --ignored` |
| 控制面 | HTTP、WS、ack、SSE、targets、janitor、重启 | `cargo test -p orion-server --test http --test ws --test ws_ack --test ws_output --test sse --test targets --test janitor --test app_state -- --ignored` |
| 安全 | 401、404、409、503、stale lease | 上表拒绝用例 |
| 性能 | body 65536、pending 100、SSE 分页 | 对应卡的边界用例 |

## 追溯表

| 任务 | 来源/证据 | orion2 落点 | 文档 | 指定测试 |
|---|---|---|---|---|
| PT04-01 | `Cargo.toml` | `Cargo.toml` | N/A | `cargo test -p orion-server --lib` |
| PT04-40 | 本文件 ADR-BCP-04 | `crates/orion-server/src/main.rs` | N/A | `cargo test -p orion-server --lib` |
| PT04-55 | 本文件 ADR-BCP-04 | `crates/orion-server/src/main.rs` | N/A | `cargo test -p orion-server --lib` |
| PT04-02 | `crates/orion-contracts/src/openapi.rs` | `crates/orion-contracts/src/ws.rs` | N/A | `cargo test -p orion-contracts --test wire_fixtures` |
| PT04-33 | `crates/orion-contracts/tests/schema_snapshot.rs` | `crates/orion-contracts/src/http.rs` | N/A | `cargo test -p orion-contracts --test schema_snapshot` |
| PT04-10 | `crates/orion-contracts/src/jwt.rs` | `crates/orion-contracts/src/jwt.rs` | N/A | `cargo test -p orion-contracts --test wire_fixtures` |
| PT04-42 | `crates/orion-contracts/src/openapi.rs` | `crates/orion-contracts/src/openapi.rs` | N/A | `cargo test -p orion-contracts --test schema_snapshot` |
| PT04-45 | 本文件 PT04-33 | `crates/orion-contracts/src/openapi.rs` | N/A | `cargo test -p orion-contracts --test schema_snapshot` |
| PT04-46 | 本文件 ADR-BCP-04 | `crates/orion-contracts/src/openapi.rs` | N/A | `cargo test -p orion-contracts --test schema_snapshot` |
| PT04-03 | `crates/orion-db/src/tasks.rs` | `crates/orion-db/src/tasks.rs` | N/A | `cargo test -p orion-db --test tasks -- --ignored` |
| PT04-15 | `crates/orion-db/src/leases.rs` | `crates/orion-db/src/leases.rs` | N/A | `cargo test -p orion-db --test leases -- --ignored` |
| PT04-11 | `crates/orion-db/src/tasks.rs` | `crates/orion-db/src/tasks.rs` | N/A | `cargo test -p orion-db --test tasks -- --ignored` |
| PT04-16 | `crates/orion-db/src/leases.rs` | `crates/orion-db/src/leases.rs` | N/A | `cargo test -p orion-db --test leases -- --ignored` |
| PT04-31 | `crates/orion-db/src/leases.rs` | `crates/orion-db/src/leases.rs` | N/A | `cargo test -p orion-db --test leases -- --ignored` |
| PT04-17 | `crates/orion-db/src/images.rs` | `crates/orion-db/src/target_status.rs` | N/A | `cargo test -p orion-db --test target_status -- --ignored` |
| PT04-68 | 本文件 ADR-BCP-04 | `crates/orion-db/src/target_status.rs` | N/A | `cargo test -p orion-db --test target_status -- --ignored` |
| PT04-18 | `scripts/ci/check-evidence.sh` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-04 | `scripts/ci/check-evidence.sh` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-59 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-60 | `crates/orion-contracts/src/error.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-51 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-48 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-53 | `crates/orion-contracts/src/ids.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-34 | `crates/orion-contracts/src/jwt.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-35 | `crates/orion-db/src/tasks.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-36 | `crates/orion-db/src/store.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-19 | 本文件 PT04-11 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-52 | 本文件 PT04-17 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-12 | `crates/orion-db/src/tasks.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-62 | `crates/orion-contracts/src/http.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-61 | `crates/orion-contracts/src/http.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-37 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-38 | `crates/orion-db/src/tasks.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-54 | `crates/orion-db/src/tasks.rs` | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-56 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-66 | 本文件 ADR-BCP-04 | `crates/orion-server/src/http.rs` | N/A | `cargo test -p orion-server --test http -- --ignored` |
| PT04-05 | `Cargo.toml` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-64 | `Cargo.toml` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-65 | `crates/orion-contracts/src/jwt.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-30 | 本文件 PT04-15 | `crates/orion-server/src/lib.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-14 | `crates/orion-logs/src/append.rs` | `crates/orion-server/src/lib.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-67 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws -- --ignored` |
| PT04-13 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_ack -- --ignored` |
| PT04-27 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_ack -- --ignored` |
| PT04-21 | `crates/orion-db/src/store.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_ack -- --ignored` |
| PT04-28 | `crates/orion-db/src/store.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_ack -- --ignored` |
| PT04-58 | `crates/orion-db/src/target_status.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_ack -- --ignored` |
| PT04-06 | `crates/orion-logs/src/finalize.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-57 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-32 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-24 | `crates/orion-logs/src/append.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-29 | `crates/orion-db/src/store.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-47 | `crates/orion-logs/src/finalize.rs` | `crates/orion-server/src/ws.rs` | N/A | `cargo test -p orion-server --test ws_output -- --ignored` |
| PT04-07 | `crates/orion-logs/src/hub.rs` | `crates/orion-server/src/sse.rs` | N/A | `cargo test -p orion-server --test sse -- --ignored` |
| PT04-39 | `crates/orion-logs/src/hub.rs` | `crates/orion-server/src/sse.rs` | N/A | `cargo test -p orion-server --test sse -- --ignored` |
| PT04-22 | 本文件 PT04-17 | `crates/orion-server/src/targets.rs` | N/A | `cargo test -p orion-server --test targets -- --ignored` |
| PT04-63 | 本文件 ADR-BCP-04 | `crates/orion-server/src/targets.rs` | N/A | `cargo test -p orion-server --test targets -- --ignored` |
| PT04-08 | `crates/orion-db/src/leases.rs` | `crates/orion-server/src/janitor.rs` | N/A | `cargo test -p orion-server --test janitor -- --ignored` |
| PT04-69 | `crates/orion-logs/src/append.rs` | `crates/orion-db/src/leases.rs` | N/A | `cargo test -p orion-db --test leases -- --ignored` |
| PT04-23 | `Cargo.toml` | `crates/orion-server/src/lib.rs` | N/A | `cargo test -p orion-server --test app_state -- --ignored` |
| PT04-26 | `docs/plan/plan-long.md` | `crates/orion-server/src/lib.rs` | N/A | `cargo test -p orion-server --test app_state -- --ignored` |
| PT04-09 | `scripts/ci/check-evidence.sh` | `docs/operations/ci.md` | N/A | `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` |

## 里程碑验收与回滚

| 里程碑 | 完成条件 | 发布/证据 | 回滚或前滚 |
|---|---|---|---|
| M0 | 本文件取代 `plan-20260915.md` | 文档提交 | revert 文档。不改 PT-01 至 PT-03 evidence |
| M1 | PT04-04 能创建并查询 accepted task | 本文件证据表 | revert server 提交 |
| M2 | PT04-06 fake worker 写完日志并 complete | 本文件证据表 | revert。测试 bucket 随 RUN_ID 删除 |
| M3 | PT04-09 远端 CI 全绿，PT-04 标已实现 | `gh run view` URL | revert workflow 与 server。不回滚 PT-02 schema |

### 故障恢复矩阵

| 故障点 | 可接受残留 | 恢复动作 | 禁止结果 |
|---|---|---|---|
| 提交前测试失败 | 工作区改动 | 修到本卡验证通过再提交 | 把失败卡标 done |
| push 后 CI 失败 | 已推送提交 | 前滚修复卡 | 改写已推送历史 |
| ignored 测试留下 RUN_ID 资源 | 带 owner label 的测试库和 bucket | 现有 teardown | 删除不属于该 RUN_ID 的资源 |
| complete 时对象存储失败 | attempt 仍非终态 | 调用方重试或等 lease 过期 | 把空日志标成 succeeded |
| finalize 已成功而 complete_attempt 未落地 | manifest 保留；同一事务内 lease 为 expired，attempt 与 task 都是 failed | PT04-69 | 把该 attempt 放回 pending，或让 task 停在 accepted |

## 风险登记

| 风险 | 影响 | 缓解 | 任务 |
|---|---|---|---|
| `lease_id` 拒绝旧 fixture | workspace 测试变红 | PT04-02 同卡更新 fixture、snapshot 和 fake worker | PT04-02 |
| 旧计划残留被当成规范 | 两套协议 | 本文件是唯一执行版本；缺的行为先补本文件 | PT04-09 |
| 实现时加入 repo 或 commit | 扩大冻结契约 | 停在 DEFER-BCP-01 | 全部 |
| HMAC 进入证据 | 秘密泄漏 | sanitize，且证据只写计数和 CI URL | PT04-09 |

## 性能与容量摘要

| 操作 | 单次成本 | 累积成本 | 预算/上限 | 验证 |
|---|---|---|---|---|
| HTTP body | 一次读取上限 | 不保留超限 body | 65536 字节 | PT04-04 |
| pending queue | 锁定 environment 后计数 | 每环境 pending 行 | 100 | PT04-03 |
| SSE 历史 | 按页读对象 | 不把整份日志读入内存 | `LOG_READ_LIMIT_DEFAULT` | PT04-07 |
| janitor | 一批过期 lease | 循环到没有剩余 | `EXPIRE_LEASES_LIMIT_DEFAULT` | PT04-08 |

## 兼容与文档收口

- [x] `docs/api/orion-v1.md` 由 PT04-02、PT04-10、PT04-05、PT04-07 分段同步。
- [x] `docs/operations/server.md` 由 PT04-01 同步。`docs/operations/ci.md` 由 PT04-09 同步。
- [x] OpenAPI 由 PT04-10 同步。WS snapshot 由 PT04-02 同步。
- [x] `plan-long.md` 与 `plan-status.md` 在成稿时为已排期。已实现只在 PT04-09 的 CI 全绿后的文档提交里写入。
- [x] 本计划不改 `.gitignore` 与 `.libraignore`。

## Codex review log

| Round | Scope | Result | P0/P1 | P2 处置 | Evidence |
|---|---|---|---|---|---|
| R1 | 计划成稿 | FAIL | P0-1；P1-1 至 P1-8 | 已在 06:40:39 UTC 修订吸收 | Claude 只读审查 |
| R2 | 修订后的计划 | FAIL | P1-A 至 P1-I，无 P0 | 已在 06:56:05 UTC 拆卡并补写集 | Claude 只读审查 |
| R3 | 拆卡后的计划 | FAIL | 快照写集、lib.rs、evidence 命令、启动 fence、create audit | 已在 07:10:12 UTC 修订吸收 | Claude 只读审查 |
| R4 | 上述五项修订 | PASS | 无 | 五项 P2 不阻断 | Claude 只读审查，2026-10-27 07:22 UTC |
| R5 | Codex 独立审查 | FAIL | 八项 P1：多轴卡、PT04-09 计数、调度与断线、帧绑定、路由 scope、cap 并发与分页、SSE 翻页、S3 region | 已拆卡并写入 ADR | Codex 只读审查 |
| R6 | Codex 复审 | FAIL | 八项 P1：PT04-14 缺 http.rs、活跃 lease 与 heartbeat 到期、四标识矩阵、targets 分页、janitor 批量与停止、重启恢复、HTTP actor、OpenAPI 安全声明 | 已在 08:57:09 UTC 修订吸收。追溯表与旧轴名一并改掉 | Codex 只读审查 |
| R10 | Codex 第六轮 | FAIL | 九项 P1：隐藏谓词、错误 envelope、运行时 DTO、WS 鉴权、fence 归属、req 前缀、lease_id 集合、终止链、ER-07 | 已在 2026-10-27 09:44:32 UTC 修订 | Codex 只读审查 |
| R11 | Codex 第七轮 | FAIL | 签名优先级、终止链兜底、retry attempt_id、整项 target 映射、retry 404/503、幂等 409 | 已在 2026-10-27 09:52:05 UTC 修订 | Codex 只读审查 |
| R12 | Codex 第八轮 | FAIL | WS heartbeat 续租与错 worker；runner JWT 的 environment、jti、nbf | 已在 2026-10-27 09:59:56 UTC 修订 | Codex 只读审查 |
| R13 | Codex 第九轮 | FAIL | TargetStatus 的 lease_id、发帧前与 append 前的游标、列表顺序 | 已在 2026-10-27 10:08:13 UTC 修订 | Codex 只读审查 |
| R14 | Codex 第十轮 | FAIL | finalize 成功而 complete 未落地时不能把 attempt 放回 pending | 已在 2026-10-27 10:15:56 UTC 新增 PT04-69 | Codex 只读审查 |
| R15 | Codex 第十一轮 | FAIL | 崩溃窗口必须在 `expire_leases` 的同一事务里同时改 lease、attempt 与 task | 已在 2026-10-27 10:22:23 UTC 修订 | Codex 只读审查 |
| R9 | Codex 第五轮 | FAIL | P0：重复 target 不能按提交原文返回。P1：配置拆分、OpenAPI workers 与 Idempotency-Key、retry 凭证、到期 output/complete、upsert 行内容、PT04-09 回滚范围 | 已在 2026-10-27 09:32:56 UTC 修订 | Codex 只读审查 |
| R8 | Codex 第四轮 | FAIL | P0：session id 不能当 request_id。P1：JWT 拆卡违反 G-02、配置未验收、OpenAPI 安全与 DTO、complete 仍会 finalize、列表 not_found、header 与 audit、过期 lease 可写、成功响应字段 | 已在 2026-10-27 09:25:12 UTC 修订 | Codex 只读审查 |
| R7 | Codex 第三轮 | FAIL | 九项 P1：PT04-10 谓词、错帧只验一半、PT04-05/06 多轴、HTTP JWT 与 Idempotency-Key、失败 complete、SSE 结束、列表边界、S 卡公开面、第二 AppState 副作用 | 已在 2026-10-27 09:12:15 UTC 拆卡并改 scope | Codex 只读审查 |

## 非目标与延后项

| ID | 延后内容 | 原因 | 重启条件 | 承接位置 |
|---|---|---|---|---|
| DEFER-BCP-01 | 任务绑定 mega2 仓库、commit、CL | 冻结请求体没有这些字段，生产者未定 | 有一份确定的源身份契约 | 新的日期计划 |
| DEFER-BCP-02 | 真实 Buck2 runner | 本期只证明协议闭环 | PT-04 M3 完成 | `plan-long.md` PT-05 |
| DEFER-BCP-03 | image catalog HTTP 与 presign | 调度不依赖镜像 URL | 单独日期计划 | `plan-long.md` PT-06 |
| DEFER-BCP-04 | MegaUI 构建页、RBAC、SSE proxy | adapter 尚无路由，本期不改 megaui | 本计划完成后的 BFF 计划 | `plan-long.md` PT-09 |
| DEFER-BCP-05 | 非 loopback、mTLS、多 scheduler | 无部署主机证据 | 运维计划明确 bind 与证书 | `plan-long.md` DEFER-ORION-01、DEFER-ORION-05 |
| DEFER-BCP-06 | 改正 mega2 PT-06 与 megaui OP-07 的过时句子 | 那两个仓库的计划原文不由本计划修改 | 对应仓库自己排期 | mega2、megaui 的后续文档计划 |

## 实施证据汇总

成稿时没有运行实现卡。下表留给执行期填写。

| 时间 | 任务 | 命令或 CI | 结果 | 备注 |
|---|---|---|---|---|
| 2026-10-27 06:13:27 UTC | 成稿 | 未运行产品测试 | 未执行 | 只落文档 |
| 2026-10-27 10:35:37 UTC | PT04-01 | `cargo test -p orion-server --lib`；`cargo test -p orion-contracts --test bootstrap`；`cargo test -p orion-logs --test bootstrap`；`cargo test -p orion-test-support --test jwt_helper`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests` | 退出码 0。server lib 1 passed；contracts bootstrap 10 passed；logs bootstrap 6 passed；jwt_helper 3 passed。全量无失败 | 已推送 `0848778`。Acceptance 停在 locally-accepted |
| 2026-10-27 10:51:21 UTC | PT04-40 | `cargo fmt --all --check`；`cargo test -p orion-server --lib`；`cargo clippy --workspace --all-targets -- -D warnings` | 退出码 0。server lib 9 passed | 已推送 `d5d5ef2`。Acceptance 停在 locally-accepted |
| 2026-10-27 10:56:25 UTC | PT04-55 | `cargo fmt --all --check`；`cargo test -p orion-server --lib`；`cargo clippy --workspace --all-targets -- -D warnings` | 退出码 0。server lib 12 passed | 已推送 `cad5560`。Acceptance 停在 locally-accepted |
| 2026-10-27 11:02:44 UTC | PT04-02 | `cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p orion-contracts --test wire_fixtures`；`cargo test -p orion-contracts --test schema_snapshot`；`cargo test -p orion-contracts --test rejection_cases`；`cargo test -p orion-test-support --test fake_worker`；`cargo test --workspace`；`cargo build --workspace --tests` | 退出码 0。wire_fixtures 4 passed；schema_snapshot 2 passed；rejection_cases 13 passed；fake_worker 8 passed。全量无失败 | 已推送 `cca9202`。Acceptance 停在 locally-accepted |
| 2026-10-27 11:11:18 UTC | PT04-33 | `cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p orion-contracts --test schema_snapshot`；`cargo test --workspace`；`cargo build --workspace --tests` | 退出码 0。schema_snapshot 3 passed。全量无失败 | 已推送 `d432999`。本地验收时为 locally-accepted |
| 2026-10-29 15:51:21 UTC | CI 修复与 PT04-01、PT04-40、PT04-55、PT04-02、PT04-33 D 组 | `gh run view 40903424121 -R gitmono-dev/orion2`；https://github.com/gitmono-dev/orion2/actions/runs/40903424121 | `completed / success`，headSha `bdde6a4b5bc16f0c60b07ac6bb645da4918787f2`。Integration、Collect evidence、Check evidence、Upload sanitized evidence 全部成功；五卡回填 done/complete | CI 修复提交 `bdde6a4` 已推送；Codex review `01a1884c-96e7-7851-99b1-ff2eb681d180` PASS，无 P0/P1 |
| 2026-10-29 16:02:31 UTC | PT04-10 | `cargo test -p orion-contracts --test wire_fixtures`；`cargo test -p orion-contracts --test schema_snapshot`；`cargo test -p orion-contracts --test rejection_cases`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40908849402 -R gitmono-dev/orion2` | 本地退出码 0。wire_fixtures 4 passed；schema_snapshot 4 passed；rejection_cases 14 passed。遠端 `completed / success`，headSha `4263d743e0ce7f56271dd2f943eaead8311e84ed` | 已推送 `4263d74`；Codex review `01a18866-fad3-7710-830e-20a757227f68` PASS，无 P0/P1；done/complete |
| 2026-10-29 16:29:33 UTC | PT04-42 | `cargo test -p orion-contracts --test schema_snapshot`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40912593263 -R gitmono-dev/orion2` | 本地退出码 0。schema_snapshot 5 passed。全量无失败。遠端 `completed / success`，headSha `55ee230b9f7c345946c06502d798b61ada097265` | 已推送 `55ee230`；Codex review `01a1887f-5ba8-7d10-aecb-5796471f0335` PASS，无 P0/P1；done/complete |
| 2026-10-29 16:56:31 UTC | PT04-45 | `cargo test -p orion-contracts --test schema_snapshot`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40916612373 -R gitmono-dev/orion2` | 本地退出码 0。schema_snapshot 6 passed；八個 DTO component 的巢狀 `$ref` 均可從文件根解析。遠端 `completed / success`，headSha `f5da1cbc652ae14465691964b2b4a0369e6be79b` | 已推送 `f5da1cb`；Codex review `01a18892-4032-78e1-9ff2-b229fbd967fa` 的 TargetStatusItem P1 已修復並於同 session 複審 PASS；done/complete |
| 2026-10-29 17:13:42 UTC | PT04-46 | `cargo test -p orion-contracts --test schema_snapshot`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40919766067 -R gitmono-dev/orion2` | 本地退出码 0。schema_snapshot 7 passed；五個 operation 的錯誤狀態集合均與 ADR 相等。遠端 `completed / success`，headSha `7f20531f518c5b22416b90c821466898d690df49` | 已推送 `7f20531`；Codex review `01a188a8-1ff9-7f60-8893-5f9706bfc047` PASS，无 P0/P1；done/complete |
| 2026-10-29 17:46:27 UTC | PT04-03 | `RUN_ID=pt04-03-20261029-a cargo test -p orion-db --test tasks -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40924653425 -R gitmono-dev/orion2` | 本地退出码 0。tasks 17 passed；全量无失败。遠端 `completed / success`，headSha `3a488d9ce6196ce5797d2ccfeea7b90648a18537` | 已推送 `3a488d9`；Codex review `01a188bd-447a-7ba3-b3e5-e10fabbe3263` 的两项测试 P1 已修复并於同 session 複審 PASS；done/complete |
| 2026-10-29 18:03:52 UTC | PT04-15 | `RUN_ID=pt04-15-20261029-a cargo test -p orion-db --test leases -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40927790816 -R gitmono-dev/orion2` | 本地退出码 0。leases 17 passed。遠端 `completed / success`，headSha `5c42d23c3d45b9b5b4b9c980259530db6bebee32` | 已推送 `5c42d23`；Codex review `01a188d6-613a-7380-8844-87ffbac5f571` PASS，无 P0/P1；done/complete |
| 2026-10-29 18:24:09 UTC | PT04-11 | `RUN_ID=pt04-11-20261029-a cargo test -p orion-db --test tasks -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40931208243 -R gitmono-dev/orion2` | 本地退出码 0。tasks 18 passed；全量无失败。遠端 `completed / success`，headSha `b7d84a216cf2f3203d963b6d77eaa5a309eef294` | 已推送 `b7d84a2`；Codex review `01a188ea-0b27-7b22-8e05-53610cc4fcff` PASS，无 P0/P1；done/complete |
| 2026-10-29 18:46:35 UTC | PT04-16 | `RUN_ID=pt04-16-20261029-a cargo test -p orion-db --test leases -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40934521824 -R gitmono-dev/orion2` | 本地退出码 0。leases 20 passed。遠端 `completed / success`，headSha `c44593fec7537e6dffe048ce0ffe4a880f0a8737` | 已推送 `c44593f`；Codex review `01a188fd-56cb-7000-bb84-84d5d0fc434b` PASS，无 P0/P1；done/complete |
| 2026-10-29 19:06:18 UTC | PT04-31 | `RUN_ID=pt04-31-20261029-a cargo test -p orion-db --test leases -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40937771551 -R gitmono-dev/orion2` | 本地退出码 0。leases 22 passed；全量无失败。遠端 `completed / success`，headSha `fdb3c8d264945cba702456c57a4334cecb3d6930` | 已推送 `fdb3c8d`；Codex review `01a18910-ab8f-7f12-aa84-277e77db6c96` PASS，无 P0/P1；done/complete |
| 2026-10-29 19:29:24 UTC | PT04-17 | `RUN_ID=pt04-17-20261029-a cargo test -p orion-db --test target_status -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40941277932 -R gitmono-dev/orion2` | 本地退出码 0。target_status 10 passed。遠端 `completed / success`，headSha `db4b9b174dff508cbadeb922904fb31901598ce5` | 已推送 `db4b9b1`；Codex review `01a18925-3f75-7d92-a4f0-e7b08dcf51c4` PASS，无 P0/P1；done/complete |
| 2026-10-29 19:49:10 UTC | PT04-68 | `RUN_ID=pt04-68-20261029-a cargo test -p orion-db --test target_status -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`gh run view 40944246436 -R gitmono-dev/orion2` | 本地退出码 0。target_status 11 passed。遠端 `completed / success`，headSha `0185db23e5637659528f9a8f833703432658f289` | 已推送 `0185db2`；Codex review `01a18936-b81e-7bf3-95fa-1f71b542cfc1` PASS，无 P0/P1；done/complete |
| 2026-10-29 20:55:50 UTC | PT04-18 | `RUN_ID=pt04-18-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40948350193 -R gitmono-dev/orion2` | 全部退出码 0。真实 loopback GET /v1/health 为 200，status=ok、namespace=orion.v1、version=1；integration evidence http passed=1、failed=0，evidence ok；遠端 `completed / success`，headSha `f8cd895492797c4bceb02b3f936491285423ce91`；测试资源已清理 | 已推送 `f8cd895`；Codex review `01a1894f-b7b3-7c62-9a2e-6a26957d487c` PASS，无 P0/P1；done/complete |
| 2026-10-29 21:13:32 UTC | PT04-04 | `RUN_ID=pt04-04-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`RUN_ID=pt04-04-20261029-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40953783705 -R gitmono-dev/orion2` | 全部退出码 0。真实 loopback POST /v1/tasks 返回 200 accepted；响应关联新 task、attempt；audit request_id 与 actor 正确；http 2 passed、0 failed；integration evidence ok；遠端 `completed / success`，headSha `5fb8122591da86582b057f5791e97c14ecabeab7`；测试资源已清理 | 已推送 `5fb8122`；Codex review `01a1896d-5459-7380-8d00-d381f23bd5ac` PASS，无 P0/P1；done/complete |
| 2026-10-29 21:22:44 UTC | PT04-59 | `RUN_ID=pt04-59-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40955260719 -R gitmono-dev/orion2` | 全部退出码 0。带合法 JWT 的超限 JSON 返回 400，同一 idempotency key 的 task 数保持为零；http 3 passed、0 failed；全量无失败；遠端 `completed / success`，headSha `143a8143ef54e44c5e1a8064fbce4d6466835a8e`；测试资源已清理 | 已推送 `143a814`；Codex review `01a1897b-24b6-72d1-853e-1d17b4555dd0` PASS，无 P0/P1；done/complete |
| 2026-10-29 21:31:05 UTC | PT04-60 | `RUN_ID=pt04-60-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40956607612 -R gitmono-dev/orion2` | 全部退出码 0。缺 request id 为 invalid_request；错 scope 为 invalid_jwt 且 request_id 相符；cap 503 为 unavailable；http 6 passed、0 failed；全量无失败；遠端 `completed / success`，headSha `b3c0a92be50f353f867c6f026b080b0946a528c9`；测试资源已清理 | 已推送 `b3c0a92`；Codex review `01a18982-369a-7cc0-b6c2-a98f5fc81fbd` PASS，无 P0/P1；done/complete |
| 2026-10-29 21:37:33 UTC | PT04-51 | `RUN_ID=pt04-51-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40957941163 -R gitmono-dev/orion2` | 全部退出码 0。错 scope 401、缺 request id 400、environment 不匹配 404、cap 503，各请求均未新增 task；http 8 passed、0 failed；全量无失败；遠端 `completed / success`，headSha `df3501b9d84c26023dacb77a6255d3ebb3f7f814`；测试资源已清理 | 已推送 `df3501b`；Codex review `01a1898b-0996-7983-b2f5-87123a98b107` PASS，无 P0/P1；done/complete |
| 2026-10-29 21:51:03 UTC | PT04-48 | `RUN_ID=pt04-48-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40959093511 -R gitmono-dev/orion2` | 全部退出码 0。缺 Bearer 與畸形 Bearer 均為 401，ttl 大於 900 為 401，非法 request id 為 400，均未新增 task；http 10 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `959bd9ab87d92a5641898f0977646bd5e69cd4bb`；測試資源已清理 | 已推送 `959bd9a`；Codex review `01a18992-b108-7170-bc65-291b8d475a1b` PASS，無 P0/P1；done/complete |
| 2026-10-29 21:59:07 UTC | PT04-53 | `RUN_ID=pt04-53-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40960010152 -R gitmono-dev/orion2` | 全部退出碼 0。非法 environment_id 與 jti 的已簽章 JWT 均返回 401，且未新增 task；http 11 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `956a0efe10eb3e71ad05f7b5fb07a555cccd2591`；測試資源已清理 | 已推送 `956a0ef`；Codex review `01a18998-9cd4-73f3-94a6-01cf7b9a75f8` PASS，無 P0/P1；done/complete |
| 2026-10-29 21:59:07 UTC | PT04-34 | `RUN_ID=pt04-34-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40960883799 -R gitmono-dev/orion2` | 全部退出碼 0。錯誤簽名、HS384、錯誤 iss 與 aud 均返回 401，且未新增 task；http 12 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `823a8937eb0ec611d2e8d09afeee86c8c5fa7b8f`；測試資源已清理 | 已推送 `823a893`；Codex review `01a1899f-24f9-7c01-ad55-57f826f360a5` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:08:18 UTC | PT04-35 | `RUN_ID=pt04-35-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40961833811 -R gitmono-dev/orion2` | 全部退出碼 0。過期、未生效及含冒號 sub 的已簽章 JWT 均返回 401，且未新增 task；http 13 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `72286597c9690a7818d8eda7daf4b2f536d63dcb`；測試資源已清理 | 已推送 `7228659`；Codex review `01a189a4-f887-7a83-b03e-ec0136e5b2df` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:24:37 UTC | PT04-36 | `RUN_ID=pt04-36-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40962975603 -R gitmono-dev/orion2` | 全部退出碼 0。缺少或非法 Idempotency-Key 均為 400 且不寫庫；重放回應相同且只有一個 task；不同 body 為 409 且不新增 task；http 15 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `55973c2cfd49389338311b162da69eedc90900be`；測試資源已清理 | 已推送 `55973c2`；Codex review `01a189ac-58d3-7050-a94d-142b9daa62a0` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:24:37 UTC | PT04-19 | `RUN_ID=pt04-19-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40964130319 -R gitmono-dev/orion2` | 全部退出碼 0。GET /v1/tasks/{task_id} 回傳最新 attempt、canonical targets 與 task timestamps，均與資料庫相符；http 16 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `a5840750364103a3e5f11e38d11e770c115e32b3`；測試資源已清理 | 已推送 `a584075`；Codex review `01a189b4-bf4f-7b70-9095-973742d22c22` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:33:04 UTC | PT04-52 | `RUN_ID=pt04-52-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40964984674 -R gitmono-dev/orion2` | 全部退出碼 0。log.read 為 401、跨 environment 為 404、缺少或非法 request id 為 400；http 17 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `f9060489f5707885f920cdd4b508fc184836fd12`；測試資源已清理 | 已推送 `f906048`；Codex review `01a189bb-2256-7332-9267-abc156b46b35` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:41:09 UTC | PT04-12 | `RUN_ID=pt04-12-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40966473022 -R gitmono-dev/orion2` | 全部退出碼 0。成功 retry 建立不同 attempt 並寫入正確 audit；task 或最新 attempt 未 failed 均為 409；log.read 為 401；缺 request id 為 400 且不新增 attempt；http 18 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `b4acc77de2b99b09ae3c141bb862bc3b9a34433c`；測試資源已清理 | 已推送 `b4acc77`；Codex review `01a189c3-b3e7-7c33-b555-d5157ccbae7c` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:55:35 UTC | PT04-62 | `RUN_ID=pt04-62-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40967381505 -R gitmono-dev/orion2` | 全部退出碼 0。成功 retry 回應 namespace=orion.v1、version=1、status=accepted，task_id 與新路徑相符，attempt_id 對應新插入的 pending attempt；http 18 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `39426ad59cc6eae24c5b9b4207d436c207463db9`；測試資源已清理 | 已推送 `39426ad`；Codex review `01a189cb-6fe1-7951-906f-d92614a3390f` PASS，無 P0/P1；done/complete |
| 2026-10-29 22:55:35 UTC | PT04-61 | `RUN_ID=pt04-61-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40968336103 -R gitmono-dev/orion2` | 全部退出碼 0。create/retry 的錯誤 namespace/version 均為 400；create 不新增 task，retry 不新增 attempt；http 19 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `c86919c63abefba3483fe9199332187ecdad5c69`；測試資源已清理 | 已推送 `c86919c`；Codex review `01a189d2-d4a2-7fe1-97ae-3f78808156ae` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:10:06 UTC | PT04-37 | `RUN_ID=pt04-37-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40969241122 -R gitmono-dev/orion2` | 全部退出碼 0。錯誤簽名、HS384、錯誤 iss 與 aud 的 retry 均為 401，且不新增 attempt；http 20 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `473496be038af3dfec6761cd45240f087784806f`；測試資源已清理 | 已推送 `473496b`；Codex review `01a189da-3451-72b0-9780-5ba3338090d7` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:18:09 UTC | PT04-38 | `RUN_ID=pt04-38-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40970153517 -R gitmono-dev/orion2` | 全部退出碼 0。過期、未生效與含冒號 sub 的 retry 均為 401，且不新增 attempt；http 21 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `6f1b8f4a55f1857649787c7637befffc01c8ea2d`；測試資源已清理 | 已推送 `6f1b8f4`；Codex review `01a189e0-0e0d-74a3-93da-31c5d8035efc` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:18:09 UTC | PT04-54 | `RUN_ID=pt04-54-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40970968738 -R gitmono-dev/orion2` | 全部退出碼 0。非法 environment/jti 為 401、非法 request id 為 400，均不新增 attempt；http 22 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `193d0d393cebbc478d657767149fe5cfcd6efb2e`；測試資源已清理 | 已推送 `193d0d3`；Codex review `01a189e7-1c08-7580-9a78-568b5a3aea73` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:43:19 UTC | PT04-56 | `RUN_ID=pt04-56-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40971837614 -R gitmono-dev/orion2` | 全部退出碼 0。缺 Bearer、畸形 Bearer 與超長 TTL 的 retry 均為 401，且不新增 attempt；http 23 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `e01ceccf01bd1665db273bc05a6fdf65bbabcfe1`；測試資源已清理 | 已推送 `e01cecc`；Codex review `01a189ed-584b-7d72-82d9-0b14ceb63b12` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:49:03 UTC | PT04-66 | `RUN_ID=pt04-66-20261029-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40972878776 -R gitmono-dev/orion2` | 全部退出碼 0。不存在 task 與跨 environment task 為 404，pending 滿載為 503，均不新增 attempt；http 24 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `98f8c53f3d3ba0c125ae13f0eb7d06b0fecdc6d2`；測試資源已清理 | 已推送 `98f8c53`；Codex review `01a189f4-b8af-7301-afac-29d9c74e48ac` PASS，無 P0/P1；done/complete |
| 2026-10-29 23:55:58 UTC | PT04-05 | `RUN_ID=pt04-05-20261029-a cargo test -p orion-server --test ws -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-05-20261029-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40975318718 -R gitmono-dev/orion2` | 全部退出碼 0。runner.connect 升級、worker/environment 綁定、重複 session、5 秒首幀與 audit/credential 均通過；ws 4 passed、0 failed；integration evidence ok；遠端 `completed / success`，headSha `7d38ac5a75c8206fe96c4e82851aab0a49f8aac1`；測試資源已清理 | 已推送 `7d38ac5`；Codex review `01a18a06-27f3-7720-a9ac-0b3d99a5282d` PASS，無 P0/P1；done/complete |
| 2026-10-30 00:05:37 UTC | PT04-64 | `RUN_ID=pt04-64-20261029-a cargo test -p orion-server --test ws -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40976161234 -R gitmono-dev/orion2` | 全部退出碼 0。缺 Bearer、畸形 Bearer、錯誤簽名、HS384 均拒絕升級，缺少 request id 為 400；ws 5 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `63e272f4cc8c81cf637ec826f69df5d710d62e73`；測試資源已清理 | 已推送 `63e272f`；Codex review `01a18a11-0057-71e0-837b-cb73f9338a30` PASS，無 P0/P1；done/complete |
| 2026-10-30 00:37:26 UTC | PT04-65 | `RUN_ID=pt04-65-20261029-a cargo test -p orion-server --test ws -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40977360018 -R gitmono-dev/orion2` | 全部退出碼 0。錯誤 iss/aud、過期、超長 TTL、非法 request/environment/jti 與未生效 token 均拒絕升級；ws 6 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `e558d756809d76f0f7cb9af54581a6613f7e8129`；測試資源已清理 | 已推送 `e558d75`；Codex review `01a18a17-51ab-7341-98a9-186c868f7c8c` PASS，無 P0/P1；done/complete |
| 2026-10-30 00:37:26 UTC | PT04-30 | `RUN_ID=pt04-30-20261030-d cargo test -p orion-server --test ws -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40979116394 -R gitmono-dev/orion2` | 全部退出碼 0。`serve` 在 accept 前完成全域 session fence；ws 7 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `f893f99bb27490592283048089f47782977e2d56`；測試資源已清理 | 已推送 `f893f99`；Codex review `01a18a28-3105-7c42-9e75-21b11050f289` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:03:08 UTC | PT04-14 | `RUN_ID=pt04-14-20261030-b cargo test -p orion-server --test ws -- --ignored`；`RUN_ID=pt04-14-20261030-a cargo test -p orion-server --test http -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40982082796 -R gitmono-dev/orion2` | 全部退出碼 0。register、heartbeat、create、retry 均分派 task；發幀前建 cursor；重送沿用 lease 且總數不變；ws 9 passed、0 failed；http 24 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `40e430bcbdaf6515eba040f634c568d1e2b75afa`；測試資源已清理 | 已推送 `40e430b`；Codex review `01a18a3d-6a8c-7bf2-bc41-25c7cef18c66` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 01:14:23 UTC | PT04-67 | `RUN_ID=pt04-67-20261030-a cargo test -p orion-server --test ws -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40982757681 -R gitmono-dev/orion2` | 全部退出碼 0。合法 heartbeat 增加 session 與 lease 時間；錯誤 worker 回覆 `invalid_jwt` 且不修改時間；ws 9 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `0bfc94a639774224f56270823b76603e4e72e8d2`；測試資源已清理 | 已推送 `0bfc94a`；Codex review `01a18a4a-e57e-75c3-8ce6-bcd502600366` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:25:45 UTC | PT04-13 | `RUN_ID=pt04-13-20261030-a cargo test -p orion-server --test ws_ack -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-13-20261030-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40984121591 -R gitmono-dev/orion2` | 全部退出碼 0。accepted 將 attempt 設為 running；nack 釋放 lease 並重回 pending；過期 ack 回覆 `stale_lease` 且狀態不變；ws_ack 3 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `babbfcc9f09319d4baee50eb0b526d6ed2bad643`；測試資源已清理 | 已推送 `babbfcc`；Codex review `01a18a54-f9bd-7a80-95b9-e2828717702d` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:41:40 UTC | PT04-27 | `RUN_ID=pt04-27-20261030-a cargo test -p orion-server --test ws_ack -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40984760931 -R gitmono-dev/orion2` | 全部退出碼 0。task、attempt、worker、lease 四個識別欄位錯配均回覆 `stale_lease`，attempt 保持 leased；ws_ack 4 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `6bf0e31abcc39ee903c34020140af5f7e4adf705`；測試資源已清理 | 已推送 `6bf0e31`；Codex review `01a18a5c-cc29-7c70-a9f1-706ff0ed5e40` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:48:56 UTC | PT04-21 | `RUN_ID=pt04-21-20261030-a cargo test -p orion-server --test ws_ack -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40985504999 -R gitmono-dev/orion2` | 全部退出碼 0。合法 target status 可由列表讀回完整欄位；過期回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 5 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `6d8de15434748e403d67cce0600a238cd0cd18d8`；測試資源已清理 | 已推送 `6d8de15`；Codex review `01a18a64-3b92-7a12-a4b2-673cd41dbfc8` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:48:56 UTC | PT04-28 | `RUN_ID=pt04-28-20261030-a cargo test -p orion-server --test ws_ack -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40986089314 -R gitmono-dev/orion2` | 全部退出碼 0。task／attempt 錯配均回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 6 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `5c27ca21405cd687f0f64bbd58304f77c692254e`；測試資源已清理 | 已推送 `5c27ca2`；Codex review `01a18a68-f99f-7df3-8127-abf41d9611f9` PASS，無 P0/P1；done/complete |
| 2026-10-30 01:56:37 UTC | PT04-58 | `RUN_ID=pt04-58-20261030-a cargo test -p orion-server --test ws_ack -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40986580215 -R gitmono-dev/orion2` | 全部退出碼 0。worker／lease 錯配均回覆 `stale_lease`，既有 status 與 updated_at 不變；ws_ack 7 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `9183f4ea5523bdd6619483c01d4c12efc3db45d5`；測試資源已清理 | 已推送 `9183f4e`；Codex review `01a18a6e-1d3e-7b40-a3c7-892145a4ca9d` PASS，無 P0/P1；done/complete |
| 2026-10-30 02:18:07 UTC | PT04-06 | `RUN_ID=pt04-06-20261030-b cargo test -p orion-server --test ws_output -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-06-20261030-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40987962146 -R gitmono-dev/orion2` | 全部退出碼 0。chunk 與 manifest 可從 RustFS 讀回；成功／失敗 complete 順序正確；空日誌不進終態；過期 output 無新物件；ws_output 4 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `58578a6d0b752fb61a1ab3aa888bf19b0a916f48`；測試資源已清理 | 已推送 `58578a6`；Codex review `01a18a78-400d-7821-b049-183269ce5a97` PASS，無 P0/P1；done/complete |
| 2026-10-30 02:18:07 UTC | PT04-57 | `RUN_ID=pt04-57-20261030-a cargo test -p orion-server --test ws_output -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40988668592 -R gitmono-dev/orion2` | 全部退出碼 0。到期 complete 回覆 `stale_lease`，attempt 保持 leased，cursor 保持原狀；ws_output 5 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `9bbe0cce0359ad915eef0227f68a0575eda376c6`；測試資源已清理 | 已推送 `9bbe0cc`；Codex review `01a18a7f-e7c2-73b0-a9b5-dcaabbcd3df5` PASS，無 P0/P1；done/complete |
| 2026-10-30 02:57:04 UTC | PT04-32 | `RUN_ID=pt04-32-20261030-d cargo test -p orion-server --test ws_output -- --ignored`；`RUN_ID=pt04-32-20261030-d cargo test -p orion-server --lib -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40990781473 -R gitmono-dev/orion2` | 全部退出碼 0。關閉後 session 為 disconnected，lease 不變；舊 session 清理不會斷開新 session；ws_output 6 passed、0 failed；替換測試通過；全量無失敗；遠端 `completed / success`，headSha `9d05aacf2fe49b1cb3c8247b5b0e5367236c28e2`；測試資源已清理 | 已推送 `9d05aac`；Codex review `01a18a87-097f-75d2-aeac-239f074395b0` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 02:57:04 UTC | PT04-24 | `RUN_ID=pt04-24-20261030-a cargo test -p orion-server --test ws_output -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40991402308 -R gitmono-dev/orion2` | 全部退出碼 0。四個識別欄位錯配均回覆 `stale_lease`，無新 chunk，cursor 不變；ws_output 7 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `8e83c34a38a68b39452037a6e448f4c24db75e91`；測試資源已清理 | 已推送 `8e83c34`；Codex review `01a18a9a-a83d-71f1-8d60-642ca412fdf4` PASS，無 P0/P1；done/complete |
| 2026-10-30 02:57:04 UTC | PT04-29 | `RUN_ID=pt04-29-20261030-a cargo test -p orion-server --test ws_output -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40992049512 -R gitmono-dev/orion2` | 全部退出碼 0。task／attempt 錯配均回覆 `stale_lease`，attempt 保持 leased，cursor 不變；ws_output 8 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `c66a95dad1bb350c9e7f9463420f07130bb99a81`；測試資源已清理 | 已推送 `c66a95d`；Codex review `01a18aa0-8e73-7a50-816b-aa768aa55893` PASS，無 P0/P1；done/complete |
| 2026-10-30 02:57:04 UTC | PT04-47 | `RUN_ID=pt04-47-20261030-a cargo test -p orion-server --test ws_output -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 40992634593 -R gitmono-dev/orion2` | 全部退出碼 0。worker／lease 錯配均回覆 `stale_lease`，attempt 保持 leased，cursor 不變；ws_output 9 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `86e59db6317d896e91b11d13ab6a28c336122a34`；測試資源已清理 | 已推送 `86e59db`；Codex review `01a18aa6-7689-7a43-80e6-fdc06b795999` PASS，無 P0/P1；done/complete |
| 2026-10-30 04:02:13 UTC | PT04-07 | `RUN_ID=pt04-07-20261030-g cargo test -p orion-server --test sse -- --ignored`；`cargo test -p orion-server --lib`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-07-20261030-h scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 40998076983 -R gitmono-dev/orion2` | 全部退出碼 0。52 筆 chunk 跨頁各一次，complete 同號各一次且續讀不重播；sse 2 passed、0 failed；lib 15 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `aa2bfde6e442941e010d46e2669e4d30ec980eb2`；測試資源已清理 | 已推送 `aa2bfde`；Codex review `01a18ad6-3f6e-7f13-bbe3-9d535cdc3ac2` PASS，無 P0/P1；done/complete |
| 2026-10-30 04:25:21 UTC | PT04-39 | `RUN_ID=pt04-39-20261030-e cargo test -p orion-server --test sse -- --ignored`；`cargo test -p orion-server --lib`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 41000829842 -R gitmono-dev/orion2` | 全部退出碼 0。live 與歷史完成態在 complete 後 EOF；complete 等待前序 chunk；Lagged 的非 SseEvent error 後 EOF；缺或非法 request id 為 400；sse 2 passed、0 failed；lib 20 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `3f2250b63f54b312263afc54ccd5f5e1f833dc47`；測試資源已清理 | 已推送 `3f2250b`；Codex review `01a18ae4-34cf-7653-8d71-9a2b2bde1b33` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 05:04:03 UTC | PT04-63 | `RUN_ID=pt04-63-20261030-a cargo test -p orion-server --test targets -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 41002983728 -R gitmono-dev/orion2` | 全部退出碼 0。兩頁的每個 HTTP item 與資料庫原始列的 15 個 ADR 欄位完全相等，包含 created_at 與 updated_at；targets 2 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `3e47df49b842af671e5a445154e09df9641b2440`；測試資源已清理 | 已推送 `3e47df4`；Codex review `01a18b0a-f2d9-7642-922a-1767853269e6` PASS，無 P0/P1；done/complete |
| 2026-10-30 04:45:12 UTC | PT04-22 | `RUN_ID=pt04-22-20261030-a cargo test -p orion-server --test targets -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-22-20261030-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 41002216422 -R gitmono-dev/orion2` | 全部退出碼 0。task.read 跨頁取得完整 status_id 集合且無重複；log.read 401、缺 request id 400、跨 environment 404；targets 2 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `394fc083fd54cab3e881437bbdafbff1f2be9bd1`；測試資源已清理 | 已推送 `394fc08`；Codex review `01a18b01-268f-72f3-b1a0-2ad80ab41b08` PASS，無 P0/P1；done/complete |
| 2026-10-30 05:04:03 UTC | PT04-08 | `RUN_ID=pt04-08-20261030-c cargo test -p orion-server --test janitor -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-08-20261030-d scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 41005055441 -R gitmono-dev/orion2` | 全部退出碼 0。pending cursor 重新排程且 complete 為 stale_lease；單次 tick 到期 101 條；readiness 後停止 server，新 lease 不再到期；janitor 2 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `1f91076e7c3d2a380321363aa19981f3ffc6413c`；測試資源已清理 | 已推送 `1f91076`；Codex review `01a18b14-f3d8-7543-9596-a41785dd41a9` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 05:41:00 UTC | PT04-69 | `RUN_ID=pt04-69-20261030-b cargo test -p orion-db --test leases -- --ignored`；`RUN_ID=pt04-69-20261030-a cargo test -p orion-server --test janitor -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-69-20261030-c scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 41006781720 -R gitmono-dev/orion2` | 全部退出碼 0。complete cursor 到期後 attempt/task 均 failed；第二 worker 提交前後不可 claim；manifest 保留且有效；leases 23 passed、janitor 3 passed，均 0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `0f47b1a488af189a3e3230aafb7c94a933e4bfdf`；測試資源已清理 | 已推送 `0f47b1a`；Codex review `01a18b29-0992-7ad1-a27e-5710d41e3246` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 05:41:00 UTC | PT04-23 | `RUN_ID=pt04-23-20261030-a cargo test -p orion-server --test app_state -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-23-20261030-b scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh`；`scripts/ci/check-evidence.sh`；`gh run view 41008053074 -R gitmono-dev/orion2` | 全部退出碼 0。同 pool 第二個 AppState conflict 且不留 listener；connected session 不變，第一個服務持續健康；app_state 1 passed、0 failed；全量無失敗；integration evidence ok；遠端 `completed / success`，headSha `61d32daacb5aeb572e456f36d988028060c3dc41`；測試資源已清理 | 已推送 `61d32da`；Codex review `01a18b3a-340a-7dc3-abed-295994d4e58c` PASS，無 P0/P1；done/complete |
| 2026-10-30 06:04:46 UTC | PT04-26 | `RUN_ID=pt04-26-20261030-c cargo test -p orion-server --test app_state -- --ignored`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 41010332501 -R gitmono-dev/orion2` | 全部退出碼 0。同 pool 停止後可重啟；舊 connected session 在 accept 前斷開；同 worker 可再註冊；有效 lease 同 ID 重送且行數不變；時間過期 lease 不重送；app_state 2 passed、0 failed；全量無失敗；遠端 `completed / success`，headSha `6736cd1eae58812c1bbb32164df1b8ac6d406d27`；測試資源已清理 | 已推送 `6736cd1`；Codex review `01a18b47-671b-7ff0-ad17-c82535343567` 複審 PASS，無 P0/P1；done/complete |
| 2026-10-30 06:16:46 UTC | PT04-09 | `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`；`RUN_ID=pt04-closeout scripts/ci/run-integration.sh`；`scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"`；`scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"`；`cargo fmt --all --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace`；`cargo build --workspace --tests`；`gh run view 41011364559 -R gitmono-dev/orion2` | 全部退出碼 0。八個 server target 全部 passed 大於 0、failed 等於 0；closeout integration、隔離與 evidence 全數通過；遮罩測試通過；全量無失敗；遠端 `completed / success`，headSha `0b8680fd834d18d5073b6df26ebe509387e3cd4d`；測試資源已清理 | 已推送程式提交 `0b8680f` 並完成文件收口；Codex review `01a18b5b-4be9-7cf2-a6c2-70cb24e15070` PASS，無 P0/P1；done/complete |

## 完成判据

- [x] 所有任务卡满足 `G-*`，粒度审计表已填。
- [x] 实施顺序里的六十二张卡均为 `Lifecycle=done` 且 `Acceptance=complete`。
- [x] 每张卡的 Verification 已运行，结果写在上表。
- [x] 收口全量已跑：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。
- [x] `http`、`ws`、`ws_ack`、`ws_output`、`sse`、`targets`、`janitor`、`app_state` 的 ignored 测试在 CI 中 passed 大于 0，failed 等于 0。
- [x] 全量或集成暴露的失败已修复，或已用基线复现登记。
- [x] `docs/api/orion-v1.md`、`docs/operations/server.md`、`docs/operations/ci.md` 和 snapshot 已更新。
- [x] 每张卡的 revert 路径可用；测试对象已由 RUN_ID teardown 删除。
- [x] review 最终为 `PASS`，P0/P1 已关闭。
- [x] 本计划未新建证据目录或证据文件。
- [x] `plan-long.md` 的 PT-04 在 D 组成功后为已实现，并只链接本文件。

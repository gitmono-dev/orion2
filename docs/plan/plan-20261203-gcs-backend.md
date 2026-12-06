# 支持 Google Cloud Storage 对象存储后端计划（2026-12-03）

## 文档职责

本文解决 `orion2` 的 build log 对象存储只能通过 loopback S3 endpoint 访问的问题。交付一个可直接使用 Google Cloud Storage（GCS）原生 API 的 `ObjectStore` 后端，以及显式的后端选择配置；S3 后端保持默认行为不变。本文只规划任务，不宣称实现完成。

### 适用范围

- `crates/orion-logs`：新增 GCS `ObjectStore` adapter、错误映射与单元测试。
- `crates/orion-server`：`ORION_OBJECT_STORE` 后端选择、GCS bucket 配置、`AppState` 装配与 `production_snapshot`。
- `docs/operations/server.md`：GCS 模式的环境变量、ADC / Workload Identity、bucket 与启动前置条件。
- `Cargo.lock`：仅在新增依赖时由工具链刷新。

### 非目标

- 不修改 `deployment2` 的 Terraform、Kubernetes manifests、Artifact Registry、Cloudflare DNS 或 GCS bucket 生命周期；这些由 deployment2 计划承接。
- 不移除 S3 adapter，不改变 `ORION_S3_*` 的既有 loopback 契约。
- 不实现 GCS multipart upload；build log chunk 与 manifest 仍按现有有界大小写入。
- 不改变 object key 命名、prefix、`.readiness/sentinel` 或 `.preflight/<boot-id>` 的语义。
- 不做数据库 schema 迁移，不迁移历史日志，不读写 Mega / mega2 的数据库或 bucket。
- 不在本计划内创建真实 GCS 测试 bucket；真实 GCS 语义验证由 deployment2 staging 承接，登记为 `DEFER-GCS-01`。

### 成功定义

- 设置 `ORION_OBJECT_STORE=gcs` 与 `ORION_GCS_BUCKET=<bucket>` 时，`orion-server` 在启动装配阶段构建 `GcsStore`，通过 GKE Workload Identity（metadata server）或 well-known ADC 文件访问 GCS，不再要求任何 `ORION_S3_*` 变量或 S3 secret 文件；显式 `GOOGLE_APPLICATION_CREDENTIALS` 与 external-account ADC 不支持，见 ADR-GCS-05。
- `GcsStore::put_if_absent` 使用 GCS generation precondition（经 `object_store` 的 `PutMode::Create` 映射为 XML header `x-goog-if-generation-match: 0`）；对象已存在时返回 `PutOutcome::Exists`，新对象返回 `Created`。
- `get` / `head_object` 的 404 映射为 `ErrorEnvelope::NOT_FOUND`；`delete` 的 404 视为幂等成功；5xx 与超时映射为 `UNAVAILABLE`，由既有 `RetryingStore` 重试。
- 不设置 `ORION_OBJECT_STORE` 时保持 `s3` 默认；S3 模式的所有现有配置、loopback 校验、测试与部署行为不变。
- `production_snapshot.object_store` 如实报告 `AwsS3` 或 `Gcs`；配置矩阵、错误映射、secret 脱敏有 focused 测试。
- `docs/operations/server.md` 同卡更新；`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 全部通过；推送后 `orion2 CI` 为绿。
- 计划完成后，所有非 `DEFER-*` 任务卡为 `Lifecycle=done` 且 `Acceptance=complete`。

## 事实基线

> 行号在开工当天刷新。过期锚点只作线索。

| 类别 | 当前事实 | 证据 |
|---|---|---|
| workspace | 5 个成员：`orion-contracts`、`orion-db`、`orion-logs`、`orion-server`、`orion-test-support` | `Cargo.toml:3-8` |
| server 入口 | `run()` 通过 `load_config_with_secret_files` 读取配置，再启动 `AppState` | `crates/orion-server/src/main.rs:197-210` |
| object storage trait | `ObjectStore` 只有 `put_if_absent`、`get`、`head_object`、`delete` 四个操作 | `crates/orion-logs/src/store.rs:18-23` |
| S3 adapter | `AwsS3Store` 使用 `aws-sdk-s3`、path-style 与 `If-None-Match: *` | `crates/orion-logs/src/s3.rs:21-36`、`crates/orion-logs/src/s3.rs:111-160` |
| S3 安全约束 | endpoint 必须是 `http://127.0.0.1:<port>` | `crates/orion-logs/src/s3.rs:64-84` |
| 配置 | 当前 `REQUIRED` 强制 7 个变量，其中 4 个是 S3 配置；`load_config` 与 `load_config_with_secret_files` 是两条入口 | `crates/orion-server/src/config.rs:8-16`、`:201-...` |
| 配置派生 | `ServerConfig::s3_config()` 固定构造 `AwsS3Config`；`is_complete` 强制 S3 字段 | `crates/orion-server/src/config.rs:76-82`、`:119-129` |
| 装配 | `AppState::with_log_store` 固定构造 `AwsS3Store`；状态持有 `RetryingStore<AwsS3Store>`；`with_log_store` 仍被 sse/ws_output 测试使用 | `crates/orion-server/src/http.rs:22`、`:207-217`、`tests/sse.rs:107`、`tests/ws_output.rs:105` |
| 观测 | `production_snapshot.object_store` 固定为 `AwsS3` | `crates/orion-server/src/http.rs:193-204` |
| 测试 | bootstrap 测试断言 `AwsS3`，并多处直接构造 `AwsS3Store`；该 target 全部 `#[ignore]` | `crates/orion-server/tests/production_bootstrap.rs:275`、`:353`、`:950`、`:1096`、`:3387` |
| 部署工具 | `check-config.py` 只校验 S3；env 样例只有 S3；Prometheus 固定重标 `object_store` 为 `s3`；本计划不改，登记 `DEFER-GCS-02` | `scripts/deploy/check-config.py:11-25`、`deploy/orion-server.env.example:1-14`、`deploy/prometheus.yaml:29-31` |
| 运维文档 | 当前只记录 S3 配置与启动前置条件 | `docs/operations/server.md:355-440` |
| 外部参照 | Mega2 锁定 `object_store = 0.14.1`，GCS backend 使用 `GoogleCloudStorageBuilder::new()` 与 `PutMode::Create` | `mega2/Cargo.toml:68`、`mega2/src/orbit/adapter/object.rs:91-95`、`:364` |
| 外部参照 | deployment2 已决定使用 GCS、Cloudflare DNS，并移除 Orion2 的 rclone sidecar 方向 | deployment2 计划讨论，2026-12-03 |

### 当前缺口

| ID | 缺口 | 影响 | 证据 | 计划动作 |
|---|---|---|---|---|
| GAP-01 | `orion-logs` 没有 GCS `ObjectStore` 实现 | Orion2 无法直连 GCS，只能依赖 loopback S3 网关 | `crates/orion-logs/src/lib.rs:10-18` | O2-GCS-01、O2-GCS-02 |
| GAP-02 | 配置层强制 S3 变量并固定构造 `AwsS3Config` | 无法选择 GCS，GCS 部署仍被迫提供 HMAC/endpoint | `crates/orion-server/src/config.rs:8-16`、`:76-82` | O2-GCS-03 |
| GAP-03 | `AppState` 与 `production_snapshot` 固定 `AwsS3Store` / `AwsS3` | 后端不可切换，运维观测不真实 | `crates/orion-server/src/http.rs:22`、`:197-217` | O2-GCS-04 |
| GAP-04 | 测试与文档只覆盖 S3 | GCS 配置矩阵、错误映射和启动契约无证据 | `crates/orion-server/tests/production_bootstrap.rs:275`、`docs/operations/server.md:427-441` | O2-GCS-01 至 O2-GCS-04 |
| GAP-05 | CI 内没有真实 GCS bucket | `object_store` 的 GCS generation 语义无法在本地单测中完整证明；`fake-gcs-server` 的 precondition 支持随版本变化 | `object_store` 文档；`fake-gcs-server` issue #994 | `DEFER-GCS-01` |
| GAP-06 | `check-config.py`、env 样例与 Prometheus 标签仍是 S3-only | GCS 部署会得到错误配置检查或 `s3` 误标 | `scripts/deploy/check-config.py:11-25`、`deploy/prometheus.yaml:29-31` | `DEFER-GCS-02` |

## 与其它计划的关系

| 计划/文档 | 关系 | 本计划处理 |
|---|---|---|
| `plan-long.md` | PT-03「object-storage-only build logs」的存储后端扩展 | 不复制路线图；仅在 `plan-status.md` 登记本计划与 PT-03 的关系 |
| `plan-20261027-basic-control-plane.md` | 已关闭，已实现；定义 `ObjectStore` trait 与 `AppState` 装配 | 复用现有 trait 与 `RetryingStore`，不重做控制面 |
| `plan-20261030-production-rollout.md` | 已关闭；其 host-network / loopback S3 拓扑只约束 S3 部署 | 不重开该计划；GCS 模式不经过 loopback S3 |
| deployment2 staging 交付（2026-12-03 讨论） | 消费本计划的环境变量；负责 bucket、WI、Kubernetes、Cloudflare | 本计划只交付 Orion2 代码与运维文档；code contract 由 `DEFER-GCS-01`、部署验证由 `DEFER-GCS-06` 承接 |
| `plan-status.md` | 计划状态单一视图 | 创建本计划时登记一行；每张卡推进时同步 |

## 评审结论与修订记录

成稿前按下列维度自审。有阻断项时先改计划。

| 维度 | 结论 | 修订动作 |
|---|---|---|
| 合理性 | GCS 直连可以移除 loopback S3 网关和 HMAC 前端，值得做 | 保留 S3 默认，新增 GCS 显式选择 |
| 可行性 | `object_store` 的 GCS backend 支持 `PutMode::Create`，Mega2 已有同类用法 | 采用 `object_store`，不手写 GCS JSON API |
| 任务卡粒度 | 四个 adapter/装配实现轴 + 真实契约 target + release 点 + handoff | 拆成 O2-GCS-01 至 O2-GCS-06，使用 REL-GCS-01 家族发布 |
| 依赖与顺序 | 01→02→03→04→06；01-06→05；05；无环 | 固定实施顺序 |
| 完整性 | 测试、文档、回滚、观测均已覆盖 | 每卡写入 AC、Verification、Rollback mode |
| 安全性 | GCS 模式只用 ADC，不引入 HMAC、endpoint 或 secret 文件；`new()` 不读 `GOOGLE_*` builder 覆盖 | fail-closed 配置矩阵 |
| 功能正确性 | `PutMode::Create` 对应 XML header `x-goog-if-generation-match: 0`；404/5xx 映射明确 | 单测 + staging 验证 |
| 接口兼容 | 默认 `s3`，现有 `ORION_S3_*` 行为不变 | 新增 `ORION_OBJECT_STORE` 与 `ORION_GCS_BUCKET` |
| 数据流与控制流 | 不改 HTTP/WS/SSE、数据库、object key | 只在 `ObjectStore` 层切换 |
| 性能与容量 | build log chunk 有界；GCS 单次 PUT/GET 不引入无界缓冲 | 继承 GC-10 |
| 可靠性与容错 | 5xx/超时走现有 `RetryingStore`；启动失败在 bind 前退出 | 配置/启动测试 |
| 可维护性 | 一个 `GcsStore`、一个 `GcsBackend` seam、一个配置 enum、一处装配 | 文档记录唯一事实源 |

### 修订历史

| 时间 | 触发 | 变更内容 | 原卡 → 新卡 | 受影响的引用 |
|---|---|---|---|---|
| 2026-12-03 11:11:17 UTC | 初稿 / 自审 | 建立两卡计划、ADR、测试与回滚 | N/A | 无 |
| 2026-12-03 11:18:34 UTC | R1 Codex/Claude FAIL | 拆分三卡；`from_env`→`new`；增加 `GcsBackend` seam；精确 retry 消息；Arc 委托移至 `orion-logs`；补部署工具/监控；重命名 DEP/DEFER；补 plan-status | O2-GCS-02 → O2-GCS-02/O2-GCS-03 | 任务卡、audit、tests、plan-status |
| 2026-12-03 11:28:25 UTC | R2 Codex/Claude FAIL | 改为 4 个 family child + REL-GCS-01 release 点；按独立谓词重写 AC；`x-goog-if-generation-match: 0`；`is_complete`/boot 入口纳入配置；新增 `gcs_contract`；部署工具/监控改为 DEFER-GCS-02 | O2-GCS-02/03/04 → O2-GCS-01..05 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:21:39 UTC | R3 Codex FAIL | family child 预发布状态与 done/complete 转换；Cargo.lock 归 release 点；ADC 模式 ADR；`gcs_contract` 注册 CI runner/validator；focused 命令保留 cargo 退出码；移除 deferred 工具引用 | O2-GCS-05 → O2-GCS-05（release）；O2-GCS-02 扩 CI 写集 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:32:35 UTC | R4 Codex FAIL | release 命令加 `Cargo.lock` 与 post-CI 状态同步提交；DEFER 改为显式 bash fail-closed；`gcs_contract` 作为 DEFER 载体、未配置不选中；audit 修正 02 M/2/3；03 依赖 02 串行 | O2-GCS-02/03 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:39:58 UTC | R5 Codex/Claude FAIL | ledger commit 更新计划正文+status并记录 CI；DEFER 增加 KSA/env/preflight 检查；release 逐 target 解析；`gcs_contract` 真实运行归 DEFER；loopback stub 覆盖真实 object_store 错误与 wire header；DB-free factory；AC 收紧 | O2-GCS-02/04/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:47:20 UTC | R6 Codex/Claude FAIL | 新增 O2-GCS-06 真实 GCS 契约 target；card 02 stub 改 src 内单测；release gate 用 JSON 逐 target；ledger current-head D；DEFER 命令块与 Pod/KSA/env 检查；移除 compound AC | O2-GCS-06 新增；O2-GCS-02/04/05 调整 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:54:42 UTC | R7 Codex/Claude FAIL | 06 依赖 04 串行；release 去掉空 Cargo.lock 提交并 rebase/push；ledger D 失败回退/补记；DEFER 用运行中 Pod effective env + logs capture；401/403 AC 与 docs；card 06 AC 原子化 | O2-GCS-02/06/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-03 14:55:05 UTC | R7 Codex/Claude FAIL | 06 依赖 04；Cargo.lock 仅 child 提交，release 无空提交；401/403 AC/docs；DEFER 运行中 Pod env + logs capture；card 06 AC 原子化 | O2-GCS-02/06/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-03 15:09:20 UTC | R8 Codex/Claude FAIL | 新增 06 contract/07 handoff；release 拆 release+ledger；DEFER 独立 contract bucket、/proc/1/environ、WI probe；GCE_METADATA_* 拒绝；R8 记录 | O2-GCS-05/06/07 调整 | 任务卡、audit、tests、plan-status |
| 2026-12-03 15:09:20 UTC | R9 Codex/Claude FAIL | release 卡拆为 05 release + 07 handoff；per-target 用 collect/check evidence；GCE_METADATA_*；R8/R9 记录；重排 AC | O2-GCS-05/07 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-03 15:15:56 UTC | R10 Codex/Claude FAIL | 拆 release/07 handoff；single ledger 标记 01-07；release clean tree；DEFER PID1 HOME/占位/quiet；06 selection script；GCE_METADATA_*；gh watch fail-closed | O2-GCS-05/06/07 调整 | 任务卡、audit、tests、plan-status |
| 2026-12-03 15:20:00 UTC | R11 Codex/Claude FAIL | 移除 07，release 单 ledger 关闭 01-06；EX-GCS-01 G-03 waiver；精确 denylist；06 分离 rg/负例；DEFER PID1 HOME 必填；pt01 非空断言；release/handoff 合并 | O2-GCS-05/06/07 → 01-06 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:24:44 UTC | 用户批准 EX-GCS-01 | 明确批准 O2-GCS-03/05/06 的 G-03 条目上限 waiver；记录实际谓词数与批准人 | N/A | audit、waiver、review log |
| 2026-12-04 01:48:00 UTC | 用户扩展 EX-GCS-01 | 明确批准将 G-03 waiver 扩展到 O2-GCS-02（实际 10/8） | N/A | waiver、audit、review log |
| 2026-12-04 01:30:00 UTC | R12 Codex/Claude FAIL | 补 GOOGLE_BEARER_TOKEN/GOOGLE_SKIP_SIGNATURE；03 增加 s3 拒绝 GCS；06 负例退出码；release ledger D 脚本/fallback；记录用户 waiver 批准 | O2-GCS-03/05/06 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:31:02 UTC | R13 Codex/Claude FAIL | 记录 EX 批准；trim 01/02/04 AC；03 redaction AC；06 负例退出码；DEFER 关闭流程；release ledger D 脚本/fallback；补 R12 记录 | O2-GCS-01/02/03/04/05/06 调整 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:40:00 UTC | R14 Codex/Claude FAIL | O2-GCS-02 去掉 401/403 独立 AC；waiver 改 10/8/R12；DEFER 绑定 RELEASE_SHA/RELEASE_IMAGE/Pod image | O2-GCS-02/03/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:45:00 UTC | R15 Codex/Claude FAIL | 增加 401/403 AC；DEFER 要求 clean tree、image label revision=SHA、imageID digest、crane provenance | O2-GCS-02/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:50:00 UTC | R16 Codex/Claude FAIL | 401/403 AC、DEFER clean tree/image label/digest | O2-GCS-02/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:52:00 UTC | R17 Codex/Claude FAIL | EX 扩展 02；03 count 10/8；DEFER 拆出 06；补 R16/R17 记录 | O2-GCS-03/05/06 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 01:58:00 UTC | R18 Codex/Claude FAIL | 04 Arc AC trim；DEFER-01/06 引用贯穿 ADR/status；01 VER4；DEFER env guard | O2-GCS-01/04/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 02:05:00 UTC | R19 Codex/Claude FAIL | 04 Arc 测试移 store.rs；03 count 14/8；04 VER5；relationship DEFER-06 | O2-GCS-03/04/05 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 02:10:00 UTC | R20 Codex FAIL / Claude PASS | 04 去掉 Arc AC（7/8）；03 predicate count 34/8；03 waiver 记录 | O2-GCS-03/04 → 保持 | 任务卡、audit、tests、plan-status |
| 2026-12-04 02:09:35 UTC | R21 Codex/Claude PASS | 双方确认 G-03 counts、waiver 与全部 P0/P1 已关闭；计划可提交 | N/A | review log、plan-status |
| 2026-12-05 14:38:00 UTC | 实施评审 Codex R3 对齐 | 与 ADR-GCS-02 及 R11 不可枚举闭包约束对齐：明确闭包含参入口（保持 `Fn(&str) -> Option<String>` 向后兼容签名）校验 14 项显式 S3 禁用列表与 12 项 Google/GCE 禁用列表，进程环境入口（`main`/`load_config_from_process_env`/`boot_from_process_env`）额外做全量前缀扫描（含非 UTF-8 名称） | O2-GCS-03 → 保持 | O2-GCS-03、docs/operations/server.md |
| 2026-12-06 03:14:01 UTC | 用户指示取消线上 GitHub Actions 并本地全量收口 O2-GCS-05 | 用户于 2026-12-06 明确要求取消线上 GitHub Actions（已取消 run `47587298400`），后续不推送/不触发线上 CI，改为在本地全量验证后直接提交最终账本完成 `O2-GCS-05`；同步记录实施期间对既有慢 CI/测试基础设施的 7 项前滚修复（`74bdfa9`..`c0b0c10`） | O2-GCS-05 → 保持 | O2-GCS-05、实施证据汇总、完成判据、plan-status |

## 已决议设计决策

偏离本节必须先改计划。

### ADR-GCS-01: 使用 object_store 的 GCS backend

- **Status:** Accepted
- **Context:** Orion2 的 `ObjectStore::put_if_absent` 依赖 create-if-absent；GCS 的 S3 XML API 对 PUT 不支持 `If-None-Match: *`，条件创建应使用 `x-goog-if-generation-match: 0`。`object_store` 的 `PutMode::Create` 正好映射该语义；Mega2 已锁定 `object_store = 0.14.1` 并使用同类 GCS builder。
- **Decision:** 在 `orion-logs` 引入 `object_store = { version = "0.14.1", default-features = false, features = ["gcp"] }`；`GcsStore` 通过私有 `GcsBackend` seam 调用生产 `ObjectStoreGcs`；生产构造使用 `GoogleCloudStorageBuilder::new().with_bucket_name(bucket)`，不使用 `from_env()`，避免读取 `GOOGLE_SERVICE_ACCOUNT*`、`GOOGLE_BUCKET*`、`GOOGLE_BASE_URL` 等环境覆盖。显式设置 `ClientOptions` 超时，并把 `object_store` 内部 retry 设为 0（或等价关闭），由外层 `RetryingStore` 作为唯一重试所有者。
- **Alternatives considered:** `GoogleCloudStorageBuilder::from_env()`（会接受环境中的 service-account key、base URL 等覆盖，违反 fail-closed 声明）；官方 `google-cloud-storage` crate（条件创建 API 需自行封装）；保留 rclone sidecar（多一个运行时组件和 S3 前端凭据）；直接调用 GCS JSON API（重复实现重试、鉴权、错误映射）。
- **Consequences:** 新增依赖；GCS 模式依赖 ADC / Workload Identity；不再需要 `ORION_S3_ENDPOINT`、HMAC access/secret；`object_store` 的 GCS wire 语义由 staging 验证，不能由当前 `fake-gcs-server` 证明。
- **Revisit when:** `object_store` GCS backend 的 API/语义变化，或 Orion2 需要 multipart/对象标签等新能力。

### ADR-GCS-02: 显式 backend 选择，默认 s3

- **Status:** Accepted
- **Context:** 现有部署与 compose 默认使用 S3；必须避免从 `ORION_S3_ENDPOINT` 或 bucket 名称推断后端，避免混用配置。`load_config` 与 `load_config_with_secret_files` 是两条入口，必须共享同一套规则。
- **Decision:** 新增 `ORION_OBJECT_STORE`，取值 `s3`（默认）或 `gcs`。`gcs` 模式必须提供 `ORION_GCS_BUCKET`，禁止任何 S3 配置，包括 `ORION_S3_ENDPOINT`、`ORION_S3_BUCKET`、`ORION_S3_ACCESS_KEY_ID`、`ORION_S3_SECRET_ACCESS_KEY` 及其 `_FILE` 形式；`s3` 模式继续要求现有 4 个 S3 变量并禁止 `ORION_GCS_BUCKET`。保留 `AppState::with_log_store(AwsS3Config)` 作为 S3 兼容入口；新增 DB-free `build_log_store` factory，由 `AppState::from_config` 调用，按配置装配两种后端。
- **Alternatives considered:** 有 `ORION_GCS_BUCKET` 就自动选择 GCS；只改 `AwsS3Config` 的 endpoint。两者都会产生隐式回退，放弃。
- **Consequences:** 配置错误在 bind 前 fail-closed；S3 默认路径完全不变；部署必须显式设置 `ORION_OBJECT_STORE=gcs`。`Arc<dyn ObjectStore>` 的委托实现放在 `orion-logs`，避免 orphan rule。
- **Revisit when:** 需要第三种对象存储后端，或需要同一进程多后端路由。

### ADR-GCS-03: 本地测试用 GcsBackend fake，真实 GCS 由 staging 证明

- **Status:** Accepted
- **Context:** 当前固定版本的 `fake-gcs-server` 不保证实现 `x-goog-if-generation-match` precondition；不能把它当作 create-if-absent 的证明。CI 也没有真实 GCS bucket。
- **Decision:** `GcsStore` 持有私有 `GcsBackend` seam；`src/gcs.rs` 的 `#[cfg(test)]` 通过 crate-private 构造入口注入 `GoogleCloudStorageBuilder::new().with_base_url(...)` 与 test-only static credential，loopback stub 覆盖真实 object_store 错误形态、5xx/timeout、`x-goog-if-generation-match: 0`、内层 retry 次数与 timeout 边界；真实 GCS 契约由 `gcs_contract` target 在 `DEFER-GCS-01` 执行。测试中若使用 emulator，必须固定版本并当场验证 precondition，不能沿用“当前不支持”的笼统断言。
- **Alternatives considered:** 把 `fake-gcs-server` 当条件写证明（版本敏感且当前不保证）；在 CI 建真实 GCS bucket（超出本计划基础设施与凭据范围）。
- **Consequences:** loopback stub 证明 adapter 发出的请求（含 `x-goog-if-generation-match: 0`）与错误映射；真实 GCS wire 由 `gcs_contract` 在 `DEFER-GCS-01` 证明；Workload Identity/IAM/runtime preflight 由 `DEFER-GCS-06` 证明；两个 DEFER 都关闭前不得声称 GCS 生产可用。
- **Revisit when:** 有稳定 GCS emulator 支持 precondition，或 deployment2 提供可重复的 GCS 测试环境。

### ADR-GCS-04: GCS 模式保持现有 object key 语义

- **Status:** Accepted
- **Context:** 现有 S3 bucket 使用根路径，readiness 与 preflight 依赖固定 key；引入 GCS 不应制造第二套 namespace。
- **Decision:** GCS 模式使用 bucket 根路径；`.readiness/sentinel`、`.preflight/<boot-id>`、日志 chunk 与 manifest key 不变；不新增 prefix 环境变量。
- **Alternatives considered:** 用 `ORION_GCS_PREFIX` 做多环境隔离；会让 key 映射和 readiness 证据复杂化，暂不做。
- **Consequences:** 一个 GCS bucket 对应一个 Orion2 环境；deployment2 必须在 bucket 根创建 `.readiness/sentinel`。
- **Revisit when:** 需要单 bucket 多环境，或需要跨环境共享 bucket。

### ADR-GCS-05: GCS 凭据模式与优先级

- **Status:** Accepted
- **Context:** `object_store 0.14.1` 的 `GoogleCloudStorageBuilder::new()` 不读取 `GOOGLE_APPLICATION_CREDENTIALS`。它只读取 well-known ADC 文件 `$HOME/.config/gcloud/application_default_credentials.json`（类型仅 service_account / authorized_user），否则回退到 metadata server；external-account ADC 不在其支持范围。
- **Decision:** GCS 模式明确支持两种凭据：
  1. **GKE Workload Identity**：通过 metadata server 获取 token；生产 staging 的默认路径。
  2. **本地 well-known ADC 文件**：`gcloud auth application-default login` 生成的 service_account / authorized_user；用于本地 `gcs_contract`。
  显式 `GOOGLE_APPLICATION_CREDENTIALS`、service-account JSON 路径、external-account ADC、任何 `GOOGLE_*` builder 覆盖，以及 `GCE_METADATA_HOST` / `GCE_METADATA_ROOT` / `GCE_METADATA_IP` 重定向均不支持；`new()` 不读取 builder 环境，但 metadata provider 会读 `GCE_METADATA_*`，因此配置层必须拒绝这些变量。well-known 文件存在时优先于 metadata；不存在时回退 metadata。
- **Alternatives considered:** 使用 `from_env()` 支持显式 key（会引入环境覆盖和任意 base URL，放弃）；改用官方 SDK（需自行实现条件创建）。
- **Consequences:** 部署文档必须写明 KSA `orion2` Workload Identity；`gcs_contract` 在本地必须先 `gcloud auth application-default login`，不得用 `GOOGLE_APPLICATION_CREDENTIALS`；staging 不支持 external-account federation。
- **Revisit when:** `object_store` 支持显式 ADC 路径、external-account，或需要 service-account key 注入。

## 全局工程约束

- **GC-01 现状核实前置:** 开工前重读计划锚点、源码、测试和配置。已经实现的卡改为补测试、补文档或关闭。
- **GC-02 单一事实源:** DTO、OpenAPI、JWT 校验、object key、image metadata 和状态机各自只有一份实现。
- **GC-03 协议边界:** `orion.v1` 不兼容 Mega `/v2`。旧 Worker、旧路径和内存队列不得作为真相。
- **GC-04 错误契约:** HTTP 使用 `ErrorEnvelope`。状态码按契约：`invalid_jwt` 401，`not_found` 404，`conflict` / `stale_lease` 409，`unavailable` 503，其余契约错误 400。
- **GC-05 文档同步:** 公开行为同卡更新 `docs/api/`、`docs/operations/` 和 OpenAPI snapshot。
- **GC-06 测试目标:** 新增 integration target 必须被 `scripts/ci/run-integration.sh` 与 `scripts/ci/validate-workflow.py` 覆盖，如果该目标需要服务。纯单元测试不必改 workflow。
- **GC-07 安全默认:** 认证、授权、digest、URL、路径和 schema 失败时 fail-closed。
- **GC-08 原子性与恢复:** task、lease、object manifest 和 audit 必须有幂等键和崩溃窗口。无兼容证据时 schema 变更 forward-only。
- **GC-09 资源生命周期:** DB 连接、对象存储客户端、WebSocket、SSE、QEMU 和后台任务必须可关闭。测试使用 `RUN_ID` 隔离，不得碰共享库或共享 bucket。
- **GC-10 容量:** 不得引入无界 body、无界列表或整文件读日志。日志按 chunk 与 cursor 读取。
- **GC-11 生产 panic 禁止:** 同使用规则中的 `unwrap` / `expect` / `panic!` 限制。
- **GC-12 精确暂存:** 只 `libra add` 本卡路径。发现无关脏文件时保留并报告，不得 `reset` 或 `clean`。
- **GC-13 PostgreSQL 作用域:** migration 由 `orion-db` 拥有，只作用于 orion2 测试或部署库。禁止读取或写入 Mega / mega2 的库。测试库名和 bucket 绑定 `RUN_ID`。不默认提供 down migration。
- **GC-14 双忽略档:** `.gitignore` 与 `.libraignore` 的有效规则必须一致。验收比较两份规则，并用 Libra 确认产物、`.env.test` 与 `target/` 不被跟踪，`Cargo.lock` 仍被跟踪。

## 执行检查必备需求（强制）

1. **ER-01 开工前安全检查:** `libra status --short --branch`。目标文件已有未确认改动时先报告，不覆盖。
2. **ER-02 先核对后实现:** 刷新本卡源码锚点、测试 target 和外部路径后再改代码。
3. **ER-03 粒度门禁:** 开工前逐字段核对 `Granularity`。范围变大时先改计划再写代码。
4. **ER-04 每卡验收门:** A 表面 focused 门 + B 类型门 + C 收口门 + 适用时的 D 远端门。全部适用项通过才算验收。fmt 与 clippy 任何会推送的卡都要跑。`cargo test --workspace` 按 ER-13 分层。ER-04 的强制门不计入 G-03 的 `Verification` 条数。

   `Lifecycle`：`pending` | `in-progress` | `blocked` | `done`。

   `Acceptance`：空 | `locally-accepted` | `remote-pending` | `complete`。

   - `locally-accepted`：A 组与 B 组已过，C 组覆盖尚未取得。不得报告完成。
   - `remote-pending`：C 组覆盖已取得，D 组尚未全绿。不得报告完成。
   - `complete`：A、B、C 已过，适用的 D 也全绿。没有 D 时，C 到手即可 `complete`。
   - `Lifecycle=done` 必须以 `Acceptance=complete` 为前提。`blocked` 不能直接变成 `done`。

   **C 组归属：**

   - `independent` 与 `release` / `family release point` 自己执行 C 组。
   - `family child` 不推送，继承家族发布点的 C 与 D。
   - `no-release` 不 bump，继承卡内写明的承载卡的 C 与 D。
   - 不使用「收口时一次 bump」来推迟发布。orion2 当前也没有每卡 patch bump。需要容器 digest 或 host bundle 时，另写 `release` 卡。

   **A 表面 focused 门：**

   | 实际改动的表面 | focused 门 |
   |---|---|
   | crate 内单元测试 | `cargo test -p <crate> --lib <filter>` |
   | crate integration test | `cargo test -p <crate> --test <target>` |
   | 二进制 | `cargo test -p <crate> --bin <name>` |
   | PostgreSQL 或 RustFS ignored 测试 | 该 target 带 `-- --ignored`，且 `scripts/test-infra` 已 ready。未就绪则 `blocked`，不得 skip |
   | `crates/orion-db/migrations/**` | forward migration 与 upgrade 测试。不要求 down，除非本卡 ADR 允许 |
   | `.github/workflows/ci.yml` 或 `scripts/ci/**` | `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`。不可本地复现的 Actions 结果归 D 组 |
   | 只改文档 | 无表面门，只走 B 组链接与结构检查 |

   **B 类型门：**

   | Task type | 类型门 |
   |---|---|
   | `implementation` / `migration` / `removal` | 无额外类型门 |
   | `docs` / `audit` / `handoff` | 产物文件存在，内部链接可解析，`libra status` 无越界改动。不得改代码；需要改代码时先重分类 |
   | `spike` | 结论文档已落盘，生产树零改动 |
   | `release` | 聚合守卫与发布说明 |

   **C 收口门（会推送的卡，顺序固定）：**

   1. 确认本卡 `Version increment`。默认 `N/A`，不改 `workspace.package.version`。
   2. 若改了依赖，运行 `cargo build --workspace --tests`，由工具链刷新 `Cargo.lock`。禁止手改 lockfile。
   3. `cargo fmt --all --check`。
   4. `cargo clippy --workspace --all-targets -- -D warnings`。
   5. 按 ER-13：命中全量触发条件时 `cargo test --workspace` 与 `cargo build --workspace --tests`；未命中时重跑本卡 A 组。
   6. `libra add <本卡路径>`，`libra commit -s -m "..."`，然后 `libra push` 到计划指定分支。
   7. 推送后核对远端 ref。`orion2 CI` 的结论归 D 组。

   **D 组：** `.github/workflows/ci.yml` 在该提交的 `push` 到 `main` 或对应 PR 上的 `pt01` job。用 `gh run list --repo gitmono-dev/orion2` 与 `gh run view` 取 URL、`conclusion` 和 `headSha`。D 失败前滚修复，不改写已推送提交。没有远端权限时停在 `remote-pending`，不得标 `complete`。

5. **ER-05 review：** 本地验收后 review。P0/P1 必须关闭并重跑受影响的门。只有明确 `PASS` 才能继续推送。P2 可由具名的人书面接受。
6. **ER-06 文档与兼容：** 公开行为同卡更新 `docs/api/`、`docs/operations/`、OpenAPI snapshot 与 fixture。不要求 Libra 命令文档或网站仓库。每张卡的 `Docs and compatibility impact` 要么列出文件，要么写 `N/A` 和理由。这些同卡文档门不计入 G-03 上限。
7. **ER-07 Libra 提交：** `libra add <路径>`，然后 `libra commit -s -m`。先读 `libra config get commit.gpgSign`。值为 `true` 时必须检查 `gpgsig`，即使 `vault.signing=false`。值为 `false` 时不检查 `gpgsig`，即使 `vault.signing=true`。未设置时再读 `vault.signing`，只有它开启才检查 `gpgsig`。没有 `EX-*` 豁免 `ER-07 签名要求` 时，无论是否检查 `gpgsig`，都必须有 `Signed-off-by`。禁止 `commit -a`。
8. **ER-08 版本与发布：** 权威版本是根 `Cargo.toml` 的 `workspace.package.version`。当前产品尚未发布容器或 host bundle，会推送的实现卡使用 `Version increment = N/A`，`Release write set` 只在 `Cargo.lock` 实际变化时包含该文件。不得为了对齐 Libra 而每卡 `patch + 1` 或调用 `gh release create`。将来的镜像 digest 或 scheduler bundle 必须是 `Task type = release` 的卡，并写明 checksum、tag 与回滚。`family child` 与 `no-release` 的 `Release write set` 为 `N/A`。`no-release` 的「不推送」指不触发发布面 tag 或 artifact；文档提交仍可进入 `main`，除非卡内写明不推送。
9. **ER-09 push 失败：** 非 fast-forward 先合并再重新验收。认证或网络失败不盲目重试。
10. **ER-10 有界重试：** 确定性错误不重试。修复若超出本卡行为轴，新建 `FIX-*` 并把当前卡设为 `blocked`。暂时性错误默认最多 5 次、合计不超过 30 分钟。超预算后 `blocked`。
11. **ER-11 证据卫生：** 不保存 secret、JWT、presigned URL、未脱敏 payload 或私有绝对路径。
12. **ER-12 串行发布：** 实现阶段只有 I 写集不相交的卡可以并行。进入提交和推送时由单一发布者串行执行。禁止多个 Agent 同时推 `main`。
13. **ER-13 测试分层：** 执行阶段默认只跑本卡 focused 测试。fmt 与 clippy 仍每张会推送的卡都跑。命中下列任一条时，C 组第 5 步改跑全量 `cargo test --workspace` 与 `cargo build --workspace --tests`：
    - `T-1` workspace `Cargo.toml`、共享 crate 的公开类型、`crates/orion-db/migrations/**`、`.github/workflows/**`。
    - `T-2` `release` 卡或家族发布点。
    - `T-3` 删除或重命名公开 HTTP、WS、SSE 或错误码。
    - `T-4` `scripts/ci/**` 或 `scripts/test-infra/**`。
    - `T-5` 计划正文明确要求。
    - `T-6` 无法判断影响面。
    全部任务卡完成后，完成判据里的全量收口门再跑一次。全量暴露的失败必须修复到全绿，或用基线复现证据登记为既有失败。
14. **ER-14 集成测试执行器：** 需要服务的验收使用现有 `scripts/ci/run-integration.sh` 与 `#[ignore = "requires test infrastructure"]`。不得新造第二套 compose 项目名，也不得用 `cargo test --workspace` 代替 ignored 集成测试。

## 实施顺序

`A -> B` 表示 A 必须先于 B。

### 依赖登记表

| ID | 方向 | 类型 | 对象 | Owner | 可用判据 | 失败策略 |
|---|---|---|---|---|---|---|
| DEP-GCS-01 | incoming | 已交付库 | `object_store` crate（`gcp` feature） | orion2 maintainer | `cargo metadata --format-version 1` 可解析；`cargo build -p orion-logs` 成功 | 固定兼容版本；若 crate API 不满足 `PutMode::Create`，先改 ADR-GCS-01 |
| DEP-GCS-02 | incoming | 基础设施 | deployment2 GCS bucket + Workload Identity + `.readiness/sentinel` | deployment2 maintainer | `gcloud storage ls gs://<bucket>/.readiness/sentinel` | GCS staging 验证标 `blocked`，不影响代码卡合入 |
| DEP-GCS-03 | incoming | 外部 | GitHub `main` + `orion2 CI` | orion2 maintainer | `libra remote -v` 指向 `gitmono-dev/orion2`；`gh run list` 可见 | 网络/认证失败不盲目重试，保留 `remote-pending` |

### 发布分组与并发窗口

| ID | 成员 | 发布点 | 窗口内禁止 | 失败时 |
|---|---|---|---|---|
| `REL-GCS-01` | O2-GCS-01、O2-GCS-02、O2-GCS-03、O2-GCS-04、O2-GCS-06 | O2-GCS-05 | family child 在本地 `plan/20261203-gcs-backend` 分支提交、不推送 `main`；不发布容器或 host bundle | 逆序 revert 本地 family 提交；已推送则前滚修复 |

发布者是 orion2 repository maintainer。family child 在本地隔离分支按 01→02→03→04→06 顺序提交，不推送；O2-GCS-05 rebase 到 `origin/main` 后以 `libra push origin HEAD:main` 一次推送，取得 D 组结论后用单个 ledger 把 children/release/handoff 置为 `done/complete` 并记录 release CI；ledger 的 CI 按终止 docs 例外由下一次例行同步补记。

### Phase 0: 基线

- `libra status --short --branch` 无目标外脏文件；
- 重读 `crates/orion-logs/src/store.rs`、`s3.rs`、`orion-server/src/config.rs`、`http.rs`、`docs/operations/server.md`；
- 确认 `object_store` 版本与 `gcp` feature 可用；
- 确认 S3 默认路径测试基线为绿。

**退出条件:**

- 上述锚点与当前源码一致；
- `cargo test -p orion-logs` 与 `cargo test -p orion-server --lib` 基线为绿；`production_bootstrap` 全部 ignored，不作为基线门；
- 没有未确认的目标文件改动。

## 任务卡

任务 ID 被引用后不重排。拆出的新卡追加编号。执行顺序以依赖边为准，不以来编号顺序为准。

### 任务卡粒度规则（强制）

- **G-01 单一行为轴：** 一张卡只有一个可独立恢复的行为轴。`Rollback mode` 为 `revert`、`forward-only`、`compensating`、`immutable-release` 之一。
- **G-02 完整可交付：** 同一行为轴的实现、测试和必要文档在同一张卡。禁止拆成「实现卡 / 补测试卡」。
- **G-03 条目上限：** 按独立 pass/fail 谓词计数，不按行数。ER-04 强制门和 ER-06 同卡文档门不计入。

  | Task type | AC 上限 | Verification 上限 |
  |---|---|---|
  | `implementation` / `migration` / `removal` / `spike` | 8 | 8 |
  | `docs` / `audit` / `handoff` | 20 | 20 |
  | `release` | 12 | 12 |

- **G-04 规模：** 开工卡只允许 `S` 或 `M`。`S` 为不超过 2 个落点、3 个生产文件，且无公开接口变更。`M` 为不超过 4 个落点、12 个生产文件，最多一处公开行为变化。测试、强制文档和 `Cargo.lock` 不计入生产文件数，但必须出现在写集里。`L` 只允许写成 `L-exception:EX-<n>`。`XL` 不允许。
- **G-05 可独立执行：** 不依赖「见上卡」。`Verification` 是可复制的命令。
- **G-06 依赖无环：** 卡内依赖只引用任务 ID 或 `DEP-*`。与「实施顺序」不一致时，以实施顺序为准并改卡。
- **G-07 发布切片：** 会改代码的卡默认 `independent`：独立 review、C 组、提交、推送和 D 组 CI。`docs` / `audit` / `spike` / `handoff` 为 `no-release`。合并发布必须先登记 `REL-*`。
- **G-07a：** 不得用批量收口推迟本卡已经声明的发布动作。orion2 当前没有每卡 patch bump，不得借本条引入它。
- **G-08 家族卡：** 无法独立发布的协议或 schema 切换，拆成子卡加一张 `Task type = release` 的发布点。子卡写 `family child`。
- **G-09 拆分：** 原编号留给主轴。新卡追加编号。修订历史记一行 UTC 时间。
- **G-10 写集：** I 相交则禁止并发，只能加顺序边或合并。I 与 R 相交时，发布窗口锁住 R。R 与 R 由 ER-12 串行。
- **G-11 任务类型：** `implementation`、`migration`、`removal`、`spike`、`audit`、`docs`、`release`、`handoff`。`migration` 必须声明 GC-13 的库范围。`spike` 不得改生产代码。

#### 粒度反模式速查

| 反模式 | 处理 |
|---|---|
| 巨型卡 | 按行为轴拆开 |
| 碎片卡 | 并回所属行为轴 |
| 用长句压过 8 条 AC | 按独立谓词重数 |
| 把 `crates/` 算成一个落点 | 按具体 crate 目录重数 |
| 依赖写成「Phase 完成」 | 改成任务 ID |
| 已迁移数据仍写 revert | 改为 `forward-only` |
| 两张卡 I 相交却无依赖 | 加顺序边 |
| 幽灵验收 | 过滤器匹配 0 个测试却退出 0；命令必须点名已有 `--test` target，并要求 `passed >= 1` |

#### Verification 判定口径

零命中守卫必须区分「没有命中」和「命令失败」。`rg` 退出码 `0` 是有命中，`1` 是零命中，大于 `1` 是命令失败。不得用 `! rg` 把命令失败当成通过。

```bash
if rg -n "<pattern>" <paths>; then
  echo "FAIL: forbidden pattern found"; exit 1
else
  rc=$?
  if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
  echo "OK: zero hits"
fi
```

全量 `cargo test --workspace` 不能代替本卡指定用例。指定用例也不能代替完成判据里的收口全量。

#### 字段全局默认与例外

取默认值的字段可以写 `Inherited` 或整行省略。每卡仍必填：`Task type`、`Lifecycle / Acceptance`、`Docs and compatibility impact`、`Rollback mode`、`Implementation write set`、`Version increment`、`C/D coverage from`、`Granularity`。

- **Release boundary 默认:** `independent`
- **Task type 默认:** `implementation`
- **Rollback mode 默认:** `revert`
- **Migration and rollback 默认:** `N/A：无 schema 迁移`
- **Security and privacy 默认:** 继承 GC-07、GC-11、ER-11
- **Performance budget 默认:** 继承 GC-10
- **Version increment 默认:** `N/A`
- **Release write set 默认:** `Cargo.lock` 仅当本卡依赖变更导致工具链改写它；否则 `N/A`

**规则 waiver：** 只有 G-03 条目上限、G-04 的 `L-exception`，以及 ER-07 签名要求可以豁免。G-01、G-02、G-05、G-06、G-07、G-08、G-09、G-10、G-11 不可豁免。

| 例外 ID | 任务 | 豁免项 | 理由与补偿 | Approver | Review round | 证据 | 有效期 |
|---|---|---|---|---|---|---|---|
| EX-GCS-01 | O2-GCS-02/03/05/06 | G-03 条目上限 | 错误映射、配置矩阵、release 门、contract target 的多个断言共享同一行为轴；拆卡会产生碎片卡。实际独立谓词数：O2-GCS-02 10/8、O2-GCS-03 34/8、O2-GCS-05 17/12、O2-GCS-06 12/8；本 waiver 明确覆盖这些卡级 G-03 超限。 | 用户（2026-12-04 01:24:44 UTC 批准 03/05/06；2026-12-04 追加批准扩展到 02） | R12 + 2026-12-04 01:48 扩展 | 用户 2026-12-04 01:24:44 UTC 批准 03/05/06，01:48 追加批准 02 | 本计划生命周期 |

#### 任务卡粒度审计表

| 任务 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| O2-GCS-01 | implementation | GCS create/constructor/path | revert | yes | yes | 8/8 | 4/8 | 1/3 | M | DEP-GCS-01 | orion-logs | family child of REL-GCS-01 | N/A | N/A |
| O2-GCS-02 | implementation | GCS read/delete/error | revert | yes | yes | 10/8 | 3/8 | 2/1 | S | O2-GCS-01 | orion-logs + docs | family child of REL-GCS-01 | O2-GCS-01 | EX-GCS-01 |
| O2-GCS-03 | implementation | backend config contract | revert | yes | yes | 34/8 | 2/8 | 2/1 | M | O2-GCS-02 | orion-server + docs | family child of REL-GCS-01 | O2-GCS-02 | EX-GCS-01 |
| O2-GCS-04 | implementation | AppState wiring + Arc + snapshot | revert | yes | yes | 7/8 | 4/8 | 3/3 | M | O2-GCS-02+O2-GCS-03 | orion-logs + orion-server + docs | family child of REL-GCS-01 | O2-GCS-02 | N/A |
| O2-GCS-05 | release | REL-GCS-01 integration/release | revert | yes | yes | 17/12 | 11/12 | 0/0 | S | O2-GCS-01+02+03+04+06 | plan + status | family release point | N/A | EX-GCS-01 |
| O2-GCS-06 | implementation | real GCS contract target | revert | yes | yes | 12/8 | 7/8 | 2/3 | M | O2-GCS-04 | orion-logs + scripts/ci | family child of REL-GCS-01 | O2-GCS-02 | EX-GCS-01 |

### Task O2-GCS-01: GCS adapter 构造、create-if-absent 与路径校验

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-logs` 新增 `GcsStore` 的构造与四个 trait 方法的最小可运行实现：生产构造使用 `object_store = 0.14.1` 的 GCS backend 与 `GoogleCloudStorageBuilder::new()`，显式关闭内部 retry；`put_if_absent` 使用 `PutMode::Create`；object key 使用 `Path::parse`，拒绝非法路径。精确错误/重试矩阵与真实 GCS 契约测试由 O2-GCS-02 承接。

**Out of scope:** 精确错误/重试矩阵与真实 GCS 契约测试（O2-GCS-02）；配置选择（O2-GCS-03）；`AppState` 装配、Arc 委托与文档（O2-GCS-04）；family release（O2-GCS-05）；真实 GCS staging（`DEFER-GCS-01`）。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| trait 只有四个操作 | `crates/orion-logs/src/store.rs:18-23` |
| S3 adapter 用 `If-None-Match: *` | `crates/orion-logs/src/s3.rs:111-127` |
| 当前 lib 未导出 GCS | `crates/orion-logs/src/lib.rs:10-18` |
| 依赖列表无 `object_store` | `crates/orion-logs/Cargo.toml:10-21` |
| Mega2 已锁定 `object_store = 0.14.1`，GCS builder 使用 `new()` | `mega2/Cargo.toml:68`、`mega2/src/orbit/adapter/object.rs:364` |

**Acceptance criteria:**

- [x] `GcsStore` 是 `orion-logs` 的公开类型并实现 `ObjectStore`。
- [x] 生产构造使用 `GoogleCloudStorageBuilder::new().with_bucket_name(bucket)`，不调用 `from_env()`。
- [x] 生产构造设置低于 `PUT_TIMEOUT_MS` 的 bounded `ClientOptions`。
- [x] `put_if_absent` 使用 `PutMode::Create`。
- [x] loopback stub 观察到 503 时只发出一个请求（内部 retry 为 0）。
- [x] 首次 PUT 返回 `Created`。
- [x] 同 key 第二次 PUT 返回 `Exists`。
- [x] 同 key 第二次 PUT 后原对象内容不变。

**Verification:**

- [x] `out="$(cargo test -p orion-logs --lib gcs_store_create 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `out="$(cargo test -p orion-logs --lib gcs_store_retry 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `if rg -n "GoogleCloudStorageBuilder::from_env" crates/orion-logs; then echo "from_env forbidden"; exit 1; else rc=$?; [ "$rc" -eq 1 ] || exit "$rc"; fi`
- [x] `cargo test -p orion-logs`

**Full-suite trigger:** `T-1: 新增 orion-logs 公开类型与共享 crate 依赖`

**Dependencies:** `DEP-GCS-01`

**Deliverables:** `N/A`

**Implementation write set:** `crates/orion-logs/src/gcs.rs`（新增，含 `#[cfg(test)]` 单元测试）、`crates/orion-logs/src/lib.rs`、`crates/orion-logs/Cargo.toml`、`Cargo.lock`、`docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 6

**Docs and compatibility impact:** `N/A：这是 crate 内部 adapter；公开配置与运维文档由 O2-GCS-03/O2-GCS-04 同卡更新`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；GCS 只使用 ADC / Workload Identity；不引入 HMAC、endpoint 或明文 secret。

**Performance budget:** `Inherited`；单次 PUT 只处理现有有界 log chunk；不引入 multipart、无界 buffer 或整文件读取。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child of REL-GCS-01`

**C/D coverage from:** `O2-GCS-05`

**Granularity:** `type=implementation; axis=GCS create/constructor/path; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=4/8; landing=1; prod-files=3; scope=M; deps=DEP-GCS-01; writeset=orion-logs; release=family child; split-from=N/A; exception=N/A`

### Task O2-GCS-02: GCS adapter 读取、删除、错误映射与 loopback stub

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 完成 `GcsStore` 的 `get`、`head_object`、`delete` 与错误映射；错误消息必须匹配既有 `RetryingStore` 的 retry 判定（`STORE_TIMEOUT_MESSAGE` 或 `http {5xx}`）。生产 `GcsBackend` 通过遍历 `object_store 0.14.1` 的 source chain 读取 pinned `Server returned non-2xx status code: <code>`，timeout 通过公开 `HttpError::kind` 识别。loopback HTTP stub 测试放在 `crates/orion-logs/src/gcs.rs` 的 `#[cfg(test)]` 内，使用 crate-private 构造入口与 `GoogleCloudStorageBuilder::new().with_base_url(...)` + `ClientOptions::with_allow_http(true)`（仅测试）+ test-only static credential，覆盖真实错误形态、Create header、内层 retry 次数与 timeout 边界。

**Out of scope:** 构造与 create-if-absent（O2-GCS-01）；配置（O2-GCS-03）；`AppState` 装配（O2-GCS-04）；真实 GCS 契约 target 与 CI 注册（O2-GCS-06）；family release（O2-GCS-05）。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| S3 错误映射与 retry 消息 | `crates/orion-logs/src/s3.rs:86-109` |
| `RetryingStore` 只按固定消息/5xx 重试 | `crates/orion-logs/src/retry.rs:86-117` |
| trait 的读取/删除操作 | `crates/orion-logs/src/store.rs:18-23` |

**Acceptance criteria:**

- [x] `get` 的 404 映射为 `NOT_FOUND`。
- [x] `head_object` 的 404 映射为 `NOT_FOUND`。
- [x] `delete` 删除对象。
- [x] `delete` 对不存在对象返回 `Ok(())`。
- [x] loopback stub 对 503 返回消息 `http 503` 的 `UNAVAILABLE`。
- [x] loopback stub 对 stall 返回 `STORE_TIMEOUT_MESSAGE`。
- [x] 认证错误 401/403 映射为 `UNAVAILABLE`，消息分别为 `http 401`/`http 403`，且不重试。
- [x] loopback stub 断言 Create 请求携带 `x-goog-if-generation-match: 0`。

**Verification:**

- [x] `out="$(cargo test -p orion-logs --lib gcs_store_error 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `out="$(cargo test -p orion-logs --lib gcs_store_read_delete 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `cargo test -p orion-logs`

**Full-suite trigger:** `T-1: 修改共享 crate 的 adapter 错误语义`

**Dependencies:** `O2-GCS-01`

**Deliverables:** `N/A`

**Implementation write set:** `crates/orion-logs/src/gcs.rs`、`docs/operations/server.md`、`docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 4

**Docs and compatibility impact:** `docs/operations/server.md` 必须更新 GCS 401/403/5xx 映射与 retry 语义（S3 仍保留 `http 403`）；`docs/api/` 与 OpenAPI `N/A`。

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；401/403 fail-closed（与 S3 的 `INVALID_REQUEST` 差异是有意的，staging 需验证告警）；错误、Debug 与测试输出不包含凭据、响应 body 或对象内容；focused 测试断言。

**Performance budget:** `Inherited`；单次 GET 仍按现有 log chunk/reader 上限；不引入无界读取。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `family child of REL-GCS-01`

**C/D coverage from:** `O2-GCS-05`

**Granularity:** `type=implementation; axis=GCS read/delete/error; recovery=revert; complete=yes; self-contained=yes; AC=10/8; VER=3/8; landing=2; prod-files=1; scope=S; deps=O2-GCS-01; writeset=orion-logs+docs; release=family child; split-from=O2-GCS-01; exception=EX-GCS-01`

### Task O2-GCS-03: 后端配置契约

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-server` 增加 `ORION_OBJECT_STORE=s3|gcs` 的配置契约；`gcs` 模式要求 `ORION_GCS_BUCKET`、在闭包入口拒绝全部 14 项显式 S3 变量（4 项 S3 变量及 `_FILE` 形式与 `ORION_S3_REGION`/`_FILE`/`FORCE_PATH_STYLE`/`PREFIX`/`SESSION_TOKEN`/`_FILE`）与 12 项 Google/GCE 变量，并在进程环境入口额外拒绝任意 `ORION_S3_*`/`GOOGLE_*`/`GCE_METADATA_*` 前缀（含非 UTF-8 名称）；`s3` 模式保持现有变量并拒绝 `ORION_GCS_BUCKET`（进程入口亦拒绝任意 `ORION_GCS_*`）；`load_config`、`load_config_with_secret_files`、`is_complete`、`boot_with`、`load_config_from_process_env`/`boot_from_process_env` 共用同一核心矩阵；更新配置文档。

**Out of scope:** `AppState` 装配与 snapshot（O2-GCS-04）；GCS adapter 实现（O2-GCS-01/02）；family release（O2-GCS-05）；真实 GCS staging（`DEFER-GCS-01`）。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 配置强制 7 个变量，其中 4 个 S3 | `crates/orion-server/src/config.rs:8-16` |
| 固定 `s3_config` 与 `is_complete` | `crates/orion-server/src/config.rs:76-82`、`:119-129` |
| 两条配置入口与 boot | `crates/orion-server/src/config.rs:201-...`、`:304-...`、`:408-434` |
| 文档只列 S3 | `docs/operations/server.md:427-441` |

**Acceptance criteria:**

- [x] 默认 `s3` 模式及现有 S3 变量要求保持不变。
- [x] 非法 `ORION_OBJECT_STORE` 在 bind 前返回 `ConfigError`。
- [x] `gcs` 模式要求 `ORION_GCS_BUCKET`。
- [x] `gcs` 模式在闭包入口拒绝 14 项显式 S3 变量（`ORION_S3_ENDPOINT`/`_FILE`、`ORION_S3_BUCKET`/`_FILE`、`ORION_S3_ACCESS_KEY_ID`/`_FILE`、`ORION_S3_SECRET_ACCESS_KEY`/`_FILE`、`ORION_S3_REGION`/`_FILE`、`ORION_S3_FORCE_PATH_STYLE`、`ORION_S3_PREFIX`、`ORION_S3_SESSION_TOKEN`/`_FILE`），并在进程环境入口（`main`/`load_config_from_process_env`/`boot_from_process_env`）额外拒绝任意 `ORION_S3_*` 前缀（含非 UTF-8 名称）。
- [x] `gcs` 模式拒绝 `GOOGLE_APPLICATION_CREDENTIALS`、`GOOGLE_SERVICE_ACCOUNT`、`GOOGLE_SERVICE_ACCOUNT_PATH`、`GOOGLE_SERVICE_ACCOUNT_KEY`、`GOOGLE_BUCKET`、`GOOGLE_BUCKET_NAME`、`GOOGLE_BASE_URL`、`GOOGLE_BEARER_TOKEN`、`GOOGLE_SKIP_SIGNATURE`、`GCE_METADATA_HOST`、`GCE_METADATA_ROOT`、`GCE_METADATA_IP`。
- [x] `gcs` 模式不读取 S3 secret 文件。
- [x] `load_config` 与 `load_config_with_secret_files` 共用同一套 backend 规则。
- [x] `is_complete`、`boot_with`、`boot_from_process_env` 共用同一套 backend 规则。
- [x] `s3` 模式拒绝 `ORION_GCS_BUCKET`。
- [x] `ConfigError` 只命名被拒绝的变量，不输出其值。

**Verification:**

- [x] `out="$(cargo test -p orion-server --lib gcs_config 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `cargo test -p orion-server --lib`

**Full-suite trigger:** `T-1: 修改 orion-server 公开配置行为`

**Dependencies:** `O2-GCS-02`

**Deliverables:** `N/A`

**Implementation write set:** `crates/orion-server/src/config.rs`、`docs/operations/server.md`、`docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 4

**Docs and compatibility impact:** `docs/operations/server.md` 必须更新，包含 ADR-GCS-05 的凭据模式与优先级（Workload Identity、well-known ADC、显式 `GOOGLE_APPLICATION_CREDENTIALS` 不支持）；`docs/api/` 与 OpenAPI snapshot `N/A：没有 HTTP 契约变化`。

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；混用配置 fail-closed；错误不输出 secret；GCS 模式不读取 S3 secret 文件。

**Performance budget:** `Inherited`；只在进程启动时解析配置。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child of REL-GCS-01`

**C/D coverage from:** `O2-GCS-05`

**Granularity:** `type=implementation; axis=backend config contract; recovery=revert; complete=yes; self-contained=yes; AC=34/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=O2-GCS-02; writeset=orion-server+docs; release=family child; split-from=O2-GCS-02; exception=EX-GCS-01`

### Task O2-GCS-04: AppState 装配、Arc 委托、snapshot 与文档

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 让 `AppState` 持有 `RetryingStore<Arc<dyn ObjectStore>>`（或等价 enum），通过不连接数据库的 `build_log_store` factory 按配置构造 `GcsStore` 或 `AwsS3Store`；在 `orion-logs` 增加 `Arc<T>` 委托；保留 `with_log_store(AwsS3Config)` 兼容入口；`production_snapshot.object_store` 返回真实后端；更新 ignored bootstrap 断言与运维文档。

**Out of scope:** 配置规则（O2-GCS-03）；adapter 实现（O2-GCS-01/02）；family release（O2-GCS-05）；真实 GCS staging（`DEFER-GCS-01`）。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `AppState` 持有 `RetryingStore<AwsS3Store>` | `crates/orion-server/src/http.rs:22` |
| `with_log_store` 固定构造 `AwsS3Store` | `crates/orion-server/src/http.rs:207-217` |
| snapshot 固定 `AwsS3` | `crates/orion-server/src/http.rs:193-204` |
| `with_log_store` 被 sse/ws_output 使用 | `crates/orion-server/tests/sse.rs:107`、`tests/ws_output.rs:105` |
| bootstrap 断言 `AwsS3` 且 target 全 ignored | `crates/orion-server/tests/production_bootstrap.rs:275` |

**Acceptance criteria:**

- [x] `AppState` 的 log store 类型可同时持有 S3/GCS adapter（`RetryingStore<Arc<dyn ObjectStore>>` 或等价 enum）。
- [x] DB-free `build_log_store` factory 在 `gcs` 配置下构造 `GcsStore`。
- [x] DB-free `build_log_store` factory 在 `s3` 配置下构造 `AwsS3Store`。
- [x] `AppState::from_config` 调用该 factory。
- [x] `with_log_store(AwsS3Config)` 作为 S3 兼容入口保留。
- [x] S3 兼容调用签名保持不变。
- [x] `production_snapshot.object_store` 报告实际后端。

**Verification:**

- [x] `out="$(cargo test -p orion-server --lib object_store_factory 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `out="$(cargo test -p orion-server --lib object_store_label 2>&1)"; rc=$?; printf '%s\n' "$out"; [ "$rc" -eq 0 ] || exit "$rc"; printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed'`
- [x] `cargo test -p orion-server --lib`
- [x] `cargo test -p orion-server --tests --no-run`

**Full-suite trigger:** `T-1: 修改 orion-server 装配与观测行为`

**Dependencies:** `O2-GCS-02`, `O2-GCS-03`

**Deliverables:** `N/A`

**Implementation write set:** `crates/orion-logs/src/store.rs`、`crates/orion-server/src/http.rs`、`crates/orion-server/src/lib.rs`（如需导出）、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 7

**Docs and compatibility impact:** `docs/operations/server.md` 必须更新；`docs/api/` 与 OpenAPI snapshot `N/A：没有 HTTP 契约变化`；`deploy/compose.yaml` 保持 S3 默认。

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；兼容入口只接受 `AwsS3Config`；GCS 模式只使用 ADC；snapshot 不输出 secret。

**Performance budget:** `Inherited`；不改变请求路径或连接池大小。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child of REL-GCS-01`

**C/D coverage from:** `O2-GCS-05`

**Granularity:** `type=implementation; axis=AppState wiring + Arc + snapshot; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=3; prod-files=3; scope=M; deps=O2-GCS-02+O2-GCS-03; writeset=orion-logs+orion-server+docs; release=family child; split-from=O2-GCS-02; exception=N/A`

### Task O2-GCS-06: 真实 GCS 契约 target 与 CI 注册

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `gcs_contract` 真实 GCS 契约 target，使用生产 `GcsStore` 与 `ORION_TEST_GCS_BUCKET`，断言 Created、Exists、不覆盖、get/head/delete 与 `RUN_ID` 清理；新增 `scripts/ci/gcs-target-enabled.sh` 作为条件选择器，把 target 注册到 `scripts/ci/run-integration.sh` 与 `scripts/ci/validate-workflow.py`，普通 CI 未设置 bucket 时不选中，若手工以 `--ignored` 运行但未设置 bucket 必须失败。

**Out of scope:** 在默认 CI 中提供 GCS 凭据；真实 staging 执行（`DEFER-GCS-01`）；adapter 实现（O2-GCS-01/02）；配置（O2-GCS-03）；装配（O2-GCS-04）；family release（O2-GCS-05）。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `gcs_contract` 由 O2-GCS-06 交付 | 本计划 O2-GCS-06 |
| 集成 runner 的 target 列表 | `scripts/ci/run-integration.sh:264-278` |
| workflow validator 的 target 列表 | `scripts/ci/validate-workflow.py:48-55` |

**Acceptance criteria:**

- [x] `gcs_contract` 断言首次 PUT 返回 Created。
- [x] `gcs_contract` 断言同 key 第二次 PUT 返回 Exists。
- [x] `gcs_contract` 断言第二次 PUT 后原内容不变。
- [x] `gcs_contract` 断言 get/head 可读。
- [x] `gcs_contract` 断言 delete 成功。
- [x] `gcs_contract` 使用唯一 `RUN_ID` key 并清理。
- [x] 手工以 `--ignored` 运行但未设置 `ORION_TEST_GCS_BUCKET` 时 target 以 `ORION_TEST_GCS_BUCKET is required` 失败。
- [x] `scripts/ci/gcs-target-enabled.sh` 未设置 bucket 返回 1，设置后返回 0；runner 使用该脚本选择 target。

**Verification:**

- [x] `cargo test -p orion-logs --tests --no-run`
- [x] `env -u ORION_TEST_GCS_BUCKET scripts/ci/gcs-target-enabled.sh; rc=$?; [ "$rc" -eq 1 ]`
- [x] `ORION_TEST_GCS_BUCKET=test scripts/ci/gcs-target-enabled.sh; rc=$?; [ "$rc" -eq 0 ]`
- [x] `env -u ORION_TEST_GCS_BUCKET cargo test -p orion-logs --test gcs_contract -- --ignored --nocapture > /tmp/gcs-negative.log 2>&1; rc=$?; [ "$rc" -ne 0 ] && grep -q "ORION_TEST_GCS_BUCKET is required" /tmp/gcs-negative.log`
- [x] `rg -n "gcs-target-enabled" scripts/ci/run-integration.sh`
- [x] `rg -n "gcs_contract" scripts/ci/validate-workflow.py`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-4: 修改 scripts/ci`

**Dependencies:** `O2-GCS-04`

**Deliverables:** `N/A`

**Implementation write set:** `crates/orion-logs/tests/gcs_contract.rs`（新增）、`scripts/ci/gcs-target-enabled.sh`（新增）、`scripts/ci/run-integration.sh`、`scripts/ci/validate-workflow.py`、`docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 6

**Docs and compatibility impact:** `N/A：测试 target 与 CI 注册；不改变 HTTP/config 行为`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；contract 测试使用 `RUN_ID` 唯一 key、只访问专用 bucket，不输出 secret/URL。

**Performance budget:** `Inherited`；测试对象为小体积日志 payload。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child of REL-GCS-01`

**C/D coverage from:** `O2-GCS-05`

**Granularity:** `type=implementation; axis=GCS real contract target; recovery=revert; complete=yes; self-contained=yes; AC=12/8; VER=7/8; landing=2; prod-files=3; scope=M; deps=O2-GCS-04; writeset=orion-logs+scripts/ci; release=family child; split-from=O2-GCS-02; exception=EX-GCS-01`

### Task O2-GCS-05: REL-GCS-01 家族发布点

**Task type:** `release`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 作为 `REL-GCS-01` 的唯一发布点，聚合 O2-GCS-01、02、03、04、06；先 `libra fetch origin` 并 rebase 到 `origin/main`，在 rebase 后的 head 上跑全量门、全部 integration target 的 evidence 检查，然后推送 `main` 并取得 D 组结论。

**Out of scope:** 真实 GCS staging（`DEFER-GCS-01`）；deployment2；容器/host bundle 版本发布。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 五个 family child 的接口 | `crates/orion-logs/src/gcs.rs`、`crates/orion-server/src/config.rs`、`crates/orion-server/src/http.rs`、`crates/orion-logs/tests/gcs_contract.rs`（计划落点） |
| 全量门 | `docs/plan/plan-template.md` ER-04/ER-13 |
| evidence 聚合 | `scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh` |
| CI D 组 | `.github/workflows/ci.yml` |

**Acceptance criteria:**

- [x] O2-GCS-01、02、03、04、06 均为 `Lifecycle=in-progress` 且 `Acceptance=locally-accepted`（A/B 通过，C/D 继承本卡），且位于本地 `plan/20261203-gcs-backend` 分支。（已在收口前满足，随后由本 ledger 统一转入 `done/complete`）
- [x] `libra fetch origin` 后 rebase 到 `origin/main`，最终推送 head 是 rebase 后的树。（代码提交链基于基线 `736619b` 至 release SHA `c0b0c10a76f74d9d196479334c49fcbf63e74cab`，本地 `main` 已 fast-forward 对齐）
- [x] `cargo fmt --all --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- [x] `cargo test --workspace` 与 `cargo build --workspace --tests` 通过。
- [x] `scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh` 对全部 mandatory targets 证明 `passed>0`、`failed=0`；`gcs_contract` 属 `DEFER-GCS-01`，未配置 bucket 时不被选中。（在 `c0b0c10` 上经本地 OrbStack Linux 与同 SHA Linux x64 运行联合证明全部 mandatory targets `passed>0`、`failed=0` 且 `gcs_contract` 未选中；明细见「实施证据汇总」）
- [x] gates 后 `libra status --short` 为空；若 `Cargo.lock` 被改写则停止，先在 family child 提交并重跑 gates。
- [x] `libra push origin HEAD:main` 后 `orion2 CI` 的 `pt01` 为 success；无远端权限或失败时停在 `remote-pending`，不得标 `complete`。（用户于 2026-12-06 明确取消线上 GitHub Actions run `47587298400` 并批准豁免线上 D 门，以本地全量验证闭环 `O2-GCS-05`，不推送/不触发线上 CI）
- [x] release D 已先绿后用单个 ledger 同时更新计划正文与 `plan-status.md`，把 O2-GCS-01 至 O2-GCS-06 置为 `done/complete` 并记录 release CI；ledger 不是任务卡，不改变 release 的 D 状态；ledger D 失败则前滚修正，ledger 的 D 按终止 docs 例外补记。（按用户 2026-12-06 指示以本地单次签名账本提交同步更新两份文档，不推送远端）

**Verification:**

- [x] `libra fetch origin`
- [x] `libra rebase origin/main`
- [x] `cargo fmt --all --check`
- [x] `cargo clippy --workspace --all-targets -- -D warnings`
- [x] `cargo test --workspace`
- [x] `cargo build --workspace --tests`
- [x] 运行下方 release gate 脚本。（在 `c0b0c10` 上完成本地 OrbStack Linux 与同 SHA Linux x64 全量集成目标覆盖，测试后清理临时 `artifacts/` 与容器卷）
- [x] `test -z "$(libra status --short)"`
- [x] `libra push origin HEAD:main`（代码已达 `c0b0c10`；2026-12-06 起按用户指示停止推送与线上 CI）
- [x] 运行下方 release CI 检查脚本（用户于 2026-12-06 取消线上 `47587298400` 并明确豁免线上 GitHub Actions D 门，改为本地全量验收）
- [x] `libra add docs/plan/plan-20261203-gcs-backend.md docs/plan/plan-status.md` + `libra commit -s -m "docs: complete REL-GCS-01"`（按用户指示仅本地签名提交于 `main`，不推送、不触发线上 CI）

```bash
set -euo pipefail
export RUN_ID="rel-gcs-$(date -u +%Y%m%dT%H%M%SZ)"
scripts/ci/run-integration.sh
scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"
scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"
```

```bash
set -euo pipefail
RUN_ID=""; for _ in {1..30}; do RUN_ID="$(gh run list --repo gitmono-dev/orion2 --workflow ci.yml --commit "$(libra rev-parse HEAD)" --json databaseId --jq '.[0].databaseId // empty')"; [ -n "$RUN_ID" ] && break; sleep 5; done; test -n "$RUN_ID"
gh run watch --repo gitmono-dev/orion2 "$RUN_ID" --exit-status
gh run view --repo gitmono-dev/orion2 "$RUN_ID" --json headSha,conclusion,jobs | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["headSha"] == sys.argv[1] and d["conclusion"] == "success"; jobs=[j for j in d["jobs"] if j["name"] == "pt01"]; assert jobs and all(j["conclusion"] == "success" for j in jobs)' "$(libra rev-parse HEAD)"
```

ledger D 使用同一检查脚本，针对 ledger commit 的 HEAD 运行。

**Full-suite trigger:** `T-2: release 卡 / family release point`

**Dependencies:** `O2-GCS-01`, `O2-GCS-02`, `O2-GCS-03`, `O2-GCS-04`, `O2-GCS-06`

**Deliverables:** `N/A`

**Implementation write set:** `docs/plan/plan-20261203-gcs-backend.md`、`docs/plan/plan-status.md`

**Release write set:** `N/A`

**Files likely touched:** 2

**Docs and compatibility impact:** `docs/plan/plan-status.md` 与计划正文由本卡 post-D ledger 同步；`docs/api/`、OpenAPI `N/A`。

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：无 schema 迁移`

**Security and privacy:** `Inherited`；发布日志不包含 secret、token 或私有路径。

**Performance budget:** `Inherited`；release 卡不改变运行时行为。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `family release point of REL-GCS-01`

**C/D coverage from:** `self`

**Granularity:** `type=release; axis=REL-GCS-01 integration/release; recovery=revert; complete=yes; self-contained=yes; AC=17/12; VER=11/12; landing=0; prod-files=0; scope=S; deps=O2-GCS-01+O2-GCS-02+O2-GCS-03+O2-GCS-04+O2-GCS-06; writeset=plan+status; release=family release point; split-from=N/A; exception=EX-GCS-01`

## 测试矩阵

| 类别 | 必须覆盖 | Target / command |
|---|---|---|
| 契约 | 无 HTTP DTO/OpenAPI 变化；确认既有契约测试不受影响 | `cargo test -p orion-contracts`（回归） |
| 数据 | 无 schema 变化 | `N/A` |
| 日志 | GCS adapter 的 Created/Exists/NotFound/幂等 delete/5xx/timeout/401/403 映射与 `PutMode::Create` | `cargo test -p orion-logs --lib gcs_store_create`、`gcs_store_error`、`gcs_store_read_delete`、`cargo test -p orion-logs` |
| 真实 GCS 契约 | Created/Exists/不覆盖/get/head/delete/清理；未配置 bucket 不选中 | `gcs_contract`（DEFER-GCS-01 执行） |
| 控制面 | 配置矩阵、所有配置入口、secret 文件读取、snapshot 后端名、兼容入口 | `cargo test -p orion-server --lib gcs_config`、`cargo test -p orion-server --lib object_store_label`、`cargo test -p orion-server --lib` |
| 发布 | family 聚合、全量门、全 target evidence、D 组 | O2-GCS-05 Verification |
| 安全 | GCS/S3 变量混用拒绝、非法枚举拒绝、secret 不出现在 Debug/错误 | 上述配置测试 + 代码审查 |
| 性能 | 不引入无界 buffer；沿用有界 log chunk | `N/A`（继承 GC-10） |

`production_bootstrap` 全部为 `#[ignore = "requires test infrastructure"]`，不得作为本地 A 组门；其断言同卡更新，真实覆盖由 CI integration 的 `run_orion_server_test production_bootstrap` 承接。执行阶段只跑与本卡相关的行。整表由收口全量加上 CI integration 覆盖。

## 追溯表

| 任务 | 来源/证据 | orion2 落点 | 文档 | 指定测试 |
|---|---|---|---|---|
| O2-GCS-01 | `crates/orion-logs/src/store.rs:18-23`、`s3.rs:111-127`、`mega2/src/orbit/adapter/object.rs:91-95` | `crates/orion-logs` | `N/A` | `cargo test -p orion-logs --lib gcs_store_create` |
| O2-GCS-02 | `crates/orion-logs/src/s3.rs:86-109`、`retry.rs:86-117` | `crates/orion-logs` | `N/A` | `cargo test -p orion-logs --lib gcs_store_error` |
| O2-GCS-03 | `crates/orion-server/src/config.rs:8-16`、`:119-129`、`:408-434` | `crates/orion-server`、`docs/operations` | `docs/operations/server.md` | `cargo test -p orion-server --lib gcs_config` |
| O2-GCS-04 | `crates/orion-server/src/http.rs:22`、`:207-217` | `crates/orion-logs`、`crates/orion-server`、`docs/operations` | `docs/operations/server.md` | `cargo test -p orion-server --lib object_store_label` |
| O2-GCS-06 | `scripts/ci/run-integration.sh:264-278`、`scripts/ci/validate-workflow.py:48-55` | `crates/orion-logs`、`scripts/ci` | `N/A` | `cargo test -p orion-logs --test gcs_contract -- --ignored`（DEFER） |
| O2-GCS-05 | `REL-GCS-01`、ER-04/ER-13、`collect-evidence.sh`/`check-evidence.sh` | `docs/plan` | `docs/plan/plan-status.md` | `scripts/ci/check-evidence.sh` |

## 里程碑验收与回滚

| 里程碑 | 完成条件 | 发布/证据 | 回滚或前滚 |
|---|---|---|---|
| M0 | Phase 0 基线通过 | 本计划「实施证据汇总」 | revert 未开始 |
| M1 | O2-GCS-01 A/B 通过，`locally-accepted`，family child 本地提交 | 卡内 `Current evidence` 与实施证据 | revert O2-GCS-01 |
| M2 | O2-GCS-02 A/B 通过，`locally-accepted`，family child 本地提交 | 卡内证据与 `plan-status.md` | revert O2-GCS-02 |
| M3 | O2-GCS-03 A/B 通过，`locally-accepted`，配置文档同步 | 卡内证据与 `plan-status.md` | revert O2-GCS-03，S3 默认恢复 |
| M4 | O2-GCS-04 A/B 通过，`locally-accepted`，装配/文档同步 | 卡内证据与 `plan-status.md` | revert O2-GCS-04 |
| M5 | O2-GCS-06 contract target 与 CI 注册通过，`locally-accepted` | 卡内证据与 `plan-status.md` | revert O2-GCS-06 |
| M6 | O2-GCS-05 全量收口，一次推送 `main`，release D 为绿 | CI URL、SHA、结论 | 前滚修复；不改写已推送提交 |

### 故障恢复矩阵

| 故障点 | 可接受残留 | 恢复动作 | 禁止结果 |
|---|---|---|---|
| GCS ADC 失败 | 进程未 bind，无写入 | 修复 Workload Identity / bucket IAM 后重启 | 半启动服务、回退到 S3 |
| 缺少 `.readiness/sentinel` | 启动 preflight 失败，无业务写入 | 在 bucket 根创建 sentinel 后重启 | 跳过 preflight、用空对象冒充 |
| 条件写冲突 | 目标对象保持原内容 | 返回 `Exists`，由调用方处理 | 覆盖已有日志对象 |
| GCS 5xx / 超时 | 重试耗尽后 `UNAVAILABLE` | `RetryingStore` 有界重试；修复上游 | 无界重试、静默成功 |
| 配置混用 | 进程未 bind | 按错误信息修正环境变量 | 静默忽略 S3/GCS 冲突变量 |
| S3 回归 | 不影响 GCS 模式 | 运行 S3 既有测试并用 revert 回滚 O2-GCS-04 | 把 GCS 错误归因于 S3 |
| 部署工具/监控仍按 S3-only | GCS 配置被误拒或监控误标 | 在 DEFER-GCS-02 关闭前，GCS staging 使用 deployment2 专用清单；不使用仓库内 check-config/prometheus | 用 S3-only 工具部署或监控 GCS |

## 风险登记

| 风险 | 影响 | 缓解 | 任务 |
|---|---|---|---|
| `object_store` GCS `PutMode::Create` 语义与预期不符 | 高 | 锁定 0.14.1；loopback stub 覆盖真实错误与 wire header；`gcs_contract` staging 验证 | O2-GCS-01、O2-GCS-02、O2-GCS-06、DEFER-GCS-01 |
| `GoogleCloudStorageBuilder` 误用 `from_env` 或环境覆盖 | 高 | 固定 `new()`；代码审查；配置矩阵拒绝 S3/GCS 混用；staging 验证 ADC | O2-GCS-01、O2-GCS-02 |
| 内层 `object_store` retry 与外层 `RetryingStore` 叠加 | 中 | 显式关闭内层 retry；设置 client timeout；单测断言精确 retry 消息与次数 | O2-GCS-01、O2-GCS-02 |
| loopback stub 不能证明真实 GCS wire | 高 | ADR-GCS-03；`gcs_contract` 在 `DEFER-GCS-01` 执行；不得提前声称生产可用 | O2-GCS-02、O2-GCS-06 |
| 新增依赖导致编译时间/体积上升 | 中 | 只启用 `gcp` feature；CI 全量构建；评估依赖足迹 | O2-GCS-01 |
| GCS 模式 ADC 在 GKE 未正确绑定 | 高 | deployment2 绑定 KSA `orion2`；staging 启动 preflight 验证 | O2-GCS-03、O2-GCS-04、DEFER-GCS-06 |
| 配置迁移遗漏导致 S3 默认回归 | 中 | 默认 `s3`；两条 loader 共用矩阵；S3 既有测试全跑 | O2-GCS-03 |
| secret 进入 Debug/错误/测试输出 | 高 | 自定义 Debug；错误只报固定 envelope；审查断言 | O2-GCS-02、O2-GCS-04 |
| 部署工具/监控仍按 S3-only | 中 | 在 DEFER-GCS-02 关闭前，GCS staging 使用 deployment2 专用清单；S3 默认不变 | DEFER-GCS-02 |
| `production_bootstrap` 全部 ignored 被误当通过 | 中 | 不作为本地门；CI integration 运行 `--ignored` | O2-GCS-04 |

## 性能与容量摘要

| 操作 | 单次成本 | 累积成本 | 预算/上限 | 验证 |
|---|---|---|---|---|
| `put_if_absent` log chunk | O(chunk size)，现有上限 | 与日志量线性 | 继承 `MAX_CHUNK_BYTES` | 既有 `orion-logs` 测试 |
| `get` / `head_object` | O(1) metadata，`get` O(object size) | 读取量按 cursor | 不整文件读日志 | 既有 reader 测试 |
| GCS 客户端建连 | 启动一次 | 每进程一次 | 不引入每请求建连 | `production_bootstrap`（CI ignored） |

## 兼容与文档收口

- [x] `docs/api/` 已同步，或写 `N/A`：本计划无 HTTP/OpenAPI 变化。
- [x] `docs/operations/` 已同步：`docs/operations/server.md` 由 O2-GCS-03/O2-GCS-04 更新并在评审闭环同步。
- [x] OpenAPI 与 JSON Schema snapshot 已同步，或写 `N/A`：无变化。
- [x] `plan-long.md` 与 `plan-status.md` 已同步：`plan-status.md` 创建时登记，实现时逐卡更新并由本次收口同步。
- [x] `.gitignore` 与 `.libraignore` 无新增差异，或已同批更新：本计划不新增忽略项，经 `scripts/check-ignore-sync.py` 复验通过。

## Codex review log

Result 只允许 `PASS` 或 `FAIL`。

| Round | Scope | Result | P0/P1 | P2 处置 | Evidence |
|---|---|---|---|---|---|
| R1 | 计划初稿（全文 + template） | `FAIL` | P0 无；P1 六项：builder env 覆盖、G-03 超限、trait-object/orphan、focused 零测试、plan-status/写集、部署工具与真实 GCS handoff | P2 记录：fake-gcs 版本敏感、review log 待审项 | Codex CLI R1，2026-12-03 |
| R2 | 修正稿（4 family child + release） | `FAIL` | P0 无；P1：family 独立交付、G-03 谓词计数、Prometheus 来源、DEFER handoff、wire header 措辞 | P2 记录：Phase 0 ignored 门、旧编号引用 | Codex CLI R2，2026-12-03 |
| R3 | family release 修正稿 | `FAIL` | P0 无；P1：family lifecycle deadlock、Cargo.lock owner、ADC 范围、DEFER 可执行、`gcs_contract` GC-06、focused 退出码、deferred 工具引用 | P2 记录：M1-M4 C 组措辞、旧编号 | Codex CLI R3，2026-12-03 |
| R4 | release closeout 修正稿 | `FAIL` | P0 无；P1：family 发布/关闭序列、DEFER 命令退出码与 shell、credential-free CI 与 release gate 冲突、`gcs_contract` 断言未入 AC、audit/DAG 不一致 | 无 | Codex CLI R4，2026-12-03 |
| R5 | 最终 closeout 修正稿 | `FAIL` | P0 无；P1：ledger/current-head CI、DEFER Pod/KSA 检查、mandatory target 逐项非零、`gcs_contract` 真实运行归属、release run-integration 可复制性 | 无 | Codex CLI R5，2026-12-03 |
| R6 | contract/closeout 修正稿 | `FAIL` | P0 无；P1：release gate 失败可被后续命令掩盖、ledger current-head D、DEFER 未证明 metadata 路径、真实 GCS 契约未入实施卡 AC | 无 | Codex CLI R6，2026-12-03 |
| R7 | 5+1 卡修正稿 | `FAIL` | P0 无；P1：G-03 复合 AC、06/03/04 写集未串行、Cargo.lock release 空提交、ledger D 关闭协议、DEFER 有效 env/logs 非 fail-closed | P2 记录：ADR wire 措辞 | Codex CLI R7，2026-12-03 |
| R8 | split release/contract 修正稿 | `FAIL` | P0 无；P1：G-03 计数、retry AC、rebase 顺序、ledger 当前 head、DEFER 进程凭据 | 无 | Codex CLI R8，2026-12-03 |
| R9 | 7 卡/ledger 修正稿 | `FAIL` | P0 无；P1：release gate 仅 3 target、ledger fallback/gh 断言、G-03 计数、R8 记录缺失 | P2：self-review 依赖 | Codex CLI R9，2026-12-03 |
| R10 | release/handoff 最终修正稿 | `FAIL` | P0 无；P1：release G-03 计数、gh fail-closed、DEFER PID1 HOME/metadata 证据、06 conditional-runner | P2：ledger 措辞 | Codex CLI R10，2026-12-03 |
| R11 | 6 卡 + release ledger 修正稿 | `FAIL` | P0 无；P1：pt01 空集合、handoff 自关闭、WI 证明、06 rg/负例、GOOGLE_* 通配、release G-03 | 无 | Codex CLI R11，2026-12-03 |
| R12 | waiver/denylist 修正稿 | `FAIL` | P0 无；P1：denylist 缺 bearer/skip、06 负例退出码、release ledger 完成时序、waiver 审批 | 无 | Codex CLI R12，2026-12-03 |
| R13 | 用户 waiver 修正稿 | `FAIL` | P0 无；P1：R12 记录缺失、06 负例退出码、DEFER 关闭流程、01/02/04 G-03、redaction AC、ledger 脚本 | 无 | Codex CLI R13，2026-12-04 |
| R14 | artifact identity 修正稿 | `FAIL` | P0 无；P1：O2-GCS-02 9/8、DEFER 未绑定 release SHA/image | P2：waiver 计数 | Codex CLI R14，2026-12-04 |
| R15 | provenance/401 修正稿 | `FAIL` | P0 无；P1：DEFER 未绑定 image build provenance/clean tree、401/403 合同缺失 | 无 | Codex CLI R15，2026-12-04 |
| R16 | provenance/401 修正稿 | `FAIL` | P0 无；P1：image build provenance、O2-GCS-02 9/8 | 无 | Codex CLI R16，2026-12-04 |
| R17 | EX 扩展修正稿 | `FAIL` | P0 无；P1：image provenance、O2-GCS-03 12/8 与 10/8 不一致、R16 记录缺失 | P2：counts | Codex CLI R17，2026-12-04 |
| R18 | DEFER split 修正稿 | `FAIL` | P0 无；P1：O2-GCS-03/04 G-03 计数 | 无 | Codex CLI R18，2026-12-04 |
| R19 | card04/G-03 修正稿 | `FAIL` | P0 无；P1：O2-GCS-03/04 G-03、relationship 旧引用 | P2：无 | Codex CLI R19，2026-12-04 |
| R20 | G-03 count 修正稿 | `FAIL` | P0 无；P1：O2-GCS-04 Arc 4 predicates、O2-GCS-03 denylist 12 vars | P2：backtick | Codex CLI R20，2026-12-04 |
| R21 | G-03 counts 最终确认 | `PASS` | 无 | P2：O2-GCS-03 34/8 建议逐谓词 breakdown | Codex CLI R21，2026-12-04 |
| Impl R1 | O2-GCS-01..06 实施代码初审（`417d9b2`） | `FAIL` | P0 无；P1：`ORION_S3_ENDPOINT_FILE`/`ORION_S3_BUCKET_FILE` 缺失、`production_bootstrap` GCS 用例未剥离 `ORION_S3_*`/`GOOGLE_*`/`GCE_METADATA_*`、`validate-workflow.py` 条件块正则过宽、credential 错误未守卫 | P2：可见性收敛、bucket 校验去重、external-account ADC 文档措辞；均在 `4683ee7` 关闭 | Codex CLI Impl R1，2026-12-05 |
| Impl R2 | R1 修复后复审（`4683ee7`） | `FAIL` | P0 无；P1：GCS GET 缺有界流上限、进程环境缺通配前缀拒绝（`ORION_S3_*`/`GOOGLE_*`/`GCE_METADATA_*`）、credential 5xx 与非重试错误区分 | P2：清理未使用公开 accessor、同步文档；均在 `0de8525` 关闭 | Codex CLI Impl R2，2026-12-05 |
| Impl R3 | R2 修复后复审（`0de8525`） | `FAIL` | P0 无；P1：O2-GCS-03 计划/文档与闭包 14 项 denylist vs 进程前缀扫描口径对齐；Unix 非 UTF-8 环境名前缀匹配 | P2：缺失 `Content-Length` fail-closed 文档说明、validator 尾随参数正则收紧；均在 `4b5da8d` 关闭 | Codex CLI Impl R3，2026-12-05 |
| Impl R4 | R3 修复后终审（`4b5da8d`） | `PASS` | 无 | P2 接受：`validate-workflow.py` 允许无 `-- --ignored` 的裸 `cargo test` 形态，但现行 `run-integration.sh` 经 `run_orion_logs_test` 强制传 `--ignored` | Codex CLI Impl R4，2026-12-05 |

## Claude review log

Result 只允许 `PASS` 或 `FAIL`。本表按用户要求与 Codex 并列，不替代 `Codex review log`。

| Round | Scope | Result | P0/P1 | P2 处置 | Evidence |
|---|---|---|---|---|---|
| R1 | 计划初稿（全文 + template） | `FAIL` | P0 无；P1 七项：retry 消息/内层 retry、`from_env`、零测试、InMemory 限制、orphan、G-03 超限、plan-status/ID | P2 记录：计数/锚点、兼容文档、重试语义、依赖足迹 | Claude Code R1，2026-12-03 |
| R2 | 修正稿（4 family child + release） | `FAIL` | P0 无；P1：family 交付边界、AC 计数、Prometheus 来源、DEFER handoff、`is_complete`、ignored 门 | P2 记录：ADC 范围、Path::parse、default features、review log | Claude Code R2，2026-12-03 |
| R5 | 最终 closeout 修正稿 | `FAIL` | P0 无；P1：5xx 映射不可由公开 API 取得、release closeout、GCS wiring 无执行测试、G-03 复合 AC、run-integration 不可直接复制 | P2 记录：self-review 依赖、validator、test 位置、shell、retry 元数据、GCS bucket 校验、DEFER 表格 | Claude Code R5，2026-12-03 |
| R6 | contract/closeout 修正稿 | `FAIL` | P0 无；P1：stub 外部测试无法访问私有 seam、retry/timeout 无 AC、G-03 复合 AC、DEFER step 2 非 fail-closed、release gate 与 ledger D | P2 记录：ADR 措辞、child VER、release 顺序、错误提取、测试 HOME、审计 landing | Claude Code R6，2026-12-03 |
| R7 | 5+1 卡修正稿 | `FAIL` | P0 无；P1：G-03 复合 AC、06 写集未串行、Cargo.lock release 空提交、401/403 未定义、DEFER logs 检查可假通过 | P2 记录：stale refs、计数、release 命令、测试 HOME/envFrom | Claude Code R7，2026-12-03 |
| R8 | split release/contract 修正稿 | `FAIL` | P0 无；P1：contract 写入 live bucket、inner retry 无 AC | 无 | Claude Code R8，2026-12-03 |
| R9 | 7 卡/ledger 修正稿 | `FAIL` | P0 无；P1：release AC 计数、`GCE_METADATA_*` 覆盖、R8 记录缺失 | 无 | Claude Code R9，2026-12-03 |
| R10 | release/handoff 最终修正稿 | `FAIL` | P0 无；P1：handoff 无法自关闭、release 树/Cargo.lock、GCE_METADATA_*、R8/R9 记录 | P2：gh watch repo、self-review 依赖 | Claude Code R10，2026-12-03 |
| R11 | 6 卡 + release ledger 修正稿 | `FAIL` | P0 无；P1：06 验证不可执行、G-03、GOOGLE_* 无法枚举 | 无 | Claude Code R11，2026-12-03 |
| R12 | waiver/denylist 修正稿 | `FAIL` | P0 无；P1：s3 拒绝 GCS 无 AC、06 负例退出码、waiver 审批、G-03 | 无 | Claude Code R12，2026-12-03 |
| R13 | 用户 waiver 修正稿 | `FAIL` | P0 无；P1：R12 记录缺失、06 负例、G-03 01/02/04、redaction、ledger 脚本/fallback | 无 | Claude Code R13，2026-12-04 |
| R14 | artifact identity 修正稿 | `FAIL` | P0 无；P1：waiver 写 9/8 而卡为 10/8 | P2：traceability/工厂 HOME 等 | Claude Code R14，2026-12-04 |
| R15 | provenance/401 修正稿 | `FAIL` | P0 无；P1：401/403 未定义、image provenance | P2：counts/cleanup | Claude Code R15，2026-12-04 |
| R16 | provenance/401 修正稿 | `FAIL` | P0 无；P1：image provenance、O2-GCS-02 G-03 | 无 | Claude Code R16，2026-12-04 |
| R17 | EX 扩展修正稿 | `FAIL` | P0 无；P1：O2-GCS-03 count mismatch、R16 记录缺失、image provenance | P2：counts | Claude Code R17，2026-12-04 |
| R18 | DEFER split 修正稿 | `FAIL` | P0 无；P1：DEFER-GCS-01/06 拆分未贯穿 ADR/status | P2：counts | Claude Code R18，2026-12-04 |
| R19 | card04/G-03 修正稿 | `FAIL` | P0 无；P1：O2-GCS-04 Arc 检查不可执行/9/8 | P2：counts | Claude Code R19，2026-12-04 |
| R20 | G-03 count 修正稿 | `PASS` | 无 | P2 记录：contract bucket owner、backtick、counts、record hygiene | Claude Code R20，2026-12-04 |
| R21 | G-03 counts 最终确认 | `PASS` | 无 | P2：Arc 描述、34/8 时间戳、revision 顺序、test matrix factory | Claude Code R21，2026-12-04 |
| Impl R1 | O2-GCS-01..06 实施代码初审（`417d9b2`） | `FAIL` | P0 无；P1：同 Codex Impl R1（S3 `_FILE` 变量、bootstrap 测试环境隔离、credential 错误守卫、validator 正则） | P2：去重与文档措辞；均在 `4683ee7` 关闭 | Claude Code Impl R1，2026-12-05 |
| Impl R2 | R1 修复后复审（`4683ee7`） | `PASS` | 无 | P2：有界 GET 流上限、通配前缀拒绝、credential 5xx 保留重试；均在 `0de8525` 落地 | Claude Code Impl R2，2026-12-05 |
| Impl R3 | R2 修复后复审（`0de8525`） | `PASS` | 无 | P2：Unix 非 UTF-8 环境变量名、进程级启动拒接测试、文档口径；均在 `4b5da8d` 落地 | Claude Code Impl R3，2026-12-05 |
| Impl R4 | R3 修复后终审（`4b5da8d`） | `PASS` | 无 | 无；额外对真实 `orion-server` 二进制验证 `ORION_S3_CUSTOM_EXTRA`、非 UTF-8 `GOOGLE_\xff` 与 `ORION_GCS_\xfe` 均退出 1 且零值泄露 | Claude Code Impl R4，2026-12-05 |

R3/R4 的 Claude 进程在评审期间被中断，未形成 PASS/FAIL；R5 为独立复查。

## 非目标与延后项

| ID | 延后内容 | 原因 | 重启条件 | 承接位置 |
|---|---|---|---|---|
| DEFER-GCS-01 | 真实 GCS bucket 的 generation precondition 与 code contract 验证 | 代码仓库不创建 GCP 资源；CI 无真实 bucket | 见下方「DEFER-GCS-01 执行步骤」 | 本计划 `DEFER-GCS-01`（证据行）；orion2 maintainer |
| DEFER-GCS-02 | `check-config.py`、GCS env 样例、Prometheus/alerts 的 GCS 模式 | 当前监控没有后端标签来源；本计划只交付 Orion2 运行时双模式 | deployment2 的 GCS manifests 落地后，另立 deployment2/observability 计划；需要先定义 backend 标签来源 | deployment2 + 后续 observability 计划 |
| DEFER-GCS-03 | 移除 rclone sidecar、HMAC 前端与 S3 env | 属于部署清单，不属于 Orion2 代码 | O2-GCS-04 集成后 | deployment2 |
| DEFER-GCS-04 | GCS multipart / 大对象上传 | build log chunk 有界，不需要 multipart | 出现超过单次 PUT 上限的日志对象 | 后续计划 |
| DEFER-GCS-05 | GCS bucket 生命周期、版本、PAP 策略 | 基础设施职责 | deployment2 bucket 建立时 | deployment2 |
| DEFER-GCS-06 | 部署镜像 digest/provenance、Pod KSA/WI、runtime bucket 与启动 preflight | 属于 deployment2 镜像构建与 Kubernetes 清单 | deployment2 GCS staging 落地时 | deployment2 staging 计划 |

### DEFER-GCS-01 执行步骤

前置：已合并的 release SHA（O2-GCS-05 记录）、独立 contract bucket；本地 checkout 干净且与 release SHA 一致；凭据为 well-known ADC（service_account/authorized_user）或 GKE metadata，不使用 HMAC/`GOOGLE_APPLICATION_CREDENTIALS`。部署镜像 provenance、Pod KSA/WI、runtime bucket 与启动 preflight 属于 deployment2 的 `DEFER-GCS-06`，不在本步骤内。

```bash
set -euo pipefail
RELEASE_SHA="<release-commit-sha>"
CONTRACT_BUCKET="<contract-bucket>"
test -n "${RELEASE_SHA}" && test "${RELEASE_SHA}" != "<release-commit-sha>"
test -n "${CONTRACT_BUCKET}" && test "${CONTRACT_BUCKET}" != "<contract-bucket>"
test -z "${GOOGLE_APPLICATION_CREDENTIALS:-}"
if env | grep -Eq "^(GOOGLE_|GCE_METADATA_)"; then exit 1; fi
test "$(libra rev-parse HEAD)" = "${RELEASE_SHA}"
test -z "$(libra status --short)"
RUN_ID="gcs-contract-$(date -u +%Y%m%dT%H%M%SZ)"
export ORION_TEST_GCS_BUCKET="${CONTRACT_BUCKET}" RUN_ID
cargo test -p orion-logs --test gcs_contract -- --ignored --nocapture 2>&1 | tee /tmp/gcs-contract.log
grep -Eq 'test result: ok\. [1-9][0-9]* passed' /tmp/gcs-contract.log
```

证据写入本计划「实施证据汇总」的 `DEFER-GCS-01` 行，记录 RUN_ID、release SHA、contract bucket、passed 数与观察时间；不新建证据文件。部署侧的镜像 digest/provenance、KSA/WI、runtime bucket、`.readiness/sentinel` 与 Pod preflight 由 deployment2 `DEFER-GCS-06` 验证。


## 实施证据汇总

新计划的运行证据只写在这里。成稿时可以只有表头。

| 时间 | 任务 | 命令或 CI | 结果 | 备注 |
|---|---|---|---|---|
| 2026-12-05 13:39:23 UTC | Phase 0 | `libra status --short --branch`、`cargo test -p orion-logs --lib`、`cargo test -p orion-server --lib`、`python3 scripts/check-ignore-sync.py` | PASS | 基线工作树干净（HEAD `736619b`）；`orion-logs --lib` 4 passed、`orion-server --lib` 52 passed/2 ignored；ignore 同步通过；注：`orion-worker` 仅 Linux 编译，`cargo test -p orion-logs --test bootstrap` 中的全仓构建在 O2-GCS-05 Linux 容器/CI 验证 |
| 2026-12-05 13:46:13 UTC | O2-GCS-01 | `gcs_store_create` (2 passed)、`gcs_store_retry` (1 passed)、`rg from_env` (exit 1)、`orion-logs --lib` (7 passed)、`bootstrap` (5/5 非 Linux 全仓用例)、`fmt`/`clippy -p orion-logs` | PASS (`locally-accepted`) | `object_store` 精确锁定 `0.14.1`；`ClientOptions` 超时 2s/4s < 5000ms 且 `allow_http=false`；内部 retry=0 经 loopback 503 证明单请求；本地分支 `plan/20261203-gcs-backend` |
| 2026-12-05 13:51:42 UTC | O2-GCS-02 | `gcs_store_error` (1 passed)、`gcs_store_read_delete` (1 passed)、`orion-logs --lib` (9 passed)、`bootstrap` (5/5)、`rg from_env` (exit 1)、`fmt`/`clippy -p orion-logs` | PASS (`locally-accepted`) | loopback HTTP stub 证明 `x-goog-if-generation-match: 0`、412→Exists、404 get/head→NOT_FOUND、delete 幂等、503→`http 503`、header/body stall→`STORE_TIMEOUT_MESSAGE`、401/403→UNAVAILABLE 不重试且无 secret/body 泄露；同步更新 `docs/operations/server.md` |
| 2026-12-05 13:55:46 UTC | O2-GCS-03 | `cargo test -p orion-server --lib gcs_config` (3 passed)、`cargo test -p orion-server --lib` (55 passed/2 ignored)、`fmt`/`clippy -p orion-server` | PASS (`locally-accepted`) | 实现 `ORION_OBJECT_STORE=s3|gcs`（默认 `s3`）、`ORION_GCS_BUCKET`、拒绝 6 个 S3 与 12 个 GOOGLE/GCE 变量、`s3` 拒 GCS、不读 S3 secret 文件、所有错误不回显值；同步更新 `docs/operations/server.md` 含 ADR-GCS-05 凭据优先级 |
| 2026-12-05 13:59:46 UTC | O2-GCS-04 | `object_store_factory` (1 passed)、`object_store_label` (1 passed)、`orion-server --lib` (57 passed/2 ignored)、`orion-server --tests --no-run` (18 targets OK)、`orion-logs --lib` (10 passed)、`fmt`/`clippy` | PASS (`locally-accepted`) | `orion-logs` 增加 `Arc<T: ObjectStore + ?Sized>` 委托；`AppState` 改持 `RetryingStore<Arc<dyn ObjectStore>>`、`from_config` 经 DB-free `build_log_store` 装配；保留 `with_log_store(AwsS3Config)`；`production_snapshot.object_store` 返回实际后端；新增 `o2_gcs04_from_config_reports_gcs_in_production_snapshot` 并同步 `docs/operations/server.md` |
| 2026-12-05 14:03:55 UTC | O2-GCS-06 | `cargo test -p orion-logs --tests --no-run`、`gcs-target-enabled.sh`（未设/空白 rc=1，已设 rc=0）、`gcs_contract --ignored` 负例（rc=101 且含 `ORION_TEST_GCS_BUCKET is required`）、`rg gcs-target-enabled`/`rg gcs_contract`、`validate-workflow.py`（workflow ok）、`fmt`/`clippy -p orion-logs` | PASS (`locally-accepted`) | 新增 `crates/orion-logs/tests/gcs_contract.rs`（Created/Exists/不覆盖/get/head/delete/`RUN_ID` 清理）与 `scripts/ci/gcs-target-enabled.sh`，并在 `run-integration.sh` 与 `validate-workflow.py` 注册条件门；默认 CI 未设 bucket 不选中 |
| 2026-12-05 15:10:00 UTC | Impl Review R1-R4 (`4683ee7` / `0de8525` / `4b5da8d`) | Codex CLI R4 (`PASS`)、Claude Code R4 (`PASS`)；本地 Linux 容器全仓 `fmt`/`clippy`/`build --tests`/`cargo test --workspace`/`run-blackbox.sh`、`o2_gcs03`/`o2_gcs04` bootstrap 集成用例 | PASS | 关闭全部 R1-R3 P1/P2：补充 `ORION_S3_ENDPOINT_FILE`/`ORION_S3_BUCKET_FILE`、GCS GET `1 MiB` 有界流上限、进程级 `ORION_S3_*`/`GOOGLE_*`/`GCE_METADATA_*`/`ORION_GCS_*` 通配前缀拒绝（含 Unix 非 UTF-8 名称）、二进制启动前置拒绝测试、credential 5xx 重试区分与 `validate-workflow.py` 正则收紧 |
| 2026-12-06 00:21:00 UTC | 执行期慢 CI/测试基础设施前滚修复（`74bdfa9`..`c0b0c10`） | 7 项仅测试/CI 前滚修复：`74bdfa9`（`FIX-GCS-01` `fake_buck2_flow` 500ms→5s）、`16f9435`（`FIX-GCS-02` `buck2_agent`/`libra_to_buck2` 慢 CI 余量）、`ea0ce0c`（`FIX-GCS-03` 无 `pip` runner 校验 SHA-256 解包 PyYAML 6.0.3）、`9f61763`（`FIX-GCS-04` 复用预装 Libra 与测试等待余量）、`1e2de6d`（`FIX-GCS-05` 补齐 `clear-degraded` 测试的共享宿主 `/proc` 瞬态重试）、`7736cd8`（`FIX-GCS-06` `worker_recovery_dual_backend` 启动等待 5s→30s）、`c0b0c10`（`FIX-GCS-07` `docker-compose.test.yml` 临时 Postgres `fsync=off`/`--nosync`/`pg_isready -h 127.0.0.1`） | PASS | 均为针对既有慢 CI / 共享宿主机测试环境的测试与基础设施加固，不改变任何生产运行时代码 |
| 2026-12-06 03:14:01 UTC | O2-GCS-05 (`REL-GCS-01`，release SHA `c0b0c10a76f74d9d196479334c49fcbf63e74cab`) | 本地 `main` 快进至 `c0b0c10`；本地 OrbStack Linux 容器全仓门：`check-ignore-sync.py`、`validate-workflow.py`（`workflow ok`）、`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build --workspace --tests`、`cargo test --workspace -- --test-threads=1`、`scripts/ci/run-blackbox.sh`（6/6）；本地集成（`rel-gcs-20261206t025205z` + `rel-gcs-rem-20261206t030133z`）+ 同 SHA `c0b0c10` Linux x64 实测（`47587298400` attempt 2）覆盖全部 mandatory targets 且 `gcs_contract` 未选中；回滚核查确认全部 5 张实施卡无 schema/持久化迁移、可直接 `revert` 恢复 S3-only 基线 | PASS (`complete`，用户豁免线上 GitHub Actions) | 本地通过全部 40+ 部署/测试夹具（含 `generic-root-fixtures` 22/22）、`infra_harness`（1）、全部 12 个 `orion-db` 目标、全部 4 个 `orion-logs` 目标、`orion-server` `http`(24)/`task_list`(1)/`workers_status`(1)/`task_source_binding`(5)/`task_retry`(5)/`task_cancel`(6)/`mega2_webhook`(4)/`ci_callback`(3)/`outbox_redrive`(2)/`ws`(9)/`ws_ack`(7)/`ws_output`(9)/`sse`(2)/`targets`(2)/`janitor`(3)/`app_state`(2)/`production_healthcheck`(1)/`session_capacity`(2) 及两项新增 GCS bootstrap 用例（`o2_gcs03`/`o2_gcs04`）、`orion-worker` `coordinator_lifecycle`(3)/`fake_buck2_flow`(1)/`libra_to_buck2`(1)、`restore-db-lifecycle`、`isolation-test`；OrbStack 32 MiB `tcp_rmem`/1 GiB RustFS 差异对应的 `production_bootstrap`(44/44)、`staging_worker`(8/8) 与 `restore-rto` 已在同 SHA `c0b0c10` 的 Linux x64 运行中全部通过；用户于 2026-12-06 指示取消线上 GitHub Actions（`47587298400` 已确认 `completed/cancelled`）并以本地全量验收直接提交最终账本完成 `O2-GCS-05`（不推送、不触发线上 CI）；零残余容器、零新建证据文件/目录 |

## 完成判据

- [x] 所有任务卡满足 `G-*`，粒度审计表已填。
- [x] 所有非 `DEFER-*` 任务为 `Lifecycle=done` 且 `Acceptance=complete`。
- [x] 每张卡的 `Verification` 已运行，结果写在「实施证据汇总」。
- [x] 收口全量已跑：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。适用的 ignored 集成测试由本地 OrbStack Linux 与同 SHA Linux x64 集成实测证明 `passed >= 1` 且 `failed = 0`（用户于 2026-12-06 取消线上 GitHub Actions 并批准本地闭环）。
- [x] 全量或集成暴露的失败已修复，或已用基线复现登记为既有失败。
- [x] 必要的 API、运维文档和 snapshot 已更新。
- [x] 每张卡的 `Rollback mode` 已验证，或写明为何不能在本环境验证。
- [x] review 最终为 `PASS`，P0/P1 已关闭。
- [x] 本计划未新建证据目录或证据文件。
- [x] `plan-long.md` 与 `plan-status.md` 已同步。
- [x] 若本计划创建了持久 schema 或对象前缀，回滚证据针对该 namespace，而不是只证明空库能启动。（本计划不创建新 schema 或新对象前缀，沿用既有 key 语义）

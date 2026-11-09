# orion2 生产上线计划（2026-10-30）

## 文档职责

**执行版本：** 本文件是 PT-04 基本控制面之后的生产上线日期计划，模板为 `plan-template.md` `v2.14-orion`。

本文解决「控制面库与集成测试已完成，但正式二进制尚未提供服务，也没有可执行的发布、部署、恢复和切换路径」的问题。交付一个单 host、私网可用的 `orion-server`：正式二进制在依赖就绪后监听，经私网 reverse proxy 接收 `/v1` 流量，使用独立 PostgreSQL 与私有 RustFS，并具备不可变发布、staging、恢复演练与可回滚切换。

本文只规划任务，不宣称实现完成。生产发布、恢复与切换须在对应卡执行时另行确认当次授权和目标环境；计划编写不等于生产授权。

## 当前执行范围（2026-11-09）

用户已确认目前没有 production 环境，Orion2 是配合 mega2 的构建系统。当前执行限定为本机及隔离测试环境中的实现、fixture、构建和验证，不访问 GitHub/GitHub Actions、远端 registry、production Environment 或真实部署目标，也不推送远端。下文原始生产上线设计与远端 CI 记录保留为计划历史；它们不构成当前实施目标或验收门。每张未完成卡在开工前必须按当前代码和本地/测试环境重新界定行为、写集、依赖和验收；完成时只表示本地/测试验收完成，不表示生产已上线。每张卡仍在 `main` 上独立 Libra 提交。

### 适用范围

- 正式进程启动、跨进程单实例、依赖 preflight、优雅停止和运行期故障语义。
- 生产配置、JWT signer/rotation、私网反代、流式连接、readiness、日志与告警。
- 不可变镜像、release workflow、生产 Compose、备份恢复、staging 与生产切换。
- 必要的 CI、部署文档和计划内证据。

### 非目标

- 不实现真实 Buck2 runner、KVM/QEMU、image catalog HTTP 或 MegaUI；由 PT-05 至 PT-09 的独立计划承接。
- 不做多 scheduler HA、跨 host VM、多 region 日志复制或强制 mTLS。
- 不迁移、双读、双写或回填 Mega 历史数据；不恢复旧 Worker 或 `/v2`。
- 不把 staging-worker 当作生产 runner。它只用于 staging 真实 WS 协议验证，不进入生产镜像或生产环境。
- 不在生产制造 smoke task/log 数据。生产切换只做授权的 health/readiness 和签名只读验证。
- 不用本计划替代 PT-10 的完整产品迁移验收。

### 成功定义

- 正式二进制依次完成 advisory lock、migration、对象存储 preflight 后才 bind；锁丢失立即关闭 listener，启动失败不留下监听 socket。
- 私网 reverse proxy 后的 client 可完成 health/readiness 和受保护 API；staging 以同一候选镜像与真实 WS 客户端完成 create、dispatch、output、complete、retry、targets、SSE 与故障恢复。
- SIGTERM 有界关闭 HTTP、WS、SSE、janitor 与 DB 资源；普通 pool/S3 临时故障以有界退避和 readiness 503 表达，锁连接失效则 fail-closed，不伪装成功。
- 镜像非 root、依赖 digest 固定、发布可重建；staging 与生产切换使用完全相同的 digest/candidate SHA/deployment_sha。
- 备份在停止 server/janitor 的写入冻结与水位下保持一致，恢复到隔离 namespace 后可读回 task、attempt、manifest 和 chunk，目标 RPO <= 24 小时、RTO <= 60 分钟。
- 首次上线无先前 digest 时，回滚是关闭候选并恢复原调用路径，不虚构旧版本；回滚演练后重新部署候选并恢复 ready，最终只有一个 active control plane。
- 全部非延后卡 `Lifecycle=done` 且 `Acceptance=complete`，必要 CI、staging 和生产证据齐全后，才可把本上线计划标为已实现。

## 事实基线

核对日期 2026-10-30。行号在每张卡开工时按 ER-02 刷新。

| 类别 | 当前事实 | 证据 |
|---|---|---|
| workspace | 五个 crate，Rust 1.98.0，version `0.1.0`，`publish = false` | `Cargo.toml:1-46` |
| server 入口 | `main` 只 bind 后 `std::thread::park()`，没有 AppState 或 serve | `crates/orion-server/src/main.rs:1-13` |
| 控制面 | `serve` 有 session fence、单 pool guard、janitor 和 HTTP/WS/SSE；测试直接调用库内 serve | `crates/orion-server/src/lib.rs`、`http.rs:19-88` |
| 数据 | 有 migration 和 forward upgrade；正式入口未规定 migration、跨进程锁与 bind 的顺序 | `crates/orion-db/src/migrate.rs`、`crates/orion-db/migrations/`、`crates/orion-db/tests/forward_upgrade.rs` |
| object storage | `with_log_store` 配置 AwsS3，未配置时 logs unavailable；客户端构造不等于私有 bucket 可用 | `crates/orion-server/src/http.rs:46-63`、`crates/orion-logs/src/s3.rs` |
| 网络 | server 只接受 loopback，S3 只接受 `http://127.0.0.1:<port>`；普通容器 bridge 无法共享 loopback | `config.rs:92-103`、`orion-logs/src/s3.rs:64-83` |
| 配置 | 七个必填环境变量；无 secret file、pool、生产 issuer/audience 或 key rotation 接口 | `config.rs:8-49,128-137`、`orion-db/src/connect.rs` |
| JWT | server policy 固定 `https://orion.test/issuer`；没有生产 signer、key id 或重叠轮换窗口 | `crates/orion-contracts/src/jwt.rs` |
| 运行 | Tokio 未启用 `signal`；worker channel 无界；janitor 遇 DB 错误即停止并可使 serve 返回错误 | `Cargo.toml`、`orion-server/src/ws.rs`、`janitor.rs`、`lib.rs` |
| 发布部署 | 只有测试 Compose；无生产 Dockerfile、release workflow、生产 manifests、告警或恢复 runbook | `docker-compose.test.yml`、`docs/operations/server.md` |
| 测试 | 八个 server ignored target 有非零通过；未覆盖正式进程、部署 artifact、staging 或生产切换 | `scripts/ci/run-integration.sh`、`crates/orion-server/tests/` |
| 长期路线 | PT-04 已实现；PT-05 至 PT-10 是后续独立能力 | `docs/plan/plan-long.md:125-248` |

### 当前缺口

| ID | 缺口 | 影响 | 证据 | 计划动作 |
|---|---|---|---|---|
| GAP-01 | 正式 main 不启动控制面 | 进程无法提供 API | `main.rs:1-5` | PRD-01、PRD-44 |
| GAP-02 | migration、单实例与 bind 顺序未定 | 可有半初始化或多实例服务 | `main.rs`、`lib.rs` | PRD-02、PRD-03 |
| GAP-03 | 私有存储 readiness 未验证 | 可在 bucket 不可用时启动 | `http.rs:46-63` | PRD-04、PRD-47 |
| GAP-04 | 无共享取消、进程级优雅停止与 TTL 停止恢复 | 部署可能遗留后台任务或过期客户端无法恢复 | `lib.rs`、`janitor.rs`、`ws.rs` | PRD-21、PRD-45、PRD-05、PRD-46、PRD-74 |
| GAP-05 | 无生产配置、signer、密钥轮换与 pool 接口 | 无法安全签发和轮换凭证或限制连接 | `config.rs`、`jwt.rs`、`orion-db/src/connect.rs` | PRD-06、PRD-51、PRD-19、PRD-52 |
| GAP-06 | 容器 loopback 与私网反代拓扑未定义 | 容器之间无法访问 upstream/bucket | `config.rs`、`s3.rs` | PRD-07、PRD-53、PRD-54 |
| GAP-07 | WS/SSE 历史与实时队列无界且缺心跳/timeout 依据 | 反代 idle timeout 会误断流或耗尽内存 | `ws.rs`、`sse.rs` | PRD-25、PRD-08、PRD-55、PRD-22、PRD-56 |
| GAP-08 | 无 readiness 与运行期故障语义 | 临时故障会导致退出或健康误判 | `http.rs`、`janitor.rs` | PRD-09、PRD-57 |
| GAP-09 | 无脱敏日志、外部信号、textfile、采集、告警、发布身份、CI 守门、工具 pin、FD 重读与镜像 resolver | 无法定位故障或防止未验证 artifact 发布 | 当前无告警与部署校验 | PRD-10、PRD-26、PRD-33、PRD-42、PRD-29、PRD-34、PRD-27、PRD-43、PRD-35、PRD-41、PRD-30、PRD-69 至 PRD-72、PRD-76、PRD-78、PRD-81、PRD-83、PRD-84、PRD-86 至 PRD-97、PRD-101、PRD-103、PRD-11 至 PRD-13 |
| GAP-10 | 无生产部署、repository、只读身份、正文备份、隔离恢复、不可变 bundle、operations resolver、原子安装、安装守门与 staging | 无法证明恢复、候选镜像和故障行为 | 无部署/恢复/staging 证据 | PRD-13、PRD-59、PRD-32、PRD-36、PRD-60、PRD-14、PRD-61、PRD-62、PRD-23、PRD-63、PRD-73、PRD-82、PRD-77、PRD-90、PRD-96、PRD-102、PRD-28、PRD-37 至 PRD-40、PRD-31、PRD-79、PRD-75、PRD-85、PRD-88、PRD-94、PRD-80、PRD-49、PRD-107、PRD-15、PRD-64、PRD-65、PRD-16、PRD-67、PRD-66 |
| GAP-11 | 无生产调用方、线上实现、首次回滚和正式切换定义 | 无法证明实际上线或可逆切换 | 无生产 caller 与 runbook | PRD-68、PRD-98 至 PRD-100、PRD-104 至 PRD-106、PRD-97、PRD-24、PRD-17、PRD-50 |
| GAP-12 | 上线证据未收口 | 可能把库测试误当生产完成 | 无本计划执行证据 | PRD-18 |

## 与其它计划的关系

| 计划/文档 | 关系 | 本计划处理 |
|---|---|---|
| `plan-20261027-basic-control-plane.md` | 已完成的 PT-04 基础控制面 | 复用实现与测试，不重做 62 张卡，只补生产运行缺口 |
| `plan-long.md` PT-04 | 基础能力已实现 | 保留该事实，另登记本上线计划，不宣称 PT-05 至 PT-10 已完成 |
| `plan-long.md` PT-05 至 PT-10 | 后续独立能力 | 保持其状态；本计划只提供 server 可运行环境，不替代完整产品迁移 |
| `plan-20260915.md` | 未执行的旧 PT-04 | 继续关闭，不派工、不链接为现行规范 |
| mega2 / megaui 各自计划 | 外部仓库与调用方 | 不改源码；切换只接受明确的新 control path 与授权证据 |

执行时以本文件和当前 checkout 为准。不得把库测试通过解释成已上线。

## 评审结论与修订记录

| 维度 | 结论 | 修订动作 |
|---|---|---|
| 合理性 | 先修运行时与前置发布工具，再构建/部署同一 digest，避免发布旧代码 | PRD-01 至 PRD-10、PRD-69 至 PRD-72、PRD-76、PRD-78 先于 PRD-11 至 PRD-13 |
| 可行性 | 单 host host-network、loopback upstream、独立 DB/bucket 可形成最小上线闭环 | 不引入 HA 或真实 runner |
| 任务卡粒度 | 将 readiness、反压、日志告警、备份、发布身份、root 拒绝、resolver 与 staging 拆成独立轴 | 一百零七张串行卡，无 L/XL/EX |
| 依赖与顺序 | 运行时 → 镜像 → 发布 → 部署 → 备份 → staging → 生产切换 | 无环、无旧代码发布 |
| 完整性 | 补 CI artifact 校验、部署/恢复/staging/生产证据，不只 CI cargo tests | 每卡有专属验证 |
| 安全性 | host 私网、匿名 bucket 拒绝、独立 staging trust domain、secret file 与轮换 | PRD-04、PRD-06、PRD-19、PRD-07、PRD-16 |
| 功能正确性 | 锁 → migration → preflight → bind；锁失效关闭服务，普通依赖故障 readiness 503 | PRD-02 至 PRD-04、PRD-09 |
| 接口兼容 | 保持既有 `/v1`；新 readiness 与公开行为同卡更新契约与 snapshot | PRD-09 |
| 数据流与控制流 | 写入冻结和水位保证 DB/object 一致；恢复只进隔离 namespace | PRD-14、PRD-23 |
| 性能与容量 | pool、body、pending、分页、WS/SSE 队列、启动与停机均有界 | PRD-05、PRD-06、PRD-25、PRD-08、PRD-22 |
| 可靠性与容错 | 普通 pool/S3 故障退避，锁失效退出；A→B→A 回滚后 redeploy，不虚构旧 digest | PRD-03、PRD-09、PRD-24、PRD-17 |
| 可维护性 | 结构化配置、专属 CI 校验、同一 digest/deployment_sha 贯穿发布/staging/切换 | PRD-06 至 PRD-18、PRD-20 至 PRD-28 |

### 修订历史

| 时间 | 触发 | 变更内容 | 原卡 → 新卡 | 受影响的引用 |
|---|---|---|---|---|
| 2026-10-30 07:00:19 UTC | 按 v2.14-orion 成稿 | 建立十四卡上线计划 | 无 → 初版 | `plan-long.md`、`plan-status.md` |
| 2026-10-30 07:27:01 UTC | Codex 与 Claude R1 FAIL | 重排运行时先于镜像；补单实例、生产 signer、host 拓扑、独立 readiness/日志、备份水位与生产切换；改为十八卡 | 初版 PRD-01 至 14 → PRD-01 至 18 | 全计划、审计表、状态视图 |
| 2026-10-30 08:16:54 UTC | Codex 与 Claude R2 FAIL，执行 R3 修订 | 拆分 JWT 与 staging 客户端；专用锁连接及失锁 fail-closed；校正命令与 startup 取消、SSE 有界分页、版本/镜像同 SHA、真实告警与备份、最终 redeploy | PRD-06 → PRD-06+PRD-19；PRD-15 客户端 → PRD-20；全计划二十卡 | 顺序、依赖、写集、审计表、矩阵、状态视图 |
| 2026-10-30 09:06:26 UTC | Codex 与 Claude R3 FAIL，执行 R4 修订 | 取消原语前置；SSE/WS、备份/恢复、回滚/切换拆卡；HeadObject sentinel、外部告警信号、candidate/deployment SHA、对象正文、内部 ready、测试清理与 12 小时备份补齐 | 新增 PRD-21 至 PRD-24；全计划二十四卡 | 全部卡片、依赖、粒度、矩阵、状态视图 |
| 2026-10-30 10:03:24 UTC | Codex 与 Claude R4 FAIL，执行 R5 修订 | 继续按独立谓词拆分 SSE 历史、外部信号、告警与备份调度；锁定监控 loopback；release 正向白名单、最终 operations bundle、A→B→A 演练及实现细节补齐 | 新增 PRD-25 至 PRD-28；全计划二十八卡 | 全部卡片、依赖、粒度、矩阵、状态视图 |
| 2026-10-30 10:45:49 UTC | Codex 与 Claude R5 FAIL，执行 R6 修订 | 拆分信号/采集/规则/通知；新增 repository、恢复 DB bootstrap 与独立 operations release；恢复先于 bundle；补真实身份、成员清单、发布工具和测试细节 | 新增 PRD-29 至 PRD-32；全计划三十二卡 | 全部卡片、依赖、粒度、矩阵、状态视图 |
| 2026-10-30 11:17:58 UTC | Codex R6 FAIL、Claude R6 PASS，执行 R7 修订 | 再拆 textfile、node-exporter、Prometheus、触发验收与来源只读身份；修正祖先方向、文件权限、显式成员、blob 校验和原子安装 | 新增 PRD-33 至 PRD-36；全计划三十六卡 | 全部卡片、依赖、粒度、矩阵、状态视图 |
| 2026-10-30 11:52:05 UTC | Codex R7 FAIL、Claude R7 PASS，执行 R8 修订 | 再拆 textfile ACL/原子发布、告警规则/触发/恢复与四类 bundle 成员；明确 operator_tool_sha、双 checkout、统一安装根与实际 run 的 unchanged 检查 | 新增 PRD-37 至 PRD-43；全计划四十三卡 | 全部卡片、依赖、粒度、矩阵、状态视图 |
| 2026-10-30 12:54:51 UTC | Codex R8 FAIL、Claude R8 PASS，执行 R9 修订 | 按独立谓词重写 AC；集中发布契约与 component 验证；区分工具 SHA、锁定最终 release head、补唯一 run 查询、统一 ops.env 与清理陈旧引用 | PRD-01 至 PRD-43 内容修订，仍为四十三卡，无 EX | 全部卡片、粒度审计、发布与恢复契约、状态视图 |
| 2026-10-30 14:03:45 UTC | Codex R9 FAIL、Claude R9 PASS，执行 R10 修订 | 真正拆分动态行为；新增二十五卡；补 run-name、唯一 resolver、dispatch/watch/download/artifact 验证；区分 release/operator 工具证据与只读安装 | 新增 PRD-44 至 PRD-68；全计划六十八卡，无 EX | 全部卡片、依赖、粒度审计、矩阵、里程碑、状态视图 |
| 2026-10-30 14:59:55 UTC | Codex 与 Claude R10 均 FAIL，执行 R11 修订 | 维护静默前移并接入备份 service；补 staging/生产默认根安装；分离发布写与证据只读身份；登记/回读发布输入；resolver 分模式并补负例；收紧静态快照与原子发布验收 | PRD-01/04/11/12/20/28/31/37-40/42/44/49/63/18 修订，仍六十八卡 | 发布契约、依赖、粒度审计、矩阵、状态视图 |
| 2026-10-30 15:33:31 UTC | Codex 与 Claude R11 均 FAIL，执行 R12 修订 | 新增 gh-as 角色执行器与 check-ci-green，消除 jq 展开错误；PRD-37 直接依赖 PRD-28；component 补 CI 守門；安装工具记录 install_tool_sha；补告警失败继续备份与全部陈旧引用 | PRD-01/11/12/28/31/37-40/42/44/49/63 修订，仍六十八卡 | 发布契约、依赖、粒度审计、矩阵、状态视图 |
| 2026-10-30 15:59:05 UTC | Codex 与 Claude R12 均 FAIL，执行 R13 修订 | 新增 PRD-69 前置角色执行器与 CI 守门；read 支持非秘密 Environment variable 唯读且禁止 variable set；发布 allow-list 不再允许修改自身身份工具；migration 拆为八项结果；resolver 状态矩阵、smoke TTL 上限、告警失败 counter/log、install_tool_sha 与 detached HEAD 验证补齐 | 新增 PRD-69；全计划六十九卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 16:28:04 UTC | Codex 与 Claude R13 均 FAIL，执行 R14 修订 | 角色 ACL、凭证进程、CI 选择/判定、镜像/operations resolver 选择/状态、lease 恢复与 installer 写入前守门拆卡；resolver 和身份 fixture 从发布写集移除；PRD-12 直接依赖 PRD-11；安装前验证 detached/clean/non-symlink/blob/content | 新增 PRD-70 至 PRD-78；全计划七十八卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 17:03:44 UTC | Codex 与 Claude R14 均 FAIL，执行 R15 修订 | PRD-74 移到镜像前并收敛 TTL 客户端恢复与正式 binary smoke；新增 PRD-79 拥有原子安装；PRD-75 固定 blob、PRD-49 记录实际 SHA；固定仓库/query、直接 resolver checker、纯本地 installed-record 与 CI 接入补齐 | 新增 PRD-79；全计划七十九卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 17:45:04 UTC | Codex 与 Claude R15 均 FAIL，执行 R16 修订 | 补齐 PRD-10/32/63/69 依赖边；精确绑定 workflow/变量；新增 PRD-80 拒绝恢复；全程 Libra；登记 resolver SHA 与 installer blob；所有 release 直验固定 checker 并在 watch 后比对 completed-success run ID | 新增 PRD-80；全计划八十卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 18:23:00 UTC | Codex 与 Claude R16 均 FAIL，执行 R17 修订 | 三角色专属 fd 与工具 SHA 登记；新增 PRD-81/82 独立 wait-created；PRD-80 拥有最终 installer 修复和 blob 登记；PRD-49 显式 head/source 并实际执行固定 resolver；read 变量名、固定 checkout 路径与 stale 引用补齐 | 新增 PRD-81、PRD-82；全计划八十二卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 19:09:06 UTC | Codex 与 Claude R17 均 FAIL，执行 R18 修订 | 新增 PRD-83 统一 pin 断言与登记、PRD-84 同角色零偏移重读、PRD-85 写入前拒绝；pin 只在授权步骤读取 Environment，CI 仅离线 fixture；fault-injection 限制临时 RUN_ID 根，禁止生产/默认根/ambient 启用 | 新增 PRD-83 至 PRD-85；全计划八十五卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 19:48:10 UTC | Codex 与 Claude R18 均 FAIL，执行 R19 修订 | 新增 PRD-86 独立信任根、PRD-87 来源拒绝、PRD-88 fixture sentinel、PRD-89/90 同 root resolver；全部授权命令先经 pin wrapper，真实 os.pread、aggregate wait 与 caller/fixed-root blob 比对补齐 | 新增 PRD-86 至 PRD-90；全计划九十卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 20:34:00 UTC | Codex 与 Claude R19 均 FAIL，执行 R20 修订 | 新增 PRD-91 至 PRD-97 拆分动态拒绝；out-of-band SHA、root 权限与旧 root 轮换取代自登记；实际 resolver 固定绝对路径；PRD-97 固定操作工具并补生产 operator gate | 新增 PRD-91 至 PRD-97；全计划九十七卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 21:37:03 UTC | Codex 与 Claude R20 均 FAIL，执行 R21 修订 | 新增 PRD-98 至 PRD-100 线上实现与 PRD-101/102 aggregate；补全旧 root 权限/blob 与 caller/fixed 比较；单一共享 production pin；staging provenance、release-tool root 与观察窗口明确 | 新增 PRD-98 至 PRD-102；全计划一百零二卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 22:43:35 UTC | Codex 与 Claude R21 均 FAIL，执行 R22 修订 | 新增 PRD-103 通用 root、PRD-104 回滚终态、PRD-105 失败恢复、PRD-106 隔离与 PRD-107 staging provenance；分离 installed verifier root；最终 pin 先验后写并补独立内容 SHA-256 | 新增 PRD-103 至 PRD-107；全计划一百零七卡 | 发布契约、全部依赖、粒度审计、矩阵、里程碑与状态视图 |
| 2026-10-30 23:26:46 UTC | Codex 与 Claude R22 均 FAIL，执行 R23 修订 | 修正 cat-file/quoting 并以 shlex 与 bash -n 守门；PRD-95/96 改由受信 pin root 做 pre-pin 验证；PRD-49 与六张 staging 卡固定绝对工具路径并校验磁盘内容；拆分 G-03 谓词；隔离顺序改为 PRD-105 → PRD-100 → PRD-106 → PRD-97，最终 blob 重跑 isolation；补齐 PRD-103 ownership 与 PRD-16 writeset | PRD-95/96/49/107/104/24/17/100/106/97/16 修订，仍为一百零七卡，无 EX | 发布契约、实施顺序、全部依赖、粒度审计、矩阵、里程碑、状态视图与 review log |
| 2026-10-30 23:50:57 UTC | Codex R23 FAIL、Claude R23 PASS，执行 R24 修订 | PRD-12/31/37-40 在每次 verifier/checker 调用前校验固定 blob、HEAD 与磁盘 SHA-256；resolver/install/staging root 绑定 out-of-band expected SHA；consumer 与 closeout 改由受信 pin root 验 fixed root 并核对内容；PRD-80 登记前比对 installer 内容；PRD-95/96 以守卫分组避免函数未定义；PRD-107 拆分混合 AC | PRD-12/31/37-40/49/95/96/107/80/18 修订，仍为一百零七卡，无 EX | 发布契约、授权命令、粒度审计、状态依赖、review log |
| 2026-11-09 06:59:22 UTC | 用户确认当前无 production 环境，Orion2 是 Mega2 构建系统，并取消后续 Codex/Claude review | 将现行执行范围限定为本机/隔离测试环境，排除 GitHub Actions、远端 registry、production Environment、真实部署与推送；未完成卡逐卡按本地行为重基线。PRD-76 改为本地 image record；PRD-89 改为本地 resolver root/path 守门 | PRD-76、PRD-89 已重基线；其余未完成卡在执行前逐卡重基线 | 任务卡、状态视图、后续卡验收与依赖 |
| 2026-11-09 07:35:38 UTC | PRD-101 本地 aggregate 重基线 | 将远端 selection/wait/state checker wiring 改为把本地 image-record fixture 纳入 `scripts/ci/run-integration.sh`，并要求失败传播与本地 evidence 收口 | PRD-101 适配为本地测试环境，依赖改为 PRD-89、DEP-02 | PRD-101、状态视图、integration runner 与运维说明 |

## 执行期指令（2026-11-09）

- 用户取消本计划后续 Codex 与 Claude review。此前的计划和任务 review 记录是历史事实，保留原样；不再启动或等待新的 Codex/Claude review。
- 后续卡只做本地代码/差异核查、`.env.test` 与 Compose 测试、各卡专属 fixture 和本地 Libra 提交；不启动 Codex/Claude review，不推送远端，不触发或查询 GitHub Actions。
- 不得以 review 已取消為由把未通過其它適用的本地驗收門之卡標為完成；ER-05 的 review 阻斷僅對本計劃後續正式 Codex/Claude review 不適用。
- 用户另确认：目前没有 production 环境，orion2 是配合 mega2 的构建系统；本计划后续工作只在本地/测试环境进行，GitHub 不属于设计。不得访问 GitHub API/Actions/gh-as，不得推送远端，不得写入 production Environment，也不得执行 staging/production host 或 registry 操作。
- 现有未完成卡把 GitHub CI、Actions run 与 production Environment 写成验收门，与上述架构和执行边界冲突。保留已完成卡的历史证据；继续前须将未完成卡按本地 `.env.test`、Compose 与 fixture 验收重基线，不得以本地通过伪称原外部门已通过。远端推送会触发仓库外 CI，故每卡只提交到本地 `main`。
- 重基线前，受影响卡的原 GitHub/production 命令只保留为历史要求，不执行；Acceptance 保持未完成，直到计划正文写明其有效的测试环境验收。

### 修订记录补充

| 时间 | 触发 | 变更内容 | 原卡 → 新卡 | 受影响的引用 |
|---|---|---|---|---|
| 2026-11-08 16:27:39 UTC | 用户取消后续 Codex/Claude review | 保留既有评审历史；后续任务卡与计划收口不再要求或启动 Codex/Claude review；其它验收与 CI 门不变 | 执行期指令，无任务卡行为范围变更 | ER-05 执行说明、完成判据、plan-status |
| 2026-11-09 00:09:40 UTC | PRD-76 角色门核对 | 修正生产登记 Verification：原单一 shell 未隔离 read 与 variable FD，改为逐次关闭未选 FD、只向 gh-as 提供当前角色变量，并固定核对实现提交 SHA | PRD-76 → PRD-76（行为范围不变） | PRD-76 Verification、Production Environment 初始登记 |
| 2026-11-09 04:47:53 UTC | 用户纠正 Orion2 执行环境与架构 | 明确无 production 环境、仅测试环境、GitHub 不属于设计；停止 Actions/Environment 外部操作，将未完成卡的相关门标为待重基线；保留已完成卡历史证据 | 执行期指令、PRD-76 执行状态 | PRD-76 与后续未完成卡、plan-status |
| 2026-11-09 06:34:47 UTC | 用户追问 GitHub Actions 的设计必要性 | 确认 Actions 不是 Orion2/Mega2 设计依赖；后续只在本地 `main` 做本地提交，不推送远端；记录 workspace、integration 与 PRD-76 离线 fixture 的测试结果，PRD-76 仍须改为本地产物行为后方可完成 | 执行期验收、PRD-76 | 执行期指令、PRD-76、plan-status |
| 2026-11-09 06:51:33 UTC | PRD-76 本地化实现与验收 | 新增本地 `orion2.image-run.v1` record verifier 与 23 项离线 fixture；移除 GitHub Actions/production Environment 作为本卡输入，旧远端记录只留历史；workspace fmt、Clippy、test、test-build 与 284 项 integration evidence 通过 | PRD-76 重基线后完成 | PRD-76、`operations/release.md`、plan-status |
| 2026-11-09 08:04:01 UTC | PRD-95 原 fixed checkout/Environment pin 与本地设计不符 | 将 root 验收限定为本地 image-record resolver 的 canonical 文件系统信任链：核对祖先目录属主/写权限及 resolver 文件权限；移除 GitHub、production pin、detached checkout 与外部登记门 | PRD-95 重基线为本地 root 权限守门 | PRD-95、实现顺序与依赖、矩阵、验证矩阵、plan-status |
| 2026-11-09 09:05:14 UTC | PRD-11 与 Mega2 构建系统的本地测试范围对齐 | 将不可执行的 production OCI/registry/GitHub Environment 卡改为固定 offline/locked 的 `orion-server` build 与本地 image-run record producer；取消版本 bump 和远端权限依赖，record 只供 PRD-76 resolver 本机测试 | PRD-11 重基线为本地构建 record producer | PRD-11、PRD-76、PRD-12 前置、矩阵、operations/release.md、plan-status |
| 2026-11-09 09:45:17 UTC | PRD-11 本地验收完成 | 固定离线构建成功；producer record 被 resolver 读取；7/7 producer fixture、39/39 resolver fixture、35 项 command-contract、Cargo 门与 33 组本地 integration 通过；无远端 D 门 | PRD-11 重基线后完成 | PRD-11、实施证据汇总、plan-status |
| 2026-11-09 09:54:00 UTC | 用户澄清 GitHub Actions 不属于 Orion2/Mega2 构建系统设计 | 将 PRD-12 的 registry/workflow 发布行为改为从 PRD-11 本地二进制及 PRD-76 本地 record 生成可校验、不可覆盖的 content-addressed bundle；不访问 GitHub、Actions、registry 或 production | PRD-12 重基线为本地 build bundle 打包与验证 | PRD-12、依赖矩阵、状态视图、operations/release.md、本地 integration fixtures |
| 2026-11-09 10:49:55 UTC | PRD-13 开工前按本地测试范围重基线 | 移除生产依赖部署、registry、Actions 与 production Environment 行为；改为安全消费 PRD-12 本地 bundle，并通过现有 RUN_ID 隔离 integration runner 启动正式二进制、验证 bootstrap/health/shutdown；fixture 本地接线，不增加新 Compose 项目 | PRD-13 重基线为本地 build bundle 运行时冒烟 | PRD-13、依赖与矩阵、operations/release.md、run-integration.sh、plan-status |
| 2026-11-09 11:20:50 UTC | PRD-13 本地验收完成 | PRD-11 producer/PRD-12 packager 生成的 build ID `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7` 由 smoke driver 验证并抽取；35 项 fixture、33 组 integration、evidence、Cargo gates 均通过 | PRD-13 六条 AC、五项 Verification 完成，Lifecycle/Acceptance 设为 done/complete | 本机/隔离测试、run-integration、plan-status；无 GH/Actions/registry/production/远端操作 |
| 2026-11-09 11:31:22 UTC | PRD-59 开工前按用户澄清重基线 | 将“staging/production 部署”改为本地 RUN_ID namespace 隔离、匿名 storage 拒绝与 test-only JWT 双向拒绝；明确 `RUSTFS_UNSAFE_BYPASS_DISK_CHECK` 仅测试拓扑，移除真实环境、凭证、GitHub/Actions 与 Mega 数据依赖 | PRD-59 重基线为本地测试 trust profile 与资源隔离验收 | PRD-59、任务矩阵、验证矩阵、operations/staging.md、plan-status |
| 2026-11-09 11:59:41 UTC | PRD-32 开工前按本地测试范围重基线 | 将独立生产备份 repository、加密正文与容量主机检查改为纯本地临时目录中的合成成员协议；保留 manifest/checksum、`.complete`、7 日/4 周保留、key-id 引用与容量边界 fixture；移除生产存储/密钥、DEP-PRD-01 与 Mega 数据依赖 | PRD-32 重基线为本地合成备份完成协议与保留 | PRD-32、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 12:32:06 UTC | PRD-36 开工前按本地测试范围重基线 | 把生产 DB/object 来源身份、secret manager 与远端备份依赖改为 RUN_ID 隔离 PostgreSQL/RustFS 合成非管理员角色；保留只读权限 read-back、真实 INSERT/UPDATE/DDL/PUT/DELETE 拒绝验证及清理；移除 DEP-PRD-01 | PRD-36 重基线为 RUN_ID 本地来源身份权限 | PRD-36、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 13:38:43 UTC | PRD-60 开工前按本地测试范围重基线 | 将生产 server/janitor 停写、listener/连接关闭改为可复现的本地并发状态机 fixture；验证准入 fence、在途写入 drain、DB 全局 watermark 与每个 attempt 的 committed sequence 同一快照；以 1 GiB 逻辑字节计量，不创建正文；移除生产主机与 DEP-PRD-01 | PRD-60 重基线为本地合成冻结 fence 与一致性水位 | PRD-60、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 14:14:23 UTC | PRD-14 开工前按本地测试范围重基线 | 将真实 pg_dump/object 正文、secret manager、production repository 与成功解冻命令改为 RUN_ID 绑定的微型合成数据、临时测试密钥、OpenSSL 加密/认证与 PRD-32 原子 `.complete` fixture；只在完整 checksum 与解密回读成功后释放 PRD-60 本地 freeze；1 GiB 仅为逻辑负载，不生成大正文；移除 DEP-PRD-01、远端与生产验收 | PRD-14 重基线为本地合成加密备份与成功解冻 | PRD-14、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 15:12:18 UTC | PRD-61 开工前按本地测试范围重基线 | 将生产备份失败后的真实服务解冻、告警通道与部署 artifact 检查改为同 RUN_ID 本地 fixture 的部分结果清理、冻结状态恢复和脱敏内存告警事件；限定只删除本次未验证/失败目录，验证 A/B RUN_ID 隔离；移除 DEP-PRD-01 与外部/生产操作 | PRD-61 重基线为 RUN_ID 本地失败恢复与告警事件 | PRD-61、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 15:42:00 UTC | PRD-61 本地失败恢复验收完成 | 增加精确 RUN_ID/backup ID 清理、恢复 freeze admission 与固定 reason 内存事件；开始前失败、发布后失败、清理拒绝及 A/B isolation 10/10 fixture 通过；local integration 33/284、evidence、Cargo 门均通过 | PRD-61 in-progress → done/complete | PRD-61、operations/backup-restore.md、实施证据汇总、plan-status |
| 2026-11-09 15:51:33 UTC | PRD-62 开工前按本地测试范围重基线 | 将生产 pg_restore 权限生命周期改为 RUN_ID 隔离 Postgres 测试服务内的合成 `pg_dump`/`pg_restore`；验证短效非 superuser admin、限域 restore role、撤权清理与 target-only runtime role；移除部署脚本、DEP-02、DEP-PRD-01 与外部/生产操作 | PRD-62 重基线为 RUN_ID 本地 PostgreSQL 恢复角色生命周期 | PRD-62、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |
| 2026-11-09 16:47:01 UTC | PRD-62 本地验收完成 | 实际合成 `pg_dump`/`pg_restore` fixture 覆盖角色最小权限、target-only 只读 runtime、失败退出清理；33 targets/284 passed integration、证据检查、Cargo T-5 门通过 | PRD-62 in-progress → done/complete | PRD-62、operations/backup-restore.md、实施证据汇总、plan-status |
| 2026-11-09 17:02:59 UTC | PRD-23 开工前按本地测试范围重基线 | 将生产隔离恢复、host/proxy health、远端工具 provenance 与部署 artifact 检查改为本机 RUN_ID PostgreSQL/RustFS test service 中实际 1 GiB 合成对象的加密 bundle、custom-format DB restore、跨存储关系与 RTO；未知版本、marker/member checksum 负例须在目标写入前拒绝；移除 DEP-02、DEP-PRD-01 与所有外部/生产操作 | PRD-23 重基线为 RUN_ID 本地合成 1 GiB 恢复与 RTO | PRD-23、任务矩阵、验证矩阵、operations/backup-restore.md、run-integration.sh、plan-status |

| 2026-11-09 17:46:30 UTC | PRD-23 本地验收完成 | 1 GiB 加密合成 bundle、跨 PostgreSQL/RustFS 恢复与关系核验；六类坏 bundle/HMAC 负例、完整 integration/evidence/cleanup、workspace T-4/T-5 门 | 33 组共 284 passed、0 failed、0 ignored；`evidence ok`；本地 RTO 35.484 秒；七项 AC 与三项 Verification 全部通过 | PRD-23 in-progress → done/complete；只限本机/隔离测试环境；本地 `main` 单卡签名提交，不推送，不访问 production、GitHub/Actions 或远端 |

| 2026-11-09 17:56:31 UTC | PRD-63 开工前按本地测试范围重基线 | 将 systemd ExecStartPre、Alertmanager runtime API 与生产 backup smoke 改为 RUN_ID 本地 fake-clock silence、stub 失败 counter/log 和合成 backup callback；无生产路径、网络或外部依赖 | PRD-63 重基线为纯本地维护静默与告警失败继续备份，Acceptance 保持未完成直到全部本地门通过 | PRD-63、任务矩阵、验证矩阵、operations/backup-restore.md、plan-status、integration runner |

| 2026-11-09 18:46:20 UTC | PRD-63 本地验收完成 | 10/10 专属 fake-clock/counter/callback fixture、33 项 command-contract、Python/shell syntax、17 项文档相对链接、完整 integration/evidence/cleanup、workspace T-5 gates | 33 组 284 passed、0 failed、0 ignored；`evidence ok`；1 GiB 本地 RTO 22.027 秒；八项 AC 与三项 Verification 全部通过 | PRD-63 in-progress → done/complete；仅本地 RUN_ID synthetic fixture，无 systemd、Alertmanager、网络、production 或远端访问；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 18:51:06 UTC | PRD-73 按使用者确认的构建系统边界重基线 | 将 GitHub Actions `workflow_dispatch` run selection 改为 `scripts/test-infra` 中纯内存合成记录快照的 component/final 唯一选择 fixture；依赖移除 DEP-02、DEP-PRD-04，不再修改 release/deploy 生产路径 | PRD-73 保持 in-progress/空，等待本地 fixture、integration 与 Cargo T-4 验收 | PRD-73、任务矩阵、验证矩阵、run-integration.sh、plan-status |
| 2026-11-09 19:40:15 UTC | PRD-73 本地验收完成 | 12/12 operations selector fixture、33 项 command-contract、Python/shell syntax、完整 integration/evidence/cleanup、workspace T-4 gates | RUN_ID `prd-73-final-20261109t191927z`：33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB local restore RTO 35.636 秒；主与五个派生 RUN_ID cleanup 通过 | PRD-73 八项 AC、三项 Verification 完成并设为 done/complete；仅内存合成快照与本机隔离测试环境，不访问 GitHub/Actions、network、registry、production 或远端；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 19:42:14 UTC | PRD-82 按使用者确认的构建系统边界重基线 | 将 GitHub queued/in_progress run wait 改为本地合成 operations `queued`/`running` 状态的独立有限快照等待；依赖移除 DEP-02、DEP-PRD-04，不新增 release resolver 或生产路径 | PRD-82 保持 in-progress/空，等待本地 fixture、integration 与 Cargo T-4 验收 | PRD-82、任务矩阵、验证矩阵、run-integration.sh、plan-status |
| 2026-11-09 20:05:42 UTC | PRD-82 本地验收完成 | 12/12 有界 operations wait fixture、33 项 command-contract、Python/shell syntax、完整本地 integration/evidence/cleanup、workspace T-4 gates | RUN_ID `prd-82-final-20261109t194429z`：33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB local restore RTO 35.279 秒；主与五个派生 RUN_ID cleanup 通过；Cargo fmt、Clippy、workspace tests 与 test-target build 全通过 | PRD-82 八项 AC、三项 Verification 完成并设为 done/complete；仅本地合成快照与隔离测试环境，无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 20:09:15 UTC | PRD-77 按使用者确认的构建系统边界重基线 | 将 GitHub completed-success、protected Environment 与已安装记录 resolver 改为纯内存的本地 operations 完成状态及 installed-record 元数据一致性 fixture；不读真实 Environment、不读写安装文件、不调用 resolver 或外部服务；依赖仅保留 PRD-82 | PRD-77 重基线为本地合成 completed-success/source/head 校验，保持 in-progress/空直至本地门通过 | PRD-77、任务矩阵、验证矩阵、run-integration.sh、plan-status |
| 2026-11-09 20:36:49 UTC | PRD-77 本地验收完成 | 15/15 operations record fixture、PRD-73/82 selector/wait fixture、32 项 command-contract、Python/shell syntax、完整本地 integration/evidence/cleanup、workspace T-4 gates | RUN_ID `prd-77-final-20261109t2015z`：33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB local restore RTO 35.139 秒；主与五个派生 RUN_ID cleanup 通过；Cargo fmt、Clippy、workspace tests 与 test-target build 全通过 | PRD-77 八项 AC、三项 Verification 完成并设为 done/complete；仅内存合成记录与本机隔离测试环境，无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 20:43:43 UTC | PRD-90 按使用者确认的构建系统边界重基线 | 将 GH resolver/gh-as 授权 root、protected pin 与远端 blob 检查改为本地 record fixture 的 canonical module-root 与同目录 selector helper 校验；覆盖 hostile CWD、missing/non-regular/symlink；不连接 GitHub、Actions、network、registry、production 或外部服务；依赖仅保留 PRD-77 | PRD-90 重基线为本地 operations record fixture root-binding，保持 in-progress/空直至本地门通过 | PRD-90、任务矩阵、验证矩阵、run-integration.sh、plan-status |

| 2026-11-09 21:07:46 UTC | PRD-90 本地验收完成 | 7/7 operations root fixture、15/15 record fixture、PRD-73/82 selector/wait fixtures、32 项 command-contract、Python/shell syntax、完整本地 integration/evidence/cleanup、workspace T-4 gates | RUN_ID `prd-90-final-20261109t2047z`：33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB local restore RTO 32.528 秒；主与五个派生 RUN_ID cleanup 通过；Cargo fmt、Clippy、workspace tests 与 test-target build 全通过 | PRD-90 七项 AC、三项 Verification 完成并设为 done/complete；只运行本地临时 root 与合成快照，不访问 GitHub/Actions、network、registry、production 或远端；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 21:10:11 UTC | PRD-102 按使用者确认的构建系统边界重基线 | 将 operations resolver selection/wait/state 命令聚合改为 PRD-73 selector、PRD-82 wait、PRD-77 record、PRD-90 root 四个独立本地 Python fixture subprocess；任一失败即 aggregate 非零；不连接 GitHub、Actions、network、registry、production 或外部服务；依赖仅保留 PRD-90 | PRD-102 重基线为本地 operations fixture aggregate，保持 in-progress/空直至本地门通过 | PRD-102、任务矩阵、验证矩阵、run-integration.sh、plan-status |
| 2026-11-09 21:33:01 UTC | PRD-102 本地 operations fixtures aggregate 验收 | aggregate 专属 4/4；四个子 fixture 各自通过（selector 12、wait 12、record 15、root 7）；plan command-contract 32 项、Python/shell syntax、`libra diff --check`；RUN_ID `prd-102-final-20261109t2112z` 完整 integration/evidence/cleanup；workspace fmt、Clippy、`.env.test` tests、test-target build | aggregate failure propagation 与单一 integration wiring 通过；integration 33 组/284 passed/0 failed/0 ignored，`evidence ok`，主及五个派生 RUN_ID cleanup 通过；1 GiB 本地 restore RTO 31.434 秒；所有本地 gates 退出码 0 | PRD-102 三条 AC、三项 Verification 完成并设为 done/complete；只运行本机与隔离测试依赖，无 GitHub/Actions、network、registry、production 或远端操作；清理 evidence、RUN_ID、Compose 资源与 Python cache；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 21:40:49 UTC | PRD-96 按使用者确认的本机测试范围重基线 | 当前 checkout 没有 `resolve-operations-run.sh`，resolver checker 也没有 operations mode；移除 GitHub Environment pin 写入/回读与 production root 前提，改验本机 fixture canonical root、source bundle SHA-256 与临时本地记录读回、hostile CWD 拒绝，并接入既有 aggregate；依赖只保留 PRD-102 | PRD-96 改为本地 operations fixture fixed-root/source identity，in-progress/空 | PRD-96、任务矩阵、验证矩阵、run-integration.sh aggregate、plan-status |
| 2026-11-09 22:07:33 UTC | PRD-96 本地 operations fixture 固定根与 SHA-256 读回验收 | 13/13 fixed-root tests、aggregate 4/4、五组 operations suite、command-contract 31 项、Python/shell syntax、`libra diff --check`；RUN_ID `prd-96-final-20261109t2147z` 完整 integration/evidence/cleanup；workspace fmt、Clippy、`.env.test` tests、test-target build | root/path/source/record 拒绝与本地 SHA read-back 全通过；integration 33 组/284 passed/0 failed/0 ignored，`evidence ok`，六个 RUN_ID cleanup 通过；1 GiB 本地 restore RTO 34.329 秒；所有本地 gates 退出码 0 | PRD-96 四条 AC、三项 Verification 完成并设为 done/complete；仅本机与隔离测试依赖，无 GitHub/Actions、network、registry、production 或远端操作；生成 evidence、RUN_ID/Compose 资源与 Python cache 已清理；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 22:11:29 UTC | PRD-28 按使用者确认的本机测试范围重基线 | checkout 没有 backup timer/service、`check-backup.py` 或 `backup-restore-smoke.sh`；移除 host timer 安装、production textfile/Alertmanager 与 `OPERATIONS_SOURCE_SHA` Environment 写入/回读，保留 schedule/RPO/success timestamp/age/failure 五个行为，用 fake clock、RUN_ID 隔离的本地 atomic record 与 redacted event fixture 验收；依赖只保留 PRD-96 | PRD-28 改为本地备份调度与告警语义 fixture，in-progress/空 | PRD-28、任务矩阵、验证矩阵、run-integration.sh、plan-status |
| 2026-11-09 22:52:58 UTC | PRD-28 本地验收完成 | 12/12 schedule fixture 连续运行两轮；30 项 command-contract、Python syntax、`bash -n`、`libra diff --check`；最终 RUN_ID `prd-28-final2-20261109t2240z` 完整 integration/evidence/cleanup；workspace fmt、Clippy、`.env.test` tests、test-target build | 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4；1 GiB 本地 restore RTO 27.064 秒；6 个 RUN_ID cleanup 通过，所有本地门退出码 0 | PRD-28 五项 AC 与三项 Verification 完成，done/complete；只使用本机及隔离测试依赖，无 GitHub/Actions、network、registry、production 或远端；本地 `main` 单卡签名提交，不推送 |

## 已决议设计决策

### ADR-PRD-01: 依赖就绪和单实例先于监听

- **Status:** Accepted
- **Context:** 当前 main 不创建服务，单 pool guard 不能阻止另一进程使用另一 pool；pool 回收或 DB 中断会释放 session advisory lock。
- **Decision:** 配置校验 → 专用非池化连接取得 DB advisory lock → DB migration → 私有 bucket preflight → listener。liveness 与 readiness 分离，锁连接 watchdog 必须 fail-closed。
- **Alternatives considered:** 先 bind 再初始化、先 migration 再获锁，或用普通 pool/进程内 guard 持锁。拒绝。
- **Consequences:** PRD-21 先交付共享取消原语；锁冲突不得 migration/fence/bind，连接回收、DB restart、网络故障或失锁必须触发取消并有界退出。启动取消与正常停止释放锁，临时 pool/S3 故障才允许 readiness 503 后继续诊断。
- **Revisit when:** 引入真正多实例调度与选主。

### ADR-PRD-02: 单 host host-network 私网拓扑

- **Status:** Accepted
- **Context:** server 和 S3 都只接受 loopback，普通 bridge 容器不能跨 netns 访问 loopback。
- **Decision:** 首版 server、RustFS 和 reverse proxy 在批准的单 host 使用 `network_mode: host`；只监听 loopback 或批准的私网地址，不使用公网 bridge 端口映射。Postgres 与 bucket 不暴露公网端口。`/v1/ready` 仅供 host 内 probe，不经 proxy 放行。
- **Alternatives considered:** 共享 netns sidecar、Unix socket 或扩展 S3 私网 allowlist。首版选择显式 host-network，后续网络计划可替换。
- **Consequences:** 部署检查必须实际证明 proxy→server、server→bucket 和私网 client→proxy 的可达性及非私网拒绝。
- **Revisit when:** 需要容器网络隔离、远程 S3 或 mTLS。

### ADR-PRD-03: 运行时全部先于不可变镜像

- **Status:** Accepted
- **Context:** 初版在 readiness 修改前发布镜像，导致 staging 使用旧代码；staging 客户端也不能在发布后才新增，release workflow 本身又必然晚于候选提交。
- **Decision:** 所有 `crates/**`、`Cargo.*`、staging 客户端与镜像构建/检查文件完成后才构建镜像；PRD-11 是唯一的 `0.1.0` → `0.1.1` 版本点。release 输入 PRD-11 的 `candidate_sha`，它必须是 workflow `headSha` 的祖先或相等，二者 diff 只许 release 写集白名单。candidate source SHA、`release_head_sha` 与 PRD-31 的最终 `deployment_sha` 分开记录。
- **Alternatives considered:** 先发布再补 readiness/staging client、只验证 tag、在 release 卡再 bump 版本，或强制 candidate 必须不同于 workflow head。拒绝。
- **Consequences:** workflow 在 candidate 的干净 checkout 重跑完整 image check，记录 digest、各类 SHA、checksum、版本和构建时间。证据补记提交不改变 candidate source SHA；运行时或部署输入改变必须分别重新发布或重建 operations bundle。
- **Revisit when:** 引入自动晋升或签名供应链。

### ADR-PRD-04: 首次回滚、备份与生产动作边界

- **Status:** Accepted
- **Context:** 首次上线没有先前生产 digest，且备份必须跨 DB/object 一致。
- **Decision:** 首次回滚为关闭候选、恢复原调用路径并保留业务 namespace；有历史版本后才允许回退旧 digest。备份在写入冻结和水位下执行，恢复到新 namespace。
- **Alternatives considered:** 虚构上一 digest、以空库启动代替恢复证明、或计划批准等同无限生产授权。拒绝。
- **Consequences:** 发布、备份恢复与切换每次须确认当次授权；计划与证据不保存 secret、真实 token、私有地址或原始 payload。
- **Revisit when:** 建立 deployment controller 与持续备份系统。

## 全局工程约束

本计划执行 `plan-template.md` 的 GC-01 至 GC-14、ER-01 至 ER-14、G-01 至 G-11，并补充：

- 新 ignored target 由引入它的卡同时更新四份 CI 脚本；部署 artifact 必须有对应的 CI 或授权环境门，不得只验证源文件存在。
- focused ignored 命令统一经 `scripts/test-infra/with-run.sh` 在独立子进程 setup/teardown，并使用 `--test-threads=1`；失锁以 `pg_terminate_backend` 或本地故障代理注入，不重启共享测试 DB。
- ER-14 仅约束测试执行器及其既有 `orion2-<RUN_ID>` 项目；生产部署的固定项目名 `orion2` 不是第二套测试 Compose 项目。
- 粒度计数统一排除测试、必要文档与 `Cargo.lock` 的生产文件数；CI 与 deploy 脚本计入生产文件，所有卡片与审计表使用同一口径。
- 生产配置只允许结构化渲染；禁止 shell eval、secret 进入日志、镜像、计划或证据。secret 使用 `*_FILE` 和 secret manager，不写进 Compose/env_file。
- 只推送 `main`，不建立其他分支或 PR。registry tag 不是 Git 分支。每卡提交并推送，D 组为 `orion2 CI` 的 `pt01`；release/staging/生产证据还须来自其指定环境。
- 新计划不得新建 evidence 目录或证据文件。`artifacts/pt01/<RUN_ID>/` 仅为临时 CI 产物，计数与 URL 摘入本文件。
- PRD-18 为 audit/no-release，C/D 从 PRD-50 继承。实现提交停在 `remote-pending`，表示最终环境证据尚未齐全，不表示本卡另有 release 或自有 D。远端与指定环境全绿后的文档提交才把本计划标为已实现；该提交是证据补记，不产生新的发布。其 CI 观察由下一次 `plan-status.md` 例行同步补记；若下一工作日仍无同步，另写仅维护 `plan-status.md` 的例行补记，不重启终止链。

### OPS-RELEASE-CONTRACT

- 所有 operations component 的 `deployment_source_sha` 都是 PRD-28 已推送且 CI 成功的完整提交。`release_head_sha` 是该 source 的后代或相等，两者 diff 只允许 `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md` 与本计划，其他路径一律拒绝。PRD-69 至 PRD-73、PRD-76 至 PRD-78、PRD-81 至 PRD-84、PRD-86 至 PRD-96、PRD-101/102 与 PRD-103 的发布工具与 checker 都是前置输入；候选或 source 到 release head 的工具 blob 必须逐一匹配已登记对象。后续修改只能由新的前置实现卡测试、推送、CI 成功后重新登记，不能由使用它们的发布卡夹带。PRD-97 在 PRD-31/49 之后，只负责后续生产操作工具，不属于这些 release-head 的 diff 输入。
- 安全发布配置只允许 main 上的 `workflow_dispatch`，push job 由批准的 GitHub Environment 保护，使用最小 registry/repository 权限，所有 actions 固定完整 commit SHA。component 只能是 `core`、`monitoring`、`control` 或 `backup`。每卡的工作流、validator、verifier 和集中 artifact 检查均显式传入 `--component <name>`，要求本类正反例非零通过，并拒绝其他类别冒充；PRD-37 执行时不存在未来类别的验证场景。PRD-31 的 `--final` 汇总已交付的四类，PRD-49 另验安装。
- PRD-11 登记 `ORION_CANDIDATE_SHA`，PRD-28 登记 `OPERATIONS_SOURCE_SHA`，PRD-31 登记 `OPERATIONS_RELEASE_HEAD_SHA`，PRD-83 登记初始 `ORION_GH_AS_SHA` 与 `ORION_CI_GREEN_SHA`，PRD-86 登记初始 `ORION_PIN_TOOL_SHA`，PRD-93 在 operator 前轮换 release pin，PRD-95/96 分别登记最终镜像/operations resolver SHA，PRD-80 登记最终 installer blob，PRD-97 只登记一个 release/operator 共享的 `ORION_PIN_TOOL_SHA`。所有登记都以精确实现的完整 CI verdict 成功为前提并回读，不以 mutable tag、caller HEAD 或后续证据提交替代。PRD-76/77 的初始 resolver pin 只用于早期，PRD-89/90 不登记 pin，实际 fixed root 分别是 PRD-95/96，且各自 HEAD 必须先匹配受保护的 `ORION_EXPECTED_RESOLVER_TOOL_SHA`；PRD-97 前 release root 是 PRD-93，自 PRD-97 起 release/operator root 共用 PRD-97。release/final head 从命令参数读取；workflow run-name 必须包含精确 mode/head/source/candidate。
- 正常授权发布、登记、下载、安装、生产操作或收口命令的第一句必须是 `"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh"`，先于任何 CI checker、gh-as、token 读取、dispatch、Environment write/get、artifact download 或 host write。受保护部署配置必须提供 out-of-band `ORION_EXPECTED_PIN_TOOL_SHA`，wrapper 先验证独立、绝对、non-symlink、root-owned 且父目录不可写的 clean detached root HEAD，再让固定 root gh-as 回读 Environment 交叉核对；缺值或不符即停止，绝不从候选 root 发现自己的 pin。wrapper 还以 pin tree 的 `libra cat-file -p` 逐一比对 `gh-as.sh`、`pread-token.py`、`check-ci-green.sh`、`check-release-pins.sh`、`release-root.sh` 与自身的磁盘 SHA-256；候选、staging 或其他非 pin root 不参与这些工具的自证。wrapper 和 `check-release-pins.sh --authorized` 只读，不改变 CWD，没有 bootstrap/variable write 路径。PRD-83/86/93/97 的外部锚定登记是唯一例外：只执行旧 root 的 CI/gh-as/rotation helper，先独立核对新 root HEAD 与工具 blob，不执行新 root 的登记工具。PRD-24/17/50 另传 `--operator-root` 并要求 out-of-band `ORION_EXPECTED_OPERATOR_TOOL_SHA`；PRD-18 只读工具 pin，resolver 只读本地 installed-record，不读 run-selection Environment。CI 只跑离线 fixture。
- PRD-69/70/84/87 交付角色执行器、密封来源拒绝与同角色 `pread` 重读，PRD-71/78 交付 `check-ci-green.sh`，PRD-83 交付 pin checker，PRD-86/91/92/93/103 交付只读 wrapper、共享 root library、通用 root 守门与旧 root rotation helper，PRD-72/76/89/95/101 与 PRD-73/77/90/96/102 分别交付两个 resolver 和 checker，PRD-97 交付 operator provenance。`pread-token.py` 使用 Python3 `os.pread` 从零偏移读取，gh-as 不消耗共享 offset。三角色分别绑定 DEP-PRD-03 dispatch、DEP-PRD-03 variable、DEP-PRD-04 read；每条 gh 命令显式选择角色，凭证只来自当前角色专属且已校验的 `ORION_RELEASE_*_TOKEN_FD`，所有不合规来源在读取 token/GH 前失败。read 只允许固定 GitHub host、仓库/actions/run 与 Environment variable GET 和声明的过滤；dispatch 只用于 workflow，variable 只用于登记的九名称，写后由 read 回读。`check-ci-green.sh <full-sha>` 只接受精确提交的唯一 main push `orion2 CI` completed/success。
- resolver 使用 `set -euo pipefail`，`--wait-created` 有界等待唯一 run，queued/in_progress 不是成功也不是立即失败；`--completed-success` 只接受 completed/success。两种模式按精确 head/source/candidate 与 `displayTitle` 选择唯一 `workflow_dispatch` run，普通赋值后才 export，空值、多结果、错误元数据、非正整数 ID 或超时均拒绝。PRD-81/82 分别验证 queued 与 in_progress。component/final 从本卡提交与 Environment 读取 head/source；PRD-49 从 production Environment 重验同一 final run。PRD-89/90/95/96/101/102 要求 canonical `SCRIPT_DIR`、同 root 绝对 gh-as 和共享 root 权限校验；hostile CWD、缺檔、非 regular/symlink 或 root 不符在 GH 调用前拒绝。`FIXED_RESOLVER_ROOT` 分别等于 PRD-95/96 的授权 clean detached checkout，固定 checker、resolver 及其 gh-as 同 root；release 先在 `CALLER_CHECKOUT_ROOT` 记录 caller blob，再与 fixed root 比较，实际 resolver 调用一律使用 `${FIXED_RESOLVER_ROOT}` 绝对路径。PRD-18 只用本地 installed-record 与 final run 交叉校验，镜像 resolver 不支持 installed-record。
- 授权 run 的 Verification 必须显式 dispatch（重验已有 run 时由 resolver 选择）、`timeout` 包裹的固定 root gh-as watch、download 到有界临时目录，再由 `verify-release.sh` 或 `verify-operations.sh` 验证 mode、source、head、manifest 与 checksum。临时目录在 `bash -euo pipefail -c` 退出时以 trap 清理。release 卡必须从 PRD-95/96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 直接执行固定 checker 和 resolver，记录 SHA/blob；每次 consumer 执行前都由受信 `PIN_TOOL_ROOT` 的 `release-root.sh` 验证该 root，并以固定 blob 的 `libra cat-file -p` 比对将执行的 resolver/checker/gh-as 磁盘 SHA-256，不以本卡可变 wrapper 或 fixed root 自证。`check-release-resolvers.sh --image` 与 `--operations` 都聚合 selection、wait、state，并在各模式断言非零独立场景；PRD-81/82 的独立等待验证仍须执行。PRD-37 至 PRD-40 的 dispatch 前都以已 pin 的 `check-ci-green.sh` 验证 release head CI 成功。
- 每个 artifact verifier 与 release artifact checker 都从独立 `RELEASE_TOOL_ROOT` 的绝对路径执行。该 root 是 clean detached checkout，HEAD 等于本卡 `release_head_sha`（PRD-49/18 为 installed-record 的 final head），先由受信 `PIN_TOOL_ROOT` 的 `release-root.sh` 验证，再以 `libra ls-tree --format "%(objectname)"` 比较 verifier blob，并以 `libra cat-file -p` 独立比对磁盘 SHA-256；离线验证同样先检查 root。禁止从可变 caller checkout 执行验收工具。PRD-49 的 `--final --assert-unchanged` 才使用此 final release root；`--final --installed` 改用独立 `INSTALL_TOOL_ROOT`，其 HEAD 等于 PRD-49 的 `install_tool_sha` 且 verifier blob 匹配，不得用 PRD-31 尚未实现 installed 模式的旧 verifier。
- PRD-31/18 调用 release 工具时只记录 `release_tool_sha`，不得写成 `operator_tool_sha`。PRD-49 将 run 来源 Environment 与安装目标分开，分别在授权的 staging 与生产 host 安装到默认根。安装前先执行 PRD-75 的 `--check-only` 和 final unchanged 验证；安装后以 `stat -c '%U:%G %a'`、`readlink` 与 `jq` 验证安装目录 root:root/0755、ops.env root:root/0644、current 的 deployment SHA 与 record 的 run ID。
- component 的不可变 manifest 分别等于其 `Current evidence` 所列成员集合。成员枚举是单个集合相等断言，不把每个路径或 blob 各算一条 AC。blob ID 由 `libra ls-tree -r` 取得，文件 SHA-256 由 `libra cat-file -p` 内容计算。
- `install-operations.sh`、`verify-operations.sh`、`gh-as.sh`、`pread-token.py`、`check-ci-green.sh`、两个 resolver、`check-release-identity.sh`、`check-release-resolvers.sh`、`check-release-pins.sh`、`with-release-pins.sh`、`rotate-release-pin.sh`、`release-root.sh`、`check-operator-provenance.sh`、`check-installer-install.sh`、`check-installer-gate.sh` 与 `scripts/ci/**` 是 release/CI 工具；其他 `check-*`、`*-smoke.sh`、`staging-smoke.sh`、`with-staging-tool.sh`、`check-cutover.sh`、`verify-release.sh` 是操作者工具；`gen-test-ca.sh` 是测试工具。Dockerfile、未分类文件与 secret 均不属于 bundle。
- component 证据记录 `release_tool_sha=release_head_sha` 与工具 blob ID。PRD-79 实现实际原子安装与成功记录，PRD-88/94 交付完整 fixture fault guard，PRD-80 实现拒绝、record 失败恢复和 fault-injection hook，并在全部测试通过后登记最终 installer blob；PRD-49 的 `install_tool_sha` 是实际干净 detached、CI 成功的 PRD-49 提交，root HEAD 必须匹配受保护的 `ORION_EXPECTED_INSTALL_TOOL_SHA`，`--expected-blob-id` 必须等于登记值。安装前验证 HEAD、worktree、non-symlink、blob 与内容，记录调用路径，不冒充 PRD-31 的 release tool。PRD-23 记录自身干净、已推送且 CI 成功的 `verification_tool_sha` 与工具 blob ID，不引用未来 source。staging 操作证据记录本卡已推送且 CI 成功的 `staging_tool_sha`、绝对调用路径与 blob ID，不与 installed-record 比较不存在的 operator 字段。每张 staging 执行卡都从 `STAGING_TOOL_ROOT` 读取该 SHA 并要求匹配受保护的 `ORION_EXPECTED_STAGING_TOOL_SHA`，先由 `PIN_TOOL_ROOT` 的 `release-root.sh` 验证 root、祖先、clean detached HEAD，再以固定 blob 的 `libra cat-file -p` 比对 `with-staging-tool.sh` 与 `staging-smoke.sh` 的磁盘 SHA-256，并由 `PIN_TOOL_ROOT` 的 `check-ci-green.sh` 验证本卡 CI；全部通过后才能以绝对路径调用 helper，禁止 helper 自证。PRD-24/17/50 的生产操作证据才记录 PRD-97 的 `operator_tool_sha`，与 release 共用同一 pin，拒绝 staged、unstaged、untracked 或 symlink 替换。
- host 只能从 deploy key 或受控 mirror 只读 fetch source、release/tooling 与固定 root，逐一核对完整 HEAD、blob ID 与内容 hash。`PIN_TOOL_ROOT` 与 `OPERATOR_TOOL_ROOT` 可共享 PRD-97 的只读 checkout，但都必须独立于 caller 与旧 root；`FIXED_RESOLVER_ROOT` 是另一固定 checkout。最终 run 必须使用已推送且 CI 成功的 PRD-31 精确实现提交作为 `release_head_sha`，component run 不能冒充最终 run。
- 成员只能通过 `/etc/orion2/ops.env` 的 `${ORION_OPS_ROOT}/current` 寻址，禁止字面 `/opt/orion2`、硬编码 SHA 或开发者路径。只有 installer 可将默认 root 设为 `/opt/orion2`，staging 可指定临时 root。installer 在 bundle 外以 root:root/0644 原子渲染 `ops.env`，并校验 systemd 的 `EnvironmentFile` 与实际路径。
- installer 将本次 run 的数值 ID、`release_head_sha`、`deployment_source_sha`、archive checksum、PRD-49 实际 installer 的 `install_tool_sha`、调用路径与 blob ID 写入不含 secret 的 `/etc/orion2/operations-release.json`（root:root/0644），schema 必须包含这些字段。该记录是安装成功状态的一部分，失败恢复原记录，完成后必须与 current 指向的 deployment SHA 一致；`verify-operations.sh --installed` 另要求干净 detached HEAD 与 `install_tool_sha` 相等，不声称跨文件系统原子写入。run 查询按精确 head SHA 过滤 `workflow_dispatch`、`completed/success`，空值、多结果、非数值 ID 或 head 不符均 fail-closed。
- PRD-37 至 PRD-40 各自产生可独立校验的不可变 component manifest，不是 G-08 的协议或 schema 家族子卡。PRD-31 只组合这些已发布成员，最终 deployment 不作为 component 的产物。

## 执行检查必备需求（强制）

- 每卡开工先执行 `libra status --short --branch`，刷新事实、写集和当次授权。
- focused 验证必须使用本卡专属测试前缀、脚本模式或场景，不得用先前测试的 passed >= 1 掩盖本卡未测。
- 所有实现卡执行 focused 验证、fmt、clippy 和必要全量；推送后核对远端 SHA 与 CI conclusion。
- 所有数据库、bucket、staging 与恢复资源以 RUN_ID 或批准的生产 namespace 隔离；禁止用测试 RUN_ID 在生产创建 smoke 数据。
- 发布、部署、备份恢复和切换命令必须有超时、脱敏输出、失败清理与回滚。未获当次授权只允许离线验证并停在 `remote-pending` 或 `blocked`，不得伪造环境证据。

## 实施顺序

`PRD-01 -> PRD-02 -> PRD-21 -> PRD-03 -> PRD-04 -> PRD-47 -> PRD-45 -> PRD-05 -> PRD-46 -> PRD-06 -> PRD-51 -> PRD-19 -> PRD-52 -> PRD-44 -> PRD-07 -> PRD-53 -> PRD-54 -> PRD-25 -> PRD-08 -> PRD-55 -> PRD-22 -> PRD-56 -> PRD-09 -> PRD-57 -> PRD-10 -> PRD-26 -> PRD-33 -> PRD-42 -> PRD-29 -> PRD-34 -> PRD-27 -> PRD-43 -> PRD-35 -> PRD-41 -> PRD-30 -> PRD-20 -> PRD-58 -> FIX-01 -> PRD-48 -> PRD-74 -> PRD-69 -> PRD-70 -> PRD-84 -> PRD-87 -> PRD-71 -> PRD-78 -> PRD-83 -> PRD-86 -> PRD-91 -> PRD-103 -> PRD-92 -> PRD-93 -> PRD-72 -> PRD-81 -> PRD-76 -> PRD-89 -> PRD-101 -> PRD-95 -> PRD-11 -> PRD-12 -> PRD-13 -> PRD-59 -> PRD-32 -> PRD-36 -> PRD-60 -> PRD-14 -> PRD-61 -> PRD-62 -> PRD-23 -> PRD-63 -> PRD-73 -> PRD-82 -> PRD-77 -> PRD-90 -> PRD-102 -> PRD-96 -> PRD-28 -> PRD-37 -> PRD-38 -> PRD-39 -> PRD-40 -> PRD-31 -> PRD-79 -> PRD-75 -> PRD-85 -> PRD-88 -> PRD-94 -> PRD-80 -> PRD-49 -> PRD-107 -> PRD-15 -> PRD-64 -> PRD-65 -> PRD-16 -> PRD-67 -> PRD-66 -> PRD-68 -> PRD-98 -> PRD-104 -> PRD-99 -> PRD-105 -> PRD-100 -> PRD-106 -> PRD-97 -> PRD-24 -> PRD-17 -> PRD-50 -> PRD-18`

### 依赖登记表

| ID | 方向 | 类型 | 对象 | Owner | 可用判据 | 失败策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付控制面与库 | orion-contracts/db/logs/server | orion2 maintainer | PT-04 完成且当前全量通过 | 先修库，不复制 |
| DEP-02 | incoming | 测试基础设施 | PostgreSQL + RustFS | orion2 maintainer | `scripts/test-infra/check-ready.sh` 成功 | ignored 测试 blocked |
| DEP-PRD-01 | incoming | 发布环境 | 单 host、私网、registry、secret manager、NTP、固定版本备份工具、独立故障域 repository/容量、短效 DB 管理身份、只读 deploy key/mirror、Python3/gh/jq/libra；受保护配置提供 out-of-band bootstrap SHA、`ORION_EXPECTED_PIN_TOOL_SHA`、`ORION_EXPECTED_OPERATOR_TOOL_SHA`、`ORION_EXPECTED_RESOLVER_TOOL_SHA`、`ORION_EXPECTED_STAGING_TOOL_SHA` 与 `ORION_EXPECTED_INSTALL_TOOL_SHA`；独立 `PIN_TOOL_ROOT`、`FIXED_RESOLVER_ROOT`、`RELEASE_TOOL_ROOT`、`OPERATOR_TOOL_ROOT`、`STAGING_TOOL_ROOT`、`INSTALL_TOOL_ROOT` 为 root-owned、每個祖先 non-symlink 且不可寫的絕對 clean detached checkout；使用批准的 canonical host layout，merged-/usr 的 /bin 不得作為工具 root | orion2 maintainer | 授权、网络、registry、repository 容量、工具版本、root/父目录权限、HEAD 与 out-of-band SHA 全部匹配；任一缺值或不符即失败 | 仅离线验证，生产卡 blocked，不得 fallback 到 caller HEAD |
| DEP-PRD-02 | incoming | staging/生产调用方 | PRD-20 staging-worker、经批准的维护 smoke client 与目标 namespace | orion2 maintainer | 有至少一个非测试生产 caller、独立 staging/生产凭证与目标环境 | 不切换，保留原调用路径 |
| DEP-PRD-03 | incoming | 最小发布写身份 | 历史 production rollout cards only; 本地/测试任务不消费此依赖 | orion2 release maintainer | 仅历史 production 授权；排除于当前本地/测试执行 | 不 dispatch、不登记变量；本地卡不得依赖此项 |
| DEP-PRD-04 | incoming | 只读证据身份 | 相容的 Actions/Checks 与非秘密 Environment variable 只读权限，供 PRD-69 至 PRD-73、PRD-75 至 PRD-78、PRD-80 至 PRD-107、resolver aggregate、watch/download 与 PRD-18 | orion2 maintainer | gh-as read 的 run list、variable get、watch、download 预检成功，禁止 dispatch/变量写；PRD-18 只读工具 pin 与本地 installed-record run selection | 只能离线验证，环境证据 blocked |

### 发布分组与并发窗口

无 `REL-*`。一百零七张 PRD 卡和执行期追加的 FIX 卡依当前执行范围在本地 `main` 串行提交；不推送远端。原 PRD-12 镜像 registry 发布、PRD-31 最终 operations bundle 生成、PRD-49 安装发布、PRD-37 至 PRD-40 成员发布与 PRD-17 生产切换均为历史生产设计，不是当前本地/测试验收门。

### Phase 0: 基线确认

- PT-04 已完成；正式 main、部署与发布事实已重新核对。

**退出条件:**

- 不把库内 serve 测试当成生产启动或部署证据。

### Phase 1: 可启动与可停止

- PRD-01、PRD-02、PRD-21、PRD-03、PRD-04、PRD-47、PRD-45、PRD-05、PRD-46。

**退出条件:**

- 共享取消先于锁；正式进程在依赖就绪且唯一实例时监听，可在 SIGTERM 下有界退出。

### Phase 2: 配置、网络、运行时与 staging 客户端

- PRD-06、PRD-51、PRD-19、PRD-52、PRD-44、PRD-07、PRD-53、PRD-54、PRD-25、PRD-08、PRD-55、PRD-22、PRD-56、PRD-09、PRD-57、PRD-10、PRD-26、PRD-33、PRD-42、PRD-29、PRD-34、PRD-27、PRD-43、PRD-35、PRD-41、PRD-30、PRD-20、PRD-58、FIX-01、PRD-48、PRD-74。

**退出条件:**

- signer/rotation、私网、SSE/WS、readiness、日志、外部信号、安全发布、采集、告警、真实 WS staging 客户端与 TTL 停止恢复都有实现和专属验证，且先于候选镜像。

### Phase 3: 不可变发布与部署

- PRD-69、PRD-70、PRD-84、PRD-87、PRD-71、PRD-78、PRD-83、PRD-86、PRD-91、PRD-103、PRD-92、PRD-93、PRD-72、PRD-81、PRD-76、PRD-89、PRD-101、PRD-95、PRD-11 至 PRD-13。

**退出条件:**

- 发布角色、来源拒绝、真实 pread、CI 守门、外部锚定 root、动态拒绝与同 root 镜像 resolver 先行，非 root 镜像、digest 发布与 host-network 部署可重建，CI artifact 门通过。

### Phase 4: 备份、恢复、bundle 发布、staging、回滚与生产切换

- PRD-59、PRD-32、PRD-36、PRD-60、PRD-14、PRD-61、PRD-62、PRD-23、PRD-63、PRD-73、PRD-82、PRD-77、PRD-90、PRD-102、PRD-96、PRD-28、PRD-37 至 PRD-40、PRD-31、PRD-79、PRD-75、PRD-85、PRD-88、PRD-94、PRD-80、PRD-49、PRD-107、PRD-15、PRD-64、PRD-65、PRD-16、PRD-67、PRD-66、PRD-68、PRD-98、PRD-104、PRD-99、PRD-105、PRD-100、PRD-106、PRD-97、PRD-24、PRD-17、PRD-50。

**退出条件:**

- 真实 repository、只读身份、正文备份、隔离恢复、不可变 bundle、staging、首次回滚与正式切换后持续服务证据齐全。

### Phase 5: 收口

- PRD-18。

**退出条件:**

- 全部卡、必要 CI/环境证据和长期状态同步完成。

## 任务卡

任务 ID 被引用后不重排。`PRD-*` 只是本日期计划的任务前缀，不是 `plan-long.md` 的新长期能力编号。

### 任务卡粒度规则（强制）

- G-01：每卡只有一个可独立恢复的行为轴。
- G-02：实现、测试和必要文档在同一张卡，不允许只写实现名或只补测试名。
- G-03：implementation 的 AC/Verification 各不超过 8；release 各不超过 12；audit 各不超过 20。动态行为按独立可观察结果计数，不能以长句合并；静态配置使用一个完整快照相等断言，成员/allowlist 使用一个集合相等断言。超限行为拆到追加编号的独立卡，不以行数代替谓词审计。
- G-04：只允许 S 或 M；生产文件不超过 12，落点不超过 4。
- G-05：每卡可独立执行，使用专属测试前缀/脚本模式并要求实际通过数大于零。
- G-06：依赖无环，以实施顺序为准。
- G-07/G-07a：实现卡独立验收、提交、推送和 D 组；不得批量推迟。PRD-18 为 audit/no-release。
- G-08：无家族卡。
- G-09：修订只追加编号并记录 UTC 历史。
- G-10：I 写集相交者串行；R 由单一发布者串行。
- G-11：只允许 implementation/release/audit；migration 在 PRD-02 中只作用于 orion2 自有 DB，遵守 GC-13。

本计划不设 `EX-*`。

### 任务卡粒度审计表

| 任务 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| PRD-01 | implementation | 正式进程入口 | revert | yes | yes | 7/8 | 2/8 | 2/8 | M | DEP-01、DEP-02 | 起点 | independent | N/A | N/A |
| PRD-02 | implementation | migration 后监听 | forward-only | yes | yes | 8/8 | 2/8 | 2/3 | M | PRD-01、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-21 | implementation | 共享运行期取消原语 | revert | yes | yes | 7/8 | 2/8 | 2/7 | M | PRD-02、DEP-02 | 序列化 | independent | PRD-05 | N/A |
| PRD-03 | implementation | 跨进程单实例 | revert | yes | yes | 6/8 | 2/8 | 2/6 | M | PRD-02、PRD-21、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-04 | implementation | 私有存储 preflight | revert | yes | yes | 8/8 | 2/8 | 3/7 | M | PRD-03、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-47 | implementation | preflight 对象 roundtrip 与清理 | revert | yes | yes | 8/8 | 2/8 | 3/4 | M | PRD-04、DEP-02 | 序列化 | independent | PRD-04 | N/A |
| PRD-45 | implementation | 启动阶段信号取消 | revert | yes | yes | 7/8 | 1/8 | 2/4 | M | PRD-47、DEP-02 | 序列化 | independent | PRD-05 | N/A |
| PRD-05 | implementation | 有界优雅停机 | revert | yes | yes | 8/8 | 2/8 | 2/2 | M | PRD-45、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-46 | implementation | 停止后的租约重放 | revert | yes | yes | 5/8 | 1/8 | 1/0 | M | PRD-05、DEP-02 | 序列化 | independent | PRD-05 | N/A |
| PRD-06 | implementation | 配置与 pool | revert | yes | yes | 8/8 | 2/8 | 4/10 | M | PRD-46、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-51 | implementation | secret file 重启轮换 | revert | yes | yes | 6/8 | 2/8 | 3/3 | M | PRD-06、DEP-02 | 序列化 | independent | PRD-06 | N/A |
| PRD-19 | implementation | 生产 JWT trust 与 signer | revert | yes | yes | 8/8 | 2/8 | 4/11 | M | PRD-51、DEP-02 | 序列化 | independent | PRD-06 | N/A |
| PRD-52 | implementation | JWT key ring 重叠轮换 | revert | yes | yes | 6/8 | 2/8 | 3/8 | M | PRD-19、DEP-02 | 序列化 | independent | PRD-19 | N/A |
| PRD-44 | implementation | 内建 health-check | revert | yes | yes | 3/8 | 2/8 | 2/4 | M | PRD-52、DEP-02 | 序列化 | independent | PRD-01 | N/A |
| PRD-07 | implementation | host 私网与反代 | revert | yes | yes | 2/8 | 1/8 | 2/3 | M | PRD-44、DEP-PRD-01 | 序列化 | independent | N/A | N/A |
| PRD-53 | implementation | 私网 TLS 与来源拒绝 | revert | yes | yes | 8/8 | 2/8 | 2/5 | M | PRD-07、DEP-PRD-01 | 序列化 | independent | PRD-07 | N/A |
| PRD-54 | implementation | proxy 转发与三段可达 | revert | yes | yes | 7/8 | 2/8 | 2/3 | M | PRD-53、DEP-PRD-01 | 序列化 | independent | PRD-07 | N/A |
| PRD-25 | implementation | SSE 有界历史回放 | revert | yes | yes | 6/8 | 2/8 | 2/2 | M | PRD-54、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-08 | N/A |
| PRD-08 | implementation | SSE live 反压与 keepalive | revert | yes | yes | 8/8 | 2/8 | 3/3 | M | PRD-25、DEP-02、DEP-PRD-01 | 序列化 | independent | N/A | N/A |
| PRD-55 | implementation | SSE 缺口失败与断连清理 | revert | yes | yes | 7/8 | 2/8 | 2/2 | M | PRD-08、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-08 | N/A |
| PRD-22 | implementation | WS 反压与饱和 | revert | yes | yes | 4/8 | 2/8 | 3/3 | M | PRD-55、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-08 | N/A |
| PRD-56 | implementation | WS 协议心跳与超时 | revert | yes | yes | 6/8 | 2/8 | 3/3 | M | PRD-22、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-22 | N/A |
| PRD-09 | implementation | readiness 与依赖 probe | revert | yes | yes | 8/8 | 3/8 | 4/10 | M | PRD-56、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-57 | implementation | 运行期依赖故障与 janitor 退避 | revert | yes | yes | 7/8 | 2/8 | 1/3 | M | PRD-09、DEP-02 | 序列化 | independent | PRD-09 | N/A |
| PRD-10 | implementation | 结构化脱敏日志与 rotation | revert | yes | yes | 3/8 | 2/8 | 3/5 | M | PRD-57、DEP-PRD-01 | 序列化 | independent | N/A | N/A |
| PRD-26 | implementation | 外部信号生成 | revert | yes | yes | 7/8 | 2/8 | 2/6 | M | PRD-10、DEP-PRD-01 | 序列化 | independent | PRD-10 | N/A |
| PRD-33 | implementation | textfile ACL 与身份 | revert | yes | yes | 3/8 | 2/8 | 1/3 | M | PRD-26、DEP-PRD-01 | 序列化 | independent | PRD-26 | N/A |
| PRD-42 | implementation | textfile 原子发布 | revert | yes | yes | 6/8 | 2/8 | 1/3 | M | PRD-33、DEP-PRD-01 | 序列化 | independent | PRD-33 | N/A |
| PRD-29 | implementation | node-exporter 采集 | revert | yes | yes | 4/8 | 2/8 | 2/3 | M | PRD-42、DEP-PRD-01 | 序列化 | independent | PRD-26 | N/A |
| PRD-34 | implementation | Prometheus 采集与保留 | revert | yes | yes | 7/8 | 2/8 | 2/4 | M | PRD-29、DEP-PRD-01 | 序列化 | independent | PRD-26 | N/A |
| PRD-27 | implementation | 依赖与启动告警定义 | revert | yes | yes | 6/8 | 2/8 | 2/5 | M | PRD-34、DEP-PRD-01 | 序列化 | independent | PRD-10 | N/A |
| PRD-43 | implementation | readiness 与停机告警定义 | revert | yes | yes | 4/8 | 2/8 | 2/3 | M | PRD-27、DEP-PRD-01 | 序列化 | independent | PRD-27 | N/A |
| PRD-35 | implementation | 告警触发验收 | revert | yes | yes | 6/8 | 1/8 | 1/1 | M | PRD-43、DEP-PRD-01 | 序列化 | independent | N/A | N/A |
| PRD-41 | implementation | 告警恢复验收 | revert | yes | yes | 6/8 | 1/8 | 1/1 | M | PRD-35、DEP-PRD-01 | 序列化 | independent | PRD-35 | N/A |
| PRD-30 | implementation | 告警通知通道 | revert | yes | yes | 8/8 | 2/8 | 2/5 | M | PRD-41、DEP-PRD-01 | 序列化 | independent | PRD-10 | N/A |
| PRD-20 | implementation | staging 真实 WS 客户端 | revert | yes | yes | 7/8 | 2/8 | 3/8 | M | PRD-30、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-15 | N/A |
| PRD-58 | implementation | staging WS 协议闭环 | revert | yes | yes | 8/8 | 2/8 | 2/2 | M | PRD-20、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-20 | N/A |
| FIX-01 | implementation | worker session 清理失败恢复 | revert | yes | yes | 8/8 | 5/8 | 3/2 | M | PRD-58、DEP-02 | 序列化 | independent | PRD-48 | N/A |
| PRD-48 | implementation | staging 业务续租与重连 | revert | yes | yes | 5/8 | 2/8 | 2/2 | M | PRD-58、FIX-01、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-20 | N/A |
| PRD-74 | implementation | TTL 停止客户端恢复 | compensating | yes | yes | 2/8 | 2/8 | 2/2 | M | PRD-46、PRD-48、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-63 | N/A |
| PRD-69 | implementation | 发布角色 ACL | revert | yes | yes | 8/8 | 2/8 | 1/2 | S | PRD-74、DEP-02、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-11 | N/A |
| PRD-70 | implementation | 凭证子进程隔离 | revert | yes | yes | 8/8 | 2/8 | 1/2 | S | PRD-69、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-69 | N/A |
| PRD-84 | implementation | 同角色可重复凭证存取 | revert | yes | yes | 4/8 | 2/8 | 1/3 | S | PRD-70、DEP-02、DEP-PRD-01、DEP-PRD-04 | 序列化 | independent | PRD-70 | N/A |
| PRD-87 | implementation | 凭证来源写入前拒绝 | revert | yes | yes | 5/8 | 2/8 | 1/2 | S | PRD-84、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-84 | N/A |
| PRD-71 | implementation | CI run 选择 | revert | yes | yes | 8/8 | 2/8 | 1/1 | S | PRD-87、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-69 | N/A |
| PRD-78 | implementation | CI 成功判定 | revert | yes | yes | 8/8 | 2/8 | 1/1 | S | PRD-71、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-69 | N/A |
| PRD-83 | implementation | 发布工具 pin 断言与登记 | revert | yes | yes | 8/8 | 3/8 | 1/1 | S | PRD-78、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-78 | N/A |
| PRD-86 | implementation | 独立授权信任根与 pin 入口 | revert | yes | yes | 8/8 | 3/8 | 1/2 | S | PRD-83、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-83 | N/A |
| PRD-91 | implementation | pin root 路径与权限拒绝 | revert | yes | yes | 5/8 | 2/8 | 2/4 | M | PRD-86、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-86 | N/A |
| PRD-103 | implementation | 通用 root checkout 守门 | revert | yes | yes | 7/8 | 2/8 | 1/3 | S | PRD-91、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-91 | N/A |
| PRD-92 | implementation | pin root checkout 与预期 SHA 拒绝 | revert | yes | yes | 7/8 | 2/8 | 1/3 | S | PRD-103、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-86 | N/A |
| PRD-93 | implementation | 冒名工具拒绝与最终 pin 轮换 | revert | yes | yes | 8/8 | 5/8 | 1/3 | S | PRD-92、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-86 | N/A |
| PRD-72 | implementation | 镜像 run 选择 | revert | yes | yes | 8/8 | 2/8 | 1/2 | S | PRD-93、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-12 | N/A |
| PRD-81 | implementation | 镜像 wait-created 状态 | revert | yes | yes | 2/8 | 2/8 | 1/2 | S | PRD-72、DEP-02、DEP-PRD-04 | 序列化 | independent | PRD-76 | N/A |
| PRD-76 | implementation | 镜像 run 状态与记录 | revert | yes | yes | 8/8 | 3/8 | 1/2 | S | PRD-81、DEP-02、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-12 | N/A |
| PRD-89 | implementation | 本地 image-record resolver 路径绑定 | revert | yes | yes | 7/8 | 2/8 | 2/0 | S | PRD-76、DEP-02 | 序列化 | independent | PRD-76 | N/A |
| PRD-101 | implementation | 本地 image-record integration aggregate | revert | yes | yes | 3/8 | 4/8 | 1/0 | S | PRD-89、DEP-02 | 序列化 | independent | PRD-89 | N/A |
| PRD-95 | implementation | 本地 image-record resolver 文件系统 trust root | revert | yes | yes | 6/8 | 4/8 | 2/0 | S | PRD-101、DEP-02 | 序列化 | independent | PRD-89 | N/A |
| PRD-11 | implementation | 本地离线构建与 image-run record | revert | yes | yes | 6/8 | 3/8 | 3/0 | S | PRD-76、PRD-95、PRD-101 | 序列化 | independent | 原生产镜像卡 | N/A |
| PRD-12 | implementation | 本地 content-addressed build bundle | revert | yes | yes | 8/8 | 4/4 | 3/0 | S | PRD-11、PRD-76 | 序列化 | independent | 原生产镜像卡 | N/A |
| PRD-13 | implementation | 本地 build bundle 运行时冒烟 | revert | yes | yes | 6/6 | 5/5 | 4/6 | M | PRD-12、DEP-02 | 序列化 | independent | N/A | N/A |
| PRD-59 | implementation | 本地测试 trust profile 与资源隔离验收 | revert | yes | yes | 7/7 | 5/5 | 1/0 | S | PRD-13、DEP-02 | 序列化 | independent | 原 staging/production 部署卡 | N/A |
| PRD-32 | implementation | 本地合成备份完成协议与保留 | revert | yes | yes | 7/7 | 5/5 | 1/0 | S | PRD-59 | 序列化 | independent | PRD-14 | N/A |
| PRD-36 | implementation | RUN_ID 本地来源身份权限 | compensating | yes | yes | 8/8 | 4/8 | 2/0 | S | PRD-32、DEP-02 | 序列化 | independent | PRD-32 | N/A |
| PRD-60 | implementation | 本地合成写入冻结 fence 与一致性水位 | revert | yes | yes | 7/7 | 3/3 | 1/0 | S | PRD-32、PRD-36 | 序列化 | independent | PRD-14 | N/A |
| PRD-14 | implementation | 本地合成加密备份与成功解冻 | revert | yes | yes | 7/7 | 3/3 | 1/0 | M | PRD-32、PRD-60 | 序列化 | independent | 原生产正文备份卡 | N/A |
| PRD-61 | implementation | RUN_ID 本地备份失败恢复与告警事件 | revert | yes | yes | 5/5 | 3/3 | 1/0 | S | PRD-14 | 序列化 | independent | 原生产备份失败恢复卡 | N/A |
| PRD-62 | implementation | RUN_ID 本地 PostgreSQL 恢复角色生命周期 | compensating | yes | yes | 6/6 | 3/3 | 1/0 | M | PRD-61 | 序列化 | independent | 原生产恢复权限卡 | N/A |
| PRD-23 | implementation | RUN_ID 本地合成 1 GiB 恢复与 RTO | compensating | yes | yes | 7/7 | 3/3 | 1/0 | M | PRD-62 | 序列化 | independent | PRD-14 | N/A |
| PRD-63 | implementation | RUN_ID 本地维护静默与告警失败继续备份 | revert | yes | yes | 8/8 | 3/3 | 1/0 | S | PRD-23、PRD-74 | local-backup-maintenance-fixture | independent | PRD-28 | N/A |
| PRD-73 | implementation | 本地合成 operations 选择 fixture | revert | yes | yes | 8/8 | 3/8 | 2/0 | S | PRD-63 | local-operations-run-selection | independent | PRD-37 | N/A |
| PRD-82 | implementation | 本地合成 operations queued/running 有界等待 fixture | revert | yes | yes | 8/8 | 3/8 | 2/0 | S | PRD-73 | local-operations-wait-fixture | independent | PRD-77 | N/A |
| PRD-77 | implementation | 本地合成 operations 完成状态与 installed-record 元数据校验 fixture | revert | yes | yes | 8/8 | 3/8 | 2/0 | S | PRD-82 | local-operations-record-validation | independent | PRD-90 | N/A |
| PRD-90 | implementation | 本地 operations record fixture 同 root helper 绑定 | revert | yes | yes | 7/7 | 3/8 | 2/0 | S | PRD-77 | local-operations-root-binding | independent | PRD-102 | N/A |
| PRD-102 | implementation | 本地 operations fixture aggregate wiring | revert | yes | yes | 3/3 | 3/8 | 2/0 | S | PRD-90 | local-operations-aggregate | independent | PRD-96 | N/A |
| PRD-96 | implementation | 本地 operations fixture 固定根与 SHA-256 读回 | revert | yes | yes | 4/4 | 3/8 | 2/0 | S | PRD-102 | local-operations-fixed-root | independent | PRD-102 | N/A |
| PRD-28 | implementation | 本地备份调度与年龄告警语义 fixture | revert | yes | yes | 5/5 | 3/8 | 2/0 | S | PRD-96 | local-backup-schedule | independent | PRD-96 | N/A |
| PRD-37 | release | 核心部署 manifests 发布 | immutable-release | yes | yes | 8/12 | 3/12 | 3/4 | M | PRD-28、PRD-96、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-31 | N/A |
| PRD-38 | release | 监控与备份 manifests 发布 | immutable-release | yes | yes | 8/12 | 3/12 | 3/4 | M | PRD-37、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-31 | N/A |
| PRD-39 | release | 控制面运行脚本发布 | immutable-release | yes | yes | 8/12 | 3/12 | 3/4 | M | PRD-38、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-31 | N/A |
| PRD-40 | release | 备份运行脚本发布 | immutable-release | yes | yes | 8/12 | 3/12 | 3/4 | M | PRD-39、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-31 | N/A |
| PRD-31 | release | 不可变 operations bundle 发布 | immutable-release | yes | yes | 12/12 | 3/12 | 3/4 | M | PRD-40、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-28 | N/A |
| PRD-79 | implementation | installer 原子安装与记录 | compensating | yes | yes | 8/8 | 2/8 | 2/4 | M | PRD-31、DEP-PRD-01 | 序列化 | independent | PRD-49 | N/A |
| PRD-75 | implementation | 安装工具写入前守门 | revert | yes | yes | 7/8 | 2/8 | 2/4 | M | PRD-79、DEP-PRD-01、DEP-PRD-04 | 序列化 | independent | PRD-49 | N/A |
| PRD-85 | implementation | installer 写入前拒绝 | compensating | yes | yes | 4/8 | 2/8 | 2/4 | M | PRD-75、DEP-PRD-01、DEP-PRD-04 | 序列化 | independent | PRD-75 | N/A |
| PRD-88 | implementation | fixture-only fault guard | revert | yes | yes | 5/8 | 2/8 | 2/3 | M | PRD-85、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-80 | N/A |
| PRD-94 | implementation | fault sentinel 负例 | revert | yes | yes | 6/8 | 2/8 | 2/3 | M | PRD-88、DEP-02、DEP-PRD-01 | 序列化 | independent | PRD-88 | N/A |
| PRD-80 | implementation | installer 拒绝与失败恢复 | compensating | yes | yes | 7/8 | 3/8 | 2/5 | M | PRD-94、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-75 | N/A |
| PRD-49 | release | staging 与生产安装执行 | immutable-release | yes | yes | 3/12 | 3/12 | 2/0 | M | PRD-31、PRD-75、PRD-80、PRD-96、DEP-PRD-01、DEP-PRD-04 | 序列化 | independent | PRD-31 | N/A |
| PRD-107 | implementation | staging 执行工具 provenance | revert | yes | yes | 8/8 | 2/8 | 2/2 | S | PRD-49、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | PRD-15 | N/A |
| PRD-15 | implementation | staging 核心验收 | revert | yes | yes | 8/8 | 2/8 | 1/1 | M | PRD-107、PRD-59、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | N/A | N/A |
| PRD-64 | implementation | staging retry、token 与 targets | revert | yes | yes | 7/8 | 1/8 | 1/1 | M | PRD-15、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | PRD-15 | N/A |
| PRD-65 | implementation | staging SSE 断线续读 | revert | yes | yes | 4/8 | 1/8 | 1/1 | M | PRD-64、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | PRD-15 | N/A |
| PRD-16 | implementation | staging 故障恢复 | compensating | yes | yes | 8/8 | 2/8 | 1/1 | M | PRD-65、PRD-107、PRD-57、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | N/A | N/A |
| PRD-67 | implementation | staging 租约恢复 | compensating | yes | yes | 8/8 | 1/8 | 1/1 | M | PRD-16、PRD-107、PRD-74、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | PRD-16 | N/A |
| PRD-66 | implementation | 安装后备份与恢复 | compensating | yes | yes | 5/8 | 1/8 | 1/1 | M | PRD-67、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 | 序列化 | independent | PRD-16 | N/A |
| PRD-68 | implementation | 离线切换契约与 schema 拒绝 | compensating | yes | yes | 6/8 | 1/8 | 2/2 | M | PRD-66、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-24 | N/A |
| PRD-98 | implementation | online rehearsal 实现 | compensating | yes | yes | 6/8 | 2/8 | 2/2 | M | PRD-68、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-24 | N/A |
| PRD-104 | implementation | rehearsal 回滚终态 | compensating | yes | yes | 3/8 | 2/8 | 2/2 | M | PRD-98、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-98 | N/A |
| PRD-99 | implementation | online cutover 实现 | compensating | yes | yes | 7/8 | 2/8 | 2/2 | M | PRD-104、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-17 | N/A |
| PRD-105 | implementation | cutover 失败恢复 | compensating | yes | yes | 2/8 | 2/8 | 2/2 | M | PRD-99、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-99 | N/A |
| PRD-100 | implementation | online observe 实现 | compensating | yes | yes | 8/8 | 2/8 | 2/2 | M | PRD-105、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-50 | N/A |
| PRD-106 | implementation | fake-host 生产隔离 | revert | yes | yes | 3/8 | 2/8 | 2/2 | M | PRD-100、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-98 | N/A |
| PRD-97 | implementation | 生产操作工具 provenance 与 pin | compensating | yes | yes | 8/8 | 3/8 | 2/3 | M | PRD-106、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-03、DEP-PRD-04 | 序列化 | independent | PRD-24 | N/A |
| PRD-24 | implementation | 首次回滚演练 | compensating | yes | yes | 8/8 | 1/8 | 1/0 | M | PRD-97、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-17 | N/A |
| PRD-17 | implementation | 生产正式切换 | compensating | yes | yes | 8/8 | 2/8 | 1/0 | M | PRD-24、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | N/A | N/A |
| PRD-50 | implementation | 首次生产备份与切换后观察 | compensating | yes | yes | 8/8 | 2/8 | 1/0 | M | PRD-17、DEP-PRD-01、DEP-PRD-02 | 序列化 | independent | PRD-17 | N/A |
| PRD-18 | audit | 上线证据收口 | revert | yes | yes | 10/20 | 3/20 | 2/0 | M | PRD-50、DEP-02、DEP-PRD-04 | 序列化 | no-release | N/A | N/A |

### Task PRD-01: 正式进程入口

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用正式二进制构造 AppState、log store 和 HTTP/WS/SSE，不再停在 park；新增 `production_bootstrap` ignored target 并接入四份 CI 脚本。

**Out of scope:** migration、跨进程锁和 bucket preflight 由 PRD-02 至 PRD-04 承接；仅 health-check 由 PRD-44 承接，测试进程生命周期由本卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正式二进制创建 AppState 与 AwsS3 后 serve；测试覆盖健康、缺配置拒绝、脱敏及两轮清理 | `crates/orion-server/src/main.rs`、`http.rs:33-69`、`tests/production_bootstrap.rs` |
| 测试使用同包 Cargo binary；运行器清理目录，CI 验证两轮成功与失败清理 | `scripts/test-infra/with-run.sh`、`scripts/ci/run-integration.sh` |

**Acceptance criteria:**

- [x] 合法配置下正式二进制的 `/v1/health` 返回 orion.v1 ok。
- [x] 正式入口的 AppState 工厂配置快照与 http.rs 共用同一 DB pool、HMAC 和 AwsS3 log store。
- [x] 缺任一必填配置时不 bind。
- [x] 配置错误不含 secret。
- [x] 测试 setup 与命令在独立子进程执行。
- [x] EXIT teardown 清理本次 RUN_ID。
- [x] 连续两次运行不残留前次 RUN_ID 资源。

**Verification:**

- [x] `export RUN_ID="prd-01-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd01_` 退出码 0 且 prd01_* passed >= 1，并验证连续两次运行均清理各自 RUN_ID。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出码 0。

**Full-suite trigger:** T-4：新增 ignored target production_bootstrap 与测试执行器。

**Dependencies:** DEP-01、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`config.rs`、`http.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/test-infra/with-run.sh`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/operations/server.md`、`docs/operations/ci.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 同步正式入口、`with-run.sh` 生命周期和 CI target 文档；health-check 由 PRD-44 文档化，不改变既有 `/v1` 形状。

**Rollback mode:** revert

**Migration and rollback:** N/A：本卡不执行 schema migration。

**Security and privacy:** 错误诊断只含变量名和脱敏原因，不输出凭证。

**Performance budget:** 启动只创建一个 AppState，不创建额外后台副本。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=正式进程入口; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=8; scope=M; deps=DEP-01,DEP-02; writeset=起点; release=independent; split-from=N/A; exception=N/A`

### Task PRD-02: migration 完成后才监听

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在任何 listener bind 前执行 orion2 自有 DB migration，覆盖空库、已有 schema、失败和启动 deadline。

**Out of scope:** 不提供 down migration，不读/写 Mega DB，不处理 bucket preflight 或跨进程锁。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正式入口在 bind 前完成有界 forward migration；空库、v1 升级、失败与超时均有独立进程验证 | `crates/orion-server/src/main.rs`、`http.rs`、`tests/production_bootstrap.rs` |
| 默认 migration 子期限为 60 秒，错误脱敏且不删除业务行 | `crates/orion-server/src/config.rs`、`docs/operations/server.md` |
| 并行 fixture 由 target 级 `PROCESS_DB_LOCK` 串行化，避免默认 Cargo 并发重建同一 schema | `crates/orion-server/tests/production_bootstrap.rs` |

**Acceptance criteria:**

- [x] 空库 migration 完成后才接受连接。
- [x] 已有 schema 的 forward upgrade 完成后才接受连接。
- [x] migration 失败时非零退出。
- [x] migration 失败时没有监听 socket。
- [x] migration 只作用于显式配置的 orion2 DB，不读/写 Mega DB。
- [x] migration 子 deadline 为 60 秒；90 秒总启动预算由 PRD-45 承接。
- [x] migration 超时取消且不删除业务数据。
- [x] 每个 migration 各自遵循 sqlx 的独立事务行为，失败不伪装整批原子提交。

**Verification:**

- [x] `export RUN_ID="prd-02-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd02_` 退出码 0 且 prd02_* passed >= 1。
- [x] `export RUN_ID="prd-check-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-db --test forward_upgrade -- --ignored --test-threads=1` 退出码 0 且 passed >= 1。

**Full-suite trigger:** T-1：正式 migration 与启动顺序。

**Dependencies:** PRD-01、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`config.rs`、`http.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`crates/orion-db/tests/forward_upgrade.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 forward-only、60 秒 migration deadline 和失败恢复；90 秒总启动预算由 PRD-45 文档化，不修改 DTO。

**Rollback mode:** forward-only

**Migration and rollback:** 只执行 orion2 migration；失败时停止启动并修复 schema/配置，禁止 down 或删除业务表。

**Security and privacy:** 只访问显式配置的 orion2 DB；错误不输出连接凭证。

**Performance budget:** migration 有 60 秒子期限，不重复启动并发 migration；90 秒总启动预算由 PRD-45 验证。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=migration 后监听; recovery=forward-only; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-01,DEP-02; writeset=序列化于 PRD-01; release=independent; split-from=N/A; exception=N/A`

### Task PRD-21: 共享运行期取消原语

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 先提供可被锁 watchdog 和后续 OS signal 共用的取消状态，有界关闭 listener、janitor、WS/SSE 与 DB 资源，不引入跨卡未交付能力。

**Out of scope:** OS SIGTERM/SIGINT 由 PRD-05 承接；跨进程锁由 PRD-03 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 共享 Shutdown 驱动 listener、janitor、WS 与 SSE，绝对取消期限约束服务与 DB 关闭 | `crates/orion-server/src/lib.rs`、`janitor.rs`、`ws.rs`、`sse.rs` |
| 真实 WS 与受控 live/history、history-only SSE 均在暂停历史时取消并关闭；重复取消与 AppState 回归通过 | `crates/orion-server/tests/production_bootstrap.rs`、`tests/app_state.rs` |

**Acceptance criteria:**

- [x] 取消状态触发后 listener 停止 accept。
- [x] 取消状态触发后 janitor 停止处理新到期 lease。
- [x] 取消状态触发后 WS 连接及其后台任务关闭。
- [x] 取消状态触发后 SSE 连接及其后台任务关闭。
- [x] DB pool 在配置的关闭 deadline 内关闭。
- [x] 重复取消保持幂等，不产生额外副作用。
- [x] `serve(listener, state)` 与 `AppState::connect` 的既有调用签名保持兼容。

**Verification:**

- [x] `export RUN_ID="prd-21-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd21_` 退出码 0 且 prd21_* passed >= 1。
- [x] `export RUN_ID="prd-21-app-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1` 退出码 0 且 passed >= 1。

**Full-suite trigger:** T-5：共享运行期取消与资源生命周期。

**Dependencies:** PRD-02、DEP-02

**Deliverables:** N/A

**Implementation write set:** `Cargo.toml`、`Cargo.lock`、`crates/orion-server/Cargo.toml`、`crates/orion-server/src/config.rs`、`lib.rs`、`janitor.rs`、`ws.rs`、`sse.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`crates/orion-server/tests/app_state.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `Cargo.lock`（依赖变化时）

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补共享取消与 deadline；不改变 API 或 lease 契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 取消与超时诊断不包含 token、连接串、payload 或签名 URL。

**Performance budget:** 默认关闭 deadline 为 30 秒，测试使用更短有界值；重复取消不增加任务。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=共享运行期取消原语; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=7; scope=M; deps=PRD-02,DEP-02; writeset=序列化于 PRD-02; release=independent; split-from=PRD-05; exception=N/A`

### Task PRD-03: 跨进程单实例

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用独立非池化 PostgreSQL session 持有 advisory lock，顺序为 lock → migration → bucket preflight → bind，并通过 PRD-21 的取消原语在失锁时关闭控制面。

**Out of scope:** 不实现多实例选主，不重复实现 PRD-21 的 WS/SSE/janitor 关闭原语或 PRD-05 的 OS signal。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 稳定 deployment key 经独立非池化 `PgConnection` 获锁后才构造状态、migration 或 bind | `crates/orion-db/src/connect.rs`、`lib.rs`、`crates/orion-server/src/config.rs`、`main.rs` |
| migration 前启动 watchdog；失锁或 probe 失败触发共享取消，启动期与运行期均 fail-closed | `crates/orion-server/src/lib.rs`、`http.rs`、`main.rs` |
| 锁冲突、运行期失锁、migration 中失锁、重启 fence、半开连接 probe timeout 及 AppState 回归均有真实场景；每个 DB 场景在既有锁内从干净 schema 开始 | `crates/orion-server/tests/production_bootstrap.rs`、`tests/app_state.rs` |

**Acceptance criteria:**

- [x] 锁由不设 idle timeout/max lifetime 的独立非池化 `PgConnection` 持有。
- [x] 生产 lock key 来自稳定配置，测试 key 含 RUN_ID/测试名。
- [x] 获锁后才允许 migration、session fence、preflight 和 bind。
- [x] 锁冲突时启动状态机保持未初始化，原实例继续服务。
- [x] 任一 watchdog 失锁结果立即触发 PRD-21 取消。
- [x] 重启重新获锁后才执行 session fence。

**Verification:**

- [x] `export RUN_ID="prd-03-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd03_` 退出码 0 且 prd03_* passed >= 1；用 `pg_terminate_backend` 与本地故障代理模拟失锁，不重启共享测试 DB。
- [x] `export RUN_ID="prd-03-app-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1` 退出码 0 且 passed >= 1。

**Full-suite trigger:** T-1：orion-db 新增锁连接公开入口。

**Dependencies:** PRD-02、PRD-21、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-db/src/connect.rs`、`lib.rs`、`crates/orion-server/src/config.rs`、`http.rs`、`main.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 lock → migration → preflight → bind、专用连接 watchdog 和失锁 fail-closed；不改变 API。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更；锁失败不执行 migration。

**Security and privacy:** lock key 只标识 orion2 deployment，不包含 secret 或私有地址；锁连接 URL 不进入日志。

**Performance budget:** 锁连接独立于默认 10、最小 2 的 pool；获取与 watchdog 查询均有超时，不创建重复控制面任务。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=跨进程单实例; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=6; scope=M; deps=PRD-02,PRD-21,DEP-02; writeset=序列化于 PRD-21; release=independent; split-from=N/A; exception=N/A`

### Task PRD-04: 私有对象存储 preflight

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 以固定 digest 的 RustFS client 提供幂等 bucket/credential/policy bootstrap；管理凭证只由部署层读取，server 仅能访问业务日志、`.preflight/` 与固定 `.readiness/sentinel`，不能以 root 降级绕过权限。

**Out of scope:** 不实现 image catalog，不放宽 S3 loopback 或 region 规则，不赋予 server 凭证建 bucket、改 policy 或任意前缀删除权限；signed roundtrip 与 lifecycle 由 PRD-47 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定 client 内的 POSIX bootstrap 以 `jq` 生成精确最小 policy、创建独立 server 身份与 sentinel；重复执行成功，重用管理身份被拒绝 | `scripts/deploy/bootstrap-storage.sh`、`crates/orion-server/tests/production_bootstrap.rs` |
| memory/S3/retry 的 HeadObject 缺失/鉴权语义一致且超时有界；匿名 PUT/LIST/GET、越权对象与管理操作均被拒绝 | `crates/orion-logs/src/store.rs`、`s3.rs`、`retry.rs`、`tests/rustfs.rs`、`tests/retry.rs`、`tests/append.rs` |
| 正式进程在 migration 后、bind 前检查固定 sentinel；缺失时非零退出且不监听 | `crates/orion-server/src/http.rs`、`main.rs`、`tests/production_bootstrap.rs` |

**Acceptance criteria:**

- [x] bucket 与 server 最小权限的完整配置快照等于 Description。
- [x] 匿名 PUT 被拒绝。
- [x] 匿名 LIST 被拒绝。
- [x] 匿名 GET 被拒绝。
- [x] memory/S3/retry 的 `head_object` 对缺失对象返回相同语义。
- [x] memory/S3/retry 的 `head_object` 对鉴权错误返回相同语义。
- [x] `head_object` 的超时有界。
- [x] 缺失 `.readiness/sentinel` 的 HeadObject probe 失败。

**Verification:**

- [x] `export RUN_ID="prd-04-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd04_` 退出码 0 且 prd04_* passed >= 1，覆盖匿名 PUT/LIST/GET 拒绝、sentinel、最小权限 policy 与禁止 root 降级。
- [x] `export RUN_ID="prd-check-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-logs --test rustfs -- --ignored --test-threads=1` 退出码 0 且 passed >= 1，覆盖 HeadObject 成功、缺失与鉴权错误。

**Full-suite trigger:** T-1：orion-logs 公开 preflight/head_object 行为。

**Dependencies:** PRD-03、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-logs/src/s3.rs`、`store.rs`、`retry.rs`、`lib.rs`、`crates/orion-server/src/http.rs`、`main.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`crates/orion-logs/tests/rustfs.rs`、`tests/retry.rs`、`tests/append.rs`、`scripts/deploy/bootstrap-storage.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 bootstrap、secret 文件读取、最小 policy、匿名拒绝与 HeadObject sentinel；lifecycle 由 PRD-47 文档化，不改变生产对象 key。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更；失败仅清理本 boot 对象，不删除 bucket。

**Security and privacy:** 管理凭证只用于授权 bootstrap，server 使用最小权限凭证；不输出签名 URL、secret 或对象内容，不开放匿名 bucket。

**Performance budget:** preflight 只处理一个小对象，有超时且不重试确定性鉴权失败。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=私有存储 preflight; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=3; prod-files=7; scope=M; deps=PRD-03,DEP-02; writeset=序列化于 PRD-03; release=independent; split-from=N/A; exception=N/A`

### Task PRD-05: 有界优雅停机

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用 Tokio signal 支持编排服务阶段停止，关闭 accept、WS/SSE、watchdog、后台任务与 DB 资源，并明确超时退出。

**Out of scope:** 启动取消由 PRD-45 承接；janitor 与租约重放由 PRD-46 承接；不处理 QEMU/runner shutdown。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 启动完成后安装服务期 SIGTERM/SIGINT handler，复用共享 Shutdown 停止 accept、WS/SSE、janitor、watchdog 与 DB pool | `crates/orion-server/src/main.rs`、`lib.rs`、`janitor.rs`、`ws.rs`、`sse.rs` |
| 真实服务连接的 SIGTERM/SIGINT、listener 关闭与锁归零均通过；停止在配置的短 deadline 内完成 | `crates/orion-server/tests/production_bootstrap.rs` 的 `prd05_*` |
| 正式 `close_pool_with_deadline` 对 pending close future 返回 `database pool close timed out`；这是 deadline helper 的确定性验证，不冒充后端故障 | `crates/orion-server/src/lib.rs`、`crates/orion-server/tests/production_bootstrap.rs` |
| 实现提交 `7abf0364496a8130c1b390503f1e240b61db1ca8` 的远端 orion2 CI 为 completed/success；PRD-06 本地完整 `production_bootstrap` 25/25 通过 | [CI run 41202789381](https://github.com/gitmono-dev/orion2/actions/runs/41202789381)、RUN_ID `p06-int-20261031t134158z` |

**Acceptance criteria:**

- [x] 服务阶段的 SIGTERM 触发有界取消。
- [x] 服务阶段的 SIGINT 触发有界取消。
- [x] 停止阶段关闭 WS。
- [x] 停止阶段关闭 SSE。
- [x] 停止阶段关闭锁 watchdog。
- [x] 停止阶段结束后台任务。
- [x] 退出前关闭 DB pool。
- [x] 超过关闭 deadline 时非零退出。

**Verification:**

- [x] `export RUN_ID="prd-05-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd05_` 退出码 0 且 prd05_* passed >= 1，逐一覆盖 SIGTERM、SIGINT 与各服务资源。
- [x] `export RUN_ID="prd-check-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1` 退出码 0 且 passed >= 1。

**Full-suite trigger:** T-1：workspace Tokio signal feature 与进程取消路径。

**Dependencies:** PRD-45、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补信号、deadline、锁释放与重启用语；不改变 lease 契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 停机日志不得包含 token、连接串、payload 或签名 URL。

**Performance budget:** 默认 shutdown deadline 为 30 秒，经 `config.rs` 为测试注入更短有界值；部署 stop grace period 必须大于该值。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=有界优雅停机; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-45,DEP-02; writeset=序列化于 PRD-45; release=independent; split-from=N/A; exception=N/A`

### Task PRD-06: 配置与 pool

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 提供结构化生产模板、secret file 和 DB pool 上限，明确配置重启轮换与兼容入口，不依赖明文 env_file。

**Out of scope:** JWT trust/signer 由 PRD-19 承接；不实现完整 IdP，不把真实凭证写入仓库。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正式 main 与 `boot_from_process_env` 只接受四个 `*_FILE`；直接 secret env、缺失、空文件与内嵌换行均拒绝且诊断脱敏 | `crates/orion-server/src/main.rs`、`config.rs`、`crates/orion-server/tests/production_bootstrap.rs` |
| pool 默认 10、合法 2–50；`orion_db::connect` 与 `AppState::connect` 保持默认兼容，新增 additive 配置与 pool API；锁仍用独立连接 | `crates/orion-db/src/connect.rs`、`lib.rs`、`crates/orion-server/src/http.rs` |
| 非敏感模板无 shell eval、无 secret；test runner 在成功与失败路径均清理 secret 文件 | `deploy/orion-server.env.example`、`scripts/deploy/check-config.py`、`scripts/test-infra/with-run.sh`、`scripts/ci/run-integration.sh` |
| 实现提交 `543b206912fa2cfb66b1d9f8ea495c63373c1f06` 的远端 orion2 CI 为 completed/success；本地全量与完整 `production_bootstrap` 25/25 通过 | [CI run 41207167205](https://github.com/gitmono-dev/orion2/actions/runs/41207167205)、RUN_ID `p06-int-20261031t134158z` |

**Acceptance criteria:**

- [x] DB/HMAC/S3 secret 只从有效 `*_FILE` 读取。
- [x] 缺失或非法 secret file 被拒绝。
- [x] secret 不写入明文日志。
- [x] 非敏感配置使用结构化环境变量。
- [x] pool 配置快照为默认 10、合法范围 2 至 50。
- [x] advisory lock 不占普通 pool。
- [x] `orion_db::connect` 与 `AppState::connect` 保持兼容，新配置入口为 additive API。
- [x] 配置渲染不执行 shell eval。

**Verification:**

- [x] `python3 scripts/deploy/check-config.py` 退出码 0 并覆盖 secret file、pool、兼容入口和脱敏。
- [x] `export RUN_ID="prd-06-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd06_` 退出码 0 且 prd06_* passed >= 1。

**Full-suite trigger:** T-1：orion-db 公开配置行为。

**Dependencies:** PRD-46、DEP-02

**Deliverables:** N/A

**Implementation write set:** `deploy/orion-server.env.example`、`scripts/deploy/check-config.py`、`crates/orion-server/src/main.rs`、`lib.rs`、`config.rs`、`http.rs`、`crates/orion-db/src/connect.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/test-infra/with-run.sh`、`scripts/ci/run-integration.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 secret file、pool、additive API 与凭证重启轮换；不改变现有调用签名。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** secret 只经 `*_FILE`/secret manager 提供；真实 token、私有地址与签名 URL 不进入计划、日志或证据。

**Performance budget:** DB pool 默认 10、合法 2 至 50，锁使用独立连接；请求路径不得创建新 pool。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=配置与 pool; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=4; prod-files=10; scope=M; deps=PRD-46,DEP-02; writeset=序列化于 PRD-46; release=independent; split-from=N/A; exception=N/A`

### Task PRD-19: 生产 JWT trust 与 signer

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 提供可配置生产 issuer/audience 与 HMAC signer，保持测试专用 policy 独立。

**Out of scope:** 不实现完整 IdP；pool 与通用 secret file 由 PRD-06 承接；key ring 轮换由 PRD-52 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `OwnedJwtPolicy` 以 owned issuer/audience/scope 驱动 HTTP、WS、SSE，原静态 policy、`JwtClaims::validate` 与 `AppState::connect` 保持兼容 | `crates/orion-contracts/src/jwt.rs`、`crates/orion-server/src/http.rs`、`ws.rs`、`sse.rs`、`targets.rs` |
| secret-file 正式入口要求明确 issuer/audience 并拒绝测试 issuer；staging 与生产的 HMAC、DB、bucket、listen 和 trust 配置分别构造 | `crates/orion-server/src/config.rs`、`deploy/orion-server.env.example`、`docs/operations/server.md` |
| 标准库 signer 限制 scope 与 1–900 秒 TTL，只写 owner-only protected fd；真实 server 接受生产 token，并以 401 拒绝错误 HMAC、issuer、audience、scope 与过期 token | `scripts/deploy/issue-token.py`、`check-jwt.py`、`crates/orion-server/tests/production_bootstrap.rs` 的 `prd19_*` |
| 配置单元测试 2/2、contracts owned policy 1/1、真实 server 场景 1/1 通过 | RUN_ID `prd-19-20261031t145001z` |
| 全量配置、signer、fmt、Clippy、workspace 与整合证据通过；完整 `production_bootstrap` 27/27 通过 | RUN_ID `p19-int-20261031t145616z` |
| 实现提交 `e23b27ef618bdcc5e6092888346f7830afa2e253` 的远端 orion2 CI 为 completed/success | [CI run 41212875125](https://github.com/gitmono-dev/orion2/actions/runs/41212875125) |

**Acceptance criteria:**

- [x] `OwnedJwtPolicy` 与生产 issuer/audience 的配置快照保留既有静态 policy 和测试调用方。
- [x] 生产验证拒绝测试 issuer。
- [x] staging 与生产的 issuer、HMAC、DB、bucket、hostname 配置完全隔离。
- [x] `issue-token.py` 只用 Python 标准库 HMAC 按既有 scope/audience 签发 <=900 秒 token，输出限于受保护 fd。
- [x] 错误 scope 的 token 被拒绝。
- [x] 过期 token 被拒绝。
- [x] 错误 issuer 的 token 被拒绝。
- [x] 错误 audience 的 token 被拒绝。

**Verification:**

- [x] `python3 scripts/deploy/check-jwt.py` 退出码 0 并覆盖 owned policy、issuer/audience、stdlib signer、scope/TTL 与 staging 隔离。
- [x] `export RUN_ID="prd-19-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd19_` 退出码 0 且 prd19_* passed >= 1。

**Full-suite trigger:** T-1：公开 JWT 配置与验证行为。

**Dependencies:** PRD-51、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/issue-token.py`、`scripts/deploy/check-jwt.py`、`scripts/deploy/check-config.py`、`crates/orion-contracts/src/lib.rs`、`jwt.rs`、`crates/orion-server/src/config.rs`、`http.rs`、`ws.rs`、`sse.rs`、`targets.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/orion-server.env.example`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补生产 trust domain、signer、key id、轮换与 staging 隔离；测试 policy 不被替换。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** secret 只经 PRD-06 的 secret file 提供；真实 token、私有地址与签名 URL 不进入计划、日志或证据。

**Performance budget:** JWT 只在请求路径验签，不引入新网络调用或无限 TTL。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=生产 JWT trust 与 signer; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=4; prod-files=11; scope=M; deps=PRD-51,DEP-02; writeset=序列化于 PRD-51; release=independent; split-from=PRD-06; exception=N/A`

### Task PRD-07: host 私网与 reverse proxy

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 固定项目名 `orion2` 与 host-network 拓扑，upstream/DB/bucket 仅 loopback，proxy 仅监听批准私网，不使用公网 bridge。nginx 与其他第三方镜像固定完整 digest。allowlist 只含 health、tasks、attempt logs/targets 和 workers WS，不含 `/v1/ready`。

**Out of scope:** 不实现 MegaUI BFF/RBAC，不强制 mTLS，不开放公网 bridge 端口或 scheduler；TLS 由 PRD-53 承接，转发与三段可达由 PRD-54 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 五个服务均使用 host-network 且无 ports；DB、RustFS、server 仅 loopback，proxy 必须显式提供批准私网 listen；所有第三方镜像与 server image 都要求完整 digest | `deploy/compose.yaml`、`docs/operations/server.md` |
| allowlist 恰为 health、tasks、attempt logs/targets 与 workers WS；`/v1/ready` 和其他路径 404，访问日志关闭 | `deploy/nginx.conf`、`docs/api/orion-v1.md` |
| `check-proxy.py topology` 通过 bridge、可变 digest、错误 bootstrap 挂载与错误路由负例及实际 Compose 渲染；此命令本身未拉取或启动镜像 | `scripts/deploy/check-proxy.py` |
| 修正后 fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 28/28、`production_healthcheck` 1/1 | RUN_ID `p07-int-20261101t065312z` |
| 授权测试 host 以本地 immutable image 启动五个服务，storage-init 成功且 server healthy；私网 health 为 200、有效 POST tasks 无凭证为 401、ready/未知路径为 404，私网未暴露 5432/9000/8080；最终 nginx 渲染仅有批准 listen，容器、volume 与测试秘密均已清理 | RUN_ID `prd-07-20261101t064902z`；`ORION_PROXY_LISTEN=192.168.1.30:8081`；`ORION_SERVER_IMAGE=orion2/orion-server@sha256:b7586edffaffafe6e45d4e0e3dbf9e99260edddbf1a2da200d56e306671b7090` |
| 离线实现提交 `197c4fe531d9db3536d8e91497dd3b666ddc5bd0` 的远端 orion2 CI 为 completed/success；该结果不替代 DEP-PRD-01 | [CI run 41217402547](https://github.com/gitmono-dev/orion2/actions/runs/41217402547) |
| bootstrap 挂载修正提交 `01f4acefea554762c254c08f98e07dcff29001b8` 的远端 orion2 CI 为 completed/success | [CI run 41282996222](https://github.com/gitmono-dev/orion2/actions/runs/41282996222) |
| 本卡所需测试 host、批准私网与 server image 均已提供并通过上述实机验收；后续 release/staging/operator 工具 root 与 SHA 由各自任务卡处理，本卡不宣称生产部署 | 用户授权与 RUN_ID `prd-07-20261101t064902z` |

**Acceptance criteria:**

- [x] 部署拓扑的完整网络与不可变镜像快照等于 Description。
- [x] proxy 路由表与 Description 的 allowlist 完全相等。

**Verification:**

- [x] `python3 scripts/deploy/check-proxy.py topology` 退出码 0 并验证网络、digest、allowlist 与非零反例。

**Full-suite trigger:** T-5：部署网络与公开入口行为。

**Dependencies:** PRD-44、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/nginx.conf`、`scripts/deploy/check-proxy.py`、`docs/operations/server.md`、`docs/api/orion-v1.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维与 API 文档补 host-network、私网入口与 allowlist；不改变 server JWT 或 readiness 路由。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 不公开 upstream、DB 或 bucket，不转发 secret 到访问日志；只接受批准的私网。

**Performance budget:** proxy 只暴露 allowlist；不得通过 bridge 误暴露 DB/bucket。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=host 私网与反代; recovery=revert; complete=yes; self-contained=yes; AC=2/8; VER=1/8; landing=2; prod-files=3; scope=M; deps=PRD-44,DEP-PRD-01; writeset=序列化于 PRD-44; release=independent; split-from=N/A; exception=N/A`

### Task PRD-25: SSE 有界历史回放

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只处理 SSE 历史的逐页懒加载、常数去重状态和 cursor 正确性，不混入 live 反压。

**Out of scope:** live buffer、keepalive 和 proxy 反压由 PRD-08 承接；不改变事件契约。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 历史每页最多 100 个事件，前一页耗尽后才读取下一页；不再有全历史 `frames` 或 `HashSet`，只保留 resume cursor、chunk 高水位与完成水位 | `crates/orion-server/src/sse.rs` |
| 计数测试证明 100 次输出只读一次、200 次只读两次、205 次只读三次；resume 从 101 开始且不重复，live 在最终高水位接续 | `scripts/deploy/check-streaming.sh history` |
| 真实 DB/RustFS 的 205 个事件及 `after=100` 均按原 sequence/cursor 输出并包含完成事件 | RUN_ID `prd-25-20261101t110743z`；`prd25_history_pages_and_resume` |
| fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 29/29、`production_healthcheck` 1/1 | RUN_ID `p25-int-20261101t111427z` |
| 实现提交 `a52306073b98799c7112a23306f84941ad3ee6e4` 的远端 orion2 CI 为 completed/success | [CI run 41301464308](https://github.com/gitmono-dev/orion2/actions/runs/41301464308) |

**Acceptance criteria:**

- [x] 每次历史读取最多 100 个事件。
- [x] 每页输出后才开始读取下一页，不建立全历史 `frames`。
- [x] 去重状态只含 cursor、chunk 高水位和完成水位，不保留全历史 `seen`。
- [x] 多页历史的内存不随总页数增长。
- [x] 重放不改变既有 sequence/cursor，也不重复已确认事件。
- [x] `check-streaming.sh history` 有多页和 resume 非零场景，由 PRD-13 集中接入 CI。

**Verification:**

- [x] `export RUN_ID="prd-25-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd25_` 退出码 0 且 prd25_* passed >= 1。
- [x] `export RUN_ID="prd-25-history-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/check-streaming.sh history` 退出码 0，验证多页、常数状态与 resume。

**Full-suite trigger:** T-5：SSE 有界历史回放。

**Dependencies:** PRD-54、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/sse.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/deploy/check-streaming.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补历史分页与常数去重状态；不改变 SSE 事件或 cursor 契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 历史帧仅含既有日志事件，不新增凭证或签名 URL。

**Performance budget:** 单页最多 100，历史状态为常数大小。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=SSE 有界历史回放; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-54,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-54; release=independent; split-from=PRD-08; exception=N/A`

### Task PRD-08: SSE live 反压与 keepalive

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只处理 SSE live 的有限乱序重排、keepalive、proxy 配置与有界内存，不重复历史回放卡。

**Out of scope:** 历史分页由 PRD-25 承接；缺口失败与断连清理由 PRD-55 承接；WS channel 由 PRD-22 承接；不改变错误帧契约。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| live buffer 上限为 256，容量内按 sequence 重排，溢出以既有 unavailable 帧关闭；已知 gap 15 秒超时，普通 idle 不启动 deadline | `crates/orion-server/src/sse.rs`、`scripts/deploy/check-streaming.sh sse` |
| client writer 使用上限 256 的 bounded channel，慢 client 施加 backpressure，断开与 shutdown 停止写入，内存不随缓冲无限增长 | `crates/orion-server/src/sse.rs` |
| 每 5 秒发送 `: keepalive` 注释帧，不产生业务事件且 sequence/cursor 不变；真实公开 SSE endpoint 验证通过 | RUN_ID `prd-08-20261101t121758z`；`prd08_live_keepalive` |
| SSE logs location 使用 `proxy_buffering off` 与 60 秒 read timeout，和 5 秒 keepalive 相容且不改变 allowlist | `deploy/nginx.conf` |
| fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 30/30、`production_healthcheck` 1/1 | RUN_ID `p08-int-20261101t122312z` |
| 实现提交 `3f65023cc176791dda6918e01d61b35b8fb3740a` 的远端 orion2 CI 为 completed/success | [CI run 41306741518](https://github.com/gitmono-dev/orion2/actions/runs/41306741518) |

**Acceptance criteria:**

- [x] live `buffered` 上限为 `orion_logs::HUB_CAPACITY`（256）。
- [x] 连接写队列上限为 `orion_logs::HUB_CAPACITY`（256）。
- [x] 容量内的乱序事件可按 sequence 重排。
- [x] idle 的 `: keepalive` 注释帧不产生业务事件。
- [x] keepalive 不改变 sequence/cursor。
- [x] SSE proxy 禁用 buffering。
- [x] SSE proxy timeout 与 keepalive 相容。
- [x] 慢 client 的缓冲内存有界。

**Verification:**

- [x] `export RUN_ID="prd-08-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd08_` 退出码 0 且 prd08_* passed >= 1，覆盖乱序重排与容量。
- [x] `export RUN_ID="prd-08-stream-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/check-streaming.sh sse` 退出码 0，覆盖 keepalive、proxy 与有界缓冲。

**Full-suite trigger:** T-5：SSE live 反压与 keepalive。

**Dependencies:** PRD-25、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/sse.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/nginx.conf`、`scripts/deploy/check-streaming.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补乱序重排、gap timeout、缓冲与 keepalive；不改变 SSE 事件契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** keepalive 不含日志正文、JWT、签名 URL 或用户数据。

**Performance budget:** live 与写缓冲最多 256，gap timeout 为 15 秒，失败必须关闭。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=SSE live 反压与 keepalive; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=3; prod-files=3; scope=M; deps=PRD-25,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-25; release=independent; split-from=N/A; exception=N/A`

### Task PRD-22: WS 反压与饱和

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只处理 worker WS 的有界 outbound channel 与饱和失败，与 SSE 和协议心跳分离验收。

**Out of scope:** 协议 Ping/Pong 与超时由 PRD-56 承接；不新增业务消息类型，不改变 lease 契约。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 每 worker outbound channel 固定为 256；dispatch 在读取或建立 lease 前先取得 permit，满载或关闭时有界拒绝并通知连接断开；满载后 1000 次尝试仍不增加队列 | `crates/orion-server/src/ws.rs`、`scripts/deploy/check-streaming.sh saturation`，1/1 通过 |
| 真实 WS 在 handshake 后暂停传输，饱和后 session 有界断连，未派送 attempt 保持 pending；测试资源已清理 | RUN_ID `prd-22-20261101t140538z` |
| saturation 结构与单元验收通过，隔离基础设施完成清理 | RUN_ID `prd-22-stream-20261101t140701z` |
| fmt、Clippy、workspace、black-box、整合、隔离与证据检查通过；`production_bootstrap` 32/32、`production_healthcheck` 1/1 | RUN_ID `p22-int-20261101t141815z` |
| 实现提交 `aa6edda8f0b4ce819cfb258a2c41b50920b9c220` 的远端 orion2 CI 为 completed/success | [CI run 41315941493](https://github.com/gitmono-dev/orion2/actions/runs/41315941493) |

**Acceptance criteria:**

- [x] 每个 worker 的 outbound channel 上限为 256。
- [x] channel 饱和时有界拒绝。
- [x] channel 饱和时可断连而不允许 OOM。
- [x] 慢 client 的内存有界。

**Verification:**

- [x] `export RUN_ID="prd-22-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd22_` 退出码 0 且 prd22_* passed >= 1。
- [x] `export RUN_ID="prd-22-stream-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/check-streaming.sh saturation` 退出码 0，覆盖饱和与有界内存。

**Full-suite trigger:** T-5：WS 反压与饱和。

**Dependencies:** PRD-55、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/nginx.conf`、`scripts/deploy/check-streaming.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 WS channel 饱和与有界内存；Ping/Pong 由 PRD-56 文档化，不改变 WS 业务消息或租约契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 协议心跳不携带日志正文、JWT、签名 URL 或用户数据。

**Performance budget:** 每 worker outbound channel 最多 256；慢 client 不得使全局内存无界增长。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 反压与饱和; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=3; prod-files=3; scope=M; deps=PRD-55,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-55; release=independent; split-from=PRD-08; exception=N/A`

### Task PRD-09: readiness 与依赖 probe

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 区分 liveness/readiness，使用启动结果缓存与低成本 DB/bucket probe。ready DTO、contracts 导出、OpenAPI、snapshot 和 fixture 同卡更新，`health-check --ready` 使用内部 ready，默认仍检查 health。

**Out of scope:** 不在 probe 中重跑 migration/preflight；运行期故障与 janitor 退避由 PRD-57 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `/v1/health` 只表示进程存活；`/v1/ready` 仅接受 loopback，非 loopback 为 404；启动成功后才标记 ready，DB `SELECT 1` 与 sentinel HeadObject 均有 2 秒上限且不写业务数据或对象 | `crates/orion-server/src/http.rs`、`main.rs`、`lib.rs` |
| `ReadyResponse`、ready/unavailable fixtures、JSON schema、OpenAPI、inventory 与验证同步完成；schema_snapshot 7/7、wire_fixtures 4/4 | `crates/orion-contracts/src/http.rs`、`openapi.rs`、`snapshots/openapi-orion-v1.json` |
| 启动缓存、sentinel 与 DB 故障都返回 503，health 保持 200；task 数与 sentinel 内容不变，CLI `--ready` 成功；focused 2/2 | RUN_ID `prd-09-20261101t151304z` |
| host 内 ready 成功而 TLS proxy 对 `/v1/ready` 返回 404，既有 forwarding 保持通过 | RUN_ID `prd-09-proxy-20261101t151352z` |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow 与 proxy 检查通过；`production_bootstrap` 35/35、`production_healthcheck` 1/1 | RUN_ID `p09-int-20261101t152628z` |
| 实现提交 `99f295de5ae7bd2d5186d00adb981b548e514748` 的远端 orion2 CI 为 completed/success | [CI run 41321712741](https://github.com/gitmono-dev/orion2/actions/runs/41321712741) |

**Acceptance criteria:**

- [x] `/v1/health` 仅表示进程存活。
- [x] `/v1/ready` 仅供 loopback 内部 probe。
- [x] proxy 对 `/v1/ready` 返回 404。
- [x] 启动结果缓存失败时 ready 返回 503。
- [x] 当前 DB `SELECT 1` 失败时 ready 返回 503。
- [x] readiness sentinel 的 HeadObject 失败时 ready 返回 503。
- [x] probe 不写对象。
- [x] probe 不修改业务数据。

**Verification:**

- [x] `export RUN_ID="prd-09-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd09_` 退出码 0 且 prd09_* passed >= 1，包含内部 ready、proxy 404 与 sentinel 失败。
- [x] `cargo test -p orion-contracts --test schema_snapshot --test wire_fixtures` 退出码 0 且两个 target 均非零通过，验证新 readiness snapshot/fixture 与 OpenAPI snapshot 一致。
- [x] `export RUN_ID="prd-09-proxy-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh` 退出码 0，在 ready 路由已存在后验证 host 内 ready 成功而 proxy 明确拒绝为 404。

**Full-suite trigger:** T-1：公开 readiness 与错误契约。

**Dependencies:** PRD-56、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`http.rs`、`lib.rs`、`janitor.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`crates/orion-contracts/src/lib.rs`、`http.rs`、`inventory.rs`、`openapi.rs`、`crates/orion-contracts/snapshots/openapi-orion-v1.json`、`snapshots/schema.http.ready-response.json`、`crates/orion-contracts/fixtures/http/ready.success.json`、`fixtures/http/ready.unavailable.json`、`crates/orion-contracts/tests/schema_snapshot.rs`、`tests/wire_fixtures.rs`、`deploy/nginx.conf`、`scripts/deploy/proxy-smoke.sh`、`docs/api/orion-v1.md`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 新增 `/v1/ready` 的 OpenAPI/JSON schema 与故障语义；既有 `/v1/health` 保持存活检查。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** readiness 只暴露聚合可用性；不返回依赖地址、凭证、payload 或日志正文。

**Performance budget:** probe 有超时且只执行低成本 SELECT/HEAD，不做全表扫描或对象写入。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=readiness 与依赖 probe; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=4; prod-files=10; scope=M; deps=PRD-56,DEP-02; writeset=序列化于 PRD-56; release=independent; split-from=N/A; exception=N/A`

### Task PRD-10: 结构化脱敏日志与 rotation

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只提供结构化脱敏运行日志、request_id/dependency 关联和有界 rotation。

**Out of scope:** 外部信号与告警由 PRD-26/27 承接；不引入 APM，不记录 payload、JWT 或用户正文。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 每个 HTTP 请求输出一个 JSON，含 request_id、模板 route、status、duration_ms 与固定 dependency_kind；不记录 header、query、payload、secret 或依赖地址 | `crates/orion-server/src/http.rs`、RUN_ID `prd-10-20261101t160748z` 的真实 stderr 验收 1/1 |
| Compose 强制包含 `deploy/logging.yaml`，合并后全部服务使用 `local`、`max-size=20m`、`max-file=5` | `deploy/compose.yaml`、`deploy/logging.yaml` |
| 真实 Docker local driver 产生当前与压缩轮替档，大小与 gzip integrity 合格，`docker logs` 样本可读且旧记录被移除 | `python3 scripts/deploy/check-observability.py logs` 退出码 0 |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow、proxy 与日志检查通过；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p10-int-20261101t160854z` |
| 实现提交 `8d1e48024ce5b25fef72398634a955296be632da` 的远端 orion2 CI 为 completed/success | [CI run 41325753479](https://github.com/gitmono-dev/orion2/actions/runs/41325753479) |

**Acceptance criteria:**

- [x] 结构化日志含 request_id、route、status、duration 与低基数 dependency_kind，不含 secret 或用户正文。
- [x] Compose 强制叠加 `deploy/logging.yaml`，使用 `local` driver、`max-size=20m`、`max-file=5`。
- [x] 实际日志样本证明脱敏和 rotation，校验由 PRD-13 集中接入 CI。

**Verification:**

- [x] `export RUN_ID="prd-10-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd10_` 退出码 0 且 prd10_* passed >= 1。
- [x] `python3 scripts/deploy/check-observability.py logs` 退出码 0，验证字段、脱敏与 rotation。

**Full-suite trigger:** T-5：结构化日志与 rotation。

**Dependencies:** PRD-57、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/compose.yaml`、`deploy/logging.yaml`、`scripts/deploy/check-observability.py`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补结构化日志与 rotation；不新增公开日志字段。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 只记录聚合事件和 request_id；禁止 secret、payload、私有地址与签名 URL。

**Performance budget:** 日志单文件 20MiB、最多 5 个，不在请求路径同步写大型 payload。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=结构化脱敏日志与 rotation; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=3; prod-files=5; scope=M; deps=PRD-57,DEP-PRD-01; writeset=序列化于 PRD-57; release=independent; split-from=N/A; exception=N/A`

### Task PRD-26: 外部信号生成

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只产生 probe、容器退出/重启、停机和依赖信号，不负责 textfile 的安全发布。

**Out of scope:** textfile 发布由 PRD-33 承接；采集由 PRD-29 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定 digest 的 blackbox-exporter 只听 `127.0.0.1:9115`，`http_loopback_ready` 对内部 `/v1/ready` 实际返回成功与失败 | `deploy/blackbox.yaml`、RUN_ID `prd-26-20261101t165717z` |
| `orion-monitor.service` 的 run 模式产生 container_exit/restart、shutdown_deadline 与 dependency readiness；只保留固定字段，原子写入最多 64 笔非 `.prom` 中间文件，路径只经 `${ORION_OPS_ROOT}/current` | `deploy/orion-monitor.service`、`scripts/deploy/monitor.sh` |
| `ss -H -ltnp` 只检查 stack PID/子进程，外部 listener 被排除；停止后无 monitor/Docker events 晚写或孤儿任务 | RUN_ID `prd-26-20261101t165717z`、`prd-26-20261101t165854z` |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow、proxy、signals 与 logs 检查通过；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p26-int-20261101t170001z` |
| 实现提交 `38c12de8d3f74f4d0ff9970320015c8686476c2b` 的远端 orion2 CI 为 completed/success | [CI run 41330075674](https://github.com/gitmono-dev/orion2/actions/runs/41330075674) |

**Acceptance criteria:**

- [x] blackbox exporter 只监听 `127.0.0.1:9115`。
- [x] blackbox 实际探测内部 `/v1/ready`。
- [x] `orion-monitor.service` 产生容器退出/重启事件。
- [x] monitor 产生 shutdown deadline 事件。
- [x] monitor 产生脱敏 dependency_kind 事件。
- [x] 四类信号先由 `monitor.sh` 写入非 `.prom` 中间文件，路径只经 `/etc/orion2/ops.env` 的 `${ORION_OPS_ROOT}/current`，不引用字面安装根或开发者 checkout。
- [x] `ss -H -ltnp` 只检查本栈容器 PID 与子进程。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py signals` 退出码 0，校验四类信号来源。
- [x] `export RUN_ID="prd-26-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/monitor-smoke.sh signals` 退出码 0，验证四类信号和 stack-PID 监听范围。

**Full-suite trigger:** T-5：外部信号生成。

**Dependencies:** PRD-10、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/blackbox.yaml`、`deploy/logging.yaml`、`deploy/orion-monitor.service`、`scripts/deploy/monitor.sh`、`scripts/deploy/check-observability.py`、`scripts/deploy/monitor-smoke.sh`、`scripts/deploy/check-proxy.py`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确四类信号与 stack-PID 检查范围；不改变 server API。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 信号只含低基数状态，不含 token、私有地址、payload 或签名 URL。

**Performance budget:** 信号发布有界，不保存正文或无限历史。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=外部信号生成; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=6; scope=M; deps=PRD-10,DEP-PRD-01; writeset=序列化于 PRD-10; release=independent; split-from=PRD-10; exception=N/A`

### Task PRD-33: textfile ACL 与身份

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只负责 textfile 目录/文件属主和 mode，保证 node-exporter 的实际身份可读取。

**Out of scope:** 原子发布由 PRD-42 承接；信号生成由 PRD-26 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 目录与父目录均为 `root:65534/0750`，临时及最终文件为 `root:65534/0640`；只有 root 写入，65534 组只读 | `scripts/deploy/monitor.sh`、root fixture runner 的 stat 验收 |
| 实际 `65534:65534` 能读取最终文件，root-owned 测试目录以限定 runner 清理 | RUN_ID `prd-33-20261101t172138z` |
| signals 回归通过，既有 blackbox、事件与监听语义未变 | RUN_ID `prd-33-signals-20261101t172238z` |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow、proxy、signals、textfile 与 logs 检查通过；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p33-int-20261101t172238z` |
| 实现提交 `f18e8e964c41706a3331f649cc28cdaea6e84cdc` 的远端 orion2 CI 为 completed/success | [CI run 41332655664](https://github.com/gitmono-dev/orion2/actions/runs/41332655664) |

**Acceptance criteria:**

- [x] textfile 目录的完整 ACL 快照等于 `root:65534/0750`。
- [x] 临时文件与最终 `.prom` 的完整 ACL 快照等于 `root:65534/0640`。
- [x] 实际 65534:65534 身份能读取最终文件。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py textfile` 退出码 0，校验目录/文件属主与 mode。
- [x] `export RUN_ID="prd-33-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/monitor-smoke.sh textfile` 退出码 0，验证实际身份读取和 stat。

**Full-suite trigger:** T-5：textfile ACL 与身份。

**Dependencies:** PRD-26、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/monitor.sh`、`scripts/deploy/check-observability.py`、`scripts/deploy/monitor-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确目录/文件属主、mode 与实际身份读取；不改变信号语义。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 发布内容只含非敏感状态，node-exporter 只有只读权限。

**Performance budget:** 目录和文件身份只允许 root 写入、65534 组读取。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=textfile ACL 与身份; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=1; prod-files=3; scope=M; deps=PRD-26,DEP-PRD-01; writeset=序列化于 PRD-26; release=independent; split-from=PRD-26; exception=N/A`

### Task PRD-42: textfile 原子发布

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只负责临时文件隐藏、完整性校验与原子 rename，不重复 ACL 验证。

**Out of scope:** ACL 由 PRD-33 承接；采集由 PRD-29 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 隐藏暫存不以 `.prom` 結尾；有效快照以原子 rename 發布，失敗與成功均清理暫存 | `scripts/deploy/monitor.sh`、`check-observability.py publish` |
| 五次發布與 100 次並發讀取未見半成品；含 `payload` 的資料非零拒絕且原檔 SHA-256 不變，65534 可讀 | RUN_ID `prd-42-20261101t181441z` |
| signals 與 textfile 實機回歸通過，ACL 與既有監控語義保持 | RUN_ID `prd-42-signals-20261101t181511z`、`prd-42-textfile-20261101t182606z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p42-int-20261101t181622z` |
| 實作提交 `7e2e412d2d24b6d36584eddc7af0466da47c88cd` 的遠端 orion2 CI 為 completed/success | [CI run 41336748085](https://github.com/gitmono-dev/orion2/actions/runs/41336748085) |

**Acceptance criteria:**

- [x] 临时文件不以 `.prom` 结尾。
- [x] 部分写入的内容不会被 scrape 为有效指标。
- [x] 校验失败时不执行 rename。
- [x] 校验通过后以原子 rename 发布可读的 `.prom`。
- [x] 并发读者看不到半成品。
- [x] 失败或成功后的残留临时文件均被清理。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py publish` 退出码 0，校验临时文件与原子发布协议。
- [x] `export RUN_ID="prd-42-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/monitor-smoke.sh publish` 退出码 0，验证部分隐藏、失败不发布、完成可读、并发读者无半成品和残留临时文件清理。

**Full-suite trigger:** T-5：textfile 原子发布。

**Dependencies:** PRD-33、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/monitor.sh`、`scripts/deploy/check-observability.py`、`scripts/deploy/monitor-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确临时文件、完整校验与原子发布；不改变信号语义。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 发布内容只含非敏感状态，部分写入不暴露为指标。

**Performance budget:** 只保留当前完整快照，未完成文件不占指标位置。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=textfile 原子发布; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=1; prod-files=3; scope=M; deps=PRD-33,DEP-PRD-01; writeset=序列化于 PRD-33; release=independent; split-from=PRD-33; exception=N/A`

### Task PRD-29: 监控栈采集

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只用固定 digest 的 node-exporter 以 `user: "65534:65534"` 和只读挂载读取 PRD-33 的 textfile，不包含 Prometheus 配置。

**Out of scope:** Prometheus 采集由 PRD-34 承接；告警规则由 PRD-27 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定 digest、`65534:65534`、textfile-only 與 loopback 配置快照通過，七個服務的 logging 與 host-network 守門同步 | `deploy/compose.yaml`、`check-observability.py node`、`check-proxy.py forwarding` |
| 實際容器僅輸出 textfile collector，65534 可讀完整 `.prom`；目標 PID 的 listener 集合僅 `127.0.0.1:9100` | RUN_ID `prd-29-node-20261101t192703z` |
| Docker heredoc 補上 `-i`，rootless listener 使用限定容器命名空間的審核；publish 與 textfile 實機回歸均實際執行並通過 | RUN_ID `prd-29-publish-20261101t192746z`、`prd-29-textfile-20261101t192815z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p29-int-20261101t192930z` |
| 實作提交 `47f0655a8eadda842e69680976239b6db7db79ee` 的遠端 orion2 CI 為 completed/success | [CI run 41342866390](https://github.com/gitmono-dev/orion2/actions/runs/41342866390) |

**Acceptance criteria:**

- [x] node-exporter 的不可变身份与挂载配置快照等于 Description 的固定 digest、65534:65534 和只读要求。
- [x] collector 集合只含 textfile。
- [x] 实际 65534:65534 身份可读取发布后的 `.prom`。
- [x] stack-PID 的监听集合只含 `127.0.0.1:9100`。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py node` 退出码 0，校验 digest、UID/GID、collector、挂载与监听地址。
- [x] `export RUN_ID="prd-29-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/monitor-smoke.sh node` 退出码 0，验证实际身份读取与 stack-PID 监听范围。

**Full-suite trigger:** T-5：node-exporter 采集。

**Dependencies:** PRD-42、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`scripts/deploy/check-observability.py`、`scripts/deploy/monitor-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 node-exporter 身份、textfile-only collector、挂载与 loopback；不改变 server API。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 监控端口仅 loopback，node-exporter 不能写 textfile，采集内容不含敏感信息。

**Performance budget:** 只采集当前 textfile，不启用默认 host collectors。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=node-exporter 采集; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-42,DEP-PRD-01; writeset=序列化于 PRD-42; release=independent; split-from=PRD-26; exception=N/A`

### Task PRD-34: Prometheus 采集与保留

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只用 Prometheus 采集 probe 与 node-exporter，并限制监听和保留，不混入告警规则。

**Out of scope:** node-exporter 由 PRD-29 承接；告警规则由 PRD-27 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定 digest、兩個 scrape 目標、唯讀配置、`7d`/`1GiB` 與 loopback 快照通過；`promtool check config` 成功 | `deploy/compose.yaml`、`deploy/prometheus.yaml`、`check-observability.py stack` |
| blackbox 與 node-exporter 均為 up，`probe_success` 與完整 textfile 指標可查；retention API 回讀 `1w`/`1GiB`，四個服務 listener 集合正確 | RUN_ID `prd-34-20261101t202949z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p34-int-20261101t203950z` |
| 實作提交 `0a1168f3a34f18d4cbd4aad05613a37e4fdeca7e` 的遠端 orion2 CI 為 completed/success | [CI run 41348874727](https://github.com/gitmono-dev/orion2/actions/runs/41348874727) |

**Acceptance criteria:**

- [x] Prometheus 固定 digest。
- [x] Prometheus 只监听 `127.0.0.1:9090`。
- [x] retention time 为 7 天。
- [x] retention size 最多 1GiB。
- [x] 实际 scrape blackbox。
- [x] 实际 scrape node-exporter。
- [x] `monitor-smoke.sh stack` 验证目标可用且 stack-PID 无其他非 loopback listener。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py stack` 退出码 0，校验 digest、retention 与监听地址。
- [x] `export RUN_ID="prd-34-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/monitor-smoke.sh stack` 退出码 0，验证两个 scrape 目标和监听范围。

**Full-suite trigger:** T-5：Prometheus 采集与保留。

**Dependencies:** PRD-29、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/prometheus.yaml`、`scripts/deploy/check-observability.py`、`scripts/deploy/monitor-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 Prometheus retention、scrape 与 loopback；不改变 server API。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 监控端口仅 loopback，不采集用户正文或 secret。

**Performance budget:** Prometheus 最多保留 7 天且不超过 1GiB。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=Prometheus 采集与保留; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-29,DEP-PRD-01; writeset=序列化于 PRD-29; release=independent; split-from=PRD-26; exception=N/A`

### Task PRD-27: 告警规则

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只定义依赖与启动告警、严重度与恢复条件，不包含 readiness/停机规则或触发验收。

**Out of scope:** readiness/停机规则由 PRD-43 承接；触发与恢复验收由 PRD-35/41 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| DB/S3 outage、啟動失敗與重啟耗盡四條規則均含 severity 與 recovery；scrape 將 database/object_store 正規化為 db/s3 | `deploy/alerts.yaml`、`deploy/prometheus.yaml`、`check-observability.py alerts` |
| `promtool check config`、規則檢查與四個實際告警評估情境全部通過 | RUN_ID `prd-27-20261101t213544z` |
| 既有 stack 掛載唯讀規則後，兩個目標、指標、retention 與 listener 回歸通過 | RUN_ID `prd-27-stack-20261101t213626z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p27-int-20261101t213733z` |
| 實作提交 `3c014e42e7115f50d4ac7e27b2ca73a5c75dad0b` 的遠端 orion2 CI 為 completed/success | [CI run 41353833954](https://github.com/gitmono-dev/orion2/actions/runs/41353833954) |

**Acceptance criteria:**

- [x] DB outage 规则由 dependency_kind=db 驱动。
- [x] S3 outage 规则由 dependency_kind=s3 驱动。
- [x] 启动失败/重启耗尽规则由容器状态驱动。
- [x] 每条规则都有明确严重度。
- [x] 每条规则都有明确恢复条件。
- [x] Compose 将本卡 `alerts.yaml` 以只读方式挂载到 Prometheus。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py alerts` 退出码 0，校验依赖/启动规则、严重度与恢复条件。
- [x] `export RUN_ID="prd-27-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/alert-smoke.sh definitions` 退出码 0，验证规则定义非零覆盖。

**Full-suite trigger:** T-5：依赖与启动告警定义。

**Dependencies:** PRD-34、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/prometheus.yaml`、`deploy/alerts.yaml`、`scripts/deploy/check-observability.py`、`scripts/deploy/alert-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补依赖/启动规则、严重度与恢复；不包含触发或通知。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 规则只引用非敏感状态与计数，不包含 secret 或用户正文。

**Performance budget:** 规则只使用 PRD-34 的有界监控数据。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=依赖与启动告警定义; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=5; scope=M; deps=PRD-34,DEP-PRD-01; writeset=序列化于 PRD-34; release=independent; split-from=PRD-10; exception=N/A`

### Task PRD-43: readiness 与停机告警定义

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 只定义 readiness 与停机告警、严重度与恢复条件，不包含依赖/启动规则或触发验收。

**Out of scope:** 依赖/启动规则由 PRD-27 承接；触发与恢复验收由 PRD-35/41 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| readiness 以連續一分鐘 `probe_success == 0` 觸發並於成功探測恢復；shutdown deadline 以監控訊號觸發並於五分鐘靜默後恢復，均含 severity/recovery | `deploy/alerts.yaml`、`check-observability.py alerts` |
| 六個規則的 `promtool test rules` 全部通過，包含 readiness 與 shutdown 新情境 | RUN_ID `prd-43-20261101t223324z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p43-int-20261101t224246z` |
| 實作提交 `d46e66b062b6b3bc59e63b0da2293cfd9edb611b` 的遠端 orion2 CI 為 completed/success | [CI run 41359336209](https://github.com/gitmono-dev/orion2/actions/runs/41359336209) |

**Acceptance criteria:**

- [x] 连续 readiness 失败规则由 blackbox probe 驱动。
- [x] shutdown timeout 规则由 monitor deadline 状态驱动。
- [x] 每条规则都有明确严重度。
- [x] 每条规则都有明确恢复条件。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py alerts` 退出码 0，校验 readiness/停机规则、严重度与恢复条件。
- [x] `export RUN_ID="prd-43-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/alert-smoke.sh definitions` 退出码 0，验证规则定义非零覆盖。

**Full-suite trigger:** T-5：readiness 与停机告警定义。

**Dependencies:** PRD-27、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/alerts.yaml`、`scripts/deploy/check-observability.py`、`scripts/deploy/alert-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补 readiness/停机规则、严重度与恢复；不包含触发或通知。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 规则只引用非敏感状态与计数，不包含 secret 或用户正文。

**Performance budget:** 规则只使用 PRD-34 的有界监控数据。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=readiness 与停机告警定义; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-27,DEP-PRD-01; writeset=序列化于 PRD-27; release=independent; split-from=PRD-27; exception=N/A`

### Task PRD-35: 告警触发验收

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 逐一执行五类告警的实际触发场景，不混入恢复断言、规则定义或通知。

**Out of scope:** 恢复验收由 PRD-41 承接；规则定义由 PRD-27/43 承接；通知由 PRD-30 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| DB、S3、啟動／重啟、readiness、shutdown 五個獨立有限場景均實際進入 firing，逐項輸出 `alert trigger ok`，無 skip | RUN_ID `prd-35-20261101t233907z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p35-int-20261101t233948z` |
| 實作提交 `0319fbacf08b0c76a04ba6bf4ca4da7a68252269` 的遠端 orion2 CI 為 completed/success | [CI run 41364008497](https://github.com/gitmono-dev/orion2/actions/runs/41364008497) |

**Acceptance criteria:**

- [x] DB outage 场景实际触发。
- [x] S3 outage 场景实际触发。
- [x] 启动失败/重启耗尽场景实际触发。
- [x] 连续 readiness 失败场景实际触发。
- [x] shutdown timeout 场景实际触发。
- [x] `alert-smoke.sh trigger` 对五类场景逐项记录非零结果，skip 不算通过。

**Verification:**

- [x] `export RUN_ID="prd-35-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/alert-smoke.sh trigger` 退出码 0，逐项验证五类触发场景。

**Full-suite trigger:** T-5：告警触发验收。

**Dependencies:** PRD-43、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/alert-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补五类触发场景证据；不修改规则或通知。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 故障场景只记录非敏感状态，不包含 token、私有地址或用户正文。

**Performance budget:** 每个场景有界超时，不使用永久告警冒充触发。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=告警触发验收; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-43,DEP-PRD-01; writeset=序列化于 PRD-43; release=independent; split-from=N/A; exception=N/A`

### Task PRD-41: 告警恢复验收

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 逐一执行五类告警的实际恢复场景，不混入触发断言、规则定义或通知。

**Out of scope:** 触发验收由 PRD-35 承接；规则定义由 PRD-27/43 承接；通知由 PRD-30 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| DB、S3、啟動／重啟、readiness、shutdown 五個有限故障序列在健康或靜默窗口後均無殘留告警，逐項輸出 `alert recover ok`，無永久故障或 skip | RUN_ID `prd-41-20261102t003507z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p41-int-20261102t003546z` |
| 實作提交 `0ec5b472bdfbe91b7d0d1c4643071edd0d2a4698` 的遠端 orion2 CI 為 completed/success | [CI run 41368892400](https://github.com/gitmono-dev/orion2/actions/runs/41368892400) |

**Acceptance criteria:**

- [x] DB outage 恢复后告警清除。
- [x] S3 outage 恢复后告警清除。
- [x] 启动/重启恢复后告警清除。
- [x] readiness 恢复后告警清除。
- [x] shutdown 完成后超时告警清除。
- [x] `alert-smoke.sh recover` 对五类场景逐项记录非零结果，skip 不算通过。

**Verification:**

- [x] `export RUN_ID="prd-41-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/alert-smoke.sh recover` 退出码 0，逐项验证五类恢复场景。

**Full-suite trigger:** T-5：告警恢复验收。

**Dependencies:** PRD-35、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/alert-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补五类恢复场景证据；不修改规则或通知。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 恢复场景只记录非敏感状态，不包含 token、私有地址或用户正文。

**Performance budget:** 每个场景有界超时，不使用永久告警冒充恢复。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=告警恢复验收; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-35,DEP-PRD-01; writeset=序列化于 PRD-35; release=independent; split-from=PRD-35; exception=N/A`

### Task PRD-30: 告警通知通道

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用固定 digest 的 Alertmanager 交付 PRD-35/41 的告警，HTTP 仅监听 `127.0.0.1:9093`，`--cluster.listen-address=` 为空，分别验证通知与恢复。

**Out of scope:** 告警规则由 PRD-27/43 承接；备份年龄规则由 PRD-28 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| Alertmanager 使用固定 digest、非 root、loopback HTTP 與空 cluster 配置；renderer 直接讀受保護 secret file，不把 webhook 放進命令列，Prometheus 只指向 `127.0.0.1:9093` | `deploy/compose.yaml`、`deploy/alertmanager.yaml`、`deploy/prometheus.yaml` |
| 真實 firing 與 resolved 通知均送達，payload 僅有核准 labels 與恢復註記；stack-PID 只監聽 `127.0.0.1:9093`，沒有 9094，測試資源完成清理 | RUN_ID `prd-30-20261102t023728z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1 | RUN_ID `p30-int-20261102t024019z` |
| 實作提交 `284d096636269f905491ca6774cec40855ea7e39` 的遠端 orion2 CI 為 completed/success | [CI run 41379874293](https://github.com/gitmono-dev/orion2/actions/runs/41379874293) |

**Acceptance criteria:**

- [x] Alertmanager 的不可变单节点配置快照等于 Description 的 digest、HTTP 与空 cluster 配置。
- [x] `alerting.alertmanagers` 指向 `127.0.0.1:9093`。
- [x] 通知配置只从受保护 secret 文件渲染。
- [x] 告警 payload 只含非敏感计数与状态。
- [x] `alert-smoke.sh notify` 实际送达一条触发通知。
- [x] `alert-smoke.sh notify` 实际送达一条恢复通知。
- [x] stack-PID 在 `127.0.0.1:9093` 监听 Alertmanager HTTP。
- [x] stack-PID 不监听 Alertmanager cluster 端口 9094。

**Verification:**

- [x] `python3 scripts/deploy/check-observability.py notify` 退出码 0，校验 digest、Alertmanager 目标、secret-file 渲染、payload 与监听地址。
- [x] `export RUN_ID="prd-30-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/alert-smoke.sh notify` 退出码 0，验证通知、恢复与 stack-PID 端口。

**Full-suite trigger:** T-5：告警通知通道。

**Dependencies:** PRD-41、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/prometheus.yaml`、`deploy/alertmanager.yaml`、`scripts/deploy/check-observability.py`、`scripts/deploy/alert-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档补通知、secret-file、脱敏与 loopback；不开放 Alertmanager 集群端口。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更。

**Security and privacy:** 通知只含非敏感计数与状态，secret 仅在受保护渲染路径使用。

**Performance budget:** 通知只处理 PRD-35/41 的有界告警，不采集用户正文。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=告警通知通道; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=5; scope=M; deps=PRD-41,DEP-PRD-01; writeset=序列化于 PRD-41; release=independent; split-from=PRD-10; exception=N/A`

### Task PRD-20: staging 真实 WS 客户端

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在候选镜像发布前交付固定版本的 `staging-worker` 安全客户端，配置真实 HTTP/JWT/WS、TLS 信任与 binary 定位，供 PRD-58/48 验收。

**Out of scope:** 不执行真实 Buck2，不实现生产 runner、KVM 或新的协议消息，不进入生产镜像或生产环境；协议闭环由 PRD-58 承接，续租与重连由 PRD-48 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `staging-worker` 只使用既有 DTO、`CARGO_PKG_VERSION` 與鎖定 Tokio/rustls；強制 HTTPS/WSS、單一 RUN_ID CA 與受保護 JWT fd，不使用 insecure TLS 或跨 crate binary fallback | `crates/orion-test-support/src/bin/staging-worker.rs`、`Cargo.lock` |
| 獨立 database/bucket 與最小權限憑證避免主資料庫 migration 擁有者差異；真實 TLS register、錯誤 CA/scope/過期/trust domain 與無保護 fd 負例全部通過 | RUN_ID `prd-20-sequence-20261102t042557z`、`prd-20-worker-20261102t042635z` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1、`staging_worker` 1/1 | RUN_ID `p20-int-20261102t042714z` |
| 實作提交 `d0ae85e4b3ef852d643a4b14737ac5837ccf8462` 的遠端 orion2 CI 為 completed/success，包含新 TLS/WS target | [CI run 41389543740](https://github.com/gitmono-dev/orion2/actions/runs/41389543740) |

**Acceptance criteria:**

- [x] `staging-worker` 的完整实现边界快照只含既有 DTO、`CARGO_PKG_VERSION` 与客户端协议，不复制 server 状态机。
- [x] 固定版本 Tokio/rustls 与本次 RUN_ID CA 的完整信任配置快照禁止 insecure TLS。
- [x] 短效 JWT 只从受保护 fd 取得。
- [x] 错误 scope 的 token 被拒绝。
- [x] 过期 token 被拒绝。
- [x] 错误 trust domain 的 token 被拒绝。
- [x] `staging_worker` 的完整 binary 定位快照使用自身 bin 与显式 `ORION_SERVER_BIN`，不依赖跨 crate 的 `CARGO_BIN_EXE_*`。

**Verification:**

- [x] `export RUN_ID="prd-20-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh cargo test -p orion-test-support --test staging_worker -- --ignored --test-threads=1 prd20_` 退出码 0 且 prd20_* passed >= 1，覆盖 TLS/CA、JWT 拒绝与 binary 定位。
- [x] `export RUN_ID="prd-20-worker-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh secure` 退出码 0，验证 TLS/JWT 与受保护凭证路径。

**Full-suite trigger:** T-4、T-5：新增 ignored target 与安全客户端。

**Dependencies:** PRD-30、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-test-support/Cargo.toml`、`crates/orion-test-support/src/bin/staging-worker.rs`、`crates/orion-test-support/tests/staging_worker.rs`、`scripts/deploy/gen-test-ca.sh`、`scripts/deploy/staging-worker-smoke.sh`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`Cargo.lock`（由 Cargo 更新）、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `Cargo.lock`（依赖变化时）

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确真实 WS 测试客户端、版本、JWT、生命周期与非生产边界；不改变协议 DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更；仅清理本 RUN_ID 测试资源。

**Security and privacy:** 独立 staging 凭证只经受保护 fd 提供；真实 token、payload、私有地址与签名 URL 不进入日志或证据。

**Performance budget:** 有界 WS 队列、task/log 数和超时；完成或失败后关闭 socket 与子进程。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 真实 WS 客户端; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=3; prod-files=8; scope=M; deps=PRD-30,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-30; release=independent; split-from=PRD-15; exception=N/A`

### Task PRD-69: 发布角色 ACL

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在首次发布前交付 `gh-as.sh` 的静态角色与命令 allow-list，所有未知或不匹配的调用都在读取凭证前失败。

**Out of scope:** 凭证子进程由 PRD-70 承接；CI 选择与判定由 PRD-71/78 承接；不发布镜像或 bundle。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 64 個離線 ACL fixtures 全部通過，涵蓋八類角色與命令邊界、九個變數名稱、GET-only API、workflow/input/branch/SHA/environment/flags 負例；非法調用不到達 gh 且不輸出 token canary | `scripts/deploy/check-release-identity.sh --acl-fixtures` |
| 靜態快照只允許 release/operations dispatch、指定 read/variable 命令與 GET endpoint，repo/host 固定，Environment 審批不可繞過；未連接 GitHub 或發布 artifact | `scripts/deploy/gh-as.sh`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p69-int-20261102t094956z` |
| 實作提交 `7c9e19d0977b151b38583ce4a38e3d1f8d6ae79d` 的遠端 orion2 CI 為 completed/success | [CI run 41425522983](https://github.com/gitmono-dev/orion2/actions/runs/41425522983) |

**Acceptance criteria:**

- [x] 缺失角色在读取受保护凭证 fd 前非零退出。
- [x] 未知角色在读取受保护凭证 fd 前非零退出。
- [x] `dispatch` 仅允许 `release.yml --ref main` 且唯一 input 为 `candidate_sha`，或 `operations-release.yml --ref main` 且 inputs 仅为 `mode`、`deployment_source_sha`；mode 仅 core/monitoring/control/backup/final，其他 workflow/ID/input/value 拒绝。
- [x] `variable set` 仅允许 `ORION_CANDIDATE_SHA`、`OPERATIONS_SOURCE_SHA`、`OPERATIONS_RELEASE_HEAD_SHA`、`ORION_IMAGE_RESOLVER_TOOL_SHA`、`ORION_OPERATIONS_RESOLVER_TOOL_SHA`、`ORION_INSTALLER_BLOB_ID`、`ORION_GH_AS_SHA`、`ORION_CI_GREEN_SHA`、`ORION_PIN_TOOL_SHA`，必须 `--env production` 且 body 为完整 40 位十六进制，其他名称、环境、值或 flags 拒绝。
- [x] `read` 的 gh 子命令仅为 `run list`、`run watch`、`run download`、`variable get`；`variable get` 只允许与 set 相同的九名称、`--env production` 且无额外 flags，其他名称、缺失/错误 environment 或额外参数均在读取凭证前拒绝。
- [x] `read` 的 API 仅为 `api --method GET repos/gitmono-dev/orion2/actions/runs`，host 固定 `github.com`；查询参数仅 `head_sha`、`branch=main`、`event=push`、`per_page=2`，禁止其他 repo/host/endpoint/参数。
- [x] `read -- variable set` 与其他写命令在读取凭证前拒绝，写后回读只用 `read -- variable get`。
- [x] `read` 的 aliases、extensions、GraphQL、method override、`-f`、`--raw-field`、`-F`、`--field`、`-R`、`--repo` 与 `--hostname` 均在读取凭证前拒绝，不影响 dispatch 已声明的 `-f` inputs。

**Verification:**

- [x] `scripts/deploy/check-release-identity.sh --acl-fixtures` 退出码 0，逐项覆盖八类 ACL 结果并断言 fixture 数非零，负例包含其他 workflow/ID、read/write variable 名称、缺失/错误 environment、非 40 位值和额外 flags。
- [x] `bash -n scripts/deploy/gh-as.sh scripts/deploy/check-release-identity.sh` 通过，静态 allow-list 快照与 AC 完全相等。

**Full-suite trigger:** T-2：发布角色 ACL。

**Dependencies:** PRD-74、DEP-02、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/gh-as.sh`、`scripts/deploy/check-release-identity.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明列出完整角色、子命令、endpoint 与 GET-only 边界；不改变业务 API。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败不读取凭证、不发布。

**Security and privacy:** 无效调用不得探测或读取任何角色凭证，Environment 审批不可绕过。

**Performance budget:** 本地静态校验先于网络或凭证读取，不执行任意 gh 扩展。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=发布角色 ACL; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=PRD-74,DEP-02,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-74; release=independent; split-from=PRD-11; exception=N/A`

### Task PRD-70: 凭证子进程隔离

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为已匹配的 gh-as 角色命令交付三个角色专属受保护 fd、单次子进程凭证隔离与 `exec gh` 语义，不复用跨角色认证上下文；`ORION_GH_AS_SHA` 由 PRD-83 在完整 CI verdict 后登记。

**Out of scope:** 角色 ACL 由 PRD-69 承接；CI 选择与状态判定由 PRD-71/78 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 64 個 ACL fixtures 與 31 個憑證 fixtures 全數通過；三個不同 token canary 只注入所選角色的單次 fake gh，stdout、stderr、參數與上下文證據均零洩漏，角色交叉權限與不合規來源在讀取前拒絕 | `scripts/deploy/check-release-identity.sh --acl-fixtures`、`scripts/deploy/check-release-identity.sh --credential-fixtures` |
| owner/mode、缺失、復用、多選、非數字、FD<3、非 regular file 與繼承 GH 環境均有拒絕 fixture；固定 repo/host 與獨立 0700 設定目錄，`exec gh` 保留參數、退出碼 37 與 TERM→143，且無 wrapper 殘留 | `scripts/deploy/gh-as.sh`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p70-int-20261102t104746z` |
| 實作提交 `56bd2af1709043377dfcfbdb60800565faa3e115` 的遠端 orion2 CI 為 completed/success | [CI run 41433259206](https://github.com/gitmono-dev/orion2/actions/runs/41433259206) |

**Acceptance criteria:**

- [x] 仅接受 `ORION_RELEASE_DISPATCH_TOKEN_FD`、`ORION_RELEASE_VARIABLE_TOKEN_FD`、`ORION_RELEASE_READ_TOKEN_FD` 三个角色专属来源，拒绝继承的 `GH_TOKEN`、`GITHUB_TOKEN`、`GH_REPO`、`GH_HOST` 与 `GH_CONFIG_DIR`。
- [x] 所选 fd 的 owner/mode 校验失败时，在读取 token 或调用 gh 前退出。
- [x] wrapper 只选择当前角色对应 fd，缺失、复用或多选均失败；token 只注入该次 gh 子进程，并自行固定 `gitmono-dev/orion2` 与 `github.com`，不依赖 git remote 或共享配置。
- [x] `exec gh` 原样移交参数，不在父 shell 展开查询结果或拼接凭证参数。
- [x] gh 的退出码原样成为执行器退出码。
- [x] exec 后的信号直接作用于 gh 子进程，不遗留 wrapper 进程。
- [x] 三个不同 token canary 在各自 stdout、stderr 与证据中的出现次数均为零，且不发生跨角色输出。
- [x] 完整执行配置快照不包含 `set -x`、环境打印或 token 命令行参数。

**Verification:**

- [x] `scripts/deploy/check-release-identity.sh --acl-fixtures && scripts/deploy/check-release-identity.sh --credential-fixtures` 全部退出码 0，先重验 ACL，再用三个不同 canary 证明 read 不能 dispatch/set、dispatch 不能 set/read、variable 不能 dispatch/read，并覆盖缺失、复用、多选、参数、退出码和信号。
- [x] `bash -n scripts/deploy/gh-as.sh scripts/deploy/check-release-identity.sh` 通过，执行配置快照与 AC 完全相等。

**Full-suite trigger:** T-2：凭证子进程隔离。

**Dependencies:** PRD-69、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/gh-as.sh`、`scripts/deploy/check-release-identity.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确三个角色专属 fd、交叉权限拒绝、exec 与输出脱敏；`ORION_GH_AS_SHA` 由 PRD-83 在完整 CI verdict 后登记。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败不调用 gh、不留下 wrapper 或凭证副本。

**Security and privacy:** token 只在对应角色的受保护 fd 与单次子进程间传递，不进入日志、证据或环境转储。

**Performance budget:** 每次调用只启动一个 gh 子进程，不生成中间凭证文件或共享认证上下文。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=凭证子进程隔离; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=PRD-69,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-69; release=independent; split-from=PRD-69; exception=N/A`

### Task PRD-84: 同角色可重复凭证存取

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为三个角色 fd 增加密封 regular-file 正例和实际 `pread-token.py` helper，以 Python3 `os.pread` 保证同一角色的连续 gh 调用不共享文件 offset。

**Out of scope:** 角色 ACL 与初次子进程隔离由 PRD-69/70 承接；五类不合规来源由 PRD-87 承接；CI 与工具 pin 由后续卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `gh-as` 在 owner/mode 檢查後呼叫固定相鄰 helper，實際以 `os.pread(fd, 16385, 0)` 零偏移讀取；self-test 在密封臨時 regular file 連讀兩次內容相同，共享 offset 固定為 7，token 不進 argv 或暫存明文 | `scripts/deploy/gh-as.sh`、`scripts/deploy/pread-token.py --self-test` |
| 64 個 ACL、31 個憑證與 7 個連續 fixtures 全數通過；三個 fd 先推到 EOF，`check-ci → variable set → variable get` 依序使用 read/variable/read，`resolve → watch → resolve → download` 全部使用 read，逐步角色、canary、fd 與不變 offset 均驗證 | `scripts/deploy/check-release-identity.sh --sequential-fixtures`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p84-int-20261102t115600z` |
| 實作提交 `b47f51f5dd920e54cd4561db0d65ac330f339779` 的遠端 orion2 CI 為 completed/success | [CI run 41442271575](https://github.com/gitmono-dev/orion2/actions/runs/41442271575) |

**Acceptance criteria:**

- [x] 每个角色正例只从 owner/mode 校验通过的密封 regular file 读取；五类负例由 PRD-87 独立验收。
- [x] `pread-token.py` 实际调用 `os.pread(fd, size, 0)`，每次 gh-as 调用独立零偏移读取，不推进共享 offset，也不把 token 写入命令行或临时明文文件。
- [x] `check-ci → variable set → variable get` 的 fixture 依次使用 read、variable、read 凭证，同角色第二次读取不返回 EOF。
- [x] `resolve → watch → resolve → download` 的 fixture 连续使用 read 凭证，不跨角色提权或发生第二次读取失败。

**Verification:**

- [x] `scripts/deploy/check-release-identity.sh --acl-fixtures && scripts/deploy/check-release-identity.sh --credential-fixtures && scripts/deploy/check-release-identity.sh --sequential-fixtures` 全部退出码 0，实际执行两条连续命令序列并校验各自角色 canary。
- [x] `python3 scripts/deploy/pread-token.py --self-test` 退出码 0，真实临时 regular file 经两次 `os.pread` 返回相同内容且共享 offset 不变；`bash -n scripts/deploy/gh-as.sh scripts/deploy/check-release-identity.sh` 只用于 shell 语法检查，不冒充 pread 语义验证。

**Full-suite trigger:** T-2：同角色可重复凭证存取。

**Dependencies:** PRD-70、DEP-02、DEP-PRD-01、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/gh-as.sh`、`scripts/deploy/pread-token.py`、`scripts/deploy/check-release-identity.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确密封 regular-file、Python3 `os.pread` 与连续调用语义；不改变三角色 allow-list。

**Rollback mode:** revert

**Migration and rollback:** N/A：来源不合规或读取失败均不调用 gh、不保留 token 副本。

**Security and privacy:** token 只经当前角色密封来源和当前子进程传递，不进入日志、证据、命令行或共享 offset。

**Performance budget:** 每次调用只有一次零偏移读取和一个 gh 子进程，无后台 broker 或持久明文缓存。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=同角色可重复凭证存取; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=1; prod-files=3; scope=S; deps=PRD-70,DEP-02,DEP-PRD-01,DEP-PRD-04; writeset=序列化于 PRD-70; release=independent; split-from=PRD-70; exception=N/A`

### Task PRD-71: CI run 选择

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 交付 `check-ci-green.sh` 的精确 CI run 查询与唯一选择，输入完整 SHA，不以当前 HEAD、其他分支或其他 workflow 代替；`ORION_GH_AS_SHA` 由 PRD-83 在完整 CI verdict 后登记。

**Out of scope:** 凭证隔离与重复读取由 PRD-70/84 承接；run 状态判定由 PRD-78 承接；工具 pin 断言与登记由 PRD-83 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 16 個離線 selection fixtures 全數通過，涵蓋完整 SHA、精確 head SHA、main、push、`orion2 CI`、缺失、多結果、非整數/非正數 ID 與 malformed JSON；唯一完全匹配才回傳正整數 run ID，未接觸 GitHub 或讀取憑證 | `scripts/deploy/check-ci-green.sh --self-test selection` |
| 查詢在 SHA 驗證後才以 read 角色呼叫固定 GET `repos/gitmono-dev/orion2/actions/runs`，僅 `head_sha`、`branch=main`、`event=push`、`per_page=2`；本卡不判定 queued/in_progress/failure/cancelled 為綠燈 | `scripts/deploy/check-ci-green.sh`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p71-int-20261102t144236z` |
| 實作提交 `5efea8a7954d73fe2a944e289f15981a065dd19f` 的遠端 orion2 CI 為 completed/success | [CI run 41466517810](https://github.com/gitmono-dev/orion2/actions/runs/41466517810) |

**Acceptance criteria:**

- [x] 非完整 40 位十六进制 SHA 在查询前拒绝。
- [x] 查询只接受响应 head SHA 等于输入 SHA 的 run。
- [x] 查询只接受 main 分支的 run。
- [x] 查询只接受 `push` 事件的 run。
- [x] 查询只接受 `orion2 CI` workflow 的 run。
- [x] 缺 run 时非零退出。
- [x] 多个同条件 run 时非零退出，不任选其一。
- [x] 只有一个完全匹配的 run 时返回其正整数 run ID，不按创建时间从多结果中任选。

**Verification:**

- [x] `scripts/deploy/check-ci-green.sh --self-test selection` 退出码 0，覆盖 SHA、main、push、workflow、缺失、多结果与唯一 ID fixture。
- [x] `bash -n scripts/deploy/check-ci-green.sh` 通过，API endpoint、GET 方法与过滤参数快照符合 PRD-69。

**Full-suite trigger:** T-2：CI run 选择。

**Dependencies:** PRD-87、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-ci-green.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确 CI run 的输入、过滤与唯一选择；不判定 run 是否成功。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败不 dispatch、不登记变量。

**Security and privacy:** 只使用 DEP-PRD-04 只读查询，不输出 token 或私有地址。

**Performance budget:** 查询有界且只读精确过滤结果，不扫描无界历史。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=CI run 选择; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=PRD-87,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-87; release=independent; split-from=PRD-69; exception=N/A`

### Task PRD-78: CI 成功判定

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 对已选择的 CI run 重新核对身份字段与完成状态，只有精确提交的 main push CI 为 completed/success 才允许发布；`ORION_CI_GREEN_SHA` 由 PRD-83 登记并用独立 pin checker 验证。

**Out of scope:** run 查询与唯一选择由 PRD-71 承接；工具 pin 断言与登记由 PRD-83 承接；resolver 由 PRD-72/73/76/77 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 8 個 verdict fixtures 全數通過，僅 `completed/success` 成功；queued、in_progress、completed/failure、completed/cancelled 及 SHA/main/push 錯配均非零拒絕 | `scripts/deploy/check-ci-green.sh --self-test verdict` |
| 完整 `--self-test` 同時執行 16 個 selection 與 8 個 verdict fixtures，24 個場景無遺漏；實際命令只查詢一次，對唯一 run 的同一 object 重驗身份與完成狀態，僅綠燈回傳 run ID | `scripts/deploy/check-ci-green.sh --self-test`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p78-int-20261102t154810z` |
| 實作提交 `1d2d91e68c9e88213d8bd90c683a6d1290b1a0af` 的遠端 orion2 CI 為 completed/success | [CI run 41477206971](https://github.com/gitmono-dev/orion2/actions/runs/41477206971) |

**Acceptance criteria:**

- [x] `completed/success` 返回成功。
- [x] queued 非零退出。
- [x] in_progress 非零退出。
- [x] `completed/failure` 非零退出。
- [x] `completed/cancelled` 非零退出。
- [x] 响应 head SHA 与请求不一致时非零退出。
- [x] 响应分支不是 main 时非零退出。
- [x] 响应事件不是 push 时非零退出。

**Verification:**

- [x] `scripts/deploy/check-ci-green.sh --self-test verdict` 退出码 0，覆盖成功、四种非成功状态及 SHA/分支/事件错配。
- [x] `scripts/deploy/check-ci-green.sh --self-test` 退出码 0，同时运行 selection 与 verdict，断言没有 fixture 被跳过。

**Full-suite trigger:** T-2：CI 成功判定。

**Dependencies:** PRD-71、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-ci-green.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确只接受 completed/success，不把排队或运行中当作绿灯。

**Rollback mode:** revert

**Migration and rollback:** N/A：非成功状态不发布、不切换。

**Security and privacy:** 不重试权限失败，不扩大 token 权限，不输出凭证。

**Performance budget:** 状态判定有界，确定失败不等待；超时由调用方限制。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=CI 成功判定; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=PRD-71,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-71; release=independent; split-from=PRD-69; exception=N/A`

### Task PRD-83: 发布工具 pin 断言与登记

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在完整 CI verdict 后交付独立 `check-release-pins.sh`，以 `--assert-gh-as`、`--assert-ci-green` 和授权 `--authorized` 模式验证 gh-as 与 check-ci-green 的固定 blob，登记并回读 `ORION_GH_AS_SHA` 与 `ORION_CI_GREEN_SHA`。离线 fixture 不需要凭证，Environment 只在授权步骤读取。

**Out of scope:** 三角色凭证与连续读取由 PRD-70/84 承接；CI 选择与 verdict 由 PRD-71/78 承接；独立信任根与授权入口由 PRD-86 承接；resolver 由后续卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 10 個離線 pin fixtures 與完整全量驗證通過，涵蓋兩類 blob 正例、缺值、磁碟內容錯配與非 40 位負例，未讀取 Environment 或 token | `scripts/deploy/check-release-pins.sh --offline-fixtures`；RUN_ID `p83-int-20261102t165454z`；2026-11-03 收口重跑同為 10/10 |
| 實作提交 `82095de5aa50086fcf2f04d1b19858eaaa37a457` 的遠端 orion2 CI 為 completed/success | [CI run 41488143340](https://github.com/gitmono-dev/orion2/actions/runs/41488143340)；正式登記前與 2026-11-03 收口均重新確認 |
| 外部錨定 `/opt/orion2-tools/bootstrap` 的兩次獨立完整校驗、CI 守門、production 登記與 read 角色回讀均通過；`ORION_GH_AS_SHA` 與 `ORION_CI_GREEN_SHA` 均為 `82095de5aa50086fcf2f04d1b19858eaaa37a457` | 2026-11-03 08:19:55 UTC 與 08:20:00 UTC 的 Environment 登記時間；`--assert-gh-as`、`--assert-ci-green` 及 08:28:28 UTC 的固定 root `--authorized` 唯讀驗收通過；08:30:57 UTC 再次回讀並核對三個固定工具磁碟 SHA-256 |

**Acceptance criteria:**

- [x] `--assert-gh-as` 验证 gh-as 实际 blob 与登记的 `ORION_GH_AS_SHA` 一致。
- [x] `--assert-ci-green` 验证 check-ci-green 实际 blob 与登记的 `ORION_CI_GREEN_SHA` 一致。
- [x] 缺少 `ORION_GH_AS_SHA` 时，在发布或写入前 fail-closed。
- [x] 缺少 `ORION_CI_GREEN_SHA` 时，在发布或写入前 fail-closed。
- [x] gh-as 实际 blob 与已登记 pin 不一致时拒绝，不允许以当前 HEAD 自行替代。
- [x] check-ci-green 实际 blob 与已登记 pin 不一致时拒绝，不允许以当前 HEAD 自行替代。
- [x] `ORION_GH_AS_SHA` 非完整 40 位十六进制时被拒绝。
- [x] `ORION_CI_GREEN_SHA` 非完整 40 位十六进制时被拒绝。

**Verification:**

- [x] `scripts/deploy/check-release-pins.sh --offline-fixtures` 退出码 0，覆盖两类 blob 正例、缺值、错配和非 40 位负例，不需要 Environment 或 token。
- [x] 在本卡精确提交的独立 `BOOTSTRAP_TOOL_ROOT`，以 out-of-band `ORION_BOOTSTRAP_TOOL_SHA` 执行 `bash -euo pipefail -c 'test -n "${BOOTSTRAP_TOOL_ROOT}" && test -n "${ORION_BOOTSTRAP_TOOL_SHA}" && export BOOTSTRAP_TOOL_ROOT ORION_BOOTSTRAP_TOOL_SHA && check_root() { q="$1"; while :; do test "${q:0:1}" = "/" && test -d "${q}" && ! test -L "${q}" && test "$(stat -c "%u" "${q}")" -eq 0 && test -z "$(find "${q}" -maxdepth 0 -perm /022)" || return 1; if test "${q}" = "/"; then return 0; fi; q="$(dirname "${q}")"; done; }; check_root "${BOOTSTRAP_TOOL_ROOT}" && test -z "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra status --short)" && ! (cd "${BOOTSTRAP_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && GH_AS_SHA="$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra rev-parse HEAD)" && test "${GH_AS_SHA}" = "${ORION_BOOTSTRAP_TOOL_SHA}" && export GH_AS_SHA && EXPECTED_PIN_CHECKER_BLOB="$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_BOOTSTRAP_TOOL_SHA}" scripts/deploy/check-release-pins.sh)" && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/check-release-pins.sh)" = "${EXPECTED_PIN_CHECKER_BLOB}" && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_PIN_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${BOOTSTRAP_TOOL_ROOT}/scripts/deploy/check-release-pins.sh" | cut -d\  -f1)" && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/check-ci-green.sh "${GH_AS_SHA}") && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/gh-as.sh variable -- variable set ORION_GH_AS_SHA --env production --body "${GH_AS_SHA}") && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/gh-as.sh read -- variable get ORION_GH_AS_SHA --env production)" = "${GH_AS_SHA}" && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/check-release-pins.sh --assert-gh-as)'`；缺值、任一祖先权限、checkout 或 checker blob 不符均在 GH 前停止。
- [x] 在同一外部锚定 root 独立重验后执行 `bash -euo pipefail -c 'test -n "${BOOTSTRAP_TOOL_ROOT}" && test -n "${ORION_BOOTSTRAP_TOOL_SHA}" && export BOOTSTRAP_TOOL_ROOT ORION_BOOTSTRAP_TOOL_SHA && check_root() { q="$1"; while :; do test "${q:0:1}" = "/" && test -d "${q}" && ! test -L "${q}" && test "$(stat -c "%u" "${q}")" -eq 0 && test -z "$(find "${q}" -maxdepth 0 -perm /022)" || return 1; if test "${q}" = "/"; then return 0; fi; q="$(dirname "${q}")"; done; }; check_root "${BOOTSTRAP_TOOL_ROOT}" && test -z "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra status --short)" && ! (cd "${BOOTSTRAP_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && CI_GREEN_SHA="$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra rev-parse HEAD)" && test "${CI_GREEN_SHA}" = "${ORION_BOOTSTRAP_TOOL_SHA}" && export CI_GREEN_SHA && EXPECTED_PIN_CHECKER_BLOB="$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_BOOTSTRAP_TOOL_SHA}" scripts/deploy/check-release-pins.sh)" && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/check-release-pins.sh)" = "${EXPECTED_PIN_CHECKER_BLOB}" && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_PIN_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${BOOTSTRAP_TOOL_ROOT}/scripts/deploy/check-release-pins.sh" | cut -d\  -f1)" && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/check-ci-green.sh "${CI_GREEN_SHA}") && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/gh-as.sh variable -- variable set ORION_CI_GREEN_SHA --env production --body "${CI_GREEN_SHA}") && test "$(cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/gh-as.sh read -- variable get ORION_CI_GREEN_SHA --env production)" = "${CI_GREEN_SHA}" && (cd "${BOOTSTRAP_TOOL_ROOT}" && scripts/deploy/check-release-pins.sh --assert-ci-green)'`，两次登记都独立完成完整校验，任一 out-of-band 输入缺失均 blocked。

**Full-suite trigger:** T-2：发布工具 pin 断言与登记。

**Dependencies:** PRD-78、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-release-pins.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确 pin 正例、缺值/错配/格式负例、离线 fixture 与授权 Environment 边界；不再调用未实现的 assert 模式。

**Rollback mode:** revert

**Migration and rollback:** N/A：pin 不匹配不发布、不登记、不切换；修复后重新测试、推送并登记。

**Security and privacy:** Environment 只保存非秘密 SHA，token 仅由对应角色 fd 提供，离线 fixture 不读取凭证。

**Performance budget:** 只做有界 Libra/blob 与登记值比对，不扫描无界历史。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=发布工具 pin 断言与登记; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=PRD-78,DEP-02,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-78; release=independent; split-from=PRD-78; exception=N/A`

### Task PRD-72: 镜像 run 选择

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 交付 `resolve-image-release.sh` 的 dispatch 后唯一 run 选择，只匹配 candidate、release head 与镜像发布标题，不支持 installed-record 模式。

**Out of scope:** CI 守门由 PRD-71/78 承接；run 状态由 PRD-76 承接；镜像发布由 PRD-12 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 164 個離線 image selection fixtures 全數通過，八類驗收各有案例：空 run 集合 3、多重匹配 4、標題 7、run ID 15、逾時 4、事件 3、candidate 9、release head 8；另 111 例涵蓋用法、繼承的 shell 狀態（含以 `bash <resolver>` 啟動的非特權模式，及特權模式下仍自環境帶入的變數）、呼叫者的 locale（5 例在 `en_US.UTF-8` 下執行，其中兩例另設 `LANGUAGE=de`，分別以 `LANG` 與 `LC_ALL` 設定 locale；checker 先確認本機該 locale 確會放寬方括號範圍、`LANGUAGE=de` 確使 `stat` 不以英文輸出檔案類型，以 `LC_ALL` 設定 locale 而 `LANG` 為 C 時亦然，否則失敗）、角色描述符、暫存目錄、清單形狀、run 狀態、呼叫失敗與懸置、訊號及清理失敗，全部 164 例中 30 例為正向。每例比對結束碼，逐位元組比對標準輸出、標準錯誤、呼叫軌跡與 gh 呼叫，並斷言私有目錄已刪除（刻意令刪除失敗的用例則斷言已嘗試刪除）、暫存、工作與家目錄無殘留、假 token 描述符的讀取位置未移動，且輸出不含假 token 內容 | `scripts/deploy/check-release-resolvers.sh --image-selection` 輸出 `image selection fixtures ok: 164 (empty=3 multiple=4 title=7 run-id=15 timeout=4 event=3 candidate=9 head=8 extra=111; positive=30)`；以替身 gh、timeout、sleep、rm 與假 token 執行真實 resolver、gh-as.sh 與 pread-token.py，不接觸 GitHub，也不讀取真實憑證 |
| `resolve-image-release.sh` 只有 `--wait-created` 模式，不提供 installed-record 模式，並須給出 `--candidate`、`--release-head` 與 `--environment production`。它先以 read 角色讀取 production Environment 的 `ORION_CANDIDATE_SHA`，該值須等於 `--candidate`；再以至多 24 次、間隔 5 秒的 `run list` 等待。每份清單須為 20 行、每行 9 個 tab 分隔欄位且 run ID 不重複；只選擇標題精確等於 `orion2 image release candidate=<candidate> head=<release head>`、workflow 為 `orion2 image release`、分支為 `main`、事件為 `workflow_dispatch` 且尚未完成的唯一 run，其 ID 須為至多 19 位的正整數。每次 gh-as 呼叫受 `timeout --signal=TERM --kill-after=5s 30s` 限制，私有暫存目錄於結束時刪除；成功時標準輸出只有該 ID，拒絕時結束碼為 2，標準錯誤只有一行原因（`BASH_COMPAT` 超出範圍時 bash 會在第一行之前先輸出警告）；唯一匹配在首次出現時已完成者，即使出自本次派發也以 `completed` 拒絕。各項檢查及其順序不受呼叫者的 locale 影響：樣式逐一列出字元而不用範圍，`awk`、gh-as.sh 與讀取描述符檔案類型的 `stat` 以 `LC_ALL=C` 執行；單獨執行的 gh-as.sh 尚未設定 `LC_ALL=C`，仍隨呼叫者的 locale。直譯器行 `#!/usr/bin/env -S bash -p` 以特權模式啟動呼叫者 `PATH` 上的第一個 bash，使其不匯入繼承的函式，也不套用繼承的 `SHELLOPTS`、`BASHOPTS` 與 `BASH_ENV`；`shell` 拒絕的條件包括未處於特權模式（例如以 `bash <resolver>` 啟動）、環境帶有匯出函式（gh-as.sh 仍會匯入）、特權模式下 bash 仍自環境取用的 `FUNCNEST`、`TMOUT`、`BASH_COMPAT` 與 `POSIXLY_CORRECT`、繼承時不生效但經 shell 重新賦值即生效的 `EXECIGNORE`，以及環境中的 `BASH_SOURCE`（resolver 藉以尋找 gh-as.sh，gh-as.sh 藉以尋找 pread-token.py）。這些檢查只攔截呼叫者環境中遺留的狀態，並非沙箱，例如 `LD_*` 在第一行之前已作用於 env 與 bash。未處於特權模式時，bash 在第一行之前已匯入並套用繼承的內容，匯入的函式可取代任何內建命令，包括拒絕所用的 `printf` 與 `exit`，故此拒絕只是回報而非防護，防護只來自直譯器行 | `scripts/deploy/resolve-image-release.sh`；`docs/operations/release.md` 的 Image run selection 一節；checker 對直譯器行的靜態檢查、not-privileged 用例、各 shell 用例與 5 個 locale 用例 |
| 70 個針對性變異均被拒絕，且各在具名用例或直譯器行靜態檢查失敗，涵蓋直譯器行與特權模式檢查、匯出函式與 `BASH_SOURCE` 的環境掃描、shell 與環境守門（`FUNCNEST`、`TMOUT`、`EXECIGNORE`、`BASH_COMPAT` 與 `POSIXLY_CORRECT` 各有一個變異）、用法與結束碼、角色描述符、SHA 與描述符樣式改回範圍寫法、移除讀取檔案類型的 `stat` 與 gh-as.sh 呼叫的 `LC_ALL=C` 前綴或將其改為 `LANG=C`、暫存目錄、呼叫逾時與標準錯誤丟棄、等待與訊號、candidate 比對及清單選擇規則（含只要求標題以預期文字開頭、或預期文字以標題開頭的兩種變異）；兩次未變異的對照與變異並行執行，均輸出 164 例通過。讀取描述符須指向呼叫者所有的檔案；此項未構造用例（需他人所有的檔案或替身 stat），也無單獨的變異 | 倉庫外的變異腳本以 8 路並行執行，輸出 `mutants: 70 survivors: [] controls_failed: []`，兩個標準錯誤變異、no-funcnest-guard 與 fd-pattern-ranges 的失敗用例由詳細模式重跑確認；判定為等價而未列入的變異見實施證據匯總 |
| 將 resolver、checker、gh-as.sh 與 pread-token.py 複製到倉庫外並移除全部寫入權限，從該唯讀副本執行 checker 仍輸出 164 例通過；執行前後副本的路徑、大小與修改時間不變，`TMPDIR` 下無殘留 | RUN_ID `p72-gate-20261107t161939z` 的唯讀副本步驟輸出 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0` |
| 現場 `gh run list` 的預設輸出為 20 行、每行 9 個 tab 分隔欄位，fixture 填充行的首行取自其首行原文；當時倉庫共 208 個 run，全為 `orion2 CI` 的 push，尚無鏡像發布 run，最長標題 70 個字元，均不含 CR、LF 或 tab | 2026-11-07 09:47 UTC 以本機 gh 登入唯讀查詢；未使用 token 檔或 Environment |
| resolver、checker、gh-as.sh、check-release-pins.sh 與 run-integration.sh 逐一 `bash -n` 通過；Verification 第 2 項原文的雙檔案命令也退出 0，但 bash 只解析第一個檔案，其後的檔名成為位置參數。兩個新腳本均沒有宣告關鍵字與命令替換同行的賦值；resolver 不含 export 敘述，只以命令前綴賦值把變數傳給單一子行程，checker 只在開頭以 `export LC_ALL=C` 匯出一個常數 | RUN_ID `p72-gate-20261107t161939z` 的 `bash -n` 與原文命令步驟；`check-release-resolvers.sh` 的靜態檢查及其自測 |
| 最終本地門禁 23 步全部退出 0：上列 `bash -n` 與原文命令、image selection 與唯讀副本、CI 選擇自測、ignore 同步、workflow 驗證、pin offline fixtures 10、command contract 38、legacy rotation 94、fmt、Clippy、workspace build 與 test（136 通過、0 失敗、229 忽略）、blackbox 兩步各 6 通過、完整整合（27 次測試二進位執行共 233 通過、0 失敗、0 忽略）、證據收集與檢查 | RUN_ID `p72-gate-20261107t161939z`；`evidence ok`；門禁後於會話中讀取的 `case_counts.json` 為 33 組共 284 通過、0 失敗、0 忽略，該證據目錄其後已刪除 |
| 已釘選的 gh-as.sh 尚不適用於 PRD-12：它只接受 `workflow dispatch`，而 gh 2.103.3 與 PRD-12 的命令使用 `workflow run`；它要求 `run download` 帶 `--name`，PRD-12 的命令未帶；另一角色的描述符變數非空時它拒絕呼叫。本卡未修改 gh-as.sh | `gh workflow --help`（gh 2.103.3）只列 `run`；gh-as.sh 第 24–42、71–75、101–103 與 149–151 行；PRD-83 登記的 `ORION_GH_AS_SHA`（`82095de`）、PRD-93 輪換後的 `ORION_PIN_TOOL_SHA`（`7391d5f`）兩個提交及 HEAD 中的 gh-as.sh 均為 blob `982d443a2073516f6496ed645228a44788a22bfc` |
| 實作提交 `c9a705b5b9810b2dbc80a93de0d4b0f63c5915bd` 的精確 main push CI 為 completed/success：該 SHA 唯一的 `orion2 CI` push run、唯一的 `pt01` job 及全部 21 個步驟均成功。CI 尚不執行 `check-release-resolvers.sh`，上列 fixture、變異與門禁的事實均來自本地執行 | [CI run 42394027641](https://github.com/gitmono-dev/orion2/actions/runs/42394027641) |

**Acceptance criteria:**

- [x] 空 run 集合 fail-closed。
- [x] 多个匹配 run fail-closed。
- [x] `displayTitle` 的 candidate/head 与输入不符时 fail-closed。
- [x] 非正整数 run ID fail-closed。
- [x] 等待唯一 run 超时 fail-closed。
- [x] 非 `workflow_dispatch` run 不被选择。
- [x] candidate SHA 不等于 Environment 的 `ORION_CANDIDATE_SHA` 时不被选择。
- [x] release head 不等于命令参数 `--release-head` 提供的完整 SHA 时不被选择。

**Verification:**

- [x] `scripts/deploy/check-release-resolvers.sh --image-selection` 退出码 0，逐项覆盖八类选择结果且 fixture 数非零。当前输出以 `image selection fixtures ok: 164` 开头，八类依次为 3、4、7、15、4、3、9、8 例，另有 111 例不计入八类。
- [x] `bash -n scripts/deploy/resolve-image-release.sh scripts/deploy/check-release-resolvers.sh` 通过，普通赋值接收结果后才 export，不在命令替换中同时 export。该命令原文只解析第一个文件，其后的文件名成为位置参数；两个文件另已逐个解析通过，均没有声明关键字与命令替换同行的赋值；resolver 不含 export 语句，checker 只在开头以 `export LC_ALL=C` 导出一个常量。

**Full-suite trigger:** T-2：镜像 run 选择。

**Dependencies:** PRD-93、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/resolve-image-release.sh`、`scripts/deploy/check-release-resolvers.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确镜像 resolver 只支持 candidate/release-head，不虚构 installed-record 模式。

**Rollback mode:** revert

**Migration and rollback:** N/A：选择失败不发布镜像。

**Security and privacy:** 仅通过 gh-as read 读取 Environment 和 run，不输出 token。

**Performance budget:** 有界轮询与临时响应，失败不等待完整 release 超时。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=镜像 run 选择; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=PRD-93,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-93; release=independent; split-from=PRD-12; exception=N/A`

### Task PRD-81: 镜像 wait-created 状态

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为镜像 resolver 的 `--wait-created` 分别验证 queued 与 in_progress 的有界等待，不把等待状态合并为一个成功结果。

**Out of scope:** 唯一选择由 PRD-72 承接；completed-success 与记录校验由 PRD-76 承接；operations 等待由 PRD-82 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `resolve-image-release.sh --wait-created` 只把標題、workflow、分支與事件均與 PRD-72 相同地精確符合的 run 當作匹配，再對唯一匹配依序檢查：已完成者不論結論均以 `completed` 拒絕；尚未完成卻帶有結論，或狀態不精確等於 gh 對未完成 run 所列的 `queued`、`in_progress`、`waiting`、`requested`、`pending` 之一（含空值、未知值，以及大小寫、空白或分隔符不同的寫法）者，以新原因 `status` 拒絕。只檢查唯一匹配的狀態與結論，不檢查其他 run 的。其餘情形自首次顯示該 run 的清單立即返回其 ID，不再讀取其後的清單，也不等待其完成；返回的 ID 只表示該 run 存在且列出時尚未完成，不是 completed/success 結果，結束碼 0 也不是成功判定。release.md 分別列出接受狀態的語義：queued 為已建立而未開始，仍可能等待 runner、失敗或被取消；in_progress 為已開始而未完成，仍可能失敗或被取消；`waiting`、`requested` 與 `pending` 以相同方式返回，job 等待 Environment 批准時 run 為 `waiting`（PRD-12 的 push job 即將如此）；GitHub 文件稱同一並發組中另有 workflow 進行時，排隊的 workflow 將處於 pending，但未說明 gh 屆時列出的狀態值。成功只在呼叫者監看該 run 至完成（PRD-12 以 `timeout 20m` 包裹 `run watch --exit-status`）、並由 PRD-76 的 `--completed-success` 返回相同 ID 之後才成立。release.md 的 Limits 另寫明：以 `status` 拒絕與 `completed` 相同，release 命令隨即停止並適用既有的重試規則；GitHub 日後新增的狀態在有卡修改本命令之前一律拒絕；重新執行的 run 保留原 ID，並再以未完成的狀態（如 `queued`、`in_progress` 或 `waiting`）列出，清單無從區分其與新的派發，故不得重新執行鏡像發布 run；拒絕不會停止已派發的 run，gh-as.sh 也沒有取消 run 的命令，而拒絕不指明任何 run，故標題含此 candidate 與 head、且建立於下一次針對它們的 release 命令開始之前的每個鏡像發布 run，都應拒絕其 `production` 批准，因為沒有呼叫者監看或驗證它們 | `scripts/deploy/resolve-image-release.sh` 的 `select_run` 與輪詢迴圈；`docs/operations/release.md` 的 Image run selection 一節 |
| 每種狀態的等待都有界，並以確定的逾時結束：至多 24 次 `run list`，其間 23 次 5 秒間隔，每次 gh-as 呼叫受 `timeout --signal=TERM --kill-after=5s 30s` 限制；連同先讀取 `ORION_CANDIDATE_SHA` 的一次，至多 25 次呼叫，最壞約 990 秒。五種接受狀態共用此上限，run 自首次顯示它的清單返回，任何狀態都不延長等待。queued 與 in_progress 各以 fixture 獨立證明：在第 24 次清單首次出現者被返回，只在第 25 次清單出現者以 `timeout` 拒絕，拒絕前恰讀取 24 次清單、等待 23 次；`waiting`、`requested` 與 `pending` 亦各以 fixture 證明：在第 24 次清單首次出現者被返回，五個同狀態而各只在一欄不同的 run 單獨經過 24 次清單、23 次等待後以 `timeout` 而非 `empty` 拒絕，即使第 25 次清單會顯示該匹配 | resolver 第 61–63、111 與 261–266 行；`--image-wait` 的 queued-at-24th、queued-at-25th、in_progress-at-24th、in_progress-at-25th、waiting-at-24th、waiting-at-25th、requested-at-24th、requested-at-25th、pending-at-24th 與 pending-at-25th 用例 |
| 53 個離線 image wait fixtures 全數通過，分三組計數：queued 與 in_progress 各 6 例、正向各 3 例，其他狀態 41 例、正向 11 例。queued 與 in_progress 兩組各就該狀態證明：run 在數份未顯示它的清單之後首次出現即被返回，與五個同狀態、各只在 candidate、head、分支、事件或 workflow 一欄不同的 run 並列時亦然，且不讀取其後的清單，即使下一份清單顯示該 run 已 completed/success 或不再顯示它；在第 24 次清單首次出現者被返回，只在第 25 次出現者不被返回（`timeout`）；首次顯示為 completed/success（`completed`）或處於該狀態卻帶有結論（`status`）者被拒絕，即使下一份清單會返回它。其他狀態組就 `waiting`、`requested` 與 `pending` 各證明：匹配在一份未顯示它的清單之後首次出現即被返回，與五個同狀態、各只在 candidate、head、分支、事件或 workflow 一欄不同的 run 並列時亦然，在第 24 次清單首次出現時亦被返回；這五個 run 單獨經過 24 次清單、23 次等待後以 `timeout` 而非 `empty` 拒絕，即使第 25 次清單會顯示該匹配；處於該狀態卻帶有結論者以 `status` 拒絕，即使下一份清單會返回它。帶結論的例按狀態各用不同的結論：queued 為 `success`、in_progress 為 `failure`、`waiting` 為 `cancelled`、`requested` 為 `skipped`、`pending` 為 `timed_out`。該組另證明：`queued` 匹配與兩個不同的 `action_required` run 並列時亦被返回；gh 由新到舊列出 run，較舊的鏡像發布 run 列於匹配之後時不改變判定：其後的 run 已 completed/success 時 `queued` 匹配仍被返回，其後的 run 為 queued 時帶結論 `failure` 的 in_progress 匹配仍以 `status` 拒絕；狀態為空、未知或寫法不同（`action_required`；五種狀態與 `completed` 各自首字母大寫、前帶空白或後帶空白；`in-progress`），或狀態為 `success` 而結論為 `completed` 者以 `status` 拒絕，狀態恰為 `completed` 而無結論者以 `completed` 拒絕，即使下一份清單會返回它。每例執行前 checker 先核對該例的清單：須在第 2 次或更晚的清單作出判定，此前沒有清單顯示該匹配，判定所在與下一份清單中該例自己的 run 恰為所列（把每份清單補足至 20 個的填充 run 不予比對），返回的匹配屬於該組的狀態（其他狀態組為五種之一），且下一份清單會返回被拒絕的匹配、不會返回已返回的匹配；三組的例數與正向數須恰為 6 與 3、6 與 3、41 與 11，否則失敗。每例與 PRD-72 相同地比對結束碼，逐位元組比對標準輸出、標準錯誤、呼叫軌跡（含每次等待）與 gh 呼叫，並斷言私有目錄已刪除、暫存、工作與家目錄無殘留、假 token 描述符的讀取位置未移動，且輸出不含假 token 內容 | `scripts/deploy/check-release-resolvers.sh --image-wait` 輸出 `image wait fixtures ok: 53 (queued=6 in_progress=6 other=41; positive=17: queued=3 in_progress=3 other=11)`；以替身 gh、timeout、sleep、rm 與假 token 執行真實 resolver、gh-as.sh 與 pread-token.py，等待只記錄而不實際經過，不接觸 GitHub，也不讀取真實憑證 |
| `--image-selection` 仍輸出 164 例通過，各類計數與正向數均與 PRD-72 相同。其用例未變，只改寫狀態用例的註解：唯一匹配已完成而結論為 success、failure 或 cancelled 者以 `completed` 拒絕，處於 gh 對未完成 run 所列五種狀態之一者在第一份清單即返回，其他狀態由 `--image-wait` 涵蓋。兩種模式共用同一設定（`image_fixtures`）、替身與 `run_case`，用例目錄在一次執行中跨組連續編號，共用設定在用例之後關閉假 token 描述符；locale 探測與 locale 用例只在 `--image-selection` 執行 | RUN_ID `p81-gate-20261107t233746z` 的 image selection 步驟輸出 `image selection fixtures ok: 164 (empty=3 multiple=4 title=7 run-id=15 timeout=4 event=3 candidate=9 head=8 extra=111; positive=30)` |
| 154 個針對性變異均被拒絕：PRD-72 的 70 個變異的原文在新 resolver 中各恰出現一次而無須改寫；84 個 PRD-81 變異涵蓋把 queued 或 in_progress 當作繼續等待或已完成、只返回已完成者或等待至完成、自允許清單逐一刪去五種狀態之一、移除結論檢查或結論欄位、以結論欄位為狀態、移除允許清單、允許清單失去開頭或結尾錨定或分組、忽略大小寫或分隔符、把 `status` 檢查移到 `completed` 之前、只拒絕帶結論的已完成者、把 `status` 改以 `malformed` 拒絕或改為繼續等待、對每行或每個鏡像發布 run 檢查狀態、返回前再讀取一次清單或再等待並確認一次、返回後不退出、輪詢上限的比較改為大於、只對 queued 與 in_progress 檢查結論、只拒絕結論 `success` 或只拒絕 `success` 以外的結論、對 `waiting`、`requested` 與 `pending` 不錨定允許清單，以及只對五種接受狀態之一的 run 放寬標題、分支、事件或 workflow、不計入鏡像發布 run 或不檢查結論（每種狀態 6 個），或只對其中一種狀態忽略大小寫、失去開頭錨定或失去結尾錨定（每種狀態 3 個）、取清單中最後一個鏡像發布 run 而非匹配者的狀態與結論，以及對 `completed` 的比較忽略大小寫、不錨定、只失去開頭錨定或只失去結尾錨定（4 個），84 個均在 `--image-wait` 失敗。只執行 `--image-selection` 時其中 61 個存活：允許清單與結論相關的 8 個、只拒絕帶結論的已完成者、`status` 改以 `malformed` 拒絕或改為繼續等待、對每行或每個鏡像發布 run 檢查狀態、in_progress 的標題、分支、事件與計數 4 個、waiting、requested 與 pending 的身份與計數各 5 個、五種狀態各一個不檢查結論者、只對 queued 與 in_progress 檢查結論者、只拒絕結論 `success` 與只拒絕 `success` 以外結論者、對 `waiting`、`requested` 與 `pending` 不錨定允許清單者、五種狀態各 3 個大小寫與錨定的變異、取最後一個鏡像發布 run 之狀態與結論者，以及 `completed` 的 4 個大小寫與錨定的變異，故 `--image-wait` 不能由 `--image-selection` 取代。兩次未變異的對照均通過兩種模式 | 倉庫外的變異腳本以 8 路並行執行，每個變異先執行 `--image-wait`、通過後才執行 `--image-selection`，輸出 `modes: --image-wait --image-selection mutants: 154 survivors: [] controls_failed: []`；只執行 `--image-selection` 的一輪以預期的結束碼 1 列出這 61 個存活者 |
| 將 resolver、checker、gh-as.sh 與 pread-token.py 複製到倉庫外並移除全部寫入權限，從該唯讀副本依序執行 `--image-wait` 與 `--image-selection`，分別輸出 53 例與 164 例通過；執行前後副本的路徑、大小與修改時間不變，`TMPDIR` 下無殘留 | RUN_ID `p81-gate-20261107t233746z` 的唯讀副本步驟輸出 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0` |
| resolver、checker、gh-as.sh、check-release-pins.sh 與 run-integration.sh 逐一 `bash -n` 通過；Verification 第 2 項原文的雙檔案命令也退出 0，但 bash 只解析第一個檔案，其後的檔名成為位置參數。兩個腳本仍沒有宣告關鍵字與命令替換同行的賦值，resolver 仍不含 export 敘述；本卡新增的程式碼不含 export，checker 仍只在開頭以 `export LC_ALL=C` 匯出一個常數 | RUN_ID `p81-gate-20261107t233746z` 的 `bash -n` 與原文命令步驟；`check-release-resolvers.sh` 的靜態檢查及其自測，兩種模式都先執行 |
| 最終本地門禁 25 步全部退出 0：上列 `bash -n`、Verification 第 1 項原文命令（53 例與 164 例）與第 2 項原文命令、image wait、image selection 與唯讀副本、CI 選擇自測、ignore 同步、workflow 驗證、pin offline fixtures 10、command contract 38、legacy rotation 94、fmt、Clippy、workspace build 與 test（136 通過、0 失敗、229 忽略）、blackbox 兩步各 6 通過、完整整合（27 次測試二進位執行共 233 通過、0 失敗、0 忽略）、證據收集與檢查 | RUN_ID `p81-gate-20261107t233746z`；`evidence ok`；門禁後於會話中讀取的 `case_counts.json` 為 33 組共 284 通過、0 失敗、0 忽略，該證據目錄其後已刪除 |
| 本卡未修改 gh-as.sh 與 pread-token.py。PRD-72 記錄的三項不相容仍在：gh-as.sh 只接受 `workflow dispatch`，而 gh 2.103.3 與 PRD-12 的命令使用 `workflow run`；它要求 `run download` 帶 `--name`；另一角色的描述符變數非空時它拒絕呼叫。PRD-12 派發前須先修改 gh-as.sh 並經授權輪換 pin。gh-as.sh 也沒有取消 run 的命令 | 工作區與 HEAD 中的 gh-as.sh 均為 blob `982d443a2073516f6496ed645228a44788a22bfc`，pread-token.py 均為 blob `be3a375f91e25d9ddc0f8cc73295f69c7a01f632`；gh-as.sh 第 101–130 行只接受 `workflow dispatch`、`variable set`、`variable get`、`run list`、`run watch`、`run download` 與 GET 的 `api` |
| 實作提交 `1d21214d54d40a00d0fa64f7977bded363c13773` 的精確 main push CI 為 completed/success：該 SHA 唯一的 `orion2 CI` push run、唯一的 `pt01` job 及全部 21 個步驟均成功。CI 尚不執行 `check-release-resolvers.sh`，上列 fixture、變異與門禁的事實均來自本地執行 | [CI run 42429377397](https://github.com/gitmono-dev/orion2/actions/runs/42429377397) |

**Acceptance criteria:**

- [x] queued fixture 在有界等待后出现唯一匹配 run，再核对其身份，不直接当作 completed/success。
- [x] in_progress fixture 在有界等待后出现唯一匹配 run，再核对其身份，不直接当作 completed/success。

**Verification:**

- [x] `scripts/deploy/check-release-resolvers.sh --image-wait && scripts/deploy/check-release-resolvers.sh --image-selection` 全部退出码 0，分别证明 queued 与 in_progress 两个等待场景并重验唯一选择。当前 `--image-wait` 输出以 `image wait fixtures ok: 53` 开头，queued、in_progress 与其他状态三组依次为 6、6、41 例，正向依次为 3、3、11 例；`--image-selection` 仍输出 164 例通过，各类计数与 PRD-72 相同。
- [x] `bash -n scripts/deploy/resolve-image-release.sh scripts/deploy/check-release-resolvers.sh` 通过，等待次数与 timeout 均有界。该命令原文只解析第一个文件，其后的文件名成为位置参数；两个文件另已逐个解析通过。等待至多 24 次清单、其间 23 次 5 秒间隔，每次 gh-as 调用受 `timeout --signal=TERM --kill-after=5s 30s` 限制，连同读取 `ORION_CANDIDATE_SHA` 至多 25 次调用，最坏约 990 秒。

**Full-suite trigger:** T-2：镜像 wait-created 状态。

**Dependencies:** PRD-72、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/resolve-image-release.sh`、`scripts/deploy/check-release-resolvers.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明分别列出 queued 与 in_progress 的等待语义，不合并为 completed-success。

**Rollback mode:** revert

**Migration and rollback:** N/A：等待失败或超时均不发布，不修改 run。

**Security and privacy:** 仅使用 DEP-PRD-04 只读查询，不输出 token 或私有地址。

**Performance budget:** 每种状态都有独立有界轮询和确定超时，不无限等待。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=镜像 wait-created 状态; recovery=revert; complete=yes; self-contained=yes; AC=2/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=PRD-72,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-72; release=independent; split-from=PRD-76; exception=N/A`

### Task PRD-76: 本地镜像构建状态与记录校验

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将原镜像 run 完成状态与 candidate/head 核验改为本地测试构建记录校验。读取 `orion2.image-run.v1` 记录，仅当本地 build 已 completed/success 且 candidate SHA、release/source head 与调用参数一致时返回 build ID。当前范围不访问 GitHub、远端 workflow、registry、Environment 或 production。

**Out of scope:** 本卡不生成 build record；本地记录由 PRD-11 承接。本卡不做远端 run 唯一选择、等待、发布或 operations installed-record。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地 record verifier | `scripts/deploy/resolve-image-record.py` 只接受精确 schema、completed/success、匹配的 candidate/head、合法 build ID；文件须 regular、非 symlink、当前用户拥有、mode `0400`、大小不超过 64 KiB，并在读取期间保持不变 |
| 专属离线 fixture | `python3 scripts/deploy/test-image-run-record.py`：23/23 通过，覆盖 success、状态/结论拒绝、malformed/mismatched SHA、build ID、重复/缺漏/额外字段、畸形 JSON、symlink、mode、类型、大小、读取期间变化及 CLI 拒绝；不读取凭证、不调用网络/外部命令 |
| 先前远端记录（仅历史，不作本卡设计或验收） | Actions run `42504305943` 留作历史事实；后续不查询或调用 GitHub Actions |
| 本地 workspace / integration 基线 | RUN_ID `prd-76-test-20261109060849-1577381`；`cargo test --workspace` 和 `scripts/ci/run-integration.sh` 退出码 0；证据检查通过，33 组共 284 passed、0 failed、0 ignored；测试资源已清理 |

**Acceptance criteria:**

- [x] 合法本地 `orion2.image-run.v1` completed/success 记录只在 candidate/head 完全匹配时返回 build ID。
- [x] 非 completed 状态（含 in_progress 与未知值）fail-closed。
- [x] 非 success conclusion fail-closed。
- [x] malformed SHA、candidate mismatch 与 release-head mismatch fail-closed。
- [x] JSON 缺字段、额外字段、重复 key、畸形编码或未知 schema fail-closed。
- [x] build ID 非法或含路径穿越片段时 fail-closed。
- [x] symlink、非 regular 文件、非当前用户所有、权限不是 `0400`、超限或读取期间变动均 fail-closed。
- [x] 参数重复、缺失、未知或模式不符时 fail-closed；stdout 仅返回 build ID，拒绝时不返回数据。

**Verification:**

- [x] `python3 -m py_compile scripts/deploy/resolve-image-record.py scripts/deploy/test-image-run-record.py` 退出码 0。
- [x] `python3 scripts/deploy/test-image-run-record.py` 退出码 0，23/23 用例通过；每例在独立临时目录生成本地 record 并通过子进程调用 resolver。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0；计划文本契约检查 37 项通过。
- [x] 本地全量门通过：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`；integration RUN_ID 的 33 组证据检查通过，284 passed、0 failed、0 ignored，测试资源清理完成。

**Full-suite trigger:** T-2：本地镜像构建状态与记录。

**Dependencies:** DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/resolve-image-record.py`、`scripts/deploy/test-image-run-record.py`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明定义本地 record schema、文件权限、状态、SHA 与 build ID；不改变公开 HTTP/WS/SSE 契约，也不引入 production Environment。

**Rollback mode:** revert

**Migration and rollback:** N/A：重验失败不下载或接受发布 artifact。

**Security and privacy:** 只读受限本地 record；拒绝 symlink、非 regular、owner/mode 不符与 TOCTOU 变化；不读取 secret、不展开 shell 内容、不启动外部命令。

**Performance budget:** record 最大 64 KiB；单次有界读取和 JSON parse；不轮询、不下载。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地镜像构建状态与记录; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=4/4; landing=1; prod-files=0; scope=S; deps=DEP-02; writeset=local-record; release=independent; split-from=PRD-12; exception=N/A`

### Task PRD-11: 本地离线构建与 image-run record

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为 Orion2 本地测试构建提供可重复的 `orion-server` 离线构建入口。只运行固定的 `cargo build --offline --locked --release -p orion-server`，对生成的 regular binary 流式计算 SHA-256，并原子写出 `orion2.image-run.v1` 只读 record，供 PRD-76 的本地 resolver 校验。candidate/release-head SHA 只是本地记录标签，不代表远端 CI、发布身份或 production provenance。

**Out of scope:** 不构建或发布 OCI 镜像，不访问 GitHub、Actions、registry、Environment 或 production，不改 workspace version，不打 tag，不推送远端；不打包 runner、scheduler、测试凭证或构建缓存。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-76 提供本地 `orion2.image-run.v1` verifier，PRD-95 加固其本地 root；本卡提供固定离线 producer | `scripts/deploy/build-local-image-record.py` 固定运行 offline/locked Cargo build，读取 `target/release/orion-server`，生成 digest-based build ID 与 mode `0400` record |
| producer 负例与 record 往返 fixture | `scripts/deploy/test-local-image-build-record.py`：7/7；`scripts/deploy/test-image-run-record.py`：39/39；覆盖构建失败、缺产物、SHA 拒绝、可写/symlink 目录、已有目标、临时文件清理和 resolver 成功解析 |
| 实际本地离线构建与 record | `cargo build --offline --locked --release -p orion-server` 由 producer 执行成功；record 的 build ID 为 `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`，resolver 成功返回同值。SHA 参数仅为本地标签 |
| 本地 integration aggregate | RUN_ID `prd-11-test-20261109t093456z`：33 组、284 passed、0 failed、0 ignored；`image-build-record-fixtures` 7/7，`image-record-fixtures` 39/39，证据检查通过，资源清理通过 |

**Acceptance criteria:**

- [x] 构建器从其脚本所在 checkout 执行固定 Cargo argv，不使用 shell，并带 `--offline --locked`；构建失败时不生成 record。
- [x] 只接受 40 位小写十六进制 candidate/release-head 标签；缺失、畸形或未知参数在调用 Cargo 前拒绝。
- [x] 构建产物必须是 `target/release/orion-server` regular file；缺失、symlink 或非 regular 产物均拒绝。
- [x] `build_id` 为产物字节的 `sha256-<64 lowercase hex>`；record 字段与 PRD-76 schema 完全一致。
- [x] record 通过同目录临时文件与 no-overwrite 原子发布，mode 为 `0400`；拒绝不可信/可写目录、既有目标和部分失败残留。
- [x] 离线 fixture 覆盖命令固定、record/resolver 往返、构建失败、产物缺失、SHA 拒绝与不覆盖既有文件；不访问网络或凭证。

**Verification:**

- [x] `python3 scripts/deploy/test-local-image-build-record.py`（7/7）和 `python3 scripts/deploy/test-image-run-record.py`（39/39）通过；producer 生成的 record 经 resolver 成功解析为其 binary digest build ID。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0，35 项通过；确认本卡只含本地离线命令，没有 GH/Actions/production 命令。
- [x] 本地 fmt、Clippy、workspace test、workspace test-build 与完整 `scripts/ci/run-integration.sh` 全部退出码 0；RUN_ID `prd-11-test-20261109t093456z` 的 evidence check 通过，33 组共 284 passed、0 failed、0 ignored，所有本卡 Compose/volume/network 与 RUN_ID 目录均清理。

**Full-suite trigger:** T-2：本地构建产物与 image-run record 生产路径。

**Dependencies:** PRD-76、PRD-95、PRD-101

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/build-local-image-record.py`、`scripts/deploy/test-local-image-build-record.py`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档说明本地离线构建、binary digest 和 record 权限；不改变 API 或远端发布配置。

**Rollback mode:** revert

**Migration and rollback:** N/A：无 schema 变更；revert 移除本地构建器和 record producer，不改动运行中服务。

**Security and privacy:** 构建固定使用 Cargo offline/locked；不读取凭证、不访问网络；record 使用 0400 且禁止覆盖，失败不留下可消费记录。

**Performance budget:** 只流式读取一次 release binary 计算 SHA-256；record 最大 64 KiB，不额外保留二进制副本。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地离线构建及 image-run record 生产; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=3; prod-files=0; scope=S; deps=PRD-76,PRD-95,PRD-101; writeset=序列化于 PRD-95; release=independent; split-from=原生产镜像卡; exception=N/A`

### Task PRD-12: 本地不可变 build bundle

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将原本地不可变 registry 发布改为可供 Mega2 本机构建流程消费的 content-addressed build bundle。只接受 PRD-11 生成且经 PRD-76 resolver 验证的 `orion2.image-run.v1` record；将 record 指向的 `target/release/orion-server` 以固定 USTAR 布局打包为 `orion-server-<build_id>.tar`，并附带 `orion2.build-bundle.v1` manifest、binary SHA-256/size、candidate SHA 与 source SHA。输出由本地显式指定的 artifact directory 接收；同一 build ID 不可覆盖，打包后必须由独立 verifier 重新打开并校验 archive、manifest 与 binary 字节。candidate/source SHA 仅为本地 record 关联标签，不构成 CI、签名 provenance 或 production attestation。

**Out of scope:** 不构建 OCI，不访问 GitHub/GitHub Actions、registry、Environment、production 或网络，不推送或打 tag，不修改 workspace version、Cargo 文件或运行时服务；不打包 runner、scheduler、测试凭证、构建缓存或 `.env.test`。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-11 本地构建及 image-run record producer 已完成 | `scripts/deploy/build-local-image-record.py`，PRD-11 当前卡与 2026-11-09 09:45:17 UTC 本地验收记录 |
| PRD-76 提供本地 record verifier | `scripts/deploy/resolve-image-record.py`；仅接受匹配 SHA 的 completed/success record 并返回 build ID |
| 当前无 OCI/registry/GitHub 发布设计需求 | 用户于 2026-11-09 澄清 Orion2 是 Mega2 构建系统且 GitHub Actions 不属于设计；计划执行边界见本文件“当前执行范围” |
| 本地 bundle 工具与负例 fixture | packager 只调用本地 PRD-76 resolver；verifier 对本地 USTAR header、member、manifest、digest、padding 与 file snapshot 做独立只读校验；18/18 离线 fixtures 通过 |
| PRD-11 实际 binary/record 往返 | build ID `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`；record 与 bundle 均为 mode `0400`，archive 28,170,240 bytes；独立 verifier read-back 相同 ID，两目录归档字节一致 |
| 本地完整验收 | RUN_ID `prd-12-test-20261109t102022z`：integration 33 组、284 passed、0 failed、0 ignored；`evidence ok` 与 `assert-cleaned` 通过；command-contract 33 项；workspace fmt/Clippy/test/test-build 全部退出 0 |

**Acceptance criteria:**

- [x] CLI 在解析所有 SHA 和目标路径、校验目标目录且拒绝已有 build ID bundle 后，才调用 PRD-76 resolver；不执行 shell、网络或外部服务。
- [x] 仅在 resolver 返回的 build ID 与输入 binary 字节 SHA-256 相等时打包；regular/non-symlink binary 在打包期间保持同一 inode、大小与时间元数据。
- [x] bundle 只含 `manifest.json` 与 `orion-server` 两个 regular USTAR member，路径、owner、mtime、mode 与顺序固定；manifest 精确记录 schema、build ID、binary digest/size、candidate SHA 与 source SHA。
- [x] 输出名必须等于 manifest build ID，archive 以 mode `0400` 原子 no-overwrite 发布；构建/校验失败不留下可消费目标或临时文件。
- [x] 独立 verifier 限定本地可信路径和有界文件大小，不抽取 archive；拒绝 symlink、非 regular、owner/mode 不符、重复/额外/错序 member、损坏 header、错误 manifest、身份不匹配、binary digest/size 错误与读取期间变化。
- [x] 独立 verifier 成功时 stdout 只返回 build ID；拒绝时退出非零且不向 stdout 输出身份数据。
- [x] 离线 fixture 覆盖有效往返与确定性、record/binary 不匹配、已有目标、SHA/路径无效、恶意/畸形 archive、symlink、权限、TOCTOU 与部分写入清理；不读凭证、不访问网络。
- [x] 本地 integration aggregate 调用本卡 fixture，fixture 失败会使 aggregate 失败。

**Verification:**

- [x] `python3 -m py_compile scripts/deploy/package-local-build-bundle.py scripts/deploy/verify-local-build-bundle.py scripts/deploy/test-local-build-bundle.py` 退出码 0。
- [x] `python3 scripts/deploy/test-local-build-bundle.py` 离线通过并报告全部 fixture 数；实际 PRD-11 record/binary 生成的 bundle 经独立 verifier 返回相同 build ID；两个独立输出目录生成的 USTAR 字节一致。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 通过，且 PRD-12 验收命令仅包含本地工具，不含 GitHub/Actions/registry/production 命令。
- [x] 本地 fmt、Clippy、workspace test、workspace test-build 与 `scripts/ci/run-integration.sh` 全部退出码 0；integration evidence 检查和 test-infra 资源清理通过，PRD-12 bundle 临时目录已清理。

**Full-suite trigger:** T-2：本地二进制 build bundle 打包及验证。

**Dependencies:** PRD-11、PRD-76

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/package-local-build-bundle.py`、`scripts/deploy/verify-local-build-bundle.py`、`scripts/deploy/test-local-build-bundle.py`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/release.md` 记录本地 bundle schema、调用命令、immutable no-overwrite 语义及验证限制；历史 GitHub release 章节继续明确标注不属于现行设计。无 API 或服务运行行为变化。

**Rollback mode:** revert

**Migration and rollback:** N/A：不迁移数据库或替换运行服务；回退仅移除本地打包/验证工具，既有 archive 保持为只读文件。

**Security and privacy:** manifest 只含本地 SHA 标签与 binary digest/size；拒绝不可信路径、符号链接、权限错误、额外 archive member 与内容变更；从不抽取不可信 archive，不读 secret。

**Performance budget:** 构建已由 PRD-11 完成；本卡至多流式读取 binary 两次（摘要与打包），verify 流式读一次，不将完整 binary 放入内存；record/manifest 上限 64 KiB。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 content-addressed build bundle; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=4/4; landing=3; prod-files=0; scope=S; deps=PRD-11,PRD-76; writeset=local-build-bundle; release=independent; split-from=原生产镜像卡; exception=N/A`

### Task PRD-13: 本地 build bundle 运行时冒烟

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将 PRD-12 的只读本地 build bundle 消费到 Orion2 隔离测试运行时。driver 先用 PRD-12 verifier 核实本地 candidate/source SHA 标签和 bundle 内容，再将唯一 `orion-server` 成员安全复制到私有临时目录，并以其绝对路径设置 `ORION_SERVER_BIN` 调用现有 `scripts/ci/run-integration.sh`。由该 runner 在 `RUN_ID` 隔离的测试 Postgres/RustFS 上运行 `production_bootstrap` 与 `production_healthcheck`，验证正式二进制启动、健康检查和退出；runner 负责 Compose 生命周期与证据清理。candidate/source SHA 只是本地 bundle 关联标签，不表示远端发布或 production provenance。

**Out of scope:** 不创建或启动生产 Compose、proxy、监控/告警、host 安装器或 OCI 镜像；不访问 GitHub/Actions、registry、production、任何远端服务或 Mega/Mega2 数据库；不修改 Rust 服务行为、测试 Compose 拓扑或依赖。历史生产部署材料不构成本卡验收。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-12 bundle verifier 可验证本地 bundle，但不提供执行期抽取/启动入口 | `scripts/deploy/verify-local-build-bundle.py`、`scripts/deploy/package-local-build-bundle.py` |
| 现有本地 integration runner 支持 RUN_ID 隔离 Compose、启动/停止正式二进制相关集成测试并收集证据 | `scripts/ci/run-integration.sh`、`scripts/test-infra/`、`crates/orion-server/tests/production_bootstrap.rs`、`production_healthcheck.rs` |
| 测试依赖仅绑定 loopback，`.env.test` 与 RustFS unsafe bypass 属测试拓扑 | `docker-compose.test.yml`、`scripts/test-infra/`；不得将其表述为生产部署 |

**Acceptance criteria:**

- [x] driver 在访问 bundle 前拒绝非绝对路径、畸形 SHA/RUN_ID、symlink 与不可信身份；必须先通过 PRD-12 独立 verifier。
- [x] 只复制已验证的唯一 `orion-server` regular member 到 mode `0500` 私有临时目录，复制时重新核对字节摘要和大小；拒绝额外/重复/链接成员、内容变化及非预期归档。
- [x] driver 先用现有 `assert-cleaned.sh` 拒绝仍占用的 RUN_ID，再使用 argv（不经 shell）仅调用仓库内 `scripts/ci/run-integration.sh`，并向其传递该 `RUN_ID` 与提取二进制 `ORION_SERVER_BIN`；不得调用远端命令或读取凭证。
- [x] 集成 runner 使用该 bundle 二进制执行 `production_bootstrap` 与 `production_healthcheck`，覆盖正式启动成功/失败不监听、ready、内置 health-check、SIGTERM 和退出后拒绝；现有 Postgres/RustFS 仅为隔离测试依赖。
- [x] 离线 fixture 覆盖参数拒绝、安全抽取往返、恶意/重复成员、摘要与大小不符、输入变化、测试 runner argv/environment、失败时临时目录清理，并接入本地 integration aggregate。
- [x] 运维文档说明本地 bundle runtime smoke 命令、RUN_ID 清理责任及其只证明隔离测试行为、不代表 production 发布或部署。

**Verification:**

- [x] `python3 -m py_compile scripts/deploy/run-local-build-bundle-smoke.py scripts/deploy/test-local-build-bundle-smoke.py` 与专属离线 fixture 通过，覆盖所有本卡确定性拒绝路径；fixture 35/35。
- [x] 由 PRD-11 本地 binary/record 与 PRD-12 packager 生成 bundle；driver 对其完整消费成功，`RUN_ID=prd-13-test-20261109t105832z` 的 integration 通过，候选 bundle 路径用于两项 production server target，evidence 检查与 `assert-cleaned.sh` 通过，提取目录与临时 bundle 清理。
- [x] PRD-13 fixture 由 `scripts/ci/run-integration.sh` 执行；整合运行报告 33 组、284 passed、0 failed、0 ignored，Compose/volume/network/证据及 RUN_ID 目录清理。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0，33 项通过；确认命令仅在本机/隔离测试环境运行且没有 GH/Actions/registry/production 外部门。
- [x] 本地 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 与 `libra diff --check` 通过；不访问远端。

**Full-suite trigger:** T-4、T-5：本卡接入 `scripts/ci/**`，且 plan 明确要求完整本地 integration 与 workspace 收口。

**Dependencies:** PRD-12、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/run-local-build-bundle-smoke.py`、`scripts/deploy/test-local-build-bundle-smoke.py`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/release.md` 增加本地 bundle runtime smoke 的命令、输入限制和测试环境边界；不改 API、Compose 拓扑或 production 配置。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅为短生命周期隔离测试执行器；回退移除 driver/fixture 与文档，不修改持久服务或 schema。

**Security and privacy:** 只运行 PRD-12 verifier 接受的本地 bundle；逐成员抽取到 mode `0700` 临时目录并以 `O_NOFOLLOW|O_EXCL` 建立 mode `0500` 二进制；不读取 secret、不调用 shell/远端或 production。

**Performance budget:** archive 与 binary 均按固定 chunk 流式验证/复制，禁止整文件载入内存；集成运行沿用 `run-integration.sh` 的既有 timeout 与资源预算。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 build bundle 运行时冒烟; recovery=revert; complete=yes; self-contained=yes; AC=6/6; VER=5/5; landing=4; prod-files=0; scope=M; deps=PRD-12,DEP-02; writeset=local-build-bundle-runtime-smoke; release=independent; split-from=原生产部署与集中CI接线卡; exception=N/A`

### Task PRD-32: 本地合成备份完成协议与保留

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用纯本地临时目录和合成 member bytes 验证 RUN_ID 隔离的备份 repository manifest、checksum、原子 `.complete` 发布、7 个 daily/4 个 weekly 完整备份保留、仍被有效备份引用的 key ID 集合，以及 `member bytes + 2 GiB` 容量阈值。该 fixture 不生成真实数据库 dump 或业务对象，不代表独立生产故障域。

**Out of scope:** 不访问真实/production storage、secret manager、Mega/mega2 数据或远端 repository；不生成真实数据库 dump、业务对象或加密密钥。来源读取隔离由 PRD-36 承接，备份正文生成与恢复由 PRD-14 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地合成 repository fixture 已实现并接入集成 aggregate；17/17 专属 fixture 与所有验收通过 | `scripts/test-infra/local_backup_repository.py`、`scripts/test-infra/test_local_backup_repository.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`；RUN_ID `prd-32-test-20261109t120813z` |

**Acceptance criteria:**

- [x] fixture 为每个合法 RUN_ID 创建独立 temporary repository root；拒绝 symlink root、非法 RUN_ID 与跨 RUN_ID 读取/删除。
- [x] manifest 使用固定 `orion2.backup-fixture.v1` schema，包含 RUN_ID、backup ID、cadence、UTC 时间、source watermark、schema version、key ID 与成员的精确名称/size/SHA-256 集合，拒绝缺字段、多字段、重复成员及错误类型。
- [x] 只有所有成员写入并回读 checksum 成功后才原子发布 `.complete`（manifest SHA-256）；已存在目标不覆盖，未完成临时目录不被识别为可恢复备份。
- [x] 完成记录读取时重新校验 marker、manifest、成员清单和全部成员 SHA-256；截断、篡改或多余成员均 fail closed。
- [x] retention 只保留最新 7 个 daily 与 4 个 weekly 完整记录；只删除当前 RUN_ID repository 自己的超额完整备份，不清理不完整临时目录或相邻 RUN_ID 数据。
- [x] 保留的 key ID 集合与所有剩余完整备份引用精确相等；对应备份过期删除后才允许移除不再引用的 key ID。
- [x] 容量判断按 synthetic member bytes 总量 + 2 GiB reserve；低于阈值拒绝且不生成完成记录，恰等于阈值允许继续。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_backup_repository.py` 运行专属离线 fixtures，覆盖 manifest 正反例、checksum、原子发布/中断、保留、key ID 与容量边界。
- [x] 全新 RUN_ID 下运行 `scripts/ci/run-integration.sh`；aggregate 必须实际执行本卡 fixture 并传播失败，`collect-evidence.sh`/`check-evidence.sh` 为 `evidence ok`，本卡 temporary roots 已自动清理。
- [x] `python3 -m py_compile scripts/test-infra/local_backup_repository.py scripts/test-infra/test_local_backup_repository.py`、`bash -n scripts/ci/run-integration.sh` 与 `libra diff --check` 退出码 0；确认只使用本地临时目录，无远端/production command。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 全部通过；ignored service suites 仍由本地 integration runner 执行。
- [x] `docs/operations/backup-restore.md` 中的相对链接均可解析，并明确 manifest fixture 不构成真实备份/独立故障域证据。

**Full-suite trigger:** T-5：备份 repository 与完成协议。

**Dependencies:** PRD-59

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_backup_repository.py`、`scripts/test-infra/test_local_backup_repository.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/backup-restore.md` 说明本地 fixture 的 manifest、`.complete`、保留与容量规则，并明确不代表生产 repository、凭证或恢复能力。

**Rollback mode:** revert

**Migration and rollback:** N/A：只在 `TemporaryDirectory` 内写入合成测试数据；fixture 在成功/失败时自动移除，不触及持久备份或业务 namespace。

**Security and privacy:** fixture 不使用凭证或真实 payload；只输出测试计数与固定失败标签，不记录成员正文或绝对临时路径。

**Performance budget:** hash 采用分块读；fixture payload 小且有界；容量阈值通过注入的字节数测试，不实际占用 2 GiB。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成备份完成协议与保留; recovery=revert; complete=yes; self-contained=yes; AC=7/7; VER=5/5; landing=1; prod-files=0; scope=S; deps=PRD-59; writeset=local-test-backup-repository; release=independent; split-from=PRD-14; exception=N/A`

### Task PRD-36: RUN_ID 本地来源身份权限

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在 RUN_ID 隔离的临时 PostgreSQL 与 RustFS 中创建两个互不共享的合成非管理员来源身份，验证 PostgreSQL 仅有连接、schema 使用和备份 fixture 表 SELECT 权限，RustFS 仅可读取并列出当前 RUN_ID 的测试前缀；实际拒绝写入、更新、DDL、PUT 和 DELETE。所有密码仅为临时随机测试值。

**Out of scope:** 不创建或读取生产来源身份，不调用 secret manager，不访问真实 DB、对象或 Mega/mega2 数据；不把这些身份、策略或凭据写入生产配置。备份 repository 协议由 PRD-32 承接，正文生成与恢复由 PRD-14 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| RUN_ID `prd-36-final2-20261109t1324z` 的最终 PostgreSQL/RustFS 权限 smoke、完整 integration 与显式临时文件清理已通过；DB privilege snapshot 精确匹配、INSERT/UPDATE/DDL 均 SQLSTATE 42501，RustFS GET/LIST policy read-back 相符且 PUT/DELETE AccessDenied | `scripts/test-infra/backup-identity-smoke.sh`；33 组、284 passed、0 failed、0 ignored；`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4；with-run 两次成功/一次注入失败后的清理与 A/B isolation 通过；`evidence ok`、`assert-cleaned.sh` 通过；Cargo fmt/Clippy/workspace test/test-build 全通过 |

**Acceptance criteria:**

- [x] PostgreSQL backup role 每个 RUN_ID 独立，login=true、superuser=false、非数据库/schema/table owner、无额外角色成员关系；身份不同于临时管理员。
- [x] PostgreSQL 有效权限快照只允许目标 test DB CONNECT、备份 schema USAGE 与指定合成表 SELECT；CREATE/TEMP 与所有其他表权限均拒绝。
- [x] 只读角色可读取合成源行；实际 INSERT、UPDATE 与 DDL 均以 SQLSTATE `42501` 拒绝。
- [x] RustFS backup user 只获准 `s3:GetObject` 于本 RUN_ID 前缀，以及带同一前缀条件的 bucket `s3:ListBucket`；策略 read-back 与所建策略精确相等。
- [x] RustFS backup user access key 独立于 RUN_ID RustFS admin/root；通过该身份的签名 GET 与 LIST 成功。
- [x] 使用有效的同一 RustFS backup identity，实际 PUT 与 DELETE 均收到 AccessDenied，已有合成对象仍可读取。
- [x] 两个身份 ID 与有效权限快照可核对，任何生成的密码/secret 不出现在输出、证据、仓库或测试 artifacts。
- [x] smoke 成功或失败后撤销本 RUN_ID 临时角色、策略、用户、对象、文件与权限改动；邻近 RUN_ID 与测试配置不变。

**Verification:**

- [x] `bash -n scripts/test-infra/backup-identity-smoke.sh scripts/ci/run-integration.sh` 与本地 plan command-contract 通过；零生产配置或 secret-manager 命令。
- [x] 全新 RUN_ID、`scripts/test-infra/setup.sh` 后运行 `scripts/test-infra/backup-identity-smoke.sh`；检查 2 个身份成功读、Postgres 三种 SQLSTATE `42501` 拒绝与 RustFS PUT/DELETE AccessDenied。
- [x] `scripts/ci/run-integration.sh` 实际执行身份 smoke；`collect-evidence.sh`/`check-evidence.sh` 成功，`assert-cleaned.sh` 确认 RUN_ID 资源清理；无凭据出现在日志。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 与 `cargo build --workspace --tests` 全部通过；ignored service suites 由本地 integration runner 覆盖。

**Full-suite trigger:** T-5：来源身份权限拒绝。

**Dependencies:** PRD-32、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/backup-identity-smoke.sh`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 更新 `docs/operations/backup-restore.md`，明确只读身份是 RUN_ID 本地测试 fixture，权限快照与拒绝语义不代表生产 credential 或 policy。

**Rollback mode:** compensating

**Migration and rollback:** 仅操作 RUN_ID 临时数据库、bucket 前缀和 test identity；trap 回收所有临时资源，最终 compose teardown 丢弃 RUN_ID 数据库和 RustFS volume。

**Security and privacy:** 只生成一次性随机本地测试密码；使用文件描述符/权限 0600 临时文件传递，不打印或持久化 secret；没有 production secret manager 或凭据。

**Performance budget:** 测试负载限定为少量合成行与对象；每个命令有界，复用现有 RUN_ID test-infra，不引入新的 compose project。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=RUN_ID 本地来源身份权限; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=4/8; landing=2; prod-files=0; scope=S; deps=PRD-32,DEP-02; writeset=local-test-source-identities; release=independent; split-from=PRD-32; exception=N/A`

### Task PRD-14: 本地合成加密备份与成功解冻

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 使用 PRD-60 的同 RUN_ID 一致性快照与 PRD-32 的本地 repository 协议，对微型合成 DB/object 正文做加密和认证封装；只在全部密文通过 manifest checksum、`.complete` 与解密回读后调用本地 freeze fixture 的成功解冻路径。1 GiB 仅作为逻辑负载计数，不生成大正文。

**Out of scope:** 不连接真实 DB/object 来源、不运行 `pg_dump`、不访问 production、Mega/Mega2 数据、secret manager、remote repository、GitHub/Actions 或 registry；不写 production service/deploy 配置。写入冻结由 PRD-60 承接；失败解冻由 PRD-61 承接；保留由 PRD-32 承接；调度由 PRD-28 承接；隔离恢复由 PRD-23 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-32 已提供 RUN_ID 隔离的原子备份目录、manifest、checksum 与 `.complete` 校验；PRD-60 已提供不可变 freeze snapshot | `scripts/test-infra/local_backup_repository.py`、`scripts/test-infra/local_backup_freeze.py` |
| AES-256-CTR/PBKDF2 密文、独立 HMAC-SHA256、key-file `0600`/argv 隔离、RUN_ID/member/key/tamper 拒绝、完整 manifest/readback 与成功解冻通过；marker/checksum/readback 失败保持冻结并删除部分结果 | `scripts/test-infra/local_encrypted_backup.py`、`scripts/test-infra/test_local_encrypted_backup.py`；7/7 fixture |
| 最终本地 integration 与 evidence 通过，资源清理完成 | RUN_ID `prd-14-final-20261109t1454z`；33 targets/284 passed/0 failed/0 ignored，bootstrap 42/42、healthcheck 1/1、staging worker 4/4；lifecycle 2 success/1 failure，A/B isolation、`evidence ok`、六个 RUN_ID `assert-cleaned.sh` 均通过 |
| fmt、Clippy、workspace tests 与 test-target build 通过 | `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`source .env.test && cargo test --workspace`、`cargo build --workspace --tests` 均退出 0；`bash -n`、33 项 command-contract、relative links、`libra diff --check` 通过 |

**Acceptance criteria:**

- [x] 仅接受同一 RUN_ID 的 PRD-60 冻结快照及小型合成 DB/object bytes；清单 watermark 与快照一致。
- [x] 每次测试生成随机临时密钥并以权限 `0600` 保存；密钥不进入 argv、日志、manifest 或 evidence，结束后清理。
- [x] 使用本机 OpenSSL 的 AES-256-CTR/PBKDF2 与独立 HMAC-SHA256 encrypt-then-MAC；MAC 绑定 RUN_ID、member 名、salt 和 ciphertext，错误密钥、RUN_ID/member 或篡改均拒绝。
- [x] repository 仅接收密文成员；PRD-32 manifest 精确记录 RUN_ID、source watermark、schema/key ID、member 名、密文 size 与 SHA-256。
- [x] `.complete` 在所有密文成员及 manifest 校验通过后最后原子发布，PRD-32 `list_complete_backups()` 能完整验证成员集合与 checksum。
- [x] 成功路径先解密回读并逐 member 比对原合成 bytes，再允许 PRD-60 freeze fixture 解冻；缺失 marker、checksum 或回读失败时保持冻结。
- [x] 1 GiB 只作为 logical payload bytes 验证预算，不分配或写入大型正文；临时密文、密钥与 RUN_ID 资源均清理。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_encrypted_backup.py` 通过，覆盖成功加密/认证回读、错误 RUN_ID/member/key、密文篡改、缺失/错误 `.complete`、解冻门、临时密钥权限与清理（7/7）。
- [x] PRD-32 与 PRD-60 focused fixture、`bash -n scripts/ci/run-integration.sh`、本地 plan command-contract（33 项）、文档链接与 `libra diff --check` 均通过；fixture 已加入本地 integration aggregate 且失败传播。
- [x] RUN_ID `prd-14-final-20261109t1454z` 下本地 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`、六个相关 RUN_ID 的 `assert-cleaned.sh` 通过；T-5 Cargo fmt、Clippy、`source .env.test && cargo test --workspace` 与 `cargo build --workspace --tests` 全通过，密钥与 Compose/volume/network 资源清理。

**Full-suite trigger:** T-5：正文加密备份与成功解冻。

**Dependencies:** PRD-32、PRD-60

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_encrypted_backup.py`、`scripts/test-infra/test_local_encrypted_backup.py`、`scripts/test-infra/local_backup_freeze.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `operations/backup-restore.md` 记录本地合成加密协议、测试密钥生命周期、完整回读前保持冻结，以及不适用于 production 的边界；不修改 Orion2/Mega2 服务配置/API。

**Rollback mode:** revert

**Migration and rollback:** 无持久 namespace；fixture 仅在本进程及 RUN_ID 临时目录工作，失败产物由 fixture 清理且不解冻；回退本卡写集即可。

**Security and privacy:** 使用随机 test-only key 与认证加密封装；临时 key 文件权限为 `0600`，绝不进入进程 argv、日志或证据；fixture 仅使用合成正文，不读取凭据或业务数据。

**Performance budget:** 遵守 PRD-60 的 1 GiB logical freeze budget <=15 分钟；只对微型合成正文做实际加解密，不生成大型文件，不据此宣称 production 吞吐。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成加密备份与成功解冻; recovery=revert; complete=yes; self-contained=yes; AC=7/7; VER=3/3; landing=1; prod-files=0; scope=M; deps=PRD-32,PRD-60; writeset=local-encrypted-backup-success; release=independent; split-from=原生产正文备份卡; exception=N/A`

### Task PRD-23: 隔离恢复与 RTO

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 仅在本机 RUN_ID 隔离 PostgreSQL 与 RustFS 测试服务验证本地恢复：生成一条跨 DB/object 的合成关系和 1 GiB 确定性测试正文，将 custom-format DB dump 与正文用 PRD-14 同类的临时加密密钥封装到 RUN_ID 临时备份集，再恢复到新的 RUN_ID 派生 DB 和 RustFS prefix。只在新目标上验证 schema、清单关系、字节数、SHA-256、水位和 attempt sequences，并测量包含清单/成员校验与回读的本地恢复耗时，目标 <=60 分钟。

**Out of scope:** 不消费 PRD-14 fixture 的独立备份产物或保留其短生命周期密钥；本卡在一次本地测试进程中创建并恢复独立 synthetic backup。不得接触 production、外部 DB/object、Mega/Mega2 数据、host/proxy、secret manager、registry、GitHub/Actions 或远端；不改变服务部署或运行 API。该 RTO 仅反映本机 Compose 测试服务，不代表生产 RTO。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-14 加密 fixture 有意将成员限制为最多 1 MiB、将随机密钥限于单次 fixture 生命周期；不能作为 1 GiB 恢复产物或跨进程 key source | `scripts/test-infra/local_encrypted_backup.py` |
| PRD-62 已证明 RUN_ID 测试 PostgreSQL 内真实 custom-format dump/restore、target 隔离与权限资源清理；本卡在同一隔离测试服务增加对象正文恢复与 RTO | `scripts/test-infra/restore-db-lifecycle-smoke.sh`、`docker-compose.test.yml` |
| RUN_ID `prd-23-integration-20261109t1730z` 完成实际 1 GiB 加密 bundle 恢复；六类无效 bundle 均在目标写入前拒绝，PostgreSQL/object 关系、回读 checksum、源数据不变及 cleanup 均通过；本地 RTO 35.484 秒 | `scripts/test-infra/restore-rto-smoke.py`、本地 integration（33 组、284 passed、0 failed、0 ignored）、`evidence ok` |

**Acceptance criteria:**

- [x] 所有 DB、对象和临时文件资源都从本次 RUN_ID 派生，并经 test service ownership 标签核对；发生名称冲突时不覆盖既有资源。
- [x] 恢复拒绝未知 `tool_version`、错误 `.complete` manifest digest、缺失/多余成员、成员 SHA-256 不符和 HMAC tag 不匹配；所有拒绝均发生于创建 target DB/object 前。
- [x] 本地完整备份含 custom-format PostgreSQL dump 与恰为 1 GiB 的加密合成对象正文；清单关联其 object key、size、SHA-256、source watermark、schema version 与 attempt sequences。
- [x] 恢复在全新 RUN_ID target DB 与独立 RustFS prefix 完成；target DB 关系值与清单逐项相等，target 对象实际回读的字节数和 SHA-256 与清单相等。
- [x] 源 DB 记录与源对象的字节数、SHA-256、watermark 和 attempt sequences 在恢复前后相同；target PostgreSQL 服务版本与 source 一致且 ready。
- [x] 从验证完整备份集开始计时，DB bootstrap/pg_restore、对象解密上传、read-back、关系核验的本地 RTO <=3600 秒。
- [x] 成功和注入失败路径均移除本卡的 source/target DB、RustFS objects、临时密钥、备份集和正文文件；不影响 RUN_ID 内其它 fixture 前缀。

**Verification:**

- [x] `export RUN_ID="prd-23-$(date -u +%Y%m%dt%H%M%Sz)" && export ORION_TEST_WITH_RUN_TIMEOUT=3600 && scripts/test-infra/with-run.sh python3 scripts/test-infra/restore-rto-smoke.py` 退出码 0；以 1 GiB 合成正文验证坏 tool version/marker/member/HMAC 在写入前拒绝、真实 `pg_restore` + RustFS 恢复、精确关系图、RTO 和 teardown。
- [x] `python3 -m py_compile scripts/test-infra/restore-rto-smoke.py`、`bash -n scripts/ci/run-integration.sh`、本地 33 项 plan command-contract、backup-restore 相对链接和 `libra diff --check` 通过；fixture 由现有本地 integration aggregate 执行。
- [x] T-4/T-5 本地门通过：nightly fmt、Clippy、`.env.test` workspace tests、workspace test-target build；完整 `scripts/ci/run-integration.sh` 与 evidence/cleanup 检查通过，1 GiB RTO fixture 有实际成功记录。

**Full-suite trigger:** T-4/T-5：本地 integration/test-infra 变更与隔离恢复 RTO。

**Dependencies:** PRD-62

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/restore-rto-smoke.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `operations/backup-restore.md` 记录本地合成加密恢复、RTO 范围和不接触生产/外部数据的边界；不改变 service API。

**Rollback mode:** compensating

**Migration and rollback:** 仅删除本卡创建的 RUN_ID source/target DB、prefix 与临时文件；不改其它 namespace 或 schema migration。

**Security and privacy:** 只用 deterministic synthetic 1 GiB object 与一行 metadata；随机测试 key 仅留在本 RUN_ID 的 mode-`0600` 临时文件且不进入 argv、日志或 evidence；teardown 后移除。

**Performance budget:** 正文固定 1 GiB，流式生成、加密、校验与传输，避免全量驻内存；本机完整恢复 <=60 分钟。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=RUN_ID 1GiB local synthetic backup restore and RTO; recovery=compensating; complete=yes; self-contained=yes; AC=7/7; VER=3/3; landing=1; prod-files=0; scope=M; deps=PRD-62; writeset=local-restore-rto-fixture; release=independent; split-from=PRD-14; exception=N/A`

### Task PRD-28: 本地备份调度与年龄告警语义 fixture

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 以 fake clock 验证每 12 小时一次的本地备份调度语义、最多 900 秒的随机延迟、持久调度的过期补跑、RPO <=24 小时、成功时间戳原子读回、备份年龄 >20 小时告警与失败告警。只生成 RUN_ID 隔离的临时 record/event，不安装或启用 host timer。

**Out of scope:** 不创建 systemd unit 或 Alertmanager/Prometheus 生产配置，不执行真实备份，不写 production textfile，不触发 GH/Actions、Environment pin、registry、production 或外部服务。repository/保留由 PRD-32 承接；维护静默由 PRD-63、lease 恢复由 PRD-74 承接；不可变 bundle 由 PRD-31 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 维护静默已有纯本地 fake-clock fixture；仓库没有 backup timer/service 或 `check-backup.py` | `scripts/test-infra/local_backup_maintenance.py`；`deploy/` 与 `scripts/deploy/` 当前文件清单 |
| 新 schedule fixture 连续两轮各通过 12/12 fake-clock、record、age 与 failure 案例；已登记进本地 integration runner | `scripts/test-infra/test_local_backup_schedule.py`；RUN_ID `prd-28-final2-20261109t2240z` 的 evidence 与清理结果 |

**Acceptance criteria:**

- [x] 本地 schedule policy 固定每 12 小时一次、persistent catch-up=true、最大随机延迟 900 秒；不安装 host timer。
- [x] fake-clock 连续调度（包含过期补跑）满足 RPO <=24 小时，配置允许的最大间隔可确定地验证。
- [x] 成功备份时间戳写入 RUN_ID 隔离的临时 record，使用原子替换与 `0600`，并读回同一值。
- [x] 年龄恰为 20 小时不触发；超过 20 小时触发固定 redacted age event。
- [x] 备份 callback 失败恰发一个 fixed-reason failure event，不更新成功时间戳、不泄漏异常内容。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_backup_schedule.py` 12/12 通过，覆盖 schedule/RPO/catch-up、原子成功时间戳、严格年龄边界与失败事件脱敏。
- [x] `scripts/ci/run-integration.sh` 已登记并运行本 fixture；`bash -n scripts/ci/run-integration.sh`、Python syntax、30 项 plan command-contract 与 `libra diff --check` 通过。
- [x] T-4 本地门通过：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；未访问网络或外部服务。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入本地 integration runner。

**Dependencies:** PRD-96

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_backup_schedule.py`、`scripts/test-infra/test_local_backup_schedule.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：仅本地 fake-clock fixture，不改变生产部署、用户文档或运行时接口。

**Rollback mode:** revert

**Migration and rollback:** N/A：revert 移除本地 fixture 与 integration 注册，不留持久数据。

**Security and privacy:** 只写 RUN_ID 隔离的临时 timestamp/event；权限 `0600`，固定 reason code，不记录 callback 异常或正文。

**Performance budget:** 所有排程由 fake clock 推进；最多 900 秒 jitter 与 24 小时 RPO 上限均有界；不真实等待 12 小时或访问外部服务。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地备份调度与年龄告警语义 fixture; recovery=revert; complete=yes; self-contained=yes; AC=5/5; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-96; writeset=local-backup-schedule; release=independent; split-from=PRD-14; exception=N/A`

### Task PRD-37: 核心部署 manifests 发布

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 按 OPS-RELEASE-CONTRACT 从 PRD-28 的已推送提交发布 core component 的不可变 manifest，不包含监控/备份 manifests 或运行脚本。

**Out of scope:** 监控/备份 manifests 由 PRD-38 承接；运行脚本由 PRD-39/40 承接；最终安装由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| core 成员集合等于这六个路径；Dockerfile 不属于该集合 | `deploy/compose.yaml`、`deploy/orion-server.env.example`、`deploy/nginx.conf`、`deploy/logging.yaml`、`deploy/blackbox.yaml`、`deploy/prometheus.yaml` |

**Acceptance criteria:**

- [ ] source、release head 与 diff 精确符合 OPS-RELEASE-CONTRACT。
- [ ] `RELEASE_TOOL_ROOT` 的 HEAD 等于本卡 `release_head_sha`，`verify-operations.sh` 与 artifact checker 的 blob 均在执行前匹配该提交。
- [ ] `release_tool_sha=release_head_sha` 等于本卡已推送且 CI 成功的精确提交。
- [ ] workflow 的 dispatch/main/Environment/action-pin 配置符合 OPS-RELEASE-CONTRACT 的安全发布要求。
- [ ] core manifest 与 Current evidence 的完整成员集合相等。
- [ ] manifest 的 blob ID 与内容 SHA-256 和 source 的 Libra tree/blob 对象一致。
- [ ] `--component core` 的正反例有非零结果并拒绝其他类别。
- [ ] 实际 core run 产生 component 证据，不产生最终 `deployment_sha`。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] `RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && EXPECTED_ARTIFACT_CHECKER_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/ci/check-deployment-artifacts.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/ci/check-deployment-artifacts.sh)" = "${EXPECTED_ARTIFACT_CHECKER_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_ARTIFACT_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" | cut -d\  -f1)" && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml --component core && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --offline --component core && "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" --component core` 全部退出码 0，工具内部断言本类场景非零，不提供可变 resolver-fixtures 旁路。
- [ ] 以 DEP-PRD-03 dispatch、DEP-PRD-04 只读 watch/download 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && MODE="core" && export MODE && RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${RELEASE_HEAD_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" dispatch -- workflow run operations-release.yml --ref main -f mode="${MODE}" -f deployment_source_sha="${DEPLOYMENT_SOURCE_SHA}" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --wait-created --component "${MODE}" --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --component "${MODE}" --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --component "${MODE}" --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}"'` 退出码 0；resolver 有界轮询且唯一选择 run，artifact 的 mode/source/head 与 manifest/checksum 一致。

**Full-suite trigger:** T-2：核心 manifests 发布。

**Dependencies:** PRD-28、PRD-96、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `.github/workflows/operations-release.yml`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确核心成员、blob checksum、component 发布与最终 bundle 的区别；resolver 由 PRD-73/77/90/96 固定，不在本卡修改。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留原调用路径，不发布部分 manifest，不覆盖旧 bundle。

**Security and privacy:** 成员不包含 secret、token、私有地址或签名 URL。

**Performance budget:** 只处理六个核心 manifests，不复制 Dockerfile 或开发缓存。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=核心部署 manifests 发布; recovery=immutable-release; complete=yes; self-contained=yes; AC=8/12; VER=3/12; landing=3; prod-files=4; scope=M; deps=PRD-28,PRD-96,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-28; release=independent; split-from=PRD-31; exception=N/A`

### Task PRD-38: 监控与备份 manifests 发布

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 按 OPS-RELEASE-CONTRACT 从同一 PRD-28 source 发布 monitoring component 的不可变 manifest，不修改核心 manifests 或运行脚本。

**Out of scope:** 核心 manifests 由 PRD-37 承接；运行脚本由 PRD-39/40 承接；最终安装由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| monitoring 成员集合等于这六个路径 | `deploy/alerts.yaml`、`deploy/alertmanager.yaml`、`deploy/orion-monitor.service`、`deploy/orion-backup.service`、`deploy/orion-backup.timer`、`deploy/backup-repository.env.example` |

**Acceptance criteria:**

- [ ] source、release head 与 diff 精确符合 OPS-RELEASE-CONTRACT。
- [ ] `RELEASE_TOOL_ROOT` 的 HEAD 等于本卡 `release_head_sha`，`verify-operations.sh` 与 artifact checker 的 blob 均在执行前匹配该提交。
- [ ] `release_tool_sha=release_head_sha` 等于本卡已推送且 CI 成功的精确提交。
- [ ] workflow 的 dispatch/main/Environment/action-pin 配置符合 OPS-RELEASE-CONTRACT 的安全发布要求。
- [ ] monitoring manifest 与 Current evidence 的完整成员集合相等。
- [ ] manifest 的 blob ID 与内容 SHA-256 和 source 的 Libra tree/blob 对象一致。
- [ ] `--component monitoring` 的正反例有非零结果并拒绝其他类别。
- [ ] 实际 monitoring run 产生 component 证据，不产生最终 `deployment_sha`。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] `RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && EXPECTED_ARTIFACT_CHECKER_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/ci/check-deployment-artifacts.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/ci/check-deployment-artifacts.sh)" = "${EXPECTED_ARTIFACT_CHECKER_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_ARTIFACT_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" | cut -d\  -f1)" && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml --component monitoring && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --offline --component monitoring && "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" --component monitoring` 全部退出码 0，工具内部断言本类场景数非零。
- [ ] 以 DEP-PRD-03 dispatch、DEP-PRD-04 只读 watch/download 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && MODE="monitoring" && export MODE && RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${RELEASE_HEAD_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" dispatch -- workflow run operations-release.yml --ref main -f mode="${MODE}" -f deployment_source_sha="${DEPLOYMENT_SOURCE_SHA}" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --wait-created --component "${MODE}" --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --component "${MODE}" --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --component "${MODE}" --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}"'` 退出码 0；resolver 有界轮询且唯一选择 run，artifact 的 mode/source/head 与 manifest/checksum 一致。

**Full-suite trigger:** T-2：监控与备份 manifests 发布。

**Dependencies:** PRD-37、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `.github/workflows/operations-release.yml`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确监控与备份成员、blob checksum 和最终 bundle 组成。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留原调用路径，不覆盖旧 bundle 或业务 namespace。

**Security and privacy:** 成员不包含 secret、token、私有地址或签名 URL。

**Performance budget:** 只处理六个监控/备份 manifests，不复制开发缓存或 Dockerfile。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=监控与备份 manifests 发布; recovery=immutable-release; complete=yes; self-contained=yes; AC=8/12; VER=3/12; landing=3; prod-files=4; scope=M; deps=PRD-37,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-37; release=independent; split-from=PRD-31; exception=N/A`

### Task PRD-39: 控制面运行脚本发布

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 按 OPS-RELEASE-CONTRACT 从同一 PRD-28 source 发布 control component 的不可变 manifest，不包含备份运行脚本或最终安装。

**Out of scope:** 备份运行脚本由 PRD-40 承接；最终安装由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| control 成员集合等于这三个路径；安装入口只做配置渲染/验证/readiness，signer 仅从受保护 secret 文件取钥 | `scripts/deploy/install-control-plane.sh`、`scripts/deploy/monitor.sh`、`scripts/deploy/issue-token.py` |

**Acceptance criteria:**

- [ ] source、release head 与 diff 精确符合 OPS-RELEASE-CONTRACT。
- [ ] `RELEASE_TOOL_ROOT` 的 HEAD 等于本卡 `release_head_sha`，`verify-operations.sh` 与 artifact checker 的 blob 均在执行前匹配该提交。
- [ ] `release_tool_sha=release_head_sha` 等于本卡已推送且 CI 成功的精确提交。
- [ ] workflow 的 dispatch/main/Environment/action-pin 配置符合 OPS-RELEASE-CONTRACT 的安全发布要求。
- [ ] control manifest 与 Current evidence 的完整成员集合相等。
- [ ] manifest 的 blob ID 与内容 SHA-256 和 source 的 Libra tree/blob 对象一致。
- [ ] `--component control` 的正反例有非零结果并拒绝其他类别。
- [ ] 实际 control run 产生 component 证据，不产生最终 `deployment_sha`。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] `RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && EXPECTED_ARTIFACT_CHECKER_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/ci/check-deployment-artifacts.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/ci/check-deployment-artifacts.sh)" = "${EXPECTED_ARTIFACT_CHECKER_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_ARTIFACT_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" | cut -d\  -f1)" && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml --component control && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --offline --component control && "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" --component control` 全部退出码 0，工具内部断言本类场景数非零。
- [ ] 以 DEP-PRD-03 dispatch、DEP-PRD-04 只读 watch/download 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && MODE="control" && export MODE && RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${RELEASE_HEAD_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" dispatch -- workflow run operations-release.yml --ref main -f mode="${MODE}" -f deployment_source_sha="${DEPLOYMENT_SOURCE_SHA}" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --wait-created --component "${MODE}" --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --component "${MODE}" --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --component "${MODE}" --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}"'` 退出码 0；resolver 有界轮询且唯一选择 run，artifact 的 mode/source/head 与 manifest/checksum 一致。

**Full-suite trigger:** T-2：控制面运行脚本发布。

**Dependencies:** PRD-38、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `.github/workflows/operations-release.yml`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确控制面脚本、工具分类、blob checksum 与安装边界。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留原调用路径，不覆盖旧 bundle 或业务 namespace。

**Security and privacy:** signer 仅从受保护 secret 文件取钥，不把 secret 放进 bundle、manifest 或证据。

**Performance budget:** 只处理三个控制面脚本，不包含操作者工具或开发缓存。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=控制面运行脚本发布; recovery=immutable-release; complete=yes; self-contained=yes; AC=8/12; VER=3/12; landing=3; prod-files=4; scope=M; deps=PRD-38,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-38; release=independent; split-from=PRD-31; exception=N/A`

### Task PRD-40: 备份运行脚本发布

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 按 OPS-RELEASE-CONTRACT 从同一 PRD-28 source 发布 backup component 的不可变 manifest，不包含控制面脚本或最终安装。

**Out of scope:** 控制面脚本由 PRD-39 承接；最终安装由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| backup 成员集合等于这八个路径 | `scripts/deploy/freeze-writes.sh`、`scripts/deploy/unfreeze-writes.sh`、`scripts/deploy/backup.sh`、`scripts/deploy/restore.sh`、`scripts/deploy/bootstrap-storage.sh`、`scripts/deploy/bootstrap-backup.sh`、`scripts/deploy/bootstrap-restore-db.sh`、`scripts/deploy/prune-backups.sh` |

**Acceptance criteria:**

- [ ] source、release head 与 diff 精确符合 OPS-RELEASE-CONTRACT。
- [ ] `RELEASE_TOOL_ROOT` 的 HEAD 等于本卡 `release_head_sha`，`verify-operations.sh` 与 artifact checker 的 blob 均在执行前匹配该提交。
- [ ] `release_tool_sha=release_head_sha` 等于本卡已推送且 CI 成功的精确提交。
- [ ] workflow 的 dispatch/main/Environment/action-pin 配置符合 OPS-RELEASE-CONTRACT 的安全发布要求。
- [ ] backup manifest 与 Current evidence 的完整成员集合相等。
- [ ] manifest 的 blob ID 与内容 SHA-256 和 source 的 Libra tree/blob 对象一致。
- [ ] `--component backup` 的正反例有非零结果并拒绝其他类别。
- [ ] 实际 backup run 产生 component 证据，不产生最终 `deployment_sha`。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] `RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && EXPECTED_ARTIFACT_CHECKER_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/ci/check-deployment-artifacts.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/ci/check-deployment-artifacts.sh)" = "${EXPECTED_ARTIFACT_CHECKER_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_ARTIFACT_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" | cut -d\  -f1)" && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml --component backup && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --offline --component backup && "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" --component backup` 全部退出码 0，工具内部断言本类场景数非零。
- [ ] 以 DEP-PRD-03 dispatch、DEP-PRD-04 只读 watch/download 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && MODE="backup" && export MODE && RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${RELEASE_HEAD_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" dispatch -- workflow run operations-release.yml --ref main -f mode="${MODE}" -f deployment_source_sha="${DEPLOYMENT_SOURCE_SHA}" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --wait-created --component "${MODE}" --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --component "${MODE}" --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --component "${MODE}" --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}"'` 退出码 0；resolver 有界轮询且唯一选择 run，artifact 的 mode/source/head 与 manifest/checksum 一致。

**Full-suite trigger:** T-2：备份运行脚本发布。

**Dependencies:** PRD-39、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `.github/workflows/operations-release.yml`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确备份运行脚本、blob checksum 和最终 bundle 组成。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留原调用路径，不覆盖旧 bundle 或业务 namespace。

**Security and privacy:** 成员不包含 secret、token、私有地址或签名 URL。

**Performance budget:** 只处理八个备份运行脚本，不包含操作者工具或开发缓存。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=备份运行脚本发布; recovery=immutable-release; complete=yes; self-contained=yes; AC=8/12; VER=3/12; landing=3; prod-files=4; scope=M; deps=PRD-39,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-39; release=independent; split-from=PRD-31; exception=N/A`

### Task PRD-31: 不可变 operations bundle 发布

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 按 OPS-RELEASE-CONTRACT，以 PRD-31 精确实现提交的 release 工具组合四个不可变 component，生成最终 deployment，登记 `OPERATIONS_RELEASE_HEAD_SHA` 与 final artifact。

**Out of scope:** 不改变 server 镜像/candidate SHA，不切换生产 caller，不把 Dockerfile、操作者工具或 secret 放进 bundle；安装由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 最终 bundle 只能由本卡精确提交的 release 工具生成；component 工具不能冒充最终工具 | OPS-RELEASE-CONTRACT、PRD-37 至 PRD-40 的成员验证与 run 记录 |

**Acceptance criteria:**

- [ ] source、release head 与 diff 的完整配置快照精确符合 OPS-RELEASE-CONTRACT，head 等于本卡实现提交。
- [ ] workflow 的安全配置与 final run-name 符合 OPS-RELEASE-CONTRACT。
- [ ] 最终 manifest 的成员、分类、blob ID 与内容 SHA-256 和四个已发布 component 的 source 对象图完全相等。
- [ ] host 以显式成员路径重建 `libra archive "${deployment_source_sha}"`。
- [ ] source checkout 的 HEAD 等于预期 source SHA。
- [ ] release-tool checkout 的 HEAD 等于预期 release head SHA。
- [ ] 最终输出 `deployment_sha=deployment_source_sha`。
- [ ] `release_tool_sha=release_head_sha`，`RELEASE_TOOL_ROOT` 为独立 clean detached checkout，`verify-operations.sh` 与 artifact checker 的绝对路径和 blob 均匹配该提交。
- [ ] 下载的 artifact 明确标记 `mode=final`。
- [ ] 仅在 PRD-31 或其 workflow 中将 run-name 的 source 与 Environment 交叉校验一致；共享 `--assert-unchanged` 与 PRD-18 不读取 Environment。
- [ ] `verify-operations.sh --final --assert-unchanged <run-id>` 拒绝 dirty worktree。
- [ ] `deployment_source_sha..HEAD` 的成员路径 diff 为空。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] `RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && EXPECTED_ARTIFACT_CHECKER_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/ci/check-deployment-artifacts.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/ci/check-deployment-artifacts.sh)" = "${EXPECTED_ARTIFACT_CHECKER_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_ARTIFACT_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" | cut -d\  -f1)" && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml --final && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --offline --final && "${RELEASE_TOOL_ROOT}/scripts/ci/check-deployment-artifacts.sh" --final` 全部退出码 0，覆盖四类 component、最终工具，以及未分类文件、字面安装根、硬编码 SHA、开发者路径和错误 EnvironmentFile 负例，不提供可变 resolver-fixtures 旁路。
- [ ] 在本卡精确实现提交的干净 detached checkout，以 DEP-PRD-03 dispatch/变量写、DEP-PRD-04 只读 watch/download 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RELEASE_HEAD_SHA="$(libra rev-parse HEAD)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${RELEASE_HEAD_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" dispatch -- workflow run operations-release.yml --ref main -f mode=final -f deployment_source_sha="${DEPLOYMENT_SOURCE_SHA}" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --wait-created --final --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --assert-unchanged "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}" && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" variable -- variable set OPERATIONS_RELEASE_HEAD_SHA --env production --body "${RELEASE_HEAD_SHA}" && test "$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_RELEASE_HEAD_SHA --env production)" = "${RELEASE_HEAD_SHA}"'` 退出码 0，artifact 的 final mode/source/head、archive 与 manifest/checksum 一致。

**Full-suite trigger:** T-2：不可变 operations bundle 发布点。

**Dependencies:** PRD-40、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `.github/workflows/operations-release.yml`、`scripts/ci/validate-operations-release.py`、`scripts/deploy/verify-operations.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `.github/workflows/operations-release.yml`

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确成员、release 工具身份、final run-name、manifest 与 unchanged 验证；resolver 由 PRD-73/77/90/96 固定，installer 由 PRD-79 交付，PRD-75/85 建立守门，PRD-88 交付 fixture guard，PRD-80 完成拒绝恢复并登记最终 blob，PRD-49 文档化两个 host 的执行。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留旧 bundle、原 release 记录与调用路径，不重写已发布路径或删除业务 namespace。

**Security and privacy:** secret manager 只提供部署凭证；bundle、manifest 和证据不包含 secret、token、私有地址或签名 URL。

**Performance budget:** manifest 只含显式成员与 blob checksum；不复制测试证据、开发缓存或 Dockerfile。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=不可变 operations bundle 发布; recovery=immutable-release; complete=yes; self-contained=yes; AC=12/12; VER=3/12; landing=3; prod-files=4; scope=M; deps=PRD-40,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-40; release=independent; split-from=PRD-28; exception=N/A`

### Task PRD-15: staging 核心验收

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 用 PRD-12 的精确 digest、独立 staging trust domain 和真实 WS 客户端完成正式协议闭环，证明 staging 与生产凭证和数据不共享。

**Out of scope:** 不做真实 Buck2/KVM/MegaUI，不在生产创建 smoke 数据或运行 staging-worker，不切换生产流量；retry/targets 由 PRD-64 承接，SSE 由 PRD-65 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PT-04 只验证库内协议，尚无候选镜像经反代的 staging 验收 | PT-04 执行证据、PRD-12 候选 digest、PRD-20 staging-worker |

**Acceptance criteria:**

- [ ] 发布输入的完整静态快照只含匹配的 digest/candidate SHA、WS 客户端版本与最终 `deployment_sha`。
- [ ] 候选 proxy health 成功。
- [ ] host 内 `health-check --ready` 成功。
- [ ] 客户端实际完成 WS register。
- [ ] 客户端实际完成 WS ack。
- [ ] 客户端实际写入 output。
- [ ] 客户端实际写入 target-status。
- [ ] 客户端实际完成 complete。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-15-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- core'` 退出码 0，覆盖 trust domain、health/ready、真实 WS 与本卡工具 SHA/path/blob。
- [ ] `export RUN_ID="prd-15-integration-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/ci/run-integration.sh && scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}" && scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"` 全部退出码 0。

**Full-suite trigger:** T-5：staging 独立环境与核心验收。

**Dependencies:** PRD-107、PRD-59、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 新建 staging 核心验收与 trust domain 记录；不改变协议或生产 runner 范围。

**Rollback mode:** revert

**Migration and rollback:** 任一 core 失败则不晋升，只清理本 RUN_ID staging 资源；生产调用路径不变。

**Security and privacy:** staging 凭证独立；不输出真实 token、payload、私有地址或签名 URL。

**Performance budget:** 使用有界 task/log 数与超时，不得以无限等待掩盖 dispatch 或 SSE 失败。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 核心验收; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=1; scope=M; deps=PRD-107,PRD-59,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-107; release=independent; split-from=N/A; exception=N/A`

### Task PRD-16: staging 故障恢复

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在同一 staging digest 下验证临时 DB/S3 故障、锁失效、readiness 与有界退出，不以核心成功路径掩盖故障。

**Out of scope:** 不执行生产切换或真实 runner shutdown；租约恢复由 PRD-67 承接，安装后执行由 PRD-66 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 核心路径不能证明故障时的 lease、readiness 和恢复行为 | PRD-15 staging 核心场景 |

**Acceptance criteria:**

- [ ] 临时 S3 故障使 readiness 返回 503。
- [ ] 普通 DB pool 故障使 readiness 返回 503。
- [ ] 普通依赖恢复后自动 ready。
- [ ] DB restart/锁连接失效关闭 listener。
- [ ] 锁连接失效后有界非零退出。
- [ ] 故障期间不伪造成功 chunk。
- [ ] 故障期间不伪造成功 manifest。
- [ ] 故障期间不伪造 task 完成状态。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-16-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- recovery'` 退出码 0，覆盖 pool/S3 故障、锁失效、readiness、有界退出与本卡工具 SHA/path/blob。
- [ ] `export RUN_ID="prd-16-integration-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/ci/run-integration.sh && scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}" && scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"` 全部退出码 0。

**Full-suite trigger:** T-5：staging 故障恢复。

**Dependencies:** PRD-65、PRD-107、PRD-57、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档补故障矩阵、恢复与 digest 失效条件；不改变 API。

**Rollback mode:** compensating

**Migration and rollback:** 任一 recovery 失败则不晋升，只清理本 RUN_ID staging 资源，保留生产调用路径。

**Security and privacy:** 不输出真实 token、payload、私有地址或签名 URL；故障诊断只含非敏感状态。

**Performance budget:** 所有故障与重连有界超时，不能用永久挂起作为容错。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 故障恢复; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=1; scope=M; deps=PRD-65,PRD-107,PRD-57,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-65; release=independent; split-from=N/A; exception=N/A`

### Task PRD-24: 首次回滚演练

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在正式切换前，以 staging 的同一候选执行授权的生产部署和首次回滚演练，证明恢复原调用路径不会删除业务 namespace。

**Out of scope:** 不切换其他生产业务 caller，只允许 DEP-PRD-02 维护 smoke client 做 A→B→A；离线契约由 PRD-68 承接；首次备份由 PRD-50 承接；不虚构先前 digest。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 当前没有生产目标 host、候选部署或首次回滚证据 | 无生产回滚 runbook |

**Acceptance criteria:**

- [ ] 维护 smoke client 从原路径 A 切到候选 B。
- [ ] 候选 proxy health 成功。
- [ ] 候选 host 内 `health-check --ready` 成功。
- [ ] 任一时刻只有一个 active control plane。
- [ ] 首次 `bootstrap-no-prior-release` 回滚将维护 client 从 B 切回 A。
- [ ] 回滚关闭候选。
- [ ] 任一失败有界停止候选。
- [ ] `operator_tool_sha=PRD-97 SHA`，绝对调用路径与全部 blob 均通过 operator gate。

**Verification:**

- [ ] 经授权执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" --operator-root "${OPERATOR_TOOL_ROOT}" && export RUN_ID="prd-24-$(date -u +%Y%m%dt%H%M%Sz)" && "${OPERATOR_TOOL_ROOT}/scripts/deploy/check-cutover.sh" rehearse'` 退出码 0，先验证 pin/operator root，再完成 A→B→A、health/ready、回滚与 namespace 保留。

**Full-suite trigger:** T-5：生产首次回滚演练。

**Dependencies:** PRD-97、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 切换 runbook 明确候选部署、首次回滚、schema 兼容和授权边界；不修改外部仓库或冻结工具。

**Rollback mode:** compensating

**Migration and rollback:** 首次关闭候选并恢复原调用路径；旧 digest 需先验证 schema 兼容，业务 namespace 不删除。

**Security and privacy:** 不创建 smoke task/log，不运行 staging-worker；记录不含 token、私有地址、签名 URL 或 payload。

**Performance budget:** 候选启动与回滚均有界超时，失败不得留下两个 active control plane。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=首次回滚演练; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=0; scope=M; deps=PRD-97,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-97; release=independent; split-from=PRD-17; exception=N/A`

### Task PRD-17: 生产正式切换

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 PRD-24 回滚演练后重新部署同一候选，将获准生产 caller 切到私网 `/v1`，完成签名只读验收。

**Out of scope:** 首次回滚演练由 PRD-24 承接；首次备份与观察由 PRD-50 承接；不做历史数据切换/双写，不创建 smoke task 或部署 staging-worker。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-24 只证明可恢复原调用路径，尚未证明正式 caller 切换后持续 ready | PRD-24 回滚演练记录 |

**Acceptance criteria:**

- [ ] 当次授权的 caller、host 引用、candidate/digest/deployment_sha 匹配发布记录，`operator_tool_sha=PRD-97 SHA` 且调用路径/blob 与 PRD-24 完全一致。
- [ ] 重新部署后的 proxy health 成功。
- [ ] 重新部署后的内部 ready 成功。
- [ ] 获准 caller 只走新私网 `/v1`。
- [ ] 切换后只有一个 active control plane。
- [ ] 空库的合法 `task.read` 或 `log.read` 请求返回预期 404。
- [ ] 错误 scope 的签名请求返回 401。
- [ ] 切换失败时有界停止候选。

**Verification:**

- [ ] `scripts/deploy/check-cutover.sh cutover --offline && scripts/ci/check-deployment-artifacts.sh` 退出码 0，覆盖 digest、空库 404、错误 scope 401 与候选有界停止正反例；原 caller 恢复由 PRD-105 独立验收。
- [ ] 经授权执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" --operator-root "${OPERATOR_TOOL_ROOT}" && export RUN_ID="prd-17-$(date -u +%Y%m%dt%H%M%Sz)" && "${OPERATOR_TOOL_ROOT}/scripts/deploy/check-cutover.sh" cutover'` 退出码 0，先通过 operator gate，再验证 health/ready、签名只读与单一 active control plane，未创建 smoke 数据。

**Full-suite trigger:** T-5：生产正式切换。

**Dependencies:** PRD-24、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 切换 runbook 明确正式 caller、最终 redeploy、首次备份与观察窗口；不修改外部仓库或冻结工具。

**Rollback mode:** compensating

**Migration and rollback:** 失败时停止候选并恢复原调用路径，保留业务 namespace；正式完成必须重新部署候选并 ready。

**Security and privacy:** 只使用批准私网 control path；生产不制造 smoke 数据，记录不含 token、私有地址、签名 URL 或 payload。

**Performance budget:** 切换、备份与观察窗口均有界，失败不得留下两个 active control plane。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=生产正式切换; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=0; scope=M; deps=PRD-24,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-24; release=independent; split-from=N/A; exception=N/A`

### Task PRD-18: 上线证据收口

**Task type:** audit

**Lifecycle / Acceptance:** pending / 空

**Description:** 审核所有上线卡、CI artifact、部署/恢复/staging/生产证据与文档；实现提交不把本计划写成已实现，远端与环境全绿后的文档提交才更新长期状态。

**Out of scope:** 不新增业务路由，不新建 evidence 目录，不宣称 PT-05 至 PT-10 已完成。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 上线实现证据由 PRD-01 至 PRD-107 提供 | 本文件实施证据汇总 |

**Acceptance criteria:**

- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`、`validate-release-workflow.py` 与 `validate-operations-release.py` 退出码 0。
- [ ] closeout integration、collect-evidence 与 check-evidence 全为 0，所有 ignored target passed >= 1、failed = 0。
- [ ] 镜像/发布/部署校验、备份恢复、staging core/recovery 和生产切换证据均与同一候选 digest/candidate SHA/deployment_sha 对应，PRD-31 的实际 final run、manifest 与 archive checksum 完整。
- [ ] `deployment_source_sha..HEAD` 的 bundle 成员路径 diff 为空，`verify-operations.sh` 记录 `release_tool_sha`，staging 记录各卡 `staging_tool_sha`，生产 PRD-24/17/50 才记录 PRD-97 `operator_tool_sha`。
- [ ] final unchanged 验证使用独立 `RELEASE_TOOL_ROOT`，HEAD 等于 installed-record final head，verifier blob 匹配该提交；run selection 只读本地记录。
- [ ] 生产切换记录含非测试 caller、空库 404、错误 scope 401、观察窗口、首次回滚后 redeploy、单一 active control plane 与首次备份；未创建生产 smoke 数据。
- [ ] 必要的 OpenAPI、运维文档和 snapshot 已更新，secret/签名 URL/私有地址未进入证据。
- [ ] 实现提交推送后，本卡 Acceptance 为 `remote-pending`，等待 PRD-50 的环境证据齐全；本卡 no-release 且从 PRD-50 继承 C/D，不另设自有发布或 D。
- [ ] 远端 CI 与环境门全绿后的文档提交仅补记证据，将本计划在 `plan-long.md` 标为已实现并同步 `plan-status.md`，其 CI 由后续例行同步观察，不形成新的发布或 D。
- [ ] 所有 rollback 路径已验证；首次回滚不虚构先前 digest，备份恢复针对实际 namespace。

**Verification:**

- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml && python3 scripts/ci/validate-release-workflow.py .github/workflows/release.yml && python3 scripts/ci/validate-operations-release.py .github/workflows/operations-release.yml` 退出码 0。
- [ ] `export RUN_ID="prd-closeout-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/ci/run-integration.sh && scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}" && scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"` 全部退出码 0，使用同一 RUN_ID。
- [ ] 在读取安装记录的同一 host 仅以 DEP-PRD-04 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && export RESOLVER_TOOL_SHA && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(cd "${FIXED_RESOLVER_ROOT}" && libra status --short)" && ! (cd "${FIXED_RESOLVER_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export EXPECTED_GH_AS_BLOB && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CLOSEOUT_RESOLVER_BLOB="$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_CLOSEOUT_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && RELEASE_HEAD_SHA="$(python3 -I -c '"'"'import json,sys; print(json.load(open(sys.argv[1]))["release_head_sha"])'"'"' /etc/orion2/operations-release.json)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --installed-record /etc/orion2/operations-release.json)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --installed-record /etc/orion2/operations-release.json)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --assert-unchanged "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}"'` 退出码 0；wrapper 只读授权工具 pin，resolver 只从本地 record 取得 run/source/head，禁止 dispatch、candidate/final-head/source Environment variable get 或变量写。

**Full-suite trigger:** T-5：计划要求的最终上线证据核对。

**Dependencies:** PRD-50、DEP-02、DEP-PRD-04

**Deliverables:** `docs/operations/ci.md`、`docs/operations/cutover.md`、`docs/plan/plan-long.md`、`docs/plan/plan-status.md` 的上线证据与状态。

**Implementation write set:** `docs/operations/ci.md`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总；最终文档提交另加 `docs/plan/plan-long.md` 的本计划状态行

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** CI/切换文档列出新增 ignored target、发布、恢复与生产证据；最终只更新本计划状态。

**Rollback mode:** revert

**Migration and rollback:** 实现与文档提交分别 revert，先文档后实现；不回滚已验证的业务 namespace。

**Security and privacy:** Inherited。证据只含计数、digest、RUN_ID、CI URL 与非敏感 ID。

**Performance budget:** Inherited

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** no-release

**C/D coverage from:** PRD-50

**Granularity:** `type=audit; axis=上线证据收口; recovery=revert; complete=yes; self-contained=yes; AC=10/20; VER=3/20; landing=2; prod-files=0; scope=M; deps=PRD-50,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-50; release=no-release; split-from=N/A; exception=N/A`

### Task PRD-47: preflight 对象 roundtrip 与清理

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在获锁并完成 migration 后，以 `.preflight/<boot-id>` 小对象验证 signed roundtrip，成功与失败均尽力清理。

**Out of scope:** bucket/policy bootstrap 与 sentinel 由 PRD-04 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 通用 store 实现 signed PUT/GET 精确比对；成功、失败与启动取消均尽力清理，不覆盖或删除不同 boot 的既有对象 | `crates/orion-logs/src/s3.rs`、`crates/orion-server/src/http.rs` |
| bootstrap 仅安装 `.preflight/` 的一天到期规则；正式进程在获锁与 migration 后 roundtrip，失败不监听并非零退出 | `scripts/deploy/bootstrap-storage.sh`、`crates/orion-server/src/main.rs`、`tests/production_bootstrap.rs` |
| 真实 S3 的成功/损坏回读清理、其他 boot 保留及 lifecycle 回读均通过 | `crates/orion-logs/tests/rustfs.rs`、`crates/orion-server/tests/production_bootstrap.rs` |

**Acceptance criteria:**

- [x] signed PUT 成功写入本次 boot 的小对象。
- [x] signed GET 读回相同内容。
- [x] 成功路径删除本次 boot 的临时对象。
- [x] 失败路径尽力清理本次 boot 的临时对象。
- [x] lifecycle expiry 只处理 `.preflight/` 的 per-boot 残留。
- [x] roundtrip 在获锁并完成 migration 后才执行。
- [x] roundtrip 失败时不 bind。
- [x] roundtrip 失败时非零退出。

**Verification:**

- [x] `export RUN_ID="prd-47-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd47_` 退出码 0 且 prd47_* passed >= 1。
- [x] `export RUN_ID="prd-47-logs-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-logs --test rustfs -- --ignored --test-threads=1` 退出码 0 且 passed >= 1。

**Full-suite trigger:** T-1：preflight 对象生命周期。

**Dependencies:** PRD-04、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/http.rs`、`main.rs`、`crates/orion-logs/src/s3.rs`、`scripts/deploy/bootstrap-storage.sh`、`crates/orion-server/tests/production_bootstrap.rs`、`crates/orion-logs/tests/rustfs.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 signed roundtrip 与成功/失败清理，不改变对象 key。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅清理本次 boot 的临时对象。

**Security and privacy:** 不输出签名 URL、secret 或对象正文。

**Performance budget:** 每次启动只处理一个有超时的小对象。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=preflight 对象 roundtrip 与清理; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=3; prod-files=4; scope=M; deps=PRD-04,DEP-02; writeset=序列化于 PRD-04; release=independent; split-from=PRD-04; exception=N/A`

### Task PRD-45: 启动阶段信号取消

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 以 90 秒总启动预算与 60 秒 migration 子预算编排启动取消，SIGTERM/SIGINT 在任一启动阶段均 fail-closed。

**Out of scope:** 服务阶段停机由 PRD-05 承接；租约重放由 PRD-46 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 90 秒总启动预算覆盖 lock、状态初始化、migration、preflight 与 bind；migration 子预算默认 60 秒，服务阶段不在该 timeout 内 | `crates/orion-server/src/config.rs`、`main.rs` |
| 启动 signal 与共享取消桥接各启动阶段；取消不 bind、释放锁连接且诊断只含阶段名；roundtrip 取消清理也受 shutdown deadline 约束 | `crates/orion-server/src/main.rs`、`http.rs`、`crates/orion-server/tests/production_bootstrap.rs` |
| 真实 SIGTERM/SIGINT 分别通过 migration、lock wait 与 preflight 故障注入场景 | `crates/orion-server/tests/production_bootstrap.rs` 的 `prd45_*` |
| 修复提交 `7abf0364496a8130c1b390503f1e240b61db1ca8` 的远端 orion2 CI 为 completed/success；PRD-06 本地完整 `production_bootstrap` 25/25 通过 | [CI run 41202789381](https://github.com/gitmono-dev/orion2/actions/runs/41202789381)、RUN_ID `p06-int-20261031t134158z` |

**Acceptance criteria:**

- [x] 启动预算配置为总预算 90 秒、migration 子预算 60 秒。
- [x] migration 阶段的信号触发有界取消。
- [x] lock wait 阶段的信号触发有界取消。
- [x] preflight 阶段的信号触发有界取消。
- [x] 启动取消不 bind。
- [x] 启动取消释放锁连接。
- [x] 启动取消诊断不含 secret。

**Verification:**

- [x] `export RUN_ID="prd-45-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd45_` 退出码 0 且 prd45_* passed >= 1，逐一覆盖 migration、lock wait 与 preflight。

**Full-suite trigger:** T-1：启动阶段 OS signal 与取消。

**Dependencies:** PRD-47、DEP-02

**Deliverables:** N/A

**Implementation write set:** `Cargo.toml`、`Cargo.lock`、`crates/orion-server/src/http.rs`、`main.rs`、`config.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** `Cargo.lock`（依赖变化时）

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确启动预算与各阶段取消，不改变 API。

**Rollback mode:** revert

**Migration and rollback:** 取消只中止当前启动，不删除业务数据。

**Security and privacy:** 错误只含变量名与脱敏原因。

**Performance budget:** 总启动预算 90 秒，migration 子预算 60 秒。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=启动阶段信号取消; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=1/8; landing=2; prod-files=4; scope=M; deps=PRD-47,DEP-02; writeset=序列化于 PRD-47; release=independent; split-from=PRD-05; exception=N/A`

### Task PRD-46: 停止后的租约重放

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在停止阶段冻结 janitor 的新到期处理，释放旧锁，并在重启获锁后重放未过期 lease。

**Out of scope:** WS/SSE/DB 资源关闭由 PRD-05 承接；真实 staging 重连由 PRD-67 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 停止的进程不处理停止期间到期的 lease，并释放 advisory lock | `crates/orion-server/src/lib.rs`、`janitor.rs`、`crates/orion-server/tests/production_bootstrap.rs` 的 `prd46_*` |
| 重启获锁后 fence 外部 connected session，active lease 按原 ID 重放，过期 lease 变为 expired/failed 而不重放，lease 行数保持 2 | `crates/orion-server/src/ws.rs`、`lib.rs`、`crates/orion-server/tests/production_bootstrap.rs` 的 `prd46_*` |
| 复用既有取消、锁与重放路径，无新增运行时分支 | `crates/orion-server/src/lib.rs`、`janitor.rs`、`ws.rs` |
| 实现提交 `f2eaa7cd15fa9b330488922ba252c8f0766f62a0` 的远端 orion2 CI 为 completed/success；PRD-06 本地完整 `production_bootstrap` 25/25 通过 | [CI run 41203898082](https://github.com/gitmono-dev/orion2/actions/runs/41203898082)、RUN_ID `p06-int-20261031t134158z` |

**Acceptance criteria:**

- [x] 停止阶段 janitor 不处理新的到期 lease。
- [x] 停止阶段释放 advisory lock。
- [x] 重启重新获锁后执行 session fence。
- [x] 重启只重放未过期 lease。
- [x] 重放不新增 lease 行。

**Verification:**

- [x] `export RUN_ID="prd-46-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd46_` 退出码 0 且 prd46_* passed >= 1。

**Full-suite trigger:** T-1：停止与租约重放。

**Dependencies:** PRD-05、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确停止后的锁与租约恢复，不改变 lease DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：不删除 lease 或业务数据。

**Security and privacy:** 重放诊断不包含 token 或 payload。

**Performance budget:** 重放使用既有有界队列，不新增控制面副本。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=停止后的租约重放; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=0; scope=M; deps=PRD-05,DEP-02; writeset=序列化于 PRD-05; release=independent; split-from=PRD-05; exception=N/A`

### Task PRD-51: secret file 重启轮换

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 通过 secret file 与 old/new 并存窗口轮换 DB/S3 凭证，重启加载新凭证，不假称支持热加载。

**Out of scope:** 通用配置与 pool 由 PRD-06 承接；JWT key ring 由 PRD-52 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 通用 secret file 不等于凭证可在不中断旧请求的情况下轮换 | PRD-06 的配置入口 |
| 每次加载配置读取当时文件内容，已构造的配置不被后续文件修改热更新；旧、新秘密均不进入 Debug | `crates/orion-server/src/config.rs` 的 `prd51_*`、`scripts/deploy/check-config.py rotation` |
| 集成场景用专属旧、新 DB role 与两个 S3 身份形成重叠窗口，停止旧进程后以新 secret file 重启，再撤销旧身份并验证拒绝与诊断脱敏 | `crates/orion-server/tests/production_bootstrap.rs` 的 `prd51_*`、`docs/operations/server.md` |
| 配置检查 1/1、真实轮换场景 1/1 通过，Compose 与 run-specific secret 文件清理成功 | RUN_ID `prd-51-20261031t142422z` |
| 全量 fmt、Clippy、workspace 与整合证据通过；完整 `production_bootstrap` 26/26 通过 | RUN_ID `p51-int-20261031t143007z` |
| 实现提交 `bfcfa1ba34e6f7529d84c72a4490b94659a98d9d` 的远端 orion2 CI 为 completed/success | [CI run 41210860100](https://github.com/gitmono-dev/orion2/actions/runs/41210860100) |

**Acceptance criteria:**

- [x] DB old/new 凭证仅在配置的重叠窗口同时有效。
- [x] S3 old/new 凭证仅在配置的重叠窗口同时有效。
- [x] 重启后的新连接使用新凭证。
- [x] 重叠窗口外旧凭证被拒绝。
- [x] 轮换过程不输出明文凭证。
- [x] 配置明确重启轮换而非热加载。

**Verification:**

- [x] `python3 scripts/deploy/check-config.py rotation` 退出码 0 并验证 old/new 窗口、重启与脱敏。
- [x] `export RUN_ID="prd-51-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd51_` 退出码 0 且 prd51_* passed >= 1。

**Full-suite trigger:** T-1：凭证重启轮换。

**Dependencies:** PRD-06、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/config.rs`、`crates/orion-db/src/connect.rs`、`scripts/deploy/check-config.py`、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 DB/S3 重启轮换窗口，不改变公开 API。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败恢复旧 secret file 并重启，不删除业务数据。

**Security and privacy:** 凭证只经受保护文件读取，不进入日志或证据。

**Performance budget:** 轮换只作用于新连接，不创建额外 pool。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=secret file 重启轮换; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=3; prod-files=3; scope=M; deps=PRD-06,DEP-02; writeset=序列化于 PRD-06; release=independent; split-from=PRD-06; exception=N/A`

### Task PRD-52: JWT key ring 重叠轮换

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 以 current/previous key ring 与重叠窗口轮换生产 HMAC，重启按明确顺序加载密钥。

**Out of scope:** 通用 DB/S3 轮换由 PRD-51 承接；生产 trust 与 signer 由 PRD-19 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `OwnedJwtKeyRing` 依次选择 current、previous；无 `kid` 只用 current，未知 ID 拒绝，Debug 脱敏 | `crates/orion-contracts/src/jwt.rs`、`crates/orion-server/src/http.rs` |
| 正式配置要求 current key ID，previous ID 与 secret file 必须成对且只经受保护文件加载；key ID 快照不含秘密 | `crates/orion-server/src/config.rs`、`deploy/orion-server.env.example`、`scripts/deploy/check-config.py` |
| signer 支持 `--key-id`；真实 server 在重叠窗口接受 current/previous，重启移除 previous 后返回 401 | `scripts/deploy/issue-token.py`、`check-jwt.py`、`crates/orion-server/tests/production_bootstrap.rs` 的 `prd52_*` |
| 配置与 contracts 各 1/1、真实重叠/重启场景 1/1 通过 | RUN_ID `prd-52-20261031t151431z` |
| 全量配置、两种 signer 检查、fmt、Clippy、workspace 与整合证据通过；完整 `production_bootstrap` 28/28 通过 | RUN_ID `p52-int-20261031t152028z` |
| 实现提交 `ee80702efab5654a77ce11d6d145648a17022516` 的远端 orion2 CI 为 completed/success | [CI run 41214835299](https://github.com/gitmono-dev/orion2/actions/runs/41214835299) |

**Acceptance criteria:**

- [x] current key id 的 token 被接受。
- [x] previous key id 的 token 在重叠窗口内被接受。
- [x] previous key id 的 token 在窗口外被拒绝。
- [x] 未知 key id 的 token 被拒绝。
- [x] 重启按规定顺序加载 current/previous key ring。
- [x] key ring 只经受保护 secret file 读取。

**Verification:**

- [x] `python3 scripts/deploy/check-jwt.py rotation` 退出码 0 并覆盖窗口内外、未知 key id 与重启顺序。
- [x] `export RUN_ID="prd-52-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd52_` 退出码 0 且 prd52_* passed >= 1。

**Full-suite trigger:** T-1：JWT key ring 轮换。

**Dependencies:** PRD-19、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-contracts/src/jwt.rs`、`crates/orion-contracts/src/lib.rs`、`crates/orion-server/src/config.rs`、`crates/orion-server/src/http.rs`、`scripts/deploy/issue-token.py`、`scripts/deploy/check-jwt.py`、`scripts/deploy/check-config.py`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/orion-server.env.example`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 current/previous 与窗口外拒绝，不改变 scope DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败恢复原 key ring 并重启。

**Security and privacy:** 密钥与真实 token 不进入日志或证据。

**Performance budget:** 验签不引入网络调用或无限 TTL。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=JWT key ring 重叠轮换; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=3; prod-files=8; scope=M; deps=PRD-19,DEP-02; writeset=序列化于 PRD-19; release=independent; split-from=PRD-19; exception=N/A`

### Task PRD-44: 内建 health-check

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 提供不依赖 curl/wget 的 `health-check` 子命令。

**Out of scope:** readiness 路由由 PRD-09 承接；镜像 healthcheck 由 PRD-11 承接；测试进程生命周期由 PRD-01 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `health-check` 只读非敏感 `ORION_LISTEN`，直接对 loopback `/v1/health` 发起一次有界 TCP 请求，不加载服务秘密也不调用外部命令 | `crates/orion-server/src/main.rs`、`docs/operations/server.md` |
| 正式二进位健康时退出 0 且无输出；停止后非零，诊断固定为 `health check failed`，不含地址或秘密；新 target 已接入 CI 与证据检查 | `crates/orion-server/tests/production_healthcheck.rs`、`scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`、`validate-workflow.py` |
| focused `prd44_*` 1/1 通过，workflow validator 通过 | RUN_ID `prd-44-20261031t153134z` |
| 全量 fmt、Clippy、workspace、整合与新 target 证据通过；`production_bootstrap` 28/28、`production_healthcheck` 1/1 | RUN_ID `p44-int-20261031t153632z` |
| 实现提交 `1329c8563d9f19dddc6581e081c41e2db2e162f4` 的远端 orion2 CI 为 completed/success | [CI run 41216099590](https://github.com/gitmono-dev/orion2/actions/runs/41216099590) |

**Acceptance criteria:**

- [x] `health-check` 直接检查 loopback `/v1/health`。
- [x] `health-check` 不调用 curl/wget 子进程。
- [x] 健康检查失败时非零退出且诊断脱敏。

**Verification:**

- [x] `export RUN_ID="prd-44-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_healthcheck -- --ignored --test-threads=1 prd44_` 退出码 0 且 prd44_* passed >= 1。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出码 0。

**Full-suite trigger:** T-4：新增 production_healthcheck ignored target。

**Dependencies:** PRD-52、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/main.rs`、`crates/orion-server/tests/production_healthcheck.rs`、`scripts/ci/run-integration.sh`、`scripts/ci/collect-evidence.sh`、`scripts/ci/check-evidence.sh`、`scripts/ci/validate-workflow.py`、`docs/operations/server.md`、`docs/operations/ci.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 仅同步内建 health-check 的命令、超时和脱敏诊断；测试清理由 PRD-01 文档化，不改变 HTTP 路由。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅清理本次测试资源。

**Security and privacy:** 不输出凭证、连接串或私有地址。

**Performance budget:** 每次健康检查只发起一个有超时的 loopback 请求。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=内建 health-check; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-52,DEP-02; writeset=序列化于 PRD-52; release=independent; split-from=PRD-01; exception=N/A`

### Task PRD-53: 私网 TLS 与来源拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 使用批准 profile 的 TLS 证书与 NTP 保护私网 proxy，校验权限、到期、轮换和来源拒绝。

**Out of scope:** host 拓扑与 allowlist 由 PRD-07 承接；headers 转发由 PRD-54 承接；不强制 mTLS。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| proxy 仅使用批准 server name、单一私网 CIDR 与 TLS 1.2/1.3；其他来源为 403，无效 Host 关闭连接，证书经只读 secret mount 提供且不新增 listener | `deploy/nginx.conf`、`deploy/compose.yaml` |
| 正常证书与 NTP 同步通过预检；过期证书、group-readable private key 与 NTP 未同步均非零拒绝；错误 TLS、来源、Host 与 listen 配置负例均被拒绝 | `python3 scripts/deploy/check-proxy.py tls`、`scripts/deploy/proxy-smoke.sh` |
| 真实 pinned nginx 验证非许可 CIDR 为 403、私网 HTTPS health 为 200、无效 Host 被拒绝；restart 后呈现新证书 fingerprint，最终容器、upstream、CA、证书与 key 均清理 | RUN_ID `prd-53-20261101t083800z` |
| fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 28/28、`production_healthcheck` 1/1 | RUN_ID `p53-int-20261101t084414z` |
| smoke 使用 loopback fixture upstream，不冒充生产 caller 或生产部署证据 | `docs/operations/server.md` |
| 实现提交 `55c46551e98b17052465b769626dc17ec06b25e2` 的远端 orion2 CI 为 completed/success | [CI run 41290542527](https://github.com/gitmono-dev/orion2/actions/runs/41290542527) |

**Acceptance criteria:**

- [x] 权限不合规的证书被拒绝。
- [x] 过期证书被拒绝。
- [x] 轮换后 proxy 使用新证书。
- [x] NTP 未同步时启动检查失败。
- [x] 非私网来源被拒绝。
- [x] 无效 Host 被拒绝。
- [x] 私网 client 经 TLS proxy 获得 health 成功响应。
- [x] 测试结束清理本次 RUN_ID CA/证书。

**Verification:**

- [x] `python3 scripts/deploy/check-proxy.py tls` 退出码 0 并覆盖证书、NTP 与来源拒绝。
- [x] `export RUN_ID="prd-53-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh tls` 退出码 0 并验证 health 与清理。

**Full-suite trigger:** T-5：私网 TLS 与来源控制。

**Dependencies:** PRD-07、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/compose.yaml`、`deploy/nginx.conf`、`scripts/deploy/gen-test-ca.sh`、`scripts/deploy/check-proxy.py`、`scripts/deploy/proxy-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 TLS profile、NTP 与来源拒绝，不新增公网入口。

**Rollback mode:** revert

**Migration and rollback:** N/A：失败恢复原 proxy 配置并清理测试证书。

**Security and privacy:** 证书与真实 token 不进入日志或证据。

**Performance budget:** TLS 与来源检查均有超时，不开放额外 listener。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=私网 TLS 与来源拒绝; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=5; scope=M; deps=PRD-07,DEP-PRD-01; writeset=序列化于 PRD-07; release=independent; split-from=PRD-07; exception=N/A`

### Task PRD-54: proxy 转发与三段可达

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 验证 Authorization、X-Request-Id、Last-Event-ID、Upgrade/Connection 的正确转发及 proxy/server/bucket 三段可达。

**Out of scope:** TLS 来源控制由 PRD-53 承接；流式反压由 PRD-08/22 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| HTTP/1.1 显式转发 Authorization、X-Request-Id、Last-Event-ID 与 Upgrade；Connection 按 WS upgrade map 处理，其他请求为 close；每个缺失指令与启用 access log 的负例均被拒绝 | `deploy/nginx.conf`、`python3 scripts/deploy/check-proxy.py forwarding` |
| 真实 orion-server 使用专属测试 DB role 与 S3 身分完成 migration、sentinel 与 preflight roundtrip，证明 server 到 bucket 可达；经 TLS proxy 的授权 task 创建为 200，证明 proxy 到 server 及 Authorization/X-Request-Id 可达 | RUN_ID `prd-54-20261101t094747z` |
| 非法 Last-Event-ID 经 proxy 返回 400，真实 WS handshake 返回 101；proxy/server 日志不含 token、password 或 secret canary，容器、测试身分与秘密均清理 | RUN_ID `prd-54-20261101t094747z` |
| fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 28/28、`production_healthcheck` 1/1 | RUN_ID `p54-int-20261101t095252z` |
| 实现提交 `e60dfa35cb5b84c5426482e0a9f5b38ad5d51f89` 的远端 orion2 CI 为 completed/success | [CI run 41295421709](https://github.com/gitmono-dev/orion2/actions/runs/41295421709) |

**Acceptance criteria:**

- [x] Authorization 按契约转发。
- [x] X-Request-Id 按契约转发。
- [x] Last-Event-ID 按契约转发。
- [x] Upgrade/Connection 按 WS 契约转发。
- [x] proxy 到 server 的请求可达。
- [x] server 到 bucket 的请求可达。
- [x] 转发与访问日志不泄露 secret。

**Verification:**

- [x] `python3 scripts/deploy/check-proxy.py forwarding` 退出码 0 并覆盖四类 header 与脱敏。
- [x] `export RUN_ID="prd-54-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh forwarding` 退出码 0 并验证三段可达。

**Full-suite trigger:** T-5：proxy 转发与网络可达。

**Dependencies:** PRD-53、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `deploy/nginx.conf`、`scripts/deploy/check-proxy.py`、`scripts/deploy/proxy-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 header 与三段可达，不改变既有 DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅清理本次 RUN_ID 测试资源。

**Security and privacy:** 不向 client 或日志泄露凭证、签名 URL 或正文。

**Performance budget:** 只转发 allowlist 请求，不增加额外连接或缓冲。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=proxy 转发与三段可达; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-53,DEP-PRD-01; writeset=序列化于 PRD-53; release=independent; split-from=PRD-07; exception=N/A`

### Task PRD-55: SSE 缺口失败与断连清理

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 对 SSE gap timeout、满载缺 next、lagged、慢 client 与断连执行有界失败和 upstream 清理。

**Out of scope:** 队列上限、keepalive 与 proxy buffering 由 PRD-08 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 15 秒 gap timeout、256 满载缺 next 与 lagged 都输出既有 `unavailable` 帧后结束流；`sender.closed()` 会唤醒并释放 producer，慢 client 与立即断连均保持任务及内存有界 | `crates/orion-server/src/sse.rs`、`scripts/deploy/check-streaming.sh failure`，5/5 通过 |
| 真实 SSE client 断连后重新连接收到 keepalive，没有业务事件，资源与测试基础设施完成清理 | RUN_ID `prd-55-20261101t131801z` |
| fmt、Clippy、workspace、black-box、整合与证据检查通过；`production_bootstrap` 31/31、`production_healthcheck` 1/1 | RUN_ID `p55-int-20261101t132440z` |
| 实现提交 `94451329c4756737f2c8ecf900eb2c24fb1eb84a` 的远端 orion2 CI 为 completed/success | [CI run 41311821505](https://github.com/gitmono-dev/orion2/actions/runs/41311821505) |

**Acceptance criteria:**

- [x] 15 秒 gap timeout 输出 `unavailable`。
- [x] 满载缺 next 输出 `unavailable`。
- [x] lagged 输出 `unavailable`。
- [x] 缺口失败后关闭流。
- [x] 慢 client 释放 upstream 任务。
- [x] 客户端断连释放 upstream 任务。
- [x] 清理后的任务与内存保持有界。

**Verification:**

- [x] `export RUN_ID="prd-55-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd55_` 退出码 0 且 prd55_* passed >= 1。
- [x] `export RUN_ID="prd-55-stream-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/check-streaming.sh failure` 退出码 0 并验证关闭与清理。

**Full-suite trigger:** T-5：SSE 缺口失败与清理。

**Dependencies:** PRD-08、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/sse.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/deploy/check-streaming.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确缺口失败与清理，不改变错误帧契约。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅关闭本测试连接与任务。

**Security and privacy:** 错误帧不携带 secret 或正文。

**Performance budget:** 缺口 timeout 为 15 秒，清理后无后台任务残留。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=SSE 缺口失败与断连清理; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-08,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-08; release=independent; split-from=PRD-08; exception=N/A`

### Task PRD-56: WS 协议心跳与超时

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 用 WS 协议 Ping/Pong 维护空闲连接，在 Pong 超时与断连时关闭 upstream，不借协议心跳续租。

**Out of scope:** outbound 饱和由 PRD-22 承接；业务续租由 PRD-48 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| idle 每 5 秒发送空 payload 协议 Ping，匹配的空 Pong 清除等待；未回 Pong 10 秒后关闭 upstream；不调用业务 heartbeat，proxy 为 60 秒 | `crates/orion-server/src/ws.rs`、`deploy/nginx.conf`、`scripts/deploy/check-streaming.sh heartbeat` |
| 真实 WS 两轮 Ping/Pong 并跨过一个原 Pong deadline 后仍连接，协议帧不更新 session heartbeat；disconnect 与 Pong timeout 前后 lease status/expires_at 不变 | RUN_ID `prd-56-20261101t143513z` |
| heartbeat 结构检查与真实 WS 验收 1/1 通过，测试资源完成清理 | RUN_ID `prd-56-stream-20261101t143805z` |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow 与 proxy 检查通过；`production_bootstrap` 33/33、`production_healthcheck` 1/1 | RUN_ID `p56-int-20261101t144104z` |
| 实现提交 `c996c7cc06e644ac164f0e8ae44f2ea0904da834` 的远端 orion2 CI 为 completed/success | [CI run 41318271426](https://github.com/gitmono-dev/orion2/actions/runs/41318271426) |

**Acceptance criteria:**

- [x] idle 时发送协议 Ping。
- [x] 客户端 Pong 维持协议连接。
- [x] 协议 Ping/Pong 不写业务 `WsMessage::Heartbeat`。
- [x] Pong 超时关闭 upstream 任务。
- [x] 客户端断连不更新 lease。
- [x] proxy 超时与协议心跳周期相容。

**Verification:**

- [x] `export RUN_ID="prd-56-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd56_` 退出码 0 且 prd56_* passed >= 1。
- [x] `export RUN_ID="prd-56-stream-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/check-streaming.sh heartbeat` 退出码 0 并验证超时与断连。

**Full-suite trigger:** T-5：WS 协议心跳与超时。

**Dependencies:** PRD-22、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`deploy/nginx.conf`、`scripts/deploy/check-streaming.sh`、`scripts/deploy/check-proxy.py`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确协议心跳不续租，不新增业务消息。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅关闭本测试连接。

**Security and privacy:** 心跳不包含 token、payload 或签名 URL。

**Performance budget:** 心跳与超时均有界，慢 client 不保留后台任务。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=WS 协议心跳与超时; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=3; prod-files=3; scope=M; deps=PRD-22,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-22; release=independent; split-from=PRD-22; exception=N/A`

### Task PRD-57: 运行期依赖故障与 janitor 退避

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 区分普通 pool/S3 临时故障与锁连接失效，分别执行 readiness 503、恢复、fail-closed 退出和 janitor 有界退避。

**Out of scope:** readiness endpoint 与 probe 由 PRD-09 承接；staging 故障演练由 PRD-16 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| janitor 单次 tick 最多 2 秒，失败按 100ms 指数退避至最多 5 秒，成功重置；不创建额外任务，不再因一般依赖错误退出 | `crates/orion-server/src/janitor.rs`、退避单元测试 1/1 |
| 真实 pool/S3 故障使 ready 为 503、health 保持 200，恢复后自动 ready 且 server 不退出 | RUN_ID `prd-57-20261101t153830z`，focused 3/3 |
| 锁连接失效关闭 listener 并有界非零退出；无效 pool 配置在 bind 前拒绝；内部 ready 与 proxy 404 通过 | RUN_ID `prd-57-20261101t153830z`、`prd-57-proxy-20261101t153846z` |
| fmt、Clippy、workspace、black-box、整合、隔离、证据、workflow 与 proxy 检查通过；`production_bootstrap` 38/38、`production_healthcheck` 1/1 | RUN_ID `p57-int-20261101t153949z` |
| 实现提交 `0f6b8a7f59e083d32ff9ff329b8c87999e094a9e` 的远端 orion2 CI 为 completed/success | [CI run 41323229666](https://github.com/gitmono-dev/orion2/actions/runs/41323229666) |

**Acceptance criteria:**

- [x] 普通 pool 临时故障使 ready 返回 503。
- [x] S3 临时故障使 ready 返回 503。
- [x] 普通依赖恢复后自动 ready。
- [x] 锁连接失效关闭 listener。
- [x] 锁连接失效后有界非零退出。
- [x] janitor 对临时故障有界退避。
- [x] 不可恢复配置错误 fail-closed。

**Verification:**

- [x] `export RUN_ID="prd-57-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd57_` 退出码 0 且 prd57_* passed >= 1。
- [x] `export RUN_ID="prd-57-proxy-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh` 退出码 0 并验证内部 ready 与 proxy 404。

**Full-suite trigger:** T-1：运行期依赖故障语义。

**Dependencies:** PRD-09、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/lib.rs`、`http.rs`、`janitor.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确临时故障与失锁的区别，不改变错误 DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：故障进程有界退出，不删除业务数据。

**Security and privacy:** 诊断不输出连接串、token 或正文。

**Performance budget:** 退避与退出均有界，不在故障时创建额外任务。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=运行期依赖故障与 janitor 退避; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=3; scope=M; deps=PRD-09,DEP-02; writeset=序列化于 PRD-09; release=independent; split-from=PRD-09; exception=N/A`

### Task PRD-58: staging WS 协议闭环

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 让 staging-worker 经 TLS proxy 完成 register、ack、output、target-status 与 complete，并保证队列、清理与日志有界。

**Out of scope:** TLS/JWT/依赖配置由 PRD-20 承接；续租与重连由 PRD-48 承接；不执行真实 Buck2。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 真實 caller 建立單一目標任務後，客戶端依序完成 register、ack、output、target-status 與 complete；attempt 為 succeeded、target 為 success、committed sequence 為 1 且 log 為 complete | RUN_ID `prd-58-20261102t054330z`、`prd-58-worker-20261102t054414z` |
| WS frame/message/write buffer 與任務數均有界，socket 與子進程完成清理；client/server logs 不含 token、私密入口或 output 正文，多模式 role/database/bucket/access key/policy 互相隔離 | `crates/orion-test-support/src/bin/staging-worker.rs`、`scripts/deploy/staging-worker-smoke.sh` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1、`staging_worker` 2/2 | RUN_ID `p58-int-20261102t054454z` |
| 實作提交 `86236bbe3beefa70e9500f72674f74e1d837cdf2` 的遠端 orion2 CI 為 completed/success | [CI run 41396809725](https://github.com/gitmono-dev/orion2/actions/runs/41396809725) |

**Acceptance criteria:**

- [x] 客户端实际完成 register。
- [x] 客户端实际完成 ack。
- [x] 客户端实际写入 output。
- [x] 客户端实际写入 target-status。
- [x] 客户端实际完成 complete。
- [x] WS 队列始终有界。
- [x] 退出关闭 socket 与子进程。
- [x] 日志不含 token 或正文。

**Verification:**

- [x] `export RUN_ID="prd-58-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh cargo test -p orion-test-support --test staging_worker -- --ignored --test-threads=1 prd58_` 退出码 0 且 prd58_* passed >= 1。
- [x] `export RUN_ID="prd-58-worker-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh protocol` 退出码 0 并完成实际协议闭环。

**Full-suite trigger:** T-5：staging WS 协议闭环。

**Dependencies:** PRD-20、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-test-support/src/bin/staging-worker.rs`、`crates/orion-test-support/tests/staging_worker.rs`、`scripts/deploy/staging-worker-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确真实协议闭环，不新增 DTO 或生产 runner。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅清理本次 RUN_ID 资源。

**Security and privacy:** 不输出 token、payload 或签名 URL。

**Performance budget:** 队列、task/log 数和超时均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging WS 协议闭环; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-20,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-20; release=independent; split-from=PRD-20; exception=N/A`

### Task FIX-01: worker session 清理失败后的恢复

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** PRD-48 的执行期隔离故障注入发现断连后的数据库清理失败会使旧 session 阻挡重连。该服务端修复超出 PRD-48 的 staging 客户端行为轴，按 ER-10 增设本卡；原有自发重连失败的原因仍未知。

**Out of scope:** 不改变 lease 协议或确认先前自发失败的根因；不执行发布、部署或环境操作。

**Current evidence:** 本地故障注入、延迟提交竞态、容量与兼容性验证见下方「实施证据汇总」；实现提交 `480d68aa32fb1e06f5b0480cb5a084bab0ea9ed5` 的最终完整差异经 Codex 审查 PASS，其精确提交 CI 全部成功。该修复不能证明此前自发重连失败的根因。

**Acceptance criteria:**

- [x] 活跃 worker 的重复注册不能取代现有连接。
- [x] 断连清理数据库失败时保留待恢复的 session 身份。
- [x] 数据库恢复后的重连恢复原 assignment 而不改变其 lease。
- [x] 提交超时后仍可能完成的数据库事务受到 session 身份与事务锁保护。
- [x] 旧 session 的延迟清理不能断开或移除替代连接。
- [x] 待清理 session 不对任务分发可见。
- [x] 待处理登记达到门槛后，数据库恢复时可回收待清理项。
- [x] 达到门槛时的回收不会移除活跃连接。

**Verification:**

- [x] `cargo test -p orion-server --lib ws::tests:: -- --test-threads=1` 成功且实际通过数大于零。
- [x] `export RUN_ID="fix01-cap-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --lib -- --ignored --exact ws::tests::prd56_pending_capacity_recovers_after_database_cleanup_failure` 成功且实际通过数为 1。
- [x] `export RUN_ID="fix01-race-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd56_reconnect_` 成功且实际通过数为 2。
- [x] `export RUN_ID="fix01-old-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --lib -- --ignored --exact ws::tests::stale_disconnect_does_not_disconnect_new_database_session` 成功且实际通过数为 1。
- [x] `export RUN_ID="fix01-heart-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --exact prd56_protocol_heartbeat_and_timeout` 成功且实际通过数为 1。

**Full-suite trigger:** T-4、T-5：CI 整合入口和 WS 恢复行为。

**Dependencies:** PRD-58、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/ws.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/ci/run-integration.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档说明待清理 session、限时、恢复门槛和单实例前提；业务消息与 lease 协议不变。

**Rollback mode:** revert

**Migration and rollback:** N/A：不修改 schema；隔离测试清理其 RUN_ID 资源。

**Security and privacy:** 回归测试不输出凭证、payload 或私有地址。

**Performance budget:** session 锁等待与数据库操作各限时两秒；每次达到待处理门槛的登记最多尝试回收一个待清理项，不对活跃 worker 引入新的总数上限。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=worker session 清理失败恢复; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=5/8; landing=3; prod-files=2; scope=M; deps=PRD-58,DEP-02; writeset=序列化于 PRD-48; release=independent; split-from=PRD-48; exception=N/A`

### Task PRD-48: staging 业务续租与重连

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 让长任务每 20 秒以业务 `WsMessage::Heartbeat` 续租，并在有界重连后恢复，不把协议 Ping/Pong 当续租。

**阻断处置:** 先前完整整合中 `prd48_` 曾达到重连上限。保留输出与当前时序比对显示，失败时间与故意重启代理、worker 断线后的重连窗口相符，与 worker 连接在重启前已断开的情形不符。该窗口内有两种机制可产生同一主要错误：旧 5 次、100ms 预算被约 0.5 秒以上的代理不可用耗尽，已在未修改的基线来源复现该错误，现由两秒延迟修订处理；断连清理失败使旧 session 保持 connected、重连收到 conflict，已在基线服务端复现，旧客户端代码会把每次拒绝计为失败尝试直至达到上限（此步由代码确认，未端到端复现），现由 FIX-01 修复。据此登记为基线可复现机制均已修复的既有间歇失败；不宣称原单次失败的确切根因，也不排除未知机制，修订后每次失败尝试输出固定阶段诊断。依据、量测与限制见实施证据汇总。下游已完成卡保留历史实现与 CI 记录；处置提交的最终完整差异审查与精确提交 CI 已通过，M1 所列卡均已完成。

**Out of scope:** 基础 WS 协议闭环由 PRD-58 承接；真实 runner 由 PT-05 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 45 秒長任務在前 12 秒證明 Ping/Pong 不改變 lease，20 秒業務 heartbeat 延長 lease；受控 proxy 重啟後客戶端核對原任務、attempt 與 lease 並完成。當時資料庫查詢只篩選原 lease ID，不能排除同一 attempt 的其他 lease 行 | RUN_ID `prd-48-20261102t070012z`、`prd-48-worker-20261102t065847z`；原測試未完整驗證租約唯一性 |
| 初版修訂在同一查詢快照統計該 attempt 的所有 lease 與原 lease ID，正常重連通過；在替換 session 已存在時注入額外 expired lease，檢查拒絕 | RUN_ID `p48-leasecheck-20261106t0906z`、`p48-dupe-20261106t0913z`；均為隔離測試，臨時資源已清理。其後檢查移至任務完成狀態驗證之後，須重新驗證 |
| 計數移至任務完成狀態驗證之後，隔離正例通過；注入額外 lease 的負例在原 lease 和替換 session 均存在時被拒絕，修訂後完整整合通過 | RUN_ID `p48-postcheck-20261106t0944z`、`p48-post-dupe-20261106t0945z`、`p48-post-int-20261106t0949z`；租約斷言部分檢查點的最終審查和精確提交 CI 見實施證據匯總，不代表本卡完成 |
| 一次真實整合中的重連上限失敗仍未找到根因；靜態檢查另發現 session 清理失敗可能阻擋重連 | RUN_ID `p93-offline-20261106t0726z`；詳見下方實施證據匯總；未證明兩者有因果關係 |
| 受控代理停機至少兩秒，舊的五次 100ms 設定耗盡；一秒延遲的中間修訂恢復原任務與唯一 lease，非白名單診斷未輸出 | RUN_ID `p48-before2-20261106t130510z`、`p48-final-20261106t130838z`；隨後根據 Codex 預審修訂為兩秒延遲，不能推斷先前自發失敗的原因 |
| 兩秒延遲修訂在代理停止至少兩秒並額外延遲啟動三秒後恢復原 assignment，租約唯一性與診斷過濾檢查通過；直接 smoke 的伺服器啟動失敗不再轉印原始日誌 | RUN_ID `p48-slowstart-20261106t133239z`、`p48-privacy2-20261106t140418z-c19b`、`p48-directfinal-20261106t140531z-65e8`；這些測試執行時為本機未提交修訂，後續完整整合與複審見實施證據匯總，不代表本卡完成 |
| 重連上限為 5 次、100ms 間隔、每次 10 秒有界等待；WS buffer 有界，相同 active task 的冪等重送未報錯，三模式測試 3/3 通過 | RUN_ID `prd-48-modes-20261102t070140z`；歷史 reconnect 查詢未排除其他 lease 行 |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 39/39、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p48-int-20261102t070321z` |
| 實作提交 `a687fd6affd4efe8cdb588fe2645dc640fa28bcb` 的遠端 orion2 CI 為 completed/success | [CI run 41405038194](https://github.com/gitmono-dev/orion2/actions/runs/41405038194) |
| 原失敗輸出顯示 secure 測試先通過、`prd48_` 達到重連上限、`prd58_` 因 mutex poison 失敗，三項共 41.88 秒；secure 單獨約 2.5 秒，故 `prd48_` 約 39.4 秒。當前直接 smoke 的續租標記約在 24.6–24.8 秒，重啟前固定等待 3 秒，代理收到 SIGQUIT 後約 10.07 秒經 SIGKILL 才退出，推斷 nginx 期間保留 WebSocket；按 worker 重啟時仍連線、舊設定約 0.5 秒耗盡推算約 38.2–38.4 秒（未計失敗後清理），與觀察相差約 1 秒；若重啟前已退出，按 nginx 無連線時收到 SIGQUIT 即退出推算約 28 秒，相差約 11 秒，同一映像無連線時 128.1–154.2 毫秒即退出 | RUN_ID 前綴 `p48-t20-`、`p48-tl-`（2026-11-06 23:32–23:37 UTC）及 `p48-quit-20261107t001912z`；原輸出只以固定行讀取，量測原始日誌提取後已刪除；只定位失敗窗口，不能區分代理恢復延遲與伺服器拒絕，也不是根因證明 |
| 五次直接 reconnect smoke 的代理重啟均先發 SIGQUIT，約 10.06–10.08 秒後經 SIGKILL 退出；容器退出至埠重新監聽 92.0–97.4 毫秒，在舊 5 次、100ms 約 0.5 秒預算內；現行首次重試在兩秒後，五次約涵蓋 10 秒 | RUN_ID `p48-window-20261106t232557z-1` 至 `p48-window-20261106t233048z-5`；本機正常負載，5/5 通過且無殘留；不代表原整合當時的負載 |
| 提交 `b4fd904` 的乾淨工作樹上 `prd48_` 連續 10 次均 2 passed、0 failed；兩條 Verification、工作區檢查與完整整合通過，`staging_worker` 4/4 | RUN_ID `p48-repeat-20261106t230106z-1` 至 `p48-repeat-20261106t231200z-10`、`prd-48-20261106t234100z`、`prd-48-worker-20261106t234212z`、`p48-gate-20261106t234425z`；後續綠燈本身不證明原失敗已修復，處置依據見實施證據匯總 |
| 處置提交 `4645fac352e8235835427a7aa61923b876b9c256` 的最終完整差異經 Codex 審查 PASS，無實質 P0/P1/P2，提交與審查快照一致；該提交的遠端 orion2 CI 為 completed/success | Codex `01a1b364-5f8d-7610-8171-fb73443eac97`；[CI run 42318444698](https://github.com/gitmono-dev/orion2/actions/runs/42318444698)；不證明原單次失敗的確切根因 |

**Acceptance criteria:**

- [x] 长任务每 20 秒发送业务 heartbeat 续租。
- [x] 协议 Ping/Pong 不延长业务 lease。
- [x] WS 重连在配置上限内完成；FIX-01 已修复独立复现的 session 清理缺陷，历史自发整合失败已登记为基线可复现机制均已修复的既有间歇失败，根因未定，依据见实施证据汇总。
- [x] 重连后的续租不产生重复 lease 行；修订的离线验证、限定范围复审、精确提交 CI 与当前 Verification 均已通过。
- [x] 重连后的 WS 队列保持有界。

**Verification:**

- [x] `export RUN_ID="prd-48-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh cargo test -p orion-test-support --test staging_worker -- --ignored --test-threads=1 prd48_` 退出码 0 且 prd48_* passed >= 1。
- [x] `export RUN_ID="prd-48-worker-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh reconnect` 退出码 0 并验证续租与重连。

**Full-suite trigger:** T-5：staging 业务续租与重连。

**Dependencies:** PRD-58、FIX-01、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-test-support/src/bin/staging-worker.rs`、`crates/orion-test-support/tests/staging_worker.rs`、`scripts/deploy/staging-worker-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确业务续租与协议心跳的区别，不改变 DTO。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅清理本次 RUN_ID 资源。

**Security and privacy:** 不输出 token、payload 或签名 URL。

**Performance budget:** 20 秒业务 heartbeat，重连次数、队列与超时均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 业务续租与重连; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-58,FIX-01,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-58; release=independent; split-from=PRD-20; exception=N/A`

### Task PRD-59: 本地测试 trust profile 与资源隔离验收

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在本地隔离测试栈验证 RUN_ID 对 PostgreSQL database、RustFS bucket/prefix 的隔离，测试存储身份的最小权限与匿名访问拒绝，并证明 staging/test 与 production-like test JWT profile 双向互不接受。production-like 只是在测试进程中使用独立 issuer/audience/HMAC fixture，不是实际 production 配置、host 或环境。

**Out of scope:** 不创建 staging 或 production 部署、持久 namespace、hostname、私网入口或凭证；不访问 GitHub/Actions、registry、远端服务、production 或 Mega 数据；staging-worker 协议由 PRD-15 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 每个测试 RUN_ID 派生独立 database、bucket 和 object prefix | `scripts/test-infra/common.sh::derived_names`、`docker-compose.test.yml` |
| 两个 RUN_ID 并行的 DB/object sentinel、A 清理后 B 保持、A 重建和故障清理已有可执行验证 | `scripts/test-infra/isolation-test.sh`；本地 integration aggregate 调用该脚本 |
| 本机 integration 已验证 RUN_ID storage 最小权限与匿名拒绝，并用独立 test-only JWT 验证 staging/test 与 production-like profile 双向互拒 | `crates/orion-server/tests/production_bootstrap.rs::prd04_private_bootstrap_enforces_least_privilege`、`prd19_production_trust_rejects_test_and_invalid_tokens`；RUN_ID `prd-59-test-20261109t113404z` |
| config fixture 已断言两个 trust profile 的 listen/database/HMAC/bucket/storage credential/issuer/audience 均不同 | `crates/orion-server/src/config.rs::tests::prd19_staging_and_production_configuration_is_isolated` |

**Acceptance criteria:**

- [x] 两个 RUN_ID 派生不同的测试 DB、RustFS bucket 与 object prefix；隔离 fixture 证明 A/B sentinel 不交叉，删除或重建 A 不改变 B，所有 RUN_ID resources 最终清理。
- [x] 本地 per-run storage bootstrap 的 service identity 只能访问明确的 service object prefixes，且匿名 PUT、LIST、GET 全部返回 401/403。
- [x] staging/test 与 production-like test config 的 listen/database/HMAC/bucket/storage credentials/issuer/audience 各不相同；这些只在测试内存与 RUN_ID fixture 中出现。
- [x] staging/test JWT 在 production-like test server 上因 issuer/audience/HMAC trust 不匹配而拒绝；该 server 只由隔离测试 fixture 启动。
- [x] production-like test JWT 在 staging/test server 上因 HMAC trust 不匹配而拒绝；不得把 profile 名称解释为有真实 production 环境。
- [x] 文档明确本卡只验证本地 RUN_ID isolation 与 test-only trust fixtures；test Compose 的 RustFS unsafe bypass 只属于本地测试拓扑，不作为生产配置结论。
- [x] 本卡的 service tests 由现有 `scripts/ci/run-integration.sh` 执行，失败时退出非零并清理本 RUN_ID Compose、volume、network 与目录。

**Verification:**

- [x] `cargo test -p orion-server --lib config::tests::prd19_staging_and_production_configuration_is_isolated` 通过，验证两个逻辑 test profile 的全部独立配置字段。
- [x] 用全新 RUN_ID 调用 `scripts/ci/run-integration.sh`；`isolation-test.sh`、`production_bootstrap`（包括匿名拒绝与双向 trust profile 用例）全部通过，collect/check evidence 为 `evidence ok`，RUN_ID 与 Docker resources 清理。
- [x] `bash -n scripts/test-infra/isolation-test.sh` 与 `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0；命令均为本地执行，没有 production/remote 调用。
- [x] 运维文档内部链接可解析（本次新增说明无相对链接），`libra diff --check` 通过；只修改本地测试说明与计划，不改部署配置。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 全部通过；workspace ignored service tests 仍由本地 integration runner 实际执行。

**Full-suite trigger:** T-5：本地测试 namespace 隔离、匿名访问与双向 trust profile；workspace gates 与 service integration 均适用。

**Dependencies:** PRD-13、DEP-02

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/tests/production_bootstrap.rs`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/staging.md` 记录本地 RUN_ID namespace 隔离、test-only trust profile、匿名拒绝测试与非 production 结论；不变更 API。

**Rollback mode:** revert

**Migration and rollback:** N/A：只增加测试断言与文档；测试 runner 清除本卡使用的 RUN_ID resources，不写持久部署 namespace。

**Security and privacy:** staging 与 production-like test HMAC、issuer/audience 都为不同的 test-only 值；日志与证据不保存 token、私有地址或 `.env.test`。

**Performance budget:** 复用既有 run-scoped Postgres/RustFS test stack；不引入新的服务、容器或长期资源。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地测试 trust profile 与资源隔离验收; recovery=revert; complete=yes; self-contained=yes; AC=7/7; VER=5/5; landing=1; prod-files=0; scope=S; deps=PRD-13,DEP-02; writeset=local-test-trust-isolation; release=independent; split-from=原 staging/production 部署卡; exception=N/A`

### Task PRD-60: 本地合成写入冻结 fence 与一致性水位

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 使用纯本地、线程并发的 RUN_ID fixture 验证一致性冻结顺序：先停止新写入与 janitor 操作准入并关闭模拟 listener，再 drain 已准入的合成事务，最后关闭模拟写入连接并原子记录全局 DB watermark 与每个 attempt 的 committed sequence。1 GiB 只作为逻辑 payload 字节数参与预算，不生成、读取或复制正文，也不修改 Orion2/Mega2 的服务运行路径。

**Out of scope:** 不停止或配置真实服务、janitor、listener、数据库连接或对象存储；不访问 production、Mega/Mega2 数据、secret manager、registry、GitHub/Actions 或远端。正文打包由 PRD-14 承接；冻结超时与备份失败后的解冻行为由 PRD-61 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地 RUN_ID 冻结 fence、一致性水位与逐 attempt sequence fixture 已实现并接入 aggregate，7/7 专属测试通过 | `scripts/test-infra/local_backup_freeze.py`、`scripts/test-infra/test_local_backup_freeze.py`、`scripts/ci/run-integration.sh`；最终 RUN_ID `prd-60-final-20261109t1400z` |

**Acceptance criteria:**

- [x] 对有效 RUN_ID，进入冻结时原子关闭模拟 listener、停止新写入和 janitor 操作准入，并拒绝跨 RUN_ID 操作。
- [x] 冻结等待所有已准入的合成写入与 janitor 操作结束；在途写入可提交并计入 cut，未完成前不得产出快照。
- [x] drain 完成后关闭模拟写入连接；快照的全局 DB watermark 等于 cut 上最后一次已提交事务。
- [x] 快照精确记录每个 attempt 的最后一个 committed sequence，不含被拒绝或未提交操作。
- [x] 快照不可变且与原 RUN_ID 绑定；冻结后新的写入和 janitor 操作均 fail closed。
- [x] 1 GiB 以逻辑字节数通过 fixture，不分配或落盘正文 payload。
- [x] 1 GiB 逻辑负载下的本地冻结与 watermark 计算小于 15 分钟。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_backup_freeze.py` 通过并覆盖准入关闭、在途写入 drain、listener/连接顺序、全局 watermark、逐 attempt sequence、RUN_ID 隔离、冻结后拒绝及 1 GiB metadata-only budget；7/7 通过。
- [x] `python3 -m py_compile scripts/test-infra/local_backup_freeze.py scripts/test-infra/test_local_backup_freeze.py`、`bash -n scripts/ci/run-integration.sh`、本地 33 项 command-contract 与 `libra diff --check` 均退出 0；`backup-restore.md` 链接均可解析。
- [x] 全新本地 RUN_ID `prd-60-final-20261109t1400z` 下运行 `scripts/ci/run-integration.sh`、`collect-evidence.sh` 与 `check-evidence.sh`；fixture 实际执行，33 组/284 passed/0 failed/0 ignored，`evidence ok`、`assert-cleaned.sh` 通过，RUN_ID/Compose/volume/network 资源均清理。

**Full-suite trigger:** T-5：写入冻结与一致性水位。

**Dependencies:** PRD-32、PRD-36

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_backup_freeze.py`、`scripts/test-infra/test_local_backup_freeze.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/backup-restore.md` 说明 fixture 的 freeze fence、watermark 与边界；不改变服务、API、DTO、Compose 或 production 配置。

**Rollback mode:** revert

**Migration and rollback:** N/A：仅添加 offline fixture 与集成接线，回退该卡文件即可；不写持久 namespace。

**Security and privacy:** fixture 仅含 RUN_ID 与合成序号，不接受正文或凭据参数；状态只存在测试进程内存，不写临时文件、secret 或业务数据。

**Performance budget:** 以 1 GiB 逻辑 payload bytes 模拟输入，禁止分配或落盘 payload；watermark 构造按已提交 attempt 元数据有界运行，目标 <15 分钟。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成写入冻结 fence 与一致性水位; recovery=revert; complete=yes; self-contained=yes; AC=7/7; VER=3/3; landing=1; prod-files=0; scope=S; deps=PRD-32,PRD-36; writeset=local-backup-freeze-fixture; release=independent; split-from=PRD-14; exception=N/A`

### Task PRD-61: RUN_ID 本地备份失败恢复与告警事件

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 对 PRD-14 本地加密备份的失败路径做 RUN_ID fixture 验证：只删除本次未完成或未能认证回读的备份目录；清理成功后恢复该 freeze fixture 的 listener、writer pool、写入与 janitor 准入，并产生一个仅含稳定错误码的内存告警事件。失败产物不得保留 `.complete` 或被当成可恢复备份。

**Out of scope:** 不运行真实 DB/object backup，不连接 production 或外部服务，不调用 production 告警、secret manager、registry、GitHub/Actions 或远端；不写 production deploy 配置。成功备份由 PRD-14 承接；隔离恢复由 PRD-23 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 尝试入口先校验 frozen snapshot、RUN_ID、repository 与唯一 backup ID；失败后只删除本次目标目录，成功清理后恢复当前 fixture 准入并记录固定 reason code | `attempt_encrypted_backup()`、`LocalBackupFreeze.recover_after_failure()` |
| 发布路径返回之前失败、已发布后校验失败均清理当前产物；清理受阻时保持 frozen 且不发告警；同名旧完成备份与邻接 RUN_ID 均保留 | `test_local_encrypted_backup.py` 的 10 项 fixture；A/B RUN_ID 与 cleanup-failure 负例 |
| integration 已有 `local-encrypted-backup-fixtures` 步骤执行扩展后的 suite；只使用本机缓存容器镜像与隔离 RUN_ID | `scripts/ci/run-integration.sh`；RUN_ID `prd-61-final-20261109t1520z` 的 workflow 来源记录为 `local` |

**Acceptance criteria:**

- [x] 只接受当前 RUN_ID 的 frozen snapshot 与合法 backup ID；错误 RUN_ID、快照或目录不得改变状态或触碰相邻 repository。
- [x] 对本次失败产生的 staging、partial 或已发布但验证失败目录做有界、RUN_ID 限定清理；不删除同 repository 的其它完成备份，不遗留本次 `.complete`。
- [x] 清理成功后恢复当前 freeze fixture 的 listener、writer pool、写入和 janitor 准入，状态明确为 `recovered-after-failure`，本次失败仍不作为成功备份。
- [x] 每次恢复仅产生一个内存 `BackupFailureAlert`，字段限于 RUN_ID、backup ID 与固定 reason code；不含 key、正文、secret、绝对路径或外部调用。
- [x] 注入备份开始前、发布后验证失败和 partial 清理路径，并验证 RUN_ID A 的失败恢复不改变 RUN_ID B 的 freeze、repository 或 alert collection。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_encrypted_backup.py` 通过，覆盖开始失败、published backup 验证失败、partial 清理、解冻准入、单一脱敏 alert 及 A/B isolation；10/10 通过。
- [x] PRD-14/PRD-60 focused fixture、`bash -n scripts/ci/run-integration.sh`、本地 33 项 plan command-contract、文档链接与 `libra diff --check` 通过；既有 `local-encrypted-backup-fixtures` aggregate 步骤运行扩展 suite。
- [x] RUN_ID `prd-61-final-20261109t1520z` 下完整本地 integration、`collect-evidence.sh`、`check-evidence.sh` 与六个衍生 RUN_ID `assert-cleaned.sh` 通过；T-5 Cargo fmt、Clippy、`.env.test` workspace tests 和 workspace test-target build 全通过；partial/key/Compose/RUN_ID 资源清理。

**Full-suite trigger:** T-5：备份失败恢复。

**Dependencies:** PRD-14

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_backup_freeze.py`、`scripts/test-infra/local_encrypted_backup.py`、`scripts/test-infra/test_local_encrypted_backup.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `operations/backup-restore.md` 说明本地失败目录清理、freeze 状态恢复与脱敏内存告警事件；不改变服务 API 或 production 运维行为。

**Rollback mode:** revert

**Migration and rollback:** 无持久 namespace；只清理同 RUN_ID 的本次失败目录，回退本卡写集即可。

**Security and privacy:** alert 仅保存 RUN_ID、backup ID 与固定 reason code，不含密钥、明文、secret、绝对路径，也不连接外部告警通道。

**Performance budget:** 限制成员总数与单成员大小沿用 PRD-14；失败只遍历并删除当前尝试目录，不扫描其它 RUN_ID。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=RUN_ID 本地备份失败恢复与告警事件; recovery=revert; complete=yes; self-contained=yes; AC=5/5; VER=3/3; landing=1; prod-files=0; scope=S; deps=PRD-14; writeset=local-encrypted-backup-failure-recovery; release=independent; split-from=原生产备份失败恢复卡; exception=N/A`

### Task PRD-62: RUN_ID 本地 PostgreSQL 恢复角色生命周期

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 仅在本机 RUN_ID 隔离 Postgres test service 中，从单行合成源库生成 custom-format dump，再恢复到本次新建的隔离 target DB。证明短效、非 superuser 的管理身份只用于该测试 service 的建库、建 role、合成 dump 与 ACL 设置；restore role 只能连接 target 并通过 `pg_restore` 写入；恢复后撤销并删除 admin/restore role，runtime role 只保留 target DB 的连接和读取权限。

**Out of scope:** 不连接 production/外部数据库，不恢复 PRD-14 密文或 Mega/Mega2 数据，不写 production deploy 配置，不访问 GitHub/Actions、registry 或远端。对象正文恢复与 RTO 由 PRD-23 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| local integration aggregate 提供按 RUN_ID 隔离的 PostgreSQL test service、资源所有权校验与 teardown | `docker-compose.test.yml`、`scripts/test-infra/common.sh`、`scripts/ci/run-integration.sh` |
| RUN_ID fixture 已用单条合成记录执行 custom-format `pg_dump`/`pg_restore`，并验证目标库读回、角色标志、数据库 ACL、只读权限和退出清理 | `scripts/test-infra/restore-db-lifecycle-smoke.sh`；完整 integration RUN_ID `prd-62-final2-20261109t1840z` |

**Acceptance criteria:**

- [x] RUN_ID 派生的 source、neighbor 与空 target DB 均局限在本次测试 service；短效 admin 具备 CREATEDB/CREATEROLE 但不是 superuser，并由其创建 target。
- [x] restore role 只能连接 target，可在 target 执行恢复；连接 base test DB、source、neighbor、postgres 与 template1 均被拒绝。
- [x] 对一条合成记录执行真实 `pg_dump -Fc` 和 `pg_restore`，恢复后精确读回该记录。
- [x] 恢复后撤销并删除 admin 和 restore role，确认 PostgreSQL role catalog 不再包含两者。
- [x] runtime role 不能创建 DB/role，只能连接新 target；恢复结果由 runtime 身份读取成功，所有非 target DB 连接均被拒绝。
- [x] 成功/失败清理均移除本次 DB、dump、passfile 与临时 role，并将被临时收紧的本机 test DB CONNECT ACL 恢复到原值。

**Verification:**

- [x] `bash -n scripts/test-infra/restore-db-lifecycle-smoke.sh scripts/ci/run-integration.sh`、本地 33 项 plan command-contract、backup-restore 文档相对链接与 `libra diff --check` 通过；本机 fixture 覆盖角色标志、实际恢复、权限拒绝、角色撤销与失败清理。
- [x] 全新 RUN_ID 下 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` 与所有衍生 RUN_ID `assert-cleaned.sh` 通过，专属 fixture 被 aggregate 调用；不下载镜像，不访问远端。
- [x] T-5 Cargo fmt、Clippy、`.env.test` workspace tests 和 workspace test-target build 全通过；成功/失败路径均无剩余 target/source DB、role、dump、passfile 或 secret 文件。

**Full-suite trigger:** T-5：恢复 DB 权限生命周期。

**Dependencies:** PRD-61

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/restore-db-lifecycle-smoke.sh`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `operations/backup-restore.md` 明确该 test-only restore lifecycle 与临时权限回收；不改变 service API 或 production 行为。

**Rollback mode:** compensating

**Migration and rollback:** 仅清理新 RUN_ID DB 与临时角色，不修改原 namespace。

**Security and privacy:** 仅使用单行合成 payload；generated password 仅存在 mode-`0600` 临时 pgpass/SQL 文件且不进入 argv、输出或证据；test fixture 清理后不保留身份或数据库。

**Performance budget:** 每次只生成一个 synthetic table row 和单个 custom dump；按 RUN_ID 清理固定数量的临时 DB/role，不遍历其它 namespace。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=RUN_ID 本地 PostgreSQL 恢复角色生命周期; recovery=compensating; complete=yes; self-contained=yes; AC=6/6; VER=3/3; landing=1; prod-files=0; scope=M; deps=PRD-61; writeset=local-restore-db-lifecycle-fixture; release=independent; split-from=原生产恢复权限卡; exception=N/A`

### Task PRD-74: TTL 停止后的客户端恢复

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在候选镜像前证明停止超过 lease TTL 后真实 WS 客户端能有界重连，且不伪造完成状态。

**Out of scope:** 重新获锁 fence 与未过期 replay 由 PRD-46 承接；维护静默由 PRD-63 承接；staging 环境故障演练由 PRD-67 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 真實 server 停止超過 60 秒 TTL 後，客戶端實際重連並收到新 lease；舊 lease 的 complete 回覆 `stale_lease`，舊 lease 為 expired 且 attempt 沒有完成時間，不會偽造完成 | RUN_ID `prd-74-20261102t080611z`、`prd-74-worker-20261102t081241z` |
| staging 客戶端在停機期間以一般有界錯誤退出，server 超過 TTL 重啟後以真實 TLS 建立新連線；client/server logs 不含 token 或 payload，未完成狀態保留 | `scripts/deploy/staging-worker-smoke.sh` recovery |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p74-int-20261102t081433z` |
| 實作提交 `b803ad5c6a367565917898366692b214e32265ef` 的遠端 orion2 CI 為 completed/success | [CI run 41413140603](https://github.com/gitmono-dev/orion2/actions/runs/41413140603) |

**Acceptance criteria:**

- [x] 停止超过 lease TTL 后，真实 WS 客户端在有界时间内实际重连。
- [x] 已过期的 attempt 不因重连或恢复而伪造完成状态。

**Verification:**

- [x] `export RUN_ID="prd-74-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/test-infra/with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd74_` 退出码 0 且 prd74_* passed >= 1，分别覆盖 TTL 停止重连与过期完成拒绝。
- [x] `export RUN_ID="prd-74-worker-$(date -u +%Y%m%dt%H%M%Sz)" && cargo build -p orion-server --bin orion-server && export ORION_SERVER_BIN="${PWD}/target/debug/orion-server" && scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh recovery` 退出码 0，验证真实 WS 客户端 TTL 停止重连与不伪造完成。

**Full-suite trigger:** T-1：TTL 停止后的客户端恢复。

**Dependencies:** PRD-46、PRD-48、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `crates/orion-server/src/lib.rs`、`crates/orion-server/tests/production_bootstrap.rs`、`scripts/deploy/staging-worker-smoke.sh`、`docs/operations/server.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维文档明确 TTL 停止后的客户端恢复；fence/replay 由 PRD-46 文档化，不改变备份静默。

**Rollback mode:** compensating

**Migration and rollback:** 本卡必须在 PRD-11 候选前完成；恢复失败停止候选并保留未完成任务。后续运行时缺陷只能由镜像前新运行卡修复并发布新 candidate。

**Security and privacy:** 重连与恢复诊断不包含 token、payload 或连接凭证。

**Performance budget:** 重连有界，只处理 TTL 停止场景，不重复全量 lease replay。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=TTL 停止客户端恢复; recovery=compensating; complete=yes; self-contained=yes; AC=2/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-46,PRD-48,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-48; release=independent; split-from=PRD-63; exception=N/A`

### Task PRD-63: 本地维护静默与告警失败继续备份

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在不调用 systemd、生产脚本或 Alertmanager 的本地 Python fixture 中，模拟备份前对两类指定合成告警建立最多 20 分钟的静默，并以 fake clock 验证到期。告警服务 stub 不可用时，fixture 将 informational failure counter 以原子 textfile 快照写入本次 RUN_ID 临时目录、记录固定脱敏失败事件，并仍执行合成备份 callback。`ORION_TEST_SILENCE_SECONDS` 仅在 `ORION_SMOKE=1` 且 RUN_ID 合法时由该 fixture 接受 1 至 1200 秒的 override。

**Out of scope:** 不改 `deploy/`、`scripts/deploy/` 中的生产路径，不连接任何 Alertmanager 或外部服务，不验证 systemd 或生产 RPO。lease 恢复由 PRD-74 承接；timer 与备份年龄语义由 PRD-28 承接；staging 故障演练由 PRD-67 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-23 已完成 RUN_ID 本地加密备份恢复；维护静默与告警服务失败必须保持本地备份路径可继续 | PRD-23 本地恢复 fixture；本卡只验证合成 callback |
| 现有 monitor textfile publisher 使用同目录临时文件与原子 rename；本卡独立验证 RUN_ID 隔离的 counter 快照 | `scripts/deploy/monitor.sh` 的 `publish` mode（只读参考，不在本卡调用或修改） |
| `prd-63-focused-final-20261109t1825z` 专属 fixture 10/10 通过；`prd-63-final-20261109t1830z` 完整 integration 退出 0，包含 1 GiB RTO 22.027 秒、33 组 284 passed/0 failed/0 ignored、`evidence ok` 与 RUN_ID cleanup | `test_local_backup_maintenance.py`、`restore-rto-smoke.py`、本地 integration/evidence/cleanup |

**Acceptance criteria:**

- [x] 本地 silence matcher 仅匹配 `orion_synthetic_readiness_failure` 与 `orion_synthetic_restart_notice`；任何额外告警名均被拒绝。
- [x] fake clock 证明 1200 秒上限、静默在 TTL 到点失效，不等待真实时间。
- [x] `ORION_TEST_SILENCE_SECONDS` override 仅接受 `ORION_SMOKE=1`、合法 RUN_ID 和 1..1200 整数；边界外、缺少 smoke/RUN_ID 均拒绝。
- [x] fixture 只写本次 RUN_ID 的临时目录，不调用 systemd、部署脚本、网络或外部 API。
- [x] stub 服务成功时记录静默状态，不增加 failure counter。
- [x] stub 服务失败时递增 informational counter，并原子发布 `orion_backup_silence_failures_total` textfile 快照。
- [x] 失败事件仅记录 RUN_ID 和固定 reason code；不包含 stub 错误详情，且不记录静默成功。
- [x] stub 服务失败时合成备份 callback 仍恰好执行一次，并返回其结果；即使 informational counter 发布失败也不阻断 callback。

**Verification:**

- [x] `RUN_ID="prd-63-$(date -u +%Y%m%dt%H%M%Sz)" ORION_SMOKE=1 ORION_TEST_SILENCE_SECONDS=1 python3 scripts/test-infra/test_local_backup_maintenance.py` 退出码 0，专属 fixture 覆盖 matcher、expiry、TTL 拒绝、A/B 隔离、原子 counter、脱敏失败事件及 counter publication failure 及 backup continuation（10/10）。
- [x] `python3 -m py_compile scripts/test-infra/local_backup_maintenance.py scripts/test-infra/test_local_backup_maintenance.py`、`bash -n scripts/ci/run-integration.sh`、33 项 plan command-contract、backup-restore 相对链接和 `libra diff --check` 通过；fixture 接入现有本地 integration aggregate。
- [x] T-5 本地门通过：nightly fmt、Clippy、`.env.test` workspace tests、workspace test-target build；完整 `scripts/ci/run-integration.sh` 与 evidence/cleanup 检查通过。

**Full-suite trigger:** T-5：本地维护静默与告警失败 callback 行为 fixture。

**Dependencies:** PRD-23、PRD-74

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_backup_maintenance.py`、`scripts/test-infra/test_local_backup_maintenance.py`、`scripts/ci/run-integration.sh`、`docs/operations/backup-restore.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 备份 runbook 说明纯本地 fake-clock 静默和告警失败继续备份 fixture；不改变部署、服务或外部行为。

**Rollback mode:** revert

**Migration and rollback:** 无外部状态或持久运行状态；fixture 仅使用临时目录，结束时删除。

**Security and privacy:** 不使用 token、production 数据或外部 URL；失败日志只含 RUN_ID 与固定 reason code，不含 stub 错误正文。

**Performance budget:** 使用 fake clock 且不等待；专属 fixture 应在 1 秒内结束。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=RUN_ID local maintenance silence and backup continuation on alert failure; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/3; landing=1; prod-files=0; scope=S; deps=PRD-23,PRD-74; writeset=local-backup-maintenance-fixture; release=independent; split-from=PRD-28; exception=N/A`

### Task PRD-73: 本地合成 operations 記錄唯一選擇 fixture

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在 `scripts/test-infra` 建立純離線 selector fixture，從明確提供的本地合成記錄快照中，按 `component`/`final`、source 與 40 位小寫 source head 精確選出唯一 operation ID（範圍為 1..=9223372036854775807）。合成記錄以 `origin=local-build` 與 `display_title="orion2-local-operation mode=<mode> source=<source> head=<sha>"` 表示；透過最多 24 份預先提供的有限快照序列模擬有界等待，不讀取網路或真實構建狀態。

**Out of scope:** 不新增部署 resolver 或修改 release path；不連接 GitHub、Actions、network、registry、production 或外部服務；不讀取憑證、不派發或下載 artifact。維護靜默由 PRD-63 承接；本地等待狀態後續由 PRD-82 重基線；安裝記錄由 PRD-77 承接。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 原計劃的 `resolve-operations-run.sh` 與 GitHub run selection 不屬於目前構建系統設計或執行環境 | 使用者確認 Orion2 配合 Mega2 構建、沒有 production 環境；執行範圍記錄於本文件開頭 |
| 選擇唯一 operation record 的行為仍可在本地測試 fixture 中獨立驗證 | PRD-11/12 的本地 build record 與 bundle fixture；PRD-63 的本地 RUN_ID fixture 慣例 |
| 12/12 專屬案例通過；RUN_ID `prd-73-final-20261109t191927z` 完整 integration、evidence 與清理通過 | `test_local_operations_run_selection.py`、33 組 integration 的 `case_counts.json`、`evidence ok`、主及五個衍生 RUN_ID cleanup |

**Acceptance criteria:**

- [x] 空記錄快照集合 fail-closed。
- [x] 多個完全匹配的本地記錄 fail-closed，即使記錄 ID 相同也不得任選。
- [x] `display_title` 的 mode 與請求 `component`/`final` 不符時不被選擇。
- [x] `display_title` 的 source 或 source head 與請求不符時不被選擇。
- [x] 精確匹配的記錄若 operation ID 不在 1..=9223372036854775807 內（含 bool、零、負數、字串與超出上限）則 fail-closed。
- [x] `origin` 不是 `local-build` 的記錄永不被選擇。
- [x] 最多 24 份有限快照全部讀完仍沒有唯一匹配時，以穩定失敗結果結束；fixture 不 sleep、不輪詢外部服務。
- [x] 唯一精確匹配的 `local-build` 記錄回傳一個正整數 operation ID。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_run_selection.py` 退出碼 0，12/12 案例覆蓋空集、重複匹配、mode/source/head/id/origin 拒絕、有界耗盡及正例。
- [x] `python3 -m py_compile scripts/test-infra/local_operations_run_selection.py scripts/test-infra/test_local_operations_run_selection.py`、`bash -n scripts/ci/run-integration.sh`、33 項 plan command-contract 與 `libra diff --check` 通過；fixture 接入本地 integration aggregate。
- [x] T-4 本地門通過：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得訪問網路或外部服務。RUN_ID `prd-73-final-20261109t191927z` 的 33 組共 284 passed/0 failed/0 ignored，`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4，1 GiB local restore RTO 35.636 秒，`evidence ok`；主及五個衍生 RUN_ID cleanup 均通過。Cargo T-4 gates exit 0。

**Full-suite trigger:** T-4：新增 `scripts/test-infra` fixture 並接入 `scripts/ci`。

**Dependencies:** PRD-63

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_run_selection.py`、`scripts/test-infra/test_local_operations_run_selection.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件證據匯總

**Release write set:** N/A

**Files likely touched:** 上列寫集

**Docs and compatibility impact:** N/A：純測試 fixture，不改公開 API、release 操作或生產/部署行為。

**Rollback mode:** revert

**Migration and rollback:** N/A：fixture 僅讀取記憶體內合成快照，不建立外部或持久狀態。

**Security and privacy:** 不使用 token、私有地址、production 資料或外部 URL；測試輸入完全合成。

**Performance budget:** 純記憶體有限快照，不 sleep；測試在 1 秒內完成。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成 operations 記錄的唯一選擇; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-63; writeset=local-operations-run-selection; release=independent; split-from=PRD-37; exception=N/A`

### Task PRD-82: 本地合成 operations queued/running 有界等待 fixture

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 扩展 PRD-73 的本地合成 operations 记录，新增 `queued`、`running`、`completed` 状态等待 fixture。对 `queued` 与 `running` 分别从预先提供的最多 24 份内存快照中等待唯一匹配记录；只有观察到请求的确切状态才返回 operation ID，两个状态均不表示 completed 或成功。等待使用有限快照，不睡眠、不轮询服务。

**Out of scope:** 不新增部署 resolver 或修改 release path；不连接 GitHub、Actions、network、registry、production 或外部服务；不读取凭证或下载 artifact。唯一记录选择由已完成的 PRD-73 承接；completed 结果与后续本地 build-record 校验由 PRD-77 重基线承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 原计划的 GitHub queued/in_progress run wait 不属于目前构建系统设计或执行环境 | 使用者确认 Orion2 配合 Mega2 构建、没有 production 环境；执行范围记录于本文件开头 |
| 本地唯一 operations 记录选择已有明确输入与 fail-closed 行为，可为状态等待 fixture 提供独立匹配基线 | PRD-73 `local_operations_run_selection.py`、12/12 focused tests 与最终本地 integration 证据 |
| 两种状态必须分别观察，不能互相替代，也不能当作完成状态 | 本卡通过有限合成快照独立验证 `queued` 与 `running` 的状态过滤与 operation ID 绑定 |

**Acceptance criteria:**

- [x] `queued` 等待在有限快照中只于出现唯一匹配 `queued` 记录后返回其 operation ID。
- [x] `running` 等待在有限快照中只于出现唯一匹配 `running` 记录后返回其 operation ID。
- [x] `queued` 目标不会把 `running` 或 `completed` 记录当作匹配结果。
- [x] `running` 目标不会把 `queued` 或 `completed` 记录当作匹配结果。
- [x] 同一轮出现多个完全匹配记录时 fail-closed，即使其 ID 相同也不得任取。
- [x] 请求 source/head 与记录不符、非本地 origin 或 malformed title 均不能满足等待。
- [x] 匹配记录的 operation ID 非 1..=9223372036854775807 整数（含 bool、零、负数、字符串与超出上限）时 fail-closed。
- [x] 最多 24 份快照耗尽仍无唯一目标状态时以稳定 timeout 失败结束；不 sleep、不轮询外部服务。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_wait.py` 退出码 0，分别覆盖 queued/running 正例、状态互斥、completed 拒绝、重复匹配、身份与 ID 拒绝及有界耗尽。
- [x] `python3 -m py_compile scripts/test-infra/local_operations_run_selection.py scripts/test-infra/local_operations_wait.py scripts/test-infra/test_local_operations_wait.py`、`bash -n scripts/ci/run-integration.sh`、plan command-contract 与 `libra diff --check` 通过；fixture 接入本地 integration aggregate。
- [x] T-4 本地门通过：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得访问网络或外部服务。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入 `scripts/ci`。

**Dependencies:** PRD-73

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_run_selection.py`、`scripts/test-infra/local_operations_wait.py`、`scripts/test-infra/test_local_operations_wait.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：纯测试 fixture，不改公开 API、release 操作或生产/部署行为。

**Rollback mode:** revert

**Migration and rollback:** N/A：fixture 只读内存合成快照，不创建外部或持久状态。

**Security and privacy:** 不使用 token、私有地址、production 数据或外部 URL；全部输入为合成记录。

**Performance budget:** 最多检查 24 份预载快照，不 sleep；测试在 1 秒内完成。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成 operations queued/running 状态的独立有界等待; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-73; writeset=local-operations-wait-fixture; release=independent; split-from=PRD-77; exception=N/A`

### Task PRD-77: 本地合成 operations 完成状态与记录校验 fixture

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 扩展 PRD-82 的本地合成 operations 快照 fixture，验证 `completed` + `success` 状态以及 source/head 元数据。测试以纯内存输入模拟 `OPERATIONS_SOURCE_SHA` 来源和 installed-record；只在唯一的本地记录同时满足 source、head、state 与 conclusion 时返回其原 operation ID。PRD-73 承接身份唯一选择，PRD-82 承接 queued/running。

**Out of scope:** 不实现或调用部署/release resolver；不连接 GitHub、Actions、network、registry、production 或外部服务；不读取真实 protected Environment、安装文件、凭证或 artifact。此卡只校验纯内存合成记录；唯一选择由 PRD-73、queued/running 状态由 PRD-82 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地 operation 的唯一性、origin、mode/source/head 与 ID 已有 fail-closed 选择基线 | PRD-73 的 `local_operations_run_selection.py` 与专属测试 |
| queued/running 作为不同状态在有限快照中分别验证 | PRD-82 的 `local_operations_wait.py` 与 12/12 专属测试 |
| 当前只需验证 completed-success 与合成 installed-record 元数据，不需要任何外部运行环境 | 使用者确认 Orion2 是 Mega2 构建系统且目前只运行测试环境；本卡只消费内存 fixture |

**Acceptance criteria:**

- [x] 本地唯一 operation 同時符合 PRD-73 的 final/source/head 身份、`completed` state 與 `success` conclusion 時返回原正整數 operation ID。
- [x] `queued`、`running` 等未完成 state 不可被當作 completed-success。
- [x] failure conclusion 必須拒絕。
- [x] cancelled conclusion 必須拒絕。
- [x] synthetic environment-source 模式缺少 `OPERATIONS_SOURCE_SHA` 時 fail-closed；只驗證傳入的記憶體 mapping。
- [x] 非 installed-record 模式缺少明確 final head 時 fail-closed；installed-record fixture 從 record 讀取預期 head。
- [x] installed-record fixture 的 source 與本次請求已確定的 final source 不一致時 fail-closed。
- [x] installed-record fixture 的 head 與實際 final operation record 的 head 不一致時 fail-closed。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_record.py` 退出碼 0，覆蓋 completed-success、queued/running/failure/cancelled 拒絕、source/head 必要條件及 installed-record 不一致拒絕。
- [x] `python3 -m py_compile scripts/test-infra/local_operations_run_selection.py scripts/test-infra/local_operations_wait.py scripts/test-infra/local_operations_record.py scripts/test-infra/test_local_operations_record.py`、`bash -n scripts/ci/run-integration.sh`、plan command-contract 與 `libra diff --check` 通過；PRD-73/82 fixture 重跑通過且本地 integration aggregate 包含本卡 fixture。
- [x] T-4 本地門通過：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得訪問網絡或外部服務。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入 `scripts/ci`。

**Dependencies:** PRD-82

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_record.py`、`scripts/test-infra/test_local_operations_record.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：仅测试 fixture，不修改部署脚本、发布操作、用户文档或公开接口。

**Rollback mode:** revert

**Migration and rollback:** N/A：记录或状态不符不下载、不安装 artifact。

**Security and privacy:** 只消费内存中的合成记录；不访问文件、Environment、凭证、artifact 或外部服务。

**Performance budget:** 最多读取 24 个预载快照，失败状态立即拒绝；不轮询、sleep、下载或安装。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地合成 operations completed-success 与 source/head 元数据校验; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-82; writeset=local-operations-record-validation; release=independent; split-from=PRD-77; exception=N/A`

### Task PRD-79: installer 原子安装与记录

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 实现 bundle 外 `install-operations.sh` 的只读目录安装、ops.env 与 release record 写入、current 原子切换和失败恢复；以独立 rootful checker 验证实际安装行为。

**Out of scope:** 工具来源与写入前守门由 PRD-75 承接；拒绝与 record 失败恢复由 PRD-80 承接；staging/生产 host 执行由 PRD-49 承接；bundle 生成由 PRD-31 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| final bundle 不会自行提供 root 权限、原子 current 或安装记录 | OPS-RELEASE-CONTRACT 的安装边界 |

**Acceptance criteria:**

- [ ] `${ORION_OPS_ROOT}/<deployment_sha>` 安装为 root:root/0755 的只读路径。
- [ ] current 临时链接与 current 位于同一文件系统。
- [ ] 成功安装以原子 rename 更新 current。
- [ ] 失败安装保持旧 current。
- [ ] 回切恢复原 current。
- [ ] `/etc/orion2/ops.env` 以 root:root/0644 原子写入且仅含非敏感路径配置。
- [ ] `operations-release.json` schema 完整包含 source/head/run ID、archive checksum、install_tool_sha、调用路径与 blob ID。
- [ ] 成功写入的 record 与 current 指向的 deployment SHA、实际 final run 完全一致。

**Verification:**

- [ ] `test "$(id -u)" -eq 0 && scripts/deploy/check-installer-install.sh` 退出码 0，在 rootful 临时 root 分别覆盖八类安装结果与成功一致性，trap 清理且不依赖 PRD-49 包装安装行为；record 失败恢复由 PRD-80 验证。
- [ ] `bash -n scripts/deploy/install-operations.sh scripts/deploy/verify-operations.sh scripts/deploy/check-installer-install.sh` 通过；`scripts/ci/run-integration.sh` 包含该 checker 的非 root fixture 门。

**Full-suite trigger:** T-2：installer 原子安装与记录。

**Dependencies:** PRD-31、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/verify-operations.sh`、`scripts/deploy/check-installer-install.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确只读安装树、ops.env、record schema、current 原子切换与失败恢复；不声明 host 已安装。

**Rollback mode:** compensating

**Migration and rollback:** 本卡恢复原 current 与 ops.env，不重写已发布 deployment 目录；record 写入失败的恢复由 PRD-80 验证。

**Security and privacy:** 仅安装显式成员，record 不含 secret、token、私有地址或签名 URL。

**Performance budget:** 安装仅复制显式成员，临时文件与 current 位于同一文件系统，所有操作有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=installer 原子安装与记录; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-31,DEP-PRD-01; writeset=序列化于 PRD-31; release=independent; split-from=PRD-49; exception=N/A`

### Task PRD-75: 安装工具来源与写入前守门

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 交付 `install-operations.sh --check-only` 与 installer 内置写入前守门，比对 HEAD、真实路径和外部提供的预期 blob；PRD-80 最后完成失败恢复并登记最终 `ORION_INSTALLER_BLOB_ID`，供 PRD-49 在自身干净 detached、CI 成功的提交执行。

**Out of scope:** installer 原子安装与成功记录由 PRD-79 承接；写入前拒绝由 PRD-85 承接；拒绝、record 失败恢复与最终 blob 登记由 PRD-80 承接；staging/生产 host 执行由 PRD-49 承接；bundle 生成由 PRD-31 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| CI 成功不证明正在执行的 installer 干净、detached 或字节一致，blob 也不能由 installer 自证 | PRD-79 的 installer 与 OPS-RELEASE-CONTRACT 的 source/tooling checkout |

**Acceptance criteria:**

- [ ] `--check-only` 要求当前 HEAD 等于完整 `INSTALL_TOOL_SHA`，不相等时在任何 host 写入前退出。
- [ ] `--check-only` 要求 HEAD 为 detached，才允许进入后续安装。
- [ ] staged、unstaged 与 untracked 变更组成的完整状态快照必须为空。
- [ ] 调用路径必须是 checkout 内 `scripts/deploy/install-operations.sh` 的 regular non-symlink 文件。
- [ ] 调用文件的 `libra ls-tree` blob ID 必须匹配 `INSTALL_TOOL_SHA` 的树和外部提供的预期 blob，最终由 PRD-80 登记为 `ORION_INSTALLER_BLOB_ID`，不允许 installer 自报期望值。
- [ ] 调用文件内容 SHA-256 必须等于 `libra cat-file` 对该固定 blob 的内容计算结果。
- [ ] installer 在首次 host 写入前以 `check-ci-green.sh` 验证 `INSTALL_TOOL_SHA`，不得只在安装后检查。

**Verification:**

- [ ] `scripts/deploy/check-installer-gate.sh` 退出码 0，覆盖正确 HEAD、固定 blob/内容、真实 non-symlink 调用路径与无写入正例；写入前拒绝由 PRD-85 执行，其他拒绝与 record 失败恢复由 PRD-80 执行。
- [ ] `bash -n scripts/deploy/install-operations.sh scripts/deploy/verify-operations.sh scripts/deploy/check-installer-gate.sh` 通过，`--check-only` 不产生安装状态变更；`scripts/ci/run-integration.sh` 包含该 checker 的非 root fixture 门。

**Full-suite trigger:** T-2：安装工具来源与写入前守门。

**Dependencies:** PRD-79、DEP-PRD-01、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/verify-operations.sh`、`scripts/deploy/check-installer-gate.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明明确外部预期 blob、PRD-49 实际 install_tool_sha、detached/clean/non-symlink 和写入前 CI 守门；最终 blob 登记由 PRD-80 文档化。

**Rollback mode:** revert

**Migration and rollback:** 守门失败不进入安装；拒绝与 record 失败恢复由 PRD-80 验证。

**Security and privacy:** 不接受替换路径或 dirty 工具，不读取 secret；最终 Environment 只登记非秘密 blob ID。

**Performance budget:** 只读取 Libra 对象与当前文件，不复制 bundle、不写 host，所有检查有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=安装工具写入前守门; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-79,DEP-PRD-01,DEP-PRD-04; writeset=序列化于 PRD-79; release=independent; split-from=PRD-49; exception=N/A`

### Task PRD-85: installer 写入前拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 实现并验证 installer 在首次 host 写入前的四类拒绝，分别处理 HEAD 不符、预期 blob 不符、内容 hash 不符和 CI 非绿，不改变任何安装状态。

**Out of scope:** 来源守门正例由 PRD-75 承接；dirty/attached/symlink、installed 错配与 record 失败恢复由 PRD-80 承接；最终 blob 登记由 PRD-80 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正确的守门不能只验证正例，拒绝必须发生在任何 host 写入之前 | PRD-75 的 `--check-only` 与 PRD-79 的安装路径 |

**Acceptance criteria:**

- [ ] `--check-only` 的 HEAD 与 `INSTALL_TOOL_SHA` 不一致时，在任何 host 写入前拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] installer blob 与预期 blob 不一致时，在任何 host 写入前拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] installer 内容 SHA-256 与固定 blob 的 `libra cat-file` 内容不一致时，在任何 host 写入前拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] `check-ci-green.sh` 非绿时，在任何 host 写入前拒绝，安装根、ops.env、current 与 record 完全不变。

**Verification:**

- [ ] `scripts/deploy/check-installer-gate.sh && scripts/deploy/check-installer-gate.sh --prewrite-rejection-fixtures` 全部退出码 0，先重跑 PRD-75 正例，再分别注入四类拒绝并逐一断言安装状态前后相等。
- [ ] `bash -n scripts/deploy/install-operations.sh scripts/deploy/verify-operations.sh scripts/deploy/check-installer-gate.sh` 通过；`scripts/ci/run-integration.sh` 包含该模式的非 root fixture 门。

**Full-suite trigger:** T-2：installer 写入前拒绝。

**Dependencies:** PRD-75、DEP-PRD-01、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/verify-operations.sh`、`scripts/deploy/check-installer-gate.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明分别列出 HEAD、blob、内容 hash 和 CI 非绿的写入前拒绝与无状态变化；不重复 PRD-80 的失败恢复。

**Rollback mode:** compensating

**Migration and rollback:** 任一拒绝保持安装根、ops.env、current 与 record 不变，修复后重新测试、推送并登记新 blob。

**Security and privacy:** 不读取 secret，不输出 token、私有地址或签名 URL，fixture 只含非敏感标识。

**Performance budget:** 拒绝在首次写入前有界完成，不复制 bundle，不留下临时安装状态。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=installer 写入前拒绝; recovery=compensating; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-75,DEP-PRD-01,DEP-PRD-04; writeset=序列化于 PRD-75; release=independent; split-from=PRD-75; exception=N/A`

### Task PRD-80: installer 拒绝与失败恢复

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 实现 installer 的独立拒绝与 record 写入失败恢复，成为最后允许修改 `install-operations.sh` 的卡；全部测试通过后才登记最终 `ORION_INSTALLER_BLOB_ID`。fixture-only fault guard 已由 PRD-88 交付。

**Out of scope:** 原子安装与成功记录由 PRD-79 承接；来源守门由 PRD-75/85 承接；fault guard 由 PRD-88 承接；两个 host 执行由 PRD-49 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 拒绝与 record 失败恢复必须由可修改 installer 的卡拥有，不能提前固定 blob 或只补测试 | PRD-79/75/88 的安装、来源与 fault guard 契约 |

**Acceptance criteria:**

- [ ] staged 变更被拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] unstaged 变更被拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] untracked 变更被拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] attached HEAD 被拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] symlink 调用路径被拒绝，安装根、ops.env、current 与 record 完全不变。
- [ ] `--installed` 发现 HEAD 与 install_tool_sha 不一致时失败，current 与 record 完全不变。
- [ ] record 写入失败时恢复原 current 与原 record，不留下新 record 或指向新 deployment 的 current；注入只能通过 PRD-88/94 guard。

**Verification:**

- [ ] `scripts/deploy/check-installer-gate.sh && scripts/deploy/check-installer-gate.sh --prewrite-rejection-fixtures && scripts/deploy/check-installer-gate.sh --rejection-fixtures` 全部退出码 0，分别覆盖 staged、unstaged、untracked、attached HEAD、symlink 和 installed HEAD 错配。
- [ ] `scripts/deploy/check-installer-install.sh --fault-guard-fixtures && scripts/deploy/check-installer-install.sh --fault-sentinel-fixtures && scripts/deploy/check-installer-install.sh && scripts/deploy/check-installer-install.sh --failure-fixtures` 全部退出码 0，先重验 PRD-88 五种与 PRD-94 六种 guard 结果及 PRD-79 成功模式，再注入 record 写入失败并验证恢复；CI 包含全部非 root fixture。
- [ ] 在本卡精确实现提交且 CI 成功后，执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && INSTALL_TOOL_SHA="$(libra rev-parse HEAD)" && export INSTALL_TOOL_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${INSTALL_TOOL_SHA}" && INSTALLER_BLOB_ID="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/install-operations.sh)" && export INSTALLER_BLOB_ID && test "$(libra cat-file -p "${INSTALLER_BLOB_ID}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "$(pwd -P)/scripts/deploy/install-operations.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" variable -- variable set ORION_INSTALLER_BLOB_ID --env production --body "${INSTALLER_BLOB_ID}" && test "$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_INSTALLER_BLOB_ID --env production)" = "${INSTALLER_BLOB_ID}"'`，登记最终固定 blob 供 PRD-49 的 `--expected-blob-id` 比对。

**Full-suite trigger:** T-2：installer 拒绝与失败恢复。

**Dependencies:** PRD-94、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/verify-operations.sh`、`scripts/deploy/check-installer-gate.sh`、`scripts/deploy/check-installer-install.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明分别列出六类拒绝、record 失败恢复与最终 blob 登记；fault guard 由 PRD-88/94 文档化。

**Rollback mode:** compensating

**Migration and rollback:** 失败恢复原 current 与 record，禁止只恢复其中一个或以事后错误状态冒充回滚成功；修复后重新测试、推送并登记新 blob。

**Security and privacy:** 不读取 secret，不输出 token、私有地址或签名 URL，fixture 与 Environment 只含非秘密标识。

**Performance budget:** 所有拒绝有界且不复制 bundle，失败恢复只处理本次安装临时状态。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=installer 拒绝与失败恢复; recovery=compensating; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=PRD-94,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-94; release=independent; split-from=PRD-75; exception=N/A`

### Task PRD-49: staging 与生产安装执行

**Task type:** release

**Lifecycle / Acceptance:** pending / 空

**Description:** 在批准的 staging 与生产 host 执行 PRD-79 的 installer，run 来源始终是 production Environment，安装目标单独指定。实际 `install_tool_sha` 是 PRD-49 的干净 detached、CI 成功提交，root HEAD 必须先匹配受保护输入 `ORION_EXPECTED_INSTALL_TOOL_SHA`，不得由 root 自行决定；installer blob 必须等于 PRD-80 最终登记值。每次执行先 `--check-only`，再 final unchanged 验证、安装和 `--installed` 重验。

**Out of scope:** 最终 bundle 生成由 PRD-31 承接；installer 原子安装由 PRD-79 承接；工具来源与写入前守门由 PRD-75 承接；拒绝恢复与最终 blob 登记由 PRD-80 承接；生产流量切换由 PRD-17 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 离线的原子安装与守门 fixture 不等于两个目标 host 已执行同一 final run | PRD-79、PRD-75 与 OPS-RELEASE-CONTRACT |

**Acceptance criteria:**

- [ ] staging host 的默认根安装通过 stat、readlink 与 record 校验。
- [ ] 生产 host 的默认根安装通过 stat、readlink 与 record 校验。
- [ ] `--final --assert-unchanged` 只从 PRD-31 的 `RELEASE_TOOL_ROOT` 执行；`--final --installed` 只从 HEAD 匹配 `ORION_EXPECTED_INSTALL_TOOL_SHA` 的 PRD-49 clean detached、CI-green `INSTALL_TOOL_ROOT` 执行，且 verifier blob 与该提交一致。

**Verification:**

- [ ] 从本卡 release checkout 启动，另以 PRD-96 精确提交的 clean detached `FIXED_RESOLVER_ROOT` 执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && CALLER_CHECKOUT_ROOT="$(pwd -P)" && CALLER_GH_AS_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export CALLER_CHECKOUT_ROOT CALLER_GH_AS_BLOB && CALLER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export RESOLVER_TOOL_SHA CALLER_RESOLVER_BLOB EXPECTED_GH_AS_BLOB && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && cd "${FIXED_RESOLVER_ROOT}" && test "$(libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(libra status --short)" && ! libra symbolic-ref HEAD >/dev/null 2>&1 && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/resolve-operations-run.sh)" = "${CALLER_RESOLVER_BLOB}" && test "$(libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "${CALLER_GH_AS_BLOB}" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_CONSUMER_RESOLVER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && EXPECTED_CONSUMER_CHECKER_BLOB="$(libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/check-release-resolvers.sh)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_CONSUMER_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" | cut -d\  -f1)" && test "$(libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && libra ls-tree HEAD scripts/deploy/check-release-resolvers.sh scripts/deploy/resolve-operations-run.sh scripts/deploy/gh-as.sh && "${FIXED_RESOLVER_ROOT}/scripts/deploy/check-release-resolvers.sh" --operations && scripts/deploy/check-release-resolvers.sh --operations-root-fixtures'`，实际比对 caller/fixed-root resolver blob 与 fixed/pinned-root gh-as blob，不经本卡可变 wrapper 自证。
- [ ] 在 staging host 以 DEP-PRD-04 只读证据身份执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && test "$(id -u)" -eq 0 && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && export RESOLVER_TOOL_SHA && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(cd "${FIXED_RESOLVER_ROOT}" && libra status --short)" && ! (cd "${FIXED_RESOLVER_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export EXPECTED_GH_AS_BLOB && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_HOST_RESOLVER_BLOB="$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_HOST_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && test -n "${INSTALL_TOOL_ROOT}" && export INSTALL_TOOL_ROOT && INSTALL_TOOL_SHA="$(cd "${INSTALL_TOOL_ROOT}" && libra rev-parse HEAD)" && export INSTALL_TOOL_SHA && test -n "${ORION_EXPECTED_INSTALL_TOOL_SHA}" && export ORION_EXPECTED_INSTALL_TOOL_SHA && test "${INSTALL_TOOL_SHA}" = "${ORION_EXPECTED_INSTALL_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${INSTALL_TOOL_ROOT}" --expected-head "${INSTALL_TOOL_SHA}" && EXPECTED_INSTALLED_VERIFIER_BLOB="$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${INSTALL_TOOL_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_INSTALLED_VERIFIER_BLOB}" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_INSTALLED_VERIFIER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${INSTALL_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && EXPECTED_INSTALLER_BLOB_ID="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_INSTALLER_BLOB_ID --env production)" && export EXPECTED_INSTALLER_BLOB_ID && test "$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${INSTALL_TOOL_SHA}" scripts/deploy/install-operations.sh)" = "${EXPECTED_INSTALLER_BLOB_ID}" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_INSTALLER_BLOB_ID}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" | cut -d\  -f1)" && "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" --check-only --install-tool-sha "${INSTALL_TOOL_SHA}" --expected-blob-id "${EXPECTED_INSTALLER_BLOB_ID}" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${INSTALL_TOOL_SHA}" && RELEASE_HEAD_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_RELEASE_HEAD_SHA --env production)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --assert-unchanged "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}" && "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" --final --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}" --install-tool-sha "${INSTALL_TOOL_SHA}" --expected-blob-id "${EXPECTED_INSTALLER_BLOB_ID}" --target staging && "${INSTALL_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --installed --run-id "${ORION_OPERATIONS_RUN_ID}" --install-root /opt/orion2 --etc-root /etc/orion2'` 退出码 0，校验默认安装目录 root:root/0755、ops.env root:root/0644、current、run ID、install_tool_sha 与 blob ID。
- [ ] 在生产 host 以 DEP-PRD-04 只读证据身份执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && test "$(id -u)" -eq 0 && test -n "${FIXED_RESOLVER_ROOT}" && test "${FIXED_RESOLVER_ROOT:0:1}" = "/" && test -d "${FIXED_RESOLVER_ROOT}" && ! test -L "${FIXED_RESOLVER_ROOT}" && test -f "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && ! test -L "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" && RESOLVER_TOOL_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_OPERATIONS_RESOLVER_TOOL_SHA --env production)" && export RESOLVER_TOOL_SHA && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra rev-parse HEAD)" = "${RESOLVER_TOOL_SHA}" && test -z "$(cd "${FIXED_RESOLVER_ROOT}" && libra status --short)" && ! (cd "${FIXED_RESOLVER_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && EXPECTED_GH_AS_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" && export EXPECTED_GH_AS_BLOB && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${FIXED_RESOLVER_ROOT}" --expected-head "${RESOLVER_TOOL_SHA}" && EXPECTED_HOST_RESOLVER_BLOB="$(cd "${FIXED_RESOLVER_ROOT}" && libra ls-tree --format "%(objectname)" "${RESOLVER_TOOL_SHA}" scripts/deploy/resolve-operations-run.sh)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_HOST_RESOLVER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" | cut -d\  -f1)" && test "$(cd "${FIXED_RESOLVER_ROOT}" && libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${FIXED_RESOLVER_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && test -n "${INSTALL_TOOL_ROOT}" && export INSTALL_TOOL_ROOT && INSTALL_TOOL_SHA="$(cd "${INSTALL_TOOL_ROOT}" && libra rev-parse HEAD)" && export INSTALL_TOOL_SHA && test -n "${ORION_EXPECTED_INSTALL_TOOL_SHA}" && export ORION_EXPECTED_INSTALL_TOOL_SHA && test "${INSTALL_TOOL_SHA}" = "${ORION_EXPECTED_INSTALL_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${INSTALL_TOOL_ROOT}" --expected-head "${INSTALL_TOOL_SHA}" && EXPECTED_INSTALLED_VERIFIER_BLOB="$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${INSTALL_TOOL_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_INSTALLED_VERIFIER_BLOB}" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_INSTALLED_VERIFIER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${INSTALL_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && EXPECTED_INSTALLER_BLOB_ID="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get ORION_INSTALLER_BLOB_ID --env production)" && export EXPECTED_INSTALLER_BLOB_ID && test "$(cd "${INSTALL_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${INSTALL_TOOL_SHA}" scripts/deploy/install-operations.sh)" = "${EXPECTED_INSTALLER_BLOB_ID}" && test "$(cd "${INSTALL_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_INSTALLER_BLOB_ID}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" | cut -d\  -f1)" && "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" --check-only --install-tool-sha "${INSTALL_TOOL_SHA}" --expected-blob-id "${EXPECTED_INSTALLER_BLOB_ID}" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${INSTALL_TOOL_SHA}" && RELEASE_HEAD_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_RELEASE_HEAD_SHA --env production)" && export RELEASE_HEAD_SHA && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${RELEASE_TOOL_ROOT}" --expected-head "${RELEASE_HEAD_SHA}" && EXPECTED_VERIFY_OPERATIONS_BLOB="$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${RELEASE_HEAD_SHA}" scripts/deploy/verify-operations.sh)" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/verify-operations.sh)" = "${EXPECTED_VERIFY_OPERATIONS_BLOB}" && test "$(cd "${RELEASE_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_VERIFY_OPERATIONS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" | cut -d\  -f1)" && DEPLOYMENT_SOURCE_SHA="$("${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- variable get OPERATIONS_SOURCE_SHA --env production)" && export DEPLOYMENT_SOURCE_SHA && ORION_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export ORION_OPERATIONS_RUN_ID && timeout 20m "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run watch "${ORION_OPERATIONS_RUN_ID}" --exit-status && VERIFIED_OPERATIONS_RUN_ID="$("${FIXED_RESOLVER_ROOT}/scripts/deploy/resolve-operations-run.sh" --final --completed-success --release-head "${RELEASE_HEAD_SHA}" --source "${DEPLOYMENT_SOURCE_SHA}" --environment production)" && export VERIFIED_OPERATIONS_RUN_ID && test "${VERIFIED_OPERATIONS_RUN_ID}" = "${ORION_OPERATIONS_RUN_ID}" && RUN_DIR="$(mktemp -d)" && export RUN_DIR && trap "rm -rf -- \"${RUN_DIR}\"" EXIT && "${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh" read -- run download "${ORION_OPERATIONS_RUN_ID}" --dir "${RUN_DIR}" && "${RELEASE_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --assert-unchanged "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}" && "${INSTALL_TOOL_ROOT}/scripts/deploy/install-operations.sh" --final --run-id "${ORION_OPERATIONS_RUN_ID}" --artifact-root "${RUN_DIR}" --install-tool-sha "${INSTALL_TOOL_SHA}" --expected-blob-id "${EXPECTED_INSTALLER_BLOB_ID}" --target production && "${INSTALL_TOOL_ROOT}/scripts/deploy/verify-operations.sh" --final --installed --run-id "${ORION_OPERATIONS_RUN_ID}" --install-root /opt/orion2 --etc-root /etc/orion2'` 退出码 0，校验默认安装目录 root:root/0755、ops.env root:root/0644、current、run ID、install_tool_sha 与 blob ID。

**Full-suite trigger:** T-2：staging 与生产安装执行。

**Dependencies:** PRD-31、PRD-75、PRD-80、PRD-96、DEP-PRD-01、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明只补 staging/生产 host 的实际执行与记录；原子安装由 PRD-79 文档化，来源守门由 PRD-75 文档化，拒绝与失败恢复由 PRD-80 文档化，不修改实现或 verifier。

**Rollback mode:** immutable-release

**Migration and rollback:** 失败保留旧 current、release 记录与调用路径，不重写已发布路径。

**Security and privacy:** 配置只含非敏感路径与 SHA，secret 不进入 bundle 或证据。

**Performance budget:** 仅安装显式成员，不复制开发缓存或 Dockerfile。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=release; axis=staging 与生产安装执行; recovery=immutable-release; complete=yes; self-contained=yes; AC=3/12; VER=3/12; landing=2; prod-files=0; scope=M; deps=PRD-31,PRD-75,PRD-80,PRD-96,DEP-PRD-01,DEP-PRD-04; writeset=序列化于 PRD-80; release=independent; split-from=PRD-31; exception=N/A`

### Task PRD-64: staging retry、token 与 targets

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在同一 staging 候选下验证失败 attempt 的 retry、原日志、lease、token 拒绝及 targets 与真实数据库的一致性。

**Out of scope:** 核心 WS 流程由 PRD-15 承接；SSE 由 PRD-65 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 核心 WS 成功不能证明 retry、授权或 targets 正确 | PRD-15 的 staging 核心场景 |

**Acceptance criteria:**

- [ ] retry 创建新 attempt。
- [ ] retry 保留原 attempt 日志。
- [ ] retry 不越过原 lease 边界。
- [ ] 过期 token 被拒绝。
- [ ] 错误 scope 的 token 被拒绝。
- [ ] targets 与真实数据库行一致。
- [ ] `staging_tool_sha` 等于本卡已推送且 CI 成功的精确提交，绝对调用路径与 blob ID 匹配该提交。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-64-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- retry-targets'` 退出码 0，实际验证 retry、token、targets 与本卡工具 SHA/path/blob。

**Full-suite trigger:** T-5：staging retry 与 targets。

**Dependencies:** PRD-15、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确 retry、授权与 targets，不改变协议 DTO。

**Rollback mode:** revert

**Migration and rollback:** 失败不晋升，仅清理本 RUN_ID staging 资源。

**Security and privacy:** 不输出真实 token、payload 或私有地址。

**Performance budget:** retry、token 与查询均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging retry、token 与 targets; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-15,PRD-107,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-15; release=independent; split-from=PRD-15; exception=N/A`

### Task PRD-65: staging SSE 断线续读

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在同一 staging 候选下验证 SSE 断线续读不重不漏，多页历史不造成无界缓冲。

**Out of scope:** retry/targets 由 PRD-64 承接；SSE 实现由 PRD-25/08/55 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 真实反代后的断线续读需要独立证明 | PRD-15 的 staging 核心场景 |

**Acceptance criteria:**

- [ ] SSE 断线续读不重复事件。
- [ ] SSE 断线续读不遗漏事件。
- [ ] 多页历史读取的内存有界。
- [ ] `staging_tool_sha` 等于本卡已推送且 CI 成功的精确提交，绝对调用路径与 blob ID 匹配该提交。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-65-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- sse'` 退出码 0，实际验证断线续读、历史上限与本卡工具 SHA/path/blob。

**Full-suite trigger:** T-5：staging SSE 断线续读。

**Dependencies:** PRD-64、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确断线续读与有界历史，不改变 SSE DTO。

**Rollback mode:** revert

**Migration and rollback:** 失败不晋升，仅清理本 RUN_ID staging 资源。

**Security and privacy:** 不输出真实 token、payload 或签名 URL。

**Performance budget:** task/log 数、分页与超时均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging SSE 断线续读; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-64,PRD-107,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-64; release=independent; split-from=PRD-15; exception=N/A`

### Task PRD-67: staging 租约恢复

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 staging 验证 stale worker/过期 lease 拒绝，以及重启后的获锁、fence、replay 与真实 WS 重连。

**Out of scope:** 临时依赖故障由 PRD-16 承接；安装后备份恢复由 PRD-66 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 进程恢复不能只凭 readiness 推断租约正确 | PRD-16 的故障场景 |

**Acceptance criteria:**

- [ ] stale worker 被拒绝。
- [ ] 过期 lease 被拒绝。
- [ ] 拒绝后不产生部分完成状态。
- [ ] 重启后重新获锁。
- [ ] 获锁后执行 session fence。
- [ ] 只重放未过期 lease。
- [ ] 真实 WS 客户端重连并完成恢复。
- [ ] 重放不新增 lease 行。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-67-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- lease-recovery'` 退出码 0，实际验证拒绝、获锁、fence、replay、重连与本卡工具 SHA/path/blob。

**Full-suite trigger:** T-5：staging 租约恢复。

**Dependencies:** PRD-16、PRD-107、PRD-74、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确租约恢复与真实 WS 重连，不改变 lease DTO。

**Rollback mode:** compensating

**Migration and rollback:** 失败不晋升，仅清理本 RUN_ID staging 资源。

**Security and privacy:** 不输出 token、payload 或签名 URL。

**Performance budget:** 重连、获锁与 replay 均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 租约恢复; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-16,PRD-107,PRD-74,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-16; release=independent; split-from=PRD-16; exception=N/A`

### Task PRD-66: 安装后备份与恢复

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 直接执行只读安装路径中的备份、恢复与 timer 单元，使用不超过 64MiB 的代表数据，不依赖开发者 checkout。

**Out of scope:** staging 故障与租约恢复由 PRD-16/67 承接；生产首次备份由 PRD-50 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| source 中的脚本验证不能证明安装后的相对路径可执行 | PRD-49 的只读安装 |

**Acceptance criteria:**

- [ ] 从只读安装路径实际完成备份。
- [ ] 从只读安装路径实际恢复正文。
- [ ] timer 单元实际执行同一安装路径。
- [ ] 代表数据不超过 64MiB。
- [ ] `staging_tool_sha` 等于本卡已推送且 CI 成功的精确提交，绝对调用路径与 blob ID 匹配该提交。

**Verification:**

- [ ] `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" && export RUN_ID="prd-66-$(date -u +%Y%m%dt%H%M%Sz)" && test -n "${STAGING_TOOL_ROOT}" && export STAGING_TOOL_ROOT && STAGING_TOOL_SHA="$(cd "${STAGING_TOOL_ROOT}" && libra rev-parse HEAD)" && export STAGING_TOOL_SHA && test -n "${ORION_EXPECTED_STAGING_TOOL_SHA}" && export ORION_EXPECTED_STAGING_TOOL_SHA && test "${STAGING_TOOL_SHA}" = "${ORION_EXPECTED_STAGING_TOOL_SHA}" && "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" --check-root "${STAGING_TOOL_ROOT}" --expected-head "${STAGING_TOOL_SHA}" && EXPECTED_STAGING_HELPER_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/with-staging-tool.sh)" && EXPECTED_STAGING_SMOKE_BLOB="$(cd "${STAGING_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${STAGING_TOOL_SHA}" scripts/deploy/staging-smoke.sh)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" | cut -d\  -f1)" && test "$(cd "${STAGING_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_STAGING_SMOKE_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${STAGING_TOOL_ROOT}/scripts/deploy/staging-smoke.sh" | cut -d\  -f1)" && "${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" "${STAGING_TOOL_SHA}" && "${STAGING_TOOL_ROOT}/scripts/deploy/with-staging-tool.sh" --root "${STAGING_TOOL_ROOT}" --expected-sha "${STAGING_TOOL_SHA}" -- installed-ops'` 退出码 0，验证只读路径、timer、备份恢复与本卡工具 SHA/path/blob。

**Full-suite trigger:** T-5：安装后备份与恢复。

**Dependencies:** PRD-67、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/staging-smoke.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** staging 文档明确安装后执行与工具身份，不依赖开发者路径。

**Rollback mode:** compensating

**Migration and rollback:** 仅清理本 RUN_ID staging 资源，保留生产路径。

**Security and privacy:** 不输出 token、正文或私有地址。

**Performance budget:** 代表数据最多 64MiB，所有执行有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=安装后备份与恢复; recovery=compensating; complete=yes; self-contained=yes; AC=5/8; VER=1/8; landing=1; prod-files=1; scope=M; deps=PRD-67,PRD-107,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-67; release=independent; split-from=PRD-16; exception=N/A`

### Task PRD-68: 离线切换契约与 schema 拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 交付 rehearse/cutover/observe 的离线 schema 与共享断言，拒绝不兼容旧 binary 与 staging/生产 trust 混用；线上实现与最终隔离由 PRD-98/99/100/104/105/106 完成。

**Out of scope:** online 实现与最终隔离由 PRD-98/99/100/104/105/106 承接；实际维护回滚、正式切换与观察由 PRD-24/17/50 承接；最终冻结与 pin 由 PRD-97 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 未验证 schema 的旧 binary 不能在回滚时强行启动 | PRD-24 的恢复约束 |

**Acceptance criteria:**

- [ ] 离线输入精确匹配授权 candidate/digest/deployment_sha。
- [ ] 不兼容当前 schema 的旧 binary 被拒绝。
- [ ] rehearse、cutover 与 observe 共享相同的身份与清理断言。
- [ ] staging/生产 trust 配置完全隔离。
- [ ] 集中 CI 对三种离线模式的正反例均有非零结果。
- [ ] 本卡离线契约由 PRD-98/99/100/104/105/106 的 fake-host 实现共享，PRD-106 是最后实现修改点，PRD-97 随后冻结最终 blob。

**Verification:**

- [ ] `scripts/deploy/check-cutover.sh rehearse --offline && scripts/deploy/check-cutover.sh cutover --offline && scripts/deploy/check-cutover.sh observe --offline && scripts/ci/check-deployment-artifacts.sh` 退出码 0，三种模式分别覆盖身份、schema、trust、备份与清理正反例。

**Full-suite trigger:** T-5：离线切换契约。

**Dependencies:** PRD-66、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 切换 runbook 明确离线输入、schema 与 trust，不修改外部仓库。

**Rollback mode:** compensating

**Migration and rollback:** 离线失败不修改生产路径或业务 namespace。

**Security and privacy:** 不创建生产 smoke 数据，不记录 secret 或私有地址。

**Performance budget:** 离线检查有界，不启动真实生产流量。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=离线切换契约与 schema 拒绝; recovery=compensating; complete=yes; self-contained=yes; AC=6/8; VER=1/8; landing=2; prod-files=2; scope=M; deps=PRD-66,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-66; release=independent; split-from=PRD-24; exception=N/A`

### Task PRD-50: 首次生产备份与切换后观察

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在正式切换后启用同一备份 service，完成首次备份与解冻，并观察候选持续 ready、无新增失败且无 secret 泄漏。

**Out of scope:** 正式 caller 切换由 PRD-17 承接；staging 备份恢复由 PRD-66 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 切换成功不等于首次备份和持续服务已经成立 | PRD-17 的切换记录 |

**Acceptance criteria:**

- [ ] 经授权的 timer 由同一 service 完成首次备份。
- [ ] 解冻后内部 ready 成功。
- [ ] 观察窗口内持续 ready。
- [ ] 观察窗口内保持同一候选。
- [ ] 观察窗口内只有一个 active control plane。
- [ ] 观察窗口内无新增失败。
- [ ] 观察窗口内无 secret 泄漏。
- [ ] `operator_tool_sha=PRD-97 SHA`，绝对调用路径与全部 blob 均通过 operator gate。

**Verification:**

- [ ] `scripts/deploy/check-cutover.sh observe --offline && scripts/ci/check-deployment-artifacts.sh` 退出码 0，覆盖备份、ready 与最终状态正反例。
- [ ] 经授权执行 `bash -euo pipefail -c '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" --operator-root "${OPERATOR_TOOL_ROOT}" && export RUN_ID="prd-50-$(date -u +%Y%m%dt%H%M%Sz)" && timeout 20m "${OPERATOR_TOOL_ROOT}/scripts/deploy/check-cutover.sh" observe'` 退出码 0，先通过 operator gate，再验证首次备份、观察窗口与最终 ready，不创建 smoke 数据。

**Full-suite trigger:** T-5：首次生产备份与切换后观察。

**Dependencies:** PRD-17、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 切换 runbook 明确首次备份与观察窗口，不以停机收口，不修改冻结工具。

**Rollback mode:** compensating

**Migration and rollback:** 失败停止候选并恢复原调用路径，保留业务 namespace。

**Security and privacy:** 不创建 smoke 数据，不记录 token、私有地址或正文。

**Performance budget:** 备份、解冻与观察窗口均有界。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=首次生产备份与切换后观察; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=1; prod-files=0; scope=M; deps=PRD-17,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-17; release=independent; split-from=PRD-17; exception=N/A`

### Task PRD-86: 独立授权信任根与 pin 入口

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 交付只读授权入口 `with-release-pins.sh` 与只在旧固定根执行的 `rotate-release-pin.sh`；由外部锚定的 PRD-83 root 登记初始 pin，新 wrapper 永远没有 bootstrap 或变量写路径。

**Out of scope:** root 路径、checkout/pin 与冒名拒绝分别由 PRD-91/92/93 承接；resolver 由后续卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 固定 root 的 gh-as 唯讀回讀與 CI/pin checker 絕對路徑均通過，CWD 不變，候選 wrapper 被拒絕；rotation 的五個場景證明僅舊 root 可登記且候選 helper 不能自登記 | `scripts/deploy/with-release-pins.sh --offline-fixtures`；`scripts/deploy/rotate-release-pin.sh --offline-fixtures`；無 token 或 Environment 存取 |
| `bash -n` 與 wrapper 靜態快照通過，無 bootstrap、`gh-as.sh variable`、variable set 或 Environment 寫入口 | 2026-11-03 PRD-86 focused gate |
| fmt、Clippy、workspace test/build、完整整合、隔離與證據檢查全通過；`production_bootstrap` 40/40、healthcheck 1/1、staging worker 3/3 | RUN_ID `p86-fix-20261103t091735z`；`evidence ok` |
| 實作提交 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 的精確 main push CI 為 completed/success | [CI run 41611591705](https://github.com/gitmono-dev/orion2/actions/runs/41611591705) |
| PRD-83 root 在 GH/token 前完成兩個 root、HEAD、舊工具與新 wrapper blob/SHA-256 檢查；CI 成功後登記並回讀 `ORION_PIN_TOOL_SHA=a49bc485b0e6bc162cc7d9f35b3107eb4700540f` | 2026-11-04 07:20:09 UTC Environment 登記；新 wrapper 唯讀流程與六個固定工具磁碟 SHA-256 於 07:21:18 UTC 再次通過 |

**Acceptance criteria:**

- [x] 合法 root 的 gh-as 只从 `PIN_TOOL_ROOT` 的绝对路径执行。
- [x] 合法 root 的 pin checker 只从 `PIN_TOOL_ROOT` 的绝对路径执行。
- [x] 合法 root 的 CI checker 只从 `PIN_TOOL_ROOT` 的绝对路径执行。
- [x] PRD-83 root 在任何 GH/token 读取前独立核对 PRD-86 HEAD 等于 out-of-band `ORION_EXPECTED_PIN_TOOL_SHA`。
- [x] PRD-83 root 在任何 GH/token 读取前独立核对新 root 的 wrapper blob 与 PRD-86 tree 对象。
- [x] 完整 CI 成功后，PRD-83 root 才用已 pin 的 gh-as 登记新 root HEAD。
- [x] read 角色回读的初始 pin 等于 out-of-band expected SHA。
- [x] 新 wrapper 不含 bootstrap、pin 登记、variable set 或其他写 Environment 的入口。

**Verification:**

- [x] `scripts/deploy/with-release-pins.sh --offline-fixtures && scripts/deploy/rotate-release-pin.sh --offline-fixtures` 退出码 0，证明三个工具来自固定 root、CWD 不变，且候选 helper 不能在自身 root 登记；不需要 token/Environment。
- [x] `bash -n scripts/deploy/with-release-pins.sh scripts/deploy/rotate-release-pin.sh` 通过，wrapper 静态快照不含 `gh-as.sh variable`、Environment write 或 `--bootstrap` 分支。
- [x] 在本卡 CI 成功后，以 out-of-band PRD-83 pins 执行 `bash -euo pipefail -c 'test -n "${PRD83_TOOL_ROOT}" && test -n "${PIN_TOOL_ROOT}" && test -n "${ORION_GH_AS_SHA}" && test -n "${ORION_CI_GREEN_SHA}" && test -n "${ORION_EXPECTED_PIN_TOOL_SHA}" && export PRD83_TOOL_ROOT PIN_TOOL_ROOT ORION_GH_AS_SHA ORION_CI_GREEN_SHA ORION_EXPECTED_PIN_TOOL_SHA && check_root() { q="$1"; while :; do test "${q:0:1}" = "/" && test -d "${q}" && ! test -L "${q}" && test "$(stat -c "%u" "${q}")" -eq 0 && test -z "$(find "${q}" -maxdepth 0 -perm /022)" || return 1; if test "${q}" = "/"; then return 0; fi; q="$(dirname "${q}")"; done; }; test "${PRD83_TOOL_ROOT:0:1}" = "/" && test "${PIN_TOOL_ROOT:0:1}" = "/" && test "${PRD83_TOOL_ROOT}" != "${PIN_TOOL_ROOT}" && test -d "${PRD83_TOOL_ROOT}" && test -d "${PIN_TOOL_ROOT}" && ! test -L "${PRD83_TOOL_ROOT}" && ! test -L "${PIN_TOOL_ROOT}" && test "$(stat -c "%u" "${PRD83_TOOL_ROOT}")" -eq 0 && test "$(stat -c "%u" "${PIN_TOOL_ROOT}")" -eq 0 && check_root "${PRD83_TOOL_ROOT}" && check_root "${PIN_TOOL_ROOT}" && test -z "$(cd "${PRD83_TOOL_ROOT}" && libra status --short)" && test -z "$(cd "${PIN_TOOL_ROOT}" && libra status --short)" && ! (cd "${PRD83_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && ! (cd "${PIN_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && test "$(cd "${PRD83_TOOL_ROOT}" && libra rev-parse HEAD)" = "${ORION_GH_AS_SHA}" && test "${ORION_GH_AS_SHA}" = "${ORION_CI_GREEN_SHA}" && PIN_TOOL_SHA="$(cd "${PIN_TOOL_ROOT}" && libra rev-parse HEAD)" && test "${PIN_TOOL_SHA}" = "${ORION_EXPECTED_PIN_TOOL_SHA}" && export PIN_TOOL_SHA && EXPECTED_GH_AS_BLOB="$(cd "${PRD83_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_GH_AS_SHA}" scripts/deploy/gh-as.sh)" && test "$(cd "${PRD83_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/gh-as.sh)" = "${EXPECTED_GH_AS_BLOB}" && test "$(cd "${PRD83_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_GH_AS_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${PRD83_TOOL_ROOT}/scripts/deploy/gh-as.sh" | cut -d\  -f1)" && EXPECTED_CI_GREEN_BLOB="$(cd "${PRD83_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_CI_GREEN_SHA}" scripts/deploy/check-ci-green.sh)" && test "$(cd "${PRD83_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/check-ci-green.sh)" = "${EXPECTED_CI_GREEN_BLOB}" && test "$(cd "${PRD83_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_CI_GREEN_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${PRD83_TOOL_ROOT}/scripts/deploy/check-ci-green.sh" | cut -d\  -f1)" && EXPECTED_WRAPPER_BLOB="$(cd "${PRD83_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${PIN_TOOL_SHA}" scripts/deploy/with-release-pins.sh)" && test "$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/with-release-pins.sh)" = "${EXPECTED_WRAPPER_BLOB}" && test "$(cd "${PRD83_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_WRAPPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" | cut -d\  -f1)" && (cd "${PRD83_TOOL_ROOT}" && scripts/deploy/check-ci-green.sh "${PIN_TOOL_SHA}") && (cd "${PRD83_TOOL_ROOT}" && scripts/deploy/gh-as.sh variable -- variable set ORION_PIN_TOOL_SHA --env production --body "${PIN_TOOL_SHA}") && test "$(cd "${PRD83_TOOL_ROOT}" && scripts/deploy/gh-as.sh read -- variable get ORION_PIN_TOOL_SHA --env production)" = "${PIN_TOOL_SHA}"'`，新 wrapper 不参与自己的登记。

**Full-suite trigger:** T-2：独立授权信任根。

**Dependencies:** PRD-83、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/with-release-pins.sh`、`scripts/deploy/rotate-release-pin.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确外部锚定登记、旧 root rotation helper 与只读授权入口；不存在新工具自登记模式。

**Rollback mode:** revert

**Migration and rollback:** N/A：外部预期缺失或不符时不读取 GH/token、不登记。

**Security and privacy:** 只登记非秘密 SHA；信任来自 out-of-band 固定提交与独立 root，而非候选工具断言。

**Performance budget:** 只做有界本地 tree/blob 检查和必要 Environment 读取。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=独立授权信任根与 pin 入口; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=2; scope=S; deps=PRD-83,DEP-02,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-83; release=independent; split-from=PRD-83; exception=N/A`

### Task PRD-87: 凭证来源写入前拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将不合规凭证来源的拒绝独立成卡，确保每类来源在任何 token/gh 读取前 fail-closed。

**Out of scope:** 密封 regular file 正例与同角色连续读取由 PRD-84 承接；CI 与 resolver 由后续卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 10 個來源拒絕 fixtures 全數通過，unsealed=2、pipe=1、symlink=1、directory=1、ambient=5；各類計數非零，均在 pread 或 gh 前拒絕，stdout、stderr 與證據無 token canary，未讀取真實環境憑證 | `scripts/deploy/check-release-identity.sh --source-rejection-fixtures` |
| symlink 以 `O_PATH|O_NOFOLLOW` 建立真實 symlink descriptor；文件明確要求 caller 以 `O_NOFOLLOW` 開啟憑證，wrapper 驗證最終 descriptor，不虛構已開啟路徑的遍歷歷史；64 個 ACL、31 個憑證與 7 個連續 fixtures 無回歸 | `scripts/deploy/gh-as.sh`、`docs/operations/release.md` |
| fmt、Clippy、workspace、black-box、整合、隔離、證據、workflow、proxy、signals、textfile、publish、node、stack、alerts、notify 與 logs 檢查通過；`production_bootstrap` 40/40、`production_healthcheck` 1/1、`staging_worker` 3/3 | RUN_ID `p87-int-20261102t131436z` |
| 實作提交 `5a884dd34166422f5db7ed4cf9a4f2b47a95394d` 的遠端 orion2 CI 為 completed/success | [CI run 41453144156](https://github.com/gitmono-dev/orion2/actions/runs/41453144156) |

**Acceptance criteria:**

- [x] owner/mode 不合规的 unsealed regular file 在 token/gh 读取前拒绝。
- [x] pipe 在 token/gh 读取前拒绝。
- [x] symlink 在 token/gh 读取前拒绝。
- [x] directory 在 token/gh 读取前拒绝。
- [x] ambient token、继承的 gh 认证或 host config 凭证在 token/gh 读取前拒绝，不作 fallback。

**Verification:**

- [x] `scripts/deploy/check-release-identity.sh --source-rejection-fixtures` 退出码 0，五类负例各有非零计数，canary 证明没有 token 读取或 gh 调用，且不读取真实环境凭证。
- [x] `bash -n scripts/deploy/gh-as.sh scripts/deploy/check-release-identity.sh` 通过，并重跑 `--acl-fixtures`、`--credential-fixtures` 确认既有角色边界不回归。

**Full-suite trigger:** T-2：凭证来源拒绝。

**Dependencies:** PRD-84、DEP-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/gh-as.sh`、`scripts/deploy/check-release-identity.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 发布说明逐项列出五类拒绝；不增加凭证来源或角色权限。

**Rollback mode:** revert

**Migration and rollback:** N/A：拒绝时不读取、不输出、不缓存 token。

**Security and privacy:** 禁止 ambient fallback、秘密日志与跨角色共享认证。

**Performance budget:** 所有来源检查有界并在打开凭证或启动 gh 前完成。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=凭证来源写入前拒绝; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=PRD-84,DEP-02,DEP-PRD-04; writeset=序列化于 PRD-84; release=independent; split-from=PRD-84; exception=N/A`

### Task PRD-88: fixture-only fault guard

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 为 installer fault-injection 增加双重 guard：只有 `ORION_TEST_FAULT_INJECTION=1` 与 checker 在临时 RUN_ID root 创建的 `orion-test-fault-ok` sentinel 同时有效才可注入。

**Out of scope:** 安装来源拒绝由 PRD-85 承接；ambient/sentinel 负例由 PRD-94 承接；record 失败恢复与最终 blob 登记由 PRD-80 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 单独一个环境变量可能在 staging、生产或默认根意外启用故障路径 | PRD-80 的 failure fixture |

**Acceptance criteria:**

- [ ] 临时 RUN_ID root 中，启用变量与 checker 新建的 non-symlink regular sentinel 同时存在才允许注入。
- [ ] staging root 即使请求注入也在任何安装、ops.env、current 或 record 写入前拒绝。
- [ ] production root 即使请求注入也在任何安装、ops.env、current 或 record 写入前拒绝。
- [ ] 默认安装根 `/opt/orion2` 即使请求注入也在任何写入前拒绝。
- [ ] 默认配置根 `/etc/orion2` 即使请求注入也在任何写入前拒绝。

**Verification:**

- [ ] `scripts/deploy/check-installer-install.sh --fault-guard-fixtures` 退出码 0，逐一覆盖临时根正例、staging、production 与默认根，前后快照证明负例零写入；ambient 与 sentinel 负例由 PRD-94 独立运行。
- [ ] `bash -n scripts/deploy/install-operations.sh scripts/deploy/check-installer-install.sh` 通过，sentinel 由 checker 在 teardown 清理，生产与 staging smoke 不设置测试启用变量。

**Full-suite trigger:** T-2：fixture-only fault guard。

**Dependencies:** PRD-85、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/check-installer-install.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确 sentinel 只能由测试 checker 创建，不是生产开关。

**Rollback mode:** revert

**Migration and rollback:** N/A：guard 失败不改变旧安装或记录。

**Security and privacy:** 故障注入不能经 ambient 环境进入真实环境，sentinel 不含秘密。

**Performance budget:** guard 只做本地路径、类型与 RUN_ID 检查，不复制 bundle。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=fixture-only fault guard; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-85,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-85; release=independent; split-from=PRD-80; exception=N/A`

### Task PRD-89: 本地镜像记录 resolver 路径绑定

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将 image-record fixture runner 绑定到自身的 canonical 脚本目录，且让 resolver 拒绝经符号链接或 argv/source 路径不匹配执行，确保 hostile CWD 或同名脚本不能替换本地 record validator。

**Out of scope:** 本地 record schema 与状态校验由 PRD-76 承接；aggregate 由 PRD-101 重基线后承接；本卡不访问 GH、网络、registry、Environment 或 production，也不登记 pin。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| fixture runner 从自身 canonical 路径解析同目录 resolver，拒绝缺失、非 regular 或 symlink sibling | `scripts/deploy/test-image-run-record.py` 的 `resolve_sibling` 与初始化守门 |
| resolver 比较 `argv[0]` 与自身源文件路径/身份；symlink 入口和路径不匹配均在读取 record 前拒绝 | `scripts/deploy/resolve-image-record.py::verify_entrypoint`、对应两个 fixture |
| hostile CWD 中的同名 resolver decoy 不替换脚本根中的 validator；resolver symlink 与 argv/source 路径不匹配均拒绝 | `test_invocation_ignores_hostile_current_directory`、resolver entrypoint fixtures |

**Acceptance criteria:**

- [x] fixture runner canonicalize 自身脚本路径，并且只从同一目录选取 regular、非 symlink resolver。
- [x] fixture runner 经 symlink entrypoint 启动时拒绝执行。
- [x] resolver 缺失、非 regular 或 symlink sibling 时，fixture runner 在执行前拒绝。
- [x] hostile CWD 中的同名 decoy 不改变被执行的 resolver。
- [x] resolver 经 symlink 调用或 `argv[0]` 与 source path 不匹配时，在读取 build record 前拒绝。
- [x] 正常同目录调用仍返回匹配本地 record 的 build ID，既有 record 负例语义不变。
- [x] 本卡运行不读取 credential、不调用 GH、网络、registry、Environment 或 production。

**Verification:**

- [x] `python3 scripts/deploy/test-image-run-record.py` 退出码 0，31/31 fixture 通过；覆盖 canonical sibling resolver、runner symlink entrypoint、缺失/非 regular/symlink sibling、hostile CWD decoy、resolver symlink 和 argv/source 不匹配，以及既有 record 行为。
- [x] fixture runner 与 resolver 的代码核查确认 path 拒绝发生在 record 读取前，且实现不含 GH、网络、credential 或外部命令调用；计划 command-contract 37 项通过。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 均退出码 0。
- [x] RUN_ID `prd-89-test-20261109t071912z` 的本地 `run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` 均退出码 0；33 组 284 passed、0 failed、0 ignored，测试资源通过 assert-cleaned 并清理。

**Full-suite trigger:** T-2：本地 image-record resolver 路径绑定。

**Dependencies:** PRD-76、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/resolve-image-record.py`、`scripts/deploy/test-image-run-record.py`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 文档说明本地 fixture runner 与 validator 的 root/path 约束；record schema 与状态语义不变，不涉及 GitHub 或生产配置。

**Rollback mode:** revert

**Migration and rollback:** N/A：路径或文件类型不符时在读取前拒绝本地 record。

**Security and privacy:** hostile CWD 不能替换 resolver；symlink 或 `argv[0]`/source path 不匹配时在读取 record 前拒绝；不读取凭证。

**Performance budget:** 只做有界本地路径校验，不增加文件读取或网络请求。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 image-record resolver 路径绑定; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=1; prod-files=0; scope=S; deps=PRD-76,DEP-02; writeset=序列化于 PRD-76; release=independent; split-from=PRD-76; exception=N/A`

### Task PRD-90: 本地 operations record fixture 同 root helper 绑定

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 让 PRD-77 的本地 record fixture 从自身 canonical module directory 载入 selector helper，不受 caller CWD 或同名文件影响；用纯本地临时文件验证 missing、non-regular、symlink helper 拒绝。此 fixture 不读取 pin、不执行 resolver 身份或授权操作。

**Out of scope:** 不实现或调用部署/release resolver，不读取 GH/Environment/pin、不执行授权工具；不连接 GitHub、Actions、network、registry、production 或外部服务。只验证 Python fixture 的本地模块 root；aggregate wiring 由 PRD-102 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| PRD-77 的 fixture 从同目录导入 selector helper，若按 module name 搜索会受当前 Python import path 影响 | PRD-77 `local_operations_record.py` 与 sibling selector |

**Acceptance criteria:**

- [x] record fixture 从自身 canonical module directory 解析 selector helper，不使用 caller CWD 搜索。
- [x] selector helper 以同一 root 的绝对路径加载，恶意 CWD 中同名 helper 不得执行。
- [x] 解析到的 helper 必须是与 fixture 同 root 的 regular file，路径及 SHA-256 read-back 对应同一文件。
- [x] helper 缺失时在任何 operation selection 前 fail-closed。
- [x] helper 是 directory 或其他 non-regular 类型时 fail-closed。
- [x] helper symlink 在加载或 selection 前 fail-closed。
- [x] entrypoint symlink、经 symlink parent 到达的非 canonical module path 均 fail-closed。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_root.py` 退出码 0，覆盖 hostile CWD 正例、同 root helper、missing/non-regular/symlink helper 与非 canonical entrypoint 拒绝。
- [x] `python3 scripts/test-infra/test_local_operations_record.py`、PRD-73 selector 与 PRD-82 wait fixture 重跑通过；`py_compile`、`bash -n scripts/ci/run-integration.sh`、plan command-contract 和 `libra diff --check` 通过；新 root fixture 接入本地 integration aggregate。
- [x] T-4 本地门通过：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得访问网络或外部服务。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入 `scripts/ci`。

**Dependencies:** PRD-77

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_record.py`、`scripts/test-infra/test_local_operations_record.py`、`scripts/test-infra/test_local_operations_root.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：仅本地 fixture 模块载入路径，不改变发布工具、安装操作、用户文档或公开接口。

**Rollback mode:** revert

**Migration and rollback:** N/A：fixture helper 缺失或路径类型不符时不执行 selection；revert 可恢复原 import。

**Security and privacy:** fixture 只从 canonical sibling 加载代码；不执行 GH 工具，不读取凭证或外部文件。

**Performance budget:** 每次载入只 stat 并哈希一个 sibling 文件；不扫描工作树或执行外部命令。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 operations record fixture 同 root helper 绑定; recovery=revert; complete=yes; self-contained=yes; AC=7/7; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-77; writeset=local-operations-root-binding; release=independent; split-from=PRD-77; exception=N/A`

### Task PRD-91: pin root 路径与权限拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 交付共享 `release-root.sh` 路径/权限校验并接入授权 wrapper，逐项拒绝不安全的信任根。

**Out of scope:** checkout/pin 状态由 PRD-92 承接；冒名工具由 PRD-93 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 合法根與相對路徑、symlink、caller 同根、錯誤 owner、可寫 root／父目錄及 wrapper canary 共八個場景通過；非 root fixture 使用真實 UID 與有界臨時根，不偽造 stat，失敗時無 GH/token 讀取 | `scripts/deploy/check-release-pins.sh --pin-root-path-fixtures` 輸出 `pin root path fixtures ok: 8` |
| `bash -n` 通過，`run-integration.sh` 已納入離線門；既有 wrapper、rotation、pin、CI 與 identity fixtures 全通過 | 2026-11-04 PRD-91 focused gate |
| canonical `/opt/orion2-tools/pin` 以 expected owner 0 通過實際路徑與祖先權限檢查；fmt、Clippy、workspace test/build、完整整合、隔離與證據檢查全通過 | `release-root.sh --check-pin-path`；RUN_ID `p91-int-20261104t072954z`；`evidence ok` |
| 實作提交 `63caaab0977532c60d5f79c41f27a7a0b6d27748` 的精確 main push CI 為 completed/success | [CI run 41794333877](https://github.com/gitmono-dev/orion2/actions/runs/41794333877) |

**Acceptance criteria:**

- [x] 相对 `PIN_TOOL_ROOT` 在任何 GH/token 读取前拒绝。
- [x] symlink `PIN_TOOL_ROOT` 在任何 GH/token 读取前拒绝。
- [x] 与 caller 相同的 `PIN_TOOL_ROOT` 在任何 GH/token 读取前拒绝。
- [x] root owner/mode 不符合授权身份及只读约束时，在任何 GH/token 读取前拒绝。
- [x] 任一父目录 group/world-writable 或 owner 不符时，在任何 GH/token 读取前拒绝。

**Verification:**

- [x] `scripts/deploy/check-release-pins.sh --pin-root-path-fixtures` 退出码 0，五类结果分别非零，canary 证明无 GH/token 读取；生产要求 root-owned，非 root fixture 使用显式 fixture owner 与安全边界，不伪造 stat。
- [x] `bash -n scripts/deploy/release-root.sh scripts/deploy/with-release-pins.sh scripts/deploy/check-release-pins.sh` 通过，`scripts/ci/run-integration.sh` 纳入该离线门。

**Full-suite trigger:** T-2：pin root 路径与权限。

**Dependencies:** PRD-86、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/release-root.sh`、`scripts/deploy/with-release-pins.sh`、`scripts/deploy/check-release-pins.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 定义 host root/父目录权限与 fixture owner 边界。

**Rollback mode:** revert

**Migration and rollback:** N/A：拒绝时不读取凭证、不改变环境。

**Security and privacy:** 不信任可写或调用者自有的 root。

**Performance budget:** 只检查固定路径的有限祖先，不递归遍历工作树。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=pin root 路径与权限拒绝; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=4; scope=M; deps=PRD-86,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-86; release=independent; split-from=PRD-86; exception=N/A`

### Task PRD-92: pin root checkout 与预期 SHA 拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 在任何 GH/token 读取前，以 out-of-band `ORION_EXPECTED_PIN_TOOL_SHA` 校验 root checkout；Environment 仅用于之后的交叉核对。

**Out of scope:** 路径与权限由 PRD-91 承接；冒名工具与最终轮换由 PRD-93 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 原版真实 fixture commit 的合法 checkout 与七类拒绝通过 | 2026-11-04 `scripts/deploy/check-release-pins.sh --pin-root-checkout-fixtures` 输出 `pin root checkout fixtures ok: 8` |
| 原版 `bash -n`、既有 wrapper/root/pin fixtures、fmt、Clippy、workspace test/build、完整整合、隔离与证据检查通过 | 2026-11-04 PRD-92 focused gate；RUN_ID `p92-int-20261104t081337z`；`evidence ok` |
| 检查器执行前的守门、配置回归、复审与精确提交 CI | 见下方「实施证据汇总」中的 PRD-92 记录 |

**Acceptance criteria:**

- [x] dirty root 在任何 GH/token 读取前拒绝。
- [x] attached HEAD 在任何 GH/token 读取前拒绝。
- [x] 缺少 out-of-band expected SHA 在任何 GH/token 读取前拒绝。
- [x] 非完整 40 位十六进制 expected SHA 在任何 GH/token 读取前拒绝。
- [x] root HEAD 与 out-of-band expected SHA 不符在任何 GH/token 读取前拒绝。
- [x] 本地验证后，Environment pin 缺失时在任何发布/写入前拒绝。
- [x] 本地验证后，Environment pin 与 out-of-band expected SHA 不符时在任何发布/写入前拒绝。

**Verification:**

- [x] `scripts/deploy/check-release-pins.sh --pin-root-checkout-fixtures` 退出码 0，两个合法场景与二十项拒绝分别验证；修改 checker、状态配置、嵌套元数据及预检查询失败或超时均在 checker 执行与 fake read 前拒绝，两项 checker 超时在 fake read 前拒绝，Environment 拒绝只在本地验证后使用 fake read。
- [x] `bash -n scripts/deploy/release-root.sh scripts/deploy/with-release-pins.sh scripts/deploy/check-release-pins.sh` 通过，全部离线 fixture 不读取真实 Environment。

**Full-suite trigger:** T-2：pin root checkout 与预期 SHA。

**Dependencies:** PRD-103、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/with-release-pins.sh`、`scripts/deploy/check-release-pins.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确 expected SHA 是每次执行必需的受保护非秘密输入，不是从候选 root 发现的值。

**Rollback mode:** revert

**Migration and rollback:** N/A：缺值或不符时停止，不能退回当前 HEAD。

**Security and privacy:** root 在处理 token 前已绑定外部预期 SHA。

**Performance budget:** 本地校验先于至多一次 pin 回读，不扫描历史。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=pin root checkout 与预期 SHA 拒绝; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=3; scope=S; deps=PRD-103,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-103; release=independent; split-from=PRD-86; exception=N/A`

### Task PRD-93: 冒名工具拒绝与最终 pin 轮换

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 验证 hostile CWD、说谎 gh-as、自接受 checker 与说谎 wrapper 均不能绕过外部固定根，并将最终 pin 轮换到本卡。

**执行阻断:** PRD-86 历史记录的旧 pin 所含轮换 helper 与角色 FD 契约不兼容；原登记命令缺少可靠的 checkout、工具内容和失败恢复校验，已撤下且不得执行。本卡改为登记 Verification 中不调用该 helper 的内联轮换命令与 Migration and rollback 中的只读判定命令，两者已通过离线 fixture；执行仍须本卡精确提交 CI 成功、取得本次授权并满足 Migration and rollback 所列现场前提。第 5、6 条验收由命令内联守门在任何 GH 或 token 读取前实现，不依赖 PRD-86 root 的代码。2026-11-07 在 `7391d5f` 的精确 CI 成功后取得当次授权，使用者完成 root 准备，阻断解除，本卡实际进入 in-progress；随后按下述现场前提执行一次轮换命令，退出 0 并回读确认，本卡改为 done / complete。计划与状态文件当时未单独登记 in-progress，该状态由本次收口提交补记。现场前提中，两个 root 及其祖先的属主与权限、clean detached HEAD、工具内容、token 文件元数据与无并发轮换进程经只读核验，`env -i`、受信 `PATH`、token 只以 FD 3、4 传入与调用上限由仓库外 harness 保证；单一操作者一项除确认无并发轮换进程外未另行核验；harness 未打开其他凭证文件，但未关闭自父进程继承的其他描述符，不继承其他凭证 FD 一项亦未另行核验；PRD-86 root 的检出与工具内容未改动，仅按授权由 root 加 genedna 只读 ACL，并由 root 以升级后的 Libra 打开；其 `.libra` 下的 `libra.db` 与对象索引修复锁文件于 07:27:53 UTC 被写入，均为 Libra 元数据，此后调用者的只读查询成功。现场核验与轮换结果见 Current evidence 及实施证据汇总。

**Out of scope:** 路径与 checkout/pin 由 PRD-91/92 承接；resolver 由后续卡承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正確外部路徑、hostile CWD、說謊 gh-as/checker/wrapper、自登記、dirty 與可寫 pin root 共八個場景通過；失敗時無不當 GH/token 調用 | `scripts/deploy/check-release-pins.sh --pin-impersonation-fixtures` 輸出 `pin impersonation fixtures ok: 8`；不證明歷史舊 root 的輪換流程 |
| 撤下舊輪換命令前，以 `shlex.split` 實際解析 37 個授權命令；五-token wrapper、解碼後 `bash -n`、operator gate 與 `cat-file -p` 通過，三類語法負例被拒絕 | 歷史 `--command-contract` 輸出 `command contract ok: 37`；此檢查不證明輪換語義 |
| 當時既有 wrapper/root/pin fixtures、`bash -n`、fmt、Clippy、workspace test/build、完整整合、隔離與證據檢查通過 | 2026-11-04 PRD-93 focused gate；RUN_ID `p93-fix-20261104t085655z`；`evidence ok`。rotation fixture 使用當時較新的 helper，僅檢查其他角色的 FD 環境變數被移除，未證明底層描述符已關閉，亦不能證明歷史 pin 所含 helper 兼容 |
| 舊 pin 的輪換 helper 與角色契約不相容，原命令守門及失敗恢復不足，已撤下 | 見下方「實施證據匯總」的 PRD-93 離線分析與隔離重現；該離線分析不核驗現場 root 與 pin |
| 卡內輪換命令只執行舊 root 在 PRD-86 提交的 gh-as、CI checker 與 pread；寫入並回讀確認後才執行目標 root 的 wrapper，只讀判定命令處置寫入後的不確定狀態 | `--legacy-rotation-fixtures` 輸出 `legacy rotation fixtures ok: 94`；34 個針對性變異均被拒絕，其中 33 個在具名場景失敗，守門文本變異在提取階段被拒絕；僅用 fixture root、fake GH 與合成 SHA，不證明現場 root、token 或 Environment |
| 登記相容輪換與只讀判定命令後共解析 38 個授權命令 | `--command-contract` 輸出 `command contract ok: 38` |
| 當前 rotation helper 在寫入嘗試後失敗時退出 3，不再以拒絕退出碼暗示舊 pin 已保留 | `rotate-release-pin.sh --offline-fixtures` 輸出 `release pin rotation offline fixtures ok: 15`；本卡輪換不調用此 helper |
| 實作提交 `7391d5fcc1d5ff495e1b64ef8b421f5273e34852` 的精確 main push CI 為 completed/success | [CI run 42337273905](https://github.com/gitmono-dev/orion2/actions/runs/42337273905) |
| 使用者以 root 將目標 root 重建為 `7391d5f` 的乾淨 detached 檢出，原目錄改名保留，並為兩個 root 加上 genedna 唯讀 ACL；兩個 root 及其祖先由 UID 0 擁有且組與其他使用者不可寫，HEAD 與將執行工具的 blob/SHA-256 相符 | 2026-11-07 07:28:43 UTC 觀察到兩個 root 均出現 genedna ACL 條目，07:30:30–07:30:33 UTC 只讀核驗確認其為 `r-x`、全部條目可讀並通過其餘檢查；07:30:59–07:33:23 UTC 以離線 gh 替身與假 token 對真實 root 預演兩條命令，均退出 0；替身記錄調用、對 CI 查詢回傳固定的成功結果並在本地保存 pin 值，預演未存取 GitHub |
| 卡內輪換命令在任何 GH 或 token 讀取前以內聯守門完成兩個 root 與祖先權限、clean detached HEAD 及工具 blob/SHA-256 檢查；CI 檢查後由 PRD-86 root 的 gh-as 登記並以 read 角色回讀 `ORION_PIN_TOOL_SHA=7391d5fcc1d5ff495e1b64ef8b421f5273e34852`，目標 root 的 wrapper 隨後驗證通過 | 2026-11-07 07:37:35–07:37:43 UTC 取得當次授權後執行一次，退出 0 並輸出 `release pin rotation complete:` 加該 SHA；Environment `updated_at` 為 07:37:40Z；07:38:18 UTC 以本機 gh 登入只讀回讀相同值，07:38:22 UTC 複核兩個 root 與十一個工具磁碟 SHA-256 未變 |

**Acceptance criteria:**

- [x] hostile CWD 中的 canary gh-as/checker 不被调用。
- [x] candidate gh-as 谎报 pin 时，外部 root fail-closed。
- [x] candidate checker 自接受时，外部 root fail-closed。
- [x] 说谎的新 wrapper 不能登记自身，因为 rotation 只执行旧 root 的 helper。
- [x] PRD-86 root 在任何 GH/token 读取前通过完整 root/ancestor 权限、clean detached HEAD 与 helper blob 校验。
- [x] PRD-86 root 在任何 GH/token 读取前独立核对 PRD-93 HEAD 与 wrapper blob。
- [x] 完整 CI 成功后，旧 root 登记最终 `ORION_PIN_TOOL_SHA=PRD-93 SHA`。
- [x] read 角色回读的最终 pin 等于 PRD-93 SHA，新 wrapper 随后正常运行。

**Verification:**

- [x] `scripts/deploy/check-release-pins.sh --pin-impersonation-fixtures` 退出码 0，分别验证 hostile CWD、说谎 gh-as、自接受 checker、说谎 wrapper 与正确外部路径，并验证 wrapper 对 dirty/writable pin root 的拒绝；此 fixture 不证明历史旧 root 的轮换流程。
- [x] `scripts/deploy/rotate-release-pin.sh --offline-fixtures` 与 `bash -n scripts/deploy/rotate-release-pin.sh` 通过，输出 `release pin rotation offline fixtures ok: 15`；当前 helper 的两个合法场景与十项拒绝覆盖具名角色 FD 的子进程关闭、无 dispatch、重复或非法 FD 及真实缩短超时，另三项证明写入、回读失败或回读不符时退出 3 并报告状态不确定。该 helper 供后续自本卡 root 的轮换使用，本卡轮换不调用它，亦不证明历史 pin 已修复。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0；登记兼容轮换与只读判定命令后当前解析 38 个命令。该模式必须用 Python3 `shlex.split` 实际解析所有卡的 `bash -euo pipefail -c`，断言每个授权包装恰好为 `bash`、`-euo`、`pipefail`、`-c`、解码后 script 五个 shell tokens，并对该 script 运行 `bash -n` 而非执行命令。只允许 PRD-83/86/93/97 的外部锚定登记例外，验证生产命令的 operator gate，并以负例拒绝嵌套引号错误、非五 token 包装及不带 `-p` 的 `libra cat-file`；不得只用正则截取 inner script。
- [x] `scripts/deploy/check-release-pins.sh --legacy-rotation-fixtures docs/plan/plan-20261030-production-rollout.md` 退出码 0，输出 `legacy rotation fixtures ok: 94`。该模式从本卡提取下一条轮换命令与 Migration and rollback 中的只读判定命令，断言两者的 root 守门文本相同，只把 owner 改为 fixture UID，并在部分场景降低 deadline 常数，然后以 `env -i` 在真实 Libra fixture root、fake GH 与合成 SHA 上执行原文；fake `sleep` 把判定命令的等待记入工具轨迹而不实际等待。轮换命令 76 例：成功 4 例，即正向、反向、私有临时目录删除失败时的正向，以及 wrapper 验证失败后保留正向环境、`PIN_TOOL_ROOT` 仍指向已改脏且组可写的新 root 的反向回滚；写入前守门拒绝 53 例，运行期写入前退出 2 共 11 例，写入后退出 3 共 7 例，wrapper 验证失败退出 4 共 1 例；只读判定命令 18 例。每例断言退出码、canary 未执行、无未列出的超时调用形式且私有临时目录已删除；拒绝例另断言无 GitHub 调用、命令自身的 Libra 查询均有界且登记值不变，其余各例按场景断言 GitHub 调用序列、工具调用轨迹（判定命令先等待 120 秒，其后每次读取前等待 10 秒）、登记值、输出及非 SHA 回读值不外泄；该反向回滚与同样保留新 root 的反向判定另断言新 root 不出现在任何工具或 Libra 调用中，两个删除失败场景断言退出码不变。旧 root 使用本 checkout 的 gh-as、CI checker 与 pread，并断言其 blob 与 PRD-86 提交 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 相同；CI 为浅克隆，旧 wrapper 按该提交第 1–12 与 70–81 行的命令路径原文模拟。不需要 token 或 Environment，不证明现场 root、token 文件或 Environment 状态。
- [x] 本卡最终实现提交的精确 CI 成功、取得本次授权并满足 Migration and rollback 所列现场前提后，操作者从该提交的本卡原文取命令，以 `env -i` 只传入 `PATH`、`HOME`、`ORION_PIN_ROTATION_MODE=forward`、`ORION_PREVIOUS_PIN_TOOL_SHA=a49bc485b0e6bc162cc7d9f35b3107eb4700540f`、值为该提交 SHA 的 `ORION_EXPECTED_PIN_TOOL_SHA`、`PRD86_TOOL_ROOT`、`PIN_TOOL_ROOT`、`ORION_RELEASE_READ_TOKEN_FD` 与 `ORION_RELEASE_VARIABLE_TOKEN_FD`，在不等于任一 root 的工作目录中执行 `bash -euo pipefail -c 'cmd=rotate; owner=0; deadline=900; umask 077; [[ -z "$(declare -F)" ]] || { printf "release pin rotation refused before write\n" >&2; exit 2; }; fail() { printf "release pin rotation refused before write\n" >&2; exit 2; }; unsure() { printf "release pin state indeterminate; run the read-only resolution command after this command has exited\n" >&2; exit 3; }; [[ "${SHELLOPTS@a}" != *x* && "${BASHOPTS@a}" != *x* ]] || fail; for v in BASH_ENV GITHUB_TOKEN ORION_RELEASE_DISPATCH_TOKEN_FD ${!GH_*} ${!PYTHON*} ${!LD_*}; do [[ ! -v $v ]] || fail; done; P="${ORION_PREVIOUS_PIN_TOOL_SHA:-}"; N="${ORION_EXPECTED_PIN_TOOL_SHA:-}"; M="${ORION_PIN_ROTATION_MODE:-}"; OLD="${PRD86_TOOL_ROOT:-}"; NEW="${PIN_TOOL_ROOT:-}"; RFD="${ORION_RELEASE_READ_TOKEN_FD:-}"; VFD="${ORION_RELEASE_VARIABLE_TOKEN_FD:-}"; CWD="$(pwd -P)"; [[ $P =~ ^[0-9a-f]{40}$ && $N =~ ^[0-9a-f]{40}$ && $P != "$N" ]] || fail; if [[ $M == forward ]]; then SRC=$P; DST=$N; W=$NEW; elif [[ $M == reverse ]]; then SRC=$N; DST=$P; W=$OLD; else fail; fi; [[ $RFD =~ ^[1-9][0-9]{0,8}$ && $VFD =~ ^[1-9][0-9]{0,8}$ ]] || fail; (( RFD >= 3 && VFD >= 3 && RFD != VFD )) || fail; fdok() { local k; [[ -f /proc/self/fd/$1 ]] || fail; k="$(stat -Lc "%F:%u:%a" "/proc/self/fd/$1")" || fail; [[ $k == "regular file:$(id -u):400" || $k == "regular file:$(id -u):600" ]] || fail; }; fdok "$RFD"; fdok "$VFD"; [[ "$(stat -Lc %d:%i "/proc/self/fd/$RFD")" != "$(stat -Lc %d:%i "/proc/self/fd/$VFD")" ]] || fail; bl() { timeout --signal=TERM --kill-after=5s 30s libra "$@"; }; chkp() { local r=$1 q o w c; [[ $r == /* && $r != / && -d $r && ! -L $r ]] || fail; c="$(realpath -e -- "$r")" || fail; [[ $c == "$r" && $r != "$CWD" ]] || fail; q=$r; while :; do [[ -d $q && ! -L $q ]] || fail; o="$(stat -c %u -- "$q")" || fail; if [[ $q == "$r" ]]; then [[ $o == "$owner" ]] || fail; else [[ $o == 0 || $o == "$owner" ]] || fail; fi; w="$(find "$q" -maxdepth 0 -perm /022)" || fail; [[ -z $w ]] || fail; [[ $q != / ]] || break; q="$(dirname -- "$q")" || fail; done; }; chkc() { local r=$1 s=$2 h rc=0; (cd "$r" || exit 2; bl status --quiet --exit-code --no-branch --untracked-files=all) >/dev/null 2>&1 || fail; (cd "$r" || exit 2; bl symbolic-ref -q HEAD) >/dev/null 2>&1 || rc=$?; [[ $rc == 1 ]] || fail; h="$(cd "$r" && bl rev-parse HEAD 2>/dev/null)" || fail; [[ $h == "$s" ]] || fail; }; chkt() { local r=$1 s=$2 p="scripts/deploy/$3" b e a; [[ -f $r/$p && ! -L $r/$p ]] || fail; b="$(cd "$r" && bl ls-tree --format "%(objectname)" "$s" "$p" 2>/dev/null)" || fail; [[ $b =~ ^[0-9a-f]{40}$ ]] || fail; e="$(cd "$r" && bl cat-file -p "$b" 2>/dev/null | sha256sum)" || fail; a="$(sha256sum < "$r/$p")" || fail; [[ ${e%% *} =~ ^[0-9a-f]{64}$ && ${a%% *} == "${e%% *}" ]] || fail; }; chkp "$OLD"; chkc "$OLD" "$P"; for t in gh-as.sh check-ci-green.sh pread-token.py with-release-pins.sh check-release-pins.sh; do chkt "$OLD" "$P" "$t"; done; for t in gh-as.sh check-ci-green.sh with-release-pins.sh check-release-pins.sh; do [[ -x $OLD/scripts/deploy/$t ]] || fail; done; if [[ $M == forward ]]; then [[ $NEW != "$OLD" ]] || fail; chkp "$NEW"; chkc "$NEW" "$N"; for t in with-release-pins.sh release-root.sh gh-as.sh pread-token.py check-ci-green.sh check-release-pins.sh; do chkt "$NEW" "$N" "$t"; done; for t in with-release-pins.sh release-root.sh gh-as.sh check-ci-green.sh check-release-pins.sh; do [[ -x $NEW/scripts/deploy/$t ]] || fail; done; fi; end=$((SECONDS + deadline)); due() { (( SECONDS < end )) || fail; }; T="$(mktemp -d)" || fail; cln() { rm -rf -- "$T" || :; }; trap cln EXIT; run() { local role=$1 lim=$2; shift 2; ( if [[ $role == read ]]; then exec {VFD}<&-; unset ORION_RELEASE_VARIABLE_TOKEN_FD; else exec {RFD}<&-; unset ORION_RELEASE_READ_TOKEN_FD; fi; export TMPDIR="$T"; exec timeout --signal=TERM --kill-after=5s "$lim" "$@" 2>/dev/null ); }; GA="$OLD/scripts/deploy/gh-as.sh"; if [[ $M == forward ]]; then due; id="$(run read 45s "$OLD/scripts/deploy/check-ci-green.sh" "$N")" || fail; [[ $id =~ ^[1-9][0-9]{0,19}$ ]] || fail; fi; due; cur="$(run read 30s "$GA" read -- variable get ORION_PIN_TOOL_SHA --env production)" || fail; if [[ $cur != "$SRC" ]]; then if [[ $cur =~ ^[0-9a-f]{40}$ ]]; then printf "current pin %s is not the rotation source\n" "$cur" >&2; fi; fail; fi; due; printf "release pin write attempted: %s\n" "$DST"; run variable 30s "$GA" variable -- variable set ORION_PIN_TOOL_SHA --env production --body "$DST" >/dev/null || unsure; got="$(run read 30s "$GA" read -- variable get ORION_PIN_TOOL_SHA --env production)" || unsure; [[ $got == "$DST" ]] || unsure; export PIN_TOOL_ROOT="$W" ORION_EXPECTED_PIN_TOOL_SHA="$DST"; run read 300s "$W/scripts/deploy/with-release-pins.sh" >/dev/null || { printf "release pin registered as %s but wrapper verification failed; no release\n" "$DST" >&2; exit 4; }; printf "release pin rotation complete: %s\n" "$DST"'`；仅当退出 0 且输出 `release pin rotation complete:` 加该 SHA 时完成轮换、回读与新 wrapper 验证，其他退出状态按 Migration and rollback 处置。

**Full-suite trigger:** T-2：冒名工具拒绝与 pin 轮换。

**Dependencies:** PRD-92、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/with-release-pins.sh`、`scripts/deploy/check-release-pins.sh`、`scripts/deploy/rotate-release-pin.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总。增加 rotation helper 以修复其角色描述符继承；不能借此修改历史已固定提交。

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** `docs/operations/release.md` 记录本卡两条命令、信任锚、退出码处置与现场前提。最终 pin root 更新到 PRD-93；旧 root 的内联轮换例外只限本卡两条命令，不授予其他命令。较新 helper 在每个子进程关闭其他具名角色 FD，要求 read/variable FD 数字规范且互不相同，写入尝试后的失败改为退出 3；host 仍须禁止未列出的凭证 FD 继承。

**Rollback mode:** revert

**Migration and rollback:** 写入尝试之后无法从失败退出码判断已登记值，因此不得把任何失败退出码当作旧 pin 已保留的证据；历史 helper 没有这一恢复路径，本卡不调用它。轮换命令在输出 `release pin write attempted:` 之前的拒绝都以退出 2 结束，含守门、CI 检查、写入前读取、期限届满及当前值不是源值；此时本次调用未尝试写入，pin 未被本次调用改变，当前值不是源值时，仅在其为 40 位小写十六进制 SHA 时输出该值。写入前的意外错误（如工作目录已被删除或输出失败）不属拒绝，可能以其他非零状态结束。写入调用失败或超时、回读失败或回读不符时退出 3，表示状态不确定；其他非零状态（含信号终止）同样按退出 3 处置。退出 4 表示回读确认目标值已登记但目标 root 的 wrapper 验证失败，不得发布：正向模式以 `ORION_PIN_ROTATION_MODE=reverse` 重新执行同一轮换命令把 pin 恢复为源值，反向模式不读取也不执行新 root，改以旧 root 的 wrapper 验证；反向模式本身退出 4 时上报。退出 3 后须等轮换命令已退出，再以相同模式、SHA 与 root、只传 read FD 执行下列只读判定命令；提前运行的结果不可信。判定命令等待 120 秒后每隔 10 秒读取三次：三次一致且等于目标值并通过该模式的 wrapper 验证时退出 0；三次一致且等于源值时退出 5，表示等待期后未观察到写入，重新确认授权后可重试轮换，重试仍须先读到源值才写入；目标值已登记但 wrapper 验证失败时退出 4，处置同轮换命令的退出 4；读取失败、不一致或读到第三个值时退出 3，不得发布并上报；守门拒绝时退出 2 且未读取 Environment；其他非零状态同样按 3 处置。等待期后才落地的延迟写入只会把 pin 设为该次目标值，发布入口仍以带外预期 SHA 回读并 fail-closed。

- 现场前提：取得本次授权；同一时间只有一名操作者且无并发轮换；PRD-86 root 保持在 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 且未改动，目标 root 在本卡最终实现提交新建，两者及其祖先均由 UID 0 拥有且组与其他用户不可写；调用者对两个 root 的 Libra 只读查询须能成功，否则命令在 GH 前拒绝；read token 与仅供轮换命令使用的 variable token 为调用者拥有、模式 0400 或 0600 的不同文件，以不小于 3 的 FD 传入，判定命令在设置了 `ORION_RELEASE_VARIABLE_TOKEN_FD` 时拒绝；`PATH` 只含受信工具，以 `env -i` 启动且不继承其他凭证 FD；host 为整个调用设上限。
- 只读判定命令：`bash -euo pipefail -c 'cmd=resolve; owner=0; settle=120; gap=10; umask 077; [[ -z "$(declare -F)" ]] || { printf "release pin resolution refused\n" >&2; exit 2; }; fail() { printf "release pin resolution refused\n" >&2; exit 2; }; unres() { printf "release pin state unresolved; no release; escalate\n" >&2; exit 3; }; [[ "${SHELLOPTS@a}" != *x* && "${BASHOPTS@a}" != *x* ]] || fail; for v in BASH_ENV GITHUB_TOKEN ORION_RELEASE_DISPATCH_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD ${!GH_*} ${!PYTHON*} ${!LD_*}; do [[ ! -v $v ]] || fail; done; P="${ORION_PREVIOUS_PIN_TOOL_SHA:-}"; N="${ORION_EXPECTED_PIN_TOOL_SHA:-}"; M="${ORION_PIN_ROTATION_MODE:-}"; OLD="${PRD86_TOOL_ROOT:-}"; NEW="${PIN_TOOL_ROOT:-}"; RFD="${ORION_RELEASE_READ_TOKEN_FD:-}"; CWD="$(pwd -P)"; [[ $P =~ ^[0-9a-f]{40}$ && $N =~ ^[0-9a-f]{40}$ && $P != "$N" ]] || fail; if [[ $M == forward ]]; then SRC=$P; DST=$N; W=$NEW; elif [[ $M == reverse ]]; then SRC=$N; DST=$P; W=$OLD; else fail; fi; [[ $RFD =~ ^[1-9][0-9]{0,8}$ ]] || fail; (( RFD >= 3 )) || fail; fdok() { local k; [[ -f /proc/self/fd/$1 ]] || fail; k="$(stat -Lc "%F:%u:%a" "/proc/self/fd/$1")" || fail; [[ $k == "regular file:$(id -u):400" || $k == "regular file:$(id -u):600" ]] || fail; }; fdok "$RFD"; bl() { timeout --signal=TERM --kill-after=5s 30s libra "$@"; }; chkp() { local r=$1 q o w c; [[ $r == /* && $r != / && -d $r && ! -L $r ]] || fail; c="$(realpath -e -- "$r")" || fail; [[ $c == "$r" && $r != "$CWD" ]] || fail; q=$r; while :; do [[ -d $q && ! -L $q ]] || fail; o="$(stat -c %u -- "$q")" || fail; if [[ $q == "$r" ]]; then [[ $o == "$owner" ]] || fail; else [[ $o == 0 || $o == "$owner" ]] || fail; fi; w="$(find "$q" -maxdepth 0 -perm /022)" || fail; [[ -z $w ]] || fail; [[ $q != / ]] || break; q="$(dirname -- "$q")" || fail; done; }; chkc() { local r=$1 s=$2 h rc=0; (cd "$r" || exit 2; bl status --quiet --exit-code --no-branch --untracked-files=all) >/dev/null 2>&1 || fail; (cd "$r" || exit 2; bl symbolic-ref -q HEAD) >/dev/null 2>&1 || rc=$?; [[ $rc == 1 ]] || fail; h="$(cd "$r" && bl rev-parse HEAD 2>/dev/null)" || fail; [[ $h == "$s" ]] || fail; }; chkt() { local r=$1 s=$2 p="scripts/deploy/$3" b e a; [[ -f $r/$p && ! -L $r/$p ]] || fail; b="$(cd "$r" && bl ls-tree --format "%(objectname)" "$s" "$p" 2>/dev/null)" || fail; [[ $b =~ ^[0-9a-f]{40}$ ]] || fail; e="$(cd "$r" && bl cat-file -p "$b" 2>/dev/null | sha256sum)" || fail; a="$(sha256sum < "$r/$p")" || fail; [[ ${e%% *} =~ ^[0-9a-f]{64}$ && ${a%% *} == "${e%% *}" ]] || fail; }; chkp "$OLD"; chkc "$OLD" "$P"; for t in gh-as.sh check-ci-green.sh pread-token.py with-release-pins.sh check-release-pins.sh; do chkt "$OLD" "$P" "$t"; done; for t in gh-as.sh check-ci-green.sh with-release-pins.sh check-release-pins.sh; do [[ -x $OLD/scripts/deploy/$t ]] || fail; done; if [[ $M == forward ]]; then [[ $NEW != "$OLD" ]] || fail; chkp "$NEW"; chkc "$NEW" "$N"; for t in with-release-pins.sh release-root.sh gh-as.sh pread-token.py check-ci-green.sh check-release-pins.sh; do chkt "$NEW" "$N" "$t"; done; for t in with-release-pins.sh release-root.sh gh-as.sh check-ci-green.sh check-release-pins.sh; do [[ -x $NEW/scripts/deploy/$t ]] || fail; done; fi; T="$(mktemp -d)" || fail; cln() { rm -rf -- "$T" || :; }; trap cln EXIT; run() { local lim=$1; shift; ( export TMPDIR="$T"; exec timeout --signal=TERM --kill-after=5s "$lim" "$@" 2>/dev/null ); }; GA="$OLD/scripts/deploy/gh-as.sh"; sleep "$settle"; r1="$(run 30s "$GA" read -- variable get ORION_PIN_TOOL_SHA --env production)" || unres; sleep "$gap"; r2="$(run 30s "$GA" read -- variable get ORION_PIN_TOOL_SHA --env production)" || unres; sleep "$gap"; r3="$(run 30s "$GA" read -- variable get ORION_PIN_TOOL_SHA --env production)" || unres; [[ $r1 =~ ^[0-9a-f]{40}$ && $r1 == "$r2" && $r2 == "$r3" ]] || unres; if [[ $r1 == "$SRC" ]]; then printf "release pin resolved: target not observed after settle; current value is the source %s\n" "$SRC"; exit 5; fi; if [[ $r1 != "$DST" ]]; then printf "release pin observed %s, neither source nor target\n" "$r1" >&2; unres; fi; export PIN_TOOL_ROOT="$W" ORION_EXPECTED_PIN_TOOL_SHA="$DST"; run 300s "$W/scripts/deploy/with-release-pins.sh" >/dev/null || { printf "release pin target %s observed but wrapper verification failed; no release\n" "$DST" >&2; exit 4; }; printf "release pin resolved: target %s registered and verified\n" "$DST"'`

**Security and privacy:** 只允许非秘密 SHA 进入登记与证据。两条命令以审查后的卡内原文和旧 root 在 PRD-86 提交的工具为信任锚，取代历史 helper：任何 GH 或 token 读取前，先校验 root 与祖先的属主和权限、clean detached HEAD 等于预期 SHA，以及将执行工具的 blob 与磁盘内容；拒绝导入的 shell 函数、导出的 shell 选项、`BASH_ENV`、`GITHUB_TOKEN`、任何 `GH_*`、`PYTHON*`、`LD_*` 变量与 dispatch FD。这些检查只防误继承，不能抵御恶意环境：bash 在命令开始前即已读取 `BASH_ENV`，导出的函数也可遮蔽检查所用的内建命令，故必须以 `env -i` 与受信 `PATH` 启动。每个 gh-as、CI checker 与 wrapper 子进程只保留自身角色的 FD 与变量，使用本次调用私有、退出时删除的 `TMPDIR`（删除失败不改变退出状态），其 stderr 被丢弃；Libra 与系统工具仍继承传入的 token FD，故 `PATH` 须只含受信工具。非 SHA 回读值不输出。

**Performance budget:** 离线 canary 与一次有界轮换，不扫描无界历史。命令内每次 Libra 与 gh-as 调用 30 秒、CI 检查 45 秒、wrapper 验证 300 秒，各另有 5 秒强制终止宽限；轮换命令在本地守门完成后 900 秒内未开始写入即以退出 2 拒绝，判定命令固定等待 120 秒并以 10 秒间隔读取三次。整个调用仍须由 host 设上限。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=冒名工具拒绝与最终 pin 轮换; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=5/8; landing=1; prod-files=3; scope=S; deps=PRD-92,DEP-02,DEP-PRD-01,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-92; release=independent; split-from=PRD-86; exception=N/A`

### Task PRD-94: fault sentinel 负例

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 独立验证 ambient 启用与 sentinel 缺失、错配、错误 RUN_ID 均在任何安装写入前拒绝。

**Out of scope:** 临时根正例与 staging/生产/默认根由 PRD-88 承接；失败恢复由 PRD-80 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| sentinel 的存在、内容与命名空间是不同失败结果 | R19 G-03 审查 |

**Acceptance criteria:**

- [ ] 只有 ambient `ORION_TEST_FAULT_INJECTION=1` 时拒绝且安装状态不变。
- [ ] sentinel 缺失时拒绝且安装状态不变。
- [ ] sentinel 内容错配时拒绝且安装状态不变。
- [ ] sentinel 非 regular file 时拒绝且安装状态不变。
- [ ] sentinel 为 symlink 时拒绝且安装状态不变。
- [ ] sentinel 属于其他 RUN_ID root 时拒绝且安装状态不变。

**Verification:**

- [ ] `scripts/deploy/check-installer-install.sh --fault-sentinel-fixtures` 退出码 0，六类结果分别非零，逐项比较安装根、ops.env、current 与 record 前后快照，installer 不自动创建 sentinel。
- [ ] `bash -n scripts/deploy/install-operations.sh scripts/deploy/check-installer-install.sh` 通过，`scripts/ci/run-integration.sh` 包含此非 root fixture 门。

**Full-suite trigger:** T-2：fault sentinel 负例。

**Dependencies:** PRD-88、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/install-operations.sh`、`scripts/deploy/check-installer-install.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 逐项列出 sentinel 失败语义，不扩大故障注入范围。

**Rollback mode:** revert

**Migration and rollback:** N/A：拒绝不改变旧安装。

**Security and privacy:** ambient 环境不能制造写入或伪造测试授权。

**Performance budget:** 只做本地 sentinel 与 RUN_ID 校验。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=fault sentinel 负例; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=PRD-88,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-88; release=independent; split-from=PRD-88; exception=N/A`

### Task PRD-95: 本地 image-record resolver root 权限拒绝

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 加固本地 image-record resolver 的文件系统信任根：从实际 resolver 文件所在目录逐级核对 canonical 目录、属主与写权限，并拒绝可被非信任用户改写的工具文件；hostile CWD 不改变实际 resolver root。

**Out of scope:** resolver 入口文件与 test runner 的同目录绑定由 PRD-89 承接；aggregate 由 PRD-101 承接；GitHub CI、fixed detached checkout、production Environment 与最终远端 SHA pin 登记不属于当前设计。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| resolver 在读 record 前验证入口文件身份/权限，并逐级验证 canonical 祖先目录、root/euid 属主及 group/other 写权限 | `scripts/deploy/resolve-image-record.py::verify_entrypoint_paths`、`verify_directory_chain` |
| 离线 suite 覆盖可信 root、symlink ancestor、非可信 owner、group/other-writable directory/file、拒绝先于 record read 与 hostile CWD | `scripts/deploy/test-image-run-record.py`，39/39 通过 |

**Acceptance criteria:**

- [x] resolver 源文件所在的每个祖先均为 canonical directory，属主为 root 或当前有效用户；拒绝 symlink 与非可信属主。
- [x] 祖先目录的 group/other 写权限一律拒绝，sticky shared directory 除外；resolver 文件必须为 regular、非 symlink，且 group/other 不可写。
- [x] 任一不可信 root 或文件状态均以稳定 `root` 原因、非零退出、空 stdout 拒绝，且在读取 image record 前完成拒绝。
- [x] 安全的当前本地 root 通过；hostile CWD 不能替换 resolver 路径或改变其 root。
- [x] 离线专属 fixtures 覆盖安全 root、symlink ancestor、group/other-writable directory 和 resolver file，以及拒绝发生在 record read 前。
- [x] 本卡只在本机执行，不读取 credential、不访问网络、GitHub、registry、Environment 或 production；不登记远端 pin。

**Verification:**

- [x] `python3 scripts/deploy/test-image-run-record.py` 退出码 0；39/39 fixtures 通过，含安全 root 接受、symlink/非可信 owner/写权限拒绝，且拒绝时 record reader 未运行。
- [x] `scripts/deploy/check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 退出码 0，36 项计划命令契约通过。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 均退出码 0。
- [x] RUN_ID `prd-95-test-20261109t083835z` 的本地 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` 均退出码 0；image-record fixture 显示 39/39，33 个 integration groups 共 284 passed、0 failed、0 ignored，test-infra 资源清理。

**Full-suite trigger:** T-2：本地 resolver trust-root 安全边界。

**Dependencies:** PRD-101、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/resolve-image-record.py`、`scripts/deploy/test-image-run-record.py`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 说明本地 resolver 的 canonical 文件系统 root 所有权与写权限约束；record schema、Mega2 build interface 与远端配置不变。

**Rollback mode:** revert

**Migration and rollback:** N/A：回退仅移除 resolver 文件系统 root 检查与对应 fixtures。

**Security and privacy:** hostile CWD 不得替换工具路径；不可由 root/当前用户可信控制的目录或 resolver 文件在读取 record 前拒绝。

**Performance budget:** 每次调用只逐级 `lstat` 有界的 resolver 路径祖先，不增加网络或持久化操作。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 image-record resolver 文件系统 trust root; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=4/8; landing=2; prod-files=0; scope=S; deps=PRD-101,DEP-02; writeset=序列化于 PRD-101; release=independent; split-from=PRD-89; exception=N/A`

### Task PRD-96: 本地 operations fixture 固定根与 SHA-256 读回

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 加固本机 operations fixture aggregate 的固定根来源：只从 canonical 本地测试目录读取固定 fixture 源码，生成有界 bundle SHA-256，在私有临时目录写入并读回本地 source identity record；以 hostile CWD 与不可信路径/记录夹具证明执行不会被重定向。

**Out of scope:** 不实现部署/release resolver，不创建 `resolve-operations-run.sh`，不读取 GitHub Environment 或 pin，不写入 protected variable，不调用 GH、Actions、网络、registry、production 或外部服务。PRD-90 的 selector helper 同 root 语义与 PRD-102 的 aggregate failure propagation 保持不变。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地 fixture aggregate 可直接用固定绝对路径启动四个独立 fixture 子进程 | PRD-102 `local_operations_aggregate.py` 与 4/4 failure-propagation tests |
| 当前 checkout 没有 operations release resolver；resolver checker 仅提供 image mode | `scripts/deploy/resolve-operations-run.sh` 不存在；`check-release-resolvers.sh` usage/dispatch 仅列 image modes |
| 本地 fixed-root suite 覆盖相对/非 canonical/symlink root、hostile CWD、source/record symlink、篡改与 source SHA-256 私有记录读回 | 13/13 `test_local_operations_fixed_root.py`；集成 aggregate 中 fixed-root suite 独立退出码为 0 |
| PRD-96 local integration 与 T-4 gates 均通过 | RUN_ID `prd-96-final-20261109t2147z`：33 组/284 passed/0 failed/0 ignored、`evidence ok`、六个 RUN_ID cleanup 全通过；fmt、Clippy、`.env.test` workspace tests、test-target build 均退出 0 |

**Acceptance criteria:**

- [x] 相对、symlink、非 canonical 或非目录的本地 fixture root 在运行任何 child runner 前拒绝。
- [x] source bundle 只接受清单内的 regular non-symlink 文件；文件在 bounded read 前后发生身份/大小/mtime 变化时拒绝。
- [x] 本地 source identity record 在私有临时目录以 exclusive create 和 `0600` 写入并读回；畸形、symlink、被篡改记录或 source SHA 不匹配均拒绝。
- [x] hostile CWD 中的同名 canary 不改变被选择的 canonical root/source，不能在 root 校验失败时被调用。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_fixed_root.py` 退出码 0，覆盖 root/source/record 拒绝、bounded hash read-back 与 hostile CWD canary。
- [x] `python3 scripts/test-infra/local_operations_aggregate.py` 退出码 0，单独运行 PRD-96 fixed-root suite 及 PRD-73/82/77/90 fixtures；`test_local_operations_aggregate.py`、`py_compile`、plan command-contract 与 `libra diff --check` 通过。
- [x] T-4 本地门通过：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得访问网络或外部服务。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入 PRD-102 本地 aggregate。

**Dependencies:** PRD-102

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_fixed_root.py`、`scripts/test-infra/test_local_operations_fixed_root.py`、`scripts/test-infra/local_operations_aggregate.py`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：只扩展本地测试 fixture，不改变发布工具、运行时配置或公开接口。

**Rollback mode:** revert

**Migration and rollback:** N/A：revert 移除本地 fixed-root fixture 与 aggregate 注册，不留持久数据。

**Security and privacy:** 仅哈希合成/checkout 中的测试源码；本地临时 source identity record 权限为 `0600`，不读取凭证、Environment 或 pin。

**Performance budget:** 哈希清单内有界测试文件并执行一次读回，不扫描无界目录或访问外部服务。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 operations fixture 固定根与 source SHA-256 读回; recovery=revert; complete=yes; self-contained=yes; AC=4/4; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-102; writeset=local-operations-fixed-root; release=independent; split-from=PRD-90; exception=N/A`

### Task PRD-97: 生产操作工具 provenance 与 pin

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 冻结 PRD-106 的最终线上脚本，交付 `check-operator-provenance.sh` 与 `--operator-root` 守门；release/operator 共用同一个 `ORION_PIN_TOOL_SHA`，不执行第二次远端变量写。

**Out of scope:** 离线契约由 PRD-68 承接；线上实现与最终隔离由 PRD-98/99/100/104/105/106 承接；实际执行由 PRD-24/17/50 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 两次独立 Environment 写不能构成原子操作，线上脚本也必须先完成实现 | R20 operator/pin 审查 |

**Acceptance criteria:**

- [ ] 缺少 out-of-band expected operator SHA 时，在任何 operator 工具或 host 写入前拒绝。
- [ ] `OPERATOR_TOOL_ROOT` HEAD 与 expected operator SHA 不符时，在任何工具或 host 写入前拒绝。
- [ ] 任一操作工具 blob 与共享 pin tree 不符时，在任何工具或 host 写入前拒绝。
- [ ] PRD-24/17/50 使用完全相同的 `check-cutover.sh` blob，且这些卡不再修改该文件。
- [ ] PRD-93 root 在任何 GH/token 读取前通过完整 root/ancestor 权限、clean detached 与 helper blob 校验。
- [ ] PRD-93 root 在任何 GH/token 读取前独立核对 PRD-97 HEAD 及 wrapper/operator checker blob。
- [ ] 完整 CI 成功后，旧 root 只登记 `ORION_PIN_TOOL_SHA=PRD-97 SHA`。
- [ ] read 角色回读同一共享 pin 等于 PRD-97 SHA，release/operator root 随后均通过守门。

**Verification:**

- [ ] `scripts/deploy/check-cutover.sh rehearse --offline && scripts/deploy/check-cutover.sh cutover --offline && scripts/deploy/check-cutover.sh observe --offline && scripts/deploy/check-cutover.sh isolation --offline && scripts/deploy/check-operator-provenance.sh --offline-fixtures && scripts/ci/check-deployment-artifacts.sh` 全部退出码 0，对 PRD-106 最终 blob 重跑三种线上模式及全模式 isolation，再验证 expected 缺值、HEAD/blob 错配、冻结集合、正确路径与 dirty/writable old root 在 token 前拒绝。
- [ ] `bash -n scripts/deploy/with-release-pins.sh scripts/deploy/check-operator-provenance.sh` 通过，`check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md` 验证三个生产命令均有 operator gate。
- [ ] 本卡 CI 成功后执行 `bash -euo pipefail -c 'test -n "${PRD93_TOOL_ROOT}" && test -n "${PIN_TOOL_ROOT}" && test -n "${OPERATOR_TOOL_ROOT}" && test -n "${ORION_PREVIOUS_PIN_TOOL_SHA}" && test -n "${ORION_EXPECTED_PIN_TOOL_SHA}" && test -n "${ORION_EXPECTED_OPERATOR_TOOL_SHA}" && export PRD93_TOOL_ROOT PIN_TOOL_ROOT OPERATOR_TOOL_ROOT ORION_PREVIOUS_PIN_TOOL_SHA ORION_EXPECTED_PIN_TOOL_SHA ORION_EXPECTED_OPERATOR_TOOL_SHA && check_root() { q="$1"; while :; do test "${q:0:1}" = "/" && test -d "${q}" && ! test -L "${q}" && test "$(stat -c "%u" "${q}")" -eq 0 && test -z "$(find "${q}" -maxdepth 0 -perm /022)" || return 1; if test "${q}" = "/"; then return 0; fi; q="$(dirname "${q}")"; done; }; test "${PRD93_TOOL_ROOT:0:1}" = "/" && test "${PIN_TOOL_ROOT:0:1}" = "/" && test "${PIN_TOOL_ROOT}" = "${OPERATOR_TOOL_ROOT}" && test "${PRD93_TOOL_ROOT}" != "${PIN_TOOL_ROOT}" && check_root "${PRD93_TOOL_ROOT}" && check_root "${PIN_TOOL_ROOT}" && test -z "$(cd "${PRD93_TOOL_ROOT}" && libra status --short)" && test -z "$(cd "${PIN_TOOL_ROOT}" && libra status --short)" && ! (cd "${PRD93_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && ! (cd "${PIN_TOOL_ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) && test "$(cd "${PRD93_TOOL_ROOT}" && libra rev-parse HEAD)" = "${ORION_PREVIOUS_PIN_TOOL_SHA}" && test "$(cd "${PIN_TOOL_ROOT}" && libra rev-parse HEAD)" = "${ORION_EXPECTED_PIN_TOOL_SHA}" && test "${ORION_EXPECTED_OPERATOR_TOOL_SHA}" = "${ORION_EXPECTED_PIN_TOOL_SHA}" && EXPECTED_HELPER_BLOB="$(cd "${PRD93_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_PREVIOUS_PIN_TOOL_SHA}" scripts/deploy/rotate-release-pin.sh)" && test "$(cd "${PRD93_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/rotate-release-pin.sh)" = "${EXPECTED_HELPER_BLOB}" && test "$(cd "${PRD93_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_HELPER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${PRD93_TOOL_ROOT}/scripts/deploy/rotate-release-pin.sh" | cut -d\  -f1)" && EXPECTED_OPERATOR_CHECKER_BLOB="$(cd "${PRD93_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" "${ORION_EXPECTED_PIN_TOOL_SHA}" scripts/deploy/check-operator-provenance.sh)" && test "$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format "%(objectname)" HEAD scripts/deploy/check-operator-provenance.sh)" = "${EXPECTED_OPERATOR_CHECKER_BLOB}" && test "$(cd "${PRD93_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_OPERATOR_CHECKER_BLOB}" | sha256sum | cut -d\  -f1)" = "$(sha256sum "${PIN_TOOL_ROOT}/scripts/deploy/check-operator-provenance.sh" | cut -d\  -f1)" && (cd "${PRD93_TOOL_ROOT}" && scripts/deploy/rotate-release-pin.sh --new-root "${PIN_TOOL_ROOT}" --expected-new-sha "${ORION_EXPECTED_PIN_TOOL_SHA}" --pin-name ORION_PIN_TOOL_SHA) && "${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh" --operator-root "${OPERATOR_TOOL_ROOT}"'`，旧 root 只登记一个共享 pin，新 root 只负责只读校验。

**Full-suite trigger:** T-5：生产操作工具 provenance。

**Dependencies:** PRD-106、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-03、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/with-release-pins.sh`、`scripts/deploy/check-operator-provenance.sh`、`scripts/ci/run-integration.sh`、`docs/operations/cutover.md`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确线上实现冻结点与单一共享 pin，不宣称两个远端写具有原子性。

**Rollback mode:** compensating

**Migration and rollback:** 失败保留原调用路径，只有共享 pin 已回读一致才允许使用新 root。

**Security and privacy:** 旧 root 的完整权限、checkout 与 helper blob 均在 write token 前验证；不记录秘密。

**Performance budget:** 有界 root/ancestor/blob 校验与一次变量写，不增加业务请求。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=生产操作工具 provenance 与 pin; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=PRD-106,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-03,DEP-PRD-04; writeset=序列化于 PRD-106; release=independent; split-from=PRD-24; exception=N/A`

### Task PRD-98: online rehearsal 实现

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 `check-cutover.sh` 实现维护 client A→B→A、候选 health/ready、首次回滚与失败恢复，使用 fake proxy/host 离线验证，不等待真实生产才发现缺陷。

**Out of scope:** 离线 schema 契约由 PRD-68 承接；回滚终态由 PRD-104 承接；cutover 与失败恢复由 PRD-99/105 承接；观察由 PRD-100 承接；隔离由 PRD-106 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 冻结脚本前必须有线上 rehearsal 的实现与故障 fixture | R21 审查与 PRD-24 的实际命令 |

**Acceptance criteria:**

- [ ] 维护 client 可从原路径 A 切到候选 B。
- [ ] 候选 proxy health 成功才允许继续。
- [ ] 候选 host 内 readiness 成功才允许继续。
- [ ] 切换期间只有一个 active control plane。
- [ ] rehearsal 失败时有界停止，不继续后续切换。
- [ ] rehearsal 不删除业务 namespace。

**Verification:**

- [ ] `export RUN_ID="prd-98-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh rehearse --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 退出码 0，验证 A→B、health/ready、单 active 与失败停止；PRD-104/105/106 分别重验回滚、恢复与隔离。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，确认 rehearsal 有界超时、失败清理与只读证据脱敏。

**Full-suite trigger:** T-5：online rehearsal 实现。

**Dependencies:** PRD-68、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确 rehearsal 的 fake-host 行为与真实执行共享同一实现，不改变外部 caller API。

**Rollback mode:** compensating

**Migration and rollback:** fixture 失败不修改真实路径；实现必须恢复原 caller 并保留 namespace。

**Security and privacy:** fixture 不含真实 token、私有地址或生产写入。

**Performance budget:** 所有 fake-host 调用与失败恢复均有界，默认 rehearsal 超时可由 PRD-24 覆盖。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=online rehearsal 实现; recovery=compensating; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-68,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-68; release=independent; split-from=PRD-24; exception=N/A`

### Task PRD-99: online cutover 实现

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 `check-cutover.sh` 实现同候选重新部署、正式 caller 切换、签名只读 404/401 与失败恢复原路径，并用 fake proxy/host 验证。

**Out of scope:** rehearsal 由 PRD-98 承接；首次备份观察由 PRD-100 承接；授权正式执行由 PRD-17 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 正式切换需要可执行的重新部署与 caller 切换逻辑，而非只有文档 | R20 审查与 PRD-17 的实际命令 |

**Acceptance criteria:**

- [ ] 重新部署保持同一 candidate/digest/deployment_sha。
- [ ] 获准 caller 只走新私网 `/v1`。
- [ ] 重新部署后的 proxy health 成功。
- [ ] 重新部署后的内部 readiness 成功。
- [ ] 空库合法 `task.read` 或 `log.read` 返回预期 404。
- [ ] 错误 scope 的签名请求返回 401。
- [ ] 切换后只有一个 active control plane。

**Verification:**

- [ ] `export RUN_ID="prd-99-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh cutover --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 退出码 0，fake proxy/host 验证同候选 redeploy、health/ready、caller、404、401 与单 active，未创建业务数据，并重跑 PRD-98 rehearsal 与 PRD-68 离线契约。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，签名只读请求与证据不记录 token、payload 或私有地址。

**Full-suite trigger:** T-5：online cutover 实现。

**Dependencies:** PRD-104、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确正式 caller 与只读验收共享实现，不创建生产 smoke 数据。

**Rollback mode:** compensating

**Migration and rollback:** 失败恢复原 caller，保留业务 namespace，最终成功必须 redeploy 同候选并 ready。

**Security and privacy:** fake JWT 仅用于离线 fixture，真实执行只读，不记录 secret。

**Performance budget:** redeploy、请求与恢复均有界，失败不得留下两个 active control plane。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=online cutover 实现; recovery=compensating; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-104,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-104; release=independent; split-from=PRD-17; exception=N/A`

### Task PRD-100: online observe 实现

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 `check-cutover.sh` 实现首次备份、解冻、明确观察窗口及 observe 的 fake-host 隔离；PRD-106 在全部线上模式齐备后完成最终隔离实现，PRD-97 随后冻结其 blob。

**Out of scope:** rehearsal/cutover 由 PRD-98/99 承接；跨模式最终隔离由 PRD-106 承接；授权生产观察由 PRD-50 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 首次备份和持续 ready 需要实现与可重复的采样契约 | R20 审查与 PRD-50 的实际命令 |

**Acceptance criteria:**

- [ ] 经授权的 timer 由同一 installed service 完成首次备份。
- [ ] 解冻后内部 readiness 成功才开始观察窗口。
- [ ] 观察窗口固定为 15 分钟，采样间隔固定为 30 秒。
- [ ] 每个采样点的内部 readiness 均成功。
- [ ] 整个窗口保持同一 candidate/digest/deployment_sha。
- [ ] 整个窗口只有一个 active control plane。
- [ ] observe fixture 的真实生产 caller 与 host 访问数均为零。
- [ ] 窗口证据不包含 secret。

**Verification:**

- [ ] `export RUN_ID="prd-100-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh observe --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh isolation --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh rehearse --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh cutover --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 全部退出码 0，先验证 observe 的首次备份、15 分钟/30 秒、连续 ready、同候选、单 active 与失败/提前结束负例，再以 isolation 断言 observe 的真实 caller/host 零访问，最后重跑三种线上模式与 PRD-68 契约。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，生产 `observe` 不允许缩短窗口或跳过采样，最终脚本由 PRD-106 补齐跨模式隔离后交 PRD-97 比对。

**Full-suite trigger:** T-5：online observe 实现。

**Dependencies:** PRD-105、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确 15 分钟窗口、30 秒采样、首次备份与最终冻结点。

**Rollback mode:** compensating

**Migration and rollback:** 失败停止候选并恢复原路径，保留业务 namespace，不能以缩短窗口伪成功。

**Security and privacy:** 不创建 smoke 数据，不记录 token、私有地址或正文。

**Performance budget:** 生产窗口 15 分钟、间隔 30 秒，离线使用加速时钟，不增加无界后台任务。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=online observe 实现; recovery=compensating; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-105,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-105; release=independent; split-from=PRD-50; exception=N/A`

### Task PRD-101: 本地 image record integration aggregate

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 将本地 image record 离线 fixture suite 接入统一的本机 integration runner，让常规测试环境验证自动包含 record/path 校验，且任一 fixture 失败都会使 aggregate 失败。

**Out of scope:** record schema/status 与 root/path 拒绝由 PRD-76/89 承接；本卡不构建或发布镜像，不访问 GitHub、远端 registry、credential、Environment 或 production。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| integration runner 用 `run_step` 统一传播离线检查失败 | `scripts/ci/run-integration.sh` 的 `run_step` |
| 本地 image record suite 独立可执行，覆盖 record 与路径拒绝 | `scripts/deploy/test-image-run-record.py`，31/31 通过 |

**Acceptance criteria:**

- [x] `run-integration.sh` 以唯一命名步骤 `image-record-fixtures` 调用本地 image-record suite。
- [x] suite 返回非零时，integration runner 保留非零失败状态并以失败退出。
- [x] suite 不读取 credential、不访问网络、GitHub、registry、Environment 或 production。

**Verification:**

- [x] `bash -n scripts/ci/run-integration.sh` 退出码 0；静态确认 image-record suite 只接入一次并由 `run_step` 调用。
- [x] `python3 scripts/deploy/test-image-run-record.py` 退出码 0，31/31 fixture 通过。
- [x] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests` 均退出码 0。
- [x] RUN_ID `prd-101-test-20261109t074540z` 的本地 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` 均退出码 0；image-record fixture 步骤显示 31/31，所有 33 个 integration groups 通过，test-infra 资源清理。

**Full-suite trigger:** T-4：修改 `scripts/ci/**` 的本地 image-record aggregate。

**Dependencies:** PRD-89、DEP-02

**Deliverables:** N/A

**Implementation write set:** `scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 运维说明列出本机 integration aggregate 会运行的 image-record fixture 步骤；不改变 record schema 或用户 API。

**Rollback mode:** revert

**Migration and rollback:** N/A：回退仅移除 integration runner 中的本地 fixture 步骤。

**Security and privacy:** 仅执行本地 Python fixtures；不读取凭证，不访问远端服务。

**Performance budget:** 31 个离线用例；不增加 DB、object store 或网络请求。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 image-record integration aggregate; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=4/8; landing=1; prod-files=0; scope=S; deps=PRD-89,DEP-02; writeset=local integration runner; release=independent; split-from=PRD-89; exception=N/A`

### Task PRD-102: 本地 operations fixture aggregate wiring

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 新增本地 aggregate runner，在独立 Python subprocess 中执行 PRD-73 selector、PRD-82 wait、PRD-77 completed-record 与 PRD-90 root fixtures，并分别报告四个结果。`run-integration.sh` 只调用此 aggregate 一次；任一子 fixture 失败都令 aggregate 非零退出。

**Out of scope:** 不执行部署/release resolver，不读取 Environment/pin，不调用 GH 或授权工具；不连接 GitHub、Actions、network、registry、production 或外部服务。PRD-73/82/77/90 各自的选择、状态、记录与 root 断言保持独立。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 本地 operations 的四个行为面已有独立、可直接调用的 fixtures | PRD-73、PRD-82、PRD-77、PRD-90 的 standalone test scripts |
| aggregate 固定顺序启动四个独立子进程、逐项记录结果，并在一项失败时整体非零退出；CI runner 仅登记一个 aggregate step | 4/4 `test_local_operations_aggregate.py`；模拟 selector 退出码 23 后仍运行后续子组，aggregate 返回 1；`local_operations_aggregate.py` 的四个子 fixture 分别通过 12/12、12/12、15/15、7/7 |
| 完整本地 integration 与 T-4 workspace gates 均通过 | RUN_ID `prd-102-final-20261109t2112z`：33 组/284 passed/0 failed/0 ignored、`evidence ok`、六个 RUN_ID cleanup 全通过；fmt、Clippy、`.env.test` workspace tests、test-target build 均退出 0 |

**Acceptance criteria:**

- [x] aggregate 按固定顺序且各一次调用 PRD-73 selector、PRD-82 wait、PRD-77 record 与 PRD-90 root 四组本地 fixtures。
- [x] 每组 fixture 在独立 Python subprocess 中执行并单独记录退出状态，不合并或省略各自断言。
- [x] 任一 fixture 非零退出都会使 aggregate 非零；`run-integration.sh` 只接入一个 aggregate step 且不重复注册各子组。

**Verification:**

- [x] `python3 scripts/test-infra/test_local_operations_aggregate.py` 退出码 0，覆盖四组注册顺序/唯一性、隔离子进程、aggregate 单一 integration wiring 与失败状态传播。
- [x] `python3 scripts/test-infra/local_operations_aggregate.py` 退出码 0，并单独重跑四个子 fixtures；`py_compile`、`bash -n scripts/ci/run-integration.sh`、plan command-contract 与 `libra diff --check` 通过。
- [x] T-4 本地门通过：workspace fmt、Clippy、`.env.test` workspace tests、test-target build、完整本地 integration/evidence/cleanup；不得访问网络或外部服务。

**Full-suite trigger:** T-4：扩展 `scripts/test-infra` 并接入 `scripts/ci`。

**Dependencies:** PRD-90

**Deliverables:** N/A

**Implementation write set:** `scripts/test-infra/local_operations_aggregate.py`、`scripts/test-infra/test_local_operations_aggregate.py`、`scripts/ci/run-integration.sh`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** N/A：仅本地测试 aggregate，不改变发布工具、用户文档或公开接口。

**Rollback mode:** revert

**Migration and rollback:** N/A：revert 可移除 aggregate runner 与 integration 注册，无持久数据。

**Security and privacy:** 只运行本地合成 fixture 子进程，不读取凭证、Environment、pin 或 artifact。

**Performance budget:** 固定四个子 fixture，各调用一次；不访问外部服务或无界历史。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=本地 operations fixture aggregate wiring; recovery=revert; complete=yes; self-contained=yes; AC=3/3; VER=3/8; landing=2; prod-files=0; scope=S; deps=PRD-90; writeset=local-operations-aggregate; release=independent; split-from=PRD-90; exception=N/A`

### Task PRD-103: 通用 root checkout 守门

**Task type:** implementation

**Lifecycle / Acceptance:** done / complete

**Description:** 为 `release-root.sh --check-root <root> --expected-head <sha>` 交付通用实现与独立 fixture，覆盖 release、resolver 与 installed 工具根。

**Out of scope:** pin root 路径与 expected pin 的凭证边界由 PRD-91/92 承接；具体 verifier blob 由使用卡验收。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 原版真實 clone 與六類拒絕通過；顯式 fixture owner 使用真實 UID | 2026-11-04 `scripts/deploy/check-release-pins.sh --generic-root-fixtures` 輸出 `generic root fixtures ok: 7` |
| 原版 `bash -n`、既有 pin-root path fixtures、介面調用快照與 `run-integration.sh` 離線門通過；fmt、Clippy、workspace test/build、完整整合、隔離與證據檢查全通過 | 2026-11-04 PRD-103 focused gate；RUN_ID `p103-int-20261104t074851z`；`evidence ok` |
| 守门修复、历史 CI 与精确提交 CI 的结果 | 见下方「实施证据汇总」中的 PRD-103 记录 |
| 后续发现 status 配置可隐藏未跟踪文件或让干净 checkout 输出分支头，修复后已重新验收 | 见下方「实施证据汇总」中的 PRD-103 回归、复审及精确提交 CI 记录 |

**Acceptance criteria:**

- [x] 合法 absolute non-symlink、root-owned、clean detached 且 HEAD 相等的 root 通过。
- [x] HEAD 与 `--expected-head` 不符在工具执行前拒绝。
- [x] dirty root 在工具执行前拒绝。
- [x] attached HEAD 在工具执行前拒绝。
- [x] symlink root 在工具执行前拒绝。
- [x] 非授权 owner 的 root 在工具执行前拒绝。
- [x] 任一 group/world-writable 祖先在工具执行前拒绝。

**Verification:**

- [x] `scripts/deploy/check-release-pins.sh --generic-root-fixtures` 退出码 0，执行合法根、六类拒绝及路径别名、查询失败与超时、隐藏未跟踪文件和显示分支头的配置回归；顶层、已跟踪目录内及仅含嵌套仓库元数据的未跟踪目录均被拒绝；checkout fixture 检查真实 wrapper 的 GH 读取前拒绝，支持 host root-owned 与显式 fixture owner 两种真实模式。
- [x] `bash -n scripts/deploy/release-root.sh scripts/deploy/check-release-pins.sh` 通过，`scripts/ci/run-integration.sh` 包含该离线门，接口快照与所有 `--check-root` 调用一致。

**Full-suite trigger:** T-2：通用 root checkout 守门。

**Dependencies:** PRD-91、DEP-02、DEP-PRD-01

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/release-root.sh`、`scripts/deploy/check-release-pins.sh`、`scripts/ci/run-integration.sh`、`docs/operations/release.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确通用接口、owner 模型与不支持的 symlink/可写祖先布局。

**Rollback mode:** revert

**Migration and rollback:** N/A：拒绝时不执行验收工具或主机写入。

**Security and privacy:** root 与全部祖先必须满足授权 owner/权限，禁止用 caller HEAD 代替 expected SHA。

**Performance budget:** root/祖先的权限检查只访问有限祖先，不递归检查权限。验证 checkout 是否干净需要 Libra status 扫描工作树，`--untracked-files=all` 可能递归枚举未跟踪内容；状态检查只用静默退出码，限时 30 秒并在 5 秒后强杀。Libra 内部仍会按 checkout 规模使用资源，host 必须限制 checkout 规模并为授权调用设置超时。此处明确修正原先「不递归工作树」的预算，原因见实施证据汇总。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=通用 root checkout 守门; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=3; scope=S; deps=PRD-91,DEP-02,DEP-PRD-01; writeset=序列化于 PRD-91; release=independent; split-from=PRD-91; exception=N/A`

### Task PRD-104: rehearsal 回滚终态

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 `check-cutover.sh` 独立实现并验证首次回滚终态，不把 caller 恢复与候选关闭压成未定义的成功句。

**Out of scope:** rehearsal 主流程由 PRD-98 承接；cutover 失败恢复由 PRD-105 承接；生产执行由 PRD-24 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 回滚终态需要独立可观察的 caller/candidate 状态 | R21 G-03 审查 |

**Acceptance criteria:**

- [ ] 回滚终态的维护 caller 已恢复为 A。
- [ ] 回滚终态的 candidate 已停止。
- [ ] 回滚终态保留业务 namespace，不创建或删除业务数据。

**Verification:**

- [ ] `export RUN_ID="prd-104-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh rehearse --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 退出码 0，分别断言 caller=A、candidate=stopped、namespace 保留与无业务写入，并重跑 PRD-98 主流程。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，回滚后再次部署只能使用同一候选。

**Full-suite trigger:** T-5：rehearsal 回滚终态。

**Dependencies:** PRD-98、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确首次回滚终态与 namespace 保留，不虚构旧 digest。

**Rollback mode:** compensating

**Migration and rollback:** 无法达到终态时保持原 caller，候选不得继续服务。

**Security and privacy:** 不创建生产 smoke 数据，不记录秘密或私有地址。

**Performance budget:** 回滚与状态断言有界，禁止两个 active control plane。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=rehearsal 回滚终态; recovery=compensating; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-98,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-98; release=independent; split-from=PRD-98; exception=N/A`

### Task PRD-105: cutover 失败恢复

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 独立实现正式切换失败时的候选停止与原 caller 恢复，分别验证两个结果。

**Out of scope:** 正常 cutover 由 PRD-99 承接；rehearsal 回滚由 PRD-104 承接；生产执行由 PRD-17 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 候选未停止与 caller 未恢复是独立失败 | R21 G-03 审查 |

**Acceptance criteria:**

- [ ] 任一 cutover 失败有界停止候选。
- [ ] 同一失败路径恢复原 caller，不留下第二个 active control plane。

**Verification:**

- [ ] `export RUN_ID="prd-105-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh cutover --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 退出码 0，分别注入候选停止失败与 caller 恢复失败，断言有界停止、原 caller 与单 active，并重跑 PRD-99 正常 cutover 与 PRD-104 回滚终态。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，失败恢复不创建业务数据。

**Full-suite trigger:** T-5：cutover 失败恢复。

**Dependencies:** PRD-99、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确失败停止与原 caller 恢复的独立验收，不修改外部 API。

**Rollback mode:** compensating

**Migration and rollback:** 失败保留业务 namespace 并恢复原 caller，不得以 candidate 仍 ready 伪装回滚成功。

**Security and privacy:** 不创建 smoke 数据，不记录 token 或私有地址。

**Performance budget:** 候选停止和 caller 恢复均有确定超时。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=cutover 失败恢复; recovery=compensating; complete=yes; self-contained=yes; AC=2/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-99,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-99; release=independent; split-from=PRD-99; exception=N/A`

### Task PRD-106: fake-host 生产隔离

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 在 PRD-100 已实现 observe 后，为全部三种线上模式的 fake caller/host 完成生产隔离与独立调用计数，禁止用非零计数掩盖真实访问；本卡是 `check-cutover.sh` 最后的实现修改点。

**Out of scope:** 线上行为由 PRD-98/99/100/104/105 承接；真实生产执行由 PRD-24/17/50 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 非零 fake 计数不能证明没有真实生产访问 | R21 fixture-isolation 审查 |

**Acceptance criteria:**

- [ ] 所有离线 fixture 的真实生产 caller 访问数为零。
- [ ] 所有离线 fixture 的真实生产 host 访问数为零。
- [ ] fake caller/host 的方法调用集合与场景声明完整相等，不能只用总计数非零通过。

**Verification:**

- [ ] `export RUN_ID="prd-106-$(date -u +%Y%m%dt%H%M%Sz)" && scripts/deploy/check-cutover.sh isolation --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh rehearse --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh cutover --offline --fixture-root "artifacts/pt01/${RUN_ID}" && scripts/deploy/check-cutover.sh observe --offline --fixture-root "artifacts/pt01/${RUN_ID}"` 全部退出码 0，先对全部已实现的 rehearsal、cutover、observe 断言真实 caller/host 零访问与方法集合，再重跑三种线上模式及 PRD-104/105 的回滚与恢复 fixture。
- [ ] `bash -n scripts/deploy/check-cutover.sh && scripts/ci/check-deployment-artifacts.sh` 通过，任何真实地址、秘密或网络访问都使 fixture 失败；本卡最终 blob 交 PRD-97 冻结。

**Full-suite trigger:** T-5：fake-host 生产隔离。

**Dependencies:** PRD-100、DEP-PRD-01、DEP-PRD-02

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/check-cutover.sh`、`scripts/ci/check-deployment-artifacts.sh`、`docs/operations/cutover.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确 fake 方法集合与真实零访问证据，不降低线上行为验收。

**Rollback mode:** revert

**Migration and rollback:** N/A：发现真实访问即拒绝并停止 fixture。

**Security and privacy:** 不使用真实 token、地址、DNS 或网络连接。

**Performance budget:** 所有 fake 调用有界，测试资源由 RUN_ID 清理。

**Estimated scope:** M

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=fake-host 生产隔离; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=PRD-100,DEP-PRD-01,DEP-PRD-02; writeset=序列化于 PRD-100; release=independent; split-from=PRD-98; exception=N/A`

### Task PRD-107: staging 执行工具 provenance

**Task type:** implementation

**Lifecycle / Acceptance:** pending / 空

**Description:** 交付 `with-staging-tool.sh`，让每张 staging 执行卡从独立、CI-green 的精确提交运行 `staging-smoke.sh`，并记录 `staging_tool_sha`、绝对路径与 blob。

**Out of scope:** staging 业务场景由各执行卡承接；production operator pin 由 PRD-97 承接。

**Current evidence:**

| 事实 | 证据 |
|---|---|
| 各卡自己的 staging 工具提交不能由相对路径或未来 production pin 替代 | R21 staging provenance 审查 |

**Acceptance criteria:**

- [ ] 合法 `STAGING_TOOL_ROOT` 先通过外部 `PIN_TOOL_ROOT` 的 root、blob 与 CI 校验。
- [ ] 通过校验后以绝对路径执行 `staging-smoke.sh`。
- [ ] 成功证据记录本卡 `staging_tool_sha`、绝对调用路径与 blob。
- [ ] root HEAD 与受保护的 `ORION_EXPECTED_STAGING_TOOL_SHA` 不符时，在工具执行前拒绝。
- [ ] dirty root 在工具执行前拒绝。
- [ ] attached root 在工具执行前拒绝。
- [ ] `staging-smoke.sh` 的实际 blob 与 expected tree 不符时，在工具执行前拒绝。
- [ ] 本卡 CI 非 completed/success 时，在工具执行前拒绝。

**Verification:**

- [ ] `scripts/deploy/with-staging-tool.sh --offline-fixtures` 退出码 0，分别覆盖合法根、HEAD 错配、dirty、attached、blob 错配与 CI 非绿且各结果独立非零；fixture 先由 fake `PIN_TOOL_ROOT` 的 `release-root.sh` 验证 owner/祖先/clean detached HEAD，比对 helper 与 smoke 的固定 blob 和磁盘 SHA-256，并只调用同一 pin root 的 `check-ci-green.sh`，证明失败不执行 smoke、成功记录本卡 SHA/path/blob。
- [ ] `bash -n scripts/deploy/with-staging-tool.sh` 通过，`scripts/ci/run-integration.sh` 纳入该离线门；helper 不得以自身 root 自证，生产 operator 不使用此 helper 代替 PRD-97 pin。

**Full-suite trigger:** T-5：staging 执行工具 provenance。

**Dependencies:** PRD-49、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04

**Deliverables:** N/A

**Implementation write set:** `scripts/deploy/with-staging-tool.sh`、`scripts/ci/run-integration.sh`、`docs/operations/staging.md`、`docs/plan/plan-status.md`、本文件证据汇总

**Release write set:** N/A

**Files likely touched:** 上列写集

**Docs and compatibility impact:** 明确每卡独立 staging tool root，不与 installed-record 或 PRD-97 production operator pin 混用。

**Rollback mode:** revert

**Migration and rollback:** N/A：来源不合法时不执行 staging 工具。

**Security and privacy:** 只记录非秘密提交、路径与 blob，不读取业务凭证。

**Performance budget:** 有界 root/blob 与一次 CI verdict 检查，不增加业务请求。

**Estimated scope:** S

**Version increment:** N/A

**Release boundary:** independent

**C/D coverage from:** self

**Granularity:** `type=implementation; axis=staging 执行工具 provenance; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=2/8; landing=2; prod-files=2; scope=S; deps=PRD-49,DEP-02,DEP-PRD-01,DEP-PRD-02,DEP-PRD-04; writeset=序列化于 PRD-49; release=independent; split-from=PRD-15; exception=N/A`

## 测试矩阵

| 类别 | 必须覆盖 | Target / command |
|---|---|---|
| 正式入口/取消 | 配置、锁、migration、共享取消、失败不监听、信号与重启 | `production_bootstrap` 的 prd01_、prd02_、prd21_、prd03_、prd04_、prd47_、prd45_、prd05_、prd46_、prd06_、prd51_、prd19_、prd52_、prd44_ 前缀 |
| 数据/对象 | 空库/upgrade、单实例锁、私有 sentinel、signed roundtrip、DB/object 只读身份与 schema 兼容 | `forward_upgrade`、`rustfs`、`backup-restore-smoke.sh identities` |
| proxy/TLS | host 拓扑、证书/NTP、来源拒绝、headers 与三段可达 | `check-proxy.py topology`、`check-proxy.py tls`、`check-proxy.py forwarding`、`proxy-smoke.sh tls`、`proxy-smoke.sh forwarding` |
| SSE/WS | 历史分页、live 上限、缺口失败、WS 饱和与协议心跳 | `check-streaming.sh history`、`check-streaming.sh sse`、`check-streaming.sh failure`、`check-streaming.sh saturation`、`check-streaming.sh heartbeat` |
| readiness/日志/信号 | SELECT/HeadObject、内部 ready/proxy 404、运行期故障、日志 rotation、外部信号与 stack-PID 监听 | `production_bootstrap` prd09_/prd57_/prd10_、`proxy-smoke.sh`、`check-observability.py signals`、`monitor-smoke.sh signals` |
| textfile | root:65534 目录/文件、0640、临时文件隐藏、原子发布与实际身份读取 | `check-observability.py textfile`、`monitor-smoke.sh textfile`、`check-observability.py publish`、`monitor-smoke.sh publish` |
| node-exporter | UID/GID、textfile-only、只读挂载、loopback 与实际身份读取 | `check-observability.py node`、`monitor-smoke.sh node` |
| Prometheus | 固定 digest、loopback、7 天/1GiB、两个 scrape 目标 | `check-observability.py stack`、`monitor-smoke.sh stack` |
| 告警 | 规则严重度/恢复条件、五类触发/恢复、Alertmanager 接线与通知 | `check-observability.py alerts`、`alert-smoke.sh definitions`、`alert-smoke.sh trigger`、`alert-smoke.sh recover`、`alert-smoke.sh notify` |
| 发布身份/CI 守门 | 九名称 ACL、来源拒绝、真实 os.pread、CI 判定与离线 pin | `check-release-identity.sh --acl-fixtures`、`--credential-fixtures`、`--sequential-fixtures`、`--source-rejection-fixtures`、`pread-token.py --self-test`、`check-ci-green.sh --self-test selection/verdict`、`check-release-pins.sh --offline-fixtures` |
| pin/通用 root | 路径/权限、checkout/expected SHA、通用接口、冒名工具与命令契约 | `with-release-pins.sh --offline-fixtures`、`rotate-release-pin.sh --offline-fixtures`、`check-release-pins.sh --pin-root-path-fixtures`、`--pin-root-checkout-fixtures`、`--pin-impersonation-fixtures`、`--generic-root-fixtures`、`--command-contract`、`--legacy-rotation-fixtures` |
| resolver aggregate/文件 | 两类 selection/wait/state 与同 root 文件类型 | `check-release-resolvers.sh --image`、`--operations`、`--image-file-fixtures`、`--operations-file-fixtures` |
| resolver root | root 状态、hostile CWD、缺失 gh-as、共享权限与最终 pin | `check-release-resolvers.sh --image-root-fixtures`、`--operations-root-fixtures` |
| wait-created | 镜像/operations 各自 queued 与 in_progress 的有界等待；不因 aggregate 省略 | `check-release-resolvers.sh --image-wait`、`--operations-wait` |
| 发布 | 非 root、canary、checksum、candidate/release_head/deployment SHA、release allow-list | `check-image.sh`、`validate-release-workflow.py`、`verify-release.sh`、`resolve-image-release.sh` |
| repository | 独立故障域、原子完成、保留、容量与来源只读身份 | `check-backup.py repository`、`check-backup.py identities`、`backup-restore-smoke.sh repository`、`backup-restore-smoke.sh identities` |
| 冻结/正文备份 | 停止写入、水位、DB/对象正文加密、原子完成与成功解冻 | `check-backup.py freeze`、`check-backup.py backup`、`backup-restore-smoke.sh freeze`、`backup-restore-smoke.sh backup` |
| 失败/恢复 | 失败解冻、DB bootstrap 与 role 撤销、正文回灌、逐项 SHA-256、至少 1 GiB、RTO | `check-backup.py failure`、`check-backup.py restore-db`、`check-backup.py restore`、`backup-restore-smoke.sh failure`、`backup-restore-smoke.sh restore-db`、`backup-restore-smoke.sh restore` |
| 调度/维护 | PRD-28 后续处理调度与年龄语义；本卡已测 RUN_ID fake-clock 静默及告警失败继续备份 | `test_local_backup_maintenance.py`、本地 integration aggregate |
| lease 恢复 | 客户端重连、重新获锁 fence、未过期 replay 与不伪造完成 | `production_bootstrap` prd74_、`staging-worker-smoke.sh recovery`、`staging-smoke.sh lease-recovery` |
| bundle 发布 | source/tooling 分离、显式成员、blob manifest、final run-name、libra archive | `validate-operations-release.py`、`resolve-operations-run.sh`、`verify-operations.sh` 的 component/final 模式 |
| 原子安装/守门/执行 | 安装树、current、record、写入前拒绝、目标 root guard、sentinel 负例、最终 blob、两个 host | `check-installer-gate.sh --prewrite-rejection-fixtures`、`--rejection-fixtures`、`check-installer-install.sh --fault-guard-fixtures`、`--fault-sentinel-fixtures`、`--failure-fixtures`、`install-operations.sh --check-only --expected-blob-id`、`verify-operations.sh --final --installed` |
| worker session 恢复 | 清理故障、延迟提交、并发注册、待清理容量与活跃连接保护 | `production_bootstrap` 的 `prd56_reconnect_`、`ws::tests::prd56_pending_capacity_recovers_after_database_cleanup_failure`、`ws::tests::stale_disconnect_does_not_disconnect_new_database_session` |
| staging 客户端 | 固定版本、TLS/CA、真实 JWT/WS、业务 heartbeat、重连 | `orion-test-support --test staging_worker`、`staging-worker-smoke.sh secure`、`staging-worker-smoke.sh protocol`、`staging-worker-smoke.sh reconnect` |
| staging | 各卡 STAGING_TOOL_ROOT/SHA/blob、核心 WS、retry/targets、SSE、依赖故障、租约恢复与只读安装执行 | `with-staging-tool.sh --offline-fixtures`、固定根 `staging-smoke.sh core`、`retry-targets`、`sse`、`recovery`、`lease-recovery`、`installed-ops` |
| online 实现/隔离 | fake proxy/host 的 rehearsal/cutover/observe 成功与失败恢复、真实 caller/host 零访问 | `check-cutover.sh rehearse/cutover/observe/isolation --offline`，加速时钟的 15 分钟/30 秒采样与提前结束拒绝 |
| 生产 | 固定 operator root/blob、维护 client A→B→A、正式 caller、404/401、首次备份与持续服务 | `check-operator-provenance.sh --offline-fixtures`、`with-release-pins.sh --operator-root`、固定根 `check-cutover.sh rehearse/cutover/observe` |

执行阶段只跑本卡相关行；最终由全量、CI integration 与指定环境覆盖，skip 不算通过。

## 追溯表

| 任务 | 来源/证据 | orion2 落点 | 文档 | 指定测试 |
|---|---|---|---|---|
| PRD-01 | `main.rs` 只 park，测试子进程与 teardown 未验证 | `orion-server`、test-infra | `operations/server.md`、`operations/ci.md` | prd01_、`with-run.sh` 子进程、EXIT teardown 与连续 RUN_ID 清理 |
| PRD-02 | migration 与 bind 顺序 | `orion-server`、`orion-db` | `operations/server.md` | prd02_、`forward_upgrade` |
| PRD-21 | 无共享取消原语 | `orion-server` | `operations/server.md` | prd21_、`app_state` |
| PRD-03 | 进程内 guard 不足 | `orion-db`、`orion-server` | `operations/server.md` | prd03_、`app_state` |
| PRD-04 | bucket/HeadObject/受限凭证未证明 | `orion-logs`、`orion-server` | `operations/server.md` | prd04_、`rustfs` |
| PRD-05 | 无 OS 信号编排 | `orion-server` | `operations/server.md` | prd05_、`app_state` |
| PRD-06 | 无生产配置/pool | `deploy/`、db/server | `operations/server.md` | `check-config.py`、prd06_ |
| PRD-19 | 无生产 JWT trust/signer/rotation | contracts/server、deploy | `operations/server.md` | `check-jwt.py`、prd19_ |
| PRD-07 | 容器 loopback 冲突 | `deploy/`、proxy | `operations/server.md`、`api/orion-v1.md` | `check-proxy.py`、`proxy-smoke.sh`、`gen-test-ca.sh` |
| PRD-25 | SSE 历史 frames/seen 无界 | `orion-server` | `operations/server.md` | prd25_、`check-streaming.sh history` |
| PRD-08 | SSE live 缓冲/缺口无界 | `orion-server`、proxy | `operations/server.md` | prd08_、`check-streaming.sh sse` |
| PRD-22 | WS channel 无界/无协议心跳 | `orion-server`、proxy | `operations/server.md` | prd22_、`check-streaming.sh saturation` |
| PRD-09 | 无 readiness/故障语义 | `orion-server`、contracts | `api/orion-v1.md`、`operations/server.md` | prd09_、`schema_snapshot`、`wire_fixtures`、`proxy-smoke.sh` |
| PRD-10 | 无结构化日志与 rotation | server、deploy logging | `operations/server.md` | prd10_、`check-observability.py logs` |
| PRD-26 | 无外部信号生成 | monitor、probe | `operations/server.md` | `check-observability.py signals`、`monitor-smoke.sh signals` |
| PRD-33 | textfile 权限未锁定 | monitor textfile | `operations/server.md` | `check-observability.py textfile`、`monitor-smoke.sh textfile` |
| PRD-42 | textfile 原子发布未定义 | monitor textfile | `operations/server.md` | `check-observability.py publish`、`monitor-smoke.sh publish` |
| PRD-29 | 无 node-exporter 采集 | node-exporter | `operations/server.md` | `check-observability.py node`、`monitor-smoke.sh node` |
| PRD-34 | 无 Prometheus 采集与保留 | Prometheus | `operations/server.md` | `check-observability.py stack`、`monitor-smoke.sh stack` |
| PRD-27 | 无依赖/启动告警定义 | deploy alerts | `operations/server.md` | `check-observability.py alerts`、`alert-smoke.sh definitions` |
| PRD-43 | 无 readiness/停机告警定义 | deploy alerts | `operations/server.md` | `check-observability.py alerts`、`alert-smoke.sh definitions` |
| PRD-35 | 无实际告警触发 | alert scenarios | `operations/server.md` | `alert-smoke.sh trigger` |
| PRD-41 | 无实际告警恢复 | alert scenarios | `operations/server.md` | `alert-smoke.sh recover` |
| PRD-30 | 无告警通知通道 | Alertmanager | `operations/server.md` | `check-observability.py notify`、`alert-smoke.sh notify` |
| PRD-20 | 无真实 WS staging 客户端 | `orion-test-support` | `operations/staging.md` | prd20_、`staging-worker-smoke.sh`、`ORION_SERVER_BIN` |
| FIX-01 | 断连清理失败或提交超时可能留下 connected session | `orion-server`、CI integration | `operations/server.md` | `prd56_reconnect_`、session 容量与旧 session 清理回归 |
| PRD-11 | 无本地离线 build-record producer | `scripts/deploy/build-local-image-record.py` | `operations/release.md` | `test-local-image-build-record.py` 与 `resolve-image-record.py` 往返 |
| PRD-12 | 无不可变发布/candidate 规则 | release workflow/validator | `operations/release.md` | release validator、`verify-release.sh`、授权 run |
| PRD-13 | 无本地 build bundle runtime smoke | `run-local-build-bundle-smoke.py`、现有 RUN_ID test infra | `operations/release.md` | 本地 runtime smoke driver、离线 fixture、`run-integration.sh` |
| PRD-32 | 本地合成备份 manifest、完成标记与保留 | `scripts/test-infra/local_backup_repository.py` | `operations/backup-restore.md` | 17 项 fixture、本地 integration aggregate |
| PRD-36 | RUN_ID 本地来源身份权限 | `scripts/test-infra/backup-identity-smoke.sh` | `operations/backup-restore.md` | PostgreSQL/RustFS 权限 snapshot 与拒绝 smoke |
| PRD-14 | 无本地合成正文加密与成功解冻闭环 | RUN_ID 密文 members、manifest 与 freeze state | `operations/backup-restore.md` | `test_local_encrypted_backup.py`、本地 integration aggregate |
| PRD-23 | 无 RUN_ID 本地合成 1 GiB DB/object 恢复与 RTO | 隔离 source/target DB、RustFS prefixes、临时加密 bundle | `operations/backup-restore.md` | `restore-rto-smoke.py`、本地 integration aggregate |
| PRD-28 | 本地备份调度、RPO、成功 timestamp 与 age/failure event 语义未验证 | fake-clock 12h/900s schedule policy、RUN_ID atomic record、redacted event boundary | N/A：fixture-only，不改生产文档或部署 units | `test_local_backup_schedule.py` 接入本地 integration runner |
| PRD-37 | 核心 manifests 未独立发布验证 | core manifests/blob checksum | `operations/release.md` | operations release validator、core 授权 run |
| PRD-38 | 监控/备份 manifests 未独立发布验证 | monitoring/backup manifests/blob checksum | `operations/release.md` | operations release validator、monitoring/backup 授权 run |
| PRD-39 | 控制面脚本未独立发布验证 | control scripts/blob checksum | `operations/release.md` | operations release validator、control-script 授权 run |
| PRD-40 | 备份脚本未独立发布验证 | backup scripts/blob checksum | `operations/release.md` | operations release validator、backup-script 授权 run |
| PRD-31 | 无不可变 operations bundle | release workflow、成员/checksum | `operations/release.md` | operations release validator、`verify-operations.sh`、授权 run |
| PRD-15 | 无 staging 核心 | staging trust domain | `operations/staging.md` | `staging-smoke.sh core`、CI integration |
| PRD-16 | 无 staging 依赖故障恢复 | staging recovery | `operations/staging.md` | `staging-smoke.sh recovery`、CI integration；`installed-ops` 由 PRD-66 承接 |
| PRD-24 | 无维护 client 回滚演练 | cutover runbook | `operations/cutover.md` | `check-cutover.sh rehearse`、授权演练 |
| PRD-17 | 无正式切换与持续服务 | cutover runbook | `operations/cutover.md` | `check-cutover.sh cutover`、授权切换 |
| PRD-47 | 对象 roundtrip 与清理未验证 | orion-server、orion-logs | `operations/server.md` | prd47_、`rustfs` |
| PRD-45 | 启动阶段信号取消未验证 | orion-server | `operations/server.md` | prd45_ |
| PRD-46 | 停止后的租约重放未验证 | orion-server | `operations/server.md` | prd46_ |
| PRD-51 | secret file 重启轮换未验证 | server、db、deploy | `operations/server.md` | `check-config.py rotation`、prd51_ |
| PRD-52 | JWT key ring 轮换未验证 | contracts/server、deploy | `operations/server.md` | `check-jwt.py rotation`、prd52_ |
| PRD-44 | 内建 health-check 未验证 | orion-server | `operations/server.md`、`operations/ci.md` | `production_healthcheck` prd44_ |
| PRD-53 | TLS 与来源拒绝未验证 | proxy、test CA | `operations/server.md` | `check-proxy.py tls`、`proxy-smoke.sh tls` |
| PRD-54 | 转发与三段可达未验证 | proxy | `operations/server.md` | `check-proxy.py forwarding`、`proxy-smoke.sh forwarding` |
| PRD-55 | SSE 缺口失败与清理未验证 | orion-server | `operations/server.md` | prd55_、`check-streaming.sh failure` |
| PRD-56 | WS 协议心跳与超时未验证 | orion-server、proxy | `operations/server.md` | prd56_、`check-streaming.sh heartbeat` |
| PRD-57 | 运行期依赖故障与退避未验证 | orion-server | `operations/server.md` | prd57_ |
| PRD-58 | staging WS 协议闭环未验证 | orion-test-support | `operations/staging.md` | prd58_、`staging-worker-smoke.sh protocol` |
| PRD-48 | staging 业务续租与重连未验证 | orion-test-support | `operations/staging.md` | prd48_、`staging-worker-smoke.sh reconnect` |
| PRD-69 | 发布角色 ACL 未验证 | `gh-as.sh`、`check-release-identity.sh` | `operations/release.md` | `check-release-identity.sh --acl-fixtures` |
| PRD-70 | 三个角色 fd 与凭证子进程隔离未验证 | `gh-as.sh`、dispatch/variable/read 专属 fd | `operations/release.md` | `check-release-identity.sh --credential-fixtures`、三组 canary |
| PRD-84 | 同角色连续凭证存取未验证 | 密封 regular file、零偏移 `pread`、连续命令序列 | `operations/release.md` | `check-release-identity.sh --sequential-fixtures` |
| PRD-71 | CI run 唯一选择未验证 | `check-ci-green.sh` | `operations/release.md` | `check-ci-green.sh --self-test selection` |
| PRD-78 | CI 成功判定未验证 | `check-ci-green.sh` | `operations/release.md` | `check-ci-green.sh --self-test verdict` |
| PRD-83 | gh-as/CI 工具 pin 断言与登记未验证 | `check-release-pins.sh`、GH_AS/CI_GREEN blob | `operations/release.md` | `check-release-pins.sh --offline-fixtures`、`--assert-gh-as`、`--assert-ci-green`、授权 `--authorized` |
| PRD-72 | 镜像 run 唯一选择未验证 | `resolve-image-release.sh` | `operations/release.md` | `check-release-resolvers.sh --image-selection` |
| PRD-81 | 镜像 wait-created 状态未验证 | `resolve-image-release.sh`、queued/in_progress | `operations/release.md` | `check-release-resolvers.sh --image-wait` |
| PRD-76 | 镜像 run 状态与记录未验证 | `resolve-image-release.sh`、`ORION_IMAGE_RESOLVER_TOOL_SHA` | `operations/release.md` | `check-release-resolvers.sh --image-state`、completed-success 正例与固定 SHA 登记 |
| PRD-59 | 本地 test trust profile 与 RUN_ID namespace 隔离未验收 | RUN_ID 测试 namespace | `operations/staging.md` | `scripts/ci/run-integration.sh` |
| PRD-60 | 本地合成冻结 fence 与一致性水位尚未验证 | DB watermark 与 attempt committed sequence | `operations/backup-restore.md` | `test_local_backup_freeze.py`、本地 integration aggregate |
| PRD-61 | RUN_ID 本地备份失败清理、解冻与告警事件未验证 | local partial backup and freeze state | `operations/backup-restore.md` | `test_local_encrypted_backup.py`、本地 integration aggregate |
| PRD-62 | RUN_ID 本地 PostgreSQL 恢复角色生命周期未验证 | synthetic source/target DB、admin/restore/runtime roles | `operations/backup-restore.md` | `restore-db-lifecycle-smoke.sh`、本地 integration aggregate |
| PRD-74 | TTL 停止后的客户端恢复未验证 | server、staging WS client | `operations/server.md` | prd74_、正式 binary、`with-run.sh`、`staging-worker-smoke.sh recovery` |
| PRD-63 | RUN_ID 本地维护静默与告警失败 callback 已验证 | fake-clock matcher/expiry、atomic informational counter/log、backup continuation | `operations/backup-restore.md` | `test_local_backup_maintenance.py`、本地 integration aggregate |
| PRD-73 | 本地合成 operations 记录唯一选择已验证 | 有限快照唯一选择、严格 mode/source/head/id/origin 筛选 | N/A：测试专用，不改变发布文档 | 12/12 专属案例、本地 integration aggregate |
| PRD-82 | 本地合成 operations queued/running 有界等待未验证 | PRD-73 本地 operations 记录与有限快照 | N/A：测试专用，不改变发布文档 | `test_local_operations_wait.py`、本地 integration aggregate |
| PRD-77 | 本地合成 operations completed-success 与 installed-record source/head 校验未验证 | PRD-73/82 本地选择与 queued/running 快照 | N/A：fixture-only，不修改发布文档 | `test_local_operations_record.py`、本地 integration aggregate |
| PRD-79 | installer 原子安装与成功记录未验证 | install-operations、current、ops.env、record | `operations/release.md` | `check-installer-install.sh`、rootful 临时 root、record schema 与成功一致性 |
| PRD-75 | installer 来源与写入前守门未验证 | install-operations、detached/clean checkout | `operations/release.md` | `check-installer-gate.sh`、`install-operations.sh --check-only`、外部预期 blob |
| PRD-85 | installer 写入前拒绝未验证 | HEAD/blob/hash/CI 非绿、无安装状态变化 | `operations/release.md` | `check-installer-gate.sh --prewrite-rejection-fixtures` |
| PRD-86 | 外部锚定授权入口未验证 | 只读 wrapper、旧 root rotation helper、初始 pin | `operations/release.md` | 外部 HEAD/blob 核对、旧 root 登记回读、无 bootstrap/write 入口 |
| PRD-87 | 五类凭证来源拒绝未验证 | unsealed file、pipe、symlink、directory、ambient credential | `operations/release.md` | `check-release-identity.sh --source-rejection-fixtures` 的读取前 canary |
| PRD-88 | fixture 正例与目标 root 拒绝未验证 | 临时 RUN_ID root、sentinel、staging/生产/默认根 | `operations/release.md` | `check-installer-install.sh --fault-guard-fixtures` 与零写入快照 |
| PRD-89 | 本地 image-record fixture runner 的 resolver root/path 未验证 | canonical script root、同目录 regular sibling、hostile CWD、symlink entrypoint | `operations/release.md` | 31 项离线 Python fixture，不访问网络或凭证 |
| PRD-90 | 本地 operations record fixture canonical module-root 与 sibling helper 文件类型未验证 | PRD-77 record/selector helper 同目录与 hostile CWD | N/A：fixture-only，不修改发布文档 | `test_local_operations_root.py`、本地 integration aggregate |
| PRD-91 | pin root 路径与权限拒绝未验证 | 相对/symlink/caller root、owner/mode、父目录 | `operations/release.md` | `check-release-pins.sh --pin-root-path-fixtures` 与 GH 前 canary |
| PRD-92 | pin root checkout 与 expected SHA 拒绝未验证 | dirty/attached、missing/malformed/mismatch、Environment 交叉核对 | `operations/release.md` | `check-release-pins.sh --pin-root-checkout-fixtures` |
| PRD-93 | 冒名工具与最终 pin 轮换未验证 | hostile CWD、说谎工具、外部 rotation、命令契约 | `operations/release.md` | `--pin-impersonation-fixtures`、`--command-contract`、`--legacy-rotation-fixtures`、旧 root 轮换 |
| PRD-94 | fault sentinel 负例未验证 | ambient、missing/mismatched/wrong-RUN_ID sentinel | `operations/release.md` | `check-installer-install.sh --fault-sentinel-fixtures` 与零写入快照 |
| PRD-95 | 本地 resolver 文件系统 root 权限未验证 | canonical 祖先目录、owner/mode、symlink 与 hostile CWD | `operations/release.md` | image-record fixtures 验证安全 root 接受与不可信路径早期拒绝 |
| PRD-96 | 本地 operations fixture root 与 source identity 未验证 | canonical root、固定源码集合、SHA-256 读回、hostile CWD | N/A：fixture-only，不修改发布文档 | `test_local_operations_fixed_root.py` 与本地 operations aggregate |
| PRD-98 | online rehearsal 实现未验证 | A→B、health/ready、单 active 与失败停止 | `operations/cutover.md` | fake proxy/host 主流程 fixture，回滚由 PRD-104 验收 |
| PRD-99 | online cutover 实现未验证 | 同候选 redeploy、caller、404/401、单 active | `operations/cutover.md` | fake proxy/host cutover fixture，不创建业务数据，恢复由 PRD-105 验收 |
| PRD-100 | online observe 实现未验证 | 首次备份、解冻、15 分钟/30 秒采样 | `operations/cutover.md` | 加速时钟、连续 ready 与提前结束/失败负例 |
| PRD-101 | 本地 image-record suite 未接入统一 aggregate | image-record fixture 步骤与失败传播 | `operations/release.md` | `run-integration.sh` 实际运行 31 项本地 fixture |
| PRD-102 | 本地 operations selector/wait/record/root fixtures 的 aggregate wiring 未验证 | PRD-73/82/77/90 四组独立本地测试 | N/A：fixture-only，不修改发布文档 | `test_local_operations_aggregate.py` 与 integration aggregate |
| PRD-103 | 通用 root checkout 守门未验证 | clean detached、expected HEAD、owner/ancestor | `operations/release.md` | `check-release-pins.sh --generic-root-fixtures` 的正反例 |
| PRD-104 | rehearsal 回滚终态未验证 | caller=A、candidate=stopped、namespace 保留 | `operations/cutover.md` | 回滚终态断言与 PRD-98 主流程重验 |
| PRD-105 | cutover 失败恢复未验证 | 候选停止、原 caller 恢复、单 active | `operations/cutover.md` | 两类失败注入与正常/回滚重验 |
| PRD-106 | fake-host 生产隔离未验证 | 真实 caller/host 零访问、方法集合相等 | `operations/cutover.md` | `check-cutover.sh isolation --offline` 与全模式重验 |
| PRD-107 | staging 执行工具 provenance 未验证 | 每卡 STAGING_TOOL_ROOT/SHA/path/blob | `operations/staging.md` | `with-staging-tool.sh --offline-fixtures` 与 CI 非绿拒绝 |
| PRD-97 | 生产操作工具 provenance 未验证 | 最终线上脚本、operator root、共享 production pin | `operations/cutover.md`、`operations/release.md` | operator offline fixtures、单一 pin 轮换与三卡 operator gate |
| PRD-80 | installer 拒绝恢复与最终 blob 登记未验证 | staged/unstaged/untracked、attached/symlink、record 失败、`ORION_INSTALLER_BLOB_ID` | `operations/release.md` | `check-installer-gate.sh --rejection-fixtures`、`check-installer-install.sh --failure-fixtures`、PRD-88/94 guard 重验与最终 blob 登记 |
| PRD-49 | staging 与生产安装执行未验证 | install-operations、两个目标 host | `operations/release.md` | `--check-only --expected-blob-id`、固定 resolver checker、watch、completed-success ID 比对、staging/生产默认根安装、`verify-operations.sh --final --installed` |
| PRD-64 | staging retry/token/targets 未验证 | staging retry | `operations/staging.md` | `staging-smoke.sh retry-targets` |
| PRD-65 | staging SSE 断线续读未验证 | staging SSE | `operations/staging.md` | `staging-smoke.sh sse` |
| PRD-67 | staging 租约恢复未验证 | staging lease recovery | `operations/staging.md` | `staging-smoke.sh lease-recovery` |
| PRD-66 | 安装后备份恢复未验证 | installed operations | `operations/staging.md` | `staging-smoke.sh installed-ops` |
| PRD-68 | 离线切换与 schema 拒绝未验证 | cutover offline contract | `operations/cutover.md` | `check-cutover.sh rehearse --offline`、`check-cutover.sh cutover --offline` |
| PRD-50 | 首次生产备份与观察未验证 | production observation | `operations/cutover.md` | `check-cutover.sh observe`、授权观察 |
| PRD-18 | 未收口 | CI/计划文档 | `operations/ci.md`、`operations/cutover.md`、`plan-long.md` | closeout validators、final bundle unchanged 检查与同一 RUN_ID integration 命令链 |

## 里程碑验收与回滚

| 里程碑 | 完成条件 | 发布/证据 | 回滚或前滚 |
|---|---|---|---|
| M0 | 共享取消、依赖就绪、单实例且有界停止 | PRD-01、PRD-02、PRD-21、PRD-03、PRD-04、PRD-47、PRD-45、PRD-05、PRD-46 | revert，失败不监听 |
| M1 | signer、私网、SSE/WS、readiness、日志、信号、安全发布、采集、告警、真实 WS staging 客户端与 TTL 停止恢复完成 | PRD-06、PRD-51、PRD-19、PRD-52、PRD-44、PRD-07、PRD-53、PRD-54、PRD-25、PRD-08、PRD-55、PRD-22、PRD-56、PRD-09、PRD-57、PRD-10、PRD-26、PRD-33、PRD-42、PRD-29、PRD-34、PRD-27、PRD-43、PRD-35、PRD-41、PRD-30、PRD-20、PRD-58、FIX-01、PRD-48、PRD-74 | revert，未构建镜像 |
| M2 | 发布角色、真实 pread、外部信任根、通用 root 守门、最终镜像 resolver 与不可变镜像/部署完成 | PRD-69、PRD-70、PRD-84、PRD-87、PRD-71、PRD-78、PRD-83、PRD-86、PRD-91、PRD-103、PRD-92、PRD-93、PRD-72、PRD-81、PRD-76、PRD-89、PRD-101、PRD-95、PRD-11 至 PRD-13 | 保留原调用路径，失败不读取凭证、不发布、不切换 |
| M3 | repository、正文备份、最终 operations resolver、bundle、完整 fault guard、staging provenance、安装/恢复与 staging 通过 | PRD-59、PRD-32、PRD-36、PRD-60、PRD-14、PRD-61、PRD-62、PRD-23、PRD-63、PRD-73、PRD-82、PRD-77、PRD-90、PRD-102、PRD-96、PRD-28、PRD-37 至 PRD-40、PRD-31、PRD-79、PRD-75、PRD-85、PRD-88、PRD-94、PRD-80、PRD-49、PRD-107、PRD-15、PRD-64、PRD-65、PRD-16、PRD-67、PRD-66 | 只在隔离 RUN_ID fixture 中验证；无生产或远端操作 |
| M4 | online 实现/回滚/恢复/隔离冻结、固定 operator 工具、维护 client 回滚、正式切换后持续服务与证据齐全 | PRD-68、PRD-98、PRD-104、PRD-99、PRD-105、PRD-100、PRD-106、PRD-97、PRD-24、PRD-17、PRD-50、PRD-18 | A→B→A 后重新部署同一候选并 ready，后续仅回退 schema 兼容的已登记 digest |

### 故障恢复矩阵

| 故障点 | 可接受残留 | 恢复动作 | 禁止结果 |
|---|---|---|---|
| 配置/migration 失败 | 无 listener、无新业务写入 | 修复配置/schema 后重启 | health/ready 成功或半初始化服务 |
| 锁冲突 | 原实例继续，候选无 listener/migration/fence | 停止旧实例释放锁后重启 | 两个 active control plane 或先 fence |
| 锁连接失效/DB restart | 原 listener 关闭、WS/SSE/janitor 停止 | 有界退出，重新获锁后再启动 | 失锁后继续 serving 或仅报 readiness 503 |
| bucket 不可用或匿名可读写 | preflight 失败、同前缀对象尽力清理 | 修正权限/网络后有界重试 | 公开 bucket、任意删除、输出签名 URL 或继续监听 |
| 进程收到 SIGTERM | 停止 accept，旧 lease 可重放 | 各启动阶段取消或服务有界关闭，释放锁后重启 | janitor 继续到期、无限等待或永久锁 |
| 普通 pool/S3 临时故障 | readiness 503、请求按错误契约失败 | 有界退避，恢复后 ready | 伪装成功、泄漏凭证或把锁失效混入此类 |
| 镜像/发布失败 | 原 registry 与调用路径不变 | 修复后新候选重试 | mutable latest、错误 digest 或自动切换 |
| 备份/恢复失败 | 原 namespace 不变，新 RUN_ID 残留可清理 | 仅清理新 namespace 并重做隔离恢复 | 删除原数据、跨水位伪成功或空库冒充恢复 |
| staging/生产切换失败 | 原调用路径与业务 namespace 保留 | 停止候选或恢复原配置并观察 | 两个 active control plane、生产 smoke 数据或 secret 入证据 |

## 风险登记

| 风险 | 影响 | 缓解 | 任务 |
|---|---|---|---|
| 正式入口未覆盖导致空壳上线 | 高 | 正式二进制 smoke 与失败不监听 | PRD-01 至 PRD-04 |
| 多进程控制面冲突或锁连接失效 | 高 | 专用非池化锁连接、watchdog fail-closed、重新获锁后 fence | PRD-03、PRD-16 |
| secret 进入镜像、配置或证据 | 高 | secret file、signer/rotation、canary 与脱敏 | PRD-06、PRD-19、PRD-11 至 PRD-13、PRD-18 |
| 容器或监控端口越过 loopback | 高 | 所有非 proxy listener 固定 loopback，`ss -H -ltnp` 只检查本栈 PID | PRD-07、PRD-26、PRD-29、PRD-30、PRD-13 |
| 无界流式连接或历史缓冲导致 OOM | 高 | 逐页懒加载、常数高水位、HUB_CAPACITY 上限与断连 | PRD-25、PRD-08、PRD-22 |
| 故障被误判成功或锁失效后继续服务 | 高 | readiness 503、锁 watchdog、有界退出与恢复验证 | PRD-03、PRD-09、PRD-16 |
| 发布与 staging/生产代码或部署输入不一致 | 高 | 客户端与运行时先于镜像，candidate/release_head/deployment SHA 分离，digest 与 bundle manifest 贯穿验收 | PRD-20、PRD-11 至 PRD-13、PRD-31、PRD-15、PRD-16、PRD-24、PRD-17 |
| 合成备份跨成员不一致、越权、只有清单无正文或失败后仍冻结 | 高 | RUN_ID 隔离 repository、密文 checksum、认证解密回读、原子完成；失败只清当前目录、恢复准入并记录脱敏事件；1 GiB 仅逻辑计量 | PRD-32、PRD-36、PRD-60、PRD-14、PRD-61、PRD-23 |
| 首次无旧 digest 无法回滚 | 中 | 维护 client A→B→A，再 redeploy 候选并保留业务数据 | PRD-24、PRD-17 |
| 未授权生产操作或生产数据污染 | 高 | 当次授权、非测试 caller、只读生产验证 | PRD-12、PRD-24、PRD-17 |

## 性能与容量摘要

| 操作 | 单次成本 | 累积成本 | 预算/上限 | 验证 |
|---|---|---|---|---|
| migration/启动 | migration 子预算最多 60 秒 | 锁、migration、preflight 总启动预算最多 90 秒，health start_period 120 秒 | 超时取消，不删业务数据 | PRD-02、PRD-03、PRD-45、PRD-11 |
| 对象 preflight | 一个小对象 roundtrip 与 sentinel HEAD | 每次启动一次，鉴权失败不重试 | 有超时与同前缀清理，sentinel 不过期 | PRD-04 |
| DB pool/锁 | 请求共享 pool，锁用独立连接 | 默认 10，合法 2 至 50；锁不占 pool | 不在请求路径创建 pool，失锁即关闭服务 | PRD-03、PRD-06 |
| HTTP body | 按请求读取 | 单请求最大 65536 bytes | 超限 400，不写 task | 既有契约、PRD-09 |
| pending attempt | DB 计数加锁 | 每 environment 最多 100 | cap 拒绝，不无界排队 | 既有契约、PRD-09 |
| 日志读取/SSE 历史 | 按 chunk/cursor 逐页懒加载 | 默认 50，最大 100/页，常数高水位状态 | 不聚合 frames 或全历史 seen | 既有契约、PRD-25 |
| WS/SSE live | 每连接有界写队列/缓冲 | 队列/live buffered <= HUB_CAPACITY（256），gap timeout 15 秒 | 溢出 unavailable 并终止，慢 client 有界断连 | PRD-08、PRD-22 |
| readiness | SELECT 1 与 sentinel HeadObject | 有超时，不重跑 preflight | 不做全表扫描或对象写入 | PRD-09 |
| shutdown | 停止 accept 与后台任务 | 默认最多 30 秒，部署 45 秒宽限 | 超时非零退出 | PRD-21、PRD-05、PRD-11、PRD-13 |
| textfile 发布 | 当前完整快照 | 目录 root:65534/0750，文件 root:65534/0640 | 临时文件不可见，完成后原子 rename | PRD-33、PRD-42 |
| node-exporter | textfile-only 读取 | 实际 65534:65534 身份只读 | 仅 loopback，不启用默认 collectors | PRD-29 |
| Prometheus | 有界 probe/textfile 快照 | 7 天且最多 1GiB | 仅 loopback，实际 scrape 两个目标 | PRD-34 |
| repository | 独立故障域 namespace、原子完成与容量检查 | 实际数据量加 2GiB 余量，按数量保留 7 日 + 4 周 | 越权/容量不足 blocked，部分结果不可见 | PRD-32 |
| 来源身份 | DB/object 只读 | 禁止 DB 写入/DDL 与对象 PUT/DELETE | 禁止 root 降级，来源不可修改 | PRD-36 |
| 正文备份 | 微型合成 DB/object bytes 的认证密文与 manifest | 1 GiB logical freeze <=15min，不生成大正文 | 临时 test-only key；成功回读才解冻，失败清理/恢复有界 | PRD-32、PRD-60、PRD-14、PRD-61 |
| 调度 | 本地维护静默 fixture 已通过；调度与年龄语义留给 PRD-28 重基线 | fake-clock 静默 <=20min，失败不阻断本地 callback | RUN_ID counter/log 与 callback 结果 | PRD-28、PRD-63 |
| lease 恢复 | TTL 停止重连、fence 与未过期 replay | 只处理未过期 lease，不伪造完成 | 客户端真实重连且重新获锁 | PRD-46、PRD-74、PRD-67 |
| bundle 发布 | 显式成员与 blob checksum | source/tooling 分离，root-owned 只读路径与原子 current 链接 | manifest 等于显式 libra ls-tree 集合，不覆盖旧 bundle | PRD-31、PRD-49 |
| 工具信任/provenance | 有限 root/祖先权限、HEAD 与 blob 校验 | 每次授权有界本地检查与必要 pin 回读，候选工具不参与自身登记 | 非法 root/GH 前拒绝，最终 pin 对应最后修改卡 | PRD-83、PRD-86、PRD-91 至 PRD-93、PRD-95 至 PRD-97 |
| 原子安装/守门 | 有界成员复制、current 切换与来源检查 | 安装/record 失败恢复；fault 需启用变量与临时 RUN_ID sentinel 双重 guard | 安装/拒绝/fault fixture 与两个 host 状态一致，staging/生产/默认根/ambient 均零写入拒绝 | PRD-79、PRD-75、PRD-85、PRD-88、PRD-94、PRD-80、PRD-49 |
| 隔离恢复 | 解密、回灌与校验至少 1 GiB 代表数据 | RTO <= 60 分钟 | 原 namespace 不覆盖，逐项 SHA-256 | PRD-62、PRD-23 |
| staging/切换 | 有限 task、重连、<=64MiB 安装后恢复、15 分钟观察窗口/30 秒采样 | 有界超时与 operator root/blob 守门，失败不晋升，不缩短窗口 | 最终 redeploy 同一候选且只有一个 active control plane | PRD-15、PRD-64、PRD-65、PRD-16、PRD-67、PRD-66、PRD-68、PRD-98 至 PRD-100、PRD-97、PRD-24、PRD-17、PRD-50 |

## 兼容与文档收口

- [ ] `docs/api/orion-v1.md` 已同步，或写 `N/A`。
- [ ] `docs/operations/` 已同步，或写 `N/A`。
- [ ] OpenAPI 与 JSON Schema snapshot 已同步，或写 `N/A`。
- [ ] `plan-long.md` 与 `plan-status.md` 已同步，或写 `N/A`。
- [ ] `.gitignore` 与 `.libraignore` 无新增差异，或已同批更新；`.dockerignore` 另按 PRD-11 验证。

## 历史 Codex 与 Claude plan review log

下表记录本计划成稿阶段已完成的评审历史，不构成后续任务卡或计划收口门。自 2026-11-09 起，依执行期指令不再启动 Codex/Claude review。

| Round | Scope | Result | P0/P1 | P2 处置 | Evidence |
|---|---|---|---|---|---|
| R1 | 初版十四卡 | FAIL | Codex P0 4/P1 7；Claude P0 2/P1 15 | 全部纳入 R2 修订 | 运行时先于镜像、单实例、signer、拓扑、备份与生产证据 |
| R2 | 十八卡与状态视图 | FAIL | Codex P0 0/P1 5；Claude P0 0/P1 8 | 全部纳入 R3 修订 | 命令真实性、锁失效、版本/镜像一致、SSE 有界性、日志/备份落地与粒度 |
| R3 | 二十卡与状态视图 | FAIL | Codex P0 0/P1 5；Claude P0 0/P1 4 | P2 全部纳入 R4 修订 | 取消原语前置、SSE/WS 与备份/恢复/回滚拆卡、HeadObject、外部告警、candidate SHA、对象正文、内部 ready、测试清理与备份窗口 |
| R4 | 二十四卡与状态视图 | FAIL | Codex P0 0/P1 4；Claude P0 0/P1 1 | P2 全部纳入 R5 修订 | 独立谓词拆卡、监控 loopback、最终 deployment bundle、release 白名单、closeout C/D 与实现细节 |
| R5 | 二十八卡与状态视图 | FAIL | Codex P0 0/P1 4；Claude P0 0/P1 1 | P2 全部纳入 R6 修订 | 信号/采集/规则/通知拆卡、真实 repository 与 DB bootstrap、operations release、成员/工具边界与文件计数 |
| R6 | 三十二卡与状态视图 | FAIL | Codex FAIL（P1 3）；Claude PASS（P1 0） | 双方 P2 全部纳入 R7 修订 | textfile 最终权限、独立谓词、祖先方向、完整成员与 blob 校验、安装/操作者工具边界 |
| R7 | 三十六卡与状态视图 | FAIL | Codex FAIL（P1 4）；Claude PASS（P1 0） | 双方 P2 全部纳入 R8 修订 | 拆独立谓词、统一安装根、定义操作者工具 SHA 与实际 run ID、同步全部依赖与粒度 |
| R8 | 四十三卡与状态视图 | FAIL | Codex FAIL（P1 5）；Claude PASS（P1 0） | 双方 P2 全部纳入 R9 修订 | 原子 AC、component 专属模式、工具身份、精确 release head、唯一 run 查询、ops.env 与元数据 |
| R9 | 四十三卡与状态视图 | FAIL | Codex FAIL（P1 4）；Claude PASS（P1 0） | 双方 P2 全部纳入 R10 修订 | 动态行为拆卡、完整授权 run 命令、final-only resolver、release_tool_sha、textfile publish 与静态配置边界 |
| R10 | 六十八卡与状态视图 | FAIL | Codex FAIL（P1 4）；Claude FAIL（P1 2） | 双方 P2 全部纳入 R11 修订 | source 前移、真实主机安装、分权身份、Environment 登记、resolver 模式与 fixture、原子发布和文档边界 |
| R11 | 六十八卡与状态视图 | FAIL | Codex FAIL（P1 3）；Claude FAIL（P1 2） | 双方 P2 全部纳入 R12 修订 | gh-as 逐命令角色、check-ci-green、PRD-37 直接依赖 source、install_tool_sha、resolver 状态矩阵与陈旧引用清理 |
| R12 | 六十八卡与状态视图 | FAIL | Codex FAIL；Claude FAIL | 双方意见全部纳入 R13 修订 | 前置 PRD-69、只读 Environment 查询、禁止发布卡修改自身身份工具、migration 独立结果、resolver 全状态、smoke TTL、安装记录与文档边界 |
| R13 | 六十九卡与状态视图 | FAIL | Codex FAIL（P1 4）；Claude FAIL（P1 2） | 双方 P2 全部纳入 R14 修订 | 前置工具拆卡、resolver 独立实现与 fixture、lease/静默拆分、安装写入前守门、PRD-11 直接依赖与全部陈旧引用清理 |
| R14 | 七十八卡与状态视图 | FAIL | Codex FAIL（P0 1/P1 3）；Claude FAIL（P0 0/P1 2） | 双方 P2 全部纳入 R15 修订 | 镜像前 lease、TTL smoke、PRD-79 原子安装、PRD-75 固定 blob 与 PRD-49 实际 SHA、固定 checker 直验、纯本地记录与 CI 门 |
| R15 | 七十九卡与状态视图 | FAIL | Codex FAIL（P0 1/P1 4）；Claude FAIL（P0 0/P1 3） | 双方 P2 全部纳入 R16 修订 | 依赖图闭合、精确 ACL、PRD-80 拒绝恢复、Libra 工具链、固定 SHA/blob 登记、所有 release 直验与 run ID 重验 |
| R16 | 八十卡与状态视图 | FAIL | Codex FAIL（P0 0/P1 4）；Claude FAIL（P0 0/P1 2） | 双方 P2 全部纳入 R17 修订 | 三角色 fd、PRD-81/82 独立等待、PRD-80 最终实现与 blob 登记、PRD-49 固定 resolver 实际执行、精确 read 与 checkout 契约 |
| R17 | 八十二卡与状态视图 | FAIL | Codex FAIL（P0 0/P1 3）；Claude FAIL（P0 0/P1 2） | 双方 P2 全部纳入 R18 修订 | PRD-83 pin 断言与登记、PRD-84 连续 FD 存取、PRD-85 写入前拒绝、离线/授权 pin 边界、fixture-only fault-injection |
| R18 | 八十五卡与状态视图 | FAIL | Codex P0 0/P1 4；Claude P0 0/P1 1 | P1 与 P2 全部纳入 R19 修订 | 独立信任根、全命令 pin、真实 pread、aggregate wait、fixture sentinel、同 root resolver 与实际 blob 比对 |
| R19 | 九十卡与状态视图 | FAIL | Codex P0 0/P1 5；Claude P0 0/P1 2 | P1 与 P2 全部纳入 R20 修订 | 十名称 ACL、外部锚定轮换、动态拒绝拆卡、root 权限、fixed-root 实际调用、操作工具冻结与 operator gate |
| R20 | 九十七卡与状态视图 | FAIL | Codex P0 0/P1 5；Claude P0 0/P1 2 | P1 与 P2 全部纳入 R21 修订 | online 实现卡、aggregate wiring、旧 root 完整校验、caller/fixed blob、单一共享 pin、staging/release-tool provenance、观察窗口 |
| R21 | 一百零二卡与状态视图 | FAIL | Codex P0 0/P1 4；Claude P0 0/P1 2 | P1 与 P2 全部纳入 R22 修订 | 通用 root 接口、回滚/恢复/隔离、staging provenance、installed verifier root、先验后写与独立内容 SHA-256 |
| R22 | 一百零七卡、授权命令与信任链 | FAIL | Codex P0 0/P1 5；Claude P0 0/P1 2 | P1 与来源、内容、ownership、顺序类 P2 全部纳入 R23；独立行为卡不因数量较多而重新合并 | `cat-file -p` 与 shlex 五 token/bash -n、独立 pre-pin root、installer/staging 绝对路径与内容校验、G-03 拆分、observe 后及最终 blob isolation、PRD-103 与 PRD-16 盘点修正 |
| R23 | 一百零七卡、信任链与冻结命令 | FAIL | Codex FAIL（P0 0/P1 2）；Claude PASS（P0/P1 0，非阻塞 P2 7） | 两个 P1 与 Claude P2-1/2/3/4/6 纳入 R24；PRD-107 AC 拆分；其余重验合并与卡数观察保留结构门，不伪装成新实现轴 | 每次 verifier/checker 内容验证、外部 expected tool SHA、consumer 受信 root、PRD-80 内容登记与守卫分组修正 |
| R24 | 一百零七卡、完整发布与工具信任链 | PASS | Codex PASS（P0/P1 0，非阻塞 P2 1）；Claude PASS（P0/P1 0，非阻塞 P2 8） | 双方确认无阻断项；Codex 的 PRD-18 意见按只验证实际执行工具理解，Claude 的收紧建议与 G-03/卡数观察保留为非阻塞记录，不新增任务卡或虚构完成证据 | 双方核对同一 SHA-256 `30168f1567620b680dee5e0b48bab9ba38420d53b6013d712747499b781417a8`；全部任务、授权命令、依赖与冻结检查通过 |

## 非目标与延后项

| ID | 延后内容 | 原因 | 重启条件 | 承接位置 |
|---|---|---|---|---|
| DEFER-PRD-01 | 真实 Buck2 runner 与真实 build | 本计划只验证 server 协议与运行环境 | PT-05 立项 | `plan-long.md` PT-05 |
| DEFER-PRD-02 | image catalog、presign、KVM/scheduler | 独立安全边界与部署面 | PT-06 至 PT-08 立项 | `plan-long.md` |
| DEFER-PRD-03 | MegaUI BFF、RBAC、浏览器页面 | 本期不修改 megaui | PT-09 立项 | `plan-long.md` PT-09 |
| DEFER-PRD-04 | 多 scheduler HA、跨 host VM、强制 mTLS | 本期单 host 私网最小上线 | 独立网络/HA 计划 | `plan-long.md` DEFER-ORION-01、05 |
| DEFER-PRD-05 | 多 region 日志复制与灾难恢复 | 本期只做单 namespace 备份恢复 | 独立存储弹性计划 | `plan-long.md` DEFER-ORION-02 |
| DEFER-PRD-06 | Mega 历史数据迁移或旧 API 兼容 | 明确不做 | 无 | `plan-long.md` DEFER-ORION-03、04 |

## 实施证据汇总

新计划的运行证据只写在这里。成稿时只有表头，不新建证据目录或证据文件。

| 时间 | 任务 | 命令或 CI | 结果 | 备注 |
|---|---|---|---|---|
| 2026-10-31 05:39:58 UTC | PRD-01 | 两轮 `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd01_`；`validate-workflow.py`；fmt、clippy、workspace test/build | 两轮各 3 passed、0 failed，成功与失败命令的 Compose/manifest 目录均清理；workflow ok；全量退出码 0 | RUN_ID 为 `prd-01-1-20261031t053429z`、`prd-01-2-20261031t053535z`；故意失败命令保留退出码 23；Codex review `01a19077-06d2-7e23-9251-819382833ca5` PASS。实现提交 `7098a835b755f8dac0d13458f293e60500b5e9ab` |
| 2026-10-31 06:03:47 UTC | PRD-01 本地集成与 D 组 | `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`；https://github.com/gitmono-dev/orion2/actions/runs/41173755416 | 本地全部退出码 0；远端 completed/success，headSha `7098a835b755f8dac0d13458f293e60500b5e9ab`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；本地 RUN_ID `prd-01-integration-20261031t054810z` |
| 2026-10-31 06:24:46 UTC | PRD-02 | `with-run.sh cargo test ... production_bootstrap ... prd02_`；`with-run.sh cargo test -p orion-db --test forward_upgrade -- --ignored --test-threads=1`；fmt、clippy、workspace test/build | 4 个 prd02_* 通过；forward_upgrade 2 passed；全量退出码 0 | RUN_ID `prd-02-20261031t061913z`；失败与超时均不监听且保留业务行；Codex review `01a19097-758b-72a0-913b-d5b91aae07b2` PASS。Acceptance 为 remote-pending |
| 2026-10-31 07:06:23 UTC | PRD-02 CI 并行 fixture 修复 | 远端 run `41176649555` 的 Integration profile 失败；默认并行 `production_bootstrap`；完整 integration、collect/check evidence；fmt、clippy、workspace test/build | 远端失败根因是并行 schema reset/migration 冲突；修复后 target 7 passed、0 failed，完整集成与全量均退出码 0 | 加入 `PROCESS_DB_LOCK`，不以单线程掩盖竞争；Codex 修复审查 PASS。本地 RUN_ID `prd-02-ci-fix-20261031t065733z`。等待新远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 07:24:57 UTC | PRD-02 D 组 | https://github.com/gitmono-dev/orion2/actions/runs/41179339132 | completed/success，headSha `959299bb33d1341c0be2c2ee065b75afc82a32e6`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；修复提交 `959299bb33d1341c0be2c2ee065b75afc82a32e6` |
| 2026-10-31 07:33:35 UTC | PRD-21 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd21_`；`with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1`；fmt、clippy、workspace test/build | prd21_* 2 passed、0 failed；app_state 2 passed；全量退出码 0 | RUN_ID `prd-21-20261031t072717z`；live/history 与 history-only SSE 均在暂停历史时取消；Codex review `01a190b0-1681-7733-9ae2-21132b2436ee` PASS。Acceptance 为 remote-pending |
| 2026-10-31 08:58:45 UTC | PRD-21 CI 时序诊断 | https://github.com/gitmono-dev/orion2/actions/runs/41182023419 | 实现提交 `1294440577b7161ddb5f7a03325105341d9d83b1` 的 Integration 失败；`app_state` 在手工 janitor tick 后立即读到 `claimed`，暴露立即读取的时序假设 | 改为最多 100 次、每次 25ms 的有界 `expired`/`failed` 轮询，不放宽最终断言；Codex review `01a190b0-1681-7733-9ae2-21132b2436ee` PASS。等待新远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 09:09:32 UTC | PRD-21 并行 fixture 隔离 | 默认并行 `production_bootstrap` 三轮，经 `with-run.sh` 独立 setup/teardown | 三轮均 9 passed、0 failed；运行目录与 Compose 资源均清理 | 复现的 `VersionMissing(i64::MAX)` 来自 PRD-02 负例刻意保留的 migration 历史。PRD-01/21 改为在既有 `PROCESS_DB_LOCK` 内调用 `isolated_config`，不把串行执行当作修复。RUN_ID `p21-parallel-1-20261031t090932z`、`p21-parallel-2-20261031t091003z`、`p21-parallel-3-20261031t091032z` |
| 2026-10-31 09:27:53 UTC | PRD-21 修复后全量验证 | 两个 focused `with-run.sh` 命令；fmt、clippy、workspace test/build；`run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` | prd21_* 2 passed、app_state 2 passed；全量与完整证据链退出码 0，`evidence ok` | RUN_ID `p21-gate-20261031t091739z`、`p21-int-20261031t092304z`；无临时诊断输出。等待本提交远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 09:32:05 UTC | PRD-03 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd03_`；`with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1` | prd03_* 5 passed、0 failed；app_state 2 passed、0 failed | RUN_ID `prd-03-20261031t093205z`、`prd-03-app-20261031t093246z`；锁冲突不 fence/不监听，断连与半开连接均非零退出，migration 中失锁不 bind，重启获锁后才 fence。各场景在锁内建立干净 schema；Codex review `01a190f8-71d9-7de0-9fc4-cfd1e2492754` PASS。Acceptance 为 remote-pending |
| 2026-10-31 09:43:12 UTC | PRD-03 全量验证 | fmt、clippy、workspace test/build；`run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh` | 全量与完整证据链退出码 0；默认并行 production_bootstrap 14 passed、0 failed；`evidence ok` | RUN_ID `p03-int-20261031t093829z`；所有测试 Compose 资源均已清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 09:49:07 UTC | PRD-21 D 组 | https://github.com/gitmono-dev/orion2/actions/runs/41188862685 | completed/success，headSha `651bebdb9dc4f648639918ae8fd7c93575ea039b`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；修复提交 `651bebdb9dc4f648639918ae8fd7c93575ea039b` |
| 2026-10-31 10:04:15 UTC | PRD-03 D 组 | https://github.com/gitmono-dev/orion2/actions/runs/41190141395 | completed/success，headSha `2674569cb128b8db6bd43d7a48091d0b0d7a58ba`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；实现提交 `2674569cb128b8db6bd43d7a48091d0b0d7a58ba` |
| 2026-10-31 10:21:29 UTC | PRD-04 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd04_`；`with-run.sh cargo test -p orion-logs --test rustfs -- --ignored --test-threads=1` | prd04_* 2 passed、0 failed；RustFS 4 passed、0 failed | RUN_ID `prd-04-20261031t102101z`、`prd-check-20261031t102129z`；bootstrap 重复执行成功，policy 精确匹配，匿名/越权/管理操作与管理身份重用均拒绝；缺 sentinel 不监听且非零退出。Acceptance 为 remote-pending |
| 2026-10-31 10:22:26 UTC | PRD-03 证据提交 CI 诊断 | https://github.com/gitmono-dev/orion2/actions/runs/41191328671 | 证据提交 `052bb70f8b1208ef6ce3e3f8da988f1b8bfcf957` 的半开连接场景在 10 秒等待内未退出；该等待短于 5 秒 probe 加默认 30 秒关闭期 | 故障测试改用已支持的 1 秒关闭上限，不改生产默认值，保留 5 秒 probe、关闭 listener 与非零退出断言；由后续全量与远端 CI 验证 |
| 2026-10-31 10:22:32 UTC | PRD-04 并行回归 | 默认并行 `production_bootstrap`，经 `with-run.sh` 独立 setup/teardown | 16 passed、0 failed；运行目录与 Compose 资源均清理 | RUN_ID `p04-parallel-20261031t102232z`；未用串行测试掩盖 fixture 竞争 |
| 2026-10-31 10:38:11 UTC | PRD-04 全量验证 | `sh -n`；PRD-03 半开连接 focused；fmt、clippy、workspace test/build；完整 integration、collect/check evidence | 全部退出码 0；PRD-03 故障场景通过；默认并行 production_bootstrap 16 passed、0 failed；`evidence ok` | RUN_ID `p04-lock-20261031t102756z`、`p04-int-20261031t103317z`；所有测试资源均清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 10:42:33 UTC | PRD-47 lifecycle 验证 | 在隔离 RustFS 中连续两次执行 POSIX bootstrap；`rc --json bucket lifecycle rule export` | 两次 bootstrap 均成功；回读仅有 `orion2-preflight-expiry`，一天到期且 prefix 为 `.preflight/` | RUN_ID `p47-life-20261031t104233z`；没有业务日志 prefix 的 lifecycle 规则；测试 Compose 资源已清理 |
| 2026-10-31 10:50:53 UTC | PRD-47 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd47_`；`with-run.sh cargo test -p orion-logs --test rustfs -- --ignored --test-threads=1` | prd47_* 1 passed、0 failed；RustFS 5 passed、0 failed | RUN_ID `prd-47-20261031t105021z`、`prd-47-logs-20261031t105053z`；成功/损坏回读均清理，其他 boot 不删除；正式进程 roundtrip 后无残留，拒绝写入时 migration 已完成、sentinel 可读但不监听且非零退出。Acceptance 为 remote-pending |
| 2026-10-31 11:01:21 UTC | PRD-47 全量验证 | fmt、clippy、workspace test/build；完整 integration、collect/check evidence | 全部退出码 0；默认并行 production_bootstrap 17 passed、0 failed；`evidence ok` | RUN_ID `p47-int-20261031t105628z`；所有测试资源均清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 11:02:39 UTC | PRD-04 D 组 | https://github.com/gitmono-dev/orion2/actions/runs/41193618054 | completed/success，headSha `75d313ca3275edc3e235e805c84cccdfe487df2c`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；实现提交 `75d313ca3275edc3e235e805c84cccdfe487df2c`。PRD-03 半开连接场景也在该 run 中通过 |
| 2026-10-31 11:20:59 UTC | PRD-47 D 组 | https://github.com/gitmono-dev/orion2/actions/runs/41195168204 | completed/success，headSha `ee844fb0b9431dc616e94d7a93adc660d90abb7e`，Integration、Collect evidence、Check evidence、Upload sanitized evidence 全成功 | done/complete；实现提交 `ee844fb0b9431dc616e94d7a93adc660d90abb7e` |
| 2026-10-31 11:24:20 UTC | PRD-45 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd45_` | 3 passed、0 failed；lock wait、migration、preflight 的 SIGTERM/SIGINT 均不监听且锁连接归零；migration 取消诊断不含秘密 | RUN_ID `prd-45-20261031t111954z`；启动总预算 90 秒、migration 子预算 60 秒；测试 Compose 资源均清理。Acceptance 为 remote-pending |
| 2026-10-31 11:56:55 UTC | PRD-45 全量验证 | fmt、clippy、workspace test/build；完整 integration、collect/check evidence | 全部退出码 0；默认并行 production_bootstrap 20 passed、0 failed；`evidence ok` | RUN_ID `p45-int-20261031t115158z`；修复代理无订阅者时的初始 stall 设置，取消清理受 shutdown deadline 约束；临时诊断已移除，测试资源均清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 12:32:22 UTC | PRD-05 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd05_`；`with-run.sh cargo test -p orion-server --test app_state -- --ignored --test-threads=1` | prd05_* 3 passed、0 failed；app_state 2 passed、0 failed | RUN_ID `prd-05-20261031t123148z`、`prd-check-20261031t123222z`；SIGTERM/SIGINT、WS/SSE、锁释放与 DB 关闭通过；正式 deadline helper 对 pending close future 返回非零错误，未把后端正常关闭冒充超时。Acceptance 为 remote-pending |
| 2026-10-31 12:37:55 UTC | PRD-45 migration 阶段同步 | 远端 run `41199003023` 的取消訊息未包含 migration/cancelled；检查 `_sqlx_migrations` 任一未授予锁后发送 SIGTERM | focused 1 passed、0 failed；确保信号确实在 migration 锁等待中到达，而不是仅在 state 初始化后到达 | RUN_ID `p45-stage-20261031t123755z`；远端失败保留历史事实，由后续全量及远端 CI 验证 |
| 2026-10-31 12:48:22 UTC | PRD-05 全量验证 | fmt、clippy、workspace test/build；完整 integration、collect/check evidence | 全部退出码 0；默认并行 production_bootstrap 23 passed、0 failed；`evidence ok` | RUN_ID `p05-int-20261031t124313z`；PRD-45 migration 锁等待同步也通过，测试资源均清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 12:54:26 UTC | PRD-46 | `with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd46_` | 1 passed、0 failed；停止期间到期 lease 保持 claimed、锁归零，重启 fence 外部 session、仅重放未过期 lease，lease 行数保持 2 | RUN_ID `prd-46-20261031t125319z`；复用既有运行时路径，未新增生产分支；测试 Compose 资源均清理。Acceptance 为 remote-pending |
| 2026-10-31 13:03:30 UTC | PRD-46 全量验证 | fmt、clippy、workspace test/build；完整 integration、collect/check evidence | 全部退出码 0；默认并行 production_bootstrap 24 passed、0 failed；`evidence ok` | RUN_ID `p46-int-20261031t125817z`；Phase 1 全部卡片本地验证完成，测试资源均清理。等待本卡提交及远端 CI，Acceptance 保持 remote-pending |
| 2026-10-31 13:21:33 UTC | PRD-06 | `python3 scripts/deploy/check-config.py`；`with-run.sh cargo test -p orion-server --test production_bootstrap -- --ignored --test-threads=1 prd06_` | `config ok`；prd06_* 1 passed、0 failed | RUN_ID `prd-06-20261031t132014z`；正式进程仅以四个 secret 文件启动，pool 默认 10、合法 2–50，明文 env、缺失与多行文件均拒绝且诊断脱敏；`connect` 保持默认兼容，锁不占普通 pool，secret 文件清理完成。Acceptance 为 remote-pending |
| 2026-11-06 02:36:59 UTC | PRD-103 守门修复 | `bash -n`；generic/root checkout/path/impersonation fixtures；fmt、clippy、workspace test/build；black-box、完整 integration、collect/check evidence | 全部退出码 0；先前版本完整 integration `evidence ok`，更新后的 focused fixtures 為 generic 16、registered root 7、checkout 10、path 8、impersonation 8 | RUN_ID `p103fix-20261106t0222z`；Codex 首轮发现两项 P1，第二轮 PASS 并列出重复 gate 与文档 P2，随后已修复并重跑 focused fixtures；该次完整 integration 在最后一轮小修复前执行 |
| 2026-11-06 03:13:43 UTC | PRD-103 CI 历史 | [41796545927](https://github.com/gitmono-dev/orion2/actions/runs/41796545927)、[41798902777](https://github.com/gitmono-dev/orion2/actions/runs/41798902777)、[41799723130](https://github.com/gitmono-dev/orion2/actions/runs/41799723130)、[41800952489](https://github.com/gitmono-dev/orion2/actions/runs/41800952489)、[41804970186](https://github.com/gitmono-dev/orion2/actions/runs/41804970186) | 前四次依次因缺少 Libra、Git checkout 来源以及两次 fixture 身份问题失败；最后一次 completed/success，原版 generic fixture 为 7 | 成功提交 `68ffd457eeab6dc609f631835995257d006c9c10` 包含 PRD-93 实作及 fixture 身份修复；不以旧版成功替代本次修复 CI |
| 2026-11-06 03:13:43 UTC | PRD-103 前次修复验证与 D 组 | 完整 integration、collect/check evidence；[CI run 42152770294](https://github.com/gitmono-dev/orion2/actions/runs/42152770294) | 本机当时的修复版本 `evidence ok`；远端唯一 main push run completed/success，`pt01` 的 integration、collect、check 与 upload 全成功；远端 generic 16、registered root 7、checkout 10、path 8、impersonation 8 | 实现提交 `554b98e41e449530ddc9c7a429581c91b020a07f`；本机 RUN_ID `p103fix2-20261106t0238z`，测试资源及临时产物已清理；真实不可读目录使 `libra status` 返回 128、guard 返回 2；Codex review `01a1aeb8-812d-7162-b697-01225cdaf166` PASS；当时标记 done/complete，后续回归见下一行 |
| 2026-11-06 03:30:53 UTC | PRD-92 检查器执行前守门 | 隔离 dirty-checker/fake-GH 复现；`--pin-root-checkout-fixtures`、wrapper 与 pin impersonation fixtures；`bash -n` | 原入口返回 2 前已执行被修改的 checker 并调用 fake GH；当时修复后的 checkout 12、wrapper 与 impersonation 8 均通过；假 clean status 下内容哈希仍拒绝修改的 checker | 当时预检先校验 root/ancestor、clean detached HEAD 与 checker blob/磁盘 SHA-256，再执行 checker；读取器均为隔离 fake，未读真实凭证；之后发现状态配置回归，见后续记录 |
| 2026-11-06 03:53:00 UTC | PRD-103 未跟踪文件回归 | 隔离 checkout 设置 `status.showUntrackedFiles=no`；generic、registered root 与既有 pin fixtures；`bash -n` | 修复前 status 隐藏未跟踪文件且新增 generic fixture 失败；显式 `--untracked-files=all` 后 generic 17、registered root 8、checkout 10、path 8、impersonation 8 与 command contract 37 通过 | Codex 在 PRD-92 审查 `01a1aef1-68e5-7f51-9b91-b1d600447092` 提出 P1；该阶段修复获 Codex `01a1aefe-5044-7b50-9087-b219a7509c3d` PASS；完整 integration、collect/check evidence `evidence ok`，RUN_ID `p103-untracked-20261106t0350z`，资源及临时产物已清理；之后另发现分支头配置问题 |
| 2026-11-06 04:03:50 UTC | PRD-103 status 分支头回归 | 隔离 checkout 设置 `status.branch=true`；generic、registered root 与既有 pin fixtures；`bash -n` | 修复前干净 detached checkout 因分支头被拒绝，新增正向 fixture 失败；显式 `--no-branch` 后 generic 18、registered root 9、checkout 10、path 8、impersonation 8 与 command contract 37 通过 | 双配置修复获 Codex `01a1af08-00b6-7380-acd0-2a4b8627b0fd` PASS；随后加强 fixture 以同时设置两项配置，并在隔离全局配置下重新通过 generic 18、registered root 9；最终 diff 与精确提交 CI 尚待验证，保持 remote-pending |
| 2026-11-06 04:07:39 UTC | PRD-103 原收口 CI | [CI run 42156070519](https://github.com/gitmono-dev/orion2/actions/runs/42156070519) | `orion2 CI` 的 main push completed/success，headSha `7c5424eef0e4d899da693a0fce7204bc9ffe9953` | 原收口文档提交；后续发现状态配置回归，本卡已重开，不以该 run 替代新修复的 CI |
| 2026-11-06 04:16:24 UTC | PRD-103 普通未跟踪模式尝试 | 隔离 checkout 同时设置两项 status 配置；顶层与已跟踪目录内的嵌套未跟踪目录；隔离全局配置；`bash -n` | `--untracked-files=normal --no-branch` 的普通文件场景 generic 20、registered root 11 通过；Codex `01a1af13-3a39-7c83-bb94-75cf4710365e` PASS，但之后发现漏检，见下一行 | 前一 `all` 版本 RUN_ID `p103-status-20261106t0403z` 及 normal 版本 RUN_ID `p103-normal-20261106t0415z` 的完整 integration、collect/check evidence 均为 `evidence ok`，资源及临时产物已清理；均不代表之后的修复 |
| 2026-11-06 04:24:18 UTC | PRD-103 嵌套仓库元数据回归与预算修正 | 隔离 checkout 中仅创建未跟踪的 `nested/.libra/marker`；generic、registered root、pin 与 command contract fixtures | normal 模式 status 为空且 guard 错误放行，新增 fixture 先失败；恢复 `--untracked-files=all --no-branch` 后 generic 21、registered root 12、checkout 10、path 8、impersonation 8 与 command contract 37 通过；隔离全局配置亦通过 | 为准确拒绝未跟踪嵌套 checkout，Libra 必须扫描工作树，可能递归枚举内容；原预算的完全不递归与该验收冲突，已明确将有界祖先权限检查与 checkout 状态扫描区分；后续静默及超时修复见下一行 |
| 2026-11-06 04:30:31 UTC | PRD-103 静默状态与超时 | 隔离 clean/dirty status；generic、registered root、pin 与 command contract fixtures；缩短计时的 timeout fixture | 静默 status 对 clean 返回 0、对仅含嵌套元数据的 dirty root 返回 1；generic 22、registered root 13、checkout 10、path 8、impersonation 8 与 command contract 37 通过；两处 guard 的超时均拒绝 | 两处固定 `timeout` 30 秒、TERM 后 5 秒强杀，不将状态清单读入 shell；fixture 验证生产 timeout 参数并用真实短超时触发拒绝。Libra 内部扫描资源仍随 checkout 规模变化，host 必须限制规模；最终实现待 review、完整集成及精确提交 CI |
| 2026-11-06 04:34:46 UTC | PRD-103 工作区测试失败 | fmt、clippy、workspace build/test，与另一 integration 并发 | fmt、clippy、build 通过；`orion-logs` 的 workspace build 测试中链接器被 signal 9 终止，workspace test 失败 | 后台 shell 错误输出了成功标记，不能作为通过证据；待集成结束后串行重跑，并独立核对测试结果 |
| 2026-11-06 04:40:23 UTC | PRD-103 守门与预算复审 | Codex 独立审查 `01a1af21-8be7-79a1-a134-207e7f7c5cd0`；完整 integration、collect/check evidence | Codex PASS；先前版本 integration 为 `evidence ok`，清理检查通过 | RUN_ID `p103-full-20261106t0426z` 的 fixture 在最终静默状态与超时修改前执行，不能作为最终实现的完整集成证据；临时产物已清理，最终 diff 与精确提交 CI 仍待验证 |
| 2026-11-06 04:41:55 UTC | PRD-103 串行工作区重验 | fmt、clippy、workspace build/test | 四项均退出 0；检查日志无 `test result: FAILED`、`error: test failed` 或编译错误 | 设置 `CARGO_BUILD_JOBS=2`、`RUST_TEST_THREADS=2` 并在其他耗资源任务完成后依次运行；保留前次 signal 9 失败记录，最终 integration 与精确提交 CI 待完成 |
| 2026-11-06 04:52:09 UTC | PRD-103 最终工作树集成 | black-box wrapper、完整 integration、collect/check evidence、资源清理；shell 语法、ignore 同步与 workflow 校验 | 各阶段退出 0，`evidence ok`；generic 22、registered root 13、checkout 10、path 8、impersonation 8、command contract 37；生命周期与隔离检查通过 | RUN_ID `p103-final-20261106t0442z`，使用当时未提交工作树及本机 Libra 0.30.155；测试容器与临时产物已清理。当时最终 diff 复审和固定 Libra 版本的精确 main push CI 尚待完成，后续结果见下一行 |
| 2026-11-06 05:23:55 UTC | PRD-103 回归修复复审与精确 CI | Codex `01a1af33-d9d4-7590-b5f7-dcefec7e4d27`；[CI run 42165471594](https://github.com/gitmono-dev/orion2/actions/runs/42165471594) | Codex PASS；唯一 `orion2 CI` main push run completed/success，`pt01` 全部步骤成功；远端 generic 22、registered root 13、checkout 10、path 8、impersonation 8、command contract 37，`evidence ok` | 精确实现提交 `9c4b46b2151b15b4bbd681f9903d5464d2d76907`；固定 Libra、workspace、integration、collect/check 和 upload 均通过，生命周期与隔离检查通过。此为离线及 CI 验证，不代表生产发布或环境轮换 |
| 2026-11-06 05:33:47 UTC | PRD-92 预检配置与执行顺序 | `bash -n` 与 `--pin-root-checkout-fixtures` | 退出 0，checkout 16：两个合法场景、十四项拒绝；本地拒绝均未执行真实 fixture checker 或 fake GH 读取 | 预检使用静默完整 status 与 30 秒超时；覆盖隐藏未跟踪文件、分支头、仅含嵌套元数据的 checkout、假 clean 状态及缩短计时的 timeout fixture。完整回归、复审与精确提交 CI 待完成，保持 remote-pending |
| 2026-11-06 05:37:16 UTC | PRD-92 共享与全局配置回归 | wrapper、rotation、pin、path、checkout、impersonation、generic root 与 command contract fixtures；隔离全局 status 配置 | 均退出 0：checkout 16、path 8、impersonation 8、generic 22、registered root 13、command contract 37；隔离全局 `status.branch=true` 与 `status.showUntrackedFiles=no` 下 checkout 16、wrapper、generic 22 和 registered root 13 再次通过 | 未修改用户的真实全局配置；保留 PRD-103 的 status-slow fixture 与 PRD-92 的假 clean fixture。该阶段完整工作区、integration、Codex 和精确提交 CI 尚待完成 |
| 2026-11-06 05:50:14 UTC | PRD-103 收口 CI | [CI run 42168626386](https://github.com/gitmono-dev/orion2/actions/runs/42168626386) | 唯一 `orion2 CI` main push run completed/success，`pt01` 全部步骤成功 | 文档收口提交 `2a856f89e5bb36e95e2d92cb185ca0faf6a50d80`；Codex 收口审查 `01a1af51-d04a-7f91-ac80-b751db96ffca` PASS |
| 2026-11-06 05:53:51 UTC | PRD-92 查询时限修订 | Codex `01a1af5d-22c6-7ab3-a097-ef0beb47bac4`；`bash -n`、checkout 与 wrapper fixtures | Codex PASS 并指出非 status Libra 查询与共享 checker 在异常时可能无界等待的 P2；修订后 checkout 22、wrapper fixture 通过 | wrapper 对各 Libra 查询设 30 秒、对每个 checker 调用设 45 秒，TERM 后 5 秒强杀；短时限 fixture 验证五种预检查询及两个 checker 超时均无 fake GH 读取。共享 checker 独立运行时仍须由 host 限定整个授权调用；完整回归、复审及精确提交 CI 待完成 |
| 2026-11-06 05:57:03 UTC | PRD-92 时限修订回归 | wrapper、rotation、pin、path、checkout、impersonation、generic root 与 command contract fixtures；隔离全局 status 配置 | 均退出 0：checkout 22、path 8、impersonation 8、generic 22、registered root 13、command contract 37；隔离全局隐藏未跟踪文件与显示分支头后 checkout 22、wrapper 及 generic/registered root 再次通过 | 使用独立临时全局配置，未修改用户配置；该阶段完整工作区、integration、修订后 Codex 审查及精确提交 CI 尚待完成，后续结果见下 |
| 2026-11-06 06:04:22 UTC | PRD-92 修订后审查及工作区验证 | Codex `01a1af6f-2909-7ed1-8d9f-85dfc8e4cb17`；fmt、Clippy、workspace build/test、black-box wrapper | Codex PASS，无实质 P0/P1/P2；各工作区命令退出 0，日志无测试或编译失败标记 | 工作区命令串行运行，设置 `CARGO_BUILD_JOBS=2`、`RUST_TEST_THREADS=2`；审查覆盖时限修订，最终证据及文档变更尚待复审 |
| 2026-11-06 06:16:12 UTC | PRD-92 最终工作树集成 | 完整 integration、collect/check evidence、资源清理 | 各阶段退出 0，`evidence ok`；checkout 22、path 8、impersonation 8、generic 22、registered root 13、command contract 37；生命周期与隔离检查通过 | RUN_ID `p92-final-20261106t0604z`；本机当时的未提交工作树及 Libra 0.30.155，测试容器、volume、network 与临时产物已清理；当时最终复审与精确 CI 尚待完成，后续结果见下一行 |
| 2026-11-06 06:49:33 UTC | PRD-92 最终复审与精确 CI | Codex `01a1af81-7474-7202-9281-ad08a125d8d3`；[CI run 42174100672](https://github.com/gitmono-dev/orion2/actions/runs/42174100672) | Codex PASS，无实质 P0/P1/P2；唯一 `orion2 CI` main push run completed/success，`pt01` 全部步骤成功；远端 checkout 22、path 8、impersonation 8、generic 22、registered root 13、command contract 37，`evidence ok` | 精确实现提交 `110d5adb9ffc491583effd9f38988c2f34664020` 与审查快照一致；固定 Libra 0.30.108、workspace、integration、collect/check 和 upload 均通过，生命周期与隔离检查通过。此为离线及 CI 验证，不代表生产发布或 Environment 轮换 |
| 2026-11-06 06:59:08 UTC | PRD-93 历史 helper 与轮换阻断 | `libra show` 比对历史 PRD-86 提交 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 与后续 `68ffd457eeab6dc609f631835995257d006c9c10`；隔离角色 fixture | 旧 helper 未分离角色变量；两个角色、仅 variable、均未设置的三种配置均在 fake GH 前拒绝。仅 read 场景以 fake CI 模拟成功后，variable 调用仍在 fake GH 前拒绝。四例使用已关闭的虚拟 FD、fake GH 调用为零，临时目录已清理 | 记录中的旧 helper blob `66cecd6b53bd5657917ac7db226d36eaed0fe133`；后续 `68ffd457` 的 helper 清除其他角色的 FD 环境变量，但未关闭底层描述符。原命令还掩盖部分 checkout 查询失败、未独立核对候选 wrapper 与全部旧依赖，且写入后回读失败或超时不能证明旧 pin 保留。撤下原命令，卡片保持 blocked；本次未读取实际 root、Environment 或凭证，未执行轮换 |
| 2026-11-06 07:02:15 UTC | PRD-93 阻断后的计划校验 | `--command-contract`；计划与状态索引交叉检查 | 撤下原命令后 `command contract ok: 36`；107 张卡与状态索引无不一致 | 仅检查剩余命令的包装、语法与声明的静态约束，不证明其运行期安全；当时阻断文档待 Codex 审查和精确提交 CI |
| 2026-11-06 07:15:05 UTC | PRD-93 角色描述符修订 | Codex `01a1afab-c3a0-77d0-9e04-3e05675d3712`；`bash -n` 与 rotation offline fixtures | Codex 对整卡给出 FAIL：最终 pin 登记及回读尚未完成，未提出其他实质问题；当前 helper 修订后 `release pin rotation offline fixtures ok: 12` | 新 helper 验证角色 FD 数字与互异性，在子进程关闭其他具名角色 FD，并对每次调用设 30 秒及 TERM 后 5 秒强杀；fixture 使用非凭证文件和 fake GH，覆盖实际子进程 FD、可选 dispatch、重复/非法 FD 与缩短超时。旧 pin 的 helper 未改变，轮换和回滚仍阻断；完整回归、代码复审及精确提交 CI 待完成 |
| 2026-11-06 07:24:13 UTC | PRD-92 收口审查与 CI | Codex `01a1af9f-a177-7340-bfba-3006a9990d67`；[CI run 42177687421](https://github.com/gitmono-dev/orion2/actions/runs/42177687421) | Codex PASS，无实质 P0/P1/P2；唯一 `orion2 CI` main push run completed/success，`pt01` 全部步骤成功 | 收口提交 `96253c6c6c0ca50f855a28d308ac8f16726d986c` 与审查快照一致；此为精确收口提交 CI，不代表生产发布或 Environment 轮换 |
| 2026-11-06 07:24:13 UTC | PRD-93 角色隔离与共享根回归 | `bash -n`；rotation、wrapper、pin、path、checkout、impersonation、generic root 与 command contract fixtures | 均退出 0：rotation 12、pin 10、path 8、checkout 22、impersonation 8、registered root 13、generic root 22、command contract 36；wrapper fixture 通过 | 使用本地 fixture 和非凭证文件；旧固定根与实际 Environment 未核验，完整工作区、integration、修订后代码审查及精确提交 CI 仍待完成 |
| 2026-11-06 07:26:06 UTC | PRD-93 工作区检查 | fmt、Clippy、workspace build/test、black-box target 与 wrapper | 日志无测试或编译失败标记，六项均输出完成标记 | 工作区命令串行运行，`CARGO_BUILD_JOBS=2`、`RUST_TEST_THREADS=2`；当前命令执行器的外层 `set -e` 未生效，完成标记本身不能证明退出码，后续须以显式状态检查重验 |
| 2026-11-06 07:34:41 UTC | PRD-93 本地 integration 失败 | RUN_ID `p93-offline-20261106t0726z`；fixture、integration 与 evidence 检查日志 | rotation 12、checkout 22、path 8、impersonation 8、registered root 13、generic 22、command contract 36 通过；`staging_worker` 的 reconnect 案例达到重连上限，随后另一案例因 mutex poison 失败，1 passed/2 failed；evidence checker 报 `staging_worker status is not ok` | lifecycle 与 isolation 未完成，不可计为通过；外层 `set -e` 未生效，日志中的 `INTEGRATION_PASSED` 与 `CHECK_EVIDENCE_PASSED` 均为假成功标记。六个测试命名空间的清理检查均通过，临时产物已移除；重跑须显式检查每一命令的退出码，并保留本失败记录 |
| 2026-11-06 07:39:01 UTC | PRD-93 显式状态重验与失败路径修订 | shell 语法、fmt、Clippy、workspace build/test、black-box target 与 wrapper；隔离 integration 失败路径 | 各工作区命令的退出码均显式核对为 0；注入 cargo 退出码 37 时，integration 保留 37，继续执行隔离清理检查，且不读取未创建的 lifecycle 日志；修订后 shell 语法通过 | integration 曾在前置测试失败后尝试清理不存在的 lifecycle 日志，掩盖原始退出码；现仅在日志存在时清理，成功路径缺失日志仍报错。该负例使用临时 fake 工具，不连接环境；完整 integration 重跑仍待完成 |
| 2026-11-06 07:41:45 UTC | PRD-93 写入后回读失败负例 | 当前 helper 的隔离 fake GH 与本地状态文件 | fake 写入成功后 fake 回读失败；helper 退出 2，但本地模拟状态仍为新 SHA | 使用隔离临时 root、非凭证 FD 和合成 SHA；不涉及实际 Environment。该结果证明当前 helper 的失败退出不能保证保留旧值，不能替代真实环境证据或解决历史固定 helper 不兼容；真实写入超时及补偿操作亦可能结果未定 |
| 2026-11-06 07:49:54 UTC | PRD-93 本地 integration 重跑 | RUN_ID `p93-retry-20261106t0739z`；black-box、integration、collect/check evidence 与清理检查 | 各命令退出码显式核对为 0；`evidence ok`，33 组计数均非零且无失败，`staging_worker` 3/3；rotation 12、checkout 22、path 8、impersonation 8、registered root 13、generic 22、command contract 36；lifecycle 与 isolation 通过 | 本机未提交工作树及 Libra 0.30.155；六个测试命名空间通过清理检查，检查过的临时产物已移除。前次 reconnect 失败仍保留，根因尚未确认；代码复审与精确提交 CI 当时尚待完成 |
| 2026-11-06 07:52:39 UTC | PRD-93 重连失败隔离复查 | RUN_ID `p93-baseline-20261106t0750z`；未修改的 staging worker、smoke 与 test-infra 来源，`with-run.sh` 单独执行 `prd48_` | `prd48_business_heartbeat_and_bounded_reconnect` 1 passed、0 failed；命令及清理检查退出码均为 0 | 单独复查未重现先前达到重连上限的失败，不能据此断言根因或将失败标为已修复；PRD-93 仅更改文档、pin helper 与 integration 调度，不更改这些 staging 来源 |
| 2026-11-06 07:59:40 UTC | PRD-93 部分安全修订审查 | Codex `01a1afd8-fdb9-7c32-ba7a-0e6506787bdb`；审查快照与工作树完整 diff 比较 | 对角色 FD、时限、integration 失败处理及阻断文档的限定范围审查 PASS，无实质 P0/P1/P2；独立复现 fake 写入后回读失败，确认 helper 返回 2 且模拟值仍为新值 | 此 PASS 不代表 PRD-93 整卡验收：旧/新固定根校验、兼容旧 root 的轮换与失败恢复、远端登记回读和新 wrapper 验证均未完成；先前 staging 重连失败根因未明，精确提交 CI 及当次授权仍待完成。完整 integration 的显式退出码重跑与 33 组计数见上两行 |
| 2026-11-06 08:13:45 UTC | PRD-93 重连失败重复复查 | RUN_ID `p93-baseline-20261106t0809z-2`、`p93-baseline-20261106t0809z-3`；未修改 staging 来源的 `prd48_` | 两次均 1 passed、0 failed，命令及清理检查退出码均为 0 | 加上前一次隔离复查共三次未重现；首次失败仍保留，不能断言根因或称为已修复 |
| 2026-11-06 08:13:45 UTC | PRD-93 历史 helper 离线适配探索 | 从历史提交 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 提取实际 rotation、gh-as、CI checker 与 pread helper；临时 timeout adapter、fake GH 与非凭证 FD | 在隔离临时 root 中，历史 helper 完成 fake CI 查询、fake 写入和 fake 回读；fake GH 验证读、写调用各保留对应角色 FD、关闭另一角色 FD，返回 0，临时目录已清理 | 仅证明一种本地适配思路：父 helper 仍继承两个指向非凭证文件的真实 FD，临时 adapter 未经认证或审查，也未实现 root/blob 预检、完整超时或失败恢复；不得用于真实轮换，旧 pin 保留保证和现场状态仍未解决 |
| 2026-11-06 08:17:58 UTC | PRD-48 重连上限受控复现 | RUN_ID `p93-delay-20261106t0817z`；未修改 staging 来源，仅对该测试命名空间的 proxy 注入至少两秒停机 | `prd48_` 以 101 退出并出现 `staging reconnect limit exceeded`，与首次失败的主要错误相同；测试资源清理检查退出 0 | 原有五次、100ms 间隔的有界重试在该受控停机场景下耗尽；这是刻意注入的负例，不证明首次失败由相同停机造成，也不证明产品缺陷或声称问题已修复 |
| 2026-11-06 08:29:09 UTC | PRD-93 离线证据审查 | Codex `01a1aff3-0b47-7a70-b637-12359f4fe915`；完整证据 diff 与工作树比较 | 限定范围审查 PASS，无实质 P0/P1/P2；审查者独立复现历史 helper 的合成 adapter 实验，并核对重连复查与受控负例日志 | 此审查只覆盖离线证据和其限制；实际 host、Environment、凭证与 pin 轮换均未验证，PRD-93 仍 blocked，严格失败恢复要求仍未满足 |
| 2026-11-06 08:35:27 UTC | PRD-93 部分检查点复审与精确 CI | Codex `01a1afdf-d501-76a3-a0e9-673915b4f25a`；[CI run 42185496873](https://github.com/gitmono-dev/orion2/actions/runs/42185496873) | 限定范围复审 PASS，无实质 P0/P1/P2；唯一 `orion2 CI` main push run completed/success，`pt01` 全部步骤成功；rotation 12、checkout 22、path 8、impersonation 8、registered root 13、generic 22、command contract 36，lifecycle、isolation 与 `evidence ok` | 精确提交 `c56263bf913160cc5974c14f7b425ce372537842` 与审查快照一致；固定 Libra 0.30.108。此为离线/CI 部分检查点，不能视为 PRD-93 整卡 PASS 或生产轮换证据；先前 staging 自发失败根因仍未确认 |
| 2026-11-06 09:18:10 UTC | PRD-93 证据检查点 CI | [CI run 42190139193](https://github.com/gitmono-dev/orion2/actions/runs/42190139193) | 精确 SHA 的唯一 `orion2 CI` main push run completed/success；唯一 `pt01` job 及每一步均成功 | 证据提交 `0b46f9915363e33133d7fb0369309178abd3de8f`；Codex `01a1b000-4299-7812-a07b-2306d4fddd98` 对证据限定范围 PASS，不代表 PRD-93 整卡完成或真实轮换 |
| 2026-11-06 09:18:10 UTC | PRD-48 租约唯一性修订与隔离验证 | `bash -n`；RUN_ID `p48-leasecheck-20261106t0906z`、`p48-dupe-20261106t0913z` | 原查询只筛选原 lease ID，无法排除其他行；修订后同一次查询统计该 attempt 的全部 lease 和匹配原 ID 的行。正常 `prd48_` 为 1 passed、0 failed；独立负例在原 lease 仍存在、替换 session 数大于 1 时插入额外 expired lease，确认总数为 2、原行数为 1，smoke 退出 1 并拒绝 | 负例使用本机隔离测试数据库及临时 Docker 适配器，不涉及生产；两次测试命名空间和临时适配器均已清理。此前历史运行不证明没有其他 lease；初版修订的完整回归、Codex 审查与精确提交 CI 当时尚待完成；之后计数检查移至任务完成验证之后，须重新验证 |
| 2026-11-06 09:18:10 UTC | WS session 失败路径静态检查 | `crates/orion-server/src/ws.rs`、`crates/orion-db/src/leases.rs` 与 `crates/orion-server/src/janitor.rs` 只读分析 | 若断连后的数据库清理失败，调用方丢弃错误，旧 session 可仍为 connected；之后同 worker 注册会冲突，而 janitor 只处理过期 lease | 此为按代码路径发现的条件性风险，尚未做数据库故障注入，亦不能据此确定先前 staging 重连失败的原因；须另行修复或验证，当前租约断言修订不解决该路径 |
| 2026-11-06 09:32:00 UTC | PRD-48 修订后本地完整整合 | RUN_ID `p48-fix-20261106t0920z`；black-box、integration、collect/check evidence 与清理检查 | 各命令退出码均显式核对为 0；33 组计数均非零且无失败，`staging_worker` 3/3；rotation 12、checkout 22、path 8、impersonation 8、command contract 36，lifecycle、isolation 与 `evidence ok` | 本机当时的未提交工作树；六个测试命名空间通过清理检查，检查过的临时产物已移除。之后计数检查移至任务完成验证之后，须重新验证；直接命令、工作区检查、Codex 审查及精确提交 CI 在该时点尚待完成 |
| 2026-11-06 09:34:19 UTC | PRD-48 直接重连与工作区复验 | RUN_ID `p48-direct-20261106t0932z`；计划指定的直接 reconnect、fmt、Clippy、workspace build/test | 直接 smoke、资源清理及四项工作区命令的退出码均显式核对为 0，日志无测试或编译失败标记 | 本机当时的未提交工作树，`CARGO_BUILD_JOBS=2`、`RUST_TEST_THREADS=2`；之后计数检查移至任务完成验证之后，须重新验证；Codex 审查与精确提交 CI 在该时点尚待完成 |
| 2026-11-06 09:42:27 UTC | PRD-48 修订审查与任务重开 | Codex `01a1b036-e0f7-7ab1-a87d-14fb676281c9`；完整审查差异与工作树比较 | Codex FAIL：租约查询修订正确，但本卡仍标 done/complete，未反映先前未知根因的重连失败与 session 清理风险（P2）；审查快照与当时完整工作树差异一致 | 本卡改为 blocked/空，重开重连与租约唯一性验收；下游历史完成记录不等于当前依赖门槛已满足。真实失败原因仍未确认；须处置 session 风险并完成复审及精确提交 CI |
| 2026-11-06 09:49:41 UTC | PRD-48 完成后计数复验 | RUN_ID `p48-postcheck-20261106t0944z`、`p48-post-dupe-20261106t0945z`；`prd48_` 正例与隔离数据库注入负例 | 计数移至任务成功状态确认之后；正例 1 passed、0 failed，命令退出 0。负例确认 attempt 已 succeeded、替换 session 为 2，原 lease 仍在且总数为 2，smoke 退出 1 并报告重复租约；两个测试命名空间均已清理 | 使用本机隔离测试数据库；临时适配器与脱敏日志保留至 Codex 审查结束后清理。本修订的完整整合、复审与精确提交 CI 当时尚待完成；未解释先前自发重连失败，也未修复 session 清理风险 |
| 2026-11-06 09:59:23 UTC | PRD-48 完成后计数完整整合 | RUN_ID `p48-post-int-20261106t0949z`；black-box、integration、collect/check evidence 与清理检查 | 各命令退出码显式核对为 0；33 组计数均非零且无失败，`staging_worker` 3/3；rotation 12、checkout 22、path 8、impersonation 8、command contract 36，lifecycle、isolation 与 `evidence ok` | 本机未提交工作树，六个测试命名空间通过清理检查，检查过的临时产物已移除；直接命令、最终审查与精确提交 CI 在该时点尚待完成。本结果不解释先前失败原因，也不修复 session 风险 |
| 2026-11-06 10:01:49 UTC | PRD-48 完成后计数直接重验 | RUN_ID `p48-post-direct-20261106t1000z`；计划指定的直接 reconnect 与清理检查 | 检查通过并输出 `staging worker reconnect lease=unique`、`staging worker reconnect smoke ok`；命令及清理退出码均显式核对为 0 | 本机未提交工作树；复审与精确提交 CI 当时尚待完成，PRD-48 仍 blocked |
| 2026-11-06 10:15:34 UTC | PRD-48 阻断检查点复审 | Codex `01a1b050-4973-79b1-8484-20422f9f7568`；审查快照与工作树完整差异比较 | 限定范围 PASS，无实质 P0/P1/P2；确认租约计数、任务重开、历史证据及隔离测试记录 | 仅审查部分检查点，PRD-48 和 PRD-93 均仍 blocked；先前自发重连失败原因及 session 清理风险未解决，最终差异复审与精确提交 CI 尚待完成 |
| 2026-11-06 10:48:38 UTC | PRD-48 租约检查点最终审查与 CI | Codex `01a1b05c-9ded-7553-bdf1-059cc09a83b1`；[CI run 42202216493](https://github.com/gitmono-dev/orion2/actions/runs/42202216493) | 最终差异限定范围 PASS；提交 `3a693f2c3d57d7000e0dacfff2ea33799b72f9c5` 与审查快照一致；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 和全部 21 个步骤 completed/success | 仅为租约断言与阻断状态的检查点，不代表 PRD-48 或 PRD-93 整卡通过；审查后的负例临时适配器和日志已清理 |
| 2026-11-06 10:48:38 UTC | PRD-48/56 session 清理故障隔离复现 | RUN_ID `p56-cleanup-baseline-20261106t1022z`；真实 WebSocket、本机隔离 PostgreSQL trigger | 活跃连接的重复注册被拒绝；注入断连清理失败后旧 session 仍为 connected，撤销注入后重连收到 conflict；回归测试按预期退出 101，命名空间清理通过 | 证实 session 清理缺陷，但不证明它导致此前自发整合失败。后续第一版修订在故障期间返回 `invalid_request`，隔离测试退出 101；调整错误处理后局部测试通过，完整修复与复审仍在进行 |
| 2026-11-06 10:48:38 UTC | PRD-56 session 修订初步验证与审查限制 | RUN_ID `p56-session-races-20261106t1048z`、`p56-stale-guard-20261106t1055z`、`p56-compat-20261106t104418z`；Codex `01a1b070-1fc5-7200-bc7f-449a105b9188` | 本机当时工作树的清理故障和提交逾时隔离测试 2/2、旧 session 清理回归 1/1、原有协议心跳测试 1/1；资源均清理。Codex 提前审查因输出上限中断，返回码 1，未给出有效结论 | 前两个 RUN_ID 的时间样式后缀为手动选取的标识，非实际执行时间；实际结果分别在 10:38:06 和 10:39:18 UTC 前完成。此后修订仍在变化，须重跑测试并取得有效复审；Clippy 首次发现两处警告，须修复并重验 |
| 2026-11-06 10:52:47 UTC | PRD-56 session 容量与竞态复验 | RUN_ID `p56-fault-races-20261106t105112z`；server Clippy | 修订后容量满且清理失败时拒绝，数据库恢复后回收一个待清理项并注册成功 1/1；清理失败重连与提交超时后重试 2/2；旧 session 延迟清理 1/1；Clippy `--all-targets -- -D warnings` 通过。命令和资源清理退出码均显式核对 | 本机未提交工作树；提交超时测试在数据库提交仍阻塞时重试，再放行并确认旧提交实际可见；隔离验证不解释此前自发整合失败。完整回归、有效 Codex 审查和精确提交 CI 尚待完成 |
| 2026-11-06 11:35:22 UTC | FIX-01 设计审查与更正 | Codex `01a1b07e-3a9c-7990-8227-62601a2a0c72`、`01a1b091-e418-72b3-ab77-487d00da36ab`、`01a1b097-9274-7d90-8235-43d3b01137c8` | 首次有效审查虽以 PASS 开头但列出四项 P2：hash 冲突文档、活跃连接保护测试、无依据的活跃 worker 总上限和 fixture 隔离；修订为仅限制新增待处理登记，并补测试和清理。两次后续审查及一次续审均因输出上限中断、返回码 1，无有效 verdict | 按 ER-10 将服务端修复列为 FIX-01，PRD-48 保持 blocked；后续须对最终完整差异取得有效 Codex 审查，不能把列有问题的 PASS 或中断审查当作最终通过 |
| 2026-11-06 11:35:22 UTC | FIX-01 工作区与隔离回归 | RUN_ID `p56-final-fault-20261106t111142z`；`fix01-cap-20261106t113156z`、`fix01-race-20261106t113221z`、`fix01-old-20261106t113250z`、`fix01-heart-20261106t113315z` | 容量故障/恢复与活跃项保护重复通过；专属命令分别通过 1、2、1、1 项；原有 WS 单元测试 5 项通过。fmt、workspace Clippy、build/test、black-box target、ignore sync 与 workflow validation 均通过，资源和临时目录清理通过 | 本机未提交工作树；延迟提交测试在提交仍阻塞时重试，并在放行后确认旧提交可见。上述隔离故障不能解释原先自发失败 |
| 2026-11-06 11:35:22 UTC | FIX-01 完整整合与 staging 重连 | RUN_ID `p56-int-20261106t111644z`、`p48-session-test-20261106t112843z`、`p48-session-direct-20261106t112955z` | black-box、整合、收集和检查结果均成功；33 组计数非零且无失败，`production_bootstrap` 42/42、`staging_worker` 3/3，CI 新接入的容量回归 1/1，lifecycle、isolation 和 `evidence ok` 均通过。后续隔离重连与直接 smoke 通过，原 lease 唯一性检查通过；六个整合命名空间和两次直接验证均清理 | 本机未提交工作树；已检查并移除本轮临时产物，不代表精确提交 CI 或生产环境证据，也不证明先前自发失败的根因 |
| 2026-11-06 11:41:45 UTC | FIX-01 完整差异审查与 CI 计数修订 | Codex `01a1b0a6-d514-76d2-aaba-e7508df92a26`；RUN_ID `fix01-ci-count-20261106t114114z` | Codex 返回 PASS，无实质 P0/P1/P2，审查快照与当时完整差异一致。根据其非阻断意见，CI 改为明确要求恰好 1 项通过；真实隔离数据库下实际 CI 函数通过，模拟 0 项、2 项及超时均按预期拒绝且临时日志清理 | 计数修订和本证据行位于该审查之后，须对最终完整差异复审；上述完整整合是在计数修订前运行，修订后已单独验证 CI 函数，精确提交 CI 尚未运行 |
| 2026-11-06 12:14:07 UTC | FIX-01 最终审查与精确提交 CI | Codex `01a1b0ab-749d-7c73-9b5e-b0cc23d9e18a`；[CI run 42212925839](https://github.com/gitmono-dev/orion2/actions/runs/42212925839) | 最终完整差异 PASS，无实质 P0/P1/P2；实现提交 `480d68aa32fb1e06f5b0480cb5a084bab0ea9ed5` 与审查快照一致。该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | 该 CI 验证实现提交，不替代本次结案文件差异的独立审查及其精确提交 CI；隔离故障与修复不能解释 PRD-48 先前自发失败的根因 |
| 2026-11-06 13:06:21 UTC | FIX-01 结案审查与 CI | Codex `01a1b0cb-4184-7cc0-82ee-e667a0244d4a`；[CI run 42217240781](https://github.com/gitmono-dev/orion2/actions/runs/42217240781) | 结案完整差异 PASS，无实质 P0/P1/P2；提交 `1959d0d8a174918b2eb2675f55216e74aebd8e49` 与审查快照一致，其唯一 `orion2 CI` main push run、唯一 `pt01` job 和全部 21 个步骤均 completed/success | 结案审查与 CI 是对结案提交的验证；不代表 PRD-48 或 PRD-93 已解除阻断，也不证明生产环境状态 |
| 2026-11-06 13:11:53 UTC | PRD-48 有界停机与诊断对照 | RUN_ID `p48-before2-20261106t130510z`、`p48-final-20261106t130838z`；本机隔离代理与数据库 | 代理停止后至少等待两秒且观察到失败重试；旧 5 次、100ms 设置按预期耗尽，诊断记录尝试 1–5，测试退出 101。一秒延迟的中间修订在同场景通过 1/1，原 assignment 与唯一 lease 保持；伪造的非白名单诊断未进入输出。两次命名空间、测试工作目录及临时适配器清理检查通过 | 基线及修订均为隔离验证；不能证明受控停机是历史自发失败的原因。此后根据预审继续修订，最终工作树的完整整合、Codex 复审和精确提交 CI 尚待完成，PRD-48 仍 blocked |
| 2026-11-06 13:35:23 UTC | PRD-48 中间整合与预审修订 | RUN_ID `p48-int-20261106t131648z`；Codex `01a1b104-34d8-75b2-837a-5ad101cb06f4` | 一秒延迟中间工作树的 black-box、完整整合、收集和检查均通过；33 组计数非零且无失败，`production_bootstrap` 42/42、`staging_worker` 3/3、`production_healthcheck` 1/1，容量、lifecycle、isolation 与清理通过。预审虽以 PASS 开头但列出两项 P2：早期失败原因丢失及代理启动时间余量不足 | 两项意见均继续修订，不能把预审视为最终通过；后续工作树须重跑受影响测试、完整整合并复审。原自发失败原因仍未知 |
| 2026-11-06 13:35:23 UTC | PRD-48 预审修订的隔离回归 | RUN_ID `p48-slowstart-20261106t133239z`、`p48-early-20261106t133459z`；固定原因白名单单元测试 | 重连间隔改为两秒后，代理停止至少两秒并额外延迟启动三秒，重连回归 1/1，原 assignment 与唯一 lease 保持，非白名单诊断未输出；提前注入服务失败时，Rust 测试包装按预期退出 101，固定原因可见，非可信输出和 marker 缺失误报均未出现。单元测试 1/1，隔离资源和临时目录清理通过 | 故障注入仅用于本机隔离测试；该测试只验证包装层输出。后续检查发现直接 smoke 的两个服务器启动失败分支仍会转印原始服务器日志，须另行修复验证。PRD-48 保持 blocked |
| 2026-11-06 13:50:16 UTC | PRD-48 当前修订工作区检查 | ignore sync、fmt、Clippy、workspace build/test、black-box、workflow 和命令契约 | 命令均退出 0；workspace 51 组、135 passed、0 failed；black-box 6 passed、0 failed；命令契约通过 | 本机当前工作树，完整整合、最终 Codex 复审及精确提交 CI 尚待完成 |
| 2026-11-06 13:50:16 UTC | PRD-48 直接重连与重试耗尽 | RUN_ID `p48-direct-20261106t134546z-673291`、`p48-exhaust-20261106t134657z-097e38`；本机隔离 proxy 和数据库 | 直接 reconnect 退出 0，心跳、唯一 lease 与完成标记均满足；故意保持代理停止至观察五次失败后重启，测试按预期退出 1，输出尝试 1–5 与固定失败原因，不输出注入的非白名单文本；两次命名空间、测试目录和临时适配器清理通过 | 五次耗尽属于受控负例，不能推断历史自发失败原因；PRD-48 仍 blocked |
| 2026-11-06 14:00:24 UTC | PRD-48 两秒延迟修订的中间整合 | RUN_ID `p48-intfinal-20261106t134959z-a20e`；本机 black-box wrapper、完整 integration、collect/check | 四阶段均退出 0；33 组结果非零且无失败，`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 3/3，容量、lifecycle、isolation 与 evidence 检查通过。六个隔离命名空间与本次临时产物清理通过 | 此次整合在直接 smoke 的原始服务器日志问题修复之前，属于中间结果，不代替后续最终工作树验证或精确提交 CI |
| 2026-11-06 14:02:06 UTC | PRD-48 直接启动失败日志负例 | RUN_ID `p48-rawbefore-20261106t140013z-115f`；新增隔离测试直接运行 smoke 的共享启动路径 | 故意失败的本地测试服务器在启动日志写入测试标记；修复前单测按预期以 101 退出并检测到 smoke 转印该内容，外层测试输出未打印标记，命名空间与临时目录清理通过 | 这是受控的非秘密标记，不代表真实凭证曾泄漏；修复后测试及完整整合尚待完成 |
| 2026-11-06 14:04:29 UTC | PRD-48 首次日志修订的回归失败 | RUN_ID `p48-privacy-20261106t140150z-019d`；两项隔离 PRD-48 回归 | 回归退出非零，未取得两项通过标记；包装仅保留成功与否，未保留具体退出码和失败详情。测试标记未打印，隔离资源清理通过 | 随后源码检查发现两个启动分支缩排不同，首次替换遗漏初始启动分支；现已移除剩余日志转印，不能把该次失败视作通过 |
| 2026-11-06 14:07:44 UTC | PRD-48 日志修订后的隔离回归 | RUN_ID `p48-privacy2-20261106t140418z-c19b`、`p48-directfinal-20261106t140531z-65e8` | 两项 `prd48_` 回归均通过，直接启动失败保留固定原因且不转印测试服务器输出；直接 reconnect 退出 0，心跳、唯一 lease 与完成标记均满足，测试标记未输出。两次隔离资源与临时目录清理通过 | 仅证明本机隔离场景；当时最终完整工作区与整合、Codex 复审及精确提交 CI 仍待完成，历史自发失败原因仍未知 |
| 2026-11-06 14:10:01 UTC | PRD-48 日志修订后的工作区检查 | ignore sync、fmt、Clippy、workspace build/test、black-box、workflow、命令契约与 smoke 脚本语法 | 命令均退出 0；workspace 51 组、135 passed、0 failed；black-box 6 passed、0 failed；命令契约 36 个通过 | 当前本机工作树；最终隔离整合、Codex 复审及精确提交 CI 尚待完成 |
| 2026-11-06 14:12:42 UTC | PRD-48 TTL 重启失败日志负例 | RUN_ID `p48-ttlprivacy-20261106t140951z-d3ed`；本机隔离 recovery smoke 与临时测试服务器包装 | 真实测试服务器先正常启动，按 TTL 流程停止后等待至少 61 秒，再注入重启失败；smoke 按预期退出 1，固定原因可见、非可信测试标记未输出，命名空间与临时目录清理通过 | 此负例未执行后续租约状态查询，仅证明本机受控日志路径，不是生产恢复或环境证据 |
| 2026-11-06 14:22:21 UTC | PRD-48 日志修订后的隔离整合 | RUN_ID `p48-lastint-20261106t141232z-9250`；black-box wrapper、完整 integration、collect/check | 四阶段均退出 0；33 组结果非零且无失败，`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4，容量、lifecycle、isolation 与 evidence 检查通过；六个隔离命名空间和本次临时产物清理通过 | 验证对象为本机 `1959d0d8a174918b2eb2675f55216e74aebd8e49` 加当时未提交代码修订，并非该 SHA 的远端 CI。操作文档的超时说明在整合期间校正；此后按 Codex 意见继续修订，PRD-48 仍 blocked |
| 2026-11-06 14:29:40 UTC | PRD-48 完整差异 Codex 复审 | Codex `01a1b13e-e891-73c2-bf66-bc31a70c48fb`；完整 569 行差异与复审后快照一致 | FAIL：P2 指出 Rust 测试包装的固定错误白名单遗漏三种任务创建和两种监听地址错误，可能使早期失败仅显示空原因；原日志转印修复和受控停机验证被认可 | 已将五个固定原因加入白名单并增加精确匹配负例；修订后须重新运行受影响测试、完整整合和 Codex 复审，不能将本次 FAIL 当作通过 |
| 2026-11-06 14:32:51 UTC | PRD-48 Codex 意见修订的工作区检查 | 五项新增固定原因、精确匹配与非可信后缀负例；ignore sync、fmt、Clippy、build、workspace、black-box、workflow、命令契约和脚本语法 | 白名单单元测试 2/2；逐项盘点 smoke 脚本自身在 reconnect 模式可达的 24 个固定 `fail`/`SystemExit` 原因均已覆盖。所有工作区命令退出 0；workspace 51 组、136 passed、0 failed；black-box 6/6，命令契约 36 个通过 | 不转印动态或原始错误；当时本机隔离完整整合、最终 Codex 复审及精确提交 CI 尚待完成 |
| 2026-11-06 14:44:28 UTC | PRD-48 Codex 意见修订后的隔离整合 | RUN_ID `p48-reviewint-20261106t143432z-fe5d`；black-box wrapper、完整 integration、collect/check | 四阶段均退出 0；33 组结果非零且无失败，`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4，容量、lifecycle、isolation 与 evidence 检查通过；六个隔离命名空间和本次临时产物清理通过 | 验证对象为本机 `1959d0d8a174918b2eb2675f55216e74aebd8e49` 加未提交代码修订，并非该 SHA 的远端 CI；当时最终 Codex 复审和精确提交 CI 尚待完成，PRD-48 仍 blocked |
| 2026-11-06 15:13:15 UTC | PRD-48 历史失败处置只读分析 | Codex `01a1b162-26e4-7492-8f8e-e65d7bc2e0c8`；原失败、基线复查及独立修复的既有记录 | 分析指出，现有证据不能证明原始自发失败已修复；三次基线复查未复现，受控停机和 FIX-01 不能证明原失败原因。计划要求对原失败作有证据的处置，并要求全量或集成暴露的失败修复，或用基线复现登记为既有失败 | 此为只读分析，不是整卡最终审查或风险豁免；不得以不明根因、受控负例或后续绿灯单独宣称原失败已修复，PRD-48 仍 blocked |
| 2026-11-06 15:25:15 UTC | PRD-48 重连修订检查点复审与精确提交 CI | Codex `01a1b157-a6fa-7303-a5a9-02bb0a0c70e9`；[CI run 42238766763](https://github.com/gitmono-dev/orion2/actions/runs/42238766763) | 完整 599 行差异的限定范围审查 PASS，无实质 P0/P1/P2；签名提交 `afb8a6e46d4d1bfe2d57e8948ca5198caee9ba3f` 与审查快照一致。该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | 此为离线修订的部分检查点，不代表 PRD-48 或 PRD-93 整卡验收，也不证明自发失败原因或生产、Environment 状态；本次证据补记另行审查 |
| 2026-11-06 15:29:19 UTC | PRD-48 证据补记预审 | Codex `01a1b177-e377-7da3-8e84-b83536fc8cb0`；当时两文件完整差异 | 限定范围 PASS，无实质 P0/P1/P2；两项非阻断文字意见指出阻断说明未反映部分检查点已完成、验收条目未区分已修复的独立 session 缺陷与仍未处置的自发失败 | 已澄清两处文字，卡状态与未勾选验收保持不变；这些修订及本行在该次审查之后，最终完整差异须重新审查 |
| 2026-11-06 16:02:21 UTC | PRD-48 证据补记最终审查与精确提交 CI | Codex `01a1b17c-634c-78b2-a93b-4d7618bf0122`；[CI run 42244571676](https://github.com/gitmono-dev/orion2/actions/runs/42244571676) | 完整 54 行差异 PASS，无实质 P0/P1/P2；签名提交 `b4fd9041ac7e84ae6e9c19182081efc215f442e5` 与审查快照一致。该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | 审查另提差异外 P3：卡内 2026-11-02 历史行仍写 100ms 间隔；该行记录当时设置，按原样保留。此提交只补记证据，PRD-48 当时仍 blocked |
| 2026-11-06 23:13:12 UTC | PRD-48 当前提交重连重复验证 | RUN_ID `p48-repeat-20261106t230106z-1` 至 `p48-repeat-20261106t231200z-10`；干净工作树 `b4fd904`，每次以 `with-run.sh` 运行 `prd48_` | 10/10 退出 0，均为 2 passed、0 failed，耗时 48.30–48.43 秒；无失败标记，带标签容器、网络、卷、临时目录与产物目录均无残留 | 后续绿灯本身不证明原自发失败已修复，仅作处置依据之一；原始日志提取计数后删除 |
| 2026-11-06 23:32:00 UTC | PRD-48 代理重启窗口量测 | RUN_ID `p48-window-20261106t232557z-1`、`p48-window-20261106t232710z-2`、`p48-window-20261106t232823z-3`、`p48-window-20261106t232935z-4`、`p48-window-20261106t233048z-5`；直接 reconnect smoke，只读 Docker 事件与每 5 毫秒一次的本机 TCP 探测 | 5/5 smoke 退出 0，续租、唯一 lease 与完成标记各 1，无残留。每次先发 SIGQUIT，约 10.06–10.08 秒后经 SIGKILL 才退出；容器退出至重新启动 73.8–81.7 毫秒，至端口重新监听 92.0–97.4 毫秒 | 本机正常负载下当前代码的量测；旧 5 次、100ms 预算约 0.5 秒，在此窗口约余 0.4 秒，不能代表原整合当时的负载。未直接量测 WebSocket 存续：若连接在 SIGQUIT 时即断开，现行 5 次、两秒设置会在端口约 10.16 秒恢复前耗尽，与 5/5 通过不符，故推断 nginx 保留连接至 SIGKILL。探测只输出固定时长字段 |
| 2026-11-06 23:37:19 UTC | PRD-48 原失败时序比对 | 原失败保留输出的固定行；RUN_ID 前缀 `p48-t20-`（secure 测试单独 3 次）与 `p48-tl-`（直接 reconnect 时间线 2 次），23:32–23:37 UTC | 原输出：secure 测试先通过，`prd48_` 达到重连上限，`prd58_` 因 mutex poison 失败，共 41.88 秒。secure 单独 2.45–2.52 秒，故 `prd48_` 约 39.4 秒；时间线续租标记 24.59、24.79 秒，完成标记 47.32、47.52 秒。按 worker 重启时仍连线，以续租标记加 3 秒等待、约 10.07 秒停止及旧设定约 0.5 秒推算约 38.2–38.4 秒（未计失败后清理），与观察相差约 1 秒；若重启前已退出，按 nginx 无连接时收到 SIGQUIT 即退出推算约 28 秒，相差约 11 秒 | 只定位失败窗口：原输出无逐次尝试诊断或时间戳，不能区分代理恢复延迟与服务端拒绝，也不排除未知机制；完整 RUN_ID 未记录，原始日志提取后删除。当前 `prd48_` 测试含受控停机注入，不与原耗时比较 |
| 2026-11-06 23:40:41 UTC | PRD-48 首次门槛尝试中断与清理 | RUN_ID `prd-48-20261106t233852z`；第一条 Verification | 本机监控工具停止时中断外层脚本，未取得测试结论。核对 run 标签与类型后删除残留测试代理容器及工作目录（含测试生成的临时凭证文件，未输出内容），`assert-cleaned.sh` 退出 0，8081 端口释放 | 中断由执行工具造成，不计为通过或失败，随后完整重跑 |
| 2026-11-06 23:53:40 UTC | PRD-48 当前提交整卡门槛 | 干净工作树 `b4fd904`；两条 Verification（RUN_ID `prd-48-20261106t234100z`、`prd-48-worker-20261106t234212z`），ignore sync、fmt、Clippy、build、workspace、black-box target、workflow；RUN_ID `p48-gate-20261106t234425z` 的 black-box、完整 integration、collect/check evidence | 每步退出码显式核对为 0。`prd48_` 2 passed、0 failed；直接 reconnect 的 ping、续租、唯一 lease 与完成标记各 1；workspace 51 组 136 passed、0 failed；black-box 6/6；integration 27 组 233 passed、0 failed，33 组计数非零且无失败，`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；rotation 12、checkout 22、path 8、impersonation 8、registered root 13、generic 22、command contract 36，容量、lifecycle、isolation 与 `evidence ok` | 无带标签容器、端口或进程残留，本次 artifact 与临时目录已删除，工作树无改动；原始日志提取计数后删除。此为本机门槛，不代表精确提交 CI |
| 2026-11-07 00:04:53 UTC | PRD-48 中断尝试的临时适配器清理 | RUN_ID `prd-48-20261106t233852z`；系统临时目录检查 | 发现该中断测试遗留的临时 Docker 适配器目录，仅含测试自身的适配器脚本；核对属主与类型后删除，同类目录无剩余 | 测试进程被中断时未执行析构清理；目录不含凭证，不影响测试结论 |
| 2026-11-07 00:05:22 UTC | PRD-48 历史重连失败处置 | 汇总 `p93-offline-20261106t0726z` 原失败、`p93-baseline-*` 三次未复现、`p93-delay-20261106t0817z`、`p48-before2-20261106t130510z`、`p56-cleanup-baseline-20261106t1022z`、FIX-01、`afb8a6e` 与 `b4fd904` 的审查和 CI，以及上述时序、窗口、重复与门槛 | 时序比对把失败定位于故意重启代理、worker 断线后的重连窗口。窗口内两种机制可产生同一主要错误：旧 5 次、100ms 预算被约 0.5 秒以上的代理不可用耗尽，已在未修改的基线来源复现该错误；断连清理失败使旧 session 保持 connected、重连收到 conflict，已在基线服务端复现，旧客户端把每次拒绝计为失败尝试。前者由两秒延迟修订扩至约 10 秒预算，并经代理停止至少两秒再延迟启动三秒的回归验证；后者由 FIX-01 修复；修订后每次失败尝试输出固定阶段诊断 | 据此按 ER-13 与完成判据登记为基线可复现机制均已修复的既有间歇失败。基线复现为受控注入，并非原条件下自发重现；不宣称原单次失败的确切根因，也不排除其他机制，例如负载下清理变慢而非失败、使 conflict 持续超过 0.5 秒（新的约 10 秒预算可容纳不超过该时长的此类延迟）；再次出现须按新诊断另行处置。PRD-48 改为 in-progress/locally-accepted，不是 done；本卡最终审查、推送与精确提交 CI 尚待完成 |
| 2026-11-07 00:18:10 UTC | PRD-48 处置差异预审 | Codex `01a1b356-2228-7231-a964-8d84a4b5bf16`、`01a1b35a-ec1a-7f52-98e8-2b63844edf9b`；当时两文件完整差异 78、79 行 | 两次均 PASS，无实质 P0/P1/P2，认可处置符合登记路径及状态迁移。首轮 P3：推算含未列明的约 0.15 秒、WebSocket 存续写成量测、未列负载下清理变慢、清理附注晚于行时间，均已修订；次轮 P3：约 28 秒推算依赖 nginx 无连接时收到 SIGQUIT 即退出的前提，部分 RUN_ID 与耗时无法由保留文件复核 | 已标明该前提并补充下一行量测；无法复核的数值已注明原始日志提取后删除。这些修订及本行在两次审查之后，最终完整差异须重新审查 |
| 2026-11-07 00:19:20 UTC | PRD-48 无连接时代理停止量测 | RUN_ID `p48-quit-20261107t001912z`；与 smoke 相同摘要的 nginx 镜像，默认配置、不发布端口、无任何连接，`docker restart` 3 次并读取 Docker 事件 | 每次只发 SIGQUIT，容器在 128.1–154.2 毫秒内退出，未出现 SIGKILL；每次 restart 共 237–268 毫秒；容器已删除，无带标签残留 | 使用默认配置而非 smoke 的 TLS 与代理配置；仅证实 23:37:19 行约 28 秒推算的前提，即无连接时 nginx 不等待 10 秒停止期；不改变 00:05:22 的处置，也不是根因证明 |
| 2026-11-07 00:52:08 UTC | PRD-48 处置最终审查与精确提交 CI | Codex `01a1b364-5f8d-7610-8171-fb73443eac97`；[CI run 42318444698](https://github.com/gitmono-dev/orion2/actions/runs/42318444698) | 最终完整差异 PASS，无实质 P0/P1/P2；签名提交 `4645fac352e8235835427a7aa61923b876b9c256` 与审查快照一致。该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success；PRD-48 据此改为 done / complete，M1 所列 31 张卡均已完成 | 该 CI 验证处置提交，不替代本次结案文件差异的独立审查及其精确提交 CI；不证明原单次失败的确切根因，再次出现须按新诊断另行处置。审查的两项 P3 已在结案修订中处理：阻断处置段写明重启前断开的是 worker 连接，并写明清理机制中由拒绝到达到重连上限一步来自旧客户端代码而非端到端复现 |
| 2026-11-07 01:26:38 UTC | PRD-48 结案提交精确 CI | 结案完整差异审查 Codex `01a1b382-d47d-7c83-94ff-629d838d900c`；[CI run 42321820468](https://github.com/gitmono-dev/orion2/actions/runs/42321820468) | 结案审查 PASS，无实质 P0/P1/P2；签名提交 `d563b6340b2b09f581b8003e4da373ac4c11d467` 与审查快照一致。该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-48 保持 done / complete。审查与 CI 均在结案提交之后，故补记于此；审查沙箱无网络，CI 事实由本机 `gh api` 核对 |
| 2026-11-07 02:01:03 UTC | PRD-93 兼容轮换命令设计与离线 fixture | Codex 设计审查 `01a1b372-ae46-7780-8bc9-87acb6f24b07`、`01a1b37a-74bb-7901-9b40-278ec16d3e5b`；`--legacy-rotation-fixtures` 对仅含两条候选命令的临时计划运行 3 次；26 个针对性变异 | 设计审查前两次分别因审查进程等待标准输入与输出长度上限而无结论，`01a1b372` 以 rc=1 结束亦无结论；`01a1b37a` FAIL，P2 指出失败结果与卡内承诺矛盾且反向回滚依赖新 root 完好，已改为反向模式不检查也不执行新 root，并定义各退出码的 pin 状态与处置；P3 所列环境注入、退出 2 与 5 的措辞、fixture canary 与 owner、单一操作者前提均已纳入。临时计划 3 次均为 `legacy rotation fixtures ok: 92`。26 个变异分别去除导入函数、shell 选项、Python 环境、variable FD、inode、cwd、祖先、status、detached 与新 root 内容检查，去除私有 TMPDIR、清理、角色 FD 或变量隔离、两处期限、回读比较或判定一致性，让判定命令接受 variable FD，或改变 CI 来源、wrapper 角色、写入失败与判定的退出码、非 SHA 值的输出及两条命令的守门文本；其中 25 个在具名场景失败，守门文本变异在提取阶段被两条命令守门文本相同的断言拒绝 | 设计审查时间早于上一行，结论并入本行。首批变异从本仓库工作目录并行启动，fixture 的 `libra init` 争用本仓库操作租约，其中 24 个结果作废；改在仓库外目录重跑后取得上述结果。临时计划与变异文件位于仓库外，不属计划证据 |
| 2026-11-07 02:22:04 UTC | PRD-93 回滚场景断言补强后的变异重跑 | 反向回滚场景补充有界 Libra 查询、登记值、标准输出、无诊断输出与未使用新 root 的断言后，在仓库外目录以 8 路并行重跑 02:01:03 行的 26 个变异 | 26 个变异均被拒绝，且与首个有效批次逐项相同：25 个在相同具名场景失败，守门文本变异在提取阶段被要求两条命令守门文本相同的断言拒绝；批次退出码 0，共 143 秒 | 变异计划只含两条命令，位于仓库外，不属计划证据；离线 fixture 不证明现场 root、token 或 Environment |
| 2026-11-07 02:41:55 UTC | PRD-93 检查点本地门禁与卡内命令核对 | RUN_ID `p93-gate-20261107t022612z`；02:26:12–02:39:20 UTC 在本仓库根目录对当前工作区串行执行 21 步：`bash -n`、ignore 同步、workflow 校验，`check-release-pins.sh` 五种 fixture 模式、`--command-contract` 与 `--legacy-rotation-fixtures`，`with-release-pins.sh` 与 `rotate-release-pin.sh` 离线 fixture，fmt、Clippy `-D warnings`、build、workspace test、黑盒 target、`run-blackbox.sh`、`run-integration.sh`、证据收集与检查；随后逐字节比对卡内两条命令与设计审查后的文本，并以 `libra cat-file -p` 比对旧 wrapper 模拟与 PRD-86 提交 | 21 步均退出 0。各 fixture 输出 offline 10、pin root path 8、pin root checkout 22、pin impersonation 8、registered root 13、generic root 22、command contract 38、legacy rotation 92（83 秒）、wrapper 的 fixed paths 与 candidate rejected、rotation 15。workspace 51 个测试二进制 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 个测试二进制 233 通过、0 失败、0 忽略，新增的 `legacy-rotation-fixtures` 步骤输出 92，隔离测试通过，`evidence ok`。卡内两条命令分别为 4862 与 4353 字节，与设计审查后的文本相同；旧 wrapper 模拟除第 2 行说明注释外与该提交 blob `d6130c9c910f77eb168749c02608ae17d70da097`（81 行）第 1–12 与 70–81 行相同，未模拟的第 13–69 行只定义离线 fixture 及其 `--offline-fixtures` 入口，轮换命令无参数调用 wrapper，不进入该入口 | 运行后无容器、卷、网络或监听端口残留，`target/tmp` 为空；本次运行的证据目录与三个新建的空测试目录已删除，原有 37 个空目录保留。本地门禁不替代本卡最终实现提交的精确 CI，亦未使用 token、Environment 或主机 |
| 2026-11-07 03:49:27 UTC | PRD-93 代码审查 P3 修正、变异与本地门禁 | 全量审查 `01a1b3e6-eb61-76b1-8a43-8b2a8cbb4463` 达到输出长度上限而无结论，改为代码与文档两次审查。代码审查 `01a1b3f2-93c6-7200-8f15-da374093112d` PASS，无 P0–P2，提出 4 项 P3；据此两条命令的清理函数在 `rm` 失败时仍返回 0，退出状态不再因清理失败变为 1；fixture 改以 fake `sleep` 把判定命令的等待记入工具轨迹而不实际等待，不再降低 settle 与 gap；反向回滚与一次反向判定保留正向环境，其 `PIN_TOOL_ROOT` 指向已改脏且组可写的新 root，fake Libra 另记录调用目录；fake `rm` 在实际删除私有临时目录后返回 1，以模拟删除失败。复审 `01a1b409-dc01-79b1-bb51-b77d74ca9312` PASS，无 P0–P2。随后在仓库外目录以 8 路并行运行 34 个变异，并以 RUN_ID `p93-gate-20261107t032838z` 于 03:28:38–03:41:27 UTC 在本仓库根目录对当前工作区串行执行与 02:41:55 行相同的 21 步 | `legacy rotation fixtures ok: 94`，其中轮换命令 76 例、只读判定命令 18 例；卡内两条命令现为 4867 与 4358 字节，与设计审查后的文本仅差清理函数对 `rm` 失败的处理。34 个变异均被拒绝：原 26 个的结果与 02:22:04 行逐项相同，新增 8 个中 3 个在判定等待轨迹、2 个在两个删除失败场景的退出码、3 个在反向回滚场景的断言失败；批次退出码 0，共 199 秒。21 步均退出 0。各 fixture 输出 offline 10、pin root path 8、pin root checkout 22、pin impersonation 8、registered root 13、generic root 22、command contract 38、legacy rotation 94（85 秒）、wrapper 的 fixed paths 与 candidate rejected、rotation 15。workspace 51 个测试二进制 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 个测试二进制 233 通过、0 失败、0 忽略，其 `legacy-rotation-fixtures` 步骤输出 94，隔离测试通过，`evidence ok` | 第 4 项 P3（写入前输出失败时退出 1 或 141）未改，因文档已规定其他非零状态按退出 3 处置。复审的 P3 指出 fake `rm` 不输出诊断，文档所称由 `rm` 报告删除失败未受测，已改为只陈述删除失败不改变退出状态。02:22:04 行原写“串行重跑”有误，该批次与 02:01:03 行的批次同为 8 路并行，已更正。复审在其沙箱内运行 fixture，因沙箱 `/` 的属主为 UID 65534 被上级目录属主检查拒绝，止于 `forward: exit 2`，属环境限制；其在 `/tmp` 留下的临时 HOME、差异文件与两个空目录已删除。门禁运行后无容器、卷、网络或监听端口残留，`target/tmp` 为空；本次运行的证据目录与三个新建的空测试目录已删除，原有 37 个空目录保留。离线 fixture 不证明现场 root、token 或 Environment，本地门禁不替代本卡最终实现提交的精确 CI；本检查点的文档审查与提交 CI 在后续提交记录 |
| 2026-11-07 04:33:31 UTC | PRD-93 检查点文档审查与提交精确 CI | 文档审查 Codex `01a1b423-0315-7d61-992e-010ed512f0ae` 与复审 `01a1b431-bc9d-7b63-870d-1bf92f6522d3`；[CI run 42337273905](https://github.com/gitmono-dev/orion2/actions/runs/42337273905) | 文档审查 PASS，无 P0–P2，提出 2 项 P3：现场前提把 variable token 列为两条命令共同的前提，而只读判定命令在设置 `ORION_RELEASE_VARIABLE_TOKEN_FD` 时拒绝；Migration and rollback 称写入前任何失败均退出 2，而 `set -e` 下工作目录已被删除或输出失败等意外错误会以其他非零状态结束。提交前已据此修改 `release.md` 的前提与本卡的现场前提、Migration and rollback 及 Security and privacy 文字，命令、fixture 与 helper 未改；改后 command contract 38、legacy rotation 94（84 秒），计划结构检查输出不变，完整差异的凭证扫描为 0。复审 PASS，无任何发现。签名提交 `7391d5fcc1d5ff495e1b64ef8b421f5273e34852` 的完整差异与复审所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-93 保持 blocked。`7391d5f` 是本卡当前的实现提交，其精确 CI 已如上成功；本行所在提交只补记证据，不是实现提交。轮换前若无新的实现提交，`7391d5f` 即 Verification 末项所称的本卡最终实现提交与目标 SHA，最终轮换只待当次授权与现场前提；若另有实现提交，以该提交的精确 CI 为准。两次审查在 03:49:27 行之后、提交之前，CI 在提交之后，故补记于此；两次审查各在 `/tmp` 留下两个空目录，均已删除。审查沙箱无网络，CI 事实由本机 `gh api` 核对 |
| 2026-11-07 05:00:57 UTC | PRD-93 检查点证据提交的审查与精确 CI | 证据差异审查 Codex `01a1b449-1950-7123-9423-50dc46a29fbd` 与复审 `01a1b44b-dd5f-73f3-a4ea-ebbccb71d39c`；[CI run 42339344783](https://github.com/gitmono-dev/orion2/actions/runs/42339344783) | 审查 PASS，无 P0–P2，提出 1 项 P3：04:33:31 行称最终轮换仍待本卡最终实现提交的精确 CI，同行却记录 `7391d5f` 的精确 CI 已成功，读者无法判断该条件是否已满足。提交前已在该行写明 `7391d5f` 是本卡当前的实现提交、该行所在提交只补记证据，若另有实现提交则以其精确 CI 为准。复审 PASS，无任何发现。签名提交 `8571722b41eb9f0eadb7eff88789a5b74a02db80` 的完整差异与复审所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | 两次审查在 04:33:31 行之后、提交之前，CI 在提交之后，故补记于此。审查沙箱无网络，CI 事实由本机 `gh api` 核对 |
| 2026-11-07 07:33:23 UTC | PRD-93 现场 root 准备、只读核验与离线预演 | 07:01:40 UTC 收到的准备完成答复与当时磁盘不符（`/opt/orion2-tools` 自 11-05 起未变更），未据此执行真实轮换；07:17:39 UTC 曾以下述仓库外 harness 对尚未完成准备的 root 离线预演两条命令，均被拒绝且标准输出为空。本机 Libra 二进制于 07:27:10 UTC 更新为 0.30.157，使用者于 07:27:35 UTC 告知已更新 Libra，07:28:04 UTC 告知已运行仓库外 root 准备脚本（SHA-256 前缀 `5fc7765c06cb1257`）：把原 `/opt/orion2-tools/pin-prd93` 改名为 `pin-prd93.old-68ffd457` 保留，换入 genedna 预先克隆、干净 detached 于 `7391d5f` 的检出并 `chown -R root:root`，以 root 打开两个 root，再为 `pin` 与 `pin-prd93` 递归加 `u:genedna:rX` ACL。`/opt/orion2-tools` 于 07:27:53 UTC 变更，只读监视于 07:28:43 UTC 观察到两个 root 均出现 genedna ACL 条目，07:30:30–07:30:33 UTC 只读核验确认其为 `r-x` 且全部条目可读。07:30:59–07:33:23 UTC 以仓库外 harness 从 `7391d5f` 的本卡原文提取两条命令，在 `env -i` 下对真实 root 预演，`gh` 为离线替身，记录调用、对 CI 查询返回固定的成功结果并在本地保存 pin 值，token 为假文件 | 核验：`/`、`/opt`、`/opt/orion2-tools` 与两个 root 均为 root 所有且组与其他用户不可写，两个 root 内无非 root、组或其他用户可写的条目，亦无符号链接；两个 root 均 clean、detached，HEAD 分别为 `a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 与 `7391d5fcc1d5ff495e1b64ef8b421f5273e34852`；旧 root 五个、新 root 六个将执行工具的磁盘 SHA-256 与提交 blob 相同；read 与 variable token 为 genedna 所有、inode 不同的 0600 文件。提取的两条命令 SHA-256 与审查文本相同。第二次预演中轮换命令退出 0，输出写入尝试与 `release pin rotation complete:` 各加目标 SHA，替身依次记录 CI 查询、源值读取、一次写入、回读与新 wrapper 的读取；只读判定命令退出 0，等待 120 秒后每隔 10 秒读取三次，再经新 wrapper 验证 | 取得当次授权且使用者完成 root 准备后，PRD-93 阻断解除，实际进入 in-progress，Acceptance 仍为空，待现场轮换；计划与状态文件当时未登记该状态，由本次收口提交补记。两次预演均未访问 GitHub，亦未使用真实 token。准备脚本由 root 以升级后的 Libra 打开两个 root，07:27:53 UTC 写入了 PRD-86 root `.libra` 下的 `libra.db` 与对象索引修复锁文件以及新 root 的同一锁文件，均为 Libra 元数据，检出与工具内容未变；脚本注释称以当前 Libra 打开 PRD-86 root 会更新其元数据 schema，而非 root 用户无法在只读仓库中完成该更新，此为编写脚本时的设计理由，未在这两个 root 上实际观察到。此后 genedna 的只读查询成功，stderr 的对象索引修复提示不影响结果。准备脚本、克隆、harness 及只读核验的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 07:38:22 UTC | PRD-93 最终 pin 轮换与回读 | 取得使用者对一次正向轮换（`a49bc485b0e6bc162cc7d9f35b3107eb4700540f` 到 `7391d5fcc1d5ff495e1b64ef8b421f5273e34852`）的当次授权。07:37:03–07:37:10 UTC 先将离线替身保存的 pin 值复位为源值并清空其调用记录，再只读确认 `/usr/bin` 无 `gh`、本机 shell 无代理或证书环境变量且无其他轮换进程，并以本机 `gh` 登录确认目标 SHA 唯一 `orion2 CI` main push run 42337273905 成功、Environment 当前值仍为源值。07:37:35 UTC 由 harness 从 `7391d5f` 的本卡原文提取 Verification 末项命令（SHA-256 与审查文本相同），以 `env -i` 只传入该项所列变量，`PATH` 依次为 `/usr/bin`、Libra 与 gh 2.103.3 的安装目录，两个 token 文件只以 FD 3、4 打开，工作目录为仓库外私有空目录，外层上限 1800 秒 | 07:37:43 UTC 退出 0，标准输出为 `release pin write attempted:` 与 `release pin rotation complete:` 各加目标 SHA，标准错误为空。07:38:18 UTC 以本机 `gh` 登录只读回读 `ORION_PIN_TOOL_SHA=7391d5fcc1d5ff495e1b64ef8b421f5273e34852`，`updated_at` 为 07:37:40Z，`ORION_GH_AS_SHA` 与 `ORION_CI_GREEN_SHA` 未变，`/tmp` 下亦无该命令遗留的私有临时目录；07:38:22 UTC 只读复核两个 root 仍 clean、detached 且 HEAD 不变，十一个工具的磁盘 SHA-256 与 blob 相同，无非 root、组或其他用户可写的条目 | 成功输出表示 read 角色回读等于目标值且目标 root 的 wrapper 验证通过，故未运行只读判定命令。token 文件只以描述符传给命令，内容未被输出或记录；harness 以单次标记防止重复执行；各项只读核验的命令与原始输出位于仓库外，不属计划证据。PRD-93 据此由 in-progress（本次收口提交补记）改为 done / complete；后续写 Environment 的步骤仍须各自的当次授权 |
| 2026-11-07 09:39:20 UTC | PRD-72 实现前设计审视 | 3 个独立视角（安全、契约、fixture）的工作流代理审视仓库外的实现前设计稿，对照仓库中的 gh-as.sh，并在私有临时目录做离线实验；结论共 39 项 | P0 1、P1 6、P2 13、P3 19。P0：标题中的 LF 与 tab 可在 20 条记录中拼出一行完全匹配的伪造行，逐行检查 9 个字段挡不住。P1：可能返回更早已完成的同标题 run；设计稿称决不选择其他 run 不成立；checker 在 checkout 的 `target/tmp` 下写入，root 所有的 checkout 中无法运行；已钉选的 gh-as.sh 不接受 PRD-12 的派发与下载；伪造的 9 字段行没有用例 | 处置：清单须恰为 20 行、每行 9 个字段且 run ID 不重复，并增加伪造行、复用 ID 与标题含 tab 的用例，残余限制写入 release.md；唯一匹配已完成时拒绝（`completed`），文档要求只派发一次，并由 PRD-76 的 `--completed-success` 要求相同 ID；增加 `shell`、`role`、`tmp` 检查，gh-as 配置目录置于私有目录；名为 `main` 的 tag 与 gh-as.sh 的不兼容写为 PRD-12 的前提；checker 直接执行 resolver，`bash -n` 逐个文件运行，静态检查带自测；fixture 改在 `TMPDIR` 下的私有目录运行，另以只读副本验证，替身拒绝未预期的调用，并逐字节比对调用轨迹，增加悬置、忽略 TERM、信号与等待失败的用例。P3 中逐用例独立 fixture root 的建议未采纳（只读副本与变异副本已覆盖），`--image` 聚合属于 PRD-76 与 PRD-101 |
| 2026-11-07 09:43:06 UTC | PRD-93 收口提交的审查与精确 CI | 收口差异审查 Codex `01a1b4fc-4a04-77e2-931a-b3db2e9a6eba`、`01a1b51b-7417-77f1-9409-125057921231`、`01a1b525-fa3e-7f71-950e-9364eac7a484`、`01a1b52f-46ee-79a3-9786-92adc8ffacb8`、`01a1b537-2059-7d80-8322-3aaff7b36e41`、`01a1b546-2d6b-7c40-b0b0-9fefc993c494`；[CI run 42359262842](https://github.com/gitmono-dev/orion2/actions/runs/42359262842) | 前两轮 FAIL，第三至第五轮 PASS 并分别提出 2、1、1 项 P3，第六轮 PASS 且无任何发现。首轮 P1：07:37:10 预检、07:38:18 回读与 07:38:22 复核在保留文件中无对应记录，只有其后 07:48–07:49 的快照；这些检查确在会话中执行，复审改以会话记录的逐字摘录核对，相关行改写为实际时间窗并注明原始输出位于仓库外。首轮三项 P2：卡内证据行把目录变更时间写成观察到准备完成的时间、把 Libra 更新归于使用者而无证据、未写明 root 内核验事实的出处；次轮一项 P2：把 Libra 打开旧元数据时迁移、只读时失败写成事实。均已按证据改写，各轮 P3 亦已修订。签名提交 `6f3dbf9b89642e4e4bde3d7fc848c926b4b126d7` 的完整差异与第六轮所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-93 保持 done / complete。审查在 07:38:22 行之后、提交之前，CI 在提交之后，故补记于此；审查沙箱无网络，CI 事实由本机 `gh` 只读查询核对：仓库外的 watcher 于 09:43:06 UTC 判定通过，其通过条件即该 SHA 的 run 唯一且结论为 success、唯一 job 名为 `pt01` 且 21 个步骤均成功 |
| 2026-11-07 09:47:23 UTC | PRD-72 现场 run 清单形状 | 以本机 `gh` 登录只读执行 `gh run list -R gitmono-dev/orion2`（09:47:14 UTC）与 `gh run list -R gitmono-dev/orion2 -L 1000 --json displayTitle,event,workflowName,databaseId,status`（09:47:23 UTC） | 默认输出 20 行、2591 字节，每行 9 个 tab 分隔字段：状态、结论、标题、workflow、分支、事件、run ID、耗时、创建时间。第二次查询返回 208 个 run，少于上限 1000，即当时全部 run：均为 `orion2 CI` 的 push，207 个 completed、1 个 queued，尚无镜像发布 run；最长标题 70 个字符（70 字节），均不含 CR、LF 或 tab | fixture 填充行的首行取自默认输出的首行原文，其余填充行为同一形状的合成行。未使用 token 文件或 Environment；原始输出位于仓库外，不属计划证据 |
| 2026-11-07 10:24:44 UTC | PRD-72 离线 fixture 运行与修正 | `scripts/deploy/check-release-resolvers.sh --image-selection` 在本仓库工作区运行 4 次：10:11:02–10:11:20、10:13:00–10:13:28、10:19:12–10:19:41、10:24:14–10:24:44 UTC | 前两次退出 1：第 1 次在 `TMPDIR` 不存在的用例中，`realpath` 的诊断进入标准错误；第 2 次在不响应 TERM 的调用被杀死时，bash 的 Killed 作业通知进入标准错误。第 3 次输出 144 例通过，第 4 次 146 例通过 | 修正：resolver 丢弃全部辅助命令的诊断，不在命令替换中的调用置于重定向的命令组，一并丢弃 shell 对被信号终止的子进程的报告。第 2 次后增加等待失败与向整个进程组发送 TERM 的用例；第 3 次后增加调用期间收到 HUP 与 20 位 run ID 的用例，并由 checker 以 `env -i --default-signal` 为 resolver 恢复默认信号处置 |
| 2026-11-07 11:06:37 UTC | PRD-72 变异检查与 INT 用例 | 仓库外的变异脚本每次对 resolver 做一处文本替换，以 8 路并行对每个变异运行 checker：首批 52 个（10:32:21–10:34:00 UTC），第二批 53 个及两次未变异对照（11:04:48–11:06:37 UTC）；其间以 RUN_ID `p72-gate-20261107t104057z` 于 10:40:57–10:55:55 UTC 执行一次完整本地门禁 | 首批 52 个均被拒绝，但 no-duplicate-other-check 的替换文本造成语法错误，不算有效；修正后第二批 53 个均被拒绝且各在具名用例失败，两次对照均输出 147 例通过，批次退出码 0。首次完整门禁 23 步均退出 0，当时 image selection 为 146 例 | 首批之后确认：resolver 若无 INT trap，在 gh-as 调用期间收到 INT 后会于调用正常结束时继续运行，最终退出 0，此前把去掉 INT trap 判为等价变异有误。据此 checker 改以 `env -i --default-signal=HUP,INT,TERM` 运行 resolver，并增加调用期间收到 INT 的用例；第二批新增的 no-int-trap 在该用例以退出 0（应为 130）失败。首次门禁因此由其后的门禁取代。判为等价而未列入的变异：去掉 bash 对 run ID 的复核（awk 已先拒绝）、去掉 awk 的 `NF != 9 { next }`（END 中先报告 `bad`）、读描述符检查的 `-f` 改为 `-e`（`stat` 已要求 regular file）、去掉私有目录的 700 检查（`mktemp -d` 已建立 700 目录）；原 PATH 检查中与 `*:[!/]*` 重复的 `*::*` 子句已删除。第二批中两个标准错误变异的失败行未显示用例名，其具名用例见 11:35:24 行 |
| 2026-11-07 11:23:59 UTC | PRD-72 第二次完整本地门禁 | RUN_ID `p72-gate-20261107t110901z`；11:09:01–11:23:59 UTC 在本仓库根目录对当前工作区串行执行 23 步：resolver、checker、gh-as.sh、check-release-pins.sh 与 run-integration.sh 逐个 `bash -n`，Verification 第 2 项原文命令，`--image-selection` 及其只读副本运行，`check-ci-green.sh --self-test`，ignore 同步，workflow 校验，`check-release-pins.sh` 的 `--offline-fixtures`、`--command-contract` 与 `--legacy-rotation-fixtures`，fmt、Clippy `-D warnings`、build、workspace test、黑盒 target、`run-blackbox.sh`、`run-integration.sh`、证据收集与检查 | 23 步均退出 0。image selection 147 例（31 秒）；只读副本 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（89 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，其中 pin root path 8、pin root checkout 22、pin impersonation 8、rotation 15、command contract 38、legacy rotation 94、registered root 13、generic root 22、session capacity 回归 1、with-run 生命周期 success 2、failure 1、cleanup 3，隔离测试通过；证据检查输出 `evidence ok`。证据目录中的 `case_counts.json` 与运行后的遗留检查见 11:35:24 行 | 本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。后续卡须注意：PRD-12 派发前，gh-as.sh 须接受 gh 2.103.3 与 PRD-12 命令使用的 `workflow run`，并与 PRD-12 的 `run download` 参数一致；PRD-12 的命令在同一 shell 中使用 read 与 dispatch 两个角色，两个描述符变量同时存在，而 gh-as.sh 拒绝这种调用；主机尚无 dispatch token 文件；修改 gh-as.sh 后须经授权轮换 pin。PRD-12 的 validator 须断言名为 `orion2 image release` 的 workflow 唯一、run 名称格式及唯一输入 `candidate_sha`；派发前仓库须有禁止 `refs/tags/main` 的 tag ruleset 与只允许 `main` 分支的 `production` 部署策略；PRD-76 的 `--completed-success` 须同样检查唯一性，PRD-12 已要求其结果与 `--wait-created` 的 run ID 相同；`--image` 聚合属于 PRD-76 与 PRD-101；gh-as.sh 的 `check_api` 不拒绝重复的同名参数。PRD-73、75、79、81、82、85、88、89、90、94、95、96、97、101、102 的 Verification 以一条 `bash -n` 命令列出多个文件，而 bash 只解析第一个，实施时须逐个文件解析；已勾选卡的同类措辞属历史记录，未改动 |
| 2026-11-07 11:35:24 UTC | PRD-72 门禁后核对与变异补查 | 11:31:22–11:32:08 UTC 在会话中读取上一行门禁的证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录；11:34:56–11:35:24 UTC 以仓库外的变异脚本详细模式重跑第二批中失败行未显示用例名的两个标准错误变异 | `case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空。两个变异均被拒绝，分别在 env-get-fails 与 list-ignores-term 失败，批次退出码 0 | 两项均在第二次门禁之后进行，未修改受版本控制的文件；会话中的原始输出与变异日志位于仓库外，不属计划证据 |
| 2026-11-07 13:12:17 UTC | PRD-72 特权模式修正与变异复查 | 实现差异的代码审查（审查 ID 于本卡收口提交登记）发现 resolver 以 `$(declare -F)` 检查导入函数可被绕过：环境中名为 `declare` 的导出函数会取代该内建命令，名为 `umask` 的导出函数在检查之前即已运行。据此在本机 bash 5.3.20 离线实验后修改 resolver 与 checker；随后在本仓库工作区运行 checker（13:02:22–13:02:53 UTC），以仓库外的变异脚本 8 路并行运行第三批（13:03:31–13:05:25 UTC，其间于 13:04:52 UTC 另做一项离线实验）与第四批（13:06:32–13:08:29 UTC）各 58 个变异及两次未变异对照，并以详细模式重跑两个标准错误变异（13:11:50–13:12:17 UTC） | 修改前的实验：以 `bash -p` 启动时不导入环境中的函数，也不套用继承的 `SHELLOPTS` 与 `BASH_ENV`，但继承的 `SHELLOPTS` 仍为导出变量，`BASH_ENV` 仍有值而不被读取，`BASH_FUNC_*` 环境字符串仍传给子进程，非特权的子 bash（如 gh-as.sh）会导入；以 `bash <文件>` 启动时，函数在第一行之前已导入，继承的选项亦已生效。当时所用的 `BASHOPTS=checkwinsize` 本为默认开启，不能说明 `BASHOPTS` 是否被套用；修改后 13:04:52 UTC 的实验以 `BASHOPTS=nullglob` 与含 `noglob` 的 `SHELLOPTS` 补证：以解释器行启动时两者均未生效，以 `bash <文件>` 启动时两者均生效。checker 输出 153 例通过，当时 tmpdir-unset 用例另比较运行前后 `/tmp` 的条目。第三批 58 个变异均被拒绝，但两次对照均在 tmpdir-unset 失败，原因为 `/tmp` 中有其他进程（可能包括并行运行的 checker）新增的条目，日志未列出条目名；8 个 checker 并行运行时该比较因此不可靠，已撤回。第四批 58 个均被拒绝，两次对照均输出 153 例通过，批次退出码 0；除两个标准错误变异的失败行未显示用例名外，各在具名用例或解释器行静态检查失败（shebang-without-p 在后者失败），详细模式重跑中 no-stderr-discard 在 env-get-fails、child-only-stderr-discard 在 list-ignores-term 失败 | 修改：解释器行改为 `#!/usr/bin/env -S bash -p`；第一条命令检查 `$-` 含 `p`；改以读取 `/proc/$$/environ` 拒绝任何 `BASH_FUNC_*` 条目；删除 `declare -F` 检查，因特权模式下它不会触发且可被绕过。checker 增加解释器行的静态检查、以 `bash <resolver>` 启动的 `@bash` 方式与 not-privileged 用例、4 个 shell 用例（导出的 `declare` 与 `umask` 函数、含 xtrace 与含 verbose 的 `SHELLOPTS`）、会输出的启动文件、以缩短的 head 或 candidate 构成的近似标题及 shortened-heads-in-titles 用例。变异脚本新增 shebang-without-p、no-privileged-check、privileged-check-after-umask、no-function-scan、function-scan-timeout-only 与 title-is-prefix，删除 no-function-guard。审查的 P3 处置：描述符措辞已改；20 个 run 的窗口已有文档，不改；09:43:06 行补写 run 结论条件；release.md 中 verbose 一句的措辞因该段改写而不再适用；读描述符属主的检查无用例，原因写入本卡 Current evidence；tmpdir-unset 不比较 `/tmp`，因并行运行时不可靠，且替身记录的私有目录已覆盖 resolver 与 gh-as 的目录。另一项开放问题：gh-as.sh 不拒绝 gh 会采用的代理与证书环境变量（`HTTPS_PROXY`、`SSL_CERT_FILE` 一类），属后续修改 gh-as.sh 的卡。原始日志位于仓库外 |
| 2026-11-07 13:38:44 UTC | PRD-72 第三次完整本地门禁与非特权启动的说明 | RUN_ID `p72-gate-20261107t131314z`；13:13:14–13:28:12 UTC 在本仓库根目录对当前工作区串行执行与 11:23:59 行相同的 23 步，13:34:14–13:34:43 UTC 在会话中读取其证据目录并检查遗留。门禁期间（13:21:28 UTC）另以本机 bash 5.3.20 离线实验：以 `bash -c` 启动且环境含名为 `exit` 与 `printf` 的导出函数时，两者取代同名内建命令，`exit 3` 之后的命令照常执行；以 `bash -p -c` 启动时 `exit 3` 正常退出。据此修改 resolver 头部注释与 release.md 后，以仓库外的变异脚本 8 路并行运行第五批（13:36:47–13:38:44 UTC） | 23 步均退出 0，除 image selection 及其只读副本为 153 例外，各步计数与 11:23:59 行相同；`case_counts.json` 33 组共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空；该证据目录与三个空测试目录已删除。第五批 58 个变异均被拒绝，失败行除临时目录名外与第四批相同（child-only-stderr-discard 一行的截断位置不同），两次对照均输出 153 例通过，批次退出码 0 | 修改只涉及说明，resolver 的命令未变：头部注释与 release.md 第 1 项写明未处于特权模式时此拒绝只是报告而非防护，导入的函数可取代任何内建命令，包括拒绝所用的 `printf` 与 `exit`；release.md 另写明解释器行经调用者的 `PATH` 查找 bash，早于脚本的 `PATH` 检查，故调用者的 `PATH` 只能列出可信的绝对目录，并写明函数检查读取 `/proc`，缺少 `/proc` 时一律以 `shell` 拒绝。本门禁因此由下一行的门禁取代 |
| 2026-11-07 13:55:31 UTC | PRD-72 第四次完整本地门禁与门禁后核对 | RUN_ID `p72-gate-20261107t133935z`；13:39:35–13:54:33 UTC 在本仓库根目录对当前工作区串行执行与 11:23:59 行相同的 23 步；13:54:39–13:55:31 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 23 步均退出 0。image selection 153 例（32 秒）；只读副本 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（89 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 11:23:59 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 11:23:59 行与上一行的门禁，本身又由其后的门禁取代；11:23:59 行所列后续卡注意事项仍然适用。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 14:30:56 UTC | PRD-72 第五轮审查的处置与环境变量的补充拒绝 | 实现差异第五轮的三项审查（审查 ID 于本卡收口提交登记）：resolver 与 release.md 的审查 FAIL，checker 的审查与计划文本的审查 PASS，分别提出 2 项与 4 项 P3。据此于 14:09:21–14:12:11 与 14:22:18–14:22:20 UTC 在本机 bash 5.3.20 离线实验，14:25:14–14:26:01 UTC 修改 resolver、release.md 与 checker；随后在本仓库工作区运行 checker（14:26:10–14:26:41 UTC），以仓库外的变异脚本 8 路并行运行第六批 64 个变异及两次未变异对照（14:27:19–14:29:31 UTC，其间于 14:29:28 UTC 另做一项离线实验），以详细模式重跑失败行未显示用例名的三个变异（14:30:08–14:30:34 UTC），14:30:56 UTC 再于 release.md 第 1 项补写一句 | 审查发现：P2，继承的 `FUNCNEST` 不在 `shell` 检查之内，`FUNCNEST=1` 时 EXIT trap 调用的 `cleanup` 在第 2 层即中止，私有目录未删除，标准错误多出一行；P3，`TMOUT`、`EXECIGNORE` 与 `BASH_COMPAT` 亦未检查。checker 审查的 P3：含 xtrace 与含 verbose 的 `SHELLOPTS` 用例与普通 `SHELLOPTS` 用例止于同一检查，没有用例直接说明特权模式阻止继承的 xtrace；以截短为 39 字符的 candidate 加完整 head 构成的近似标题没有用例。计划文本审查的 P3：13:12:17 行把 tmpdir-unset 的原因写成事实；该行与本卡 Current evidence 的变异一行称各变异均在具名用例失败，而 shebang-without-p 在解释器行静态检查失败；该行以默认开启的 `BASHOPTS=checkwinsize` 说明 `BASHOPTS` 未被套用，补证实验在修改之后；变异一行称描述符属主的用例非 root 无法离线构造，而替身 stat 亦可构造。修改前的实验：特权模式下 bash 仍自环境取用 `FUNCNEST`（`FUNCNEST=1` 时第 2 层函数调用报 maximum function nesting level exceeded）、`BASH_COMPAT` 与 `BASH_SOURCE`，`POSIXLY_CORRECT` 打开 posix 模式；环境中的 `BASH_SOURCE` 在特权与非特权的 bash 及特权 bash 启动的非特权子 bash 中均取代 `${BASH_SOURCE[0]}`；`BASH_ARGV0` 不改变 `$0`，`IFS` 不被导入；`TMOUT=0.001` 未截断 120 kB 环境的读取；`EXECIGNORE` 设为三种模式均未使 `command -v dirname` 失败，效果未能确认；`BASH_COMPAT=99` 或 `abc` 时 bash 在执行任何命令之前输出 out of range 警告，`BASH_COMPAT=50` 无输出；环境中的 `FUNCNAME`、`UID`、`EUID` 与 `PIPESTATUS` 亦取代 bash 自身的值，`PPID` 与 `BASH` 不会，resolver 与 gh-as.sh 均不读取前四者，用户 ID 以 `id -u` 取得。修改后 14:29:28 UTC 的实验：环境含 `BASH_SOURCE` 时，以解释器行启动的 bash 与其启动的非特权子 bash 均取得该值。checker 输出 159 例通过。第六批 64 个变异均被拒绝，两次对照均输出 159 例通过，批次退出码 0；原有 58 个变异的失败行除临时目录名及 no-function-scan 改名为 no-environment-scan 外与第五批相同；新增六个变异中，五个各在对应变量的 shell 用例失败，no-funcnest-guard 的失败行为 `cleanup` 的嵌套层数报错；详细模式重跑中 no-stderr-discard 在 env-get-fails、child-only-stderr-discard 在 list-ignores-term、no-funcnest-guard 在 `FUNCNEST=1` 的 shell 用例失败 | 修改：resolver 的拒绝名单加入 `FUNCNEST`、`TMOUT`、`EXECIGNORE`、`BASH_COMPAT` 与 `POSIXLY_CORRECT`（`shell`），位于任何 `read`、外部命令及 `fail` 以外的函数之前；环境扫描改名为 `environment_ok` 并一并拒绝 `BASH_SOURCE=` 条目，位于计算脚本目录之前；注释写明特权模式下 bash 仍取用这些变量，以及 resolver 与 gh-as.sh 均经 `BASH_SOURCE` 寻找辅助程序。release.md 第 1 项列出新变量及其作用、`BASH_COMPAT` 超出范围时 bash 先输出的警告，以及这些检查只拦截调用者环境中遗留的状态而非沙箱（`LD_*` 在第一行之前已作用于 env 与 bash，即 14:30:56 补写的一句），一行原因的承诺改为指明 bash 自身可能先输出的两种情形，fixture 数改为 159。checker 增加 `FUNCNEST=1`、`TMOUT=1`、指向替身 timeout 的 `EXECIGNORE`、`BASH_COMPAT=50`、`POSIXLY_CORRECT=1` 与指向替身目录中文件的 `BASH_SOURCE` 六个 shell 用例，注释写明 xtrace 与 verbose 用例与普通 `SHELLOPTS` 用例止于同一检查，防止继承 xtrace 的是特权模式本身，由解释器行的静态检查守护，并在两份近似标题清单中加入 ID 14。变异脚本新增 no-bash-source-scan、no-funcnest-guard、no-tmout-guard、no-execignore-guard、no-bash-compat-guard 与 no-posix-guard，no-function-scan 改名为 no-environment-scan，function-scan-timeout-only 随新条件调整。各项 P3 均已处置：checker 的两项如上；计划文本的四项改入 13:12:17 行与本卡 Current evidence。开放问题属后续修改 gh-as.sh 的卡：gh-as.sh 本身不拒绝 `FUNCNEST`、`BASH_SOURCE` 及 gh 采用的代理与证书变量，且以不带 `-I` 的 python3 运行 pread-token.py，用户 site 目录随 `HOME` 而定；经 resolver 调用时前两者已被拒绝。原始日志位于仓库外 |
| 2026-11-07 14:48:09 UTC | PRD-72 第五次完整本地门禁与门禁后核对 | RUN_ID `p72-gate-20261107t143125z`；14:31:25–14:46:33 UTC 在本仓库根目录对当前工作区串行执行与 11:23:59 行相同的 23 步；14:46:52–14:48:09 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 23 步均退出 0。image selection 159 例（32 秒）；只读副本 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（88 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 11:23:59 行及 13:55:31 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 11:23:59、13:38:44 与 13:55:31 三行的门禁，本身又由其后的门禁取代；11:23:59 行所列后续卡注意事项仍然适用。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 15:21:57 UTC | PRD-72 第六轮审查的处置与不受 locale 影响的检查 | 实现差异第六轮的三项审查（审查 ID 于本卡收口提交登记）均为 PASS：resolver 与 release.md 的审查提出 1 项 P3，checker 的审查与计划文本的审查各提出 2 项 P3。据此于 15:00:38–15:00:39、15:08:12–15:08:44、15:10:23–15:10:25 与 15:14:43–15:14:45 UTC 在本机 bash 5.3.20 离线实验，15:11:14–15:11:16 UTC 只读检索 gh-as.sh、pread-token.py 与 checker 中随 locale 变化的代码；15:15:50–15:16:49 UTC 修改 resolver 与 checker，随后在本仓库工作区运行 checker（15:16:58–15:17:31 UTC）；15:17:40–15:18:05 UTC 修改变异脚本并确认每个替换文本在 resolver 中恰好出现一次，再以仓库外的变异脚本 8 路并行运行第七批 68 个变异及两次未变异对照（15:18:16–15:20:38 UTC），其间于 15:18:49–15:19:07 UTC 修改 release.md 并检查行宽（变异脚本只复制四个脚本，不读取 release.md）；最后以详细模式重跑四个变异（15:21:28–15:21:57 UTC） | 审查发现：resolver 与 release.md 审查的 P3，resolver 的正则随调用者的 locale 变化，`en_US.UTF-8` 下 `[0-9a-f]` 与 `[1-9]` 一类范围也匹配其他字符；`ORION_RELEASE_READ_TOKEN_FD=½`（U+00BD）使算术比较先多输出一行语法错误，再以 `role` 拒绝；以 é（U+00E9）开头的 40 字符 candidate 通过 `usage`，到一次已认证的 `variable get` 调用之后才以 `candidate` 拒绝，违背用法错误先于任何 GitHub 调用拒绝的顺序，但不会选错 run，也不暴露 token；没有用例设定非 C 的 locale。checker 审查的 P3：`BASH_SOURCE` 用例的注释称其值指向已存在的目录，实为已存在的替身目录中一个不存在的文件；`EXECIGNORE` 用例读来像在证明替身 timeout 被跳过，实际上继承的 `EXECIGNORE` 不改变 PATH 搜索，该用例只说明此变量被拒绝。计划文本审查的 P3：本卡 E2 称特权模式下 bash 仍自环境取用 `EXECIGNORE`，resolver 注释与 release.md 更称它设定 PATH 搜索跳过的命令，而继承的 `EXECIGNORE` 在 shell 重新赋值之前不生效；14:30:56 行把 release.md 补写一句的时间记为 14:30:53，该文件的修改时间为 14:30:56（会话记录中该次编辑 14:30:53 发出、14:30:56 完成）。修改前的实验：`en_US.UTF-8` 下 bash 的 `^[0-9a-f]$` 匹配 é、½、٣（U+0663）与 ４（U+FF14），`^[1-9][0-9]{0,8}$` 匹配后三者，逐一列出字符的写法与 glob 的 `[0-9]` 均不匹配；C、POSIX、C.UTF-8 与 C.utf8 不放宽范围（本机 `locale -a` 只列出 C、C.utf8、en_US.utf8 与 POSIX）；脚本内赋值的 `LC_ALL=C` 即可纠正 bash 自身的匹配，但只有调用者已导出 `LC_ALL` 时才传给子进程；`LANG=en_US.UTF-8 LANGUAGE=de` 时 `stat -Lc %F` 以德文输出文件类型，`LANG` 为 C 或 C.UTF-8 时即使设 `LANGUAGE=de` 仍输出英文，未生成的 de_DE.UTF-8 亦然，加 `LC_ALL=C` 前缀即恢复英文；PATH 检查的 glob `*:[!/]*` 在 C、`en_US.UTF-8` 与 C.UTF-8 下均拒绝以无效字节开头的元素；继承的 `EXECIGNORE` 存在但不生效（`command -v dirname` 退出 0），`EXECIGNORE="$EXECIGNORE"` 之后生效（退出 1），特权与非特权 bash 相同；`TMOUT=1` 使 `read` 返回 142；gh-as.sh 以 `stat` 读取文件类型并与英文的 regular file 比较，其正则使用范围写法，并以 `[[:print:]]` 检查 token；awk 为 gawk 5.4.1，按码位解释范围，`en_US.UTF-8` 下 ٣ 也不匹配 `[1-9]`；pread-token.py 以字节写出 token，其 `--fd` 由 argparse 以 int 解析，接受非 ASCII 数字。checker 输出 163 例通过。第七批 68 个变异均被拒绝，两次对照均输出 163 例通过，批次退出码 0；与第六批共有的 64 个变异的失败行除临时目录名及 child-only-stderr-discard 的截断位置外相同；sha-pattern-ranges 在 locale-candidate 以 `candidate` 拒绝而失败，no-stat-locale 与 no-gh-as-locale 在 locale-messages 分别以 `role` 与 `variable` 退出 2 而失败，fd-leading-zero 在 `ORION_RELEASE_DISPATCH_TOKEN_FD=011` 的 role 用例以 `empty` 失败；详细模式重跑中 fd-pattern-ranges 在 locale-read-descriptor（第 81 行算术语法错误后以 `role` 拒绝）、no-stderr-discard 在 env-get-fails、child-only-stderr-discard 在 list-ignores-term、no-funcnest-guard 在 `FUNCNEST=1` 的 shell 用例失败 | 修改：resolver 的 `SHA_PATTERN`、`FD_PATTERN` 与 `RUN_ID_PATTERN` 逐一列出字符而不用范围；描述符检查中读取文件类型的 `stat` 与经 timeout 调用 gh-as.sh 的命令均加 `LC_ALL=C` 前缀，注释写明原因；`EXECIGNORE` 的注释改为继承时不生效、经 shell 重新赋值才生效，仍予拒绝。选择逐一列出字符而不只在脚本中设定 `LC_ALL`：前者在任何 locale 下都成立，后者不导出时不传给子进程。release.md 第 1 项相应改写 `EXECIGNORE` 一句，第 7 项之后新增一段说明调用者的 locale 不改变任何检查，fixture 一段改为 163 例并说明 4 个 locale 用例及其前提。checker 在开头导出 `LC_ALL=C`，在 locale 用例之前探测本机 `en_US.UTF-8` 确会放宽方括号范围、`LANGUAGE=de` 确使 `stat` 不以英文输出文件类型，否则失败；新增 locale-read-descriptor、locale-other-descriptor、locale-candidate 与 locale-messages 四个用例；按 checker 审查的两项 P3 改写 `BASH_SOURCE` 与 `EXECIGNORE` 用例的注释。变异脚本新增 sha-pattern-ranges、fd-pattern-ranges、no-stat-locale 与 no-gh-as-locale，fd-leading-zero 与 no-stderr-discard 随新文本调整。判定为等价而未列入的变异：`RUN_ID_PATTERN` 改回范围写法（awk 在 C locale 下已先拒绝非 ASCII 的 run ID），以及移除 awk 的 `LC_ALL=C` 前缀（本机 gawk 5.4.1 按码位解释范围，fixture 无从区分）。计划文本的两项 P3 改入本卡 E2 与 14:30:56 行；本卡 E6 与 Verification 第 2 项原称两个新脚本均不含 export 语句，因 checker 新增的 `export LC_ALL=C` 一并改正。各项 P3 均已处置。开放问题：直接调用 gh-as.sh 时，其正则、`[[:print:]]` 与 `stat` 文件类型的比较仍随调用者的 locale 变化，pread-token.py 的 `--fd` 接受非 ASCII 数字，属后续修改 gh-as.sh 的卡；经 resolver 调用时 gh-as.sh 以 `LC_ALL=C` 运行。日后把 checker 接入 CI 的卡须提供 `en_US.UTF-8` locale 与 coreutils 的德文消息，否则 checker 在 locale 用例之前失败。原始日志位于仓库外 |
| 2026-11-07 15:41:58 UTC | PRD-72 第六次完整本地门禁、门禁后核对与 release.md 措辞修正 | RUN_ID `p72-gate-20261107t152306z`；15:23:06–15:38:06 UTC 在本仓库根目录对当前工作区串行执行与 11:23:59 行相同的 23 步；15:38:19–15:39:12 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录；15:41:43–15:41:58 UTC 再改 release.md 两句措辞并检查行宽 | 23 步均退出 0。image selection 163 例（32 秒）；只读副本 `ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（89 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 11:23:59、13:55:31 及 14:48:09 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空。门禁之后 release.md 改为：只有读取描述符文件类型的 `stat` 调用以 `LC_ALL=C` 运行，其余 `stat` 只输出数字；checker 的前提写为 `LANGUAGE=de` 使 `stat` 以英文以外的语言输出文件类型，与探测的条件一致。仓库中的脚本、crates、deploy 与 workflow 均不引用 release.md，23 步门禁不读取该文件，它由其后的文件门禁检查 | 本门禁取代 11:23:59、13:38:44、13:55:31 与 14:48:09 四行的门禁，本身又由其后的门禁取代；11:23:59 行所列后续卡注意事项仍然适用。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 16:15:44 UTC | PRD-72 第七轮审查的处置与经 LC_ALL 设定 locale 的用例 | 实现差异第七轮的三项审查（审查 ID 于本卡收口提交登记）均为 PASS：resolver 与 release.md 的审查提出 1 项 P3，checker 的审查提出 2 项 P3 与 1 个开放问题，计划文本的审查未提出问题。据此于 16:03:29–16:05:25 与 16:09:03–16:09:09 UTC 只读查看 resolver、checker、gh-as.sh、release.md 与本计划的相关行及先前的会话摘录，16:08:23–16:08:24 与 16:08:32–16:08:33 UTC 在本机离线实验；16:09:47–16:09:49 UTC 修改 checker，16:10:27–16:11:02 UTC 修改变异脚本并确认每个替换文本在 resolver 中恰好出现一次，随后在本仓库工作区运行 checker（16:11:14–16:11:45 UTC），再以仓库外的变异脚本 8 路并行运行第八批 70 个变异及两次未变异对照（16:12:02–16:14:28 UTC），其间于 16:12:37–16:12:55 UTC 修改 release.md 并检查行宽（变异脚本只复制四个脚本，不读取 release.md）；最后以详细模式重跑四个变异（16:15:17–16:15:44 UTC） | 审查发现：resolver 与 release.md 审查的 P3，release.md 称调用者的 locale 不改变任何检查，这只对 resolver 成立；审查指出单独运行 gh-as.sh 时它仍随调用者的 locale，`en_US.UTF-8` 下值为 ½ 的描述符变量通过其正则、到算术判断才被拒绝，`LANGUAGE=de` 使其 `stat` 文件类型的比较失败而拒绝运行，后者不属安全问题。checker 审查的 P3：其一，locale-messages 只设 `LANG`，resolver 若把 `LC_ALL=C` 前缀写成 `LANG=C` 仍能通过，而调用者设 `LC_ALL=en_US.UTF-8 LANGUAGE=de` 时 `LC_ALL` 优先于 `LANG`，`stat` 仍以德文输出；其二，两个 locale 描述符用例只凭算术语法错误在标准错误多出的一行发现 fd-pattern-ranges，若实现先检查描述符文件再做算术，两例仍以 `role` 通过而检验不到范围写法，但拒绝本身在任何情况下都安全。开放问题：本机有 en_US.utf8 而无 de_DE，德文来自 coreutils 的消息目录，缺少该目录的 CI 镜像会在探测处失败，15:21:57 行已把它列为接入 CI 的卡的前提。计划文本审查另注明：15:21:57 行称继承的 `EXECIGNORE` 在特权与非特权 bash 下相同，会话当时未测非特权 bash 重新赋值之后的情形，其自行测试确认该说法成立。实验：非特权 bash 中继承的 `EXECIGNORE` 重新赋值前 `command -v dirname` 退出 0、之后退出 1，补足该项；`LC_ALL=en_US.UTF-8 LANGUAGE=de` 下 `stat -Lc %F` 输出德文，其后经 `env` 再设 `LANG=C` 仍为德文，改设 `LC_ALL=C` 才为英文；`LANG=en_US.UTF-8 LANGUAGE=de` 下其后再设 `LANG=C` 或 `LC_ALL=C` 均为英文，故原有的 locale-messages 无从区分两种前缀。checker 输出 164 例通过。第八批 70 个变异均被拒绝，两次对照均输出 164 例通过，批次退出码 0；与第七批共有的 68 个变异的失败行除临时目录名及 child-only-stderr-discard 的截断位置外相同；新增的 stat-lang-c 与 gh-as-lang-c 均在 locale-messages-lc-all 失败，分别以 `role` 与 `variable` 退出 2；详细模式重跑中四个变异的失败用例与第七批相同：fd-pattern-ranges 在 locale-read-descriptor（第 81 行算术语法错误后以 `role` 拒绝）、no-stderr-discard 在 env-get-fails、child-only-stderr-discard 在 list-ignores-term、no-funcnest-guard 在 `FUNCNEST=1` 的 shell 用例 | 修改：checker 的 locale 探测新增一项，要求 `LC_ALL=en_US.UTF-8 LANGUAGE=de LANG=C` 下 `stat` 仍不以英文输出文件类型；新增正向用例 locale-messages-lc-all（`LC_ALL=en_US.UTF-8 LANGUAGE=de`），fixture 增至 164 例；注释写明 `LC_ALL` 优先于 `LANG`，resolver 中的 `LANG=C` 前缀不能撤销调用者的 `LC_ALL`，并写明两个描述符用例只凭标准错误的逐字比较发现范围写法、拒绝本身在任何情况下都安全。变异脚本新增 stat-lang-c 与 gh-as-lang-c，把两处 `LC_ALL=C` 前缀分别改为 `LANG=C`，共 70 个。release.md 的 locale 一段补写：单独运行的 gh-as.sh 尚未设定 `LC_ALL=C`，仍随调用者的 locale，`stat` 以其他语言输出文件类型时它拒绝所有描述符；fixture 一段改为 164 例与 5 个 locale 用例（其中两例另设 `LANGUAGE=de`，分别以 `LANG` 与 `LC_ALL` 设定 locale），并写明探测的新条件。本卡 E2 相应补写单独执行的 gh-as.sh 仍随调用者的 locale。各项 P3 均已处置。原始日志位于仓库外 |
| 2026-11-07 16:34:54 UTC | PRD-72 第七次完整本地门禁与门禁后核对 | RUN_ID `p72-gate-20261107t161939z`；16:19:39–16:33:44 UTC 在本仓库根目录对当前工作区串行执行与 11:23:59 行相同的 23 步；16:33:58–16:34:54 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 23 步均退出 0。image selection 164 例（32 秒）；只读副本同为 164 例（33 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（87 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 11:23:59、14:48:09 及 15:41:58 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留，本用户的 `.tmp*` 目录与 `/tmp` 顶层条目均与门禁前快照相同，仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空。门禁之后只修改计划与 plan-status 的文本：本卡 E4、E6 与 E7 的 RUN_ID、15:41:58 行的取代说明、16:15:44 行所列的只读查看对象、本行及最新同步时间；23 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑 | 本门禁取代 11:23:59、13:38:44、13:55:31、14:48:09 与 15:41:58 五行的门禁，是本卡 Current evidence 所引的门禁；11:23:59 行所列后续卡注意事项仍然适用。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 17:24:23 UTC | PRD-72 实现提交的审查与精确 CI | 实现差异审查 Codex 共 23 次：首轮 `01a1b5e2-9c3e-7e41-ad59-d3c97104ace2`；第二轮 `01a1b5ec-5bf7-7f83-b770-f4436a95f280`、`01a1b5ec-7981-7183-bdf2-969ee753ecb2`；第三轮 `01a1b5fe-76ea-7602-9449-5382b160278f`、`01a1b5fe-b814-7060-b491-e579cd1b07c9`、`01a1b5fe-f9af-72a0-9b41-a923f54ef7d4`；第四轮 `01a1b608-8240-7221-8cc6-34a2d98082e9`、`01a1b608-c182-7850-8d32-b65c9ab5b148`、`01a1b609-00d4-7b53-818a-2219b7d29fbe`、`01a1b609-404e-7302-a337-31ee20fc3a46`、`01a1b609-7f53-7bc3-8a21-bdfa6c8775ad`；第五轮 `01a1b651-f94f-7031-b419-106a36e9224b`、`01a1b652-5e11-7983-98de-f47f692eaf87`、`01a1b652-a39e-7051-9fdd-0798e294c84b`；第六轮 `01a1b683-69a5-7b10-b243-d738aed3c3de`、`01a1b683-aaae-77d2-abd8-1ad18db6409e`、`01a1b683-ebdc-7ee3-a10f-53bc17852d76`；第七轮 `01a1b6b8-879c-71c0-9320-0fd5bd6dd12a`、`01a1b6b8-c6c5-76e2-8a9a-4cfefed73823`、`01a1b6b9-05b7-7132-ab02-96f2c864f1c0`；第八轮 `01a1b6ee-f3d0-7150-ba2c-d535afee6305`、`01a1b6ef-397e-7ea0-80bc-d6053c21b838`、`01a1b6ef-7da4-76c1-81d2-121efcb950e0`；[CI run 42394027641](https://github.com/gitmono-dev/orion2/actions/runs/42394027641) | 首轮审查整份差异；第二轮分为代码与计划文本两项；第三轮起代码再分为 resolver 与 release.md、checker 两项，各轮按此顺序列出；第四轮的两项代码各有 high 与 medium 两次，先列 high 的两次。6 次以 high 推理强度运行的审查因输出长度上限而无结论：首轮整份差异、第二轮代码、第三轮两项代码及第四轮以 high 运行的两项代码。第四轮的两项代码审查各以 high 启动约 33 秒后，又以 medium 另行启动一次，与 high 的一次同时进行；medium 的两次先于 high 的两次结束并得出结论。此后代码审查均以 medium 运行；计划文本审查第二至第五轮以 high、第六轮起以 medium 运行。第二轮计划文本 FAIL：P1 为两次门禁实为 23 步而写作 25 步，另 2 项 P3，指最新同步时间早于差异所记的事实、门禁后核对的三项事实没有存留的证据文件；据此改为 23 步，新增 11:35:24 行写明这些核对来自会话中的读取，最新同步时间改为该行的时间。第三轮计划文本 PASS，2 项 P3，指 27 次测试二进制运行写作 27 个测试二进制、09:43:06 行所记的 run 唯一与 job 名称只见于其后的查询；据此改为 27 次运行，并在 09:43:06 行写明 watcher 的通过条件。第四轮 resolver 与 release.md FAIL：P1 为以 `$(declare -F)` 检查导入函数可被绕过（13:12:17 行），另 2 项 P3 与 1 个开放问题；checker PASS，P2 为 fixture 未覆盖缩短的 head，另 3 项 P3；计划文本 PASS，2 项 P3。13:12:17 行列出其中 6 项 P3 的处置，未列的一项为 checker 审查建议记下须由后续卡把 checker 接入 CI，于此补记：本卡写集不含 CI，接入 CI 留给后续卡；PRD-77 的验收已要求 CI 运行的 `scripts/ci/run-integration.sh` 包含 operations checker 的非 root fixture 门，15:21:57 行已写明接入 CI 的卡须提供的 locale。第五轮 resolver 与 release.md FAIL：P2 为继承的 `FUNCNEST` 通过 shell 检查并破坏清理与单行标准错误，另 1 项 P3 与 1 个开放问题（14:30:56 行）；checker 与计划文本 PASS，分别提出 2 项与 4 项 P3。第六轮三项均 PASS，分别提出 1、2、2 项 P3，resolver 与 release.md 的审查另有 1 个开放问题（15:21:57 行）。第四至第六轮的 3 个开放问题均关于 gh-as.sh，分别记入 13:12:17、14:30:56 与 15:21:57 行，留给后续修改 gh-as.sh 的卡。第七轮三项均 PASS，分别提出 1 项 P3、2 项 P3 与 1 个开放问题、无发现（16:15:44 行）。第八轮三项均 PASS：resolver 与 release.md、计划文本均无发现，checker 提出 1 项 P3 与 1 个开放问题。各轮 P1 与 P2 均已修正并经其后各轮复审，第二至第七轮的 P3 均已处置。第八轮的 P3 指 `stat` 对文件类型输出空串时，locale 探测的失败提示与缺少消息目录时相同，指不出原因；审查认为 `-n` 已使该情形失败，无需修改，故未改：空输出同样使 checker 失败而不会空过，只影响失败提示。开放问题为 CI 镜像须带 coreutils 的德文消息目录，15:21:57 行已列为接入 CI 的卡的前提。签名提交 `c9a705b5b9810b2dbc80a93de0d4b0f63c5915bd` 于 16:59:16–16:59:24 UTC 推送，其完整差异与第八轮三项审查所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-72 改为 done / complete，八条验收已勾选。第二、三轮的处置与第四轮未列的一项见上格，第四至第七轮的其余处置见 13:12:17、14:30:56、15:21:57 与 16:15:44 行，审查 ID 按各行所述于此登记；第八轮审查在 16:34:54 行之后、提交之前，CI 在提交之后，故补记于此。审查沙箱无网络，CI 事实由本机 `gh` 只读查询核对：仓库外的 watcher 于 17:23:53 UTC 判定通过，其通过条件即该 SHA 的 run 唯一且结论为 success、唯一 job 名为 `pt01` 且 21 个步骤均成功；17:24:20–17:24:23 UTC 另以 `gh run view` 与 `gh run list --commit` 只读复核，该 SHA 只有这一个 run，创建于 16:59:26Z、更新于 17:23:49Z。CI 尚不运行 `check-release-resolvers.sh`，本卡的 fixture、变异与门禁事实均来自本地运行。本收口提交的审查与精确 CI 由下一张卡补记 |
| 2026-11-07 18:22:23 UTC | PRD-72 收口提交的审查与精确 CI | 收口差异审查 Codex `01a1b71c-c57d-7a11-b1f9-2abafaf9aacf`、`01a1b721-d88e-7040-956a-cad8f2a5d41a`；[CI run 42398464064](https://github.com/gitmono-dev/orion2/actions/runs/42398464064) | 两轮均以 medium 推理强度运行并 PASS。首轮提出 1 项 P3：17:24:23 行未记第五轮 resolver 与 release.md 审查的开放问题；据此在该行补记第四至第六轮该项审查各 1 个开放问题，并写明三者均关于 gh-as.sh、分别记入 13:12:17、14:30:56 与 15:21:57 行、留给后续修改 gh-as.sh 的卡。第二轮无任何发现。签名提交 `6898ffb6bc90195b43e9662199efcc3521f47175` 的完整差异与第二轮所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-72 保持 done / complete。审查在 17:24:23 行之后、提交之前，CI 在提交之后，故补记于此；审查沙箱无网络，CI 事实由本机 `gh` 只读查询核对。仓库外的 watcher 首次运行于 18:21:22 UTC 因其总时限结束（`FAIL overall timeout`），最后一次查询时 run 仍在进行；其唯一 job `pt01` 的 `completedAt` 为 18:20:28Z，重新启动的 watcher 于 18:21:52 UTC 输出 PASS，记录该 run completed/success、1 个 job、21/21 个步骤完成；18:22:22 与 18:22:23 UTC 保存的 `gh run view` 与 `gh run list --commit` 结果记录 created 17:52:44Z、updated 18:20:28Z，唯一 job `pt01` 的 21 个步骤均为 success，该 SHA 只有这一个 run |
| 2026-11-07 18:54:08 UTC | PRD-81 实现前设计 | 18:10:06 UTC 在仓库外写成设计简报，其后以三个 workflow 代理分别从契约与下游卡、fixture、对抗三个角度起草设计，第四个代理汇总，并以只读检查及本机 gawk 5.4.1 与 bash 5.3.20 的离线片段实验核对；四份文稿于 18:54:08 UTC 写成 | 三份设计均选择对唯一匹配的状态采用允许清单并新增拒绝原因 `status`，只检查唯一匹配；写法各不相同，汇总采用对抗设计的正则加单独结论检查的写法。理由：PRD-72 末尾的兜底分支会返回状态为空或未知的匹配、状态与结论互换的匹配（可能返回较早已完成的 run）以及尚未完成却带结论的匹配，违背计划第 189 行拒绝空值与错误元数据的要求；PRD-12 只读取标准输出，不能以不同输出区分各状态。汇总另更正各设计的几处：第二次调用共享设置确会替换 EXIT trap 而泄漏第一次的工作目录，但第一次的描述符已关闭；`new_case` 须改为跨组编号，共享设置并非原样不变 | 实现采纳汇总，另作四处改动：第三组命名为 `other`；输出行按组列出正向数；`other` 组的正向例也自检所返回的状态属于五种状态之一，汇总对该组不作此检查；变异另增 confirm-twice。汇总所列四个边界变异中只有 poll-gt 不在 PRD-72 的 70 个之内，按汇总新增。保留 `waiting` 与 `pending`：计划第 185 行要求 push job 由批准的 GitHub Environment 保护，该 job 等待批准时 run 为 `waiting`；GitHub 文档称同一并发组中另有 workflow 进行时，排队的 workflow 将处于 pending，但未说明 gh 所列的状态值。设计文稿位于仓库外 |
| 2026-11-07 19:12:27 UTC | PRD-81 离线 fixture 与变异检查 | 18:54:08 UTC 之后修改 resolver 与 checker，最后修改时间分别为 19:00:23 与 19:02:29 UTC；19:02:40–19:02:48 UTC 在本仓库工作区运行 `--image-wait`，19:02:48–19:03:19 UTC 运行 `--image-selection`；19:04:30 UTC 写成仓库外的变异脚本，19:04:39–19:08:17 UTC 以 8 路并行运行 110 个变异及两次未变异对照，每次依次以 `--image-wait` 与 `--image-selection` 运行 checker，在第一个失败的模式停止；19:10:35–19:12:27 UTC 只以 `--image-selection` 再运行 40 个 PRD-81 变异，不含对照 | `--image-wait` 输出 `image wait fixtures ok: 24 (queued=6 in_progress=6 other=12; positive=10: queued=3 in_progress=3 other=4)`，`--image-selection` 输出 164 例通过，各类计数与 PRD-72 相同。第一轮 110 个变异均被拒绝，批次退出码 0：40 个 PRD-81 变异均在 `--image-wait` 失败；其余 70 个与 PRD-72 所用变异的定义逐项相同，替换前的原文均在 resolver 中恰好出现一次，17 个在 `--image-wait`、53 个在 `--image-selection` 失败；两次对照均通过两种模式。第二轮按预期退出 1，17 个变异存活：allow-any-case、allow-any-separator、allow-unanchored-end、allow-unanchored-start、allow-ungrouped、completed-needs-conclusion、every-image-run-status、every-line-status、in-progress-any-branch、in-progress-any-event、in-progress-any-title、in-progress-not-image、no-allowlist、no-conclusion-check、no-conclusion-field、status-as-malformed 与 status-waits | 这 17 个变异只由 `--image-wait` 发现，故 `--image-wait` 不能由 `--image-selection` 取代；计划第 190 行要求 `--image` 聚合在各模式断言非零独立场景，PRD-81 的独立等待验证仍须执行。变异脚本只复制四个脚本，不读取 release.md。变异的工作目录均已删除，未留 `mutant-*` 目录；变异脚本与原始日志位于仓库外 |
| 2026-11-07 19:34:56 UTC | PRD-81 完整本地门禁、门禁后核对与 release.md 补写 | RUN_ID `p81-gate-20261107t191418z`；19:14:18–19:30:22 UTC 在本仓库根目录对当前工作区串行执行 25 步；19:30:32–19:32:28 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录；19:32:40 UTC 在 release.md 的 Limits 补写一条并检查行宽；另把门禁后的 `/tmp` 列表与 PRD-72 收口审查后保存的列表比较，结果于 19:34:56 UTC 写成 | 25 步均退出 0：五个脚本逐一 `bash -n`；Verification 第 1 项原文命令（41 秒）输出 24 例与 164 例通过，第 2 项原文命令退出 0；image wait 24 例（8 秒）；image selection 164 例（32 秒）；只读副本依次运行两种模式（42 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（89 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 16:34:54 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留；`/tmp` 下的 `.tmp*` 条目与门禁开始后 19:16:00 UTC 的快照及 PRD-72 收口审查清理后的列表均相同，`/tmp` 顶层条目与该快照相比只有会话工具自身的临时目录不同；仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空。门禁之后 release.md 的 Limits 新增一条：拒绝不会停止已派发的 run，gh-as.sh 也没有取消 run 的命令，该 run 的 push job 若等待 `production` Environment 的批准，应拒绝批准，因为没有调用者监看或验证该 run；其后修改计划与 plan-status 的文本 | 本门禁是本卡 Current evidence 所引的门禁，步骤为 PRD-72 的 23 步加上 Verification 第 1 项原文命令与 image wait，只读副本步骤改为依次运行两种模式。仓库中的脚本、crates、deploy 与 workflow 均不引用 release.md，25 步门禁不读取该文件，它由其后的文件门禁（新增行的行宽与卫生扫描）与审查检查；25 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 20:02:53 UTC | PRD-81 首轮实现审查的处置 | 实现差异首轮三项审查均以 medium 推理强度运行，所见差异逐字节相同：resolver 与 release.md `01a1b791-1c63-7d03-85e4-60884e3632f1`、checker `01a1b791-8ea7-7193-9cee-9756e76f5f57`、计划文本 `01a1b791-e192-76d2-9bea-8b828d91cad0`；20:02:16 UTC 在仓库外保存 GitHub Actions 文档《Control the concurrency of workflows and jobs》的页面；20:02:53 UTC 修改 release.md 的两条 Limits，随后检查行宽 | resolver 与 release.md 的审查 PASS，提出 2 项 P3 与 1 个开放问题：其一，重新执行的 run 也可能以 `waiting` 或 `pending` 列出，不只 queued 或 in_progress；其二，`multiple`、`timeout`、`window` 或 `malformed` 的拒绝不给出 run ID，批准者无从判断须拒绝批准的是哪一个 run；开放问题为并发组中排队的 run 是否以 `pending` 列出，审查无法离线核对，而 `pending` 本已接受，措辞无害。该审查另注明 PRD-12 以 `timeout 20m` 包裹的监看也须涵盖 push job 等待批准的时间，属 PRD-12 范围。计划文本的审查 PASS，提出 2 项 P3 与 1 个开放问题：18:54:08 行把 poll-gt 记为实现新增，实则汇总已列；18:22:23 行的 run 完成时间只凭 `updatedAt`；开放问题为仓库 `.tmp` 门禁后的列表比 PRD-72 第七次门禁前的快照多一行 `.tmp`。checker 的审查因输出长度上限（`max_output_tokens`）中止，退出 1，无结论 | 修改：release.md 的重新执行一条改为 GitHub 以未完成的状态（如 `queued`、`in_progress` 或 `waiting`）再次列出该 run；拒绝批准一条改为拒绝不指明任何 run，故对标题含此 candidate 与 head 的每个镜像发布 run 都拒绝其 `production` 批准；本卡 Current evidence 第一行相应改写。18:54:08 行改为变异另增 confirm-twice，汇总所列四个边界变异中只有 poll-gt 不在 PRD-72 的 70 个之内；18:22:23 行改为记唯一 job `pt01` 的 `completedAt`。开放问题的处置：所存文档写明同一并发组中另有 job 或 workflow 进行时，排队的 job 或 workflow 将处于 pending，release.md 与本卡 Current evidence 第一行的措辞当时不变；多出的一行是 `.tmp` 目录本身，该快照只列其下的条目，门禁中与门禁后的列表另含该目录，除此之外只多本 RUN_ID 的三个空测试目录，19:34:56 行的结论不变。PRD-12 的监看时限留待该卡处理。checker 的审查于下一轮拆为两项重做。各审查的临时目录已删除，文档副本与原始日志位于仓库外 |
| 2026-11-07 20:31:28 UTC | PRD-81 第二轮实现审查的处置与补充的 fixture 与变异 | 实现差异第二轮四项审查均以 medium 推理强度运行，所见差异逐字节相同：resolver 与 release.md `01a1b79f-e6fc-7691-9488-d236d372f341`、checker 的等待用例 `01a1b7a0-3a13-75b2-ab45-7872aee3ab2e`、checker 的其余部分与变异 `01a1b7a0-8cae-7931-b826-08e2d207a0c4`、计划文本 `01a1b7a0-df42-7230-bb83-b2a6b98e3514`。其后修改 checker，最后修改时间为 20:20:44 UTC；20:17:28–20:18:15 UTC 对尚未增加第 25 次清单用例的中间版本、20:20:54–20:21:37 UTC 对最终版本依次运行 `--image-wait` 与 `--image-selection`；20:21:54 UTC 修改仓库外的变异脚本，20:22:16–20:26:57 UTC 以 8 路并行运行 131 个变异及两次未变异对照，20:27:28–20:30:49 UTC 只以 `--image-selection` 再运行 61 个 PRD-81 变异，不含对照；20:31:28 UTC 修改 release.md 三处并检查行宽 | 四项审查均 PASS，共提出 6 项 P3 与 1 个开放问题。resolver 与 release.md 的审查：拒绝批准一条没有时间界限，按字面也会拒绝较早的 run 离开窗口后合法的重试；`pending` 以代码格式书写，读作 gh 的状态值，而所存文档只以普通文字称并发组中排队的 workflow 将处于 pending；开放问题为 gh 是否把并发组中排队的 run 列为 `pending`，无法离线核对，而该状态本已接受，不影响行为。checker 等待用例的审查：未完成却带结论的匹配只对 queued 与 in_progress 测试，只对这两种状态检查结论的 resolver 会通过；`exact_run` 的注释易误读。checker 其余部分与变异的审查：`waiting`、`requested` 与 `pending` 没有近似 run，只对其中一种状态放宽标题、分支、事件或 workflow，或不把它计入镜像发布 run 的 resolver 会通过两种模式；另指出只对 `action_required` 放宽分支或事件的变异也会存活，并称此项对 PRD-81 本身并非实质问题。计划文本的审查：20:02:53 行的“E1”未定义。修改后 `--image-wait` 输出 `image wait fixtures ok: 33 (queued=6 in_progress=6 other=21; positive=13: queued=3 in_progress=3 other=7)`，中间版本输出 30 例通过，两次 `--image-selection` 的输出均与修改前逐字节相同（164 例）。第一轮 131 个变异均被拒绝，批次退出码 0：61 个 PRD-81 变异均在 `--image-wait` 失败，其余 70 个仍为 17 个在 `--image-wait`、53 个在 `--image-selection` 失败；两次对照均通过两种模式。第二轮按预期退出 1，38 个变异存活：19:12:27 行所列的 17 个、waiting、requested 与 pending 的身份与计数变异各 5 个、五种状态各一个不检查结论的变异，以及只对 queued 与 in_progress 检查结论的变异 | 修改：release.md 拒绝批准一条限于建立于下一次针对此 candidate 与 head 的 release 命令开始之前的 run；`pending` 一句改为 GitHub 文档称同一并发组中另有 workflow 进行时排队的 workflow 将处于 pending，但未说明 gh 届时列出的状态值；本卡 Current evidence 第一行与 18:54:08 行相应改写，20:02:53 行所引文档的 pending 改为普通文字，其中的“E1”改为本卡 Current evidence 第一行。checker 的 `exact_run` 注释改为直说它不同于 `add`，不检查结论只与 completed 同在；`other` 组为 `waiting`、`requested` 与 `pending` 各增 3 例：与五个同状态的近似 run 并列时返回、这些近似 run 单独经过 24 次清单后以 `timeout` 而非 `empty` 拒绝、带结论时以 `status` 拒绝；该组由 12 例、正向 4 例增至 21 例、正向 7 例；release.md 的 fixture 一段相应改为 33 例，`other` 组 21 例、正向 7 例，并补写这三类用例。变异脚本把放宽身份与不计入镜像发布 run 的变异扩及五种接受状态，另增每种状态不检查结论的变异与只对 queued 与 in_progress 检查结论的变异，PRD-81 变异由 40 个增至 61 个。未修改：只对 `action_required` 等允许清单之外的状态放宽身份的变异，只会让误配的 run 单独时以 `completed` 或 `status`、与精确 run 并列时以 `multiple` 被拒绝，不会返回错误的 ID，故不增其用例与变异；开放问题不改变任何行为，release.md 已不断言 gh 所列的值。各审查的临时目录及其间建立的 8 个空 `.tmp*` 目录已删除，变异的工作目录均已删除；变异脚本与原始日志位于仓库外 |
| 2026-11-07 20:48:26 UTC | PRD-81 第二次完整本地门禁与门禁后核对 | RUN_ID `p81-gate-20261107t203200z`；20:32:00–20:47:29 UTC 在本仓库根目录对当前工作区串行执行与 19:34:56 行相同的 25 步；20:47:48–20:48:26 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 25 步均退出 0：五个脚本逐一 `bash -n`；Verification 第 1 项原文命令（45 秒）输出 33 例与 164 例通过，第 2 项原文命令退出 0；image wait 33 例（13 秒）；image selection 164 例（33 秒）；只读副本依次运行两种模式（46 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（89 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 19:34:56 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略，各组计数与 19:34:56 行的门禁相同；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留；`/tmp` 顶层条目及其中的 `.tmp*` 条目均与门禁开始前保存的列表相同；仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 19:34:56 行的门禁，是本卡 Current evidence 所引的门禁。release.md 与 checker 均于门禁开始前修改，其后只修改计划与 plan-status 的文本；25 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 21:24:07 UTC | PRD-81 第三轮实现审查的处置与补充的 fixture 与变异 | 实现差异第三轮四项审查均以 medium 推理强度运行，所见差异逐字节相同：resolver 与 release.md `01a1b7d1-fa93-7e92-9a40-0785c1c491e1`、checker 的等待用例 `01a1b7d2-50c8-71e0-9817-3dcfa26fc2cb`、checker 的其余部分与变异 `01a1b7d2-a71d-7303-8e8d-5ba94a6ad4b3`、计划文本 `01a1b7d2-fd3f-7242-9139-008de9a85d57`。其后修改 checker，最后修改时间为 21:11:07 UTC；21:11:51 UTC 修改仓库外的变异脚本；21:12:04–21:12:52 UTC 依次运行 `--image-wait` 与 `--image-selection`；21:13:08–21:19:10 UTC 以 8 路并行运行 149 个变异及两次未变异对照，21:19:10–21:23:33 UTC 只以 `--image-selection` 再运行 79 个 PRD-81 变异，不含对照；21:24:07 UTC 修改 release.md 的 fixture 一段并检查行宽 | 四项审查均 PASS，共提出 3 项 P3 与 1 个开放问题。resolver 与 release.md 的审查未提出新问题，开放问题与第二轮相同；另记 PRD-12 的 `timeout 20m` 还须涵盖等待 Environment 批准的时间，并称这不是本差异的缺陷。checker 等待用例的审查未提出问题，另建议为 `waiting`、`requested` 与 `pending` 各增在第 24 次清单首次出现的用例。checker 其余部分与变异的审查：未完成却带结论的五例均用结论 `success`，只拒绝结论 `success` 的 resolver 会通过两种模式；写法不同的状态只对 `queued` 变换大小写与前后空白，对 `waiting`、`requested` 与 `pending` 不锚定允许清单的 resolver 也会通过两种模式；gh 不会列出这两类行，二者只属纵深防御。计划文本的审查：20:31:28 行的修改一栏只列出 release.md 三处修改中的两处，未列 fixture 一段。修改后 `--image-wait` 输出 `image wait fixtures ok: 48 (queued=6 in_progress=6 other=36; positive=16: queued=3 in_progress=3 other=10)`，`--image-selection` 的输出与修改前逐字节相同（164 例）。第一轮 149 个变异均被拒绝，批次退出码 0：79 个 PRD-81 变异均在 `--image-wait` 失败，新增的 18 个各在预期的用例失败，其余 70 个仍为 17 个在 `--image-wait`、53 个在 `--image-selection` 失败；两次对照均通过两种模式。第二轮按预期退出 1，56 个变异存活：20:31:28 行所列的 38 个与新增的 18 个 | 修改：checker 中五种状态带结论的五例改为各用不同的结论，queued 为 `success`、in_progress 为 `failure`、`waiting` 为 `cancelled`、`requested` 为 `skipped`、`pending` 为 `timed_out`；`other` 组为 `waiting`、`requested` 与 `pending` 各增在第 24 次清单首次出现即返回的用例，写法不同的状态由 `queued` 的首字母大写、前带空白与后带空白扩及五种状态；该组由 21 例、正向 7 例增至 36 例、正向 10 例。变异脚本另增只拒绝结论 `success`、只拒绝 `success` 以外的结论、对 `waiting`、`requested` 与 `pending` 不锚定允许清单的变异，以及五种状态各自忽略大小写、失去开头锚定或失去结尾锚定的变异，PRD-81 变异由 61 个增至 79 个。release.md 的 fixture 一段相应改为 48 例，`other` 组 36 例、正向 10 例，并补写这些用例；20:31:28 行的修改一栏补列该轮 fixture 一段的修改。未修改：PRD-12 的监看时限仍留待该卡处理；开放问题不改变任何行为。21:09:20 UTC 已删除各审查的临时目录及审查期间建立的 8 个空 `.tmp*` 目录，变异的工作目录均已删除；变异脚本与原始日志位于仓库外 |
| 2026-11-07 21:42:17 UTC | PRD-81 第三次完整本地门禁与门禁后核对 | RUN_ID `p81-gate-20261107t212437z`；21:24:57–21:41:29 UTC 在本仓库根目录对当前工作区串行执行与 19:34:56 行相同的 25 步；21:41:47–21:42:17 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 25 步均退出 0：五个脚本逐一 `bash -n`；Verification 第 1 项原文命令（51 秒）输出 48 例与 164 例通过，第 2 项原文命令退出 0；image wait 48 例（20 秒）；image selection 164 例（32 秒）；只读副本依次运行两种模式（53 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（88 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 20:48:26 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略，各组计数与 20:48:26 行的门禁相同；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留；`/tmp` 中的 `.tmp*` 条目与门禁开始前保存的列表相同，顶层条目除运行本会话命令的工具主机自行增删的条目外亦相同；仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 20:48:26 行的门禁，是本卡 Current evidence 所引的门禁。release.md 与 checker 均于门禁开始前修改，其后只修改计划与 plan-status 的文本；25 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 22:15:32 UTC | PRD-81 第四轮实现审查的处置与补充的 fixture 与变异 | 实现差异第四轮三项审查均以 medium 推理强度运行，所见差异逐字节相同：checker 的等待用例与 release.md `01a1b7fa-9ad8-7261-aa53-851831d01872`、checker 的其余部分与变异 `01a1b7fa-f097-7a82-b51a-858e2955bafa`、计划文本 `01a1b7fb-47c5-79a0-9f3c-236490360273`。21:56:00 UTC 删除各审查的临时目录，21:56:20 UTC 删除审查期间建立的 6 个空 `.tmp*` 目录，其名称另存于仓库外的列表。其后修改 checker，最后修改时间为 22:01:55 UTC；22:02:01 UTC 修改仓库外的变异脚本；22:02:23–22:03:12 UTC 依次运行 `--image-wait` 与 `--image-selection`；22:03:39–22:10:08 UTC 以 8 路并行运行 150 个变异及两次未变异对照，22:10:08–22:14:36 UTC 只以 `--image-selection` 再运行 80 个 PRD-81 变异，不含对照；22:15:32 UTC 修改 release.md 的 fixture 一段并检查行宽 | 三项审查均 PASS，共提出 2 项 P3。checker 等待用例与 release.md 的审查：release.md 的 fixture 一段列出 checker 在每例执行前的核对，却未写判定所在与下一份清单的 run 恰为所列，计划的证据行已写此项。checker 其余部分与变异的审查：没有用例核对状态与结论取自匹配者而非清单中最后一个镜像发布 run，把 `{ image++ }` 改为 `{ image++; state = $1; conclusion = $2 }` 的 resolver 会通过两种模式，因为各等待用例中匹配者都是其清单中最后一个镜像发布 run，selection 用例中匹配者之后也只有同为 queued 的镜像发布 run；gh 由新到旧列出 run，较旧而已 completed/success 的镜像发布 run 列于匹配者之后时该变异会拒绝匹配，带结论或写法不同的匹配者之后若有较旧的 queued 镜像发布 run，该变异则会返回它。计划文本的审查未提出问题，另记 Current evidence 所引 resolver 第 61–63 行亦含第 61 行的 `LIST_WINDOW`，无害，以及 21:24:07 行所称的 8 个空 `.tmp*` 目录没有保存的列表可核对。修改后 `--image-wait` 输出 `image wait fixtures ok: 50 (queued=6 in_progress=6 other=38; positive=17: queued=3 in_progress=3 other=11)`，`--image-selection` 的输出与修改前逐字节相同（164 例）。第一轮 150 个变异均被拒绝，批次退出码 0：80 个 PRD-81 变异均在 `--image-wait` 失败，新增的变异在 older-completed-run-ignored 用例以 `completed` 拒绝而失败；其余 149 个变异失败的模式与用例均与 21:24:07 行那一轮相同，只有 6 行所含的随机私有目录名不同（5 个用例名与 1 条 bash 错误信息），故仍为 17 个 PRD-72 变异在 `--image-wait`、53 个在 `--image-selection` 失败；两次对照均通过两种模式。第二轮按预期退出 1，57 个变异存活：21:24:07 行所列的 56 个与新增的 1 个 | 修改：checker 的 `other` 组增两例，其中另一 candidate 的较旧镜像发布 run 列于匹配者之后：queued 匹配在该 run 已 completed/success 时仍被返回（older-completed-run-ignored），带结论 `failure` 的 in_progress 匹配在该 run 为 queued 时仍以 `status` 拒绝（older-queued-run-ignored）；该组由 36 例、正向 10 例增至 38 例、正向 11 例。`wait_case` 核对返回的匹配与下一份清单时，不再要求匹配者列于清单末尾。变异脚本另增取清单中最后一个镜像发布 run 之状态与结论的变异，PRD-81 变异由 79 个增至 80 个。release.md 的 fixture 一段相应改为 50 例，`other` 组 38 例、正向 11 例，补写这两例与判定所在及下一份清单的 run 恰为所列的核对；in_progress 现有两例带结论 `failure`，故五例各用不同结论的说法改为按状态各用不同的结论。未修改：第 61–63 行的引用不变；21:24:07 行所称 8 个空目录的名称当时未另存，本轮所删 6 个的名称已另存。变异的工作目录均已删除；变异脚本与原始日志位于仓库外 |
| 2026-11-07 22:32:36 UTC | PRD-81 第四次完整本地门禁与门禁后核对 | RUN_ID `p81-gate-20261107t221609z`；22:16:09–22:31:43 UTC 在本仓库根目录对当前工作区串行执行与 19:34:56 行相同的 25 步；22:32:02–22:32:36 UTC 在会话中读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 25 步均退出 0：五个脚本逐一 `bash -n`；Verification 第 1 项原文命令（52 秒）输出 50 例与 164 例通过，第 2 项原文命令退出 0；image wait 50 例（19 秒）；image selection 164 例（33 秒）；只读副本依次运行两种模式（53 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（86 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 21:42:17 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略，各组计数与 21:42:17 行的门禁相同；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留；`/tmp` 中的 `.tmp*` 条目与门禁开始前保存的列表相同，顶层条目除运行本会话命令的工具主机自行增删的条目外亦相同；仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 21:42:17 行的门禁，是本卡 Current evidence 所引的门禁。release.md 与 checker 均于门禁开始前修改，其后只修改计划与 plan-status 的文本；25 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 23:00:29 UTC | PRD-81 第五轮实现审查的处置与补充的 fixture 与变异 | 实现差异第五轮三项审查均以 medium 推理强度运行，所见差异逐字节相同：checker 的等待用例与 release.md `01a1b829-c1fb-7861-8bf8-b4235131a58f`、checker 的其余部分与变异 `01a1b82a-17f8-7953-9d1e-26350562a8a2`、计划文本 `01a1b82a-6e26-7003-b2a6-3d7be8008d7f`。22:42:36 UTC 删除各审查的临时目录，22:42:45 UTC 删除审查期间建立的 6 个空 `.tmp*` 目录，其名称另存于仓库外的列表。其后 checker 与仓库外的变异脚本均于 22:46:05 UTC 修改；22:46:16–22:47:06 UTC 依次运行 `--image-wait` 与 `--image-selection`；22:47:32–22:53:52 UTC 以 8 路并行运行 154 个变异及两次未变异对照，22:53:52–22:58:39 UTC 只以 `--image-selection` 再运行 84 个 PRD-81 变异，不含对照；23:00:29 UTC 修改 release.md 的 fixture 一段并检查行宽 | 三项审查均 PASS，共提出 5 项 P3 与 1 个开放问题。checker 等待用例与 release.md 的审查提出 3 项：`fixture_runs` 对匹配者以外的 run 只打印状态而不打印结论，较旧 run 的结论由 success 改为 failure 时 checker 不会察觉，注释与 release.md 却会失实；`older_run` 的注释称该 run 创建于匹配者之前，其开始时间却与匹配者相同，resolver 不读取该栏，只是注释不符；`entry_end` 只限定匹配条目的结尾，`x=queued/` 也会匹配，因 `=` 只打印在匹配者之前，现时无害。checker 其余部分与变异的审查提出 1 项：`completed` 的精确比较从未以写法不同的状态测试，把 `state == "completed"` 改为 `state ~ /completed/` 或 `tolower(state) == "completed"` 的 resolver 会通过两种模式，只是 ` completed` 等状态改以 `completed` 而非 `status` 拒绝，两者都以退出码 2 拒绝，影响低；开放问题为没有用例以仅含空白的结论配合去除空白的变异，gh 不会输出这种结论。计划文本的审查提出 1 项：22:15:32 行称只有 4 个用例名所含的随机私有目录名不同，实为 6 行（5 个用例名与 1 条 bash 错误信息）。修改后 `--image-wait` 输出 `image wait fixtures ok: 53 (queued=6 in_progress=6 other=41; positive=17: queued=3 in_progress=3 other=11)`，`--image-selection` 的输出与修改前逐字节相同（164 例）。第一轮 154 个变异均被拒绝，批次退出码 0：84 个 PRD-81 变异均在 `--image-wait` 失败，新增的 4 个均因 resolver 以 `completed` 而非 `status` 拒绝而失败，忽略大小写者在 `status-[Completed:]`，不锚定者与只失去开头锚定者在 `status-[ completed:]`，只失去结尾锚定者在 `status-[completed :]`；其余 150 个变异失败的模式均与 22:15:32 行那一轮相同，记有用例名者用例亦同，原始行中有 6 行只有所含的随机私有目录名不同（5 个用例名与 1 条 bash 错误信息），另有 child-only-stderr-discard 一行所记的标准错误末行片段多 1 个字符，该行两轮均不含用例名；两次对照均通过两种模式。第二轮按预期退出 1，61 个变异存活：22:15:32 行所述的 57 个与新增的 4 个 | 修改：checker 的 `fixture_runs` 对匹配者以外带结论的 run 亦打印 `/` 与结论，older-completed-run-ignored 两份清单所列的较旧 run 相应改为 `completed/success`；`older_run` 的开始时间改为 `2026-11-07T09:19:50Z`，晚于填充 run 中最新的 09:19:45Z、早于匹配者的 09:20:00Z，与 gh 由新到旧的列出次序一致；`wait_case` 另以 `entry_start` 要求匹配条目位于清单开头或空格之后；写法用例的循环加入 `completed`，`other` 组增 `Completed`、` completed` 与 `completed ` 三例，均须以 `status` 拒绝，该组由 38 例增至 41 例、正向仍为 11 例，总数由 50 例增至 53 例。变异脚本另增对 `completed` 的比较忽略大小写、不锚定、只失去开头锚定与只失去结尾锚定的 4 个变异，PRD-81 变异由 80 个增至 84 个。release.md 的 fixture 一段相应改为 53 例、`other` 组 41 例，并写明 `completed` 首字母大写或前后带空格者亦以 `status` 拒绝。22:15:32 行的该句改为只有 6 行所含的随机私有目录名不同，并注明 5 个用例名与 1 条 bash 错误信息。未修改：仅含空白的结论未增用例，因 gh 不输出这种结论，resolver 又以与空串的精确比较拒绝任何非空结论。变异的工作目录均已删除；变异脚本与原始日志位于仓库外 |
| 2026-11-07 23:19:01 UTC | PRD-81 第五次完整本地门禁与门禁后核对 | RUN_ID `p81-gate-20261107t230052z`；23:00:52–23:16:37 UTC 在本仓库根目录对当前工作区串行执行与 19:34:56 行相同的 25 步；23:17:20–23:19:01 UTC 在会话中另存门禁的结束时间，读取门禁记录与证据目录并检查遗留，随后删除该证据目录与本 RUN_ID 的三个空测试目录 | 25 步均退出 0：五个脚本逐一 `bash -n`；Verification 第 1 项原文命令（52 秒）输出 53 例与 164 例通过，第 2 项原文命令退出 0；image wait 53 例（20 秒）；image selection 164 例（32 秒）；只读副本依次运行两种模式（54 秒），`ro_rc=0 tree_unchanged=yes tree_writable_entries=0 tmp_leftover=0`；CI 自测 selection 16、verdict 8；offline 10；command contract 38；legacy rotation 94（88 秒）。workspace 51 组测试结果 136 通过、0 失败、229 忽略；黑盒两步各 6 通过；integration 27 次测试二进制运行共 233 通过、0 失败、0 忽略，各测试二进制与各 fixture 的计数均与 22:32:36 行的门禁相同，隔离测试通过；证据检查输出 `evidence ok`。`case_counts.json` 33 组状态均为 ok，共 284 通过、0 失败、0 忽略，各组计数与 22:32:36 行的门禁相同；`/tmp` 下无 checker、resolver 或 gh-as 的私有目录遗留；`/tmp` 中的 `.tmp*` 条目与顶层条目均与门禁开始前保存的列表相同；仓库 `.tmp` 除本 RUN_ID 的三个空测试目录外无新增条目，Docker 无容器，`target/tmp` 为空 | 本门禁取代 22:32:36 行的门禁，是本卡 Current evidence 所引的门禁。release.md 与 checker 均于门禁开始前修改，其后只修改计划与 plan-status 的文本；25 步中只有 command contract 与 legacy rotation 两步读取计划文件，二者由其后的文件门禁对最终文本重跑。门禁的摘要记录未含结束时间，结束时间取自门禁命令的输出。门禁开始前保存的三份列表按本机 locale 排序，门禁后核对所用的比较须按 C locale 排序，故 23:18:05 UTC 另按 C locale 重排一份再核对，条目不变，原列表另存于仓库外。本地门禁不替代实现提交的精确 CI，CI 目前不运行 `check-release-resolvers.sh`。会话中的原始输出位于仓库外，不属计划证据 |
| 2026-11-07 23:37:20 UTC | PRD-81 第六轮实现审查的处置 | 实现差异第六轮三项审查均以 medium 推理强度运行，所见差异逐字节相同：checker 的等待用例与 release.md `01a1b855-7c3a-7042-8047-c9fc49b60c16`、checker 的其余部分与变异 `01a1b855-d244-73d0-b7ca-7daae95eb638`、计划文本 `01a1b856-296f-7281-8e4b-c4b1b297faa7`。23:30:46 UTC 删除各审查的临时目录与审查期间建立的 6 个空 `.tmp*` 目录，其名称另存于仓库外的列表。其后 checker 于 23:36:09 UTC、release.md 于 23:36:10 UTC 修改；23:36:30–23:37:20 UTC 依次运行 `--image-wait` 与 `--image-selection` | 三项审查均 PASS，共提出 1 项 P3。checker 等待用例与 release.md 的审查提出：release.md 的 fixture 一段称判定所在与下一份清单恰含所列的 run，`fixture_runs` 却只比对该例自己的 run（ID 以 4236 开头），不比对把每份清单补足至 20 个的填充 run，日后若把填充 run 改成会匹配的 run，这一说法会掩盖此事。该审查只指出 release.md；checker 中 `wait_case` 的注释与本卡 Current evidence 有同样的说法，一并修改。checker 其余部分与变异的审查无发现，并同意 23:00:29 行对仅含空白之结论的处置；计划文本的审查无发现。修改后 `--image-wait` 与 `--image-selection` 的标准输出与标准错误均与修改前逐字节相同（53 例与 164 例） | 修改：release.md 该句注明把每份清单补足至 20 个的 run 不在其内；checker 中 `wait_case` 注释的同一说法改为该例自己的 run 在第 k 与第 k+1 份清单中恰为所给，只改两行注释，行数不变；本卡 Current evidence 的同一说法改为该例自己的 run 恰为所列，并注明填充 run 不予比对。resolver 与仓库外的变异脚本均未修改；checker 只改注释，两种模式先对 checker 自身运行的语法检查与隐藏结束码的赋值检查仍通过，而变异只改 resolver，故未重跑变异，23:00:29 行所记两轮变异的结果仍适用。22:15:32 行所记第四轮的发现与修改照当时的说法保留 |
| 2026-11-08 17:42:32 UTC | PRD-76 离线验收与精确提交 CI | 实现提交 `c31dbb7c1fa56b7ea8a387b5f7bf7f42e5e9721b`；`bash -n` resolver/checker/gh-as；`--image-state`、`--image-wait && --image`；[CI run 42504305943](https://github.com/gitmono-dev/orion2/actions/runs/42504305943) | 15 个 state fixture、53 个 wait fixture，aggregate 中 164 个 selection、53 个 wait、15 个 state fixture 均退出 0；该 SHA 唯一 main push `orion2 CI` completed/success，唯一 `pt01` job 及全部 21 步成功，前后 run list 均仅有该 run | 八条 AC 与前两项本地 Verification 已勾选。PRD-76 为 `in-progress / remote-pending`：`PIN_TOOL_ROOT`、`ORION_EXPECTED_PIN_TOOL_SHA` 与 read/variable role FD 当前未配置，故尚未写入并回读 `ORION_IMAGE_RESOLVER_TOOL_SHA`。依用户指令，未启动 Codex/Claude review |
| 2026-11-08 00:08:10 UTC | PRD-81 第七轮实现审查的处置 | 实现差异第七轮三项审查均以 medium 推理强度运行，所见差异逐字节相同：checker 的等待用例与 release.md `01a1b872-2dbc-7ab1-a816-bafb4dc59fda`、checker 的其余部分与变异 `01a1b872-819c-77d2-a6ba-f30c5d7ad73c`、计划文本 `01a1b872-d5f3-75c1-9c8d-aab1665dae1e`。00:08:10 UTC 删除各审查的临时目录与审查期间建立的 6 个空 `.tmp*` 目录，其名称另存于仓库外的列表 | 三项审查均 PASS，共提出 1 项 P3。checker 等待用例与 release.md 的审查无发现，确认 23:37:20 行所记的修改改正了上一轮的 P3：等待用例的每份清单都由 `emit` 补足至 20 个 run，release.md 该句与 `wait_case` 的注释已把比对限于该例自己的 run，两种模式的输出与修改前逐字节相同。checker 其余部分与变异的审查无发现，确认 checker 只改两行注释，新注释不改变两种模式先对 checker 自身运行的检查，23:00:29 行所记两轮变异的结果仍适用。计划文本的审查提出：23:55:00 行称各步的输出行除 clippy 报告的一行耗时外均与 23:19:01 行的门禁相同，此说不实，完整的步骤记录中构建另有耗时之差，workspace、黑盒与 integration 的记录有耗时与测试先后顺序之差，integration 的记录还含本次的 RUN_ID、临时目录名与 fixture 提交的哈希。经核对属实：门禁后核对比较的只是从各步记录摘出的行，integration 的记录另有请求标识之差。checker 其余部分与变异的审查按提示比较的也只是摘出的行，其所称只有 clippy 的耗时不同，同样只适用于这些行 | 修改：删去 23:55:00 行的这句；该行另写明 integration 各测试二进制与各 fixture 的计数、`case_counts.json` 各组的计数均与 23:19:01 行的门禁相同，二者分别有仓库外逐字节相同的 integration 计数摘录与 `case_counts.json` 副本为据。本轮只修改计划与 plan-status 的文本，checker、release.md、resolver 与仓库外的变异脚本均未修改，故未重跑两种模式、变异与完整门禁，23:55:00 行的门禁仍是本卡 Current evidence 所引的门禁；读取计划文件的 command contract 与 legacy rotation 两步由其后的文件门禁对最终文本重跑 |
| 2026-11-08 00:49:56 UTC | PRD-81 实现提交的审查与精确 CI | 实现差异审查 Codex 共 24 次，均以 medium 推理强度运行：首轮 `01a1b791-1c63-7d03-85e4-60884e3632f1`、`01a1b791-8ea7-7193-9cee-9756e76f5f57`、`01a1b791-e192-76d2-9bea-8b828d91cad0`；第二轮 `01a1b79f-e6fc-7691-9488-d236d372f341`、`01a1b7a0-3a13-75b2-ab45-7872aee3ab2e`、`01a1b7a0-8cae-7931-b826-08e2d207a0c4`、`01a1b7a0-df42-7230-bb83-b2a6b98e3514`；第三轮 `01a1b7d1-fa93-7e92-9a40-0785c1c491e1`、`01a1b7d2-50c8-71e0-9817-3dcfa26fc2cb`、`01a1b7d2-a71d-7303-8e8d-5ba94a6ad4b3`、`01a1b7d2-fd3f-7242-9139-008de9a85d57`；第四轮 `01a1b7fa-9ad8-7261-aa53-851831d01872`、`01a1b7fa-f097-7a82-b51a-858e2955bafa`、`01a1b7fb-47c5-79a0-9f3c-236490360273`；第五轮 `01a1b829-c1fb-7861-8bf8-b4235131a58f`、`01a1b82a-17f8-7953-9d1e-26350562a8a2`、`01a1b82a-6e26-7003-b2a6-3d7be8008d7f`；第六轮 `01a1b855-7c3a-7042-8047-c9fc49b60c16`、`01a1b855-d244-73d0-b7ca-7daae95eb638`、`01a1b856-296f-7281-8e4b-c4b1b297faa7`；第七轮 `01a1b872-2dbc-7ab1-a816-bafb4dc59fda`、`01a1b872-819c-77d2-a6ba-f30c5d7ad73c`、`01a1b872-d5f3-75c1-9c8d-aab1665dae1e`；第八轮 `01a1b881-b73b-70e1-b6f8-48d2f5ef618e`；[CI run 42429377397](https://github.com/gitmono-dev/orion2/actions/runs/42429377397) | 首轮分为 resolver 与 release.md、checker、计划文本三项；第二、三轮把 checker 再分为等待用例与其余部分及变异两项，共四项；resolver 自首轮起未再修改，第四至第七轮把 release.md 并入 checker 的等待用例，与 checker 的其余部分及变异、计划文本共三项，resolver 在等待与状态处理上是否仍有未被用例发现的错误由 checker 的其余部分及变异一项兼查；第八轮之前只修改了计划与 plan-status 的文本，只审查计划文本；各轮按此顺序列出。首轮 checker 的审查因输出长度上限而中止，无结论，第二轮把 checker 拆为两项重做；其余 23 次均 PASS，各轮均无 P0、P1 或 P2。首轮至第七轮依次提出 4、6、3、2、5、1、1 项 P3 与 2、1、1、1、1、0、0 个开放问题，其中 gh 是否把并发组中排队的 run 列为 `pending` 一问在首轮至第三轮各提出一次。第四轮的开放问题未记于 22:15:32 行，于此补记：checker 的其余部分与变异的审查注明它未运行 checker，其所称会存活的变异只凭阅读用例清单与自测 `select_run` 得出；该轮把此变异加入变异脚本，结果为它在新增的 older-completed-run-ignored 用例失败、只运行 `--image-selection` 时存活，见 22:15:32 行。其余各项的处置与未修改者的原因均见 20:02:53、20:31:28、21:24:07、22:15:32、23:00:29、23:37:20 与 00:08:10 行。第八轮计划文本 PASS，无发现。签名提交 `1d21214d54d40a00d0fa64f7977bded363c13773` 于 00:21:16–00:21:24 UTC 推送，其完整差异与第八轮审查所见逐字节相同；该 SHA 唯一 `orion2 CI` main push run、唯一 `pt01` job 及全部 21 个步骤均 completed/success | PRD-81 改为 done / complete，两条验收已勾选。各轮审查 ID 按各行所述于此登记；第八轮审查在 00:08:10 行之后、提交之前，CI 在提交之后，故补记于此；该审查的临时目录与其间建立的 2 个空 `.tmp*` 目录于 00:20:38 UTC 删除，其名称另存于仓库外的列表。审查沙箱无网络，CI 事实由本机 `gh` 只读查询核对：仓库外的 watcher 于 00:49:31 UTC 判定通过，其通过条件为该 SHA 只有一个 run、该 run 是 main 上 `orion2 CI` 的 push run，run 与各 job 的结论均为 success 且各步骤均成功，完成后再查一次 run 清单仍只有该 run；00:49:52–00:49:56 UTC 另以 `gh run view` 与 `gh run list --commit` 只读复核，该 SHA 只有这一个 run，其唯一 job 名为 `pt01`，21 个步骤均成功，run 创建于 00:21:26Z、更新于 00:49:21Z。CI 尚不运行 `check-release-resolvers.sh`，本卡的 fixture、变异与门禁事实均来自本地运行。本收口提交的审查与精确 CI 由下一张卡补记 |


| 2026-11-09 07:31:43 UTC | PRD-89 本地 resolver root/path 验收 | 31 项 image-record fixture；command-contract 37；fmt、clippy、workspace test/build；RUN_ID `prd-89-test-20261109t071912z` 的本地 integration、collect/check evidence | 31/31 专属 fixture、37 项命令契约通过；fmt/clippy/test/build 退出码 0；integration 33 组共 284 passed、0 failed、0 ignored；三个 RUN_ID test-infra 根均 assert-cleaned，Compose 资源与 evidence 目录已清理 | 七条 AC 与四项 Verification 完成；仅本机/隔离 test infra，无 GitHub/远端/production；本地 `main` Libra 提交，不推送 |
| 2026-11-09 07:59:01 UTC | PRD-101 本地 image-record integration aggregate | `bash -n scripts/ci/run-integration.sh`；`python3 scripts/deploy/test-image-run-record.py`；fmt、clippy、workspace test/build；RUN_ID `prd-101-test-20261109t074540z` 的本地 integration、collect/check evidence | 31/31 image-record fixture；fmt/clippy/test/build 退出码 0；integration 33 组共 284 passed、0 failed、0 ignored；`evidence ok` 与 `assert-cleaned` 通过 | 三条 AC、四项 Verification 完成；仅本机/隔离 test infra，无凭证、GitHub/远端/production 访问；artifact evidence 与临时资源已清理；本地 `main` Libra 提交，不推送 |
| 2026-11-09 09:05:14 UTC | PRD-11 本地 producer 重基线与实现启动 | 本地固定 Cargo build 命令、hash-based build ID、原子 no-overwrite sealed record、离线 fixture 与 integration aggregate | 重基线后的 AC/写集/依赖已登记；实现进行中，待 focused 与全量本地验收 | 不访问 GitHub/Actions、registry、Environment 或 production；无版本 bump、无远端 push |
| 2026-11-09 09:45:17 UTC | PRD-11 本地离线构建与 image-run record producer | 固定 `cargo build --offline --locked --release -p orion-server`；producer/resolver fixtures；35 项 command-contract；fmt、clippy、workspace test/build；RUN_ID `prd-11-test-20261109t093456z` 的本地 integration、collect/check evidence | producer 与 resolver 往返成功；实际 build ID `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`；producer fixture 7/7、resolver fixture 39/39；Cargo 门全退出 0；integration 33 组 284 passed、0 failed、0 ignored；`evidence ok`、with-run lifecycle、isolation、资源清理均通过 | 六条 AC、三项 Verification 完成；candidate/release-head 仅为本地 SHA 标签，不构成 CI/生产 provenance；无 GH/Actions/registry/production/远端访问；无版本 bump；本地提交后继续 PRD-12 重基线 |

| 2026-11-09 10:40:43 UTC | PRD-12 本地不可变 build bundle 验收 | `py_compile`、18 项 bundle fixture、实际 PRD-11 record/binary 打包与 verifier read-back、双输出目录字节比较、33 项 command-contract、Cargo 全量门、完整本地 integration 与 evidence/cleanup | build ID `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`；18/18 fixture；bundle mode 0400、28,170,240 bytes、deterministic bytes；Cargo fmt/Clippy/test/test-build 退出码 0；RUN_ID `prd-12-test-20261109t102022z` 的 33 组 integration 共 284 passed、0 failed、0 ignored，`evidence ok` 与资源清理通过 | PRD-12 八条 AC、四项 Verification 完成并设为 done/complete；只涉及本机/隔离测试环境，无 GitHub/Actions/registry/production/远端操作；无版本变更或推送 |
| 2026-11-09 11:20:50 UTC | PRD-13 本地 build bundle 运行时冒烟验收 | `py_compile`、35 项 smoke fixture、PRD-11 record/PRD-12 packager 往返、完整 `scripts/ci/run-integration.sh`、`collect-evidence.sh`/`check-evidence.sh`、command-contract 33 项、fmt/Clippy/workspace test/test-build | RUN_ID `prd-13-test-20261109t105832z`；build ID `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`；33 组、284 passed、0 failed、0 ignored；`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；`evidence ok` 与所有 RUN_ID/Compose/volume/network/extracted-binary/artifact 清理通过 | PRD-13 六条 AC、五项 Verification 均勾选并设为 done/complete；workspace test-build 的 nested no-DB build 检查通过；没有访问 GitHub/Actions/registry/production/远端或 Mega DB，无版本变更与远端推送 |
| 2026-11-09 11:55:07 UTC | PRD-59 本地测试 trust profile 与资源隔离验收 | focused config 单测；A/B isolation fixture；`production_bootstrap` anon 与双向 JWT；`scripts/ci/run-integration.sh` + collect/check evidence；command-contract 33；fmt、Clippy、workspace test/test-build | RUN_ID `prd-59-test-20261109t113404z`；33 组 284 passed、0 failed、0 ignored；`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；匿名 PUT/LIST/GET 401/403；两个有效 test-only JWT profile 双向互拒；`evidence ok`；A/B sentinel、失败清理、all RUN_ID Compose/volume/network cleanup passed；Cargo gates exit 0 | PRD-59 七条 AC、五项 Verification 均通过并设为 done/complete；只运行本机和隔离测试环境，GitHub/Actions/registry/production/远端与 Mega 数据均未访问；本地 evidence artifacts 随后清理 |
| 2026-11-09 12:27:11 UTC | PRD-32 本地合成备份完成协议与保留 | `py_compile`、17 项离线 fixture、`bash -n`、33 项 command-contract、Cargo fmt/Clippy/workspace test/test-build、完整本地 integration 与 collect/check evidence | RUN_ID `prd-32-test-20261109t120813z`；17/17 fixture；33 组、284 passed、0 failed、0 ignored；`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；`evidence ok`、with-run 成功/失败清理与 A/B isolation 通过 | PRD-32 七条 AC、五项 Verification 均完成并设为 done/complete；只使用本机与隔离测试依赖，无 GitHub/Actions/registry/production/远端/Mega 数据访问；临时 evidence、Compose、volume、network 与 Python cache 已清理；在本地 `main` Libra 提交，不推送 |
| 2026-11-09 13:33:44 UTC | PRD-36 RUN_ID 本地来源身份最终整合验收 | `bash -n`、33 项 command-contract、focused `with-run.sh` identity smoke、最终完整 `scripts/ci/run-integration.sh` + evidence、Cargo fmt/Clippy/workspace test/test-build | RUN_ID `prd-36-final2-20261109t1324z`；PostgreSQL snapshot 为 CONNECT + schema USAGE + 单表 SELECT，无 owner/superuser/role membership，INSERT/UPDATE/DDL 均 SQLSTATE 42501；RustFS policy read-back 精确为本 RUN_ID prefix 的 GET/LIST，signed GET/LIST 成功且 PUT/DELETE AccessDenied；33 组 284 passed、0 failed、0 ignored，`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4；with-run lifecycle 2 success/1 failure 与 A/B isolation 通过；`evidence ok`、`assert-cleaned.sh` 及 RUN_ID/Compose/volume/network/容器临时文件清理成功；Cargo 所有门 exit 0 | PRD-36 八条 AC、四项 Verification 完成并设为 done/complete；仅运行本机与隔离测试环境，未访问 GitHub/Actions、registry、production、远端或 Mega 数据；无 credentials 写入或版本 bump；在本地 `main` 签名提交，不推送 |
| 2026-11-09 14:04:39 UTC | PRD-60 本地合成冻结 fence 与一致性水位验收 | PRD-60 fixture 7/7、`py_compile`、33 项 command-contract、Cargo fmt/Clippy/workspace test/test-build、RUN_ID `prd-60-final-20261109t1400z` 完整本地 integration、evidence 与 cleanup | fixture 覆盖 listener/写入/janitor 准入 fence、并发 drain、全局 DB watermark、每个 attempt 的 committed sequence、超时不发布、跨 RUN_ID 拒绝与不可变快照；1 GiB 只作逻辑字节数。integration 33 组共 284 passed、0 failed、0 ignored，`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4；with-run 2 success/1 failure、A/B isolation、`evidence ok` 与 `assert-cleaned.sh` 通过，RUN_ID/Compose/volume/network 清理完成；所有 Cargo 门退出 0 | PRD-60 七条 AC、三项 Verification 完成并设为 done/complete；只运行本机与隔离测试依赖，未访问 GitHub/Actions、registry、production、远端或 Mega 数据；无正文 payload、凭据或版本变更；本地 `main` 提交、不推送 |

| 2026-11-09 15:05:13 UTC | PRD-14 本地合成加密备份与成功解冻验收 | 7 项加密 fixture、PRD-32/60 focused fixtures、33 项 command-contract、`bash -n`、文档链接、`libra diff --check`、完整本地 integration/evidence/cleanup、Cargo fmt/Clippy/workspace test/test-build | RUN_ID `prd-14-final-20261109t1454z`；manifest 只记录密文成员和 key ID；OpenSSL AES-256-CTR/PBKDF2 加独立 HMAC-SHA256，密钥临时 `0600` 文件不进入 argv，解密回读与 PRD-32 全量 checksum 通过后才解冻；wrong key/RUN_ID/member、篡改、missing/corrupt `.complete`、回读错误均保持冻结并清理；1 GiB 只作 logical bytes。integration 33 targets/284 passed/0 failed/0 ignored，`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4；with-run 2 success/1 failure、A/B isolation、`evidence ok`、六个 RUN_ID 清理检查通过 | PRD-14 七条 AC、三项 Verification 完成并设为 done/complete；只使用本机与隔离测试依赖，未访问 GitHub/Actions、registry、production、远端或 Mega 数据；无业务正文、凭据或版本变更；在本地 `main` 逐卡签名提交，不推送 |
| 2026-11-09 15:42:00 UTC | PRD-61 RUN_ID 本地失败恢复与告警事件验收 | 10 项 encrypted-backup fixtures、7 项 freeze fixtures、33 项 command-contract、`bash -n`、链接与 `libra diff --check`；RUN_ID `prd-61-final-20261109t1520z` 完整 integration/evidence/cleanup；Cargo fmt/Clippy/workspace test/test-build | 失败发生于发布前及发布后均只清理当前 backup ID；既有同 RUN_ID 完成备份与 RUN_ID B 不变；cleanup 拒绝时保持 frozen 且不发 alert。33 targets 共 284 passed、0 failed、0 ignored；`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；with-run 2 success/1 failure、A/B isolation、`evidence ok`；主及五个衍生 RUN_ID 的 `assert-cleaned.sh` 全通过 | PRD-61 五条 AC、三项 Verification 完成并设为 done/complete；仅本机与隔离测试依赖，容器镜像为预缓存 digest，未访问 GitHub/Actions、registry、production、远端或 Mega 数据；临时 artifact、RUN_ID、Compose/volume/network 与 Python cache 清理；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 16:47:01 UTC | PRD-62 RUN_ID 本地 PostgreSQL 恢复角色生命周期验收 | 本地 fixture、33 项 command-contract、`bash -n`、14/14 文档链接与 `libra diff --check`；完整 integration、collect/check evidence、六个 RUN_ID 清理检查；离线 fmt、Clippy、workspace test/test-build | 合成源行经 custom-format `pg_dump` 与实际 `pg_restore` 精确读回；admin/restore 角色受限并删除，runtime 只读 target，非 target 连接、INSERT/DDL/TEMP 均拒绝；注入失败由 EXIT cleanup 回收资源并恢复 ACL。33 targets 共 284 passed、0 failed、0 ignored；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；`evidence ok` | PRD-62 六条 AC、三项 Verification 完成并设为 done/complete；仅本机/隔离测试服务与缓存镜像，无 GitHub/Actions、registry、production、远端或 Mega 数据访问；主及五个衍生 RUN_ID 的 `assert-cleaned.sh` 通过；本地 `main` 单卡提交，不推送 |

| 2026-11-09 17:46:30 UTC | PRD-23 RUN_ID 本地合成恢复与 RTO 验收 | 1 GiB `restore-rto-smoke.py`、33 项 command-contract、`py_compile`、`bash -n`、14 项 backup-restore 相对链接、`libra diff --check`；RUN_ID `prd-23-integration-20261109t1730z` 完整 integration/evidence/cleanup；离线 nightly fmt、workspace Clippy/test/test-build | 六类无效 bundle（未知工具版本、错误 marker、缺失成员、多余成员、成员 checksum 错误、HMAC tag 错误）均在 target DB/object 创建前拒绝；实际 `pg_restore`、RustFS upload/read-back 与关系图/水位/attempt 序列核对通过，源数据未变，1 GiB 本地 RTO 35.484 秒；33 组共 284 passed、0 failed、0 ignored，`evidence ok`；主及衍生 RUN_ID 清理通过 | PRD-23 七条 AC、三项 Verification 完成并设为 done/complete；仅本机/隔离 Compose 测试服务与合成数据，不代表生产 RTO，无 GitHub/Actions、registry、production、远端或 Mega 数据访问；Python cache 与 evidence 临时目录清理；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 18:46:20 UTC | PRD-63 RUN_ID 本地维护静默与告警失败继续备份验收 | 10/10 `test_local_backup_maintenance.py`、33 项 command-contract、Python/shell syntax、17 项 backup-restore 相对链接、`libra diff --check`；RUN_ID `prd-63-final-20261109t1830z` 完整 integration/evidence/cleanup；offline nightly fmt、workspace Clippy/test/test-build | fake-clock 静默过期/TTL 边界通过；stub failure 原子发布 informational counter 与固定脱敏 reason code 后仍恰好调用 backup callback，counter publication failure 也不阻断 callback；33 组 284 passed、0 failed、0 ignored，`evidence ok`；同次 integration 中 1 GiB restore RTO 22.027 秒；主及五个派生 RUN_ID cleanup 通过 | PRD-63 八项 AC、三项 Verification 完成并设为 done/complete；不调用 systemd、Alertmanager、网络或远端，无 production 行为；临时 Python cache 与 evidence 清理；Cargo gates 通过；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 19:40:15 UTC | PRD-73 本地合成 operations 唯一选择验收 | 12/12 `test_local_operations_run_selection.py`、33 项 command-contract、`py_compile`、`bash -n`、`libra diff --check`；RUN_ID `prd-73-final-20261109t191927z` 完整 integration/evidence/cleanup；offline workspace fmt/Clippy/test/test-build | 空集、多重完全匹配、mode/source/head 错配、非正/非法 ID、非本地 origin、有界快照耗尽均拒绝；唯一本地 component/final 记录返回正 ID；33 组 284 passed、0 failed、0 ignored，`evidence ok`；1 GiB local restore RTO 35.636 秒；主及五个派生 RUN_ID cleanup 通过 | PRD-73 八项 AC、三项 Verification 完成并设为 done/complete；纯内存合成记录，仅本机/隔离测试环境；未访问 GitHub/Actions、network、registry、production 或远端；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 20:36:49 UTC | PRD-77 本地 operations completed-success 与记录一致性验收 | 15/15 `test_local_operations_record.py`、12/12 PRD-73 selector、12/12 PRD-82 wait、32 项 command-contract、`py_compile`、`bash -n`、`libra diff --check`；RUN_ID `prd-77-final-20261109t2015z` 完整 integration/evidence/cleanup；offline workspace fmt/Clippy/test/test-build | completed/success 唯一本地记录返回原 operation ID；queued/running、failure/cancelled、缺失 source/head、source/head 错配、重复 ID、非法 ID、非本地 origin、malformed title 与有界耗尽均拒绝。33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB 本地 restore RTO 35.139 秒；主与五个派生 RUN_ID cleanup 通过 | PRD-77 八项 AC 与三项 Verification 完成并设为 done/complete；纯内存合成记录和本机隔离测试，无外部服务、GitHub/Actions、production 或远端操作；本地 `main` 单卡签名提交，不推送 |

| 2026-11-09 21:07:46 UTC | PRD-90 本地 operations fixture 同 root helper 绑定验收 | 7/7 `test_local_operations_root.py`、15/15 `test_local_operations_record.py`、12/12 selector、12/12 wait、32 项 command-contract、`py_compile`、`bash -n`、`libra diff --check`；RUN_ID `prd-90-final-20261109t2047z` 完整 integration/evidence/cleanup；offline workspace fmt/Clippy/test/test-build | hostile CWD 同名 helper 未被加载；同 root 绝对 helper 字节读取与 SHA-256 对应；missing/non-regular/symlink helper、entrypoint symlink 与 symlink parent 均拒绝。33 组 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4；1 GiB 本地 restore RTO 32.528 秒；主及五个派生 RUN_ID cleanup 通过 | PRD-90 七项 AC 与三项 Verification 完成并设为 done/complete；仅本地临时 root 与隔离测试环境，无外部服务、GitHub/Actions、production 或远端操作；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 21:33:01 UTC | PRD-102 本地 operations fixtures aggregate 验收 | 4/4 aggregate fixture；selector 12/12、wait 12/12、record 15/15、root 7/7；plan command-contract 32 项、`py_compile`、`bash -n`、`libra diff --check`；RUN_ID `prd-102-final-20261109t2112z` 完整 integration、evidence、cleanup；workspace fmt/Clippy/test/test-build | 固定顺序的四个子进程各自报告结果；注入子 fixture 退出码 23 后其余子组仍运行且 aggregate 返回 1；33 组 integration 共 284 passed、0 failed、0 ignored，`evidence ok`；1 GiB 本地 restore RTO 31.434 秒；主及五个派生 RUN_ID cleanup 全通过。Cargo fmt、Clippy、`.env.test` workspace tests、test-target build 均退出 0 | PRD-102 三条 AC 与三项 Verification 完成并设为 done/complete；仅本机与隔离测试依赖，不代表生产行为；无 GitHub/Actions、network、registry、production、远端或外部服务访问；生成 evidence、RUN_ID/Compose 资源及 Python cache 已清理；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 22:07:33 UTC | PRD-96 本地 operations fixture 固定根与 source SHA-256 读回验收 | 13/13 fixed-root、aggregate 4/4、selector 12/12、wait 12/12、record 15/15、PRD-90 root 7/7；31 项 command-contract、`py_compile`、`bash -n`、`libra diff --check`；RUN_ID `prd-96-final-20261109t2147z` 完整 integration/evidence/cleanup；workspace fmt/Clippy/test/test-build | 本地 root 与 source 必须 canonical、regular、non-symlink；SHA-256 record 用 exclusive create、`0600` 写入且读回一致，source 变更、symlink、malformed record 与 hostile CWD 均拒绝。33 组 integration 为 284 passed、0 failed、0 ignored，`evidence ok`；1 GiB 本地 restore RTO 34.329 秒；主与五个派生 RUN_ID cleanup 全通过。Cargo fmt、Clippy、`.env.test` workspace tests、test-target build 均退出 0 | PRD-96 四条 AC 与三项 Verification 完成并设为 done/complete；仅本机合成 source record 和隔离测试服务，不代表生产行为；无 GitHub/Actions、network、registry、production、远端或外部服务访问；临时 evidence、RUN_ID/Compose 资源及 Python cache 已清理；本地 `main` 单卡签名提交，不推送 |
| 2026-11-09 22:52:58 UTC | PRD-28 本地备份排程、RPO、timestamp 与 age/failure event 验收 | 12/12 `test_local_backup_schedule.py` 连续两轮通过、30 项 command-contract、Python syntax、`bash -n`、`libra diff --check`；RUN_ID `prd-28-final2-20261109t2240z` 完整 integration/evidence/cleanup；offline workspace fmt/Clippy/test/test-build | fake-clock 验证 12h schedule、900s jitter 上限、persistent catch-up 与 RPO、RUN_ID 临时 timestamp 原子替换/0600/readback、20h 严格年龄边界、age/failure 固定脱敏事件；33 组 integration 共 284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB local restore RTO 27.064 秒；主与五个派生 RUN_ID cleanup 全通过。Cargo fmt、Clippy、`.env.test` workspace tests、test-target build 均退出 0 | PRD-28 五条 AC 与三项 Verification 完成并设为 done/complete；未安装 host timer 或访问 GitHub/Actions、network、registry、production、远端或外部服务；RUN_ID evidence、Compose 资源与生成 Python cache 已清理；本地 `main` 单卡签名提交，不推送 |

## 完成判据

- [ ] 所有任务卡满足 `G-*`，粒度审计表已填。
- [ ] 所有非 `DEFER-*` 任务为 `Lifecycle=done` 且 `Acceptance=complete`。
- [ ] 每张卡的 `Verification` 已运行，结果写在「实施证据汇总」。
- [ ] 收口全量已在本机/隔离测试环境运行：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。适用的 ignored 集成测试由本地 `scripts/ci/run-integration.sh` 证明 `passed >= 1` 且 `failed = 0`；不依赖 GitHub Actions。
- [ ] 全量或集成暴露的失败已修复，或已用基线复现登记为既有失败。
- [ ] 必要的 API、运维文档和 snapshot 已更新。
- [ ] 每张卡的 `Rollback mode` 已验证，或写明为何不能在本环境验证。
- [x] 后续 Codex/Claude review 已取消（2026-11-09 执行期指令）；本项不作为完成门。
- [ ] 本计划未新建证据目录或证据文件。
- [ ] `plan-long.md` 与 `plan-status.md` 已同步。
- [ ] 新 DB/object namespace 的回滚与恢复证据针对该 namespace，而不是只证明空库能启动。
- [ ] staging 与生产切换使用同一候选 digest/candidate SHA/deployment_sha，生产切换有非测试 caller 与首次回滚证据。

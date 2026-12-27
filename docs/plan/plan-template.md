# orion2 计划模板

本文是 `docs/plan/` 下新建计划的标准模板。新计划应复制本文件结构，替换 `<...>` 占位符，并删除不适用的说明性文字。强制章节不得删除；不适用时写 `N/A` 和原因。

**模板版本:** `v2.16-orion`（2026-12-27 07:20:33 UTC 修订，生效时间待定。将并行优先排程列为强制编制原则，按依赖图滚动派卡，保留串行合入、终审与发布门。）

**历史版本 — v2.15-orion**（2026-12-26 09:01:14 UTC 起生效；相对 `v2.14-orion` 在 ER-05、ER-12 与「发布分组与并发窗口」新增「多 Agent 并行开发与预审编排协议」：同 Session Agent 优先调度、仓库外隔离沙箱与独立复验、普通卡 10 轮并行双预审上限与 **`P0 == 0` 强制延期清零底线（`P0-EXTENSION`）**、单卡原子提交叠加按 Wave 批次重型实机验证与终审，以及编排卫生与仅本地签名提交红线。）

**历史版本 — v2.14-orion**（2026-10-27 06:13:27 UTC 起生效）

本版对齐 Libra [`docs/development/plan/plan-template.md`](../../../libra/docs/development/plan/plan-template.md) `v2.14`（2026-10-08）。治理结构、任务卡字段、`G-*` / `ER-*` / `GC-*` 编号、UTC 时钟时间、`plan-status.md` 单视图，以及「新计划不得另建证据目录」采用该版。orion2 不是 Libra CLI，下列专有项不照搬，并在对应条款写成 orion2 口径：

- 全量测试不用 `cargo nextest`，也不加载 `.env.live-test`。静态门是 `cargo fmt --all --check` 与 `cargo clippy --workspace --all-targets -- -D warnings`。全量测试门是 `cargo test --workspace` 与 `cargo build --workspace --tests`。需要 PostgreSQL 或 RustFS 的用例保持 `#[ignore = "requires test infrastructure"]`，由 `scripts/ci/run-integration.sh` 在 CI 里跑，不得把 skip 当成通过。
- 没有 `install.sh` / `compat_version_surface_sync` / Cloudflare `release.yml`。workspace `publish = false`。容器镜像只由稳定 tag `v<major>.<minor>.<patch>` 触发的 `.github/workflows/release.yml` 发布，与 mega2、megaui 同版本，见 ER-08。会推送的实现卡默认 `Version increment = N/A`，不每卡 `patch + 1`。`Cargo.lock` 只在依赖变化时由 Cargo 刷新，禁止手改。推送 `main` 触发 `.github/workflows/ci.yml`（显示名 `orion2 CI`），该结果是 D 组。
- 没有 `LBR-*`、`docs/commands/`、`COMPATIBILITY.md` 或 `../libra-backend`。公开契约的事实源是 `crates/orion-contracts`。用户可见说明在 `docs/api/` 与 `docs/operations/`。
- 数据库是 orion2 自有 PostgreSQL，forward-only。不迁移 Mega 历史库，不把 down migration 当作默认恢复。GC-13 按此改写，不使用 Libra 的 `GlobalConfig` / `SystemConfig`。
- 版本管理是 Libra。`.gitignore` 与 `.libraignore` 必须同步，见 GC-14。

**历史版本 — v1**（2026-09-12）：参照当时的 monoengine 模板，外加 Libra 忽略档规则。`plan-20260912.md` 至 `plan-20260915.md` 按 v1 成稿。其中 PT-01 至 PT-03 已实现，证据留在 `docs/plan/evidence/`。该目录是历史事实，不回删。v2 新计划不得再往里面追加文件。

### 模板版本与迁移政策

- 本版生效之后新建的计划必须整份符合本模板。
- 生效前成稿的计划按增量迁移：只有本次被新增或做规范性修改的任务卡需要满足本版 `G-*` 与新增字段。未触碰的卡保持原样。
- 存量 `docs/plan/evidence/` 不回改。之后为这些旧计划补记验收时，新内容写入该计划正文，不再新建证据文件。
- 把一份 v1 计划整份迁到本模板是独立工作，必须单独立卡，不得夹进实现卡。
- `plan-20260915.md` 已由 `plan-20261027-basic-control-plane.md` 关闭并取代。不得再按该文件派工。

## 使用规则

- 日期计划命名为 `plan-YYYYMMDD.md`，或 `plan-YYYYMMDD-<word>[-<word>]{0,4}.md`。`<word>` 是 `[a-z]+`，1 至 5 个词，用单个 `-` 连接。不带后缀的文件名仍然合法。同一天可以有多份后缀不同的计划。
- **更新时间（强制）：** 状态推进、`plan-status.md` 快照和「修订历史」新行使用 `YYYY-MM-DD HH:MM:SS UTC`。已经写下的纯日期保持原样。
- **计划执行状况单一视图（强制）：** [`plan-status.md`](plan-status.md) 按任务卡汇总状态，并登记 `DEFER-*` 与跨计划 `DEP-*`。推进一张卡时必须在同一变更中更新它。新建计划必须在「计划一览」登记一行。冲突时以任务卡的 `Lifecycle` / `Acceptance` 与 `plan-long.md` 交叉核对。
- **证据只写入计划文件（强制）：** 不得为新计划新建 `evidence/`、`baseline/`、`scratch/` 或评审目录，也不得新建 JUnit、哈希清单、截图或日志摘录文件。测试计数、SHA-256、`RUN_ID`、CI URL 与门结果写入该计划的「实施证据汇总」或该卡的 `Current evidence` / `Verification`。过长输出收成表格或计数。仓库外的 CI URL 只引用，不另存一份。`artifacts/pt01/<RUN_ID>/` 是被忽略的 CI 运行产物，不是计划证据文件；需要留存的计数写入计划正文。
- **终止链末端的 D 组：** 纯文档记账的最终登记提交，其 CI 只能在推送后观察。允许不在该提交自身登记。SHA、run ID、结论和观察时间由下一次 `plan-status.md` 例行同步补记。该补记搭车既有同步。若到下一工作日仍无例行同步，操作者写一笔计划状态例行同步提交来补记。该提交只维护 `plan-status.md`，不属于本计划终止链，也不重启终止链。采用此例外的计划必须在执行前把协议写进正文。
- 长期能力只写入 `plan-long.md`。日期计划可以链接 `PT-*`，不得把路线图复制成第二份任务表。
- 事实以当前 checkout 的源码、测试和配置为准。计划正文不能宣称功能已完成。
- 每张卡必须能独立执行：范围、依赖、写集、验收和命令都明确，并满足全部 `G-*`。
- 公开 HTTP、WebSocket、SSE、JWT、schema、object key、配置或部署行为变更，必须同卡更新契约、文档和测试。
- 新服务使用独立 PostgreSQL。不迁移、不双读、不双写、不回填 Mega 历史数据。
- build log 只以对象存储为持久真相。本地文件只能做测试 double 或进程内暂存。
- 生产路径不得新增未说明的 `unwrap()`、`expect()` 或 `panic!()`。不可失败的不变量必须写 `// INVARIANT:`，并在验收里说明。
- secret、JWT、presigned URL、VM IP 和用户数据不得进入计划正文或证据摘要。

### 仓库版本管理

本仓库由 Libra 管理。不得因为存在 `.git` 就改用 Git 操作本仓库。命令以本机 `libra <cmd> --help` 为准，不得臆造子命令。只读外部 Git 仓库仍用该仓库自己的工具。

提交使用 `libra add <路径>` 然后 `libra commit -s -m "..."`。禁止 `libra commit -a`。一次提交只用一个 `-m` 或 `-F`。

`.gitignore` 与 `.libraignore` 的有效规则、顺序和 `!` 例外必须一致。可以保留各自注释和空行。新增、修改、删除忽略项时两份一起改。已跟踪文件不会因新忽略规则自动退出，须用 Libra 支持的方式另行处理并保留本地数据。

### 规范性 ID 与术语

正文引用规范时用具体 ID，例如「按 G-03 拆卡」。

| 前缀 | 含义 | 定义位置 |
|---|---|---|
| `ER-*` | 执行检查 | 「执行检查必备需求」 |
| `GC-*` | 全局工程约束 | 「全局工程约束」 |
| `G-*` | 任务卡粒度 | 「任务卡粒度规则」 |
| `ADR-*` | 已决议设计决策 | 「已决议设计决策」 |
| `GAP-*` | 事实基线缺口 | 「当前缺口」 |
| `DEP-*` | 依赖登记 | 「依赖登记表」 |
| `REL-*` | 发布分组 | 「发布分组与并发窗口」 |
| `EX-*` | 规则 waiver | 「字段全局默认与例外」 |
| `FIX-*` | 执行期越界修复卡 | 对应 Phase 末尾 |
| `DEFER-*` | 延后项 | 「非目标与延后项」 |
| `M*` | 里程碑 | 「里程碑验收与回滚」 |
| `PT-*` | `plan-long.md` 的长期能力 | `plan-long.md` |

术语：

- **行为轴：** 一个可独立恢复、对外语义自洽的变化。
- **落点：** 一个具体目录，或一组同名文档。`src/`、`crates/`、`docs/`、仓库根不算一个落点。
- **写集：** **I** 是实现写集，决定能否并发。**R** 是发布写集，当前为依赖变化时的 `Cargo.lock`。**C** 是计划级发布顺序，不进任务卡字段。
- **发布切片：** 一次独立 review、验收、提交和推送。推送 `main` 后的 `orion2 CI` 是 D 组。默认不打版本 tag。
- **focused 测试：** 本卡 A 组命令，加上 `Verification` 里的指定用例。
- **全量测试：** `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。fmt 与 clippy 是静态门，任何会推送的卡都要跑。`cargo test --workspace` 不启动 Docker。
- **恢复模式：** `revert` / `forward-only` / `compensating` / `immutable-release` 之一。

## 标题

`# <主题>计划（<YYYY-MM-DD>）`

## 文档职责

本文解决 `<问题>`。交付 `<可验收结果>`。本文只规划任务，不宣称实现完成。

### 适用范围

- `<命令、crate、API>`
- `<存储、schema、协议>`
- `<测试、文档、CI>`

### 非目标

- `<不做的能力>`
- `<交给其它计划的范围>`

### 成功定义

- `<系统行为>`
- `<机器接口>`
- `<测试与 CI 证据>`
- `<何时可标记完成>`

## 事实基线

> 行号在开工当天刷新。过期锚点只作线索。

| 类别 | 当前事实 | 证据 |
|---|---|---|
| workspace | `<Cargo.toml members>` | `<Cargo.toml:line>` |
| server 入口 | `<orion-server 或缺口>` | `<file:line>` |
| scheduler 入口 | `<orion-scheduler 或缺口>` | `<file:line>` |
| 协议 | `<HTTP/WS/SSE/JWT>` | `<file:line>` |
| 数据 | `<PostgreSQL schema>` | `<file:line>` |
| object storage | `<bucket/prefix/adapter>` | `<file:line>` |
| 配置 | `<env/config>` | `<file:line>` |
| 测试 | `<target>` | `<file:line>` |
| 外部参照 | `<mega2 / megaui / 旧 Mega 的路径与日期>` | `<path + date>` |

### 当前缺口

| ID | 缺口 | 影响 | 证据 | 计划动作 |
|---|---|---|---|---|
| GAP-01 | `<问题>` | `<影响>` | `<file:line>` | `<任务 ID>` |

## 与其它计划的关系

| 计划/文档 | 关系 | 本计划处理 |
|---|---|---|
| `plan-long.md` | `<PT-*>` | `<链接或更新状态>` |
| `plan-YYYYMMDD[-words].md` | `<前置 / 取代 / 已关闭>` | `<复用、不重做或关闭>` |

## 评审结论与修订记录

成稿前按下列维度自审。有阻断项时先改计划。

| 维度 | 结论 | 修订动作 |
|---|---|---|
| 合理性 | `<是否值得做>` | `<调整>` |
| 可行性 | `<能否交付>` | `<调整>` |
| 任务卡粒度 | `<是否有多轴、L/XL、碎片卡>` | `<按 G-* 调整>` |
| 依赖与顺序 | `<DAG 是否无环>` | `<调整>` |
| 完整性 | `<测试、文档、回滚>` | `<调整>` |
| 安全性 | `<JWT、secret、路径>` | `<调整>` |
| 功能正确性 | `<状态机与失败路径>` | `<调整>` |
| 接口兼容 | `<orion.v1>` | `<调整>` |
| 数据流与控制流 | `<事务、幂等、lease>` | `<调整>` |
| 性能与容量 | `<上限>` | `<调整>` |
| 可靠性与容错 | `<重启、重试>` | `<调整>` |
| 可维护性 | `<事实源>` | `<调整>` |

### 修订历史

| 时间 | 触发 | 变更内容 | 原卡 → 新卡 | 受影响的引用 |
|---|---|---|---|---|
| `<YYYY-MM-DD HH:MM:SS UTC>` | `<初稿 / 自审>` | `<修改>` | `<ID> → <ID>` | `<依赖、矩阵、里程碑>` |

## 已决议设计决策

偏离本节必须先改计划。

### ADR-<PREFIX>-01: <标题>

- **Status:** Accepted
- **Context:** `<背景>`
- **Decision:** `<决定>`
- **Alternatives considered:** `<放弃的方案>`
- **Consequences:** `<约束与后续>`
- **Revisit when:** `<何时重审>`

固定架构：新 DB、无历史迁移、orion2 拥有 image catalog 与 presign、日志只在对象存储、MegaUI 将来只做 BFF、短效 service JWT、scheduler 只接受私网。mTLS 是加固选项，不是默认。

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

   **D 组：** `.github/workflows/ci.yml` 在该提交的 `push` 到 `main` 或对应 PR 上的 `pt01` job。用 `gh run list --repo gitmono-dev/orion2` 与 `gh run view` 取 URL、`conclusion` 和 `headSha`。D 失败前滚修复，不改写已推送提交。没有远端权限时停在 `remote-pending`，不得标 `complete`。推送发布 tag 的 `release` 卡，D 组另含 `release.yml` 在该 tag 上的 `release-gate`、`build` 与 `publish`。

5. **ER-05 review：** 本地验收后 review。P0/P1 必须关闭并重跑受影响的门。只有明确 `PASS` 才能继续推送。P2 可由具名的人书面接受。采用多 Agent 并行双预审时，遵循「发布分组与并发窗口」下「多 Agent 并行开发与预审编排协议」的收敛底线：普通卡默认上限 **10 轮**并强制 **`P0 == 0` 延期清零（`P0-EXTENSION`）**，第 10 轮及之后只要仍存在 `P0 > 0`（或缺失可解析 P0 计数，fail-closed）必须自动继续直至 `P0 == 0`，确认 `P0 == 0` 并修复剩余 P1/P2、独立复验通过后即可收口，提前双 `PASS` 则立即通过。
6. **ER-06 文档与兼容：** 公开行为同卡更新 `docs/api/`、`docs/operations/`、OpenAPI snapshot 与 fixture。不要求 Libra 命令文档或网站仓库。每张卡的 `Docs and compatibility impact` 要么列出文件，要么写 `N/A` 和理由。这些同卡文档门不计入 G-03 上限。
7. **ER-07 Libra 提交：** `libra add <路径>`，然后 `libra commit -s -m`。先读 `libra config get commit.gpgSign`。值为 `true` 时必须检查 `gpgsig`，即使 `vault.signing=false`。值为 `false` 时不检查 `gpgsig`，即使 `vault.signing=true`。未设置时再读 `vault.signing`，只有它开启才检查 `gpgsig`。没有 `EX-*` 豁免 `ER-07 签名要求` 时，无论是否检查 `gpgsig`，都必须有 `Signed-off-by`。禁止 `commit -a`。
8. **ER-08 版本与发布：** 权威版本是根 `Cargo.toml` 的 `workspace.package.version`。会推送的实现卡使用 `Version increment = N/A`，`Release write set` 只在 `Cargo.lock` 实际变化时包含该文件。不得为了对齐 Libra 而每卡 `patch + 1` 或调用 `gh release create`。容器镜像经三仓同版本发布：mega2、megaui 与 orion2 在各自最新质量门为绿的 `main` HEAD 上推送同名标注 tag `v<major>.<minor>.<patch>`，由 `release.yml` 的 `release-gate` 核对后构建。orion2 是私有仓库，另两仓的门禁看不到它，发布者必须在推送任何 tag 前自行确认 `orion2 CI` 为绿。步骤见 [`docs/operations/release.md`](../operations/release.md)。镜像或 scheduler bundle 的发布必须是 `Task type = release` 的卡，由它把 `workspace.package.version` 改为发布版本，并写明 manifest digest 或 checksum、tag，以及用新版本前滚的恢复方式。`family child` 与 `no-release` 的 `Release write set` 为 `N/A`。`no-release` 的「不推送」指不触发发布面 tag 或 artifact；文档提交仍可进入 `main`，除非卡内写明不推送。
9. **ER-09 push 失败：** 非 fast-forward 先合并再重新验收。认证或网络失败不盲目重试。
10. **ER-10 有界重试：** 确定性错误不重试。修复若超出本卡行为轴，新建 `FIX-*` 并把当前卡设为 `blocked`。暂时性错误默认最多 5 次、合计不超过 30 分钟。超预算后 `blocked`。
11. **ER-11 证据卫生：** 不保存 secret、JWT、presigned URL、未脱敏 payload 或私有绝对路径。
12. **ER-12 串行发布：** 实现阶段只有 I 写集不相交的卡可以并行。进入提交和推送时由单一发布者串行执行。禁止多个 Agent 同时推 `main`。多 Agent 并行实现、双预审与按 Wave 批次合并重型实机/集成验证的执行规程，见「发布分组与并发窗口」下的「多 Agent 并行开发与预审编排协议」。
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

**并行优先排程（强制）**

- 编制计划时先画卡级依赖图（DAG），优先拆出并冻结公共契约，让独立实现、测试夹具和文档可同时启动。只为必需的上游产物、实现写集（I）冲突或强制安全与验收门加边。I 相交先拆分写集，仍相交时按 G-10 仅在冲突卡之间添加最少的顺序边或归并到唯一集成卡。不得按编号、阶段或 Wave 整批等待。
- 按可启动顺序排卡，优先安排能解锁更多下游的卡和关键路径上的卡。前置产物已核验、开工门通过且写集无冲突即派发。主控预留独立评审和终审资源，在授权、算力、内存与隔离环境上限内尽量填满执行槽位。每次交接、阻塞或槽位释放后立即重算就绪队列并补派。
- 写明首批可派卡 `<ID 列表>`、预计峰值并行数 `<并行执行的卡数及资源依据>` 和关键路径 `<ID 链>`。逐卡填写并行排程表，每条串行边都要说明原因。若只能串行，列明具体限制及解除条件。

| 卡 ID | 直接前置与开工判据 | 实现写集与不可并行原因 | 可并行卡 | 负责人及 Agent 类型 | 交接产物与解锁卡 |
|---|---|---|---|---|---|
| `<ID>` | `<卡/DEP/门或无>` | `<I、冲突卡或无冲突>` | `<ID 列表或无>` | `<负责人、外部 Agent 或 subagent>` | `<可复验快照、证据、下游 ID>` |

### 依赖登记表

| ID | 方向 | 类型 | 对象 | Owner | 可用判据 | 失败策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付库 | `<orion-db / orion-logs / orion-contracts>` | orion2 maintainer | `<命令>` | 先修库，不在本计划复制 |
| DEP-02 | incoming | 基础设施 | PostgreSQL + RustFS | orion2 maintainer | `scripts/test-infra/check-ready.sh` | 集成测试 `blocked` |
| DEP-03 | incoming | 外部 | mega2 / megaui | 各仓库 maintainer | 本计划不改这两个仓库 | 不阻塞，除非卡内写明要改 |

### 发布分组与并发窗口

| ID | 成员 | 发布点 | 窗口内禁止 | 失败时 |
|---|---|---|---|---|
| `<REL-* 或 N/A>` | `<卡>` | `<卡>` | `<内容>` | `<逆序恢复>` |

发布者是 orion2 repository maintainer。同一时刻只有一张卡处于已提交未推送或已推送未取得 D 组结论的状态。

#### 多 Agent 并行开发与预审编排协议

多卡并行计划必须遵循上述排程原则，可按以下五项规程组织 Agent 舰队与双预审流水线，作为 `ER-05` / `ER-12` / `G-10` 的操作细则（不削弱 fmt / clippy / workspace 测试 / `orion2 CI` 要求）：

1. **角色分层与同 Session Agent 优先调度（Rex-First）：**
   - **主控协调者 / 单一发布者：** 独占主工作区的串行合入、精确签名提交、索引更新与发布窗口权；负责批拆任务、独立复验与产物落盘，禁止并行 Agent 直接写主工作区。
   - **并行实现与修复舰队（Fleet Agents）：** 优先调度同 Session 获准使用的外部 Agent 槽位（例如 Pi / Grok / Hermes / OpenCode 等）承担多卡并行实现、预加固与预审意见修复；外部槽位不足或不可用时，立即启动获准的内建子 Agent（subagent）补位，每张在执行的卡由一名 Agent 独占写集。
   - **独立并行双预审槽位（Dual Pre-Review Slots）：** 每张卡合入前由相互独立、不同模型/工具的双方审查者（如多路并发 Codex + Claude 槽位）对同一隔离评审载荷并发执行预审；同时预留至少 1 路独立串行槽位（如 `Slot 0`）专用于合入后终审与实机 `ER-05`，避免与大批量并行预审相互阻塞。
2. **隔离沙箱、写集互斥与独立复验落盘：**
   - 所有并行实现、修复与双预审必须在**仓库外隔离沙箱**（如 `/tmp/<plan>-orch/` 下按批次隔离的工作目录）中基于不可变基线快照执行；严禁多个并行 Agent 共写同一目录或直接修改主工作区。
   - 就绪且 `Implementation write set` 互不相交（G-10）的卡可跨 Wave 并行。只对必要的依赖链或写集冲突段顺序执行，每卡交接独立快照，分支一旦解锁即可交给不同 Agent。
   - 并行 Agent 只交付沙箱产物与结构化完成哨兵（`.md` + `.done`），**不得直接执行主分支提交**；必须由主控协调者独立复验（`fmt`/`clippy`/隔离单测、严格写集边界、双忽略档一致性、零临时残留与禁止静默跳过）全部通过后，再安装至标准预加固与批次目录供预审或串行合入。
3. **预审轮次上限与 `P0 == 0` 强制延期底线：**
   - 普通任务卡的并行双预审默认收敛上限为 **10 轮**（计划或用户另有授权的高风险卡可另设更高上限）。
   - **`P0 == 0` 硬底线（`P0-EXTENSION`）：** 当达到第 10 轮及之后任一轮时，若任一审查者仍报告 **`P0 > 0`**（或缺失可解析的 `P0` 计数，按 fail-closed 视为未清零），预审**必须自动延期继续**，直至双方均确认 **`P0 == 0`**。
   - **达限收口条件：** 一旦在 `≥ 第 10 轮` 确认 **`P0 == 0`**，完成该轮剩余 P1/P2 修复并通过主控独立测试、静态/构建门与写集复核后，即可定稿收敛（记为 `R10-Final` / `R<N>-Final`）并进入串行合入队列；第 10 轮前提前达成双方 `PASS`（`P0=0`、`P1=0`）则立即提前收口。
4. **单卡原子提交 + 按 Wave 批次实机验证与终审：**
   - **单卡原子提交：** 合入主分支前每张卡均须独立通过自身适用静态门、严格写集守卫与隔离单元测试（`ER-04` A/B 门），并以单卡精确签名提交落入历史（`ER-07` / `GC-12`）。
   - **按 Wave 批次合并重型实机验证与终审：** 耗时较长的重型实机联调、PostgreSQL/RustFS `--ignored` 集成测试栈冒烟与合入后终审 `ER-05`，可在计划预划定的 **Wave 批次末端节点（Wave Tip）** 对该 Wave 全部已合入卡片的组合最终树统一执行一次完整实机验证与终审；若 Wave 验证或终审失败，只冻结受影响卡（尚未定位时取该 Wave 全部卡）、其直接与间接下游及相关集成、发布窗口，直至修复并复验通过。独立卡可继续隔离开发和预审。批次验证须保留全部必需门，不替代收口全量与 D 组 CI。
5. **编排卫生、活性核验与本地提交红线：**
   - 隔离测试使用独立 `0700` 权限临时 `HOME`/`TMPDIR` 与独立 `RUN_ID` 隔离库/桶、禁用缓存/字节码残留、严禁将基础设施缺失或 skip 记作通过。
   - 向外部终端/会话 Agent 派发任务后必须现场核验活性（确认已进入运行态、未退回空 shell 或停留在登录确认页），禁止盲目轮询，优先采用事件通知或固定周期巡检汇报进度。
   - 除非进入已授权的正式推送/发布窗口，并行编排阶段**只做精确本地签名提交，严禁自动 `push`、打 `tag` 或触发外部发布**。

### Phase 0: <基线>

- `<入口条件>`

**退出条件:**

- `<判据>`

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
| 幽灵验收 | 过滤器匹配 0 个测试却退出 0。命令必须点名已有 `--test` target，并要求 `passed >= 1` |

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
| EX-01 | `<ID>` | `<规则>` | `<补偿>` | `<人>` | `<Rn>` | `<位置>` | `<期限>` |

#### 任务卡粒度审计表

| 任务 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| `<ID>` | `<type>` | `<轴>` | `<恢复>` | `yes` | `yes` | `<n/8>` | `<n/8>` | `<n>/<n>` | `<S/M>` | `<deps>` | `<关系>` | `<boundary>` | `<ID 或 N/A>` | `<EX 或 N/A>` |

### Task <ID>: <标题>

**Task type:** `<implementation | migration | removal | spike | audit | docs | release | handoff>`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** `<一个行为轴>`

**Out of scope:** `<不做的事，以及由谁承接>`

**Current evidence:**

| 事实 | 证据 |
|---|---|
| `<缺口>` | `<file:line>` |

**Acceptance criteria:**

- [ ] `<可观察判据>`

**Verification:**

- [ ] `<可复制命令>`

**Full-suite trigger:** `<none | T-n: 理由 | N/A>`

**Dependencies:** `<none | TASK-ID | DEP-ID>`

**Deliverables:** `<docs/audit/spike/handoff 必填；代码卡 N/A>`

**Implementation write set:** `<目录或文件>`

**Release write set:** `<Inherited | N/A | Cargo.lock>`

**Files likely touched:** `<估计>`

**Docs and compatibility impact:** `<文件或 N/A + 理由>`

**Rollback mode:** `<revert | forward-only | compensating | immutable-release>`

**Migration and rollback:** `<N/A 或前滚步骤>`

**Security and privacy:** `<Inherited 或具体约束>`

**Performance budget:** `<Inherited 或具体上限>`

**Estimated scope:** `<S | M | L-exception:EX-n>`

**Version increment:** `<N/A | patch | minor | major>`

**Release boundary:** `<independent | family child of REL-n | family release point of REL-n | no-release>`

**C/D coverage from:** `<self | TASK-ID>`

**Granularity:** `type=<...>; axis=<...>; recovery=<...>; complete=yes; self-contained=yes; AC=<n>/<max>; VER=<n>/<max>; landing=<n>; prod-files=<n>; scope=<S|M>; deps=<...>; writeset=<...>; release=<...>; split-from=<N/A>; exception=<N/A>`

## 测试矩阵

| 类别 | 必须覆盖 | Target / command |
|---|---|---|
| 契约 | `<DTO、OpenAPI、拒绝样本>` | `cargo test -p orion-contracts` |
| 数据 | `<事务、幂等、隔离>` | `cargo test -p orion-db --test <name> -- --ignored` |
| 日志 | `<chunk、cursor、失败>` | `cargo test -p orion-logs --test <name> -- --ignored` |
| 控制面 | `<HTTP、WS、SSE>` | `cargo test -p orion-server --test <name> -- --ignored` |
| 安全 | `<JWT、lease、路径>` | `<上表中的拒绝用例>` |
| 性能 | `<body、队列、页大小>` | `<断言或 N/A>` |

执行阶段只跑与本卡相关的行。整表由收口全量加上 CI integration 覆盖。

## 追溯表

| 任务 | 来源/证据 | orion2 落点 | 文档 | 指定测试 |
|---|---|---|---|---|
| `<ID>` | `<file:line>` | `<crate>` | `<docs/... 或 N/A>` | `<target>` |

## 里程碑验收与回滚

| 里程碑 | 完成条件 | 发布/证据 | 回滚或前滚 |
|---|---|---|---|
| M0 | `<基线>` | `<文档>` | `revert` |

### 故障恢复矩阵

| 故障点 | 可接受残留 | 恢复动作 | 禁止结果 |
|---|---|---|---|
| `<点>` | `<残留>` | `<动作>` | `<禁止>` |

## 风险登记

| 风险 | 影响 | 缓解 | 任务 |
|---|---|---|---|
| `<风险>` | `<高/中/低>` | `<办法>` | `<ID>` |

## 性能与容量摘要

| 操作 | 单次成本 | 累积成本 | 预算/上限 | 验证 |
|---|---|---|---|---|
| `<操作>` | `<O(...)>` | `<O(...)>` | `<阈值>` | `<测试>` |

## 兼容与文档收口

- [ ] `docs/api/` 已同步，或写 `N/A`。
- [ ] `docs/operations/` 已同步，或写 `N/A`。
- [ ] OpenAPI 与 JSON Schema snapshot 已同步，或写 `N/A`。
- [ ] `plan-long.md` 与 `plan-status.md` 已同步，或写 `N/A`。
- [ ] `.gitignore` 与 `.libraignore` 无新增差异，或已同批更新。

## Codex review log

Result 只允许 `PASS` 或 `FAIL`。

| Round | Scope | Result | P0/P1 | P2 处置 | Evidence |
|---|---|---|---|---|---|
| R1 | `<files/tasks>` | `PASS` | 无 | 无 | `<审查记录>` |

## 非目标与延后项

| ID | 延后内容 | 原因 | 重启条件 | 承接位置 |
|---|---|---|---|---|
| DEFER-01 | `<内容>` | `<原因>` | `<条件>` | `<计划>` |

## 实施证据汇总

新计划的运行证据只写在这里。成稿时可以只有表头。

| 时间 | 任务 | 命令或 CI | 结果 | 备注 |
|---|---|---|---|---|
| `<UTC>` | `<ID>` | `<命令或 URL>` | `<pass/fail>` | `<计数、SHA、RUN_ID>` |

## 完成判据

- [ ] 所有任务卡满足 `G-*`，粒度审计表已填。
- [ ] 所有非 `DEFER-*` 任务为 `Lifecycle=done` 且 `Acceptance=complete`。
- [ ] 每张卡的 `Verification` 已运行，结果写在「实施证据汇总」。
- [ ] 收口全量已跑：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。适用的 ignored 集成测试由 CI integration 证明 `passed >= 1` 且 `failed = 0`。
- [ ] 全量或集成暴露的失败已修复，或已用基线复现登记为既有失败。
- [ ] 必要的 API、运维文档和 snapshot 已更新。
- [ ] 每张卡的 `Rollback mode` 已验证，或写明为何不能在本环境验证。
- [ ] review 最终为 `PASS`，P0/P1 已关闭。
- [ ] 本计划未新建证据目录或证据文件。
- [ ] `plan-long.md` 与 `plan-status.md` 已同步。
- [ ] 若本计划创建了持久 schema 或对象前缀，回滚证据针对该 namespace，而不是只证明空库能启动。

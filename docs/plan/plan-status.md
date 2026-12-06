# orion2 计划状态

本文件是 `docs/plan/` 的执行状况视图。推进任务卡时同步更新本文件。时间用 `YYYY-MM-DD HH:MM:SS UTC`。

最新同步：2026-12-06 03:14:01 UTC。

## 计划一览

| 计划 | 长期项 | 状态 | 说明 |
|---|---|---|---|
| [plan-20260912.md](plan-20260912.md) | PT-01 | 已关闭，已实现 | v1 计划。证据在 `docs/plan/evidence/pt01/`，保持历史事实 |
| [plan-20260913.md](plan-20260913.md) | PT-02 | 已关闭，已实现 | v1 计划。证据在 `docs/plan/evidence/pt02/` |
| [plan-20260914.md](plan-20260914.md) | PT-03 | 已关闭，已实现 | v1 计划。证据在 `docs/plan/evidence/pt03/` |
| [plan-20260915.md](plan-20260915.md) | PT-04 | 已关闭，未执行 | 由 2026-10-27 计划取代。卡片保持 pending，禁止派工 |
| [plan-20261027-basic-control-plane.md](plan-20261027-basic-control-plane.md) | PT-04 | 已关闭，已实现 | 六十二张任务卡均完成。模板 `v2.14-orion` |
| [plan-20261203-gcs-backend.md](plan-20261203-gcs-backend.md) | PT-03 扩展 | 已关闭，已实现（O2-GCS-01..06 全部 `done/complete`；用户于 2026-12-06 取消线上 GitHub Actions 并批准本地全量收口；`DEFER-GCS-01..06` 维持延后） | 新增 GCS 原生对象存储后端（`object_store = 0.14.1` `gcp` feature、`GcsStore` + `PutMode::Create` / `x-goog-if-generation-match: 0`、1 MiB 有界流读取、`ORION_OBJECT_STORE=s3|gcs` fail-closed 配置矩阵与进程级前缀拒绝、`Arc<dyn ObjectStore>` 装配、`production_snapshot.object_store`、条件化 `gcs_contract` target 及 [server.md](../operations/server.md) 同步）；默认 `s3` 行为不变。实施代码经 Codex Impl R4 `PASS` 与 Claude Impl R4 `PASS`（零 P0/P1）；release SHA `c0b0c10`（含 7 项测试/基础设施慢 CI 前滚修复 `74bdfa9`..`c0b0c10`）已在本地 `main` 经 OrbStack Linux 全仓门（`check-ignore-sync`、`validate-workflow`、`fmt`、`clippy`、`build --tests`、`cargo test --workspace`、`run-blackbox.sh` 6/6）及本地/同 SHA Linux x64 全量集成目标（含 `production_bootstrap` 44/44 与新增 `o2_gcs03`/`o2_gcs04` 用例、`gcs_contract` 未选中、`isolation-test`）验证通过；用户于 2026-12-06 取消线上 GitHub Actions（`47587298400` `cancelled`）并指示仅本地签名提交账本、不再推送或触发线上 CI。真实 GCS code contract（`DEFER-GCS-01`）与部署镜像/WI/preflight（`DEFER-GCS-06`）等延后项维持不变 |
| [plan-20261030-production-rollout.md](plan-20261030-production-rollout.md) | PT-04 测试环境交付 | 已关闭，本地测试环境已实现；未执行 production 上线 | 一百零七张 PRD 卡与一张执行期 FIX 卡串行推进。用户确认无 production 环境、Orion2 是 Mega2 构建系统；当前只做本机/隔离测试环境工作，在本地 `main` 逐卡签名提交，不推送，也不访问 GitHub Actions、远端 registry 或 production。原生产上线与远端 CI 内容仅留作历史；每张剩余卡执行前重基线。PRD-102 已完成本地 operations fixtures aggregate（4/4），PRD-96 已完成 fixed-root/source SHA-256 本地记录读回（13/13），PRD-28 已完成 fake-clock 本地备份调度/RPO/age/failure fixtures（12/12），不创建 host timer。RUN_ID `prd-37-final-20261109t2316z` 的 integration 为 33 组、284 passed、0 failed、0 ignored，`evidence ok`；PRD-37 manifest fixture 26/26、bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB 本地恢复 RTO 35.172 秒，test-infra 资源已清理；workspace fmt/Clippy/tests/test-build 均通过。后续 Codex/Claude review 已按用户要求取消。PRD-38 本地 monitoring manifest fixture 26/26，integration 33 组/284 passed/0 failed/0 ignored、`evidence ok`，1 GiB 本地 restore RTO 33.820 秒；原列 backup deployment files 不在 checkout，未创建。PRD-39 control manifest fixture 26/26，integration 33 组/284 passed/0 failed/0 ignored、`evidence ok`，1 GiB 本地 restore RTO 36.011 秒；installer source 缺失，未创建。 PRD-40 本地 backup fixture manifest 26/26，integration 33 组/284 passed/0 failed/0 ignored、`evidence ok`，1 GiB restore RTO 26.206 秒；原定七个 backup runtime scripts 缺失，未创建；workspace 本地 gates 全通过。 |
| [plan-20261119-mega-integration.md](plan-20261119-mega-integration.md) | DEFER-BCP-01 / DEFER-BCP-06 / PT-09（建置子集） / PT-10（本地三倉聯調） | 已关闭，部分实现（Phase 1A 6 卡已完成；其余 44 卡由 `plan-20261124-cl-build-pipeline.md` 取代，禁止再按旧卡派工） | Phase 1A 精确 6 卡（`INT-05`/`INT-25`/`INT-06`/`INT-27`/`INT-07`/`INT-08`）已完成并解锁 `plan-20261120-worker-runner.md` `DEP-WK-01`；其余 44 张 pending 卡成稿于 `orion-worker` 真实执行器落地与 `megaui` `12b35b0` 工作区重塑之前，现由基于最新三仓实码之 [plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md) 取代，旧 pending 卡禁止派工 |
| [plan-20261120-worker-runner.md](plan-20261120-worker-runner.md) | PT-05 / DEFER-BCP-02 / DEFER-PRD-01 / DEFER-INT-01（容器化測試執行子集） | 已關閉，已實現（容器化測試執行路徑；生產宿主加固留 `DEFER-WK-02`/`06`/`08` 與 `PT-08`） | 全部 38 張任務卡（`WK-01`～`WK-38`）均已於本地 `main` 達成 `done / complete` 並完成 Codex Review 與收口全量驗證（Cargo 全量門、`scripts/ci/run-integration.sh` `wk14-ci` `isolation-test passed`＋`evidence ok`、`worker-compose-smoke.sh --test-worker-recovery` `wk14-smoke`、`WK-27` 部分啟動失敗退出碼 `42`＋乾淨新 shell `down` `wk14-failup`、`fullstack-debug.sh smoke` `wk14-fs`、`fullstack-debug.sh smoke --backend libra --test-worker-recovery` `wk14-libra`、靜態／文檔／allowlist／ignore 一致性與零新建證據目錄檢查全綠）；交付 `crates/orion-worker`、常駐 `buck2-agent`、`scorpiofs` 與可選 `libra` 雙工作區後端、`deploy/compose.worker.yaml`、`deploy/compose.fullstack-debug.yaml` 與運維文檔 [worker.md](../operations/worker.md)，宿主機安全加固明確留待 `DEFER-WK-02`/`06`/`08` 與 `PT-08`，模板 `v2.14-orion` |
| [plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md) | DEFER-BCP-04 / DEFER-PRD-03 / PT-09（CL Checks/Builds BFF 與 UI 子集） / PT-10（本機三倉真實 Buck2 CL 聯調子集） | 已關閉，已實現（CL Checks/Builds BFF 與 UI 子集及本機三倉真實 Buck2 CL 聯調子集；`DEFER-CLB-01`/`02`/`03` 與 `PT-06`～`PT-08` 獨立延後） | 全部 37 張任務卡（`CLB-01`～`CLB-37`）達成 `done / complete`（計畫通過 Codex R7 PASS，`CLB-01`～`CLB-36` 均已於 `orion2`、`../mega2` 與 `../megaui` `main` 簽名提交並推送，`CLB-37` 依終止鏈末端 `no-release` 協議以收口文檔提交落地 `orion2` `main`）。已交付三倉端對端 CL 建置閉環：`orion2` 列表查詢／`0004`+`0005` 遷移／`TaskSourceRef.head_revision` 單調水位線／冪等 retry／規範 V2 webhook 入站／`lease_epoch` 隔離 `ci_callback_outbox` 與新鮮重簽 redrive／`orion-worker` `libra` 未合併 `refs/cl/<link>` 拉碼；`mega2` 單調 `head_revision`＋事務外箱／規範 V2 `PUT /checks/ci`／強制 Cedar `GET /ci-authz`／Merge Box 與 B3 精確 revision 閘門／有界並發 DNS-pinned Webhook 分派器；`megaui` 規範來源 CSRF／即時無寫回 `mega2` CL 投影／強制 Cedar 資源授權 BFF／背壓解耦 SSE 日誌代理（`<= 18s` 撤權）與 Checks/Merge Box UI；15 容器實戰 E2E `scripts/deploy/cl-e2e-smoke.sh`（`clb36-e2e-032204` 全通零殘留）與運維手冊 [cl-pipeline.md](../operations/cl-pipeline.md)。收口驗證：`orion2` Cargo 全量門＋`run-integration.sh`（`clb37-ci-085317`，`isolation-test passed`）＋遠端 `orion2 CI` run `45582445013`（`7d8a0fc`）`success`；`mega2` `cargo +nightly fmt --all --check` 與 8 個獨立過濾器全綠（合計 398/398）；`megaui` `typecheck`（12/12）＋`lint:deps`（1081 模組）＋Vitest（318 檔 / 3075 passed）＋`build`（12/12）＋遠端 `ci` run `45542202709`（`063a564`）`success`；`check-worker-deploy.sh --check-docs`、三倉忽略檔對照基線無新增差異與零新建證據目錄／零殘留容器檢查全綠。`DEFER-CLB-01`/`02`/`03`、`PT-06`～`PT-08` 與 `PT-09`/`PT-10` 未交付項維持獨立候選／延後狀態，模板 `v2.14-orion` |

用户于 2026-11-09 取消本计划后续 Codex/Claude review；历史记录保留。后续只执行本地验收和本地 Libra 提交，不推送远端，也不使用 GitHub Actions。

階段記錄：截至 2026-11-10 10:21:07 UTC，PRD-67 已完成，本计划当时 95/108 张卡 done/complete。实际本地 TLS staging 验证 expired/stale Complete 拒绝且无部分输出、专用锁重取、session fence、active-only replay、真实 WS 重连完成与 lease 行数不变。Lease fixtures 7/7、recovery 9/9、SSE 8/8、retry 12/12、provenance 16/16、core 11/11；RUN_ID `prd-67-final-20261110t100021z` integration 33 组/288 passed/0 failed/0 ignored、`evidence ok`，bootstrap 42/42、healthcheck 1/1、staging worker 8/8，1 GiB RTO 24.014 秒，六组清理与 A/B isolation 通过。Cargo nightly fmt/Clippy/workspace tests/test-target build 全通过。无 GitHub/Actions、registry、production 或远端操作。

PRD-76 已按本地测试环境完成：`resolve-image-record.py` 验证 `orion2.image-run.v1` 记录；23/23 专属 fixture、plan command-contract 37 项、workspace fmt/Clippy/test/test-build 均通过。RUN_ID `prd-76-test-20261109060849-1577381` 的 integration 证据为 33 组、284 passed、0 failed、0 ignored，证据检查和资源清理通过。此前 Actions run `42504305943` 仅保留历史记录，不作后续门槛或访问依据。PRD-89 已按本地测试环境完成：runner 只从自身 canonical 脚本目录加载 regular、非 symlink resolver，hostile CWD decoy 不生效，runner/resolver symlink 与 argv/source 不匹配会拒绝。31/31 专属 fixture、command-contract 37 项、Python AST 与 Libra whitespace 检查通过；无远端访问或测试残留。PRD-101 已把该 31/31 suite 以 `image-record-fixtures` 接入本地 `run-integration.sh`；fmt/clippy/workspace test/build 均通过，RUN_ID `prd-101-test-20261109t074540z` 的 integration、证据检查、资源清理通过（33 组、284 passed、0 failed、0 ignored）。PRD-95 已加固 canonical resolver 祖先目录与工具文件的属主/写权限；39/39 fixture、36 项命令契约、fmt/Clippy/workspace test/build 以及 RUN_ID `prd-95-test-20261109t083835z` 的完整本地 integration 通过，证据与 test-infra 资源已清理。PRD-11 已改为本地构建与 record producer 并完成：固定 offline/locked Cargo 构建成功，record 通过 PRD-76 resolver；producer 7/7、resolver 39/39、command-contract 35 项、Cargo 全量门及 RUN_ID `prd-11-test-20261109t093456z` 的 33 组 integration（284 passed、0 failed、0 ignored）均通过，资源已清理。无 OCI 镜像、GH/Actions、registry、production 或远端操作。PRD-12 已重基线并完成为本地 content-addressed USTAR bundle：18/18 fixture、command-contract 33 项、workspace fmt/Clippy/test/test-build 和 RUN_ID `prd-12-test-20261109t102022z` 的 integration（33 组、284 passed、0 failed、0 ignored）均通过，`evidence ok` 与资源清理通过；实际 PRD-11 binary 的 build ID 为 `sha256-4675406062b2e37d5cf48217a4edbae21a138573029f2bdf152e945fee94c6d7`。无 GitHub/Actions、registry、production 或远端操作。其后 PRD-13 已重基线并完成本地 runtime smoke。

PRD-13 已完成本地 build bundle runtime smoke：35/35 专属 fixture、command-contract 33 项、fmt/Clippy/workspace test/test-build 与 RUN_ID `prd-13-test-20261109t105832z` 的 33 组 integration（284 passed、0 failed、0 ignored）均通过；`production_bootstrap` 42/42、`production_healthcheck` 1/1、`staging_worker` 4/4；`evidence ok`、RUN_ID 隔离资源清理通过。PRD-13 已 done/complete；只运行本机及隔离测试依赖，无 GitHub/Actions、registry、production 或远端操作。

PRD-59 已按本地测试范围完成：匿名 PUT/LIST/GET 拒绝与两个有效 test-only JWT profile 双向拒绝通过，RUN_ID A/B 隔离及故障清理通过；33 组 284 passed、0 failed、0 ignored，evidence 与所有 Cargo 门通过，RUN_ID/Compose 资源已清理。无真实环境、GitHub/Actions、registry、Mega 数据或远端操作。

PRD-32 已完成本地合成备份 manifest、原子 `.complete`、RUN_ID 路径隔离、保留与容量阈值 fixture；17/17 专属 fixture、33 组/284 passed 集成、evidence 与清理以及 Cargo fmt/Clippy/workspace test/test-build 全部通过。本地签名提交 `5484550` 落在 `main`；未访问 GitHub/Actions、registry、production、远端或 Mega 数据。

PRD-36 已完成 RUN_ID Postgres/RustFS 合成来源身份 least-privilege smoke；最终 integration 33 组/284 passed，42 项 bootstrap、healthcheck、staging worker、失败清理及 A/B isolation 均通过；本地签名提交 `79299a3` 已验证签名与 sign-off，落在 `main`，未推送。

PRD-60 已重基线并完成本地合成 freeze fence 与一致性水位 fixture：7/7 专属测试通过；验证准入停止、在途 drain、DB watermark、逐 attempt committed sequence、超时 fail closed 与 1 GiB metadata-only 计量。最终 integration 33 组/284 passed、`evidence ok`、清理通过，Cargo fmt/Clippy/test/test-build 全通过。只运行本机和隔离测试依赖，无 GitHub/Actions/registry/production/远端操作。

PRD-14 已完成本地合成加密备份与成功解冻：7/7 fixture 覆盖 AES-256-CTR/PBKDF2、独立 HMAC-SHA256、临时 key `0600`/argv 隔离、密文 readback、错误身份/篡改拒绝、marker/readback 失败保持冻结及清理。最终 RUN_ID `prd-14-final-20261109t1454z` 的 integration 为 33 targets/284 passed/0 failed/0 ignored；bootstrap 42/42、healthcheck 1/1、staging worker 4/4；lifecycle、A/B isolation、`evidence ok`、六个 RUN_ID 清理与 Cargo fmt/Clippy/workspace test/test-build 均通过。仅本机/隔离测试环境，无 GitHub/Actions、production、registry 或远端访问。

PRD-61 已完成 RUN_ID 本地备份失败恢复与告警事件：清理严格限定当前 RUN_ID/backup ID，成功清理后恢复 listener/writer pool/write/janitor 准入并仅记录 RUN_ID、backup ID、固定 reason code；清理失败则保持 frozen 且不产生 alert。10/10 加密备份 fixture、7/7 freeze fixture、33 项 command-contract、完整本地 integration 33 targets/284 passed、`evidence ok`、六个 RUN_ID cleanup 以及 Cargo fmt/Clippy/workspace test/test-build 全通过。本地缓存 Compose 镜像和隔离测试 namespace；无 GitHub/Actions、registry、production、远端或 Mega 数据访问。本地 `main` 签名单卡提交，不推送。

PRD-62 已完成 RUN_ID 本地 PostgreSQL 恢复角色生命周期：短效非 superuser admin、限域 restore role 与真实合成 `pg_dump`/`pg_restore` 通过；runtime role 仅能读取 target，base/source/neighbor/postgres/template1 连接、INSERT、DDL、TEMP 均被拒绝。成功与注入失败 cleanup 均删除临时 DB、role、dump、passfile 并恢复 CONNECT ACL。RUN_ID `prd-62-final2-20261109t1840z` 的 full integration 33 targets/284 passed/0 failed/0 ignored，`evidence ok`，主及五个衍生 RUN_ID cleanup 全通过；离线 Cargo fmt、Clippy、workspace test/test-build 均退出 0。本地缓存镜像，仅本机/隔离测试环境；无 GitHub/Actions、registry、production、远端或 Mega 数据访问。本地 `main` 单卡提交，不推送。

PRD-23 已完成 RUN_ID 本地合成恢复与 RTO：实际恢复 1 GiB 对象与 custom-format PostgreSQL dump；未知工具版本、错误 marker、缺失/多余成员、成员 checksum 错误和 HMAC 错误均在目标写入前拒绝。RUN_ID `prd-23-integration-20261109t1730z` 的 33 组 integration 共 284 passed、0 failed、0 ignored，`evidence ok`；PostgreSQL/object 关系、水位、attempt sequences、read-back checksum、源数据未变及成功/失败清理均通过，本地 RTO 为 35.484 秒。workspace nightly fmt、Clippy、`.env.test` tests、test-target build 均通过。仅本机/隔离测试服务与合成数据，不代表生产 RTO，不访问 GitHub/Actions、registry、production、远端或 Mega 数据；本地 `main` 单卡签名提交，不推送。

PRD-63 已完成 RUN_ID 本地维护静默与告警失败继续备份：10/10 fake-clock/counter/callback focused tests 通过；`prd-63-final-20261109t1830z` 完整 integration 退出 0、evidence 检查通过，33 组 284 passed、0 failed、0 ignored，主与五个派生 RUN_ID 清理通过。静默 matcher 只匹配两个指定合成告警，TTL 边界/过期、RUN_ID 隔离的原子 informational counter、固定脱敏 reason code，以及告警或 counter 发布失败仍恰好调用 backup callback 均通过；同次 integration 的 1 GiB RTO 为 22.027 秒。workspace nightly fmt、Clippy、`.env.test` tests、test-target build 均通过。未调用 systemd、Alertmanager、网络或外部服务；不代表生产行为。本地 `main` 单卡签名提交，不推送。

PRD-73 已完成纯离线的本地合成 operations 记录选择 fixture：12/12 专属案例通过，覆盖空集、重复匹配、mode/source/head/id/origin 拒绝、有界耗尽与 component/final 正例。RUN_ID `prd-73-final-20261109t191927z` 完整 integration 为 33 组、284 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging_worker 4/4，1 GiB local restore RTO 35.636 秒，主及五个派生 RUN_ID 清理通过。Cargo fmt/Clippy/workspace test/test-build 全通过。无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送。

PRD-82 已完成本地合成 operations 有界状态等待 fixture：12/12 focused tests、33 组 integration（284 passed、0 failed、0 ignored）、`evidence ok`、主与五个派生 RUN_ID cleanup 及 Cargo fmt/Clippy/workspace tests/test-target build 全通过；依赖只含已完成的 PRD-73。无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送。

PRD-77 已完成内存合成 operations completed-success/source/head 与 installed-record 元数据校验 fixture：15/15 专属测试、PRD-73/82 选择和等待测试、32 项 plan command-contract、33 组 integration（284 passed、0 failed、0 ignored）、evidence 与六个 RUN_ID cleanup check、Cargo fmt/Clippy/workspace tests/test-target build 全通过。只保留 PRD-82 依赖；不实现或调用 release resolver，不读取真实 Environment/安装文件，不访问 GitHub/Actions、network、registry、production 或远端；本地 `main` 单卡签名提交，不推送。

PRD-90 已完成 PRD-77 record fixture 的 canonical module-root 与同目录 selector helper 校验：7/7 root fixture、15/15 record、PRD-73/82 selector/wait tests、32 项 plan command-contract、33 组 integration（284 passed、0 failed、0 ignored）、evidence 与六个 RUN_ID cleanup check、Cargo fmt/Clippy/workspace tests/test-target build 全通过。只保留 PRD-77 依赖；不执行 resolver、pin 或授权工具，无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送。

PRD-102 已完成四个独立 operations fixture subprocess 的 aggregate wiring：aggregate failure-propagation 4/4，selector/wait/record/root 子 fixture 12/12、12/12、15/15、7/7；RUN_ID `prd-102-final-20261109t2112z` 的本地 integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`，六个 RUN_ID cleanup 与 fmt/Clippy/`.env.test` workspace tests/test-target build 全通过。依赖只含 PRD-90；仅本机与隔离测试依赖，无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 已逐卡签名提交，不推送。

PRD-96 已完成本地 operations fixture 固定根与 source identity：13/13 fixed-root tests、aggregate 4/4，以及 selector/wait/record/PRD-90-root suites 均通过；RUN_ID `prd-96-final-20261109t2147z` 的 integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`，六个 RUN_ID cleanup 与 fmt/Clippy/`.env.test` workspace tests/test-target build 全通过。依赖只含 PRD-102；本地临时 SHA-256 record 读回与 hostile CWD/root 拒绝均通过；无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 已逐卡签名提交，不推送。

PRD-28 已完成本地 fake-clock 备份调度语义：schedule fixture 连续两轮各 12/12；验证 12 小时 schedule、900 秒 jitter 上限、persistent catch-up、RPO、RUN_ID 临时成功 timestamp、20 小时 age event 与失败 event；最终 RUN_ID `prd-28-final2-20261109t2240z` 的 integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB local restore RTO 27.064 秒；6 个 RUN_ID cleanup、fmt、Clippy、`.env.test` workspace tests 与 test-target build 全通过。无 backup timer/service；仅本机及隔离测试依赖，无 GH/Actions、network、registry、production 或外部服务访问；本地 `main` 单卡签名提交，不推送。

PRD-37 已完成本地 core manifest integrity fixture：26/26 tests 验证六个已跟踪 core deploy assets 的精确成员、排序、字节数/SHA-256、顶层 digest、RUN_ID 临时目录、原子 no-replace `0600` 写入和 readback，并拒绝缺失/额外/重复/path traversal/错误类别/摘要/symlink/损坏 JSON/公开权限。最终 RUN_ID `prd-37-final-20261109t2316z` 的 integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB local restore RTO 35.172 秒；六个 RUN_ID cleanup、fmt、Clippy、`.env.test` workspace tests/test-target build 全通过。仅本机与隔离测试依赖，无 GitHub/Actions、network、registry、production 或远端操作；本地 `main` 单卡签名提交，不推送。

PRD-38 已完成本地 monitoring manifest integrity fixture：26/26 专属测试验证三个 tracked deploy source 的精确成员、字节数/SHA-256、canonical digest、RUN_ID 私有临时目录、原子 no-replace `0600` 写入及 readback，并拒绝缺失/额外/重复/path traversal/错误 component/摘要/symlink/损坏 JSON/公开权限。RUN_ID `prd-38-final-20261109t2346z` integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB 本地 restore RTO 33.820 秒；主与五个派生 RUN_ID cleanup、A/B isolation、Cargo 全量门均通过。原卡所列 backup deployment files 在 checkout 缺失，未创建；其备份语义由前序本地 fixture 覆盖。
PRD-39 已完成本地 control manifest integrity fixture：26/26 专属测试验证两个 tracked source 的精确成员、字节数/SHA-256、canonical digest、RUN_ID 私有临时目录、原子 no-replace `0600` 写入及 readback，并拒绝缺失/额外/重复/path traversal/错误 component/摘要/symlink/损坏 JSON/公开权限。RUN_ID `prd-39-final-20261110t0017z` integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB 本地 restore RTO 36.011 秒；主与五个派生 RUN_ID cleanup、A/B isolation、Cargo 全量门均通过。原卡所列 `install-control-plane.sh` 在 checkout 缺失，未创建。

PRD-40 已完成本地 backup fixture manifest integrity：26/26 专属测试、22 项 command-contract；RUN_ID `prd-40-final-20261110t0040z` 的 integration 33 组/284 passed/0 failed/0 ignored，evidence checker 通过，1 GiB restore RTO 26.206 秒；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，六组清理与 A/B isolation 通过；workspace fmt/Clippy/test/test-build 全通过。原定 backup runtime scripts 七项缺失，未创建；无 GitHub、registry、production 或远端访问。

PRD-107 已完成本地 staging tool source provenance：16/16 fixture 覆盖 helper/smoke/provenance 模块的 SHA-256、绝对 canonical root、私有 expected/actual record、原子 no-replace 和读回；source 变更、symlink/path escape、错误参数与损坏记录均在 smoke 前拒绝，smoke 失败不生成成功记录。RUN_ID `prd-107-final-20261110t0502z` integration 为 33 组/284 passed/0 failed/0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 4/4，1 GiB restore RTO 22.717 秒；六组清理与 A/B isolation 通过。Cargo fmt/Clippy/workspace tests/test-target build 及 16 项 command-contract 全通过；无 GitHub/Actions、network、registry、production 或远端操作，本地 `main` 单卡签名提交，不推送。

截至 2026-11-10 11:10:23 UTC，PRD-66 已完成，本计划 96/108 张卡 done/complete。只读安装路径的手动备份、恢复、timer 备份与恢复全部通过，代表数据 12,288 bytes；本地 HEAD 与 worktree blob/SHA-256/readback 分开记录。installed backup 4/4、manifests 27/27、installation 10/10、target parity 3/3、provenance 16/16；RUN_ID `prd-66-final2-20261110t104703z` integration 33 组/288 passed/0 failed/0 ignored、`evidence ok`，bootstrap 42/42、healthcheck 1/1、staging worker 8/8，1 GiB RTO 28.855 秒，六组清理与 A/B isolation 通过。Cargo nightly fmt/Clippy/workspace tests/test-target build 全通过。无 GitHub/Actions、registry、production 或远端操作。

PRD-68 已完成，本计划 97/108 张卡 done/complete。三种离线 cutover 模式共享精确候选身份、当前 binary schema、local-test trust 与私有记录清理断言；contract 7/7 和 deployment checker 通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-98 已完成，本计划 98/108 张卡 done/complete。本地 rehearsal 完成 A→B→A、health/readiness、单 active 与失败恢复；完整 integration/evidence/cleanup 和 Cargo gates 通过。

PRD-104 已完成，本计划 99/108 张卡 done/complete。rehearsal 回滾終態的本地独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-99 已完成，本计划 100/108 张卡 done/complete。online cutover的本地独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-105 已完成，本计划 101/108 张卡 done/complete。cutover 失敗恢復的本地独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-100 已完成，本计划 102/108 张卡 done/complete。本地觀察窗口的独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-106 已完成，本计划 103/108 张卡 done/complete。fake-host 隔離的独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-97 已完成，本计划 104/108 张卡 done/complete。本地 operator provenance的独立断言通过，完整 integration/evidence/cleanup 与 Cargo gates 通过。

PRD-24 已完成，本计划 105/108 张卡 done/complete。使用 PRD-97 本地 HEAD 的实际 provenance record 执行本地首次回滾演練并通过；无真实 host/caller、GitHub 或 production。

PRD-17 已完成，本计划 106/108 张卡 done/complete。使用 PRD-97 本地 HEAD 的实际 provenance record 执行本地正式切換演練并通过；无真实 host/caller、GitHub 或 production。

PRD-50 已完成，本计划 107/108 张卡 done/complete。使用 PRD-97 本地 HEAD 的实际 provenance record 执行本地首次備份與觀察并通过；无真实 host/caller、GitHub 或 production。

## 现行任务卡

下列 ID 都属于 `plan-20261027-basic-control-plane.md`。已关闭的 `plan-20260915.md` 里有同名旧卡，那些旧卡禁止派工。

| 任务 | 计划 | Lifecycle | Acceptance | 阻塞 |
|---|---|---|---|---|
| PT04-01 | plan-20261027-basic-control-plane | done | complete | 无 |
| PT04-40 | plan-20261027-basic-control-plane | done | complete | PT04-01 |
| PT04-55 | plan-20261027-basic-control-plane | done | complete | PT04-40 |
| PT04-02 | plan-20261027-basic-control-plane | done | complete | PT04-55 |
| PT04-33 | plan-20261027-basic-control-plane | done | complete | PT04-02 |
| PT04-10 | plan-20261027-basic-control-plane | done | complete | PT04-33 |
| PT04-42 | plan-20261027-basic-control-plane | done | complete | PT04-10 |
| PT04-45 | plan-20261027-basic-control-plane | done | complete | PT04-42 |
| PT04-46 | plan-20261027-basic-control-plane | done | complete | PT04-45 |
| PT04-03 | plan-20261027-basic-control-plane | done | complete | PT04-46 |
| PT04-15 | plan-20261027-basic-control-plane | done | complete | PT04-03 |
| PT04-11 | plan-20261027-basic-control-plane | done | complete | PT04-15 |
| PT04-16 | plan-20261027-basic-control-plane | done | complete | PT04-11 |
| PT04-31 | plan-20261027-basic-control-plane | done | complete | PT04-16 |
| PT04-17 | plan-20261027-basic-control-plane | done | complete | PT04-31 |
| PT04-68 | plan-20261027-basic-control-plane | done | complete | PT04-17 |
| PT04-18 | plan-20261027-basic-control-plane | done | complete | PT04-68 |
| PT04-04 | plan-20261027-basic-control-plane | done | complete | PT04-18 |
| PT04-59 | plan-20261027-basic-control-plane | done | complete | PT04-04 |
| PT04-60 | plan-20261027-basic-control-plane | done | complete | PT04-59 |
| PT04-51 | plan-20261027-basic-control-plane | done | complete | PT04-60 |
| PT04-48 | plan-20261027-basic-control-plane | done | complete | PT04-51 |
| PT04-53 | plan-20261027-basic-control-plane | done | complete | PT04-48 |
| PT04-34 | plan-20261027-basic-control-plane | done | complete | PT04-53 |
| PT04-35 | plan-20261027-basic-control-plane | done | complete | PT04-34 |
| PT04-36 | plan-20261027-basic-control-plane | done | complete | PT04-35 |
| PT04-19 | plan-20261027-basic-control-plane | done | complete | PT04-36 |
| PT04-52 | plan-20261027-basic-control-plane | done | complete | PT04-19 |
| PT04-12 | plan-20261027-basic-control-plane | done | complete | PT04-52 |
| PT04-62 | plan-20261027-basic-control-plane | done | complete | PT04-12 |
| PT04-61 | plan-20261027-basic-control-plane | done | complete | PT04-62 |
| PT04-37 | plan-20261027-basic-control-plane | done | complete | PT04-61 |
| PT04-38 | plan-20261027-basic-control-plane | done | complete | PT04-37 |
| PT04-54 | plan-20261027-basic-control-plane | done | complete | PT04-38 |
| PT04-56 | plan-20261027-basic-control-plane | done | complete | PT04-54 |
| PT04-66 | plan-20261027-basic-control-plane | done | complete | PT04-56 |
| PT04-05 | plan-20261027-basic-control-plane | done | complete | PT04-66 |
| PT04-64 | plan-20261027-basic-control-plane | done | complete | PT04-05 |
| PT04-65 | plan-20261027-basic-control-plane | done | complete | PT04-64 |
| PT04-30 | plan-20261027-basic-control-plane | done | complete | PT04-65 |
| PT04-14 | plan-20261027-basic-control-plane | done | complete | PT04-30 |
| PT04-67 | plan-20261027-basic-control-plane | done | complete | PT04-14 |
| PT04-13 | plan-20261027-basic-control-plane | done | complete | PT04-67 |
| PT04-27 | plan-20261027-basic-control-plane | done | complete | PT04-13 |
| PT04-21 | plan-20261027-basic-control-plane | done | complete | PT04-27 |
| PT04-28 | plan-20261027-basic-control-plane | done | complete | PT04-21 |
| PT04-58 | plan-20261027-basic-control-plane | done | complete | PT04-28 |
| PT04-06 | plan-20261027-basic-control-plane | done | complete | PT04-58 |
| PT04-57 | plan-20261027-basic-control-plane | done | complete | PT04-06 |
| PT04-32 | plan-20261027-basic-control-plane | done | complete | PT04-57 |
| PT04-24 | plan-20261027-basic-control-plane | done | complete | PT04-32 |
| PT04-29 | plan-20261027-basic-control-plane | done | complete | PT04-24 |
| PT04-47 | plan-20261027-basic-control-plane | done | complete | PT04-29 |
| PT04-07 | plan-20261027-basic-control-plane | done | complete | PT04-47 |
| PT04-39 | plan-20261027-basic-control-plane | done | complete | PT04-07 |
| PT04-22 | plan-20261027-basic-control-plane | done | complete | PT04-39 |
| PT04-63 | plan-20261027-basic-control-plane | done | complete | PT04-22 |
| PT04-08 | plan-20261027-basic-control-plane | done | complete | PT04-63 |
| PT04-69 | plan-20261027-basic-control-plane | done | complete | PT04-08 |
| PT04-23 | plan-20261027-basic-control-plane | done | complete | PT04-69 |
| PT04-26 | plan-20261027-basic-control-plane | done | complete | PT04-23 |
| PT04-09 | plan-20261027-basic-control-plane | done | complete | PT04-26 |

## GCS 后端任务卡

| 任务 | 计划 | Lifecycle | Acceptance | 阻塞 |
|---|---|---|---|---|
| O2-GCS-01 | plan-20261203-gcs-backend | done | complete | DEP-GCS-01 |
| O2-GCS-02 | plan-20261203-gcs-backend | done | complete | O2-GCS-01 |
| O2-GCS-03 | plan-20261203-gcs-backend | done | complete | O2-GCS-02 |
| O2-GCS-04 | plan-20261203-gcs-backend | done | complete | O2-GCS-02、O2-GCS-03 |
| O2-GCS-06 | plan-20261203-gcs-backend | done | complete | O2-GCS-04 |
| O2-GCS-05 | plan-20261203-gcs-backend | done | complete | O2-GCS-01、O2-GCS-02、O2-GCS-03、O2-GCS-04、O2-GCS-06 |

## 生产上线任务卡

下列 ID 都属于 `plan-20261030-production-rollout.md`。它们只覆盖 PT-04 之后的生产运行，不表示 PT-05 至 PT-10 已完成。

| 任务 | 计划 | Lifecycle | Acceptance | 阻塞 |
|---|---|---|---|---|
| PRD-01 | plan-20261030-production-rollout | done | complete | DEP-01、DEP-02 |
| PRD-02 | plan-20261030-production-rollout | done | complete | PRD-01、DEP-02 |
| PRD-21 | plan-20261030-production-rollout | done | complete | PRD-02、DEP-02 |
| PRD-03 | plan-20261030-production-rollout | done | complete | PRD-02、PRD-21、DEP-02 |
| PRD-04 | plan-20261030-production-rollout | done | complete | PRD-03、DEP-02 |
| PRD-47 | plan-20261030-production-rollout | done | complete | PRD-04、DEP-02 |
| PRD-45 | plan-20261030-production-rollout | done | complete | PRD-47、DEP-02 |
| PRD-05 | plan-20261030-production-rollout | done | complete | PRD-45、DEP-02 |
| PRD-46 | plan-20261030-production-rollout | done | complete | PRD-05、DEP-02 |
| PRD-06 | plan-20261030-production-rollout | done | complete | PRD-46、DEP-02 |
| PRD-51 | plan-20261030-production-rollout | done | complete | PRD-06、DEP-02 |
| PRD-19 | plan-20261030-production-rollout | done | complete | PRD-51、DEP-02 |
| PRD-52 | plan-20261030-production-rollout | done | complete | PRD-19、DEP-02 |
| PRD-44 | plan-20261030-production-rollout | done | complete | PRD-52、DEP-02 |
| PRD-07 | plan-20261030-production-rollout | done | complete | PRD-44、DEP-PRD-01 |
| PRD-53 | plan-20261030-production-rollout | done | complete | PRD-07、DEP-PRD-01 |
| PRD-54 | plan-20261030-production-rollout | done | complete | PRD-53、DEP-PRD-01 |
| PRD-25 | plan-20261030-production-rollout | done | complete | PRD-54、DEP-02、DEP-PRD-01 |
| PRD-08 | plan-20261030-production-rollout | done | complete | PRD-25、DEP-02、DEP-PRD-01 |
| PRD-55 | plan-20261030-production-rollout | done | complete | PRD-08、DEP-02、DEP-PRD-01 |
| PRD-22 | plan-20261030-production-rollout | done | complete | PRD-55、DEP-02、DEP-PRD-01 |
| PRD-56 | plan-20261030-production-rollout | done | complete | PRD-22、DEP-02、DEP-PRD-01 |
| PRD-09 | plan-20261030-production-rollout | done | complete | PRD-56、DEP-02 |
| PRD-57 | plan-20261030-production-rollout | done | complete | PRD-09、DEP-02 |
| PRD-10 | plan-20261030-production-rollout | done | complete | PRD-57、DEP-PRD-01 |
| PRD-26 | plan-20261030-production-rollout | done | complete | PRD-10、DEP-PRD-01 |
| PRD-33 | plan-20261030-production-rollout | done | complete | PRD-26、DEP-PRD-01 |
| PRD-42 | plan-20261030-production-rollout | done | complete | PRD-33、DEP-PRD-01 |
| PRD-29 | plan-20261030-production-rollout | done | complete | PRD-42、DEP-PRD-01 |
| PRD-34 | plan-20261030-production-rollout | done | complete | PRD-29、DEP-PRD-01 |
| PRD-27 | plan-20261030-production-rollout | done | complete | PRD-34、DEP-PRD-01 |
| PRD-43 | plan-20261030-production-rollout | done | complete | PRD-27、DEP-PRD-01 |
| PRD-35 | plan-20261030-production-rollout | done | complete | PRD-43、DEP-PRD-01 |
| PRD-41 | plan-20261030-production-rollout | done | complete | PRD-35、DEP-PRD-01 |
| PRD-30 | plan-20261030-production-rollout | done | complete | PRD-41、DEP-PRD-01 |
| PRD-20 | plan-20261030-production-rollout | done | complete | PRD-30、DEP-02、DEP-PRD-01 |
| PRD-58 | plan-20261030-production-rollout | done | complete | PRD-20、DEP-02、DEP-PRD-01 |
| FIX-01 | plan-20261030-production-rollout | done | complete | PRD-58、DEP-02 |
| PRD-48 | plan-20261030-production-rollout | done | complete | PRD-58、FIX-01、DEP-02、DEP-PRD-01 |
| PRD-74 | plan-20261030-production-rollout | done | complete | PRD-46、PRD-48、DEP-02、DEP-PRD-01 |
| PRD-69 | plan-20261030-production-rollout | done | complete | PRD-74、DEP-02、DEP-PRD-03、DEP-PRD-04 |
| PRD-70 | plan-20261030-production-rollout | done | complete | PRD-69、DEP-02、DEP-PRD-04 |
| PRD-84 | plan-20261030-production-rollout | done | complete | PRD-70、DEP-02、DEP-PRD-01、DEP-PRD-04 |
| PRD-87 | plan-20261030-production-rollout | done | complete | PRD-84、DEP-02、DEP-PRD-04 |
| PRD-71 | plan-20261030-production-rollout | done | complete | PRD-87、DEP-02、DEP-PRD-04 |
| PRD-78 | plan-20261030-production-rollout | done | complete | PRD-71、DEP-02、DEP-PRD-04 |
| PRD-83 | plan-20261030-production-rollout | done | complete | PRD-78、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 |
| PRD-86 | plan-20261030-production-rollout | done | complete | PRD-83、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 |
| PRD-91 | plan-20261030-production-rollout | done | complete | PRD-86、DEP-02、DEP-PRD-01 |
| PRD-103 | plan-20261030-production-rollout | done | complete | PRD-91、DEP-02、DEP-PRD-01 |
| PRD-92 | plan-20261030-production-rollout | done | complete | PRD-103、DEP-02、DEP-PRD-01 |
| PRD-93 | plan-20261030-production-rollout | done | complete | PRD-92、DEP-02、DEP-PRD-01、DEP-PRD-03、DEP-PRD-04 |
| PRD-72 | plan-20261030-production-rollout | done | complete | PRD-93、DEP-02、DEP-PRD-04 |
| PRD-81 | plan-20261030-production-rollout | done | complete | PRD-72、DEP-02、DEP-PRD-04 |
| PRD-76 | plan-20261030-production-rollout | done | complete | DEP-02 |
| PRD-89 | plan-20261030-production-rollout | done | complete | PRD-76、DEP-02 |
| PRD-101 | plan-20261030-production-rollout | done | complete | PRD-89、DEP-02 |
| PRD-95 | plan-20261030-production-rollout | done | complete | PRD-101、DEP-02 |
| PRD-11 | plan-20261030-production-rollout | done | complete | PRD-76、PRD-95、PRD-101 |
| PRD-12 | plan-20261030-production-rollout | done | complete | PRD-11、PRD-76 |
| PRD-13 | plan-20261030-production-rollout | done | complete | PRD-12、DEP-02 |
| PRD-59 | plan-20261030-production-rollout | done | complete | PRD-13、DEP-02 |
| PRD-32 | plan-20261030-production-rollout | done | complete | 无 |
| PRD-36 | plan-20261030-production-rollout | done | complete | PRD-32、DEP-02 |
| PRD-60 | plan-20261030-production-rollout | done | complete | PRD-32、PRD-36 |
| PRD-14 | plan-20261030-production-rollout | done | complete | PRD-32、PRD-60 |
| PRD-61 | plan-20261030-production-rollout | done | complete | PRD-14 |
| PRD-62 | plan-20261030-production-rollout | done | complete | PRD-61 |
| PRD-23 | plan-20261030-production-rollout | done | complete | PRD-62 |
| PRD-63 | plan-20261030-production-rollout | done | complete | PRD-23、PRD-74 |
| PRD-73 | plan-20261030-production-rollout | done | complete | PRD-63 |
| PRD-82 | plan-20261030-production-rollout | done | complete | PRD-73 |
| PRD-77 | plan-20261030-production-rollout | done | complete | PRD-82 |
| PRD-90 | plan-20261030-production-rollout | done | complete | PRD-77 |
| PRD-102 | plan-20261030-production-rollout | done | complete | PRD-90 |
| PRD-96 | plan-20261030-production-rollout | done | complete | PRD-102 |
| PRD-28 | plan-20261030-production-rollout | done | complete | PRD-96 |
| PRD-37 | plan-20261030-production-rollout | done | complete | 无 |
| PRD-38 | plan-20261030-production-rollout | done | complete | PRD-37 |
| PRD-39 | plan-20261030-production-rollout | done | complete | PRD-38 |
| PRD-40 | plan-20261030-production-rollout | done | complete | PRD-39 |
| PRD-31 | plan-20261030-production-rollout | done | complete | PRD-96 |
| PRD-79 | plan-20261030-production-rollout | done | complete | PRD-31 |
| PRD-75 | plan-20261030-production-rollout | done | complete | PRD-79 |
| PRD-85 | plan-20261030-production-rollout | done | complete | PRD-75 |
| PRD-88 | plan-20261030-production-rollout | done | complete | PRD-85 |
| PRD-94 | plan-20261030-production-rollout | done | complete | PRD-88 |
| PRD-80 | plan-20261030-production-rollout | done | complete | PRD-79、PRD-88、PRD-94 |
| PRD-49 | plan-20261030-production-rollout | done | complete | PRD-31、PRD-75、PRD-79、PRD-80 |
| PRD-107 | plan-20261030-production-rollout | done | complete | PRD-49 |
| PRD-15 | plan-20261030-production-rollout | done | complete | PRD-107、PRD-59 |
| PRD-64 | plan-20261030-production-rollout | done | complete | PRD-15、PRD-107、DEP-02、DEP-PRD-01、DEP-PRD-02、DEP-PRD-04 |
| PRD-65 | plan-20261030-production-rollout | done | complete | PRD-64、PRD-107 |
| PRD-16 | plan-20261030-production-rollout | done | complete | PRD-65、PRD-107、PRD-57 |
| PRD-67 | plan-20261030-production-rollout | done | complete | PRD-16、PRD-107、PRD-74 |
| PRD-66 | plan-20261030-production-rollout | done | complete | PRD-67、PRD-107 |
| PRD-68 | plan-20261030-production-rollout | done | complete | PRD-66 |
| PRD-98 | plan-20261030-production-rollout | done | complete | PRD-68 |
| PRD-104 | plan-20261030-production-rollout | done | complete | PRD-98 |
| PRD-99 | plan-20261030-production-rollout | done | complete | PRD-104 |
| PRD-105 | plan-20261030-production-rollout | done | complete | PRD-99 |
| PRD-100 | plan-20261030-production-rollout | done | complete | PRD-105 |
| PRD-106 | plan-20261030-production-rollout | done | complete | PRD-100 |
| PRD-97 | plan-20261030-production-rollout | done | complete | PRD-106 |
| PRD-24 | plan-20261030-production-rollout | done | complete | PRD-97 |
| PRD-17 | plan-20261030-production-rollout | done | complete | PRD-24 |
| PRD-50 | plan-20261030-production-rollout | done | complete | PRD-17 |
| PRD-18 | plan-20261030-production-rollout | in-progress | 空 | PRD-50 |
| INT-01 | plan-20261119-mega-integration | pending | 空 | DEP-INT-01 |
| INT-02 | plan-20261119-mega-integration | pending | 空 | INT-01 |
| INT-03 | plan-20261119-mega-integration | pending | 空 | INT-02, DEP-01 |
| INT-04 | plan-20261119-mega-integration | pending | 空 | INT-03, DEP-INT-02 |
| INT-05 | plan-20261119-mega-integration | done | complete | INT-04 |
| INT-25 | plan-20261119-mega-integration | done | complete | INT-05 |
| INT-06 | plan-20261119-mega-integration | done | complete | INT-25, DEP-02 |
| INT-27 | plan-20261119-mega-integration | done | complete | INT-06 |
| INT-07 | plan-20261119-mega-integration | done | complete | INT-27 |
| INT-08 | plan-20261119-mega-integration | done | complete | INT-07（已完成 `DEP-WK-01` 全 6 卡） |
| INT-40 | plan-20261119-mega-integration | pending | 空 | INT-08 |
| INT-41 | plan-20261119-mega-integration | pending | 空 | INT-40 |
| INT-26 | plan-20261119-mega-integration | pending | 空 | INT-41 |
| INT-28 | plan-20261119-mega-integration | pending | 空 | INT-26 |
| INT-29 | plan-20261119-mega-integration | pending | 空 | INT-28, DEP-02 |
| INT-09 | plan-20261119-mega-integration | pending | 空 | INT-29 |
| INT-35 | plan-20261119-mega-integration | pending | 空 | INT-09 |
| INT-37 | plan-20261119-mega-integration | pending | 空 | INT-35 |
| INT-48 | plan-20261119-mega-integration | pending | 空 | INT-37 |
| INT-36 | plan-20261119-mega-integration | pending | 空 | INT-48 |
| INT-12 | plan-20261119-mega-integration | pending | 空 | INT-36 |
| INT-50 | plan-20261119-mega-integration | pending | 空 | INT-12 |
| INT-43 | plan-20261119-mega-integration | pending | 空 | INT-50 |
| INT-10 | plan-20261119-mega-integration | pending | 空 | INT-43 |
| INT-11 | plan-20261119-mega-integration | pending | 空 | INT-10 |
| INT-24 | plan-20261119-mega-integration | pending | 空 | INT-11 |
| INT-38 | plan-20261119-mega-integration | pending | 空 | INT-24 |
| INT-39 | plan-20261119-mega-integration | pending | 空 | INT-38 |
| INT-30 | plan-20261119-mega-integration | pending | 空 | INT-39 |
| INT-44 | plan-20261119-mega-integration | pending | 空 | INT-30 |
| INT-13 | plan-20261119-mega-integration | pending | 空 | INT-44 |
| INT-42 | plan-20261119-mega-integration | pending | 空 | INT-13 |
| INT-14 | plan-20261119-mega-integration | pending | 空 | INT-42 |
| INT-15 | plan-20261119-mega-integration | pending | 空 | INT-14 |
| INT-31 | plan-20261119-mega-integration | pending | 空 | INT-15 |
| INT-16 | plan-20261119-mega-integration | pending | 空 | INT-31 |
| INT-17 | plan-20261119-mega-integration | pending | 空 | INT-16 |
| INT-32 | plan-20261119-mega-integration | pending | 空 | INT-17 |
| INT-18 | plan-20261119-mega-integration | pending | 空 | INT-32 |
| INT-19 | plan-20261119-mega-integration | pending | 空 | INT-18 |
| INT-47 | plan-20261119-mega-integration | pending | 空 | INT-19 |
| INT-20 | plan-20261119-mega-integration | pending | 空 | INT-47 |
| INT-21 | plan-20261119-mega-integration | pending | 空 | INT-20, DEP-02, DEP-INT-03 |
| INT-33 | plan-20261119-mega-integration | pending | 空 | INT-21 |
| INT-22 | plan-20261119-mega-integration | pending | 空 | INT-33 |
| INT-46 | plan-20261119-mega-integration | pending | 空 | INT-22 |
| INT-49 | plan-20261119-mega-integration | pending | 空 | INT-46 |
| INT-45 | plan-20261119-mega-integration | pending | 空 | INT-49 |
| INT-34 | plan-20261119-mega-integration | pending | 空 | INT-45 |
| INT-23 | plan-20261119-mega-integration | pending | 空 | INT-34 |
| WK-01 | plan-20261120-worker-runner | done | complete | DEP-01 |
| WK-15 | plan-20261120-worker-runner | done | complete | WK-01 |
| WK-02 | plan-20261120-worker-runner | done | complete | WK-15 |
| WK-03 | plan-20261120-worker-runner | done | complete | WK-02 |
| WK-04 | plan-20261120-worker-runner | done | complete | WK-03, DEP-WK-01, DEP-02 |
| WK-05 | plan-20261120-worker-runner | done | complete | WK-04 |
| WK-06 | plan-20261120-worker-runner | done | complete | WK-05 |
| WK-16 | plan-20261120-worker-runner | done | complete | WK-06 |
| WK-07 | plan-20261120-worker-runner | done | complete | WK-16 |
| WK-17 | plan-20261120-worker-runner | done | complete | WK-07 |
| WK-08 | plan-20261120-worker-runner | done | complete | WK-17, DEP-02 |
| WK-09 | plan-20261120-worker-runner | done | complete | WK-08 |
| WK-36 | plan-20261120-worker-runner | done | complete | WK-09 |
| WK-18 | plan-20261120-worker-runner | done | complete | WK-36 |
| WK-10 | plan-20261120-worker-runner | done | complete | WK-18 |
| WK-38 | plan-20261120-worker-runner | done | complete | WK-10 |
| WK-19 | plan-20261120-worker-runner | done | complete | WK-38 |
| WK-20 | plan-20261120-worker-runner | done | complete | WK-19 |
| WK-28 | plan-20261120-worker-runner | done | complete | WK-20 |
| WK-22 | plan-20261120-worker-runner | done | complete | WK-28 |
| WK-11 | plan-20261120-worker-runner | done | complete | WK-22 |
| WK-29 | plan-20261120-worker-runner | done | complete | WK-11 |
| WK-32 | plan-20261120-worker-runner | done | complete | WK-29 |
| WK-21 | plan-20261120-worker-runner | done | complete | WK-32 |
| WK-23 | plan-20261120-worker-runner | done | complete | WK-21 |
| WK-12 | plan-20261120-worker-runner | done | complete | WK-23, DEP-02, DEP-WK-04 |
| WK-30 | plan-20261120-worker-runner | done | complete | WK-12, DEP-02, DEP-WK-04 |
| WK-24 | plan-20261120-worker-runner | done | complete | WK-30, DEP-02, DEP-WK-04 |
| WK-13 | plan-20261120-worker-runner | done | complete | WK-24 |
| WK-33 | plan-20261120-worker-runner | done | complete | WK-13 |
| WK-34 | plan-20261120-worker-runner | done | complete | WK-33 |
| WK-31 | plan-20261120-worker-runner | done | complete | WK-34 |
| WK-27 | plan-20261120-worker-runner | done | complete | WK-31, DEP-02, DEP-WK-04, DEP-WK-05 |
| WK-25 | plan-20261120-worker-runner | done | complete | WK-27, DEP-02, DEP-WK-04, DEP-WK-05 |
| WK-26 | plan-20261120-worker-runner | done | complete | WK-25, DEP-02, DEP-WK-04, DEP-WK-05 |
| WK-35 | plan-20261120-worker-runner | done | complete | WK-26, DEP-02, DEP-WK-04, DEP-WK-05 |
| WK-37 | plan-20261120-worker-runner | done | complete | WK-35, DEP-02, DEP-WK-04, DEP-WK-05 |
| WK-14 | plan-20261120-worker-runner | done | complete | WK-37 |
| CLB-01 | plan-20261124-cl-build-pipeline | done | complete | DEP-01, DEP-02 |
| CLB-02 | plan-20261124-cl-build-pipeline | done | complete | CLB-01, DEP-02 |
| CLB-03 | plan-20261124-cl-build-pipeline | done | complete | CLB-02, DEP-02 |
| CLB-04 | plan-20261124-cl-build-pipeline | done | complete | CLB-03, DEP-02 |
| CLB-05 | plan-20261124-cl-build-pipeline | done | complete | CLB-04, DEP-02 |
| CLB-06 | plan-20261124-cl-build-pipeline | done | complete | CLB-05, DEP-02 |
| CLB-07 | plan-20261124-cl-build-pipeline | done | complete | CLB-06, DEP-02 |
| CLB-08 | plan-20261124-cl-build-pipeline | done | complete | CLB-07, DEP-02 |
| CLB-09 | plan-20261124-cl-build-pipeline | done | complete | CLB-08, DEP-02 |
| CLB-10 | plan-20261124-cl-build-pipeline | done | complete | CLB-09, DEP-CLB-01 |
| CLB-11 | plan-20261124-cl-build-pipeline | done | complete | CLB-10, DEP-CLB-01 |
| CLB-12 | plan-20261124-cl-build-pipeline | done | complete | CLB-11, DEP-CLB-01 |
| CLB-13 | plan-20261124-cl-build-pipeline | done | complete | CLB-12, DEP-CLB-01 |
| CLB-14 | plan-20261124-cl-build-pipeline | done | complete | CLB-13, DEP-CLB-01 |
| CLB-15 | plan-20261124-cl-build-pipeline | done | complete | CLB-14, DEP-CLB-01 |
| CLB-16 | plan-20261124-cl-build-pipeline | done | complete | CLB-15, DEP-CLB-01 |
| CLB-17 | plan-20261124-cl-build-pipeline | done | complete | CLB-16, DEP-CLB-01 |
| CLB-18 | plan-20261124-cl-build-pipeline | done | complete | CLB-17, DEP-CLB-01 |
| CLB-19 | plan-20261124-cl-build-pipeline | done | complete | CLB-18, DEP-CLB-02 |
| CLB-20 | plan-20261124-cl-build-pipeline | done | complete | CLB-19, DEP-CLB-02 |
| CLB-21 | plan-20261124-cl-build-pipeline | done | complete | CLB-20, DEP-CLB-02 |
| CLB-22 | plan-20261124-cl-build-pipeline | done | complete | CLB-21, DEP-CLB-02 |
| CLB-23 | plan-20261124-cl-build-pipeline | done | complete | CLB-22, DEP-CLB-02 |
| CLB-24 | plan-20261124-cl-build-pipeline | done | complete | CLB-23, DEP-CLB-02 |
| CLB-25 | plan-20261124-cl-build-pipeline | done | complete | CLB-24, DEP-CLB-02 |
| CLB-26 | plan-20261124-cl-build-pipeline | done | complete | CLB-25, DEP-CLB-02 |
| CLB-27 | plan-20261124-cl-build-pipeline | done | complete | CLB-26, DEP-CLB-02 |
| CLB-28 | plan-20261124-cl-build-pipeline | done | complete | CLB-27, DEP-CLB-02 |
| CLB-29 | plan-20261124-cl-build-pipeline | done | complete | CLB-28, DEP-CLB-02 |
| CLB-30 | plan-20261124-cl-build-pipeline | done | complete | CLB-29, DEP-CLB-02 |
| CLB-31 | plan-20261124-cl-build-pipeline | done | complete | CLB-30, DEP-CLB-02 |
| CLB-32 | plan-20261124-cl-build-pipeline | done | complete | CLB-31, DEP-CLB-02 |
| CLB-33 | plan-20261124-cl-build-pipeline | done | complete | CLB-32, DEP-CLB-02 |
| CLB-34 | plan-20261124-cl-build-pipeline | done | complete | CLB-33, DEP-CLB-02 |
| CLB-35 | plan-20261124-cl-build-pipeline | done | complete | CLB-34, DEP-02, DEP-CLB-03 |
| CLB-36 | plan-20261124-cl-build-pipeline | done | complete | CLB-35, DEP-02, DEP-CLB-03 |
| CLB-37 | plan-20261124-cl-build-pipeline | done | complete | CLB-36 |

## 延后项

| ID | 计划 | 内容 | 承接 |
|---|---|---|---|
| DEFER-BCP-01 | plan-20261027-basic-control-plane | 任务不绑定仓库、commit、CL | 已完成（`plan-20261119-mega-integration.md` Phase 1A 6 卡 `INT-05`/`25`/`06`/`27`/`07`/`08`） |
| DEFER-BCP-02 | plan-20261027-basic-control-plane | 真实 Buck2 runner | `plan-20261120-worker-runner.md`（PT-05，`WK-01`～`WK-38`，已完成容器化測試執行路徑）；生產主機防逃逸留 `DEFER-WK-02`/`06`/`08` 與 `PT-08` |
| DEFER-BCP-03 | plan-20261027-basic-control-plane | image catalog HTTP | PT-06 |
| DEFER-BCP-04 | plan-20261027-basic-control-plane | MegaUI 构建页 | `plan-20261124-cl-build-pipeline.md`（`CLB-19`～`CLB-34`，已完成 CL Checks／即時日誌與觸發控制子集；獨立 Builds 總覽頁留 `DEFER-CLB-03`） |
| DEFER-BCP-05 | plan-20261027-basic-control-plane | 非 loopback、mTLS、多 scheduler | plan-long 既有延后项 |
| DEFER-BCP-06 | plan-20261027-basic-control-plane | mega2 与 megaui 计划原文里的过时 Orion 句子 | 後續文檔維護 |
| DEFER-PRD-01 | plan-20261030-production-rollout | 真实 Buck2 runner 与真实 build | `plan-20261120-worker-runner.md`（PT-05，`WK-01`～`WK-38`，已完成容器化測試執行路徑）；生產加固留 `DEFER-WK-02`/`06`/`08` 與 `PT-08` |
| DEFER-PRD-02 | plan-20261030-production-rollout | image catalog、presign、KVM/scheduler | `plan-long.md` PT-06 至 PT-08 |
| DEFER-PRD-03 | plan-20261030-production-rollout | MegaUI BFF、RBAC、浏览器页面 | `plan-20261124-cl-build-pipeline.md`（已完成 CL Checks／Builds BFF 與 UI 子集）；獨立全域 Builds 總覽與 Terminal 留 `DEFER-CLB-03` / `plan-long.md` PT-09 |
| DEFER-PRD-04 | plan-20261030-production-rollout | 多 scheduler HA、跨 host VM、强制 mTLS | `plan-long.md` DEFER-ORION-01、05 |
| DEFER-PRD-05 | plan-20261030-production-rollout | 多 region 日志复制与灾难恢复 | `plan-long.md` DEFER-ORION-02 |
| DEFER-PRD-06 | plan-20261030-production-rollout | Mega 历史数据迁移或旧 API 兼容 | `plan-long.md` DEFER-ORION-03、04 |
| DEFER-INT-01 | plan-20261119-mega-integration | 真實生產級 Buck2 Runner 與快取管理 | 容器化 Buck2 執行與 CoW 測試部署由 `plan-20261120-worker-runner.md`（PT-05，`WK-01`～`WK-38`）已完成；生產級宿主機防逃逸、cgroup 與 KVM VM 隔離留 `DEFER-WK-02`/`06`/`08` 與 `plan-long.md` `PT-08` |
| DEFER-INT-02 | plan-20261119-mega-integration | VM Image Catalog HTTP/presign、orion-scheduler、KVM 與 Terminal | `plan-long.md` PT-06 至 PT-08、PT-09（Terminal 子集） |
| DEFER-INT-03 | plan-20261119-mega-integration | orion2 → mega2 持久資料庫 Outbox 回呼佇列 | 已完成（`plan-20261124-cl-build-pipeline.md` `CLB-03`、`CLB-07`、`CLB-08`、`CLB-10`、`CLB-13`） |
| DEFER-INT-04 | plan-20261119-mega-integration | 清理 mega2 歷史 Orion `m2026*` migration 檔案 | mega2 baseline migration 維護計劃 |
| DEFER-WK-01 | plan-20261120-worker-runner | 分散式 Buck2 RBE 與跨機共用 CAS 快取 | 後續日期計劃 |
| DEFER-WK-02 | plan-20261120-worker-runner | cgroup v2 per-attempt 委託、`pids.max`＋`LimitNPROC` 餘量與 CPU/記憶體 QoS 限額 | `plan-long.md` PT-08 |
| DEFER-WK-03 | plan-20261120-worker-runner | mTLS 客戶端憑證與 SPIFFE 自動簽發 | `plan-long.md` DEFER-ORION-05 |
| DEFER-WK-04 | plan-20261120-worker-runner | `orion-worker` 映像檔自動化簽章發布 | `plan-long.md` PT-06 / PT-08 |
| DEFER-WK-05 | plan-20261120-worker-runner | 伺服器端主動推播憑證撤銷通道與跨重連租約無縫續接 | 後續控制面安全計劃 |
| DEFER-WK-06 | plan-20261120-worker-runner | 三路徑定容 `tmpfs` 硬上限驗證、專用區塊裝置／DM／LVM LV 與 project quota | 後續生產安全加固計劃 |
| DEFER-WK-07 | plan-20261120-worker-runner | `mega2` MST/2 服務端對任意歷史 commit 與未合併 CL 發布固定 `namespace_view_id` 視圖 | `mega2` 後續 MST/2 計劃 |
| DEFER-WK-08 | plan-20261120-worker-runner | 宿主機防逃逸安全加固（雙帳號最小 4 能力、`pivot_root`、命名空間隔離、1:1 容器重置代理、反偽造 `mountinfo` 卸載與動態一次性建置容器／KVM VM） | 後續生產安全加固計劃 / `PT-08` |
| DEFER-CLB-01 | plan-20261124-cl-build-pipeline | `mega2` MST/2 對未合併 CL 發布固定 `namespace_view_id`（`scorpiofs` 建置 CL） | `DEFER-WK-07` / `mega2` MST/2 後續計劃 |
| DEFER-CLB-02 | plan-20261124-cl-build-pipeline | `mega2` 依變更檔案自動推導細粒度 Buck2 目標子集 | 後續建置加速日期計劃 |
| DEFER-CLB-03 | plan-20261124-cl-build-pipeline | `megaui` 獨立全域 Builds 總覽導覽頁與 Terminal | `plan-long.md` `PT-09` 後續子計劃 |
| DEFER-GCS-01 | plan-20261203-gcs-backend | 真实 GCS bucket 的 generation precondition code contract | 本计划 DEFER-GCS-01 证据行 + orion2 maintainer |
| DEFER-GCS-02 | plan-20261203-gcs-backend | check-config、GCS env 样例、Prometheus/alerts 的 GCS 模式 | deployment2 + 后续 observability 计划 |
| DEFER-GCS-03 | plan-20261203-gcs-backend | 移除 rclone sidecar、HMAC 前端与 S3 env | deployment2 |
| DEFER-GCS-04 | plan-20261203-gcs-backend | GCS multipart / 大对象上传 | 后续计划 |
| DEFER-GCS-05 | plan-20261203-gcs-backend | GCS bucket 生命周期、版本、PAP 策略 | deployment2 |
| DEFER-GCS-06 | plan-20261203-gcs-backend | 部署镜像 provenance、Pod KSA/WI、runtime bucket 与 preflight | deployment2 staging 计划 |

## 跨计划依赖

| ID | 状态 | 说明 |
|---|---|---|
| DEP-01 | 可用 | PT-01 至 PT-05 的库、控制面与容器化 `orion-worker` 已在仓库中 |
| DEP-02 | 执行时检查 | Docker Engine + `docker compose` v2 + PostgreSQL / RustFS（由 `scripts/test-infra` 與 `deploy/compose.worker.yaml` / `deploy/compose.fullstack-debug.yaml` 提供） |
| DEP-03 | 不阻塞（PT-04）/ 協同（CLB） | PT-04 不修改 mega2/megaui；`plan-20261124-cl-build-pipeline.md` 經用戶授權允許跨 `orion2`/`mega2`/`megaui` 協同修改（見 `DEP-CLB-01`、`DEP-CLB-02`） |
| DEP-CLB-01 | 执行时检查 | `../mega2`（`v0.44.0`）工作樹乾淨且 `cargo check` 可通過，由 `CLB-10`～`CLB-18` 協同修改 |
| DEP-CLB-02 | 执行时检查 | `../megaui`（`16ac5e7`）工作樹乾淨且 `pnpm --dir ../megaui turbo run typecheck` 可通過，由 `CLB-19`～`CLB-34` 協同修改 |
| DEP-CLB-03 | 执行时检查 | 本機 `libra` CLI、`deploy/Dockerfile.buck2` 與 `../scorpiofs`，用於 `CLB-35`/`CLB-36` 全鏈路實戰 E2E |
| DEP-INT-01 | 执行时检查 | `mega2` 倉庫可編譯且工作樹乾淨，由 `INT-01`/`INT-02`/`INT-29`/`INT-09`/`INT-35`/`INT-37`/`INT-48`/`INT-10`/`INT-24`/`INT-38`/`INT-39` 協同修改 |
| DEP-INT-02 | 执行时检查 | `megaui` 倉庫 `pnpm --dir ../megaui turbo run typecheck` 可過且工作樹乾淨，由 `INT-04`/`INT-14`～`INT-20`/`INT-31`/`INT-32`/`INT-47`/`INT-34` 協同修改 |
| DEP-INT-03 | 执行时检查 | `plan-20261120-worker-runner.md` `WK-19` 已交付 `ORION_ALLOW_CONTAINER_BRIDGE=1` 容器橋接 opt-in（供 `INT-21`/`INT-33`/`INT-22`/`INT-46`/`INT-49`/`INT-45`/`INT-34` 三倉隔離橋接聯調使用；未落地時誠實標記 `blocked`） |
| DEP-WK-01 | 执行时检查 | `plan-20261119-mega-integration.md` Phase 1 精確 6 卡集合（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）均於 `plan-status.md` 達 `done / complete` 且 `cargo test -p orion-contracts --test wire_fixtures --test schema_snapshot` 驗證 `TaskSourceRef` 與 `WsMessage::Cancel` 通過，供 `WK-04`/`WK-06`/`WK-07` 消費 |
| DEP-WK-04 | 执行时检查 | `../scorpiofs/Dockerfile`（`v0.4.1`）、`../libra/Cargo.toml`（`0.30.147`）、宿主 `/dev/fuse` ＋ `${SCORPIO_HOST_STORE_DIR}` 父掛載點 `findmnt -no PROPAGATION` 含 `shared` 且規範化路徑不位於 `/var/lib/docker/volumes` 之下（用於 `WK-12`/`WK-30`/`WK-24` 四容器 Compose Smoke 與 `WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 全鏈路調試 Compose；欠缺時標記 `blocked`） |
| DEP-WK-05 | 执行时检查 | 同層倉庫 `../mega2/Dockerfile`、`../megaui/apps/web/Dockerfile` 與 `../megaui/apps/collab-server/Dockerfile`（用於 `WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 全鏈路調試 Compose 建置與 Smoke；欠缺時標記 `blocked`） |
| DEP-01 | 可用 | PT-01 至 PT-04 的库和控制面已在仓库中 |
| DEP-02 | 执行时检查 | PostgreSQL 与 RustFS 由 `scripts/test-infra` 提供 |
| DEP-03 | 不阻塞 | 不修改 mega2 与 megaui |
| DEP-GCS-01 | 执行时检查 | `object_store = 0.14.1` 的 `gcp` feature 可由 crates.io 获取并与 Rust 1.98 兼容；`cargo metadata` / `cargo build -p orion-logs` 证明 |
| DEP-GCS-02 | 执行时检查 | deployment2 创建 GCS bucket、Workload Identity 与 `.readiness/sentinel`；`gcloud storage ls gs://<bucket>/.readiness/sentinel` 证明 |
| DEP-GCS-03 | 执行时检查 | GitHub `origin` 与 `orion2 CI` 可用；`libra remote -v`、`gh run list` 证明 |
| DEP-PRD-01 | 执行时检查 | 单 host、私网、registry、secret manager、NTP、固定版本备份工具、独立故障域 repository/容量、短效 DB 管理身份、只读 deploy key/mirror、Python3/gh/jq/libra；受保护配置提供 out-of-band bootstrap SHA、ORION_EXPECTED_PIN_TOOL_SHA、ORION_EXPECTED_OPERATOR_TOOL_SHA、ORION_EXPECTED_RESOLVER_TOOL_SHA、ORION_EXPECTED_STAGING_TOOL_SHA 与 ORION_EXPECTED_INSTALL_TOOL_SHA，独立 PIN_TOOL_ROOT、FIXED_RESOLVER_ROOT、RELEASE_TOOL_ROOT、OPERATOR_TOOL_ROOT、STAGING_TOOL_ROOT 与 INSTALL_TOOL_ROOT 为 root-owned、每个祖先 non-symlink 且不可写的绝对 clean detached checkout；使用批准的 canonical host layout，merged-/usr 的 /bin 不得作为工具 root，缺值或不符即 blocked |
| DEP-PRD-02 | 执行时检查 | 至少一个非测试维护 caller、独立 staging/生产凭证与目标环境未确认前，不执行流量切换 |
| DEP-PRD-03 | 执行时检查 | PRD-69/70 角色执行器；PRD-11/28/31/76/77/80/83/86/93/95/96/97 的 Environment variable 写权限，以及 PRD-12/37-40/31 的 actions:write dispatch；审批不得绕过，禁止用于 PRD-18；PRD-84/85/87/88/89/90/91/92/94 不是 write consumer |
| DEP-PRD-04 | 执行时检查 | 相容的 Actions/Checks 与非秘密 Environment variable 唯读权限，供 PRD-69 至 PRD-73、PRD-75 至 PRD-78、PRD-80 至 PRD-107、resolver aggregate、watch/download 与 PRD-18；PRD-18 只读工具 pin 与本地记录，不读 run-selection Environment variable，禁止 dispatch 或变量写 |

PRD-36 已重基线为 RUN_ID PostgreSQL/RustFS 的合成非管理员来源身份权限 smoke；保留本地 fixture 的只读权限与越权拒绝验证，不使用生产凭据、secret manager 或远端环境。最终运行 `prd-36-final2-20261109t1324z`：33 组/284 passed integration，`production_bootstrap` 42/42、healthcheck 1/1、staging_worker 4/4；只读权限 read-back、越权拒绝、A/B isolation、成功/失败清理、容器临时文件删除、evidence 与 Cargo fmt/Clippy/workspace test/test-build 全通过。仅本地测试环境；未访问 GitHub/Actions、registry、production、远端或 Mega 数据。等待本地 `main` 签名提交后登记。

截至 2026-11-10 11:36:44 UTC，PRD-18 已完成，本计划 **108/108** 张任务卡均为 done/complete。最终 RUN_ID `prd-closeout-20261110t111345z` 的本地 integration 为 33 组、288 passed、0 failed、0 ignored，`evidence ok`；bootstrap 42/42、healthcheck 1/1、staging worker 8/8，1 GiB 本地恢复 RTO 34.119 秒。with-run 2 success/1 failure、六组清理及 A/B isolation、cutover 四模式、operator provenance、deployment checker、command-contract 与 Cargo 全量门均通过。临时 evidence 与 Python cache 已清理。全部提交只落在本地 `main`，逐卡签名且不推送；没有访问 GitHub/Actions、registry、production 或远端环境。本计划按测试环境范围关闭，不代表 production 已上线。

# orion2、mega2 與 megaui 三倉整合與舊版 Orion 殘留清理計劃（2026-11-19）

## 文檔職責

**執行版本：** 本文件是 `orion2`、`mega2`、`megaui` 三倉整合及舊版 Orion 殘留徹底清理的現行日期計劃，模板為 `plan-template.md` `v2.14-orion`（已依完成 R28 `PASS` 終審的 `plan-20261120-worker-runner.md` 與三倉實碼完成跨計劃對齊及 R1～R20 審查，R20 `PASS`：0 P0 / 0 P1 / 0 P2）。**本計劃明確允許並規劃跨三個倉庫（`orion2`、`../mega2`、`../megaui`）的協同修改。**

本文解決兩項核心問題：
1. **徹底清除三倉所有上個版本（Legacy Mega Orion / Bellatrix / 舊版 mock CI）殘留**，包含過時符號、過時守衛腳本、過時註解/文件、未 opt-in 橋接之矛盾範例設定與無寫入者的本機假 CI 狀態，並以分域大小寫不敏感零命中守衛防止回流。
2. **打通 `mega2`（程式碼/評審/產物）↔ `orion2`（`orion.v1` 獨立建置控制面）↔ `megaui`（BFF 與瀏覽器介面）三方端對端閉環**，交付精確凍結的來源座標與取消契約（Phase 1A 精確 6 卡解鎖 `DEFER-BCP-01` 與 `plan-20261120-worker-runner.md` `DEP-WK-01`）、全域統一 DB 行鎖偏序、**`tasks.idempotency_namespace` 端到端命名空間隔離＋多環境複合鍵 `ci_attempt_intents`＋單調 `lease_epoch` 全轉換 Fencing＋結構化 `PUT /checks/ci` 回應核驗＋跨 head 持久 `ci_aborted_generations` 撤銷屏障＋`reserved`/`mega2_pending` 背景協調器＋持久 `ci_callback_outbox`＋原位 `INVALIDATED` 高水位＋B3 `enabled`-gated 鎖定重驗（`REL-INT-01`）**、Review Webhook V2 協議家族（`REL-INT-02`：雙分支 `ClUpdated` 派發＋V2 簽章 `60s` 全程總 deadline＋DNS pinning）、Trunk `storage_events` 通道、BFF 客戶端必填穩定 `Idempotency-Key`＋同源 CSRF＋權威限時 SSE、單路由前端介面，以及父 `RUN_ID <= 42` 校驗之單一編排器雙模式聯調。

本文只規劃任務，不宣稱實現完成。落地時每張卡先按 ER-02 刷新目標倉庫源碼錨點，再按任務卡逐項驗收，並於每卡同變更同步更新 `plan-status.md` 與本文件「實施證據匯總」。

### 適用範圍

- **`orion2`**：`crates/orion-contracts`、`crates/orion-db`（forward-only 遷移 `0003` 來源綁定、`0004` `tasks.idempotency_namespace` 隔離＋複合鍵 `lease_epoch` `ci_attempt_intents`＋`build_attempts_ci_gen_seq`＋`ci_callback_outbox` 與全域行鎖偏序）、`crates/orion-server`、`crates/orion-test-support`、`deploy/`、`scripts/deploy/`、`scripts/ci/`、`docs/`。
- **`mega2`**：`src/api/`、`src/ceres/`（`code_edit/model.rs`、`merge_checker/mod.rs`、`mono_api_service/branch.rs`、`mono_api_service/merge.rs`）、`src/config/`、`src/jupiter/migration/`、`src/jupiter/service/`（`push_queue_service.rs`、`storage_event_transport.rs`、`webhook_service.rs`）、`src/jupiter/storage/`、`src/callisto/`、`scripts/`、`docs/`（絕不重建舊構建控制面）。
- **`megaui`**：`packages/engine/src/services/orion2/`、`packages/engine/src/services/cls/`、`packages/engine/src/services/mega2/`、`packages/ui/src/shell/`、`packages/i18n/src/locales/`、`apps/web/lib/adapter/`、`apps/web/app/api/mega/`、`apps/web/app/[lang]/workspace/`、`apps/web/tests/`、`env.example`、`docs/`。

### 非目標

- 不將舊版 Orion / Bellatrix / `orion_tasks` / 構建佇列裝回 `mega2`，不恢復舊 `/v2/task` 協議。
- 不遷移、不回填、不雙寫、不雙讀任何舊 Mega 歷史構建資料（維持 `P-02` / `GC-13`）。
- 不在本計劃交付正式容器化 `orion-worker` / `scorpiofs` / `buck2` 執行端（已由通過 R28 `PASS` 的 `plan-20261120-worker-runner.md` `WK-01`～`WK-38` 獨立承接），亦不交付宿主機防逃逸加固（`DEFER-WK-02`/`06`/`08`）、VM Image Catalog HTTP/presign（`PT-06`）、`orion-scheduler` 與 KVM/QEMU/Terminal（`PT-07`、`PT-08`），亦不新增 `mega2` 延遲重送過期 webhook delivery 之管理 API。
- 不變更 `orion2` 歷史 `docs/plan/evidence/` 目錄，亦不刪除 `mega2` 歷史遷移檔案鏈。
- 不觸碰遠端 production 環境或遠端容器 registry；聯調與驗收在本機隔離測試環境完成。

### 成功定義

- 三倉零舊版 Orion / Bellatrix / 過時 mock CI 殘留：分域大小寫不敏感零命中守衛與既有 fail-closed 測試全數通過。
- `orion2` Phase 1A 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）交付 `TaskSourceRef`、`WsMessage::Cancel`、全域行鎖偏序與取消端點並解鎖 `plan-20261120-worker-runner.md` `DEP-WK-01`；Phase 1B（`INT-40`、`INT-41`、`INT-26`、`INT-28`）交付 `GET /v1/tasks` 與 `GET /v1/workers/status`。
- `REL-INT-01`（`INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50` → `INT-43` `release`）閉合 `tasks.idempotency_namespace` 命名空間對齊＋多環境複合鍵 `ci_attempt_intents`＋單調 `lease_epoch` 全轉換 Fencing＋嚴格 `PENDING` 結構化回應核驗＋跨 head 持久 `ci_aborted_generations` 撤銷屏障＋`reserved`/`mega2_pending` 崩潰無重送協調器＋持久 `ci_callback_outbox`＋`INVALIDATED` 高水位＋B3 `enabled`-gated 重驗。
- `REL-INT-02`（`INT-24`、`INT-38`、`INT-39`、`INT-30` → `INT-44` `release`）與 Trunk 通道（`INT-10`、`INT-11`）閉合雙分支 `ClUpdated` 派發、V2 簽章（`60s` 全程 deadline＋共享 golden vector）、雙傳輸器 DNS pinning 及分離入站端點。
- `megaui` BFF 與單路由前端介面（`INT-14`～`INT-20`、`INT-31`、`INT-32`、`INT-47`）以 60s HS256 JWT、瀏覽器端生成並於回應遺失重送沿用之穩定 `Idempotency-Key`（BFF 缺鍵 fail-closed `400 IDEMPOTENCY_KEY_REQUIRED`）、同源 `Origin` CSRF 防護與具 2s 查詢逾時 fail-closed 之權威 PG session 複查 SSE（上界 `<= 18s`）全面接入真實 `orion2` 狀態。
- 隔離橋接三倉聯調（`INT-21`、`INT-33`、`INT-22`、`INT-46`、`INT-49`、`INT-45`、`INT-34`、`INT-23`，顯式依賴 `DEP-INT-03` = `WK-19`，父 `RUN_ID <= 42` 衍生子 ID `<= 49`）透過單一編排器 `trinity-smoke.sh --with-e2e` 完成雙模式全鏈路＋Live Playwright 並零殘留回收，全部 50 張卡（`INT-01`～`INT-50`）達 `done / complete`。

## 事實基線

> 行號於 2026-11-21 核對（整合 2026-11-19 初稿與 R1～R20 實碼複審），開工當天依 ER-02 刷新。過期錨點只作線索。

| 類別 | 當前事實 | 證據 |
|---|---|---|
| `orion2` workspace | 5 個 crate：`orion-contracts`、`orion-db`、`orion-logs`、`orion-server`、`orion-test-support`；edition 2024，`rust-version = "1.98.0"`，無 `orion-worker` 或 `orion-scheduler` | `orion2/Cargo.toml:1-47` |
| `orion2` 協議與控制面 | 8 個端點；`WsMessage` 與 HTTP DTO 帶 `#[serde(deny_unknown_fields)]`；`scripts/deploy/check-proxy.py:23-57` 硬編碼檢查 `deploy/nginx.conf` 允許路徑集合與 `proxy_pass` 數 | `orion2/crates/orion-server/src/http.rs:239-251`、`orion2/crates/orion-contracts/src/ws.rs:9-80`、`orion2/scripts/deploy/check-proxy.py:23-57`、`orion2/deploy/nginx.conf:1-64` |
| `orion2` DB 鎖序、多環境冪等鍵與腳本邊界 | 2 個 forward-only 遷移（`0001`/`0002`）；`0001_schema_v1.sql:34` 與 `tasks.rs:79` 按 **`(environment_id, idempotency_key)`** 唯一；`tasks.rs:239,265` retry 鎖最新 attempt 並遞增編號（故不可用可變 `attempt_count` 作操作鍵）；**行鎖反序**：`leases.rs:573-605,691-728` 與 `target_status.rs:42-73`；`scripts/test-infra/common.sh:42` 限制 `RUN_ID` 最長 49 字元（父 ID 須 `<= 42`）；`deploy/orion-server.env.example:2` 與 `plan-long.md:5,25-32` 殘留過時內容 | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:20-66`、`orion2/crates/orion-db/src/tasks.rs:79,239,265`、`orion2/crates/orion-db/src/leases.rs:573-605,691-728`、`orion2/crates/orion-db/src/target_status.rs:42-73`、`orion2/scripts/test-infra/common.sh:37-58` |
| `mega2` 舊 Orion 退場與殘留 | `src/bellatrix/`、`src/ceres/build_trigger/`、`build_trigger_router` 已移除；`m20260912_000100_drop_orion_build_tables.rs` 須保留；`[build]`/`[orion_server]` fail-closed 拒絕。殘留：`BUILD_TRIGGER_TAG`、`authz_write_points_guard.sh:68-69`、`buck_router.rs:236`、`monorepo.rs:1007-1012`、`BuildRelates`、`mega2/docs/plan/plan-long.md:1406-1503` 等 | `mega2/src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs:1-52`、`mega2/src/api/api_doc.rs:25`、`mega2/scripts/authz_write_points_guard.sh:68-69`、`mega2/src/api/router/buck_router.rs:236` |
| `mega2` 事件通道、Webhook 與 B3 合併實碼 | (1) `storage_events`（trunk `repo.push`）已有 `pin_client_for_url`（現僅允 `Public`）；(2) Review 路徑：`create_new_cl`（`code_edit/model.rs:352-354`）已派發 `ClCreated`，但 `update_existing_cl`（`code_edit/model.rs:270-291`）與 `update_branch` 兩條變更 head 事務（`branch.rs:131-162,185-223`）漏派發 `ClUpdated` 且未原位設 `INVALIDATED`；`webhook_router.rs:23-28` 僅 CRUD；`webhook_service.rs:93` 現有單請求 10s 逾時但缺涵蓋 DNS/連線/讀取/重試之總 deadline；(3) `check_result.rs:10-21` 缺 `ci_generation`；`merge_checker/mod.rs:195-217` 批量寫回；`cl_router.rs:530-540`、`merge.rs:41-61,96-145,226-243`、`push_queue_service.rs:3281-3439` 尚無 `CiStatus` 與 head 綁定閘門 | `mega2/src/jupiter/service/storage_event_transport.rs:217,257-324,420-455`、`mega2/src/ceres/code_edit/model.rs:256-292,352-388`、`mega2/src/ceres/api_service/mono_api_service/branch.rs:32,57-59,131-223`、`mega2/src/api/router/webhook_router.rs:23-28`、`mega2/src/jupiter/service/webhook_service.rs:38-95,244-287`、`mega2/src/callisto/check_result.rs:10-21`、`mega2/src/ceres/merge_checker/mod.rs:182-217`、`mega2/src/api/router/cl_router.rs:530-540`、`mega2/src/ceres/api_service/mono_api_service/merge.rs:41-61,96-145,226-243`、`mega2/src/jupiter/service/push_queue_service.rs:3281-3439` |
| `megaui` 現況、套件名、Auth 與殘留 | Web 套件實名為 `@megaui/web`；`route.ts:30-81` 無 `Origin`/CSRF 檢查；`enterprise-session.ts:112-121,188-218` 之 `resolveWebActor` 直查權威 PG session；`GET /api/mega/cls/[n]/checks` 讀空殼 `checksView`；`home.ts:144`、`mappers.ts:96`、`workspace-cl-files.spec.ts:86` 殘留假值 | `megaui/apps/web/package.json:2`、`megaui/apps/web/app/api/mega/[...segments]/route.ts:30-81`、`megaui/apps/web/lib/enterprise-session.ts:112-121,188-218`、`megaui/packages/engine/src/services/cls/checks.ts:129-210`、`megaui/apps/web/lib/adapter/home.ts:5,144`、`megaui/packages/engine/src/services/mega2/mappers.ts:89-101` |
| 聯調與 `orion-worker` 規劃現況 | `plan-20261120-worker-runner.md`（R28 `PASS`，38 卡 `WK-01`～`WK-38` 待執行）規劃容器化 `orion-worker`、`WK-19` `ORION_ALLOW_CONTAINER_BRIDGE=1`、`deploy/compose.worker.yaml` 及 `deploy/compose.fullstack-debug.yaml`，其 `WK-04` 依賴本計劃 `DEP-WK-01`（精確 6 卡 `INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`） | `orion2/docs/plan/plan-20261120-worker-runner.md:27,86,351,1531-1535,2743-2999`、`orion2/scripts/test-infra/common.sh:37-58` |

### 當前缺口

| ID | 缺口 | 影響 | 證據 | 計劃動作 |
|---|---|---|---|---|
| GAP-01 | `mega2` 程式碼/腳本/文件殘留舊 Orion/Bellatrix 符號與過時移植計畫，缺區分歷史 migration 之大小寫不敏感守衛 | 誤導維護者或誤判歷史 migration／遺漏大小寫變體 | `mega2/src/api/api_doc.rs:25`、`mega2/scripts/authz_write_points_guard.sh:68-69`、`mega2/src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs:1` | INT-01、INT-02 |
| GAP-02 | `orion2` 殘留未 opt-in 之錯誤 loopback 範例與舊 Mega 私有路徑，須避免與 `WK-19` 橋接 Compose 衝突 | 範例無法通過 loopback 校驗、違反 `ER-11` 或誤傷橋接拓撲 | `orion2/deploy/orion-server.env.example:2`、`orion2/docs/plan/plan-long.md:5,25-32` | INT-03 |
| GAP-03 | `megaui` 殘留未接線本機 `checksView` 空殼、硬編碼 `mainCI`/`Package.ci` 與舊 stub 樣本 | UI 永遠顯示空白或假狀態 | `megaui/packages/engine/src/services/cls/checks.ts:129-210`、`megaui/apps/web/lib/adapter/home.ts:144`、`megaui/packages/engine/src/services/mega2/mappers.ts:96` | INT-04、INT-17、INT-20 |
| GAP-04 | `orion2` 任務缺 `TaskSourceRef`、列表/取消/Worker 契約與端點，且 `orion-db` 既有行鎖反序 | 無法關聯/取消任務，並發取消/完成/狀態更新具死鎖隱患 | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:20-66`、`orion2/crates/orion-db/src/leases.rs:573-605`、`orion2/crates/orion-db/src/target_status.rs:42-73` | INT-05、INT-25、INT-06、INT-27、INT-07、INT-08、INT-40、INT-41、INT-26、INT-28 |
| GAP-05 | `mega2` 缺 `check_result.ci_generation`、`PENDING` 前置＋`ABORTED` 墓碑狀態機、原位 `INVALIDATED` 高水位、`run_checks` 隔離、`update_existing_cl`/`update_branch` `ClUpdated` 派發、Merge Box 與 B3 `enabled`-gated 重驗＋head 綁定、雙傳輸器 DNS pinning 與 60s 總 deadline | 同 head 重試、`A -> B -> A` 延遲回呼或延遲在途 `PENDING` 可破壞 CI 正確性、入隊後變更 head 可繞過、更新分支後無自動 CI、慢 DNS 致簽章過期 | `mega2/src/callisto/check_result.rs:10-21`、`mega2/src/ceres/merge_checker/mod.rs:195-217`、`mega2/src/ceres/code_edit/model.rs:270-291`、`mega2/src/ceres/api_service/mono_api_service/branch.rs:131-223`、`mega2/src/jupiter/service/push_queue_service.rs:3281-3439`、`mega2/src/jupiter/service/webhook_service.rs:93` | INT-29、INT-09、INT-35、INT-37、INT-48、INT-10、INT-24、INT-38、INT-39 |
| GAP-06 | `orion2` 缺多環境複合鍵 `ci_attempt_intents`＋跨進程租約 Fencing＋穩定 retry `Idempotency-Key`＋`reserved`/`mega2_pending` 協調器＋持久 `ci_callback_outbox`、缺分離雙事件入站、缺對齊 `WK-07` 之兩段 Libra 拉碼與 `ESRCH` 取消 | 重送/跨環境鍵碰撞、`reserved` 崩潰無重送卡住、不確定提交誤補償、無法驗證雙模式觸發與舊 commit 拉碼 | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:34`、`orion2/crates/orion-db/src/tasks.rs:79,239,265`、`orion2/crates/orion-server/src/`、`orion2/crates/orion-test-support/src/bin/staging-worker.rs` | INT-36、INT-12、INT-50、INT-43、INT-11、INT-30、INT-44、INT-13、INT-42 |
| GAP-07 | `megaui` 無 `orion2` client、短效 HS256 Service JWT、同源 CSRF 寫入防護、具 2s 逾時 fail-closed 權威 SSE 代理與單路由 Builds/CL Checks 介面 | 瀏覽器無法安全檢視/控制真實建置，且存在 CSRF 與長連線撤權缺口 | `megaui/apps/web/app/api/mega/[...segments]/route.ts:30-81`、`megaui/packages/ui/src/shell/nav-config.ts:11-42` | INT-14、INT-15、INT-31、INT-16、INT-17、INT-32、INT-18、INT-19、INT-47、INT-20 |
| GAP-08 | 三倉無隔離橋接雙模式聯調 Compose（依賴 `WK-19`、動態 CA、父 `RUN_ID <= 42` 衍生子 ID `<= 49`）與單一存活生命週期煙霧＋Playwright 編排 | 跨倉契約、Review/Trunk 雙模式、B3/`A -> B -> A`/重試防過期與前端零憑證回歸無法自動化驗證 | `orion2/scripts/test-infra/common.sh:37-58`、`orion2/scripts/deploy/gen-test-ca.sh`、`orion2/docs/plan/plan-20261120-worker-runner.md:1531` | INT-21、INT-33、INT-22、INT-46、INT-49、INT-45、INT-34、INT-23 |

## 與其它計劃的關係

| 計劃/文檔 | 關係 | 本計劃處理 |
|---|---|---|
| `orion2/docs/plan/plan-20261120-worker-runner.md`（R28 `PASS`，38 卡 `WK-01`～`WK-38` 待執行） | **雙向無環跨計劃協同關係**：(1) 本計劃 Phase 1A 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）正式解鎖 **`DEP-WK-01`**（與雙方文檔及 `plan-status.md` 100% 一致）；(2) 該計劃 **`WK-19`**（`ORION_ALLOW_CONTAINER_BRIDGE=1`）解鎖本計劃 **`DEP-INT-03`**（供 `INT-21`/`INT-33`/`INT-22`/`INT-46`/`INT-49`/`INT-45`/`INT-34` 聯調）；(3) 該計劃承接 `DEFER-INT-01` 容器化 `orion-worker` 測試子集，與本計劃 `deploy/trinity-compose.yml` 零檔案及零埠衝突 | 在「發布分組與併發窗口」登記跨計劃共用檔案（`plan-long.md`、`plan-status.md`、`scripts/ci/*`、`docs/operations/server.md`）之 `ER-12` 嚴格串行提交窗口；統一採用 `orion2-${RUN_ID}` 專案名且遵守 `common.sh:42` 長度界限（子 ID `<= 49`、父 ID `<= 42`）；`INT-03`/`INT-23` 守衛放行顯式 `ORION_ALLOW_CONTAINER_BRIDGE=1` Compose；`INT-23` 收口誠實保留 `PT-05` 獨立狀態 |
| `orion2/docs/plan/plan-long.md` | 承接 `DEFER-BCP-01`、`DEFER-BCP-06`、`PT-09`（建置/檢查 BFF 與 UI 子集）及 `PT-10`（本機三倉聯調前置） | 由 `INT-03` 清理私有路徑，由 `INT-23` 誠實同步已完成子集，不提前將 `PT-05`～`PT-08` 或 Terminal 標為完成 |
| `orion2/docs/plan/plan-20261027-basic-control-plane.md` & `plan-20261030-production-rollout.md` | 前置已關閉計劃（PT-04 控制面與本地測試交付） | 複用既有 `orion-*`、`scripts/test-infra`、`check-proxy.py` 與 `gen-test-ca.sh`，不回改歷史證據 |
| `orion2/docs/plan/plan-status.md` | 單一執行狀態視圖 | 登記本計劃 50 張卡（`INT-01`～`INT-50`）、`DEP-INT-03`、`DEP-WK-01` 與更新後之 `DEFER-BCP-01`/`DEFER-INT-03`，每卡同變更同步 |
| `mega2/docs/plan/plan-long.md`（PT-06/07/08） | 過時舊計畫（曾規劃把舊 Orion 移植進 `mega2`） | 由 `INT-02` 標記廢棄並指向 `orion2`，不再承接任何舊 Orion 移植 |
| `megaui/docs/plan/plan-20261118.md` | 並行發版/企業登入計畫 | 不與其企業登入改動衝突；共用 `megaui` 時按 `ER-01` 核對工作樹狀態並串行提交 |

## 評審結論與修訂記錄

成稿前自審與 Codex R1～R20（`gpt-6.1-terra`）獨立審查按 `plan-template.md:137-150` 十二維度逐一核查並修訂（R20 終審 `PASS`：0 P0 / 0 P1 / 0 P2）：

| 維度 | 結論 | 修訂動作 |
|---|---|---|
| 合理性 | 整合前先清殘留，Phase 1A 精確 6 卡先解鎖 `DEP-WK-01`，Phase 2 以 `G-08` 家族發布點（`REL-INT-01`、`REL-INT-02`）隔離跨倉協議切換，再接 BFF/單路由 UI 與隔離雙模式聯調 | 建立 Phase 0～5 單串行 50 卡架構與 `REL-INT-01`（`INT-43`）、`REL-INT-02`（`INT-44`）`Task type = release` 發布點 |
| 可行性 | 實碼核查 `0001_schema_v1.sql:34`、`tasks.rs:79,239,265`、`mega2` `push_queue_service.rs:3281-3439`、`branch.rs`、`webhook_service.rs:93` 與 `common.sh:42` | 前向遷移 `tasks.idempotency_namespace` 對齊複合鍵、`ci_attempt_intents` 全轉換單調 `lease_epoch` fencing、結構化 `PUT /checks/ci` 回應核驗，以及 `mega2` 不依賴 head 之 `ci_aborted_generations` 持久屏障表 |
| 任務卡粒度 | 50 張卡（`INT-01`～`INT-50`）逐卡按獨立 pass/fail 謂詞計數：`implementation`/`migration`/`removal` 卡均為單行為軸、`AC <= 7/8`、非 ER-04 `VER <= 4/8`；`release` 卡 `<= 8/12`；`docs` 卡 `<= 6/20` | 34 張 `independent`、12 張 `family child`、2 張 `release`（`INT-43`/`INT-44`）、2 張 `no-release`（`INT-02`/`INT-23`），全為 `S`/`M`，零 `EX-*` |
| 依賴與順序 | 每卡均寫入 `plan-status.md` 與本計劃，依 `G-10` 組成單一嚴格無環串行鏈；Phase 1A 維持精確 6 卡解鎖 `DEP-WK-01` | 刷新 50 卡 DAG、發布分組表、依賴表、審計表與 `plan-status.md` |
| 完整性 | 封閉跨 head `A -> B -> 墓碑 -> A -> 遲來 PENDING`、過期持有者誤撤銷全 4 種轉換、`tasks` 底層鍵碰撞、`PUT(pending)` 誤將 `already_terminal` 當成功、瀏覽器/BFF 回應遺失重送鍵一致、`A -> B -> A` 舊終態與 B3 開關 | 全部反例皆具確定性狀態機不變量與跨倉 barrier/E2E 測試並納入 `INT-43`/`INT-44` 發布門 |
| 安全性 | 短效 HS256 JWT（60s）；授權後 `(environment_id, idempotency_namespace, idempotency_key)` 隔離；雙入站嚴簽 `timestamp_ascii \|\| "." \|\| raw_body`（`INT-38` `60s` 總 deadline）；雙出站 DNS IP pinning；Cookie 寫入同源 CSRF＋必填 `Idempotency-Key`；SSE 權威 PG 2s 逾時 fail-closed | 寫入 `ADR-INT-01`～`ADR-INT-06` 與對應卡安全驗收 |
| 功能正確性 | `ci_aborted_generations(cl_link, G)` 不依賴 `cl.to_hash` 落盤永久屏障；`lease_epoch` 單調 fencing 覆蓋 `mark`/`commit`/`abort`/`release` 全 4 種轉換；`PUT(pending)` 僅 `200` 且結構化 `PENDING` 方提交 attempt | 納入 `INT-29`/`INT-09`/`INT-36`/`INT-12`/`INT-50`/`INT-43` barrier 與雙提交測試 |
| 接口兼容 | 凍結 `PUT /api/v1/cl/{link}/checks/ci` 全狀態請求與結構化回應 DTO；`tasks.idempotency_namespace` 預設 `'create_task'` 100% 相容既有非 CL 呼叫與 `migrate.rs`；BFF 寫入路由強制瀏覽器穩定 `Idempotency-Key` | 寫入 `ADR-INT-03`～`05`、`INT-09`/`12`/`31`/`32`/`18`/`19`/`47` 與 `INT-43`/`44` |
| 資料流與控制流 | 單向控制流、無跨庫存取（`GC-13`）；B3 鎖內零外部網路 I/O；`ci_aborted_generations` 存於 `mega2` PG、`ci_attempt_intents`/`ci_callback_outbox` 存於 `orion2` PG | 更新 Mermaid 三服務調用圖標註 `idempotency_namespace`、`lease_epoch` 與 `ci_aborted_generations` |
| 性能與容量 | 列表分頁上限 100；B3 與 `ci_aborted_generations` 查詢純本地 PG 主鍵 `O(1)`；Mega2-First 註冊逾時 5s；協調器租約 15s/預算 60s；Webhook 全程總 deadline 60s；SSE 15s/2s 限時複查＋600s 平滑重連 | 納入性能與容量摘要表 |
| 可靠性與容錯 | `reserved`/`mega2_pending` 由協調器以新 `lease_epoch + 1` 恢復；跨 head 撤銷屏障絕不因 `stale_commit` 丟棄；瀏覽器回應遺失重送沿用原 `Idempotency-Key` 收斂 | 納入故障恢復矩陣與 barrier/E2E 測試 |
| 可維護性 | 發布點列出可複製具名非零通過數測試與兩倉真全量門；`plan-status.md` 與 `plan-20261120-worker-runner.md` 單視圖一致 | 全部驗證命令均具顯式非零 `passed >= N, failed = 0` 或退出碼 0 |

### 修訂歷史

| 時間 | 觸發 | 變更內容 | 原卡 → 新卡 | 受影響的引用 |
|---|---|---|---|---|
| 2026-11-19 05:15:00 UTC | 初稿成稿 | 按 `v2.14-orion` 模板建立三倉整合與舊版 Orion 殘留清理計劃（`INT-01`～`INT-23`） | 無 → `INT-01`～`INT-23` | `plan-status.md`、`plan-long.md` |
| 2026-11-20 03:09:24 UTC | 文檔補充 | 新增 `mega2`、`orion2`、`megaui` 三服務調用過程 Mermaid 流程圖 | 無 | `ADR-INT-01`、`ADR-INT-03`～`ADR-INT-05` |
| 2026-11-20 05:27:42 UTC | 用戶要求 | 推送與拉碼流程由 Git 統一改為 Libra | 無 | `ADR-INT-01`、流程圖、`INT-13`、`INT-22` |
| 2026-11-21 01:45:51 UTC | Codex R1 FAIL（0/11/3） | 分離雙事件端點、拆出 `INT-24`～`INT-32`（32 卡）、補 DB 鎖偏序、CSRF/SSE、`DEP-INT-03` (`WK-19`)、分域守衛、`check-proxy.py`、`@megaui/web` 與兩段 Libra／`ESRCH` | 23 卡 → 32 卡 | 全部 ADR、DAG、審計表、`plan-status.md` |
| 2026-11-21 02:03:26 UTC | Codex R2 FAIL（0/6/4） | 補 `update_existing_cl` `ClUpdated`、跨任務單調 `ci_generation`、`INT-35`、修簽章公式、拆出 `INT-33`/`INT-34`/`INT-35`（35 卡）、舊 commit 全量 fetch、SSE 2s 逾時、同步 `DEP-WK-01` 6 卡 | 32 卡 → 35 卡 | 全部 ADR、DAG、審計表、`plan-status.md`、`plan-20261120-worker-runner.md` |
| 2026-11-21 02:22:47 UTC | Codex R3 FAIL（0/4/2） | 新增 `INT-36`～`INT-45`（45 卡）：`REL-INT-01`/`INT-43` 與 `REL-INT-02`/`INT-44` 發布點、B3 重驗、`branch.rs` 寫集與雙分支派發、父 `RUN_ID <= 42` 校驗 | 35 卡 → 45 卡 | 全部 ADR、DAG、發布分組表、審計表、`plan-status.md` |
| 2026-11-21 02:37:09 UTC | Codex R4 FAIL（0/3/3） | 改採 Mega2-First 線性化、拆出 `INT-46`/`INT-47`/`INT-48`（48 卡）凍結 B3 開關語義、同步 `plan-status.md` `DEFER-INT-03`/`DEFER-BCP-01`、補齊發布點具名非零計數與真全量門、移除無入口延遲重送承諾 | 45 卡 → 48 卡 | `ADR-INT-04`、DAG、發布分組表、審計表、`plan-status.md` |
| 2026-11-21 02:50:11 UTC | Codex R5 FAIL（0/4/2） | 新增 `ci_attempt_intents` 前置去重與統一非空 DTO、原位 `INVALIDATED` 防 `A -> B -> A`、不確定提交重查協調、拆出 `INT-49`/`INT-50`（50 卡）與 `INT-38` 全程 60s deadline | 48 卡 → 50 卡 | `ADR-INT-04`、DAG、發布分組表、審計表、`plan-status.md` |
| 2026-11-21 03:01:39 UTC | Codex R6 FAIL（0/4/1） | 補 `request_payload_json`＋`reserved`/`mega2_pending` 協調器、`ABORTED` 墓碑、多環境複合主鍵、強制穩定 retry `Idempotency-Key` 與 `aborted` 持久終態重播 | 維持 50 卡 | `ADR-INT-04`、`INT-09`/`12`/`14`/`31`/`36`/`43`/`50`、`plan-status.md` |
| 2026-11-21 03:14:26 UTC | Codex R7 FAIL（0/4/1） | 新增 `ci_aborted_generations` 跨 head 屏障、全 4 項 `lease_epoch` fencing、`tasks.idempotency_namespace`、結構化 `PUT /checks/ci` 回應與 BFF 缺鍵 `400` | 維持 50 卡 | `ADR-INT-04`/`05`、`INT-06`/`09`/`11`/`12`/`18`/`19`/`29`/`30`/`31`/`32`/`36`/`43`/`44`/`47`/`50`、`plan-status.md` |
| 2026-11-21 03:20:50 UTC | Codex R8 FAIL（0/2/2） | 解歧 `503 ci_checks_disabled` vs `404 cl_not_found`、補齊協調器 `'mega2_pending'` 恢復分支、CL 觸發綁定 `{ idempotencyKey, commitSha }` 與統一全 4 項 `lease_expires_at > now()` | 維持 50 卡 | `ADR-INT-04`/`05`、`INT-09`/`12`/`18`/`32`/`36`/`43`/`50`、`plan-status.md` |
| 2026-11-21 03:27:27 UTC | Codex R9 PASS（0/0/3 P2 實施前收口） | 凍結 `running`→`PENDING`、`cancelled`→`CANCELLED`、持久化 `recovery_deadline_at` 與 CL 觸發重播草稿 | 維持 50 卡 | `ADR-INT-04`/`05`、`INT-09`/`12`/`14`/`18`/`32`/`36`/`40`/`41`/`43`/`48`、`plan-status.md` |
| 2026-11-21 03:33:22 UTC | Codex R10 FAIL（0/0/4 P2 收口） | 移除 `INT-40`/`41` 遷移依賴，於 `0004` 後 `INT-36`/`12` 新增 `GET /v1/tasks/idempotency/{key}` 覆蓋在途＋不可變 attempt 1，統一 `CANCELLED` 與 `aborted` 衝突規則 | 維持 50 卡 | `ADR-INT-04`/`05`、`INT-09`/`12`/`14`/`18`/`32`/`36`/`40`/`41`/`43`、`plan-status.md` |
| 2026-11-21 03:36:54 UTC | Codex R11 FAIL（0/0/1 P2 收口） | `INT-32` Step B 失敗前二次權威重查與統一回應 DTO（移除 `replayed` 布林） | 維持 50 卡 | `ADR-INT-05`、`INT-32`、`plan-status.md` |
| 2026-11-21 03:40:19 UTC | Codex R12 FAIL（0/0/1 P2 對齊） | 對齊 `INT-32` 併發雙 `404` 與 `INT-12` 在途 `503` 語義並固定雙交錯測試 | 維持 50 卡 | `INT-32`、`plan-status.md` |
| 2026-11-21 03:43:44 UTC | Codex R13 FAIL（0/0/1 P2 凍結） | 凍結 `INT-12` `503 intent_in_flight`＋`Retry-After: 2` → `INT-14` `OrionIntentInFlightError` → `INT-32` `503 TRIGGER_IN_FLIGHT_RETRYABLE` 契約 | 維持 50 卡 | `ADR-INT-04`/`05`、`INT-12`/`14`/`32`/`43`、`plan-status.md` |
| 2026-11-21 03:47:31 UTC | Codex R14 FAIL（0/1/1） | 統一 `404 ErrorEnvelope { error.code: "idempotency_key_not_found" }`、`INT-14` 明列兩種 `503`＋`404` 測試、`INT-32` 貫穿真實分類器 | 維持 50 卡 | `INT-12`/`14`/`32`、`plan-status.md` |
| 2026-11-21 03:53:44 UTC | Codex R15 FAIL（0/2/0） | 全計劃統一為根目錄 `pnpm --dir ../megaui test <path>` 與 `lint:deps`，於 `INT-14` 公開 `./services/orion2` 子路徑匯出 | 維持 50 卡 | `INT-04`/`14`/`15`/`31`/`16`/`17`/`32`/`18`/`19`/`20`、測試矩陣、`plan-status.md` |
| 2026-11-21 03:58:27 UTC | Codex R16 FAIL（0/1/1） | `INT-19` 寫入集納 `nav-config.test.ts`/`keys.test.ts`；`INT-18`/`19`/`47`/`34` 依 `CMD-07` 補 `catalog/<spec>.md` | 維持 50 卡 | `INT-18`/`19`/`47`/`34`、文檔收口、`plan-status.md` |
| 2026-11-21 04:01:49 UTC | Codex R17 FAIL（0/1/1） | `INT-34` 納入 `playwright.config.ts` `testIgnore` 與 `playwright.trinity-live.config.ts`；追溯表 `INT-18` 文檔欄同步為 `` `catalog/workspace-cl-files.md`、`TEST-CATALOG.md` `` 並逐卡核對全部帶 `ER-06` 卡片與追溯表一致無 `N/A` 漂移 | 維持 50 卡 | `INT-18`、`INT-34`、追溯表、`plan-status.md` |
| 2026-11-21 04:08:00 UTC | Codex R18 FAIL（0/1/2） | `INT-34` 改用獨立 `--list` 檢查＋`--reporter=json` `TRINITY_LIVE_ENV_REQUIRED` fail-closed 驗證門、`Deliverables` 補列 `megaui/playwright.config.ts`、修正 R17 修訂紀錄移除倉外腳本宣稱 | 維持 50 卡 | `INT-34`、修訂歷史、`plan-status.md` |
| 2026-11-21 04:10:27 UTC | Codex R19 FAIL（0 P0 + 1 P1 + 0 P2 消除 `INT-34` VER #1 `pipefail` + `rg -q` SIGPIPE 風險） | **P1-1（`INT-34` 預設收集驗證改用 here-string 並顯式分流退出碼）**：將 `printf ... \| rg -q` 改為 `rg -q 'workspace-cl-files\.spec\.ts' <<< "$list_out"` 與 `rc=0; rg -q 'trinity-orion-live\.spec\.ts' <<< "$list_out" \|\| rc=$?`，明確區分命中（`0` 失敗）、未命中（`1` 通過）與 `rg` 搜尋錯誤（非 `0/1` 失敗），徹底消除長輸出下 `pipefail` + `rg -q` 觸發 SIGPIPE 誤判 | 維持 50 卡（`INT-01`～`INT-50`） | `INT-34`、`plan-status.md` |

## 已決議設計決策

偏離本節必須先改計劃。

### ADR-INT-01: 三倉職責邊界、不復辟舊 Orion 與 Worker 計劃分工

- **Status:** Accepted
- **Context:** `mega2` 已刪除舊 Orion/Bellatrix 表並拒絕 `[build]`/`[orion_server]`；`orion2` 已完成獨立 `orion.v1` 控制面且已定稿 `plan-20261120-worker-runner.md`（R28 `PASS`）；`megaui` 採嚴格 BFF 邊界。
- **Decision:**
  - `orion2` 是唯一建置控制面，擁有獨立 PostgreSQL 與 RustFS，不讀寫 `mega2` 或 `megaui` 資料庫（`GC-13`）。
  - `mega2` 是程式碼、CL、Merge Box 與產物真相源，絕不重新引入構建佇列、Bellatrix 或舊 Orion 資料表，亦不在 B3 事務持鎖期間發起外部網路請求。
  - `megaui` BFF 是唯一使用者入口與 `orion2` 控制面 HTTP/SSE 呼叫端；瀏覽器僅持有 `megaui` session cookie，嚴禁接觸 `orion2` Service JWT 或 S3 憑證。
  - **與 `plan-20261120-worker-runner.md` 分工**：本計劃 Phase 1A 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）解鎖 `DEP-WK-01`；本計劃以 `staging-worker`（`INT-13`/`INT-42`）作整合驗證器；正式容器化 `orion-worker` 與 `WK-19`（解鎖本計劃 `DEP-INT-03`）由 `plan-20261120-worker-runner.md` 交付。
- **Alternatives considered:** 由 `mega2` 直接輪詢 `orion2` DB 或在 B3 鎖內做跨網 RPC（拒絕：違反 `GC-13` 並將全域寫鎖暴露於網路延遲）。
- **Consequences:** 兩份計劃透過 `DEP-WK-01` 與 `DEP-INT-03` 無環銜接，三倉邊界與故障域完全隔離。
- **Revisit when:** 導入多租戶控制面閘道或獨立 API Gateway 時。

### ADR-INT-02: 舊版 Orion / Bellatrix 殘留分域清理與安全守衛策略

- **Status:** Accepted
- **Context:** 三倉殘留舊符號、過時文件、未 opt-in 橋接之錯誤 S3 範例與假 CI 狀態；同時須保護 `mega2` 歷史 migration checksum，且不得與 `ORION_ALLOW_CONTAINER_BRIDGE=1` 隔離橋接 Compose 衝突。
- **Decision:**
  - **`mega2`**：`mega2/scripts/check-no-legacy-orion.sh` 採大小寫不敏感 `rg -ni`，以精確檔名白名單僅排除 `src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs` 及自身（`--self-test` 驗證大小寫注入皆非零）。
  - **`orion2`**：`orion2/scripts/deploy/check-orion2-hygiene.sh` 禁 `plan-long.md` 私有路徑，並僅對未宣告 `ORION_ALLOW_CONTAINER_BRIDGE=1` 之 loopback 檔案禁非 loopback `ORION_S3_ENDPOINT`，放行顯式橋接 Compose。
  - **`megaui`**：淘汰本機 `checksView`、寫死之 `mainCI`/`Package.ci` 與 `github-actions` 舊樣本，以大小寫不敏感 `rg -ni` 守門。
- **Alternatives considered:** 全目錄無差別大小寫敏感 `rg`（拒絕：漏檢 `Bellatrix` 或誤傷歷史 migration 與橋接 Compose）。
- **Consequences:** 守衛無盲區且不誤傷歷史遷移或 Worker 計劃。
- **Revisit when:** 未來 `mega2` 重建全新空庫基線快照（squash migrations）時。

### ADR-INT-03: `orion.v1` 精確契約凍結、相容矩陣與 `orion-db` 全域行鎖偏序

- **Status:** Accepted
- **Context:** `DEFER-BCP-01` 與 `DEP-WK-01` 需要完整凍結的 DTO 規格；既有 `WsMessage` 採 `#[serde(deny_unknown_fields)]`；既有 `orion-db` 存在 `leases.rs` 與 `target_status.rs` 之行鎖反序。
- **Decision:**
  1. **精確凍結契約（維持 `namespace = "orion.v1"`、`version = 1`、`#[serde(deny_unknown_fields)]`）**：
     - **`TaskSourceRef`**（`INT-05`）：`repo_path`（`^/[A-Za-z0-9._/-]{0,511}$`，禁 `..`/`\\`/`\\0`/空白/`@`/`?`/`#`）、`commit_sha`（40 或 64 位小寫 hex）、`cl_link: Option<String>`（`validate_id`）、`ref_name: Option<String>`（1..=256 bytes，禁空白/`..`/`\\`/控制字元且不以 `-` 開頭）；以 `#[serde(default, skip_serializing_if = "Option::is_none")]` 加入 `TaskCreateRequest`、`TaskGetResponse`、`WsMessage::Task`。
     - **`TaskCancelResponse` / `WsMessage::Cancel`**（`INT-25`）：`TaskCancelResponse { namespace, version, task_id, attempt_id?, status: "cancelled" }`；`WsMessage::Cancel { namespace, version, worker_id, task_id, attempt_id, lease_id }`（`type = "cancel"`）。
     - **`TaskSummaryItem` / `TaskListResponse`**（`INT-40`）：`GET /v1/tasks`（`task.read`）依 `(created_at DESC, task_id DESC)` 排序、`limit` `1..=100`（預設 50）、URL-safe base64 no-pad cursor `{created_at_rfc3339_nanos}|{task_id}`。
     - **`WorkerSessionItem` / `WorkerSessionListResponse`**（`INT-26`）：`GET /v1/workers/status`（`task.read`）依 `worker_id ASC` 分頁（`limit` `1..=100`）。
  2. **`#[serde(deny_unknown_fields)]` 相容矩陣**：`source == None` 省略鍵值 100% 相容既有測試；workspace 內 `orion-server` 與所有 worker 共用 `orion-contracts` 鎖步升級；未升級連線遇解析錯優雅斷開不崩潰。
  3. **`orion-db` 全域行鎖偏序與取消線性化（`INT-27`、`INT-08`）**：
     - 單一偏序：**`environments < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`**（多行按主鍵升序；僅持 `lease_id`/`attempt_id` 者先無鎖查 `task_id` 再依序 `FOR UPDATE` 重驗）。
     - `tasks FOR UPDATE` 提交為唯一線性化點；後置非阻塞 WS `Cancel` 失敗時 DB 取消仍權威且舊 `lease_id` 寫幀一律回 `stale_lease`。
- **Alternatives considered:** 升版到 `orion.v2`（拒絕：造成無必要的版本分裂）。
- **Consequences:** Phase 1A 6 卡即解鎖 `DEP-WK-01`，並消除 `orion-db` 死鎖反序。
- **Revisit when:** 引入異步跨版本 worker 群集需能力協商時。

### ADR-INT-04: `mega2` ↔ `orion2` 命名空間對齊複合鍵・單調 `lease_epoch` Fencing・跨 Head `ci_aborted_generations` 屏障（`REL-INT-01`）與雙分離安全事件通道（`REL-INT-02`）

- **Status:** Accepted
- **Context:** 跨兩獨立 PG 資料庫（`GC-13`）實現嚴格可線性化、免卡死且多環境隔離的 CI 狀態機，須同時滿足：(a) `tasks` 唯一約束升級為 `(environment_id, idempotency_namespace, idempotency_key)` 端到端對齊複合 intent 鍵且 100% 維持既有 `create_task` 相容；(b) `ci_attempt_intents` 每次逾期接管遞增單調 `lease_epoch`，覆蓋 `mark`/`commit`/`abort`/`release` 全 4 種持有者轉換防過期持有者誤撤銷；(c) `mega2` 以不依賴當前 `cl.to_hash` 之持久表 `ci_aborted_generations (cl_link, ci_generation)` 鎖定撤銷屏障，徹底免疫 `A -> B -> 墓碑 -> A -> 遲來 PENDING`；(d) `PUT /checks/ci` 回傳結構化回應 DTO，僅明確確認有效 `PENDING` 方提交 attempt；(e) `reserved`/`mega2_pending` 由背景協調器自動收斂；(f) head 變更原位 `INVALIDATED` 保留高水位與 B3 `[ci_checks].enabled` 閘門；(g) Review Webhook 受 `60s` 全程總 deadline 約束。
- **Decision:**
  1. **命名空間對齊複合鍵＋單調 `lease_epoch` Fencing＋跨 Head `ci_aborted_generations` 屏障（`REL-INT-01`：`INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50` → 發布點 `INT-43`）**：
     - **凍結跨倉統一全欄位非空請求 DTO 與結構化回應 DTO（`PUT /api/v1/cl/{link}/checks/ci`）**：請求無論 `pending`/`running`、`passed`/`failed`/`cancelled` 或 `aborted`，`commit_sha`、`task_id`、`attempt_id`、`ci_generation (> 0)`、`occurred_at`、`status`、`summary` 全為必填非空，僅 `details_url` 可空；成功 `200` 回傳結構化 `{ outcome, current_status, ci_generation }`，衝突 `409` 回傳 `{ code, current_status?, ci_generation? }`：
       ```json
       {"commit_sha":"<40-or-64-hex>","task_id":"tsk_01...","attempt_id":"att_01...","ci_generation":12,"occurred_at":"2026-11-21T02:00:00Z","status":"pending","summary":"Queued in orion2"}
       ```
       ```json
       {"outcome":"pending_registered","current_status":"PENDING","ci_generation":12}
       ```
       ```json
       {"commit_sha":"<40-or-64-hex>","task_id":"tsk_01...","attempt_id":"att_01...","ci_generation":12,"occurred_at":"2026-11-21T02:01:30Z","status":"passed","summary":"All targets succeeded","details_url":"/workspace/builds/tsk_01..."}
       ```
       ```json
       {"commit_sha":"<40-or-64-hex>","task_id":"tsk_01...","attempt_id":"att_01...","ci_generation":12,"occurred_at":"2026-11-21T02:00:10Z","status":"aborted","summary":"Intent aborted prior to Orion commit"}
       ```
     - **Step 1 — 命名空間端到端對齊與單調 `lease_epoch` 預留（`INT-36`、`INT-12`）**：
       - `0004` 為 `tasks` 新增 `idempotency_namespace TEXT NOT NULL DEFAULT 'create_task'` 並將唯一約束升級為 **`UNIQUE (environment_id, idempotency_namespace, idempotency_key)`**（100% 相容既有 `POST /v1/tasks` 與 `migrate.rs`）；端到端映射：
         - `create_task`：intent `(auth_env, 'create_task', '', Idempotency-Key)` → `tasks(auth_env, 'create_task', Idempotency-Key)`；
         - `webhook_cl`：intent `(default_env, 'webhook_cl', 'mega2-cl', event_id)` → `tasks(default_env, 'webhook_cl', 'mega2-cl-' || event_id)`；
         - `storage_event`（`INT-11`）：`tasks(default_env, 'storage_event', 'mega2-se-' || event_id)`；
         - `retry_task`：啟用回呼且任務帶 `cl_link` 時強制穩定 `Idempotency-Key` 標頭（缺漏回 `400 invalid_request`，禁由 `attempt_count` 推導），對應 `(auth_env, 'retry_task', task_id, Idempotency-Key)`。
       - 預留寫入 `request_payload_json`、`(task_id, attempt_id, G)`、`lease_owner`、**`lease_epoch`（初始 `1`，每次逾期接管原子 `+1`）**、`lease_expires_at = now() + 15s` 與**不可變持久化 `recovery_deadline_at = created_at + 60s`（跨所有接管、反覆 `5xx` 與進程重啟累計永不重置）**：`request_hash` 不符回 `409`；`committed` 回原結果零呼叫 `mega2`；`aborted` 重播持久錯誤零呼叫 `mega2`；他人有效租約固定回 `503`＋`Retry-After: 2`＋`ErrorEnvelope { error.code: "intent_in_flight" }`（區別於一般 `503 unavailable`）。
       - **統一全 4 項操作 Fencing**：`mark_ci_intent_mega2_pending`、`commit_task_or_retry_from_intent`、`abort_ci_intent_if_uncommitted` 與 `release_ci_intent_lease` 全部 4 項持有者操作皆在單一事務行鎖內**統一原子驗證 `lease_owner = $owner AND lease_epoch = $epoch AND lease_expires_at > now()`**（加上預期 `state`）；無論租約為「已過期未接管」或「已由新 `epoch` 接管」，失配一律回 **`Err(StaleIntentLease)` 零寫入零 outbox**。
     - **Step 2 — 唯一跨倉線性化點、完整 6 狀態對照、無歧義錯誤碼與跨 Head 持久撤銷屏障 `ci_aborted_generations`（`INT-29`、`INT-09`）**：
       - 錯誤碼嚴格可區分：`[ci_checks].enabled == false` 固定回 **`503 { code: "ci_checks_disabled" }`**（禁回 `404`）；僅啟用且 CL 確不存在時回 **`404 { code: "cl_not_found" }`**。
       - **完整 6 輸入狀態凍結**：`pending` → 寫/保 `PENDING`；**`running` 明確映射至儲存狀態 `PENDING`**（同四元組原位更新摘要，回 `200 already_pending`）；`passed` → `PASSED`、`failed` → `FAILED`、**`cancelled` 明確儲存為終態 `CANCELLED`**（均僅允許自匹配 `PENDING` 轉換，同四元組同終態重送回 `200 already_terminal`，後續 `pending`/`running` 或不同終態回 `409 already_terminal`）；`aborted` → 跨 head 寫入 `ci_aborted_generations(cl_link, G)` 並將匹配 `(G, PENDING)` 轉 `ABORTED`。**B3（`enabled=true`）僅放行 `status == "PASSED"`，其餘（`PENDING`/`FAILED`/`CANCELLED`/`ABORTED`/`INVALIDATED`/缺列）一律 fail-closed 拒併。**
       - 持租約者送 `PUT(status="pending")`；`mega2` 鎖 **`mega_cl FOR UPDATE -> check_result FOR UPDATE`**：
         - **先查 `ci_aborted_generations(cl_link, G)`**（命中一律回 **`409 generation_aborted`** 零寫入）；再驗 `Open`（`409 cl_not_open`）與 `commit_sha == cl.to_hash`（`409 stale_commit`）；
         - 同四元組已為 `PENDING` 回 **`200 { outcome: "already_pending", current_status: "PENDING", ci_generation: G }`**；同四元組已為任一終態（`PASSED`/`FAILED`/`CANCELLED`/`ABORTED`）一律回 **`409 already_terminal`**（嚴禁回 `200`）；新/更高代寫入 `PENDING` 回 **`200 { outcome: "pending_registered", current_status: "PENDING", ci_generation: G }`**；低代回 `409 stale_generation`。
       - **`PUT(status="aborted")` 跨 head 屏障**：於 `mega_cl -> check_result` 鎖內**不依賴 `cl.to_hash` 或 `cl.status`**（僅若 `check_result` 已匹配同四元組且為任一非 `ABORTED` 終態 `PASSED`、`FAILED` 或 **`CANCELLED`**，嚴禁寫入 `ci_aborted_generations` 並回 `409 already_terminal`），原子寫入 `ci_aborted_generations (cl_link, G, commit_sha, task_id, attempt_id)`（僅若 `check_result` 當前匹配 `(G, PENDING)` 順帶原位轉 `ABORTED`，絕不覆寫其他 commit/高代列），回 **`200 { outcome: "aborted_recorded" | "already_aborted", current_status: "ABORTED", ci_generation: G }`**。
     - **Step 3 — 嚴格 `PENDING` 核驗、冪等提交、持久化 `recovery_deadline_at` 雙分支協調器與 Outbox（`INT-12`、`INT-50`）**：
       - `orion-server` **僅當 `PUT(pending)` 回 `200` 且 `{ outcome IN ("pending_registered","already_pending"), current_status == "PENDING", ci_generation == G }` 時**，方得以 `(owner, epoch)` 推進 `'mega2_pending'` 並提交 `orion-db`；遇任何 `409`（含 `generation_aborted`/`already_terminal`）嚴禁提交新 attempt；遇 `StaleIntentLease` 立即中止零補償並重查。
       - 背景協調器（每 5s tick）以 `claim_expired_ci_intents` 領取新 `(reconciler_owner, epoch + 1, lease_expires_at = now() + 15s)` 並嚴格依持久化 **`intent.recovery_deadline_at`**（首次預留 `+60s`，跨接管與重啟累計永不重置）處理兩狀態：若 `build_attempts(attempt_id)` 已存在即轉 `'committed'`；若不存在且 `now() >= recovery_deadline_at` 直接原子撤銷並排 `'abort_tombstone'`；若 `now() < recovery_deadline_at`，則**對 `'reserved'` 與 `'mega2_pending'`（含 `mark` 後提交前崩潰且客戶端不重送）均以單次 `5s`（`<< 15s`）重送冪等 `PUT(G, pending)` 重新核證 `mega2`**：確認 `200 PENDING` 後（`'reserved'` 先 `mark` 再 `commit`，`'mega2_pending'` 直接 `commit`）依 `request_payload_json` 提交；遇 `409`/永久錯誤原子撤銷並排 `'abort_tombstone'`；遇 `5xx`/逾時釋租約下輪重試；執行中停頓逾 15s 則因 `StaleIntentLease` 安全退出交由 `epoch + 1` 接手。
       - `INT-50` 交付 `'abort_tombstone'` **僅於 `200`（`aborted_recorded`/`already_aborted`）、經驗證 JSON `code == "cl_not_found"` 之 `404` 或 `409 already_terminal` 結案**；`503 ci_checks_disabled` 與未帶 `cl_not_found` 之通用 `404` 一律跨重啟重試，絕不丟棄屏障。
     - **終態前置＋原位 `INVALIDATED` 高水位防 `A -> B -> A`（`INT-09`、`INT-35`）**：`CheckerRegistry::run_checks` 顯式排除 `CheckType::CiStatus`；`update_existing_cl` 與 `update_branch` 雙變更 head 分支原位設 `status = "INVALIDATED"`、清空 `ci_task_id`/`ci_attempt_id` 並保留 `ci_generation` 高水位（不清除 `ci_aborted_generations`）；一般終態嚴禁於空列或 `INVALIDATED` 直接寫入（`409 not_registered`）。
     - **Merge Box＋入隊前檢查＋B3 `enabled`-Gated 最終落地閘門（`INT-37`、`INT-48`）**：`mega2` 啟動載入 `ctx.storage.config().ci_checks.enabled`（預設 `false`）；`false` 跳過 `CiStatus` 零回歸（B3 仍始終驗 `mega_cl FOR UPDATE` 與 `cl.to_hash == row.new_id`）；`true` 時鎖定重驗 `commit_id == cl.to_hash && status == "PASSED"`（零鎖內網路 I/O）。
  2. **雙分離安全事件通道、60s 全程 Deadline 與 DNS Pinning（Trunk `INT-10`/`INT-11`；Review `REL-INT-02`：`INT-24`/`INT-38`/`INT-39`/`INT-30` → 發布點 `INT-44`）**：
     - **通道 A — Trunk `storage_events`**（`INT-10`、`INT-11`）：`POST /v1/integrations/mega2/storage-events`，`hex:<64..512 hex>`（32..=256 bytes）key，規範簽章輸入為 **`X-Mega2-Timestamp 原始 ASCII 字節 || b"." || 原始 HTTP body 字節`**，`tasks.idempotency_namespace = 'storage_event'`、`idempotency_key = mega2-se-{event_id}`，`cl_link = None`。
     - **通道 B — Review `cl-webhooks`**（`INT-24`、`INT-38`、`INT-39`、`INT-30`）：`update_existing_cl` 與 `update_branch` 雙變更 head 分支提交後派發 `WebhookEvent::ClUpdated`（無變更零派發）。`WebhookService` 於重試外單次生成穩定 `event_id`＋`timestamp` 與 **`WEBHOOK_DELIVERY_TOTAL_DEADLINE = 60s`**（涵蓋 DNS/連線/讀取/排程/全部 1..=3 次重試，單嘗試 `min(10s, remaining)`，超時即停送記失敗），送出 **`X-Mega-Signature-V2: sha256=<hex>`**（UTF-8 secret `>= 32` bytes，規範簽章輸入為 **`X-Mega-Timestamp 原始 ASCII 字節 || b"." || 原始 HTTP body 字節`**）。自動重試全敗時不回滾提交且維持 fail-closed，恢復統一由 **`INT-32` `POST /api/mega/cls/[n]/checks/trigger`** 或受權 `orion2 POST /v1/tasks` 觸發。`orion2` `POST /v1/integrations/mega2/cl-webhooks` 僅接受 V2 簽章，以 `(default_env, 'webhook_cl', 'mega2-cl', event_id)` 與 `tasks.idempotency_namespace = 'webhook_cl'` 經 `INT-12` 建置任務。
     - **雙傳輸器一致 SSRF/DNS Pinning（`INT-10`、`INT-39`）**：預設嚴格公網 HTTPS；顯式 opt-in `allowed_private_cidrs`（禁通配/link-local/metadata）、`allow_loopback_http`（限 `127.0.0.0/8` 與 `::1/128`；非 loopback 私網強制 HTTPS＋可選 `extra_ca_cert_file`）；全解析 IP 核驗＋每請求 IP-pinned `reqwest::Client`（`resolve` + `no_proxy()` + `Policy::none()` + TLS hostname 驗證）。
- **Alternatives considered:** 墓碑綁定當前 `cl.to_hash`、未對 `mark`/`abort`/`release` 強制 `lease_epoch`、保留 `tasks(environment_id, idempotency_key)` 單命名空間或將 `200 already_terminal` 當有效 `PENDING`（拒絕：R7 複審已證明分別會在 `A -> B -> A`、過期持有者競態、同字串雙提交與已撤銷重送下破壞不變量）。
- **Consequences:** 全協議在任意重送、跨 head 切換、過期持有者競態與進程崩潰下皆具嚴格確定收斂性與 fail-closed 安全性。
- **Revisit when:** `mega2` 導入事件佇列中介層統一承載外部事件時。

### ADR-INT-05: `megaui` BFF Service JWT、客戶端穩定 `Idempotency-Key`、同源 CSRF 與具查詢逾時 Fail-Closed 權威 SSE 複查

- **Status:** Accepted
- **Context:** `megaui` `route.ts:30-81` 無 `Origin`/CSRF 檢查；若 BFF 於缺鍵時自行隨機生成 `Idempotency-Key`，回應遺失後瀏覽器重送無法沿用同一原鍵；`enterprise-session.ts:112-121,188-218` 之 `resolveWebActor` 已採 `disableCookieCache: true` 直查權威 PG session；長連線 SSE 須同時防撤權滯後與 DB 掛起。
- **Decision:**
  - Server-only `@megaui/engine/services/orion2` 簽發短效 HS256 JWT（`TTL = 60s`、帶 `kid`、唯一 `jti`、最小單一 `scope`）；瀏覽器零接觸 JWT。
  - 所有 Cookie 認證 Orion 寫入路由共用 `requireSameOriginCsrf(request)`（缺/跨站 `Origin` 或 `Sec-Fetch-Site: cross-site` 一律回 `403 CSRF_ORIGIN_REJECTED`）；且**建置提交／重試／CL 觸發寫入路由（`INT-31`、`INT-32`）強制要求瀏覽器端提供合法穩定 `Idempotency-Key` 標頭（嚴禁 BFF 缺鍵自生成；缺漏或非法回 `400 IDEMPOTENCY_KEY_REQUIRED` 零上游呼叫）**；其中 `INT-32`（CL 觸發）採兩階段＋失敗前二次權威重查設計：Step A 先呼叫 `INT-12` `GET /v1/tasks/idempotency/{Idempotency-Key}`（`committed` 回統一冪等 DTO `{ taskId, attemptId: initial_attempt_id, status: "accepted" }`、`in_flight` 回 `503 TRIGGER_IN_FLIGHT_RETRYABLE`、`aborted` 重播持久錯誤、來源不符回 `409 IDEMPOTENCY_CONFLICT`）；Step B 僅於 `404` 時向 `mega2` 核驗當前 CL commit 集合，若未命中必於回 `400 INVALID_CL_COMMIT` 前再執行一次 `GET /v1/tasks/idempotency/{Idempotency-Key}` 二次權威重查（消除查詢後預留再強推競態），確保瀏覽器 UI（`INT-18`、`INT-19`、`INT-47`）於任何併發與回應遺失場景皆確定收斂。
  - SSE 代理（`INT-16`）建連前驗 `resolveWebActor`、RBAC 與跨站來源；串流期間每 `ORION2_SSE_RECHECK_INTERVAL_MS`（預設 `15_000ms`）以單次逾時 `ORION2_SSE_RECHECK_TIMEOUT_MS`（預設 `2_000ms`）呼叫權威 `resolveWebActor`，凡登出/撤權/DB 錯/查詢逾時一律 **fail-closed 立即中止上下游串流**（總上界 `<= 18s`）；達 600s 上限發 `retry:` 由瀏覽器帶 `Last-Event-ID` 換新 60s JWT 無縫續傳。
- **Alternatives considered:** BFF 缺鍵隨機生成 `Idempotency-Key` 或 SSE 依賴瀏覽器 cookie 快取（拒絕：回應遺失重送重複建置，且撤權滯後或 DB 掛起將無限放行）。
- **Consequences:** 滿足 `PT-09`、`P-04` 最小權限、端到端原鍵重播冪等與可驗證有界撤權。
- **Revisit when:** `megaui` 切換至 OIDC token exchange 或雙向 mTLS 閘道時。

### ADR-INT-06: 隔離橋接三倉聯調（依賴 `WK-19`）、父/子 `RUN_ID` 長度界限與單一編排雙模式生命週期

- **Status:** Accepted
- **Context:** `orion-server`/`orion-logs` 預設限制 loopback，橋接 opt-in 由 `plan-20261120-worker-runner.md` `WK-19` 提供；`common.sh:42` 限制 `RUN_ID` 最長 49 字元，故 `trinity-smoke.sh` 衍生 `-review`(+7) 與 `-trunk`(+6) 須限制父 ID `<= 42` 字元；且 Playwright Live E2E 必須在 Stage 1 環境存活窗口內執行。
- **Decision:**
  - `INT-21`/`INT-33`/`INT-22`/`INT-46`/`INT-49`/`INT-45`/`INT-34` 顯式依賴 `DEP-INT-03`（`WK-19` `ORION_ALLOW_CONTAINER_BRIDGE=1`），使用獨立 `deploy/trinity-compose.yml`＋`deploy/trinity-nginx.conf`（預設非重疊埠 `18000/18443/17001/17002`）與 `gen-test-ca.sh` 動態測試 CA。
  - **凍結父/子 `RUN_ID` 長度與生成規則**：單模式啟停腳本（`INT-33`）呼叫 `common.sh` `require_run_id`（`^[a-z0-9][a-z0-9-]{0,48}$`，最長 **49 字元**）；雙模式編排器 `trinity-smoke.sh`（`INT-22`/`INT-46`/`INT-49`/`INT-45`）啟動前校驗父 `RUN_ID` 符合 **`^[a-z0-9][a-z0-9-]{0,41}$`**（最長 **42 字元**），衍生 `-review`（`<= 49`）與 `-trunk`（`<= 48`），以 `--self-test-run-id` 驗證 42/43 邊界與雙清理。
  - 單一外層 `trap` 依序驅動 Stage 1（`orion2-${RUN_ID}-review`：正向＋CI 線性化/`A -> B -> A`＋認證簽章負向＋`--with-e2e` Live Playwright → 拆毀）與 Stage 2（`orion2-${RUN_ID}-trunk`：Trunk 煙霧 → 拆毀），全程保證零殘留。
- **Alternatives considered:** 不限父 `RUN_ID` 長度或拆開煙霧與 Playwright 生命週期（拒絕：衍生子 ID 越界或 E2E 連已銷毀環境）。
- **Consequences:** 雙模式隔離無串擾、長度邊界確定可測且與 Worker 計劃零衝突。
- **Revisit when:** 遷移至 Kubernetes 測試命名空間執行跨倉 E2E 時。

### 三服務調用流程圖（複合鍵去重・Mega2-First・`ABORTED` 墓碑與雙閉環）

```mermaid
sequenceDiagram
    autonumber
    actor Dev as 開發者 / 瀏覽器
    participant UI as megaui (Next.js + BFF)
    participant Mega as mega2 (Monorepo / CL / B3 / Artifacts)
    participant Proxy as orion-proxy (TLS + CIDR + 白名單)
    participant Orion as orion2 (orion-server + PG Intents/Outbox + S3)
    participant Worker as staging-worker (orion.v1 WS)

    Note over Dev,Worker: 通道 B：Review 模式（複合鍵租約 + Mega2-First + ABORTED 墓碑 + 原位 INVALIDATED + B3 鎖定重驗）
    Dev->>Mega: libra push 或 update_branch（變更 CL head）
    Mega->>Mega: 同事務 mega_cl -> check_result：原位設 INVALIDATED（保留 ci_generation 高水位）
    Mega-->>Proxy: POST /v1/integrations/mega2/cl-webhooks<br/>HTTPS + DNS Pinning + X-Mega-Signature-V2（60s 總 deadline）
    Proxy->>Orion: 轉發（驗證 V2 簽章 / ±300s / 複合鍵 (env, webhook_cl, mega2-cl, event_id)）
    Orion->>Orion: Step 1：reserve_ci_intent 預存 request_payload_json + (task_id, attempt_id, G) + (lease_owner, lease_epoch)<br/>（committed 零呼叫 Mega；aborted 重播原錯；全 4 項轉換原子驗 lease_epoch）
    Orion->>Mega: Step 2（跨倉線性化點）：同步 PUT /checks/ci 全欄位非空 DTO (status=pending)
    Mega->>Mega: 事務鎖 mega_cl -> check_result：先查 ci_aborted_generations(cl, G) 拒復活，驗 Open/to_hash/G 寫 PENDING
    Mega-->>Orion: 200 {outcome: pending_registered|already_pending, current_status: PENDING, ci_generation: G}<br/>（409 generation_aborted|already_terminal 嚴禁提交；5xx 以 epoch 釋租約由協調器接管 epoch+1）
    Orion->>Orion: Step 3：commit_task_or_retry_from_intent(owner, epoch) 寫入 tasks(env, webhook_cl, key)（失敗受 epoch 保護寫 abort_tombstone）
    Orion-->>Worker: WS WsMessage::Task（含 TaskSourceRef）
    Worker->>Mega: 兩段 libra fetch（含舊 commit 完整回退）+ switch --detach
    Worker-->>Orion: target_status + output + complete
    Orion->>Orion: 事務寫終態 + 持久 ci_callback_outbox（已有更高 gen 則抑制舊 passed）
    Orion->>Mega: Outbox 工作器（INT-50）跨重啟有序 PUT /checks/ci (passed 或跨 head aborted 屏障)
    Mega->>Mega: 事務鎖 mega_cl -> check_result：終態僅轉匹配 PENDING；aborted 無視 head 落盤 ci_aborted_generations
    Dev->>Mega: 請求合併 CL → 入隊 precheck → B3 最終合併事務
    Mega->>Mega: B3 鎖 mega_cl FOR UPDATE（驗 to_hash==new_id）；enabled=true 時鎖 check_result 驗 PASSED → 落地

    Note over Dev,Worker: 通道 A：Trunk 模式（push_policy=trunk，獨立環境）
    Dev->>Mega: libra push (trunk)
    Mega-->>Proxy: POST /v1/integrations/mega2/storage-events<br/>HTTPS + DNS Pinning + hex: HMAC
    Proxy->>Orion: 轉發（tasks.idempotency_namespace=storage_event，mega2-se-{event_id}，cl_link=None）
    Orion-->>Worker: WS WsMessage::Task → 兩段 libra 拉碼完成（零 Merge Box 回呼）

    Note over Dev,Worker: 使用者操作與即時日誌（瀏覽器生成穩定 Idempotency-Key + BFF 缺鍵 400 + CSRF + 60s JWT + 15s/2s SSE）
    Dev->>UI: POST /api/mega/orion/tasks/{id}/retry（瀏覽器保存穩定 Idempotency-Key，回應遺失重送沿用原鍵）
    UI->>UI: requireSameOriginCsrf + 驗必填 Idempotency-Key（缺回 400）+ resolveWebActor + RBAC + 簽 60s HS256 JWT
    UI->>Proxy: POST /v1/tasks/{id}/retry（複合鍵 (env, retry_task, task_id, Idempotency-Key)）
    Dev->>UI: EventSource GET /api/mega/orion/attempts/{aid}/logs（Last-Event-ID）
    UI->>Proxy: GET /v1/attempts/{aid}/logs（60s log.read JWT）
    Proxy-->>UI: SSE log.chunk / log.complete
    loop 每 15s（2s 查詢逾時 fail-closed，上界 <= 18s）
        UI->>UI: resolveWebActor(disableCookieCache=true) 直查 PG session
    end
```

## 實施順序

> **寫集串行約束（`G-10`）**：因每張卡均於 `Implementation write set` 同步更新 `orion2/docs/plan/plan-status.md` 與本計劃「實施證據匯總」，全部 50 張任務卡組成單一嚴格無環串行鏈；其中 Phase 2A（`REL-INT-01`）與 Phase 2C（`REL-INT-02`）依 `G-08` 設 `Task type = release` 跨倉協議發布點（`INT-43`、`INT-44`）。跨計劃共用 `orion2` 檔案時與 `plan-20261120-worker-runner.md` 依 `ER-12` 嚴格串行提交。

```text
Phase 0 (三倉舊版殘留清理，4 卡):
  INT-01 (mega2) -> INT-02 (mega2) -> INT-03 (orion2) -> INT-04 (megaui)

Phase 1A (orion2 核心契約、0003 來源、全域鎖序與取消 — 精確 6 卡解鎖 DEP-WK-01):
  INT-04 -> INT-05 -> INT-25 -> INT-06 -> INT-27 -> INT-07 -> INT-08
                                                                |
                    [此精確 6 卡完成即解鎖 Worker 計劃 DEP-WK-01]
                                                                v
Phase 1B (orion2 任務列表與 Worker 狀態查詢 API，4 卡):
  INT-08 -> INT-40 -> INT-41 -> INT-26 -> INT-28

Phase 2A (REL-INT-01 複合鍵去重・Mega2-First・ABORTED 墓碑・B3 閘門與 Outbox 家族，8 子卡 + 1 release):
  INT-28 -> INT-29 -> INT-09 -> INT-35 -> INT-37 -> INT-48 -> INT-36 -> INT-12 -> INT-50 -> INT-43 [release: REL-INT-01]

Phase 2B (Trunk storage_events 安全通道，2 卡):
  INT-43 -> INT-10 -> INT-11

Phase 2C (REL-INT-02 Review ClUpdated 派發、V2 簽章 60s deadline、DNS Pinning 與入站家族，4 子卡 + 1 release):
  INT-11 -> INT-24 -> INT-38 -> INT-39 -> INT-30 -> INT-44 [release: REL-INT-02]

Phase 2D (staging-worker 兩段 Libra 拉碼/取消與可選產物上傳，2 卡):
  INT-44 -> INT-13 -> INT-42

Phase 3 (megaui BFF 唯讀/寫入 CSRF/限時 SSE/CL Checks 切換，6 卡):
  INT-42 -> INT-14 -> INT-15 -> INT-31 -> INT-16 -> INT-17 -> INT-32

Phase 4 (megaui 單路由前端介面切換，4 卡):
  INT-32 -> INT-18 -> INT-19 -> INT-47 -> INT-20

Phase 5 (隔離橋接雙模式三倉聯調、單一存活生命週期煙霧＋E2E 與收口，8 卡):
  INT-20, DEP-02, DEP-INT-03 (Worker 計劃 WK-19) -> INT-21 -> INT-33 -> INT-22 -> INT-46 -> INT-49 -> INT-45 -> INT-34 -> INT-23
```

### 依賴登記表

| ID | 方向 | 類型 | 對象 | Owner | 可用判據 | 失敗策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付控制面 | `orion2` PT-01～PT-04（`orion-contracts`/`orion-db`/`orion-logs`/`orion-server`） | `orion2` maintainer | `cargo test --workspace` 與 `scripts/ci/run-integration.sh` 通過 | 先修既有回歸再執行 Phase 1 |
| DEP-02 | incoming | 基礎設施 | 本機 Docker / PostgreSQL 15 / RustFS / Redis | workspace maintainer | `orion2/scripts/test-infra/check-ready.sh` 與 `docker compose version` | 整合與聯調卡設為 `blocked` |
| DEP-INT-01 | bidirectional | 協同倉庫 | `../mega2` | `mega2` maintainer | `cargo test` 基線可建置，`libra status` 乾淨 | 單倉修改受阻時回報並隔離 |
| DEP-INT-02 | bidirectional | 協同倉庫 | `../megaui` | `megaui` maintainer | `pnpm --dir ../megaui turbo run typecheck` 可通過，`libra status` 乾淨 | 單倉修改受阻時回報並隔離 |
| DEP-INT-03 | incoming | 跨計劃能力 | `plan-20261120-worker-runner.md` `WK-19`（`ORION_ALLOW_CONTAINER_BRIDGE=1` opt-in） | `orion2` maintainer | `WK-19` 於 `plan-status.md` 為 `done / complete` 且 `orion-server`/`orion-logs` 橋接 opt-in 測試通過 | `INT-21`/`INT-33`/`INT-22`/`INT-46`/`INT-49`/`INT-45`/`INT-34` 誠實標記 `blocked`（不阻塞 Phase 0～4） |

### 發布分組與併發窗口

| ID | 成員 | 發布點 | 窗口内禁止 | 失敗時 |
|---|---|---|---|---|
| `REL-INT-01` | `INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50`（全部標記 `family child (REL-INT-01)`） | `INT-43`（`Task type = release`） | 禁止於 `INT-43` 完成前將 `[ci_checks].enabled = true` 或 `ORION_MEGA2_CALLBACK_BASE_URL` 投入正式配置；禁止併發修改 `mega2` `check_result`/`push_queue_service` 與 `orion-db` `0004` 寫集 | 保持兩端預設關閉旗標；業務代碼按逆序 `INT-50 -> INT-12 -> INT-48 -> INT-37 -> INT-35 -> INT-09` 回滾，遷移 `INT-36`/`INT-29` 採 `forward-only` 前滾修復 |
| `REL-INT-02` | `INT-24`、`INT-38`、`INT-39`、`INT-30`（全部標記 `family child (REL-INT-02)`） | `INT-44`（`Task type = release`） | 禁止於 `INT-44` 完成前啟用跨倉 Review V2 webhook 投遞；禁止併發修改 `webhook_service.rs`/`mega2_ingress.rs` | 維持預設關閉，按逆序 `INT-30 -> INT-39 -> INT-38 -> INT-24` 回滾 |
| 獨立切片卡（34 張 `independent` + 2 張 `no-release`） | `INT-01`～`INT-08`、`INT-40`、`INT-41`、`INT-25`～`INT-28`、`INT-10`、`INT-11`、`INT-13`、`INT-42`、`INT-14`～`INT-23`、`INT-31`～`INT-34`、`INT-45`～`INT-47`、`INT-49` | 各自獨立發布（`INT-02`/`INT-23` 為 `no-release`） | 禁止併發修改任一共享 `I` 寫集（包含 `plan-status.md` 與本計劃） | 依各卡 `Rollback mode`（`INT-06` `forward-only`，其餘 `revert`）獨立恢復 |
| 跨計劃串行窗口（`INT-*` ↔ `WK-*`） | `plan-20261119-mega-integration.md` 與 `plan-20261120-worker-runner.md` 共用之 `orion2` 檔案（`plan-long.md`、`plan-status.md`、`scripts/ci/*`、`docs/operations/server.md`） | 單一協調者按 `ER-12` 串行提交 | 禁止同時執行兩份計劃的 `orion2` 提交，禁止兩個 Compose 拓撲共用相同 `RUN_ID` | 以 `libra status` 檢查單一乾淨工作樹後逐卡提交 |

### Phase 0: 舊版 Orion / Bellatrix 殘留分域全量清理（`INT-01`～`INT-04`）

- 入口條件：三倉工作樹乾淨（`ER-01`），確認基線錨點。
- **退出條件：** `mega2`、`orion2`、`megaui` 所有已登記舊版殘留清除完成，`check-no-legacy-orion.sh --self-test`、`check-orion2-hygiene.sh --self-test` 與各倉既有測試全綠。

### Phase 1: `orion2` 精確契約凍結、來源遷移、全域行鎖偏序與查詢/取消/Worker API（Phase 1A 6 卡 → Phase 1B 4 卡）

- 入口條件：`INT-04` 完成且 `DEP-01`/`DEP-02` 就緒。
- **退出條件：** 完成 Phase 1A 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）即正式解鎖 `plan-20261120-worker-runner.md` `DEP-WK-01`；完成 Phase 1B（`INT-40`、`INT-41`、`INT-26`、`INT-28`）交付 `GET /v1/tasks`、`GET /v1/workers/status` 與同步之 `deploy/nginx.conf`/`scripts/deploy/check-proxy.py`。

### Phase 2: `mega2` ↔ `orion2` 複合鍵 Mega2-First 權威 CI（`REL-INT-01`）、Trunk 通道、Review Webhook V2（`REL-INT-02`）與受控拉碼驗證器

- 入口條件：`INT-28` 完成且 `DEP-02`/`DEP-INT-01` 就緒。
- **退出條件：** `REL-INT-01`（`INT-43`）以具名非零通過計數與兩倉真全量門驗證複合鍵隔離、穩定 retry 鍵、`reserved`/`mega2_pending` 恢復、`ABORTED` 墓碑與 B3 閘門全綠；Trunk 通道與 `REL-INT-02`（`INT-44`）驗證 `ClUpdated`、V2 `60s` deadline、golden vector 與 DNS pinning 全綠；`staging-worker`（`INT-13`/`INT-42`）就緒。

### Phase 3: `megaui` BFF 安全對接 `orion2`（`INT-14`、`INT-15`、`INT-31`、`INT-16`、`INT-17`、`INT-32`）

- 入口條件：`INT-42` 完成且 `DEP-INT-02` 就緒。
- **退出條件：** `megaui` 具備伺服器端 60s HS256 JWT 客戶端（含穩定 `Idempotency-Key` 透傳）、唯讀/寫入 BFF、同源 `Origin` CSRF 防護、具 2s 查詢逾時 fail-closed 之權威 PG session 複查 SSE（上界 `<= 18s`）、CL checks 切換＋移除 `checksView` 及 `POST /api/mega/cls/[n]/checks/trigger`。

### Phase 4: `megaui` 單路由前端建置與檢查介面接入（`INT-18`、`INT-19`、`INT-47`、`INT-20`）

- 入口條件：`INT-32` 完成。
- **退出條件：** CL `checks` 分頁、Builds 總覽頁、Builds 任務詳情頁與 `Home`/`Code` CI 指標全數由 `orion2` 真實資料驅動，無任何寫死假狀態與瀏覽器 JWT 洩露。

### Phase 5: 隔離橋接雙模式三倉聯調、單一存活生命週期煙霧＋E2E 與收口（`INT-21`、`INT-33`、`INT-22`、`INT-46`、`INT-49`、`INT-45`、`INT-34`、`INT-23`）

- 入口條件：`INT-20` 完成且 `DEP-02` 與 `DEP-INT-03`（`WK-19`）就緒。
- **退出條件：** 隔離橋接三倉 Compose 雙模式皆通；父 `RUN_ID <= 42` 校驗與 `--self-test-run-id` 通過；`trinity-smoke.sh --with-e2e` 依序完成 Stage 1 正向＋CI 線性化/`A -> B -> A`＋認證簽章負向＋Live Playwright 與 Stage 2 Trunk 並外層 `trap` 雙清理零殘留；三倉分域零殘留守衛與 `plan-long.md`/`plan-status.md` 同步收口。

## 任務卡

任務 ID 被引用後不重排。拆出的新卡依 `G-09` 追加編號（`INT-24`～`INT-50`）。執行順序以「實施順序」依賴邊為準。

### 字段全局默認與例外

取默認值的字段遵循 `plan-template.md` 規定；本計劃無需 `EX-*` 規則豁免（全部 50 張任務卡嚴格滿足 `G-01`～`G-11`：`S`/`M` 規模、每張實作/遷移/清理卡至多 1 處公開行為變更、按獨立可證偽謂詞重計 `AC <= 7/8` 且非 ER-04 `VER <= 4/8`；`release` 卡 `AC <= 4/12`、`VER <= 8/12`；`docs` 卡 `AC <= 6/20`、`VER <= 4/20`）。

| 例外 ID | 任務 | 豁免項 | 理由與補償 | Approver | Review round | 證據 | 有效期 |
|---|---|---|---|---|---|---|---|
| N/A | N/A | 無豁免 | 全部 50 張任務卡符合 `G-01`～`G-11` | N/A | N/A | N/A | N/A |

### 任務卡粒度審計表

| 任務 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| INT-01 | removal | mega2-legacy-orion-code-cleanup | revert | yes | yes | 7/8 | 4/8（另含 ER-04） | 4/5 | M | DEP-INT-01 | mega2 src/scripts + plan | independent | N/A | N/A |
| INT-02 | docs | mega2-legacy-orion-docs-cleanup | revert | yes | yes | 5/20 | 3/20 | 2/0 | S | INT-01 | mega2 docs + plan | no-release | N/A | N/A |
| INT-03 | removal | orion2-legacy-ref-and-env-cleanup | revert | yes | yes | 5/8 | 3/8（另含 ER-04） | 2/2 | S | INT-02, DEP-01 | orion2 deploy/docs + plan | independent | N/A | N/A |
| INT-04 | removal | megaui-legacy-ci-stub-cleanup | revert | yes | yes | 4/8 | 2/8（另含 ER-04） | 2/0 | S | INT-03, DEP-INT-02 | megaui tests/docs + plan | independent | N/A | N/A |
| INT-05 | implementation | orion-contracts-task-source-ref | revert | yes | yes | 6/8（另含 ER-06） | 4/8（另含 ER-04） | 1/4 | M | INT-04 | orion-contracts (source) + plan | independent | N/A | N/A |
| INT-25 | implementation | orion-contracts-task-cancel-and-ws-cancel | revert | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 1/4 | M | INT-05 | orion-contracts (cancel) + plan | independent | INT-05 | N/A |
| INT-06 | migration | orion-db-source-binding-migration | forward-only | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 2/4 | M | INT-25, DEP-02 | orion-db (0003/source) + ci + docs + plan | independent | N/A | N/A |
| INT-27 | implementation | orion-db-unified-lock-order-and-cancel | revert | yes | yes | 5/8（另含 ER-06） | 3/8（另含 ER-04） | 2/5 | M | INT-06 | orion-db (lock-order/cancel) + ci + docs + plan | independent | INT-06 | N/A |
| INT-07 | implementation | orion-server-task-source-wiring | revert | yes | yes | 4/8 | 4/8（另含 ER-04） | 2/3 | M | INT-27 | orion-server (source) + ci + plan | independent | N/A | N/A |
| INT-08 | implementation | orion-server-task-cancel-and-ws-delivery | revert | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 2/3 | M | INT-07 | orion-server (cancel) + ci + docs + plan | independent | N/A | N/A |
| INT-40 | implementation | orion-contracts-task-list-dto-and-cursor | revert | yes | yes | 6/8（另含 ER-06） | 4/8（另含 ER-04） | 1/4 | M | INT-08 | orion-contracts (task-list) + plan | independent | INT-05 | N/A |
| INT-41 | implementation | orion-server-task-list-query-endpoint | revert | yes | yes | 5/8 | 4/8（另含 ER-04） | 3/4 | M | INT-40 | orion-db + orion-server (list_tasks) + ci + plan | independent | INT-07 | N/A |
| INT-26 | implementation | orion-contracts-worker-session-status | revert | yes | yes | 4/8（另含 ER-06） | 4/8（另含 ER-04） | 1/3 | M | INT-41 | orion-contracts (workers) + plan | independent | INT-05 | N/A |
| INT-28 | implementation | orion-server-workers-status-and-proxy | revert | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 4/5 | M | INT-26 | orion-db + orion-server + nginx + check-proxy + ci + plan | independent | INT-08 | N/A |
| INT-29 | migration | mega2-check-result-ci-metadata-migration | forward-only | yes | yes | 5/8 | 2/8（另含 ER-04） | 3/5 | M | INT-28, DEP-02 | mega2 migration/entity + plan | family child (REL-INT-01) | INT-09 | N/A |
| INT-09 | implementation | mega2-external-ci-check-write-api | revert | yes | yes | 6/8（另含 ER-06） | 3/8（另含 ER-04） | 3/4 | M | INT-29 | mega2 config/cl_router/cl_storage + plan | family child (REL-INT-01) | N/A | N/A |
| INT-35 | implementation | mega2-ci-write-isolation-and-head-invalidation | revert | yes | yes | 4/8 | 3/8（另含 ER-04） | 4/4 | M | INT-09 | mega2 merge_checker/code_edit/branch/cl_storage + plan | family child (REL-INT-01) | INT-09 | N/A |
| INT-37 | implementation | mega2-ci-merge-box-and-entry-precheck | revert | yes | yes | 4/8 | 2/8（另含 ER-04） | 2/2 | M | INT-35 | mega2 cl_router/merge (merge-box & precheck) + plan | family child (REL-INT-01) | INT-35 | N/A |
| INT-48 | implementation | mega2-b3-atomic-head-binding-and-ci-gate | revert | yes | yes | 7/8 | 4/8（另含 ER-04） | 2/2 | M | INT-37 | mega2 push_queue_service/cl_storage (B3 gate) + plan | family child (REL-INT-01) | INT-37 | N/A |
| INT-36 | migration | orion-db-ci-intents-generation-and-outbox | forward-only | yes | yes | 7/8（另含 ER-06） | 4/8（另含 ER-04） | 2/5 | M | INT-48 | orion-db (0004/ns/intents/epoch/outbox) + ci + docs + plan | family child (REL-INT-01) | INT-06 | N/A |
| INT-12 | implementation | orion-server-mega2-first-intent-linearization | revert | yes | yes | 7/8（另含 ER-06） | 3/8（另含 ER-04） | 2/5 | M | INT-36 | orion-server (mega2-first/intents) + Cargo + ci + docs + plan | family child (REL-INT-01) | N/A | N/A |
| INT-50 | implementation | orion-server-durable-ci-outbox-worker | revert | yes | yes | 4/8（另含 ER-06） | 3/8（另含 ER-04） | 2/4 | M | INT-12 | orion-server (outbox worker) + ci + docs + plan | family child (REL-INT-01) | INT-12 | N/A |
| INT-43 | release | rel-int-01-ci-authority-family-release-gate | forward-only | yes | yes | 4/12 | 8/12 | 1/0 | S | INT-50 | plan + plan-status (REL-INT-01 gate) | REL-INT-01 | N/A | N/A |
| INT-10 | implementation | mega2-storage-events-private-allowlist | revert | yes | yes | 5/8（另含 ER-06） | 3/8（另含 ER-04） | 2/3 | M | INT-43 | mega2 config/storage_event + docs + plan | independent | N/A | N/A |
| INT-11 | implementation | orion-server-mega2-storage-events-ingress | revert | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 3/5 | M | INT-10 | orion-server (storage-events) + nginx + check-proxy + ci + plan | independent | N/A | N/A |
| INT-24 | implementation | mega2-review-cl-updated-event-dispatch | revert | yes | yes | 5/8 | 3/8（另含 ER-04） | 2/2 | M | INT-11 | mega2 code_edit/branch (ClUpdated) + plan | family child (REL-INT-02) | INT-10 | N/A |
| INT-38 | implementation | mega2-webhook-service-v2-signature | revert | yes | yes | 4/8（另含 ER-06） | 2/8（另含 ER-04） | 1/1 | M | INT-24 | mega2 webhook_service (V2 sig) + docs + plan | family child (REL-INT-02) | INT-24 | N/A |
| INT-39 | implementation | mega2-webhook-service-private-allowlist-pinning | revert | yes | yes | 4/8（另含 ER-06） | 2/8（另含 ER-04） | 3/4 | M | INT-38 | mega2 webhook_service/router/config (pinning) + plan | family child (REL-INT-02) | INT-24 | N/A |
| INT-30 | implementation | orion-server-mega2-cl-webhooks-ingress | revert | yes | yes | 5/8（另含 ER-06） | 4/8（另含 ER-04） | 3/5 | M | INT-39 | orion-server (cl-webhooks) + nginx + check-proxy + ci + plan | family child (REL-INT-02) | INT-11 | N/A |
| INT-44 | release | rel-int-02-review-webhook-v2-family-release-gate | revert | yes | yes | 4/12 | 7/12 | 1/0 | S | INT-30 | plan + plan-status (REL-INT-02 gate) | REL-INT-02 | N/A | N/A |
| INT-13 | implementation | staging-worker-mega2-libra-and-cancel | revert | yes | yes | 5/8（另含 ER-06） | 2/8（另含 ER-04） | 1/3 | M | INT-44 | orion-test-support (libra/cancel) + docs + plan | independent | N/A | N/A |
| INT-42 | implementation | staging-worker-optional-artifact-upload | revert | yes | yes | 3/8（另含 ER-06） | 2/8（另含 ER-04） | 1/1 | S | INT-13 | orion-test-support (artifact) + docs + plan | independent | INT-13 | N/A |
| INT-14 | implementation | megaui-engine-orion2-client-jwt | revert | yes | yes | 6/8（另含 ER-06） | 4/8（另含 ER-04） | 2/7 | M | INT-42 | megaui engine/orion2 + exports + docs + plan | independent | N/A | N/A |
| INT-15 | implementation | megaui-bff-orion-read-routes | revert | yes | yes | 5/8 | 2/8（另含 ER-04） | 2/3 | M | INT-14 | megaui web adapter (read) + plan | independent | N/A | N/A |
| INT-31 | implementation | megaui-bff-orion-write-routes-and-csrf | revert | yes | yes | 5/8 | 2/8（另含 ER-04） | 2/3 | M | INT-15 | megaui web adapter (write/csrf) + plan | independent | INT-15 | N/A |
| INT-16 | implementation | megaui-bff-sse-log-proxy | revert | yes | yes | 6/8 | 2/8（另含 ER-04） | 2/2 | M | INT-31 | megaui web sse route + plan | independent | N/A | N/A |
| INT-17 | implementation | megaui-cl-checks-read-switch-and-cleanup | revert | yes | yes | 4/8（另含 ER-06） | 4/8（另含 ER-04） | 3/5 | M | INT-16 | megaui engine cls + web cls + docs + plan | independent | N/A | N/A |
| INT-32 | implementation | megaui-cl-checks-trigger-bff | revert | yes | yes | 4/8 | 2/8（另含 ER-04） | 2/2 | M | INT-17 | megaui web cls trigger + plan | independent | INT-17 | N/A |
| INT-18 | implementation | megaui-cl-checks-ui-sse-actions | revert | yes | yes | 5/8（另含 ER-06） | 3/8（另含 ER-04） | 2/4 | M | INT-32 | megaui web cls/checks + i18n + plan | independent | N/A | N/A |
| INT-19 | implementation | megaui-workspace-builds-overview-page | revert | yes | yes | 6/8（另含 ER-06） | 3/8（另含 ER-04） | 3/5 | M | INT-18 | megaui web builds overview + ui nav + i18n + docs + plan | independent | N/A | N/A |
| INT-47 | implementation | megaui-workspace-build-detail-page | revert | yes | yes | 5/8（另含 ER-06） | 2/8（另含 ER-04） | 2/3 | M | INT-19 | megaui web builds/[taskId] + i18n + docs + plan | independent | INT-19 | N/A |
| INT-20 | implementation | megaui-home-and-code-live-ci-status | revert | yes | yes | 5/8 | 4/8（另含 ER-04） | 2/3 | M | INT-47 | megaui adapter/mappers + plan | independent | N/A | N/A |
| INT-21 | implementation | trinity-compose-topology-definition | revert | yes | yes | 5/8 | 3/8 | 1/2 | M | INT-20, DEP-02, DEP-INT-03 | orion2 deploy/trinity-compose + nginx + plan | independent | N/A | N/A |
| INT-33 | implementation | trinity-up-down-scripts-and-live-network-probes | revert | yes | yes | 5/8（另含 ER-06） | 3/8 | 2/2 | M | INT-21 | orion2 scripts/deploy/trinity-up/down + docs + plan | independent | INT-21 | N/A |
| INT-22 | implementation | trinity-smoke-orchestrator-and-review-positive-stage | revert | yes | yes | 6/8 | 2/8 | 1/1 | M | INT-33 | orion2 scripts/deploy/trinity-smoke (Stage 1 pos) + plan | independent | N/A | N/A |
| INT-46 | implementation | trinity-smoke-review-ci-linearization-and-aba-replay | revert | yes | yes | 5/8 | 2/8 | 1/1 | S | INT-22 | orion2 scripts/deploy/trinity-smoke (Stage 1 CI lin) + plan | independent | INT-22 | N/A |
| INT-49 | implementation | trinity-smoke-review-auth-signature-negative-checks | revert | yes | yes | 6/8 | 2/8 | 1/1 | S | INT-46 | orion2 scripts/deploy/trinity-smoke (Stage 1 auth neg) + plan | independent | INT-46 | N/A |
| INT-45 | implementation | trinity-smoke-trunk-stage | revert | yes | yes | 4/8 | 3/8 | 1/1 | S | INT-49 | orion2 scripts/deploy/trinity-smoke (Stage 2) + plan | independent | INT-22 | N/A |
| INT-34 | implementation | trinity-live-playwright-e2e-integration | revert | yes | yes | 5/8（另含 ER-06） | 5/8 | 2/4 | M | INT-45 | megaui e2e + playwright configs + orion2 trinity-smoke + docs + plan | independent | INT-22 | N/A |
| INT-23 | docs | trinity-integration-closeout | revert | yes | yes | 6/20 | 4/20 | 1/0 | S | INT-34 | three-repos docs + plan-long + plan-status | no-release | N/A | N/A |

---

### Task INT-01: 清理 `mega2` 程式碼與腳本中的舊 Orion / Bellatrix 殘留並建立白名單零殘留守衛

**Task type:** `removal`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 移除 `mega2` 源碼與守衛腳本中殘留的上個版本 Orion/Bellatrix 符號、過時路徑白名單與誤導註解；保留歷史 SeaORM migration 檔與 `[build]`/`[orion_server]` fail-closed 防護，並新增大小寫不敏感、具精確歷史檔排除白名單與負向自測的 `mega2/scripts/check-no-legacy-orion.sh`。

**Out of scope:** 不刪除 `mega2/src/jupiter/migration/m2026*` 歷史遷移檔（維持 checksum 鏈）；不移除 `CheckTypeEnum::CiStatus`（由 `INT-09`/`INT-35` 接線）；不修改 `mega2/docs/`（由 `INT-02` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 無用 `BUILD_TRIGGER_TAG` 常數殘留 | `mega2/src/api/api_doc.rs:25` |
| 守衛腳本引用已刪除的 `src/ceres/build_trigger/changes_calculator.rs` | `mega2/scripts/authz_write_points_guard.sh:68-69` |
| `buck_router` 與 `monorepo.rs` 殘留舊非同步 CI 觸發註解 | `mega2/src/api/router/buck_router.rs:236`、`mega2/src/ceres/pack/monorepo.rs:1007-1012` |
| `ReferenceTypeEnum::BuildRelates` 無業務寫入方；歷史刪除表遷移含 `Bellatrix` 字串須受白名單保護 | `mega2/src/callisto/sea_orm_active_enums.rs:273-274`、`mega2/src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs:1-52` |

**Acceptance criteria (7 atomic predicates):**

- [ ] `mega2/src/api/api_doc.rs` 移除 `BUILD_TRIGGER_TAG`，全倉無任何剩餘引用。
- [ ] `mega2/scripts/authz_write_points_guard.sh` 移除 2 筆指向已刪除 `src/ceres/build_trigger/changes_calculator.rs` 之過時項目並執行通過。
- [ ] `mega2/src/api/router/buck_router.rs` 與 `mega2/src/ceres/pack/monorepo.rs` 移除舊 CI/build 非同步觸發過時註解。
- [ ] `ReferenceTypeEnum::BuildRelates` 移除全部上層業務引用並以單元測試禁止新寫入（保留歷史 DB 反序列化相容註記）。
- [ ] 新增 `mega2/scripts/check-no-legacy-orion.sh` 對現行可執行面（`src/`、`scripts/`）執行大小寫不敏感 `rg -ni` 掃描，並僅以精確檔名白名單排除 `src/jupiter/migration/m20260912_000100_drop_orion_build_tables.rs` 及該腳本自身。
- [ ] `check-no-legacy-orion.sh --self-test` 確認排除白名單僅匹配該精確歷史遷移檔，且注入小寫 `bellatrix` 與大寫 `Bellatrix` 均回傳非零退出碼。
- [ ] 既有 `[build]`/`[orion_server]` fail-closed 拒絕測試與 `m20260912_000100_drop_orion_build_tables` 遷移測試全數維持通過。

**Verification:**

- [ ] `bash ../mega2/scripts/check-no-legacy-orion.sh --self-test && bash ../mega2/scripts/check-no-legacy-orion.sh` 退出碼 0。
- [ ] `bash ../mega2/scripts/authz_write_points_guard.sh` 退出碼 0。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml test_load_str_rejects_removed_orion_sections`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml drop_orion_build_tables`（`passed >= 1, failed = 0`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `DEP-INT-01`

**Deliverables:** `mega2/scripts/check-no-legacy-orion.sh`

**Implementation write set:** `mega2/src/api/api_doc.rs`、`mega2/src/api/router/buck_router.rs`、`mega2/src/ceres/pack/monorepo.rs`、`mega2/src/callisto/sea_orm_active_enums.rs`、`mega2/scripts/authz_write_points_guard.sh`、`mega2/scripts/check-no-legacy-orion.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 8 檔（生產檔案 5 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `N/A（本卡僅清理程式碼與過時註解，文件清理於 `INT-02`）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：不改動歷史 migration 檔案與 checksum`

**Security and privacy:** `Inherited；維持 `[build]`/`[orion_server]` fail-closed 拒絕`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=removal; axis=mega2-legacy-orion-code-cleanup; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=4; prod-files=5; scope=M; deps=DEP-INT-01; writeset=mega2-src-scripts-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-02: 清理與歸檔 `mega2/docs/` 過時舊 Orion 移植文檔

**Task type:** `docs`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 更新 `mega2/docs/` 中仍指引將舊 Orion（`orion-server`/`orion`/`orion-scheduler`/Bellatrix）移植進 `mega2` 的現行路線圖與架構說明，統一標記為已退場並指向 `orion2` 獨立控制面，承接 `DEFER-BCP-06`。

**Out of scope:** 不回改 `mega2/docs/plan/plan-202608*.md` 等歷史已關閉日期計劃原稿；不修改任何 Rust 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega2/docs/plan/plan-long.md` 仍列 `PT-06/07/08` 移植 Orion 進 `mega2` 並宣稱 `src/bellatrix/` 存在 | `mega2/docs/plan/plan-long.md:1406-1503` |
| `mega2/docs/refactoring/vault.md` 仍列 `orion_server.db_url` | `mega2/docs/refactoring/vault.md:652` |
| `mega2/docs/refactoring/augmentcode.md` 仍宣稱已掛載 `build_trigger` router | `mega2/docs/refactoring/augmentcode.md:151-153` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `mega2/docs/plan/plan-long.md` 的 `PT-06`、`PT-07`、`PT-08` 狀態更新為「已退場 / 移交 `orion2`」，並修正關於 `src/bellatrix/` 與 `build_trigger_router` 的過時現狀敘述。
- [ ] `mega2/docs/refactoring/vault.md` 移除或標記廢棄舊 `orion_server.db_url` 描述。
- [ ] `mega2/docs/refactoring/augmentcode.md` 移除宣稱已掛載 `build_trigger` router 之過時描述。
- [ ] `mega2/docs/gap/delta.md` 補註 `orion2` 已承接獨立構建控制面。
- [ ] `mega2` 工作樹僅修改文件檔，零程式碼變更。

**Verification:**

- [ ] 核對更新後 `mega2/docs/plan/plan-long.md` 不再將 `PT-06`/`PT-07`/`PT-08` 標為「待移植進 mega2」。
- [ ] 零命中守衛確認 `augmentcode.md` 與 `vault.md` 無殘留掛載描述：
  ```bash
  if rg -ni "build_trigger|orion_server\.db_url" ../mega2/docs/refactoring/augmentcode.md ../mega2/docs/refactoring/vault.md; then
    echo "FAIL: stale doc reference found"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
    echo "OK: zero hits"
  fi
  ```
- [ ] 檢查更新文檔內部相對連結全部有效且無任何 `../mega2/src/` 檔案被更動。

**Full-suite trigger:** `N/A`

**Dependencies:** `INT-01`

**Deliverables:** 更新後的 `mega2/docs/plan/plan-long.md`、`mega2/docs/refactoring/vault.md`、`mega2/docs/refactoring/augmentcode.md`、`mega2/docs/gap/delta.md`

**Implementation write set:** `mega2/docs/plan/plan-long.md`、`mega2/docs/refactoring/vault.md`、`mega2/docs/refactoring/augmentcode.md`、`mega2/docs/gap/delta.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 6 檔（生產檔案 0 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `本卡即為文檔同步卡`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `no-release`

**C/D coverage from:** `INT-09`

**Granularity:** `type=docs; axis=mega2-legacy-orion-docs-cleanup; recovery=revert; complete=yes; self-contained=yes; AC=5/20; VER=3/20; landing=2; prod-files=0; scope=S; deps=INT-01; writeset=mega2-docs-plan; release=no-release; split-from=N/A; exception=N/A`

---

### Task INT-03: 清理 `orion2` 矛盾 Loopback 範例設定與舊 Mega 私有開發路徑

**Task type:** `removal`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 修正 `orion2/deploy/orion-server.env.example` 中未 opt-in 橋接卻寫死 `http://rustfs:9000` 的錯誤設定，並移除 `orion2/docs/plan/plan-long.md` 殘留個人絕對路徑；建立精確區分「未 opt-in loopback 設定檔」與「`ORION_ALLOW_CONTAINER_BRIDGE=1` 隔離橋接 Compose（`WK-19`/`WK-29`/`WK-34`/`INT-21`）」的檢查腳本。

**Out of scope:** 不修改歷史已關閉的 `orion2/docs/plan/evidence/**` 與 `plan-202609*.md`；不禁止已顯式開啟 `ORION_ALLOW_CONTAINER_BRIDGE=1` 之隔離橋接 Compose 服務端點；不變更 `orion-server` 業務邏輯。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `deploy/orion-server.env.example` 未設橋接 opt-in 卻寫 `ORION_S3_ENDPOINT=http://rustfs:9000`，違反預設 `validate_loopback_endpoint` | `orion2/deploy/orion-server.env.example:2`、`orion2/crates/orion-logs/src/s3.rs:64-85` |
| `docs/plan/plan-long.md` 仍包含個人絕對路徑 `/run/media/[^/]+/data/mega/...` | `orion2/docs/plan/plan-long.md:5,25-32` |
| `plan-20261120-worker-runner.md` `WK-19`/`WK-29`/`WK-34` 允許在顯式 `ORION_ALLOW_CONTAINER_BRIDGE=1` 的隔離橋接 Compose 使用容器服務名 S3 端點 | `orion2/docs/plan/plan-20261120-worker-runner.md:1533,2275,2917` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `orion2/deploy/orion-server.env.example` 的 `ORION_S3_ENDPOINT` 改為 `http://127.0.0.1:9000`，與 `deploy/compose.yaml` loopback 預設行為一致。
- [ ] `orion2/docs/plan/plan-long.md` 移除全部 `/run/media/[^/]+/data/mega` 本機私有路徑並保留 `plan-20261119-mega-integration.md` 與 `plan-20261120-worker-runner.md` 連結。
- [ ] 新增 `orion2/scripts/deploy/check-orion2-hygiene.sh` 檢查 `plan-long.md` 無本機私有路徑，並對未宣告 `ORION_ALLOW_CONTAINER_BRIDGE=1` 之 loopback 檔案禁止非 loopback `ORION_S3_ENDPOINT`。
- [ ] `check-orion2-hygiene.sh --self-test` 驗證拒絕未 opt-in 檔中的 `http://rustfs:9000`，且放行顯式宣告 `ORION_ALLOW_CONTAINER_BRIDGE=1` 之橋接 Compose fixture。
- [ ] 既有 `crates/orion-db/tests/migrate.rs` 與 `scripts/test-infra/assert-schema.sh` 舊 Mega 表名禁用斷言維持通過。

**Verification:**

- [ ] `bash scripts/deploy/check-orion2-hygiene.sh --self-test && bash scripts/deploy/check-orion2-hygiene.sh` 退出碼 0。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts`（`passed >= 1, failed = 0`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-02`、`DEP-01`

**Deliverables:** `orion2/scripts/deploy/check-orion2-hygiene.sh`

**Implementation write set:** `orion2/deploy/orion-server.env.example`、`orion2/docs/plan/plan-long.md`、`orion2/scripts/deploy/check-orion2-hygiene.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 5 檔（生產檔案 2 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `更新 `orion2/docs/plan/plan-long.md` 與 `deploy/orion-server.env.example``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `移除 `ER-11` 禁止之本機絕對路徑並鎖定未 opt-in 檔案 loopback 紀律`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=removal; axis=orion2-legacy-ref-and-env-cleanup; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=2; scope=S; deps=INT-02,DEP-01; writeset=orion2-deploy-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-04: 清理 `megaui` 舊版 CI Stub 樣本與過時文件註記

**Task type:** `removal`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 清理 `megaui` 測試樣本中殘留的 `github-actions` 舊 runner 字串以及 `packages/engine/README.md` 過時的 `designChecksSnapshot` / `EG-11` 敘述，為 Phase 3 切換至 `orion2` BFF 建立乾淨基線。

**Out of scope:** 不在本卡刪除 `getCLChecks` 實作（須待 `INT-17` 切換完成後同卡移除）；不改動 `home.ts` 與 `mappers.ts`（`INT-20`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| E2E 樣本殘留 `runner: "github-actions"` | `megaui/apps/web/tests/e2e/workspace-cl-files.spec.ts:86` |
| `packages/engine/README.md` 仍記錄舊 `designChecksSnapshot` 差異 | `megaui/packages/engine/README.md:57,189` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `megaui/apps/web/tests/e2e/workspace-cl-files.spec.ts` 將 `runner: "github-actions"` 改為對齊 `orion2` worker 識別語意。
- [ ] `megaui/packages/engine/README.md` 移除過時 `designChecksSnapshot` 敘述，改記 Checks 真相源歸屬 `orion2` 整合邊界。
- [ ] 大小寫不敏感零命中守衛確認 `apps/web/tests/e2e` 與 `packages/engine/README.md` 零殘留 `github-actions` 與 `designChecksSnapshot`。
- [ ] `megaui` 既有 `@megaui/engine` 測試維持通過且未誤改企業登入檔案。

**Verification:**

- [ ] 零命中守衛（`megaui`）：
  ```bash
  if rg -ni "github-actions|designChecksSnapshot" ../megaui/apps/web/tests/e2e ../megaui/packages/engine/README.md; then
    echo "FAIL: legacy CI stub ref found"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
    echo "OK: zero hits"
  fi
  ```
- [ ] `pnpm --dir ../megaui test packages/engine` 退出碼 0（複用 `megaui/package.json:16` 根目錄 `vitest run` 入口，`passed >= 1, failed = 0`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-03`、`DEP-INT-02`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/tests/e2e/workspace-cl-files.spec.ts`、`megaui/packages/engine/README.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 4 檔（生產檔案 0 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `更新 `megaui/packages/engine/README.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=removal; axis=megaui-legacy-ci-stub-cleanup; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=0; scope=S; deps=INT-03,DEP-INT-02; writeset=megaui-tests-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-05: 凍結 `orion-contracts` `TaskSourceRef` 來源座標契約

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-contracts` 凍結 `TaskSourceRef` 欄位與校驗規則（對齊 `plan-20261120-worker-runner.md` `WK-06`/`WK-07`），並以 `#[serde(default, skip_serializing_if = "Option::is_none")]` 加入 `TaskCreateRequest`、`TaskGetResponse` 及 `WsMessage::Task`，同步 OpenAPI 3.1 / JSON Schema snapshots 與正負向 wire fixtures。

**Out of scope:** 不新增 `TaskSummaryItem`/`TaskListResponse`（拆至 `INT-40`）；不新增 `TaskCancelResponse`/`WsMessage::Cancel`（拆至 `INT-25`）；不新增 `WorkerSessionListResponse`（拆至 `INT-26`）；不修改 DB 或 `orion-server`（由 `INT-06`/`INT-07` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `TaskCreateRequest` / `TaskGetResponse` / `WsMessage::Task` 缺少 `source` 欄位且使用 `#[serde(deny_unknown_fields)]` | `orion2/crates/orion-contracts/src/http.rs:13-20`、`orion2/crates/orion-contracts/src/ws.rs:11-34` |
| `plan-20261120-worker-runner.md` `DEP-WK-01` / `WK-06` / `WK-07` 消費 `TaskSourceRef { repo_path, commit_sha, cl_link?, ref_name? }` | `orion2/docs/plan/plan-20261120-worker-runner.md:27,1002` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 凍結並實作 `TaskSourceRef`（`repo_path` `^/[A-Za-z0-9._/-]{0,511}$` 禁 `..`/`\`/`\0`/空白/`@`/`?`/`#`；`commit_sha` 40/64 小寫 hex；`cl_link: Option<String>` 過 `validate_id`；`ref_name: Option<String>` 1..=256 bytes 禁空白/`..`/`\`/控制字元且不以 `-` 開頭；`#[serde(deny_unknown_fields)]`）。
- [x] 將 `source: Option<TaskSourceRef>`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）加入 `TaskCreateRequest`、`TaskGetResponse` 與 `WsMessage::Task`。
- [x] `source = None` 時序列化結果完全省略 `"source"` 鍵，維持舊無 `source` 線格式 100% 相容。
- [x] 同步更新 `crates/orion-contracts/snapshots/openapi-orion-v1.json` 與對應 JSON Schema snapshots 並通過 `schema_snapshot`。
- [x] 新增正例 wire fixtures（`source = None` 與 `source = Some(...)`）並通過 `wire_fixtures`。
- [x] 新增負例拒絕 fixtures（非法 `repo_path`、`commit_sha`、`ref_name` 與未知欄位）並通過 `rejection_cases`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 記錄 `TaskSourceRef` 與 `deny_unknown_fields` 鎖步升級相容矩陣。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test wire_fixtures`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test schema_snapshot`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test rejection_cases`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更共享 crate `orion-contracts` 公開型別`

**Dependencies:** `INT-04`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-contracts/`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** `orion2/crates/orion-contracts/src/{http,ws,ids,openapi}.rs`、`snapshots/`、`fixtures/`、`docs/api/orion-v1.md`、`plan-status.md`、`plan-20261119-mega-integration.md`（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md` 與 OpenAPI/Schema snapshots`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；`repo_path` 與 `ref_name` 嚴格防 traversal 與旗標注入`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-contracts-task-source-ref; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=4/8; landing=1; prod-files=4; scope=M; deps=INT-04; writeset=orion-contracts-source-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-25: 凍結 `orion-contracts` 任務取消與 `WsMessage::Cancel` 契約

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-contracts` 凍結 `TaskCancelResponse` 與 `WsMessage::Cancel` 契約、校驗規則、錯誤碼與 OpenAPI/Schema snapshots，補齊正負向線格式測試。

**Out of scope:** 不新增 `TaskListResponse`（`INT-40`）或 `WorkerSessionListResponse`（`INT-26`）；不修改 DB 或 `orion-server`（由 `INT-27`/`INT-08` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WsMessage` 目前僅 7 種變體，缺少 `Cancel`；`http.rs` 無 `TaskCancelResponse` | `orion2/crates/orion-contracts/src/ws.rs:12-80`、`orion2/crates/orion-contracts/src/http.rs` |
| `plan-20261120-worker-runner.md` `DEP-WK-01` / `WK-04` 依賴 `WsMessage::Cancel { namespace, version, worker_id, task_id, attempt_id, lease_id }` | `orion2/docs/plan/plan-20261120-worker-runner.md:27,732,3588` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] 凍結並實作 `TaskCancelResponse { namespace, version, task_id, attempt_id: Option<String>, status }`（`status == "cancelled"`，`#[serde(deny_unknown_fields)]`）與 `validate()` 校驗。
- [x] 凍結並實作 `WsMessage::Cancel { namespace, version, worker_id, task_id, attempt_id, lease_id }`（`type = "cancel"`，全部 5 ID 過 `validate_id` 與 `orion.v1` v1 校驗）。
- [x] 同步更新 `crates/orion-contracts/snapshots/openapi-orion-v1.json` 與 `WsMessage` JSON Schema snapshot。
- [x] 新增正例 wire fixtures（合法 `TaskCancelResponse` 與 `WsMessage::Cancel`）並通過 `wire_fixtures`。
- [x] 新增負例拒絕 fixtures（缺 `lease_id`、非法 `status`、未知欄位）並通過 `rejection_cases`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 記錄 `POST /v1/tasks/{task_id}/cancel`、`WsMessage::Cancel` 與錯誤碼語義。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test wire_fixtures`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test schema_snapshot`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-contracts --test rejection_cases`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更共享 crate `orion-contracts` 公開型別`

**Dependencies:** `INT-05`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-contracts/`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** `orion2/crates/orion-contracts/src/{http,ws,openapi,lib}.rs`、`snapshots/`、`fixtures/`、`docs/api/orion-v1.md`、`plan-status.md`、`plan-20261119-mega-integration.md`（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md` 與 OpenAPI/Schema snapshots`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；`Cancel` 幀強制攜帶合法 `lease_id``

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-contracts-task-cancel-and-ws-cancel; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=1; prod-files=4; scope=M; deps=INT-05; writeset=orion-contracts-cancel-plan; release=independent; split-from=INT-05; exception=N/A`

---

### Task INT-06: `orion-db` Forward-Only 遷移 `0003`（`tasks` 來源座標綁定與存取）

**Task type:** `migration`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `0003_source_binding.sql` forward-only 遷移：於 `orion2` 自有 PostgreSQL `tasks` 表新增可空來源座標欄位、成對非空 CHECK 約束與複合查詢索引，同步擴展 `submit_task` 與 `get_task` 持久化與冪等衝突核對。

**Out of scope:** 不實作 `cancel_task` 與全域行鎖偏序重構（`INT-27`）；不實作 `list_tasks`（拆至 `INT-41`）；不實作 `ci_generation` 與持久 outbox（拆至 `REL-INT-01` 子卡 `INT-36`）；不讀寫 `mega2` 資料庫（`GC-13`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `tasks` 表無來源座標欄位，無法關聯 `repo_path`/`commit_sha`/`cl_link`/`ref_name` | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:20-66`、`orion2/crates/orion-db/src/tasks.rs` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] `0003_source_binding.sql` 在空庫與非空 `0001+0002` 庫上均可前向升級成功：`tasks` 新增可空 `repo_path`/`commit_sha`/`cl_link`/`ref_name` 與成對非空 CHECK 約束。
- [x] 同遷移建立兩個來源查詢複合索引：`(environment_id, cl_link, created_at DESC)` 與 `(environment_id, repo_path, commit_sha, created_at DESC)`。
- [x] `submit_task` 與 `get_task` 正確持久化並回傳 `Option<TaskSourceRef>`（`None` 時零破壞既有行為）。
- [x] `submit_task` 收到相同 `Idempotency-Key` 但 `source` 不同時回傳 `Conflict` 且不寫入新任務。
- [x] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-db/tests/source_binding.rs` 覆蓋非空庫前向升級、來源持久化與冪等衝突，同步更新 `crates/orion-db/tests/migrate.rs` 與 `scripts/test-infra/assert-schema.sh` 預期版本至 `[1, 2, 3]`，並同卡接入 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/db.md` 記錄 schema v3（`0003` 來源座標欄位與 forward-only 策略）。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-db --test migrate -- --ignored`（`passed >= 1, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-db --test source_binding -- --ignored`（`passed >= 3, failed = 0`）。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`/`T-4`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 修改 `crates/orion-db/migrations/**`；T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-25`、`DEP-02`

**Deliverables:** `orion2/crates/orion-db/migrations/0003_source_binding.sql`

**Implementation write set:** `orion2/crates/orion-db/migrations/0003_source_binding.sql`、`orion2/crates/orion-db/src/{tasks,models,store,lib}.rs`、`orion2/crates/orion-db/tests/{migrate,source_binding}.rs`、`orion2/scripts/test-infra/assert-schema.sh`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/db.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔 + 遷移 1 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/db.md`（schema v3）`

**Rollback mode:** `forward-only`

**Migration and rollback:** ``GC-13`：僅作用於 `orion2` 自有 PostgreSQL；新增欄位均為 nullable additive，回退採新 forward migration`

**Security and privacy:** `Inherited`

**Performance budget:** `來源複合索引支撐有界範圍查詢`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=migration; axis=orion-db-source-binding-migration; recovery=forward-only; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=2; prod-files=4; scope=M; deps=INT-25,DEP-02; writeset=orion-db-0003-source-ci-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-27: `orion-db` 全域行鎖偏序統一與原子 `cancel_task` 並發競態閉環

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 消除 `orion-db` 既有行鎖反序隱患（`leases.rs` 鎖 `dispatch_leases -> build_attempts` 而 `target_status.rs` 鎖 `build_attempts -> dispatch_leases`），在全部事務路徑統一鎖偏序 **`environments < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`**，並實作原子 `cancel_task` 與 `tokio::sync::Barrier` 確定性並發競態測試。

**Out of scope:** 不修改 `orion-server` HTTP/WS 層（`INT-08`）；不新增 DB schema 遷移。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `complete_in_txn` 與 `expire_leases_in_txn` 先鎖 `dispatch_leases` 再鎖 `build_attempts`，`upsert_target_status_in_txn` 先鎖 `build_attempts` 再鎖 `dispatch_leases`，存在死鎖反序 | `orion2/crates/orion-db/src/leases.rs:573-605,691-728`、`orion2/crates/orion-db/src/target_status.rs:42-73` |
| `log_cursor.rs` 鎖 `build_log_cursors`、`tasks.rs` 鎖 `environments -> tasks -> build_attempts` | `orion2/crates/orion-db/src/log_cursor.rs:80,146`、`orion2/crates/orion-db/src/tasks.rs:83,227,245,389` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] 重構 `leases.rs` 與 `target_status.rs`，使全部 `orion-db` 事務嚴守單一全域行鎖偏序 `environments < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`（無鎖查外鍵後於鎖內重驗狀態）。
- [x] 實作 `cancel_task`：以 `tasks FOR UPDATE` 為唯一線性化點，將 `accepted`/`running` task 與最新 attempt 原子轉為 `cancelled`，同事務釋放活躍 lease（回傳 `CancelledLeaseInfo { worker_id, attempt_id, lease_id }`）並寫入 `lifecycle_events`/`audit_events`。
- [x] `cancel_task` 對不存在或跨環境任務回傳 `NotFound`，對已終態任務回傳 `Conflict` 且零事件寫入。
- [x] `cancel_task` 先提交後，並發或後續之 `complete_attempt`/`upsert_target_status`/`validate_active_lease_for_output` 必回 `StaleLease` 且 `expire_leases` 跳過；反之先完成時 `cancel_task` 回 `Conflict`。
- [x] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-db/tests/cancel_and_lock_order.rs`，以 `tokio::sync::Barrier` 對撞 `cancel` vs `complete`/`target_status`/`output`/`expire_leases`（驗證零 PostgreSQL `40P01` 死鎖），接入 `scripts/ci/run-integration.sh`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/db.md` 記錄全域行鎖偏序與 `cancel_task` 線性化語義。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-db --test cancel_and_lock_order -- --ignored`（`passed >= 4, failed = 0`）。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-06`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-db/src/{tasks,leases,target_status,log_cursor,store,lib}.rs`、`orion2/crates/orion-db/tests/cancel_and_lock_order.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/db.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/db.md`（全域行鎖偏序）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；`cancel_task` 嚴守 `environment_id` 隔離`

**Performance budget:** `無鎖查 ID 後單次主鍵鎖定，避免全表鎖`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-db-unified-lock-order-and-cancel; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=INT-06; writeset=orion-db-lock-order-cancel-ci-docs-plan; release=independent; split-from=INT-06; exception=N/A`

---

### Task INT-07: `orion-server` 接通 `POST`/`GET` 與 WS `Task` 之 `TaskSourceRef` 來源綁定

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-server` 接通 `POST /v1/tasks`、`GET /v1/tasks/{task_id}` 與 WS `WsMessage::Task` 的 `TaskSourceRef` 驗證、持久化與下發，確保無 `source` 舊請求零行為變化。

**Out of scope:** 不新增 `GET /v1/tasks` 列表端點（拆至 `INT-41`）；不實作取消端點（`INT-08`）或 Worker 列表端點（`INT-28`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` `http.rs` 與 `ws.rs` 尚未透傳 `source` 至 DB 與 WS 派發 | `orion2/crates/orion-server/src/http.rs:239-251`、`orion2/crates/orion-server/src/ws.rs` |

**Acceptance criteria (4 atomic predicates):**

- [x] `POST /v1/tasks` 驗證並保存 `source`；無效 `source` 回 `400 invalid_request` 且不寫庫。
- [x] `POST /v1/tasks` 相同 `Idempotency-Key` 但不同 `source` 回 `409 conflict`。
- [x] `GET /v1/tasks/{task_id}` 與下發給 worker 的 `WsMessage::Task` 正確帶回 `source`（無 `source` 時省略鍵值）。
- [x] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/task_source_binding.rs` 覆蓋正例建立/查詢/WS 派發、無效 `source` `400` 與冪等 `409`，並接入 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-server --test task_source_binding -- --ignored`（`passed >= 3, failed = 0`）。
- [x] `cargo test --manifest-path Cargo.toml -p orion-server --lib`（`passed >= 1, failed = 0`）。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-27`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-server/src/{http,ws,lib}.rs`、`orion2/crates/orion-server/tests/task_source_binding.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md` 移除 `INT-05 -> INT-07` 過渡拒絕註記並確認 `source` 持久化與下發啟用`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；嚴守 `task.write`/`task.read` scope 與 `environment_id` 隔離`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-task-source-wiring; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=4/8; landing=2; prod-files=3; scope=M; deps=INT-27; writeset=orion-server-source-ci-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-08: `orion-server` `POST /v1/tasks/{task_id}/cancel`、後置 WS `Cancel` 交付與 `stale_lease` 閉環

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作 `POST /v1/tasks/{task_id}/cancel`（先提交 `cancel_task` DB 事務作唯一線性化點，再非阻塞盡力向活躍 worker 推送 `WsMessage::Cancel`），覆蓋斷線/通道滿/`stale_lease` 寫幀拒絕與並發競態測試；**本卡完工即滿足 `plan-20261120-worker-runner.md` `DEP-WK-01`（精確 6 卡：`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）**。

**Out of scope:** 不實作 `GET /v1/tasks`（`INT-41`）與 `GET /v1/workers/status`（`INT-28`）；不包含 `mega2` webhook/回呼（Phase 2）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 無 `POST /v1/tasks/{task_id}/cancel` 與 WS `Cancel` 推送路徑；`deploy/nginx.conf:38` `location ^~ /v1/tasks/` 已覆蓋 `/v1/tasks/*/cancel` | `orion2/crates/orion-server/src/http.rs:239-251`、`orion2/deploy/nginx.conf:38-40` |
| `plan-20261120-worker-runner.md` `DEP-WK-01` 依賴精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）交付 `TaskSourceRef` 與 `WsMessage::Cancel` | `orion2/docs/plan/plan-20261120-worker-runner.md:86,351` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] `POST /v1/tasks/{task_id}/cancel` 強制 `task.write` scope 與合法 `X-Request-Id`；提交 DB 後回 `200 TaskCancelResponse { status: "cancelled" }`，不存在/跨環境回 `404`，已終態回 `409`。
- [x] DB 提交後以非阻塞/有界逾時向活躍 WS 推送帶 `lease_id` 的 `WsMessage::Cancel`；WS 斷線、通道滿載或重連中時 DB 取消仍權威（回 `200` 記告警）且重連後不再派發該任務。
- [x] 取消後 worker 若續送舊 `lease_id` 的 `output`/`target_status`/`complete` 幀，一律回純文字 `stale_lease` 且拒絕覆寫 `cancelled`。
- [x] 驗證 `deploy/nginx.conf` 既定 `location ^~ /v1/tasks/` 放行 `/v1/tasks/*/cancel` 且 `python3 scripts/deploy/check-proxy.py` 維持通過。
- [x] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/task_cancel.rs`（覆蓋 WS 收到 `Cancel`、斷線/通道滿取消權威、`stale_lease` 拒絕與取消/完成並發），接入 `scripts/ci/run-integration.sh`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/server.md` 記錄 `POST /v1/tasks/{task_id}/cancel` 與 WS `Cancel`/斷線交付語義。

**Verification:**

- [x] `cargo test --manifest-path Cargo.toml -p orion-server --test task_cancel -- --ignored`（`passed >= 4, failed = 0`）。
- [x] `python3 scripts/deploy/check-proxy.py topology && python3 scripts/deploy/check-proxy.py tls && python3 scripts/deploy/check-proxy.py forwarding` 退出碼 0。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `bash scripts/ci/run-integration.sh` 退出碼 0（`failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings && cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**`；T-5: 解鎖 `DEP-WK-01`（`INT-05`/`INT-25`/`INT-06`/`INT-27`/`INT-07`/`INT-08`）檢核點`

**Dependencies:** `INT-07`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-server/src/{http,ws,lib}.rs`、`orion2/crates/orion-server/tests/{task_cancel,production_bootstrap}.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/server.md`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/server.md` 與 `orion2/docs/api/orion-v1.md`（移除過渡註記）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；`cancel` 嚴守 `task.write` scope 與 `environment_id` 邊界`

**Performance budget:** `WS 推送採非阻塞/有界逾時，絕不阻塞 HTTP handler 或持有 DB 鎖`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-task-cancel-and-ws-delivery; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=2; prod-files=3; scope=M; deps=INT-07; writeset=orion-server-cancel-ci-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-40: 凍結 `orion-contracts` `TaskSummaryItem`/`TaskListResponse` 與分頁游標契約

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `orion-contracts` 凍結 `TaskSummaryItem`、`TaskListResponse` 及 URL-safe base64 no-pad 分頁游標編解碼契約，同步 OpenAPI 3.1 / JSON Schema snapshots 與正負向 wire fixtures，供 `INT-41` 與 `megaui` 查詢列表消費。

**Out of scope:** 不實作 `orion-db`/`orion-server` 列表端點（由 `INT-41` 承接）；不變更 `TaskSourceRef`（`INT-05`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-contracts` 尚無 `TaskSummaryItem`/`TaskListResponse` 與 cursor 編解碼契約 | `orion2/crates/orion-contracts/src/http.rs`、`orion2/crates/orion-contracts/src/openapi.rs` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [ ] 凍結並實作 `TaskSummaryItem`（`task_id`, `environment_id`, `status`, `targets`, `latest_attempt_id?`, `attempt_count`, `source?`, `created_at`, `updated_at`，`#[serde(deny_unknown_fields)]`）。
- [ ] 凍結並實作 `TaskListResponse { namespace, version, items, next_cursor: Option<String> }` 與 `validate()` 校驗。
- [ ] 凍結並實作 URL-safe base64 no-pad cursor 編解碼（`{created_at_rfc3339_nanos}|{task_id}`），非法格式回傳明確錯誤。
- [ ] 同步更新 `crates/orion-contracts/snapshots/openapi-orion-v1.json`（含 `GET /v1/tasks` 查詢參數 `cl_link`/`repo_path`/`commit_sha`/`status`/`limit`/`cursor`）與 JSON Schema snapshots。
- [ ] 新增正例 wire fixtures（含/不含 `next_cursor` 與 `source`）並通過 `wire_fixtures`。
- [ ] 新增負例拒絕 fixtures（非法 `status`、損毀 cursor、未知欄位）並通過 `rejection_cases`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 記錄 `GET /v1/tasks` DTO 與分頁游標格式。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test wire_fixtures`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test schema_snapshot`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test rejection_cases`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更共享 crate `orion-contracts` 公開型別`

**Dependencies:** `INT-08`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-contracts/`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** `orion2/crates/orion-contracts/src/{http,ids,openapi,lib}.rs`、`snapshots/`、`fixtures/`、`docs/api/orion-v1.md`、`plan-status.md`、`plan-20261119-mega-integration.md`（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md` 與 OpenAPI/Schema snapshots`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-contracts-task-list-dto-and-cursor; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=4/8; landing=1; prod-files=4; scope=M; deps=INT-08; writeset=orion-contracts-task-list-plan; release=independent; split-from=INT-05; exception=N/A`

---

### Task INT-41: `orion-db`/`orion-server` `GET /v1/tasks` 有界游標分頁查詢端點

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `orion-db` `list_tasks` 複合索引游標查詢與 `orion-server` `GET /v1/tasks` 端點，支援依 `cl_link`/`repo_path`/`commit_sha`/`status` 篩選與嚴格 `environment_id` 隔離。

**Out of scope:** 不新增 DB schema 遷移（複用 `INT-06` `0003` 複合索引）；不實作 `GET /v1/workers/status`（`INT-28`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-db` 無 `list_tasks` 方法；`orion-server/src/http.rs:239-251` 未掛載 `GET /v1/tasks`（`deploy/nginx.conf:37` `location = /v1/tasks` 已覆蓋） | `orion2/crates/orion-db/src/tasks.rs`、`orion2/crates/orion-server/src/http.rs:239-251`、`orion2/deploy/nginx.conf:37` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `orion-db` 實作 `list_tasks`，依 `(created_at DESC, task_id DESC)` 走 `0003` 複合索引查詢，支援 `cl_link`/`repo_path`/`commit_sha`/`status` 篩選與 `limit` `1..=100` 游標分頁。
- [ ] `GET /v1/tasks` 強制 `task.read` scope 與合法 `X-Request-Id`，越界 `limit` 或非法 `cursor` 回 `400 invalid_request`。
- [ ] 查詢結果嚴格隔離 `environment_id`，絕不回傳其他環境之任務。
- [ ] 分頁遍歷驗證相鄰兩頁 `task_id` 嚴格互斥且聯集等於全量。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/task_list_query.rs`（覆蓋各篩選條件、分頁互斥聯集、跨環境隔離與非法參數 `400`），接入 `scripts/ci/run-integration.sh`、`collect-evidence.sh`、`check-evidence.sh`。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test task_list_query -- --ignored`（`passed >= 4, failed = 0`）。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-40`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-db/src/{tasks,store}.rs`、`orion2/crates/orion-server/src/{http,lib}.rs`、`orion2/crates/orion-server/tests/task_list_query.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A：API 契約已於 `INT-40` 同步 `orion2/docs/api/orion-v1.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；強制 `task.read` scope 與 `environment_id` 隔離`

**Performance budget:** `每頁硬上限 100 筆並走 `0003` 複合索引`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-task-list-query-endpoint; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=3; prod-files=4; scope=M; deps=INT-40; writeset=orion-db-orion-server-list_tasks-ci-plan; release=independent; split-from=INT-07; exception=N/A`

---

### Task INT-26: 凍結 `orion-contracts` Worker Session 狀態查詢契約

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `orion-contracts` 凍結 `WorkerSessionItem` 與 `WorkerSessionListResponse` 完整欄位、枚舉狀態、分頁 cursor 與 OpenAPI/Schema snapshots，供 `INT-28` 與 `megaui` Builds Worker 狀態面板消費。

**Out of scope:** 不修改 DB 或 `orion-server`（由 `INT-28` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-contracts` 尚無 `WorkerSessionItem`/`WorkerSessionListResponse` 契約與 OpenAPI 定義 | `orion2/crates/orion-contracts/src/http.rs`、`orion2/crates/orion-contracts/src/openapi.rs` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [ ] 凍結並實作 `WorkerSessionItem`（`worker_id`, `environment_id`, `hostname`, `status` `online|offline|draining`, `connected_at`, `last_heartbeat_at`, `active_lease_id?`, `active_task_id?`, `active_attempt_id?`，`#[serde(deny_unknown_fields)]`）。
- [ ] 凍結並實作 `WorkerSessionListResponse { namespace, version, items, next_cursor: Option<String> }` 及 `validate()` 校驗（`worker_id ASC` cursor 與 RFC3339 驗證）。
- [ ] 同步更新 `crates/orion-contracts/snapshots/openapi-orion-v1.json`（含 `GET /v1/workers/status`）與 JSON Schema snapshots。
- [ ] 新增正例與負例 wire fixtures（合法列表、非法 status、未知欄位拒絕）並通過契約測試。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 記錄 `GET /v1/workers/status` DTO 與分頁參數。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test wire_fixtures`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test schema_snapshot`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-contracts --test rejection_cases`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更共享 crate `orion-contracts` 公開型別`

**Dependencies:** `INT-41`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-contracts/`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** `orion2/crates/orion-contracts/src/{http,openapi,lib}.rs`、`snapshots/`、`fixtures/`、`docs/api/orion-v1.md`、`plan-status.md`、`plan-20261119-mega-integration.md`（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md` 與 OpenAPI/Schema snapshots`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-contracts-worker-session-status; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=4/8; landing=1; prod-files=3; scope=M; deps=INT-41; writeset=orion-contracts-workers-plan; release=independent; split-from=INT-05; exception=N/A`

---

### Task INT-28: `orion-db`/`orion-server` `GET /v1/workers/status` 端點與 Nginx / `check-proxy.py` 白名單同步

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `orion-db` `list_worker_sessions` 與 `orion-server` `GET /v1/workers/status` 有界分頁端點，同步放行 `deploy/nginx.conf` `location = /v1/workers/status` 並更新 `scripts/deploy/check-proxy.py` 對應白名單斷言。

**Out of scope:** 不新增 `mega2` webhook 路由（`INT-11`/`INT-30`）；不變更 `deploy/compose.yaml` 既定 host 網路設定。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 缺少 `GET /v1/workers/status`；`check-proxy.py:23-57` 硬編碼檢查 `nginx.conf` 允許路徑集合與 `proxy_pass` 數量 | `orion2/crates/orion-server/src/http.rs:239-251`、`orion2/deploy/nginx.conf:52-63`、`orion2/scripts/deploy/check-proxy.py:23-57` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] `orion-db` 實作 `list_worker_sessions`，嚴格按 `environment_id` 隔離並以 `worker_id ASC` 有界分頁（`1..=100`）回傳活躍 session 與綁定之 `active_lease_id`/`active_task_id`/`active_attempt_id`。
- [ ] `GET /v1/workers/status` 強制 `task.read` scope 與合法 `X-Request-Id`，越界 `limit` 或非法 `cursor` 回 `400 invalid_request`，不跨 `environment_id` 洩露資料。
- [ ] `deploy/nginx.conf` 新增 `location = /v1/workers/status` 代理至 `http://127.0.0.1:8080`，維持 `/v1/ready` 與未列路徑回 `404`。
- [ ] `scripts/deploy/check-proxy.py` 同步更新 `EXPECTED_LOCATIONS` 與 `proxy_pass` 計數斷言且執行通過。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/worker_status_list.rs` 並接入 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/server.md` 記錄 `GET /v1/workers/status` 與 Nginx 代理白名單。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test worker_status_list -- --ignored`（`passed >= 2, failed = 0`）。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-26`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-db/src/{leases,store}.rs`、`orion2/crates/orion-server/src/{http,lib}.rs`、`orion2/crates/orion-server/tests/worker_status_list.rs`、`orion2/deploy/nginx.conf`、`orion2/scripts/deploy/check-proxy.py`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/server.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/server.md`、`deploy/nginx.conf` 與 `scripts/deploy/check-proxy.py``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；強制 `task.read` scope 與 `environment_id` 邊界`

**Performance budget:** `每頁上限 100 筆`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-workers-status-and-proxy; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=4; prod-files=5; scope=M; deps=INT-26; writeset=orion-db-orion-server-nginx-check-proxy-ci-plan; release=independent; split-from=INT-08; exception=N/A`

---

### Task INT-29: `mega2` Forward-Only 遷移 `check_result` 單調 `ci_generation` 與跨 Head 撤銷屏障表 `ci_aborted_generations`

**Task type:** `migration`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `mega2` 新增 forward-only SeaORM 遷移 `m20261120_000100_ci_check_result_metadata`，為 `mega2` 自有 PostgreSQL `check_result` 表補齊可空跨任務單調高水位 **`ci_generation BIGINT`** 及 CI 元資料欄位（`ci_task_id`、`ci_attempt_id`、`ci_event_ts`、`ci_details_url`）並冪等確保 `(cl_link, check_type_code)` 唯一索引，同時新建不依賴當前 head 之持久撤銷屏障表 **`ci_aborted_generations (PRIMARY KEY (cl_link, ci_generation))`**，同步更新 `callisto` 實體。

**Out of scope:** 不修改歷史遷移檔 checksum；不新增 `PUT /api/v1/cl/{link}/checks/ci` 路由（`INT-09`）、`run_checks`/head 原位失效（`INT-35`）、Merge Box（`INT-37`）或 B3 合併閘門（`INT-48`）；不讀寫 `orion2` 資料庫（`GC-13`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 現行 `check_result` 實體僅有 9 欄，缺 `ci_generation` 與 CI 審計欄位，且缺不依賴當前 `cl.to_hash` 之按 `(cl_link, ci_generation)` 持久撤銷屏障表 | `mega2/src/callisto/check_result.rs:10-21` |
| `cl_storage.rs:481-497` 依賴 `(cl_link, check_type_code)` 衝突鍵進行 upsert | `mega2/src/jupiter/storage/cl_storage.rs:481-497` |

**Acceptance criteria (5 atomic predicates):**

- [ ] 新增 `mega2/src/jupiter/migration/m20261120_000100_ci_check_result_metadata.rs` 並註冊於 `migration/mod.rs`：為 `check_result` 新增可空 `ci_generation BIGINT`、`ci_task_id VARCHAR(128)`、`ci_attempt_id VARCHAR(128)`、`ci_event_ts TIMESTAMPTZ`、`ci_details_url VARCHAR(512)`。
- [ ] 同遷移建立持久撤銷屏障表 **`ci_aborted_generations`**（`cl_link VARCHAR(64) NOT NULL`, `ci_generation BIGINT NOT NULL`, `commit_sha VARCHAR(128) NOT NULL`, `task_id VARCHAR(128) NOT NULL`, `attempt_id VARCHAR(128) NOT NULL`, `aborted_at TIMESTAMPTZ NOT NULL`, **`PRIMARY KEY (cl_link, ci_generation)`**），不依賴 `cl.to_hash` 即可永久鎖定已撤銷代次。
- [ ] 遷移於升級前清理可能存在之 `(cl_link, check_type_code)` 歷史重複列（保留最新 `updated_at`）並以 `CREATE UNIQUE INDEX IF NOT EXISTS uq_check_result_cl_link_type ON check_result (cl_link, check_type_code)` 建立唯一索引。
- [ ] 更新 `mega2/src/callisto/check_result.rs`、新增 `mega2/src/callisto/ci_aborted_generation.rs` 並同步現有構造函式（非 CI checker 預設上述欄位為 `None`，零回歸）。
- [ ] 新增遷移測試驗證在空庫與非空舊表上可前向升級（含 `ci_aborted_generations` 主鍵約束）且重複執行冪等。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_check_result_metadata`（`passed >= 2, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 新增 `mega2` SeaORM migration 與共享 `callisto` entity 欄位`

**Dependencies:** `INT-28`、`DEP-02`

**Deliverables:** `mega2/src/jupiter/migration/m20261120_000100_ci_check_result_metadata.rs`

**Implementation write set:** `mega2/src/jupiter/migration/m20261120_000100_ci_check_result_metadata.rs`、`mega2/src/jupiter/migration/mod.rs`、`mega2/src/callisto/{check_result,ci_aborted_generation}.rs`、`mega2/src/ceres/merge_checker/mod.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 7 檔（生產檔案 5 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `N/A（API 與範例設定於 `INT-09` 同步）`

**Rollback mode:** `forward-only`

**Migration and rollback:** ``GC-13`：僅作用於 `mega2` 自有 PostgreSQL；新增表與欄位全為 additive，回退採新 forward migration`

**Security and privacy:** `Inherited`

**Performance budget:** `唯一索引 `(cl_link, check_type_code)` 與主鍵 `(cl_link, ci_generation)` 支撐 `O(1)` 條件更新與屏障查詢`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=migration; axis=mega2-check-result-ci-metadata-migration; recovery=forward-only; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=3; prod-files=5; scope=M; deps=INT-28,DEP-02; writeset=mega2-migration-entity-plan; release=family child (REL-INT-01); split-from=INT-09; exception=N/A`

---

### Task INT-09: `mega2` 外部 CI 狀態寫入 API（結構化回應 DTO、跨 Head 持久 `ci_aborted_generations` 屏障與 `PENDING` 狀態機）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `mega2` 新增預設關閉、受獨立 `[ci_checks]` Bearer token 保護的 `PUT /api/v1/cl/{link}/checks/ci` 端點，凍結全狀態一致非空請求 DTO 與**結構化回應 DTO（`{ outcome, current_status, ci_generation }`）**，於 `mega_cl FOR UPDATE -> check_result FOR UPDATE` 鎖內實作嚴格狀態機：`status = "aborted"` **不依賴當前 `cl.to_hash` 或 `cl.status`** 即可原子落盤 `ci_aborted_generations(cl_link, G)`（徹底免疫 `A -> B -> 墓碑 -> A -> 遲來 PENDING`）；且 `PUT(pending)` 遇已撤銷或已終態代次一律回 **`409`（`generation_aborted` / `already_terminal`）絕不回 `200`**。

**Out of scope:** 不修改 `CheckerRegistry::run_checks` 或 head 原位失效（`INT-35`）；不修改 Merge Box 讀取（`INT-37`）與 B3 合併閘門（`INT-48`）；不得重新啟用 `[build]` 或 `[orion_server]`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `cl_storage.rs:481-497` 現行無條件覆寫 `check_result`，缺 `PENDING` 前置狀態機、跨 head 持久撤銷屏障與可區分 `already_pending` vs 終態衝突的結構化回應契約 | `mega2/src/jupiter/storage/cl_storage.rs:481-497`、`mega2/src/api/router/cl_router.rs` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [ ] 新增預設關閉的 `[ci_checks]` 設定（`enabled: bool = false`、`token_ref` 經 secret file/vault 載入），且 `[build]`/`[orion_server]` 維持 fail-closed 拒絕。
- [ ] 凍結 `PUT /api/v1/cl/{link}/checks/ci` 全狀態一致非空請求 DTO（`commit_sha`、`task_id`、`attempt_id`、`ci_generation > 0`、`occurred_at`、`status IN (pending|running|passed|failed|cancelled|aborted)`、`summary` 必填非空，僅 `details_url` 可空）與結構化回應 DTO（`200`: `{ outcome, current_status, ci_generation }`；`409`: `{ code, current_status?, ci_generation? }`）；**錯誤碼嚴格可區分**：未授權回 `401`、**`[ci_checks].enabled == false` 固定回 `503 Service Unavailable { code: "ci_checks_disabled" }`（嚴禁回 `404`）**、僅當啟用且 CL 確不存在時回 **`404 Not Found { code: "cl_not_found" }`**。
- [ ] 單一事務先鎖 `mega_cl FOR UPDATE -> check_result (CiStatus) FOR UPDATE` 處理**跨 head 持久撤銷屏障 `status = "aborted"`**：**不要求 `req.commit_sha == cl.to_hash` 或 `cl.status == Open`**（僅驗 CL 存在；**若 `check_result` 已匹配同四元組 `(G, task_id, attempt_id)` 且為任一非 `ABORTED` 終態 `PASSED`、`FAILED` 或 `CANCELLED`，嚴禁寫入 `ci_aborted_generations` 且一律回 `409 Conflict { code: "already_terminal", current_status, ci_generation: G }`**）；否則原子 `INSERT INTO ci_aborted_generations (cl_link, ci_generation, commit_sha, task_id, attempt_id, aborted_at)`（同 ID 冪等回 `200 { outcome: "already_aborted", current_status: "ABORTED", ci_generation: G }`，異 ID 回 `409 stale_generation`）；僅當現行 `check_result` 匹配 `(G, PENDING)` 時順帶原位轉 `status = "ABORTED"`（絕不覆蓋其他 commit 或更高代次列），新寫入回 `200 { outcome: "aborted_recorded", current_status: "ABORTED", ci_generation: G }`。
- [ ] 同事務處理 `pending` 與 `running`（**`running` 明確映射至儲存狀態 `PENDING`**，兩者皆非 `PASSED`、於 B3 `enabled=true` 時阻斷合併）：**先查 `ci_aborted_generations(cl_link, G)`，命中一律回 `409 Conflict { code: "generation_aborted", current_status: "ABORTED", ci_generation: G }` 零寫入**；再驗 `cl.status == Open`（`409 cl_not_open`）與 `req.commit_sha == cl.to_hash`（`409 stale_commit`）；同四元組既有 `PENDING` 時 `pending`/`running` 皆維持 `status = "PENDING"`（`running` 可原位更新 `summary`/`ci_event_ts`/`details_url`）並回 `200 { outcome: "already_pending", current_status: "PENDING", ci_generation: G }`；**同四元組既有任一終態（`PASSED`/`FAILED`/`CANCELLED`/`ABORTED`）一律回 `409 Conflict { code: "already_terminal", current_status, ci_generation: G }`（嚴禁回 `200`）**；僅無既有列或 `G > existing.ci_generation` 時寫入 `PENDING` 並回 `200 { outcome: "pending_registered", current_status: "PENDING", ci_generation: G }`；其餘回 `409 stale_generation`。
- [ ] 同事務處理一般終態（`passed` → `PASSED`、`failed` → `FAILED`、**`cancelled` 明確寫入儲存狀態 `CANCELLED`**，僅 `PASSED` 可放行 B3 合併，`FAILED`/`CANCELLED` 皆阻斷合併）：先查 `ci_aborted_generations(cl_link, G)`（命中回 `409 generation_aborted`），再驗 `cl.status == Open` 與 `req.commit_sha == cl.to_hash`（`409 cl_not_open`/`stale_commit`）；**嚴禁於無列或 `INVALIDATED` 上直接寫入（回 `409 not_registered`）**；僅既有列為 `PENDING` 且四元組匹配時轉為對應終態（`PASSED`/`FAILED`/`CANCELLED`）回 `200 { outcome: "terminal_recorded", current_status, ci_generation: G }`；同四元組已為相同終態回冪等 `200 { outcome: "already_terminal", current_status, ci_generation: G }`，同四元組已為不同終態回 `409 already_terminal`，其餘回 `409 stale_generation`。
- [ ] 新增整合與契約測試 `ci_status_write` 覆蓋全欄位請求與結構化回應 DTO、**`enabled == false` 固定回 `503 ci_checks_disabled` vs CL 缺失回 `404 cl_not_found`**、**`running` 映射 `PENDING`（更新摘要與終態拒寫）與 `cancelled` 寫入 `CANCELLED`（含 `cancelled -> aborted` 回 `409 already_terminal` 零寫墓碑 `-> cancelled` 續回 `200 already_terminal` 序列，以及後續 `pending`/`passed` 回 `409 already_terminal`）**、`409 cl_not_open`/`stale_commit`/`stale_generation`/`not_registered`/`generation_aborted`/`already_terminal`、禁止空列/`INVALIDATED` 寫 `passed`、**跨 head 屏障測試 `A -> B -> PUT(G, A, aborted) 落盤 ci_aborted_generations 且不污染 B -> 切回 A -> 遲來 PUT(G, A, pending) 回 409 generation_aborted 零寫入`**與並發雙寫安全。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `mega2` OpenAPI 註解與 `mega2/config/config-review.toml` `[ci_checks]` 範例（附完整 `pending`/`running`/`passed`/`failed`/`cancelled`/`aborted` 狀態對照表與 JSON 範例）。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_status_write`（`passed >= 17, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml test_load_str_rejects_removed_orion_sections`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更 `mega2` config 與 `cl_router` 公開 API`

**Dependencies:** `INT-29`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/config/{model,validate}.rs`、`mega2/src/api/router/cl_router.rs`、`mega2/src/jupiter/storage/cl_storage.rs`、`mega2/config/config-review.toml`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔 + 設定範例，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `mega2` OpenAPI schema 與 `mega2/config/config-review.toml``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A（表結構已於 `INT-29` forward-only 交付）`

**Security and privacy:** `Constant-time token 比對；`[ci_checks]` 預設關閉；`ci_aborted_generations` 跨 head 屏障防延遲 `PENDING` 復活`

**Performance budget:** `單一事務主鍵/唯一索引 `O(1)` 查詢與條件更新`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-external-ci-check-write-api; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=3; prod-files=4; scope=M; deps=INT-29; writeset=mega2-config-cl_router-cl_storage-plan; release=family child (REL-INT-01); split-from=N/A; exception=N/A`

---

### Task INT-35: `mega2` 隔離 `run_checks` 寫回並於 head 變更時原位 `INVALIDATED`（保留 `ci_generation` 高水位防 `A -> B -> A` 重放）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 保護 `mega2` `CiStatus` 列寫入完整性與跨 head 防重放高水位：(1) `CheckerRegistry::run_checks` 顯式排除 `CheckType::CiStatus`；(2) `update_existing_cl`（`code_edit/model.rs`）與 `update_branch` 兩條變更 head 分支（`mono_api_service/branch.rs`）在更新 `mega_cl.to_hash` 之同一 DB 事務內依 `mega_cl FOR UPDATE -> check_result FOR UPDATE` 鎖序**原位更新 `status = "INVALIDATED"`、清空 `ci_task_id`/`ci_attempt_id` 並嚴格保留既有 `ci_generation` 高水位（絕不刪除該列或歸零高水位）**，徹底杜絕 `A -> B -> A` 後舊 A 回呼放行合併。

**Out of scope:** 不修改 Merge Box 讀取與入隊前檢查（`INT-37`）或 B3 落地合併事務（`INT-48`）；不新增 `ClUpdated` webhook 派發（`INT-24`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `merge_checker/mod.rs:195-217` 經 `save_check_results` 批量覆寫已註冊 checker 結果，會覆蓋外部權威 `CiStatus` | `mega2/src/ceres/merge_checker/mod.rs:195-217`、`mega2/src/jupiter/storage/cl_storage.rs:481-497` |
| 若於 head 變更時直接 `DELETE` `CiStatus` 列，在 `A -> B -> A` 回復至舊 commit 時會遺失 `ci_generation` 高水位；原位設 `INVALIDATED` 保留高水位可永久防重放 | `mega2/src/ceres/code_edit/model.rs:270-278`、`mega2/src/ceres/api_service/mono_api_service/branch.rs:32,131-147,185-207` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `CheckerRegistry::run_checks`（`merge_checker/mod.rs`）顯式跳過 `CheckType::CiStatus`，確保內部 checker 永不經 `save_check_results` 寫入或覆蓋 `CiStatus`。
- [ ] `update_existing_cl`（`code_edit/model.rs`）在推進 `to_hash` 的同一 DB 事務內依 `mega_cl FOR UPDATE -> check_result (CiStatus) FOR UPDATE` 鎖序原位將 `CiStatus` 更新為 `(commit_id = new_to_hash, status = "INVALIDATED", ci_task_id = NULL, ci_attempt_id = NULL)` 並**保留既有 `ci_generation` 高水位**（無變更 `(true, true)` 推送不變動）。
- [ ] `update_branch`（`mono_api_service/branch.rs`）於兩條變更 head 事務（無差集 rebase `131-147` 當 `to_hash != target_head`、正常 rebase `185-207` 當 `to_hash != new_head`）同事務原位執行相同 `INVALIDATED` 高水位保留更新（`Already up-to-date` 不變動）。
- [ ] 整合測試 `ci_write_isolation_and_invalidation` 驗證：`run_checks` 與 `PUT /checks/ci` 並發零覆寫；`update_existing_cl`/`update_branch` 推進 head 原位設 `INVALIDATED` 且保留 `ci_generation`；`A (gen=11) -> B -> A` 回復後遲來舊 A `PUT(gen=11, passed)` 必遭 `409` 拒絕且絕不可重新放行合併。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_write_isolation_and_invalidation`（`passed >= 5, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml run_checks_fails_closed_under_trunk`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-09`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/ceres/merge_checker/mod.rs`、`mega2/src/ceres/code_edit/model.rs`、`mega2/src/ceres/api_service/mono_api_service/branch.rs`、`mega2/src/jupiter/storage/cl_storage.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（`[ci_checks]` 行為於 `INT-09` 記錄）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `統一 `mega_cl -> check_result` 鎖序並永久保留 `ci_generation` 高水位防 `A -> B -> A` 重放`

**Performance budget:** `同事務主鍵原位更新 `O(1)``

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-ci-write-isolation-and-head-invalidation; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=3/8; landing=4; prod-files=4; scope=M; deps=INT-09; writeset=mega2-merge_checker-code_edit-branch-cl_storage-plan; release=family child (REL-INT-01); split-from=INT-09; exception=N/A`

---

### Task INT-37: `mega2` Merge Box 讀取與入隊前檢查 `CiStatus` 閘門（`[ci_checks].enabled` 開關保護）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 改造 `GET /api/v1/cl/{link}/merge-box` 與合併入隊前檢查 `ensure_merge_entry_prechecks`（涵蓋 `/merge`、`/merge-no-auth` 與 `/merge-queue/add`）：於 `[ci_checks].enabled == true` 時強制核對 `commit_id == cl.to_hash && status == "PASSED"`（缺失、舊 commit、`INVALIDATED`、`PENDING` 或 `FAILED` 一律 fail-closed），預設 `[ci_checks].enabled == false` 時完全保留既有非 CI 行為。

**Out of scope:** 不修改 B3 最終落地合併事務（拆至 `INT-48`）；不修改 `orion2` 端（`INT-36`/`INT-12`/`INT-50`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `cl_router.rs:530-540` 讀取 `check_result` 未檢查 `commit_id == cl.to_hash`；`merge.rs:41-61,226-243` 入隊前僅檢查 GPG 未檢查 `CiStatus` | `mega2/src/api/router/cl_router.rs:530-540`、`mega2/src/ceres/api_service/mono_api_service/merge.rs:41-61,226-243` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `GET /api/v1/cl/{link}/merge-box`（`cl_router.rs`）在 `[ci_checks].enabled == true` 時核對 `row.commit_id == cl.to_hash && row.status == "PASSED"`（缺失、舊 commit、`INVALIDATED`、`PENDING` 或 `FAILED` 均呈未通過）；`enabled == false` 維持既有行為。
- [ ] `mono_api_service/merge.rs` 新增 `ensure_ci_check_passed` 並掛載於 `ensure_merge_entry_prechecks`（覆蓋 `/merge`、`/merge-no-auth`、`/merge-queue/add`），在 `[ci_checks].enabled == true` 時拒絕無當前 `to_hash` `PASSED` 之 CL 入隊。
- [ ] 當 `[ci_checks].enabled == false`（預設）時，`ensure_merge_entry_prechecks` 跳過 `CiStatus` 檢查，缺 CI 列之既有 CL 正常放行零回歸。
- [ ] 整合測試 `ci_merge_box_and_precheck` 驗證：`enabled = false` 無 CI 列放行、`enabled = true` 缺列／舊 commit／`INVALIDATED`／`PENDING`／`FAILED` 拒單，以及匹配當前 `to_hash` `PASSED` 放行。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_merge_box_and_precheck`（`passed >= 4, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-35`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/api/router/cl_router.rs`、`mega2/src/ceres/api_service/mono_api_service/merge.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（`[ci_checks]` 閘門規則於 `INT-09` 記錄）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Fail-closed Merge Box 與入隊閘門；預設關閉不破壞既有部署`

**Performance budget:** `單筆主鍵查詢 `O(1)``

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-ci-merge-box-and-entry-precheck; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=INT-35; writeset=mega2-cl_router-merge-merge-box-precheck-plan; release=family child (REL-INT-01); split-from=INT-35; exception=N/A`

---

### Task INT-48: `mega2` B3 最終合併事務原子 `mega_cl FOR UPDATE` Head 綁定與 `enabled`-Gated `CiStatus` 重驗

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 凍結 B3 最終落地合併事務（`push_queue_service.rs:3281-3439`）之鎖序、head 綁定與 `[ci_checks].enabled` 開關語義：永遠以 `get_cl_for_update_in_txn` 鎖定 `mega_cl` 並驗證 `cl.to_hash == row.new_id`；於同事務讀取啟動設定 `ctx.storage.config().ci_checks.enabled`——`false` 維持既有非 CI 合併行為，`true` 則續鎖 `check_result (CiStatus) FOR UPDATE` 重驗當前 `PASSED` 並持鎖至 `apply_update_result_in_txn` 與 `txn.commit()`。

**Out of scope:** 不在持有 PG 行鎖之 B3 事務內發起任何外部網路請求；不修改 `orion2` 端（`INT-36`/`INT-12`/`INT-50`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `push_queue_service.rs:3281-3439` 在 B3 執行時使用無鎖 `get_cl_in_txn`，未驗證 `cl.to_hash == row.new_id`，亦未於啟用 `[ci_checks]` 時同事務持鎖重驗 `CiStatus` | `mega2/src/jupiter/service/push_queue_service.rs:3281-3439`、`mega2/src/ceres/api_service/mono_api_service/merge.rs:96-145` |

**Acceptance criteria (7 atomic predicates):**

- [ ] B3 最終落地事務（`push_queue_service.rs:3281`）改以 `get_cl_for_update_in_txn(&payload.cl_link, &txn)` 鎖定 `mega_cl` 並驗證 `cl.to_hash == row.new_id`（入隊 head 綁定，無論開關均生效；不符即 fail-closed 呼叫 `b3_fail_merge(..., "MergeFailure", ...)`）。
- [ ] 同 B3 事務在持有 `mega_cl FOR UPDATE` 下讀取啟動配置 `ctx.storage.config().ci_checks.enabled`：當 `false`（預設）時跳過 `CiStatus` 檢查維持既有非 CI 合併；當 `true` 時續鎖 `check_result (CiStatus) FOR UPDATE`（嚴守 `mega_cl < check_result` 鎖序）驗證 `row.commit_id == cl.to_hash && row.status == "PASSED" && row.ci_generation.is_some()` 並持鎖至 `apply_update_result_in_txn` 與 `txn.commit()`。
- [ ] 確定性測試 `b3_allows_merge_without_ci_when_ci_checks_disabled`：預設 `enabled = false` 且無 `CiStatus` 列時 B3 正常合併成功。
- [ ] 確定性測試 `b3_rejects_missing_ci_and_switch_enabled`：`enabled = true` 缺列、`INVALIDATED`、`CANCELLED`、`ABORTED` 或 `FAILED` 均拒併（僅 `status == "PASSED"` 放行），且 CL 於 `enabled = false` 入隊、重啟切換為 `enabled = true` 後由 B3 執行時亦 fail-closed 拒併。
- [ ] 確定性測試 `b3_rejects_head_advance_after_enqueue`：commit A `PASSED` 入隊（`new_id = A`）後、B3 前 head 推進至 B（或 `A -> B -> A` 回復但無新註冊 `PASSED`）→ B3 拒併且 main ref 未變。
- [ ] 確定性測試 `b3_rejects_pending_retry_before_landing`：commit A `PASSED` 入隊後、B3 前高代 `PENDING` 寫入 `check_result` → B3 拒併。
- [ ] 並發確定性測試 `b3_concurrent_with_head_update_and_ci_write`：以 `tokio::sync::Barrier` 讓 B3 與 `update_existing_cl`/`update_branch`/`PUT /checks/ci (PENDING)` 及 `A -> B -> A` 延遲回呼並發對撞，驗證嚴格可線性化、零未驗 head 落地且零 PostgreSQL `40P01` 死鎖。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml b3_allows_merge_without_ci_when_ci_checks_disabled`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml b3_rejects_`（`passed >= 3, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml b3_concurrent_with_head_update_and_ci_write`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更 `mega2` B3 最終合併事務`

**Dependencies:** `INT-37`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/jupiter/service/push_queue_service.rs`、`mega2/src/jupiter/storage/cl_storage.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（B3 開關與鎖序於 `ADR-INT-04` 凍結）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `綁定入隊 head 至最終落地提交；`enabled = true` 零 TOCTOU；`enabled = false` 零回歸`

**Performance budget:** `純本地 PG 主鍵鎖重驗（無事務內網路 I/O），耗時 `O(1)``

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-b3-atomic-head-binding-and-ci-gate; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=2; prod-files=2; scope=M; deps=INT-37; writeset=mega2-push_queue_service-cl_storage-B3-gate-plan; release=family child (REL-INT-01); split-from=INT-37; exception=N/A`

---

### Task INT-36: `orion-db` Forward-Only 遷移 `0004`（`tasks` 命名空間對齊、單調 `lease_epoch` Fencing `ci_attempt_intents` 與 `ci_callback_outbox`）

**Task type:** `migration`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 於 `orion2` 自有 PostgreSQL（`GC-13`）新增 forward-only 遷移 `0004_ci_generation_and_outbox.sql`：(1) 為 `tasks` 新增 `idempotency_namespace TEXT NOT NULL DEFAULT 'create_task'` 並升級唯一約束為 **`UNIQUE (environment_id, idempotency_namespace, idempotency_key)`**，端到端對齊複合操作鍵命名空間且 100% 相容既有 `create_task` 呼叫；(2) 建立 `build_attempts_ci_gen_seq` 與 **`ci_attempt_intents`**（含單調遞增 fencing token **`lease_epoch BIGINT NOT NULL DEFAULT 1`**，全體 4 項持有者狀態轉換皆於鎖內條件比對 `(lease_owner, lease_epoch, lease_expires_at > now())`）；(3) 建立持久 **`ci_callback_outbox`** 表。

**Out of scope:** 不實作 `orion-server` Mega2-First HTTP 註冊與協調器（`INT-12`）或 outbox 交付工作器（`INT-50`）；不讀寫 `mega2` 資料庫（`GC-13`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 現行 `0001_schema_v1.sql:34` 與 `tasks.rs:79` 以 `(environment_id, idempotency_key)` 唯一且未分命名空間；同時過期租約持有者若未受單調 `lease_epoch` 保護可在新持有者接管後誤撤銷操作 | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:20-66`、`orion2/crates/orion-db/src/tasks.rs:79,239,265` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [ ] `0004_ci_generation_and_outbox.sql` 在空庫與非空 `0001`～`0003` 庫上前向升級成功：(a) 為 `tasks` 新增 `idempotency_namespace TEXT NOT NULL DEFAULT 'create_task' CHECK (idempotency_namespace IN ('create_task','webhook_cl','storage_event'))` 並將唯一約束替換為 **`UNIQUE (environment_id, idempotency_namespace, idempotency_key)`**（更新 `tasks.rs:79` 查詢與既有 `POST /v1/tasks` 預設 `'create_task'` 零回歸）；(b) 建立 `build_attempts_ci_gen_seq` 與 `build_attempts.ci_generation BIGINT NOT NULL DEFAULT nextval(...)`（非空庫單調回填）；(c) 建立 **`ci_attempt_intents`**（**`PRIMARY KEY (environment_id, op_kind, scope_id, client_key)`**，`request_hash`, `request_payload_json JSONB`, `cl_link`, `commit_sha`, `task_id`, `attempt_id`, `ci_generation UNIQUE`, `state IN ('reserved','mega2_pending','committed','aborted')`, `lease_owner`, **`lease_epoch BIGINT NOT NULL DEFAULT 1`**, `lease_expires_at`, **`recovery_deadline_at TIMESTAMPTZ NOT NULL`**（首次預留時固定寫入 `created_at + interval '60 seconds'`，跨接管、重試與重啟永不重置）, `error_status`, `error_code`, `error_message`, `created_at`, `updated_at`）。
- [ ] 同遷移建立自有 PG `ci_callback_outbox` 表（`id`, `cl_link`, `commit_sha`, `task_id`, `attempt_id`, `ci_generation`, `callback_kind IN ('terminal','abort_tombstone')`, `status`, `summary`, `occurred_at`, `attempt_count`, `next_retry_at`, `delivered_at`, `terminal_outcome`，`UNIQUE (attempt_id, callback_kind)`）與未交付部分索引。
- [ ] 提供 `reserve_ci_intent` 與 `claim_expired_ci_intents`（後者同時掃描租約逾期 `lease_expires_at IS NULL OR lease_expires_at <= now()` 之 **`'reserved'` 與 `'mega2_pending'`**）：首次預留寫入 `lease_epoch = 1`；任何逾期接管原子執行 **`SET lease_owner = $new_owner, lease_epoch = lease_epoch + 1, lease_expires_at = now() + 15s`**（絕不搶占有效租約）；`request_hash` 不符回 `Conflict`、`committed` 回原結果、**`aborted` 直接重播持久終態錯誤**、他人持有效租約回 `InFlight`。
- [ ] **全覆蓋統一單調 `lease_epoch`＋有效期 Fencing**：全部 4 項持有者發起操作——**`mark_ci_intent_mega2_pending`**（限 `state='reserved'`）、**`commit_task_or_retry_from_intent`**（限 `state='mega2_pending'`，寫入對應 `idempotency_namespace` 之 `tasks`/`build_attempts` 並置 `'committed'`）、**`abort_ci_intent_if_uncommitted`**（限 `state IN ('reserved','mega2_pending')` 且 `NOT EXISTS build_attempts(attempt_id)`，置 `'aborted'` 存錯並可選原子寫入 `'abort_tombstone'` outbox）與 **`release_ci_intent_lease`**（限 `state IN ('reserved','mega2_pending')`，將 `lease_expires_at` 置為 `now()` 釋出租約）——均於單一事務鎖定 intent 行並**統一原子驗證 `lease_owner = $owner AND lease_epoch = $epoch AND lease_expires_at > now()`**；凡 `owner`/`epoch` 失配或租約已逾期（無論是否已被新持有者接管），一律回 **`Err(StaleIntentLease)` 零寫入、零 outbox 列**。
- [ ] `complete_attempt`/`cancel_task`/`expire_leases` 於同一事務檢查同 `cl_link` 是否已存在更高 `ci_generation` 之已提交 attempt（有則抑制舊代 `passed` 記審計，否則寫入 `'terminal'` outbox）；提供按 `cl_link` 依 `ci_generation ASC` 排序之 `claim_due_ci_outbox` 與 `mark_ci_outbox_result`。
- [ ] 提供權威唯讀冪等重播查詢 **`lookup_create_task_idempotency(environment_id, idempotency_key)`**（於 `0004` 遷移後執行，同時核查 `tasks (idempotency_namespace = 'create_task') JOIN build_attempts (attempt_number = 1)` 與 `ci_attempt_intents (op_kind = 'create_task', scope_id = '')`）：依序回傳 `Committed { task_id, initial_attempt_id, initial_status: "accepted", source }`（永遠鎖定不可變 `attempt_number = 1`，即使任務已經多次 retry 亦不受影響）、`InFlight { task_id, initial_attempt_id, source }`（涵蓋 `'reserved'` 與 `'mega2_pending'` 在途狀態）、`Aborted { error_status, error_code, error_message, source }` 或 `NotFound`。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-db/tests/ci_generation_and_outbox.rs` 覆蓋非空庫升級、**同環境 `create_task` 與 `webhook_cl` 使用相同碰撞字串 `mega2-cl-{event_id}` 均實際提交至 `tasks` 並各自重送回原結果**、**`lookup_create_task_idempotency` 覆蓋 `InFlight` (`reserved`/`mega2_pending`)、`Committed`（含任務已 retry 至 attempt 2 仍回傳不可變 `attempt_number = 1`）、`Aborted`、`NotFound` 與跨環境/跨命名空間隔離**、**過期持有者分別在「已過期未接管（同 `epoch=1`）」與「新 `epoch=2` 已接管」兩種情境下嘗試全部 4 種操作（`mark`/`commit`/`abort`/`release`）一律回 `StaleIntentLease` 零破壞**、`aborted` 順序/併發重播、`claim_expired_ci_intents` 掃描兩狀態及 outbox 排序；同步更新 `crates/orion-db/tests/migrate.rs`、`scripts/test-infra/assert-schema.sh` 與 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/db.md` 記錄 schema v4（`tasks.idempotency_namespace`、`0004` 複合鍵 `ci_attempt_intents`、持久化 `recovery_deadline_at`、統一全 4 項 `lease_epoch`＋有效期 fencing、`lookup_create_task_idempotency`、終態 `aborted` 與 `ci_callback_outbox`）。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-db --test migrate -- --ignored`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path Cargo.toml -p orion-db --test ci_generation_and_outbox -- --ignored`（`passed >= 12, failed = 0`）。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`/`T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 新增 `crates/orion-db/migrations/0004_ci_generation_and_outbox.sql`；T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-48`

**Deliverables:** `orion2/crates/orion-db/migrations/0004_ci_generation_and_outbox.sql`

**Implementation write set:** `orion2/crates/orion-db/migrations/0004_ci_generation_and_outbox.sql`、`orion2/crates/orion-db/src/{tasks,leases,models,store,lib}.rs`、`orion2/crates/orion-db/tests/{migrate,ci_generation_and_outbox}.rs`、`orion2/scripts/test-infra/assert-schema.sh`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/db.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔 + 遷移 1 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/db.md`（schema v4）`

**Rollback mode:** `forward-only`

**Migration and rollback:** ``GC-13`：僅作用於 `orion2` 自有 PostgreSQL；新增序列、命名空間欄位（預設 `'create_task'`）與表均為前向演進，回退採新 forward migration`

**Security and privacy:** `Inherited；嚴守 `(environment_id, idempotency_namespace, idempotency_key)` 與 `lease_epoch` 單調 fencing`

**Performance budget:** `主鍵單行操作 `O(1)`，outbox 部分索引僅覆蓋未交付列`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=migration; axis=orion-db-ci-intents-generation-and-outbox; recovery=forward-only; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=2; prod-files=5; scope=M; deps=INT-48; writeset=orion-db-0004-ns-intents-epoch-outbox-ci-docs-plan; release=family child (REL-INT-01); split-from=INT-06; exception=N/A`

---

### Task INT-12: `orion-server` 複合鍵 Mega2-First 線性化、`lease_epoch` 全轉換 Fencing、嚴格 `PENDING` 回應核驗與背景協調器

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `orion-server` **命名空間對齊之複合鍵＋強制穩定 retry 冪等鍵＋單調 `lease_epoch` 全轉換 Fencing＋嚴格 `PENDING` 結構化回應核驗＋全狀態（`reserved`＋`mega2_pending`）背景協調器**：任何 CL 建置/重試/webhook 僅於 `mega2` 回傳 `200` 且結構化確認 `outcome IN (pending_registered, already_pending) && current_status == PENDING && ci_generation == G` 方可提交 attempt（遇 `409 generation_aborted`/`already_terminal` 嚴禁提交）；全部持有者轉換受單調 `lease_epoch` 保護，杜絕過期持有者誤撤銷與跨 head 遲來 `PENDING` 復活。

**Out of scope:** 不實作 `ci_callback_outbox` 背景交付工作器（拆至 `INT-50`）；不實作 `cl-webhooks` 路由（由 `INT-30` 複用本卡 `create_or_retry_cl_attempt_mega2_first`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `0001_schema_v1.sql:34`、`tasks.rs:79,239,265` 與 `INT-09`/`INT-36` 要求端到端 `tasks.idempotency_namespace` 隔離、全轉換 `lease_epoch` fencing、嚴格 `PENDING` 結構化回應核驗與跨 head 撤銷屏障 | `orion2/crates/orion-db/migrations/0001_schema_v1.sql:34`、`orion2/crates/orion-db/src/tasks.rs:79,239,265`、`INT-09`、`INT-36` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [ ] 新增可選設定 `ORION_MEGA2_CALLBACK_BASE_URL`、`ORION_MEGA2_CALLBACK_TOKEN_FILE`（成對必填、禁明文 env；關閉時零呼叫）與可選 `ORION_MEGA2_CALLBACK_CA_FILE`；HTTP client 強制 `Policy::none()`、`no_proxy()` 與單次 5s 逾時。
- [ ] 凍結授權後複合操作鍵與 `tasks.idempotency_namespace` 端到端映射：`create_task` 用 intent `(env, 'create_task', '', Idempotency-Key)` → `tasks(env, 'create_task', Idempotency-Key)`；`webhook_cl` 用 intent `(env, 'webhook_cl', 'mega2-cl', event_id)` → `tasks(env, 'webhook_cl', 'mega2-cl-' || event_id)`；**`retry_task` 於啟用回呼且目標任務帶 `cl_link` 時強制要求呼叫端提供穩定 `Idempotency-Key` 標頭（缺漏回 `400 invalid_request`，嚴禁以可變 `attempt_count` 推導）** 對應 `(env, 'retry_task', task_id, Idempotency-Key)`（非 CL 或關閉回呼維持舊選填行為零回歸）。
- [ ] 操作執行全程持有 `CiIntentLease (lease_owner, lease_epoch)`：`committed` 直接回原結果零呼叫 `mega2`；`aborted` 直接重播持久終態錯誤（須換新鍵發起新嘗試）；**他人持有效租約（`InFlight`）固定回傳 `503 Service Unavailable`＋標頭 `Retry-After: 2`＋`ErrorEnvelope { error.code: "intent_in_flight" }`（明確區分於一般 `503 { error.code: "unavailable" }`）**；**僅當 `mega2 PUT(status="pending")` 回 `200` 且 JSON 結構化確認 `outcome IN ("pending_registered","already_pending") && current_status == "PENDING" && ci_generation == G` 時，方得以 `(owner, epoch)` 呼叫 `mark_ci_intent_mega2_pending` 並提交 `orion-db`**；任何 `409`（`generation_aborted`/`already_terminal`/`stale_commit`/`stale_generation`/`cl_not_open`）或非 `PENDING` 回應嚴禁提交新 attempt，須先查 DB（已存在轉 `committed`）否則以 `(owner, epoch)` 置 `'aborted'`（若非 `generation_aborted` 則同事務寫入 `'abort_tombstone'`）；`5xx`/逾時以 `(owner, epoch)` 釋租約回 `503 unavailable`；遇 `Err(StaleIntentLease)` 立即中止絕不發送補償，重查 intent 決定回應。
- [ ] 不確定提交安全處理：若 `commit_task_or_retry_from_intent(owner, epoch)` 報錯先以複合鍵重查——已 `'committed'` 回 `200`/`201`；確認未提交且永久錯誤則以 `(owner, epoch)` 呼叫 `abort_ci_intent_if_uncommitted` 置 `'aborted'` 並同事務排程 `'abort_tombstone'`；遇 `StaleIntentLease` 或 DB 不可達回 `503` 交協調器（零誤撤銷）。
- [ ] 啟動與週期背景協調器（每 5s tick）以 `claim_expired_ci_intents` 領取新 `(reconciler_owner, epoch + 1, lease_expires_at = now() + 15s)`，並**嚴格以持久化不變之 `intent.recovery_deadline_at`（首次預留 `created_at + 60s`，跨全部 15s 接管、反覆 `5xx` 與進程重啟累計永不重置）**控制收斂：(a) 若 `build_attempts(attempt_id)` 已存在，於 `(owner, epoch)` 下直接轉 `'committed'`；(b) **attempt 不存在時（同時覆蓋 `'reserved'` 與 `'mega2_pending'` 兩個崩潰點，含 `mark_ci_intent_mega2_pending` 成功後、DB 提交前崩潰且客戶端不重送）**：若 `now() >= intent.recovery_deadline_at`，直接以 `(owner, epoch)` 執行 `abort_ci_intent_if_uncommitted(..., enqueue_tombstone=true)` 立即收斂（不再重送 `PENDING`）；若 `now() < intent.recovery_deadline_at`，以單次 `5s`（`<< 15s` 租約）逾時重送冪等 `PUT(G, pending)` 核證 `mega2`——收到明確 `200 PENDING` 後（`'reserved'` 先 `mark` 再 `commit`，`'mega2_pending'` 直接 `commit`）依 `request_payload_json` 提交（遇永久 DB 錯誤則撤銷並排墓碑）；遇 `409`/非 `PENDING` 立即 `abort_ci_intent_if_uncommitted`（非 `generation_aborted` 排墓碑）；遇 `5xx`/逾時呼叫 `release_ci_intent_lease(owner, epoch)`；若持有者於處理期間停頓超過 `15s` 租約，其後續 DB 寫入一律因 `StaleIntentLease` 安全退出零變更，交由下個 tick（或重送）以 `epoch + 1` 重新領取。
- [ ] 新增權威唯讀重播端點 **`GET /v1/tasks/idempotency/{idempotency_key}`**（由既有 `deploy/nginx.conf:38` `location ^~ /v1/tasks/` 放行，強制 `task.read` scope、`X-Request-Id` 與 `validate_id(idempotency_key)`），呼叫 `INT-36` `lookup_create_task_idempotency(auth_env, key)` 並回傳凍結 JSON DTO：`200` `{ namespace: "orion.v1", version: 1, state: "committed"|"in_flight"|"aborted", task_id?, initial_attempt_id?, initial_status?, error_status?, error_code?, error_message?, source? }`（`committed` 固定回傳不可變 `attempt_number = 1` 之 `initial_attempt_id` 與 `initial_status: "accepted"`，與 `POST /v1/tasks` 原始建立重播 100% 一致；`in_flight` 涵蓋 `'reserved'` 與 `'mega2_pending'`）；不存在一律回傳標準 **`404 Not Found` `ErrorEnvelope { namespace: "orion.v1", version: 1, error: { code: "idempotency_key_not_found", message, request_id } }`**（對齊 `orion-contracts/src/error.rs:13`）。
- [ ] 整合測試 `mega2_first_intent_linearization` 覆蓋：**同環境 `create_task` 與 `webhook_cl` 使用碰撞字串 `mega2-cl-{event_id}` 均成功提交且重送各自回原結果**；**同鍵併發租約衝突精確回傳 `503`＋`Retry-After: 2`＋`ErrorEnvelope { error.code: "intent_in_flight" }`（區別於 `mega2`/DB 暫不可用之 `503 unavailable`）**；retry 丟回應以原鍵重送 vs 新鍵新 retry；`aborted` 順序/併發重送；**`GET /v1/tasks/idempotency/{key}` 覆蓋在途 (`reserved`/`mega2_pending`) `in_flight`、已提交且已 retry 後仍回不可變 `initial_attempt_id`、`aborted` 重播與不存在時回傳完整 `404 ErrorEnvelope { namespace: "orion.v1", version: 1, error: { code: "idempotency_key_not_found", message, request_id } }` 精確線格式**；**`reserved` 崩潰無重送恢復**與 **`mark_ci_intent_mega2_pending` 成功後、DB 提交前崩潰且客戶端不重送（覆蓋協調器重核證提交＋衝突/超預算撤銷排墓碑兩分支）**；**可控時鐘測試覆蓋 15s 租約到期交接（`epoch+1`）、反覆 `5xx` 跨多輪 tick 與跨重啟累計超過持久化 `recovery_deadline_at`（`> 60s`）確定收斂為 `'aborted'`＋`'abort_tombstone'`**；**barrier 測試固定舊持有者 (`epoch=1`) 逾時恢復後嘗試 `abort`/`mark`/`commit`/`release` 均遭 `StaleIntentLease` 攔截不破壞新持有者 (`epoch=2`)**；**跨 head 屏障測試 `A -> B -> PUT(G, A, aborted) -> A -> 遲來 PUT(G, A, pending)` 遭 `409 generation_aborted` 拒絕且協調器重送遇已存在墓碑絕不建立 Orion attempt**；COMMIT 回應遺失不誤補償，接入 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/server.md` 與 `orion2/docs/api/orion-v1.md` 記錄命名空間對齊複合鍵、單調 `lease_epoch` fencing、`503 intent_in_flight`＋`Retry-After: 2`、持久化 `recovery_deadline_at`（60s 跨重啟累計）、`GET /v1/tasks/idempotency/{idempotency_key}` 重播契約、嚴格 `PENDING` 回應核驗、retry 必填 `Idempotency-Key`、`reserved`/`mega2_pending` 完整恢復分支與跨 head 撤銷屏障。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test mega2_first_intent_linearization -- --ignored`（`passed >= 16, failed = 0`）。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-1`/`T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: `orion-server/Cargo.toml` 新增 HTTP client 依賴（刷新 `Cargo.lock`）；T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-36`

**Deliverables:** N/A

**Implementation write set:** `orion2/Cargo.toml`、`orion2/crates/orion-server/Cargo.toml`、`orion2/crates/orion-server/src/{config,mega2_callback,http,janitor,lib}.rs`、`orion2/crates/orion-server/tests/mega2_first_intent_linearization.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/server.md`、`orion2/docs/api/orion-v1.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** `orion2/Cargo.lock`

**Files likely touched:** 同上寫集（生產檔案 5 檔 + `Cargo.toml`/`Cargo.lock`，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/server.md` 與 `orion2/docs/api/orion-v1.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A（表結構由 `INT-36` forward-only 交付）`

**Security and privacy:** `多環境＋命名空間隔離＋`lease_epoch` fencing；禁 HTTP redirect/proxy；token 禁入 log/audit`

**Performance budget:** `Mega2-First 註冊逾時 5s；背景協調器 15s 租約＋60s 恢復預算`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-mega2-first-intent-linearization; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=INT-36; writeset=orion-server-mega2-first-intents-Cargo-ci-docs-plan; release=family child (REL-INT-01); split-from=N/A; exception=N/A`

---

### Task INT-50: `orion-server` 持久 `ci_callback_outbox` 終態與跨 Head `ABORTED` 屏障有序交付工作器

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `orion-server` 持久 `ci_callback_outbox` 背景交付工作器：消費 `INT-36` 寫入之 `'terminal'`（`passed`/`failed`/`cancelled`）與 `'abort_tombstone'`（跨 head `aborted` 屏障）持久列，按 `cl_link` 依 `ci_generation ASC` 有序以完整非空 DTO 交付至 `mega2 PUT /api/v1/cl/{link}/checks/ci`，保證 `'abort_tombstone'` 必成功落盤 `ci_aborted_generations`（絕不將 `stale_commit` 當結案），支援跨進程重啟與有界退避重試。

**Out of scope:** 不修改 Mega2-First `PENDING` 註冊與 `ci_attempt_intents`（`INT-12`）；不修改 `orion-db` schema（`INT-36`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 終態與跨 head `ABORTED` 屏障回呼須自 `ci_callback_outbox` 跨重啟有序交付，且 `'abort_tombstone'` 必須落盤 `ci_aborted_generations` 而絕不可因 `stale_commit` 提早丟棄 | `orion2/crates/orion-server/src/ws.rs:840-873`、`INT-09`、`INT-36`、`INT-12` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [ ] 背景交付工作器以有界併發（預設 8）領取到期 `ci_callback_outbox` 列（含 `'terminal'` 與 `'abort_tombstone'`），按 `cl_link` 依 `ci_generation ASC` 發送完整非空 DTO 至 `mega2 PUT /api/v1/cl/{link}/checks/ci`。
- [ ] `'terminal'` 列收到 `200`（`terminal_recorded`/`already_terminal`）或 `409`（`stale_commit`/`stale_generation`/`cl_not_open`/`not_registered`/`generation_aborted`）標為已結案不重試；**`'abort_tombstone'` 列送 `status = "aborted"` 僅於收到 `200`（`aborted_recorded`/`already_aborted`，確認屏障已落盤 `ci_aborted_generations`）、經驗證 JSON `code == "cl_not_found"` 之 `404`（CL 確已刪除）或 `409 already_terminal`（該代次已正常完成）時標為結案（絕不接受 `stale_commit`、`503 ci_checks_disabled` 或未帶 `code == "cl_not_found"` 之通用 `404` 丟棄屏障）**；遇 `5xx`（含 `503 ci_checks_disabled`）、通用 `404` 或網路逾時皆以指數退避（上限 30s）跨進程重啟續送。
- [ ] 所有日誌、錯誤訊息與 `audit_events` 嚴格脫敏零 Bearer token 洩露；無 `cl_link` 任務零出站呼叫。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/mega2_outbox_delivery.rs` 覆蓋正例終態交付、**`'abort_tombstone'` 於 CL 已切至新 head `B` 時仍成功落盤 `ci_aborted_generations`（`200 aborted_recorded`）且 CL 切回 `A` 後擋住遲來 `PENDING(G, A)`**、**跨倉關閉→投遞→重啟→遲來 `PENDING` 測試（`[ci_checks]` 暫關回 `503 ci_checks_disabled` 及通用 `404` 皆保留重試絕不丟棄屏障，重啟後屏障落盤並拒絕遲來 `PENDING`；經驗證 `404 cl_not_found` 始結案）**、`'terminal'` `409` 結案不重試、`5xx` 跨重啟續送、高代存在抑制舊代 `passed` 與 token 零洩露，接入 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/server.md` 記錄持久 outbox 終態與跨 head 屏障交付退避與排障指標。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test mega2_outbox_delivery -- --ignored`（`passed >= 8, failed = 0`）。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-12`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-server/src/{mega2_callback,ws,janitor,lib}.rs`、`orion2/crates/orion-server/tests/mega2_outbox_delivery.rs`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/operations/server.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/server.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `禁 HTTP redirect/proxy；日誌與審計零 token 洩露；跨 head 屏障必落盤不丟失`

**Performance budget:** `有界併發 8；指數退避上限 30s；單次逾時 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-01)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-durable-ci-outbox-worker; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=3/8; landing=2; prod-files=4; scope=M; deps=INT-12; writeset=orion-server-outbox-worker-ci-docs-plan; release=family child (REL-INT-01); split-from=INT-12; exception=N/A`

---

### Task INT-43: `REL-INT-01` 跨倉權威 CI 狀態與 B3 合併閘門家族發布驗證點

**Task type:** `release`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 作為 `REL-INT-01` 跨倉協議家族（`INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50`）的唯一 `G-08` 發布點：以明確具名非零通過計數命令與真實兩倉全量測試門驗證全部權威 CI 不變量（含 `tasks.idempotency_namespace` 碰撞提交隔離、單調 `lease_epoch` 全轉換 fencing、嚴格 `PENDING` 結構化回應核驗、穩定 retry 鍵、`reserved`/`mega2_pending` 崩潰無重送恢復、跨 head `A -> B -> 墓碑 -> A -> 遲來 PENDING` 屏障、`A -> B -> A` 高水位與 B3 開關相容）。

**Out of scope:** 不新增業務程式碼；不在本發布點啟用預設設定中的 `[ci_checks]`（維持預設 `enabled = false`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 跨 `mega2` 與 `orion2` 的命名空間對齊複合鍵＋單調 `lease_epoch` fencing＋跨 head `ci_aborted_generations` 屏障＋高水位防重放＋持久 outbox＋B3 合併閘門屬跨倉協議切換，依 `plan-template.md` `G-08` 須由 `Task type = release` 發布點以真實全量門與具名非零計數收口 | `orion2/docs/plan/plan-template.md:276-282,313,329` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `REL-INT-01` 全部 8 張子卡（`INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50`）均達 `Lifecycle=done`、`Acceptance=complete`。
- [ ] 確認 `mega2` `[ci_checks].enabled` 預設為 `false` 且 `orion2` `ORION_MEGA2_CALLBACK_BASE_URL` 預設未配置，`b3_allows_merge_without_ci_when_ci_checks_disabled` 與 `b3_rejects_missing_ci_and_switch_enabled` 通過。
- [ ] 驗證全部具名權威 CI 測試非零通過（含 `ci_status_write`、`ci_write_isolation_and_invalidation`、`ci_merge_box_and_precheck`、`b3_*`、`ci_generation_and_outbox`（含已過期未接管與新 `epoch` 接管全 4 項轉換測試）、`mega2_first_intent_linearization`（含 `A -> B -> 墓碑 -> A -> 遲來 PENDING` 跨倉 barrier、`lease_epoch` 過期持有者全轉換攔截、`tasks.idempotency_namespace` 同字串雙提交、墓碑已存在協調器拒建 attempt、`reserved` 崩潰無重送與 `mark_ci_intent_mega2_pending` 後提交前崩潰無重送）、`mega2_outbox_delivery`（含 `[ci_checks]` 暫關 `503 ci_checks_disabled`／通用 `404` 保留重試→重啟落盤→擋遲來 `PENDING`））。
- [ ] `mega2` 與 `orion2` 真實全量格式化、clippy、單元與基礎設施整合門均綠，發布證據已寫入「實施證據匯總」與 `plan-status.md`。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_check_result_metadata`（`passed >= 2, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_status_write`（`passed >= 17, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_write_isolation_and_invalidation`（`passed >= 5, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml ci_merge_box_and_precheck`（`passed >= 4, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml b3_`（覆蓋預設關閉、開關切換、入隊後推進 head/`A -> B -> A`、`PENDING`/`CANCELLED` 與 `Barrier` 並發，`passed >= 5, failed = 0`）。
- [ ] `mega2` 真全量門：`cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path ../mega2/Cargo.toml`（`passed >= 1, failed = 0`）。
- [ ] `orion2` 具名基礎設施整合門：`cargo test --manifest-path Cargo.toml -p orion-db --test ci_generation_and_outbox -- --ignored`（`passed >= 12, failed = 0`）、`cargo test --manifest-path Cargo.toml -p orion-server --test mega2_first_intent_linearization -- --ignored`（`passed >= 16, failed = 0`）與 `cargo test --manifest-path Cargo.toml -p orion-server --test mega2_outbox_delivery -- --ignored`（`passed >= 8, failed = 0`）。
- [ ] `orion2` 真全量門：`cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings && cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests && bash scripts/ci/run-integration.sh`（`passed >= 1, failed = 0`）。

**Full-suite trigger:** `T-5: `REL-INT-01` 家族發布點兩倉全量門`

**Dependencies:** `INT-50`

**Deliverables:** `REL-INT-01` 發布驗收記錄（寫入「實施證據匯總」與 `plan-status.md`）

**Implementation write set:** `orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 2 檔（生產檔案 0 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `同步 `plan-status.md` 與本計劃「實施證據匯總」`

**Rollback mode:** `forward-only`

**Migration and rollback:** ``forward-only`（含 `INT-29`/`INT-36` 加法遷移，失敗以維持預設關閉旗標＋前滾修復）`

**Security and privacy:** `Inherited；驗證兩端預設關閉與零憑證洩露`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `REL-INT-01`

**C/D coverage from:** `self`

**Granularity:** `type=release; axis=rel-int-01-ci-authority-family-release-gate; recovery=forward-only; complete=yes; self-contained=yes; AC=4/12; VER=8/12; landing=1; prod-files=0; scope=S; deps=INT-50; writeset=plan-plan-status-REL-INT-01-gate; release=REL-INT-01; split-from=N/A; exception=N/A`

---

### Task INT-10: `mega2` `[storage_events]` 受控私網白名單（opt-in）與 DNS Pinning 保留

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在不破壞預設 SSRF 防護與既有 `pin_client_for_url` DNS pinning 機制的前提下，為 `mega2` 的 `[storage_events]` 新增顯式 opt-in `allowed_private_cidrs`、`allow_loopback_http` 與可選 `extra_ca_cert_file`，使本機或隔離橋接內網 `mega2` 可安全以 HTTPS（或本機 loopback HTTP）將 `repo.push` 送往 `orion2`。

**Out of scope:** 不修改 review `WebhookService`（拆至 `INT-39`）；不改變未配置白名單時之公網 HTTPS 強制行為。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `storage_event_transport.rs` 已具備 `pin_client_for_url` 與 `pin_resolved_addresses`，但目前僅允許 `AddressClass::Public` 且無條件拒絕全部私網/loopback IP | `mega2/src/config/validate.rs:1051`、`mega2/src/jupiter/service/storage_event_transport.rs:217,420-455` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] 預設設定下（未配置 `allowed_private_cidrs`），原有拒絕 HTTP、loopback、RFC1918、Docker 內網與 metadata IP 的測試 100% 維持通過。
- [ ] 設定驗證拒絕 `0.0.0.0/0`、`::/0`、link-local（`169.254.0.0/16`/`fe80::/10`）與雲端 metadata IP（`169.254.169.254`/`fd00:ec2::254`）進入 `allowed_private_cidrs`。
- [ ] `pin_resolved_addresses` 驗證 DNS 解析所得全部 IP（IPv4/IPv6/IPv4-mapped）均屬 `Public` 或命中 `allowed_private_cidrs`，且保留 `pin_client_for_url`（`resolve` + `no_proxy()` + `Policy::none()` + TLS hostname 驗證）。
- [ ] 僅當全部解析 IP 屬 `127.0.0.0/8` 或 `::1/128` 且 `allow_loopback_http = true` 時方允許 `http://`；非 loopback 私網目標仍強制 `https://` 並支援可選 `extra_ca_cert_file`。
- [ ] 新增單元測試覆蓋白名單放行並 pin IP、白名單外私網/混合 DNS/rebinding/IPv6-mapped/`HTTP_PROXY`/非 loopback HTTP 拒絕。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `mega2/docs/refactoring/storage-events.md` 記錄私網 opt-in、DNS pinning 與測試 CA 邊界。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml validate_storage_events_target_url`（`passed >= 1, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml storage_event_transport`（`passed >= 5, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更 `mega2` config 與安全傳輸校驗`

**Dependencies:** `INT-43`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/config/{model,validate}.rs`、`mega2/src/jupiter/service/storage_event_transport.rs`、`mega2/docs/refactoring/storage-events.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `mega2/docs/refactoring/storage-events.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `預設 fail-closed；DNS IP pinning + `no_proxy()` + `Policy::none()` + 禁通配與 metadata CIDR`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-storage-events-private-allowlist; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=INT-43; writeset=mega2-config-storage_event-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-11: `orion-server` 新增 `mega2` Trunk `storage_events` 入站轉譯端點

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `orion-server` 新增預設關閉之 `POST /v1/integrations/mega2/storage-events` 端點，精確對齊 `mega2/src/jupiter/service/storage_event_transport.rs:257-324` 線格式（`hex:<even-hex>` 32..=256 bytes key、簽章輸入為標頭 `X-Mega2-Timestamp` 十進位 Unix 秒原始 ASCII 字節 + `.` + 原始 HTTP body 字節），將 `repo.push` 冪等轉譯為帶 `TaskSourceRef`（`cl_link = None`）之任務。

**Out of scope:** 不實作 Review `cl-webhooks` 端點（`INT-30`）；不接受未簽名或 webhook 自訂 `targets`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega2` `storage_event_transport.rs:257-324` 固定以 `hex:` key 簽署 `timestamp_ascii_bytes || b"." || raw_body_bytes` 並帶 `X-Mega2-Event-Id`/`X-Mega2-Timestamp`/`X-Mega2-Signature` | `mega2/src/jupiter/service/storage_event_transport.rs:257-324`、`mega2/src/jupiter/service/storage_event_emitter.rs:110-149` |
| `deploy/nginx.conf` 與 `scripts/deploy/check-proxy.py` 需同步放行新端點 | `orion2/deploy/nginx.conf`、`orion2/scripts/deploy/check-proxy.py:23-57` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] 未配置 `ORION_MEGA2_STORAGE_EVENT_SECRET_FILE`（合法 `hex:<64..512 hex>` 解碼 32..=256 bytes，禁明文 env）、`ORION_MEGA2_DEFAULT_ENVIRONMENT_ID` 與 `ORION_MEGA2_DEFAULT_TARGETS` 時，端點一律回 `404 not_found`。
- [ ] 嚴格驗證 body <= 65536 bytes、`X-Mega2-Timestamp`（±300s）、`X-Mega2-Event-Id`（等於 JSON `event_id`）及常數時間 `X-Mega2-Signature`（簽署 `X-Mega2-Timestamp` 原始 ASCII 字節 + `b"."` + 原始 HTTP body 字節）；失敗回 `400`/`401` 且零寫庫。
- [ ] 僅對 `event_type == "repo.push"` 以 `tasks.idempotency_namespace = 'storage_event'`、`idempotency_key = mega2-se-{event_id}` 冪等建置任務（`cl_link = None`，與同環境 `create_task` 命名空間完全隔離）並觸發派發；其他已驗簽事件回 `202` 忽略。
- [ ] 同步更新 `deploy/nginx.conf` 放行 `location = /v1/integrations/mega2/storage-events` 且 `scripts/deploy/check-proxy.py` 通過。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/mega2_storage_events_ingress.rs`（含與 `mega2::sign_body` 共享之固定 golden vector、篡改標頭/body、逾時重放與重複 `event_id` 冪等），接入 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 與 `orion2/docs/operations/server.md` 記錄 `POST /v1/integrations/mega2/storage-events` 契約與設定。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test mega2_storage_events_ingress -- --ignored`（`passed >= 4, failed = 0`）。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-10`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-server/src/{config,http,mega2_ingress,lib}.rs`、`orion2/crates/orion-server/tests/mega2_storage_events_ingress.rs`、`orion2/deploy/nginx.conf`、`orion2/scripts/deploy/check-proxy.py`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/api/orion-v1.md`、`orion2/docs/operations/server.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md`、`orion2/docs/operations/server.md`、`deploy/nginx.conf`、`check-proxy.py``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Constant-time HMAC 比對；body <= 65536 bytes；targets 僅來自受信任設定檔；`*_FILE` secret`

**Performance budget:** `單次 HMAC + 單次冪等事務，受 `pending cap = 100/env` 節流`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-mega2-storage-events-ingress; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=3; prod-files=5; scope=M; deps=INT-10; writeset=orion-server-storage-events-nginx-check-proxy-ci-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-24: `mega2` Review Push（`update_existing_cl`）與 `update_branch` 提交後 `ClUpdated` 自動派發

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 閉合 Review 模式所有變更 CL head 路徑之自動建置觸發：在 `code_edit/model.rs` `update_existing_cl` 以及 `mono_api_service/branch.rs` `update_branch` 兩條變更 head 分支完成 DB `txn.commit()` 後派發 `WebhookEvent::ClUpdated`（無 head 變更時零派發），並明定後置派發失敗之安全恢復路徑。

**Out of scope:** 不修改 `WebhookService` V2 簽章格式（拆至 `INT-38`）與私網 DNS pinning（拆至 `INT-39`）；不新增 `mega2` 延遲重送過期 webhook delivery 之管理 API（超 300s 恢復統一由 `INT-32` 手動觸發或 `orion2 POST /v1/tasks` 承接）；不修改 `orion2` 接收端（`INT-30`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `create_new_cl`（`code_edit/model.rs:352-354`）已派發 `ClCreated`，但 `update_existing_cl`（`code_edit/model.rs:270-291`）提交後漏派發 `ClUpdated` | `mega2/src/ceres/pack/monorepo.rs:1017-1028`、`mega2/src/ceres/code_edit/model.rs:256-292,352-388` |
| `update_branch`（`branch.rs:131-162,185-223`）兩條提交新 head 分支於失效舊 CI 後亦未派發 `ClUpdated` | `mega2/src/ceres/api_service/mono_api_service/branch.rs:57-59,131-162,185-223` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `code_edit/model.rs` `update_existing_cl` 於 `to_hash` 實際推進並完成 `txn.commit()` 後載入已提交 `mega_cl::Model` 並派發 `WebhookEvent::ClUpdated`（`(true, true)` 無變更重複推送零派發）。
- [ ] `mono_api_service/branch.rs` `update_branch` 於兩條變更 head 分支完成 `txn.commit()` 後（正常 rebase `185-207` 當 `to_hash != new_head`，以及無差集 rebase `131-147` 當 `to_hash != target_head`）載入已提交 `mega_cl::Model` 並派發 `WebhookEvent::ClUpdated`（`Already up-to-date` `57-59` 或 `to_hash` 未變更時零派發）。
- [ ] 派發屬後置 best-effort（絕不回滾已提交之 push 或 `update_branch`），3 次內建重試全敗時記錄 `mega_webhook_delivery` 審計紀錄與含 `cl_link`/`new_head`/`event_id` 告警；因舊 CI 已於 `INT-35` 同事務失效，CL 保持 fail-closed 拒併，恢復路徑明定為：(1) 透過 `megaui` 手動觸發（`INT-32` `POST /api/mega/cls/[n]/checks/trigger`）或 (2) 透過受權 `task.write` JWT 直接呼叫 `orion2 POST /v1/tasks` 綁定最新 `new_head`。
- [ ] 整合測試 1（`review_push_webhook_dispatch`）：驗證初次 push 觸發 1 次 `ClCreated`、推進 `to_hash` push 觸發 1 次 `ClUpdated`、無變更重複 push 觸發 0 次。
- [ ] 整合測試 2（`update_branch_webhook_dispatch_and_recovery`）：驗證 `update_branch`（正常 rebase 與無差集 head 變更）派發 1 次 `ClUpdated` 並可走通建置回寫至可合併、`Already up-to-date` 觸發 0 次，且派發失敗時已提交 head 保留、寫入失敗審計並維持拒併至手動觸發恢復完成。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml review_push_webhook_dispatch`（`passed >= 3, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml update_branch_webhook_dispatch_and_recovery`（`passed >= 4, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-11`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/ceres/code_edit/model.rs`、`mega2/src/ceres/api_service/mono_api_service/branch.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（完整 Review Webhook 規範隨 `INT-38`/`INT-39` 同步 `config-review.toml` 與 `storage-events.md`）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `派發失敗維持 fail-closed 拒併，絕不誤放行未建置新 head`

**Performance budget:** `後置非同步派發，不增加 DB 持鎖時間`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-02)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-review-cl-updated-event-dispatch; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=2; scope=M; deps=INT-11; writeset=mega2-code_edit-branch-ClUpdated-plan; release=family child (REL-INT-02); split-from=INT-10; exception=N/A`

---

### Task INT-38: `mega2` `WebhookService` 穩定 `event_id` 與 V2 時間戳覆蓋簽章（`X-Mega-Signature-V2`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 升級 `mega2` `WebhookService` 產出防重放且跨重試穩定的 V2 簽章線格式：於重試迴圈外單次生成 `event_id`（UUID）與十進位 Unix 秒 `timestamp`，並隨每筆投遞送出 `X-Mega-Event-Id`、`X-Mega-Timestamp` 與 `X-Mega-Signature-V2`（簽署標頭十進位 Unix 秒原始 ASCII 字節 + `.` + 原始 HTTP body 字節）。

**Out of scope:** 不修改私網 CIDR 白名單與 DNS pinning（拆至 `INT-39`）；不修改 `orion2` 接收端（`INT-30`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WebhookService::dispatch_inner` 與 `deliver` 目前無穩定 `event_id`、無 `X-Mega-Timestamp`，且僅對原始 body 簽章易受重放攻擊 | `mega2/src/jupiter/service/webhook_service.rs:38-45,140-165,244-287` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [ ] `WebhookService::dispatch_inner` 在 `for attempt in 1..=WEBHOOK_DELIVERY_MAX_ATTEMPTS` 重試迴圈之前單次產生穩定 `event_id`（UUID）、十進位 Unix 秒 `timestamp` 及覆蓋全投遞流程之 **`WEBHOOK_DELIVERY_TOTAL_DEADLINE = 60s`**（涵蓋 DNS 解析、連線、請求/回應讀取、排程延遲與全部 1..=3 次重試，嚴格小於 `INT-30` ±300s 視窗）。
- [ ] 單次嘗試以 `tokio::time::timeout_at(deadline, ...)`（上限 `min(10s, remaining_deadline)`）包裹；每次重試前核對 `now < deadline`（若總預算耗盡立即停止後續重試並記錄失敗於 `mega_webhook_delivery`，絕不發出逾時投遞）；未逾時之 1..=3 次重試保持完全相同之 `X-Mega-Event-Id`、`X-Mega-Timestamp`、原始 JSON body 字節與簽章。
- [ ] `WebhookService::deliver` 發送 `X-Mega-Event`、`X-Mega-Event-Id`、`X-Mega-Timestamp`（十進位 Unix 秒 ASCII 字串）、相容舊 `X-Mega-Signature` 及 **`X-Mega-Signature-V2: sha256=<hex(HMAC-SHA256(secret_utf8_bytes, header_timestamp_ascii_bytes || b"." || raw_body_bytes))>`**（零空白正規化、零重序列化）。
- [ ] 新增單元測試 `webhook_v2_signature`（含可控時鐘 `tokio::time::pause` 與慢 DNS／慢回應模擬）：驗證固定 V2 golden vector、單字節篡改拒絕、3 次重試保持同 `event_id`/`timestamp`/`X-Mega-Signature-V2`，以及總耗時達 60s deadline 時即刻停止投遞並寫入失敗紀錄（所有實際發出請求皆滿足 `sent_at - timestamp <= 60s`）。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `mega2/docs/refactoring/storage-events.md` 記錄 Review Webhook V2 標頭與規範簽章公式。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml webhook_v2_signature`（`passed >= 3, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-24`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/jupiter/service/webhook_service.rs`、`mega2/docs/refactoring/storage-events.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 1 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `mega2/docs/refactoring/storage-events.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `時間戳覆蓋簽章防重放；保留舊 `X-Mega-Signature` 相容既有外部消費方`

**Performance budget:** `單次序列化與單次 HMAC 複用於全部重試`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-02)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-webhook-service-v2-signature; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=1; prod-files=1; scope=M; deps=INT-24; writeset=mega2-webhook_service-V2-sig-docs-plan; release=family child (REL-INT-02); split-from=INT-24; exception=N/A`

---

### Task INT-39: `mega2` `WebhookService`/`webhook_router` 受控私網白名單與每投遞 DNS Pinning

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 為 `mega2` Review `WebhookService` 與 `webhook_router` 引入與 `INT-10` 同源的受控私網白名單（預設關閉）及每投遞 IP-pinned `reqwest::Client`（防止 DNS rebinding 與環境代理繞過），並支援本機聯調測試 CA。

**Out of scope:** 不修改 `[storage_events]`（`INT-10`）與 V2 簽章格式（`INT-38`）；不修改 `orion2`（`INT-30`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WebhookService::deliver` 目前未對實際連線 pin DNS 解析 IP，且缺乏對齊 `INT-10` 之私網白名單與測試 CA 支援 | `mega2/src/jupiter/service/webhook_service.rs:244-287`、`mega2/src/api/router/webhook_router.rs` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [ ] 預設設定下（未配置 `allowed_private_cidrs`），`webhook_router` 註冊與 `WebhookService::deliver` 100% 拒絕私網、loopback、metadata 與非 HTTPS URL。
- [ ] 設定驗證複用 `INT-10` 規則（禁 `0.0.0.0/0`、`::/0`、link-local、metadata；`allow_loopback_http` 嚴限 `127.0.0.0/8` 與 `::1/128`；非 loopback 私網強制 `https://` 並支援可選 `extra_ca_cert_file`）。
- [ ] 每次 `deliver` 核驗 DNS 解析所得全部 IP（IPv4/IPv6/IPv4-mapped）均屬 `Public` 或命中 `allowed_private_cidrs`，並建立專用 IP-pinned `reqwest::Client`（`resolve` + `no_proxy()` + `redirect(Policy::none())` + TLS hostname 驗證）。
- [ ] 新增單元測試 `webhook_private_pinning` 驗證白名單 HTTPS（測試 CA）放行並 pin IP，及白名單外私網/混合 DNS/rebinding/IPv6-mapped/`HTTP_PROXY`/非 loopback HTTP 全數拒絕。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `mega2/config/config-review.toml` 與 `mega2/docs/refactoring/storage-events.md` 記錄 Webhook 私網白名單與 DNS pinning 參數。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml webhook_private_pinning`（`passed >= 5, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml --lib` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-1: 變更 `mega2` config 與安全傳輸校驗`

**Dependencies:** `INT-38`

**Deliverables:** N/A

**Implementation write set:** `mega2/src/jupiter/service/webhook_service.rs`、`mega2/src/api/router/webhook_router.rs`、`mega2/src/config/{model,validate}.rs`、`mega2/config/config-review.toml`、`mega2/docs/refactoring/storage-events.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔 + 設定範例，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `mega2/config/config-review.toml` 與 `mega2/docs/refactoring/storage-events.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `預設 fail-closed；每投遞 DNS IP pinning + `no_proxy()` + `Policy::none()``

**Performance budget:** `每次投遞限時 10s，有界重試 3 次`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-02)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2-webhook-service-private-allowlist-pinning; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=3; prod-files=4; scope=M; deps=INT-38; writeset=mega2-webhook_service-router-config-pinning-plan; release=family child (REL-INT-02); split-from=INT-24; exception=N/A`

---

### Task INT-30: `orion-server` 新增 `mega2` Review `cl-webhooks`（V2 簽章）入站轉譯端點

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `orion-server` 新增預設關閉之 `POST /v1/integrations/mega2/cl-webhooks` 端點，精確對接 `INT-38` 凍結之 Review Webhook V2 契約（UTF-8 secret file `>= 32` bytes、簽署 `X-Mega-Timestamp` 原始 ASCII 字節 + `.` + 原始 HTTP body 字節），將 `cl.created`/`cl.updated` 冪等轉譯為帶 `cl_link` 之任務並複用 `INT-12` 同步 `PENDING` 註冊。

**Out of scope:** 不接受僅帶舊無時間戳 `X-Mega-Signature` 之請求；不修改 `storage-events` 端點（`INT-11`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| Review webhook 與 `storage_events` 使用不同 secret 編碼、標頭與 JSON payload，須分離契約與端點以防混用漏洞 | `mega2/src/jupiter/service/webhook_service.rs:38-68,245-287`、`INT-38` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] 未配置 `ORION_MEGA2_CL_WEBHOOK_SECRET_FILE`（UTF-8 `>= 32` bytes，禁明文 env）、`ORION_MEGA2_DEFAULT_ENVIRONMENT_ID` 與 `ORION_MEGA2_DEFAULT_TARGETS` 時，端點一律回 `404 not_found`。
- [ ] 嚴格驗證 body <= 65536 bytes、`X-Mega-Timestamp`（±300s 且等於 JSON `timestamp`）、`X-Mega-Event-Id`（等於 JSON `event_id`）、`X-Mega-Event`（等於 JSON `event`）與常數時間 `X-Mega-Signature-V2`（拒絕僅提供舊 `X-Mega-Signature` 或任何單字節篡改，回 `400`/`401` 不寫庫）。
- [ ] 僅接受 `cl.created` 與 `cl.updated`，以複合鍵 `(default_env, 'webhook_cl', 'mega2-cl', event_id)` 與 `tasks.idempotency_namespace = 'webhook_cl'`、`idempotency_key = mega2-cl-{event_id}` 透過 `INT-12` `create_or_retry_cl_attempt_mega2_first` 冪等建立帶 `cl_link` 任務（先向 `mega2` 註冊 `PENDING` 再提交 `orion-db`，與同環境 `create_task` 命名空間完全隔離零碰撞）；其他已驗簽事件回 `202` 忽略。
- [ ] 同步更新 `deploy/nginx.conf` 放行 `location = /v1/integrations/mega2/cl-webhooks` 且 `scripts/deploy/check-proxy.py` 通過。
- [ ] 新增 `#[ignore = "requires test infrastructure"]` 整合測試 `crates/orion-server/tests/mega2_cl_webhooks_ingress.rs`（含與 `INT-38` 共享之固定 golden vector、拒絕舊 V1 簽章、篡改標頭/body、逾時重放、重試同 `event_id` 冪等，以及同環境 `POST /v1/tasks` 與 `cl-webhooks` 使用碰撞字串 `mega2-cl-{event_id}` 均成功提交且零互相覆蓋），接入 `scripts/ci/run-integration.sh`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/api/orion-v1.md` 與 `orion2/docs/operations/server.md` 記錄 `POST /v1/integrations/mega2/cl-webhooks` 契約與設定。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-server --test mega2_cl_webhooks_ingress -- --ignored`（`passed >= 6, failed = 0`）。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。
- [ ] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [ ] `cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests` 退出碼 0（命中 `T-4`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 `scripts/ci/**``

**Dependencies:** `INT-39`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-server/src/{config,http,mega2_ingress,lib}.rs`、`orion2/crates/orion-server/tests/mega2_cl_webhooks_ingress.rs`、`orion2/deploy/nginx.conf`、`orion2/scripts/deploy/check-proxy.py`、`orion2/scripts/ci/{run-integration,collect-evidence,check-evidence}.sh`、`orion2/docs/api/orion-v1.md`、`orion2/docs/operations/server.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/api/orion-v1.md`、`orion2/docs/operations/server.md`、`deploy/nginx.conf`、`check-proxy.py``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `強制 V2 時間戳覆蓋簽章；拒絕無時間戳舊簽章；body <= 65536 bytes；`*_FILE` secret`

**Performance budget:** `單次 HMAC + 單次冪等事務`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `family child (REL-INT-02)`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-mega2-cl-webhooks-ingress; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=3; prod-files=5; scope=M; deps=INT-39; writeset=orion-server-cl-webhooks-nginx-check-proxy-ci-plan; release=family child (REL-INT-02); split-from=INT-11; exception=N/A`

---

### Task INT-44: `REL-INT-02` Review Webhook V2 派發與入站協議家族發布驗證點

**Task type:** `release`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 作為 `REL-INT-02` 跨倉協議家族（`INT-24`、`INT-38`、`INT-39`、`INT-30`）的唯一 `G-08` 發布點：以明確具名非零通過計數命令與真實兩倉全量門核對雙端 V2 golden vector、雙分支派發／失敗恢復、DNS pinning 與預設關閉安全。

**Out of scope:** 不新增業務程式碼；不啟用私網白名單預設值。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| Review Webhook V2 簽章格式（`mega2` `INT-38`）與入站驗簽（`orion2` `INT-30`）屬跨倉協議切換，依 `plan-template.md` `G-08` 須由 `Task type = release` 發布點以真實全量門與具名非零計數收口 | `orion2/docs/plan/plan-template.md:276-282,313,329` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `REL-INT-02` 全部 4 張子卡（`INT-24`、`INT-38`、`INT-39`、`INT-30`）均達 `Lifecycle=done`、`Acceptance=complete`。
- [ ] 確認 `mega2` `webhook_v2_signature` 與 `orion2` `mega2_cl_webhooks_ingress` 通過完全相同的固定 V2 golden vector，且 `review_push_webhook_dispatch`/`update_branch_webhook_dispatch_and_recovery`/`webhook_private_pinning` 均非零通過。
- [ ] 確認兩倉私網白名單與 `cl-webhooks` 入站預設維持關閉（零破壞現有部署）。
- [ ] `mega2` 與 `orion2` 真實全量門、`check-proxy.py` 與 `run-integration.sh` 全綠，發布證據已回填「實施證據匯總」與 `plan-status.md`。

**Verification:**

- [ ] `cargo test --manifest-path ../mega2/Cargo.toml review_push_webhook_dispatch`（`passed >= 3, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml update_branch_webhook_dispatch_and_recovery`（`passed >= 4, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml webhook_v2_signature`（`passed >= 3, failed = 0`）。
- [ ] `cargo test --manifest-path ../mega2/Cargo.toml webhook_private_pinning`（`passed >= 5, failed = 0`）。
- [ ] `mega2` 真全量門：`cargo fmt --manifest-path ../mega2/Cargo.toml --all --check && cargo clippy --manifest-path ../mega2/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path ../mega2/Cargo.toml`（`passed >= 1, failed = 0`）。
- [ ] `orion2` 具名入站與代理門：`cargo test --manifest-path Cargo.toml -p orion-server --test mega2_cl_webhooks_ingress -- --ignored`（`passed >= 6, failed = 0`）與 `python3 scripts/deploy/check-proxy.py`（退出碼 0）。
- [ ] `orion2` 真全量門：`cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings && cargo test --manifest-path Cargo.toml --workspace && cargo build --manifest-path Cargo.toml --workspace --tests && bash scripts/ci/run-integration.sh`（`passed >= 1, failed = 0`）。

**Full-suite trigger:** `T-5: `REL-INT-02` 家族發布點兩倉全量門`

**Dependencies:** `INT-30`

**Deliverables:** `REL-INT-02` 發布驗收記錄（寫入「實施證據匯總」與 `plan-status.md`）

**Implementation write set:** `orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 2 檔（生產檔案 0 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `同步 `plan-status.md` 與本計劃「實施證據匯總」`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：無 schema 遷移，失敗可按逆序 `INT-30 -> INT-39 -> INT-38 -> INT-24` 回滾`

**Security and privacy:** `Inherited；驗證兩端預設關閉與 V2 簽章拒絕舊 V1`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `REL-INT-02`

**C/D coverage from:** `self`

**Granularity:** `type=release; axis=rel-int-02-review-webhook-v2-family-release-gate; recovery=revert; complete=yes; self-contained=yes; AC=4/12; VER=7/12; landing=1; prod-files=0; scope=S; deps=INT-30; writeset=plan-plan-status-REL-INT-02-gate; release=REL-INT-02; split-from=N/A; exception=N/A`

---

### Task INT-13: 擴展 `staging-worker` 支援對齊 `WK-07` 之兩段 Libra 拉碼與進程組 `ESRCH` 停妥取消

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 擴展 `orion2/crates/orion-test-support/src/bin/staging-worker.rs` 作為三倉整合驗證器（區別於 `plan-20261120-worker-runner.md` 之正式 `orion-worker`）：收到帶 `TaskSourceRef` 的 `WsMessage::Task` 時，以與 `WK-07` 一致之兩段 `libra` 參數陣列拉取目標 `commit_sha`（含淺抓成功但舊 commit 不在淺歷史之完整 fetch 回退），於獨立進程組執行受控指令並在 `WsMessage::Cancel` 時確認全組 `ESRCH` 停妥後方清理目錄。

**Out of scope:** 不實作可選產物上傳 `--upload-artifact`（拆至 `INT-42`）；不交付容器化 `scorpiofs`/`buck2` 正式執行端（由 `plan-20261120-worker-runner.md` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `staging-worker` 目前僅發送合成測試輸出，不拉取程式碼也不處理 `Cancel` 幀 | `orion2/crates/orion-test-support/src/bin/staging-worker.rs` |
| `WK-07` 明定兩段拉取（淺抓→`rev-parse --verify` 失敗即完整 `fetch` 回退→`switch --detach` 驗 `HEAD == commit_sha`）與 `LIBRA_NO_HOOKS=1` | `orion2/docs/plan/plan-20261120-worker-runner.md:998-1007`、`../libra/src/command/init.rs:45`、`../libra/src/command/auth.rs:22,280` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] 保留既有合成模式（`staging-worker-smoke.sh` 不回歸），新增 `--mega2-base-url`（可選 `--mega2-token-file`）以 `Command::new(&libra_bin)` 參數陣列（零 shell、`LIBRA_NO_HOOKS=1`、私有隔離 `HOME`/`XDG_CONFIG_HOME`/`LIBRA_CONFIG_GLOBAL_DB`）執行 `libra init --vault false`、`libra remote add origin <trusted_url>` 與可選 stdin `libra auth login --with-token`。
- [ ] 實作與 `WK-07` 一致之兩段拉取：先試 `libra fetch origin <ref_name> --depth 1` 並驗 `libra rev-parse --verify <commit_sha>^{commit}`；凡缺 `ref_name`、淺抓失敗、或淺抓成功但目標舊 commit 不在淺歷史內，一律回退完整 `libra fetch origin` 重驗後 `libra switch --detach <commit_sha>` 並斷言 `HEAD == commit_sha`（缺失回 `Complete(success=false)` 附 `commit_not_found`）。
- [ ] 按 `targets` 逐項回報 `target_status`（`running` → `success`/`failed`）、逐段 `output` chunk 與 `complete`。
- [ ] 受控子行程於獨立進程組（`setpgid(0, 0)`）啟動；收到 `WsMessage::Cancel` 或 120s 逾時對 `-pgid` 送 `SIGTERM`（3s 後 `SIGKILL`），循環 `waitpid` 並驗證 `kill(-pgid, 0) == ESRCH` 確認全組停妥後方刪除暫存目錄（未停妥或清理失敗顯式報錯）。
- [ ] 新增測試覆蓋淺歷史外舊 commit 完整 fetch 回退、缺失 commit `commit_not_found`、缺 `ref_name`、帶後代子行程之 `Cancel` `ESRCH` 停妥、清理失敗上報與合成模式回歸。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/staging.md` 記錄 `--mega2-base-url`、兩段 Libra 拉碼與整合驗證器定位。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-test-support`（`passed >= 6, failed = 0`）。
- [ ] `cargo build --manifest-path Cargo.toml -p orion-test-support --bin staging-worker` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-44`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-test-support/src/bin/staging-worker.rs`、`orion2/crates/orion-test-support/src/fake_worker/mod.rs`、`orion2/crates/orion-test-support/Cargo.toml`、`orion2/crates/orion-test-support/tests/`、`orion2/docs/operations/staging.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/staging.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Libra URL 僅由可信 `--mega2-base-url` + 校驗後 `repo_path` 組合；強制 `LIBRA_NO_HOOKS=1`；私有暫存認證用畢即刪`

**Performance budget:** `單次拉碼與執行逾時 120s，完成即清理暫存目錄`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=staging-worker-mega2-libra-and-cancel; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=3; scope=M; deps=INT-44; writeset=orion-test-support-libra-cancel-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-42: 擴展 `staging-worker` 可選建置摘要產物上傳（`mega2` Artifacts API）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 為 `staging-worker` 新增預設關閉的可選旗標 `--upload-artifact`，於建置結束後透過 `mega2` `POST /api/v1/repos/{repo}/artifacts/batch` + `commit` 上傳最小建置摘要，供聯調驗證產物通道。

**Out of scope:** 不修改 Libra 拉碼與 `Cancel` 邏輯（`INT-13`）；不影響預設不啟用 `--upload-artifact` 之任何既有執行。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `staging-worker` 尚無可選上傳建置摘要至 `mega2` Artifacts API 之能力 | `orion2/crates/orion-test-support/src/bin/staging-worker.rs` |

**Acceptance criteria (3 atomic predicates + ER-06 doc gate):**

- [ ] 新增預設關閉之 `--upload-artifact` 旗標，啟用時透過 `mega2` `POST /api/v1/repos/{repo}/artifacts/batch` + `commit` 上傳最小建置摘要（關閉時零呼叫）。
- [ ] 上傳失敗或非 2xx 時輸出脫敏錯誤日誌（不含 token），不破壞核心任務完成狀態語義。
- [ ] 新增單元/mock 測試驗證 `--upload-artifact` 成功 batch+commit 與失敗錯誤上報。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 同步更新 `orion2/docs/operations/staging.md` 補充 `--upload-artifact` 參數說明。

**Verification:**

- [ ] `cargo test --manifest-path Cargo.toml -p orion-test-support artifact_upload`（`passed >= 2, failed = 0`）。
- [ ] `cargo build --manifest-path Cargo.toml -p orion-test-support --bin staging-worker` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --manifest-path Cargo.toml --all --check && cargo clippy --manifest-path Cargo.toml --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-13`

**Deliverables:** N/A

**Implementation write set:** `orion2/crates/orion-test-support/src/bin/staging-worker.rs`、`orion2/crates/orion-test-support/tests/`、`orion2/docs/operations/staging.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 1 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `更新 `orion2/docs/operations/staging.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；token 僅自檔案讀取且禁入日誌`

**Performance budget:** `單次摘要上傳逾時 10s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=staging-worker-optional-artifact-upload; recovery=revert; complete=yes; self-contained=yes; AC=3/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=INT-13; writeset=orion-test-support-artifact-docs-plan; release=independent; split-from=INT-13; exception=N/A`

---

### Task INT-14: `megaui` 新增 `@megaui/engine/services/orion2` 客戶端與 HS256 Service JWT 簽發器

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `megaui/packages/engine/src/services/orion2/` 建立精確對齊 `INT-05`/`INT-25`/`INT-40`/`INT-26`/`INT-12` `orion.v1` 契約的伺服器端 TypeScript 客戶端、Zod schema 與短效 HS256 Service JWT 簽發模組（支援 `kid`、`*_FILE` secret 載入、脫敏錯誤分類與 fail-closed），並於 `megaui/packages/engine/package.json` 顯式公開 `./services/orion2` 子路徑匯出供 BFF 與契約測試直接匯入。

**Out of scope:** 不建立 Next.js HTTP/SSE 路由或 UI（由 `INT-15`/`INT-31`/`INT-16`～`INT-20` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `megaui/packages/engine/src/services/` 僅有 `mega2/`，無 `orion2/`；`packages/engine/package.json:7-11` 目前僅匯出 `.`/`./testing`/`./seed`，根目錄 `megaui/package.json:15-16` 提供 `lint:deps` 與 `test` (`vitest run`) 入口 | `megaui/packages/engine/src/services/`、`megaui/packages/engine/package.json:7-11`、`megaui/package.json:15-16` |
| `megaui/env.example` 無任何 `ORION2_*` 變數 | `megaui/env.example:95-115` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [ ] 設定載入器讀取 `ORION2_BASE_URL`、`ORION2_ENVIRONMENT_ID`、`ORION2_JWT_ISSUER`、`ORION2_JWT_AUDIENCE`、`ORION2_JWT_CURRENT_KEY_ID`、`ORION2_JWT_HMAC_SECRET_FILE`（僅 `NODE_ENV=test` 允許 `ORION2_JWT_HMAC_SECRET`），缺漏或 secret < 32 bytes 一律 fail-closed，絕不回退 mock。
- [ ] HS256 Service JWT 簽發器使用 Node `node:crypto`，強制帶 `kid`、`exp - nbf = 60`（`<= 900s`）、唯一合法 `jti`、合法 actor `sub`（無 `:`）與單一精確 `scope`（`task.write`/`task.read`/`log.read`）。
- [ ] 以嚴格 Zod schema 實作 `createTask`、`getTask`、`listTasks`、`lookupTaskByIdempotencyKey`（對接 `INT-12` `GET /v1/tasks/idempotency/{idempotency_key}`，覆蓋 `200` `committed`/`in_flight`/`aborted` 與標準 `404 ErrorEnvelope { error.code: "idempotency_key_not_found" }` → 結構化 `not_found`，非標準 `404` fail-closed 報錯）、`retryTask`、`cancelTask`、`listTargets`、`listWorkers`、`openLogsStream`，自動注入合法 `X-Request-Id`（`createTask` 與 `retryTask` 均支援並透傳穩定 `Idempotency-Key`）。
- [ ] 錯誤轉換器完整解析標準 `ErrorEnvelope`（`namespace`/`version`/`error.{code,message,request_id}`，涵蓋 `400`/`401`/`404`/`409`/`503`）與 `Retry-After` 標頭，**將 `INT-12` 的 `503`＋`error.code == "intent_in_flight"` 精確分類為具 `retryAfterSec` 之 `OrionIntentInFlightError`（區別於一般 `503 { error.code: "unavailable" }` → `OrionUnavailableError`）**，絕不外洩 JWT、secret 路徑或內網憑證。
- [ ] **子路徑匯出與依賴邊界**：於 `megaui/packages/engine/package.json` `exports` 顯式新增 **`"./services/orion2": "./src/services/orion2/index.ts"`**（同時於 `src/index.ts` 重新匯出非 fixture API），更新 `packages/engine/src/exports.test.ts` 驗證 `require.resolve("@megaui/engine/services/orion2")` 可解析且瀏覽器套件 `@megaui/ui` 經 `pnpm --dir ../megaui lint:deps`（`.dependency-cruiser.cjs`）確認零引入 `services/orion2`。
- [ ] 新增 Vitest 契約測試 `packages/engine/src/services/orion2/client.contract.test.ts` 覆蓋 JWT 簽名/TTL/`kid`、DTO 校驗、未配置 fail-closed，以及精確線格式錯誤分類：**完整 `503 ErrorEnvelope { error.code: "intent_in_flight" }`＋`Retry-After: 2` 產出 `OrionIntentInFlightError` 且 `retryAfterSec === 2`**、**一般 `503 ErrorEnvelope { error.code: "unavailable" }` 歸類 `OrionUnavailableError`（絕非 `OrionIntentInFlightError`）**、**`lookupTaskByIdempotencyKey` 正確識別完整 `404 ErrorEnvelope { error.code: "idempotency_key_not_found" }` 為 `not_found` 且對非標準通用 `404` fail-closed 報錯**。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `megaui/env.example` 與 `megaui/docs/configuration.md` 記錄完整 `ORION2_*` 設定（無真實密鑰）。

**Verification:**

- [ ] `pnpm --dir ../megaui test packages/engine/src/services/orion2/client.contract.test.ts packages/engine/src/exports.test.ts` 退出碼 0（複用 `megaui/package.json:16` 根目錄 `vitest run` 入口，`passed >= 10, failed = 0`）。
- [ ] `pnpm --dir ../megaui lint:deps` 退出碼 0（`.dependency-cruiser.cjs` 依賴邊界守衛）。
- [ ] `pnpm --dir ../megaui turbo run build` 退出碼 0。
- [ ] 確認 `../megaui/env.example` 包含完整 `ORION2_*` 佔位鍵且不含真實密鑰。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `T-1: 新增 `@megaui/engine` `./services/orion2` 公開子路徑匯出`

**Dependencies:** `INT-42`

**Deliverables:** N/A

**Implementation write set:** `megaui/packages/engine/package.json`、`megaui/packages/engine/src/exports.test.ts`、`megaui/packages/engine/src/services/orion2/`、`megaui/packages/engine/src/index.ts`、`megaui/env.example`、`megaui/docs/configuration.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** `megaui/packages/engine/package.json`、`megaui/packages/engine/src/exports.test.ts`、`megaui/packages/engine/src/services/orion2/{config,jwt,types,client,index,client.contract.test}.ts`、`megaui/packages/engine/src/index.ts`、`megaui/env.example`、`megaui/docs/configuration.md`、`plan-status.md`、`plan-20261119-mega-integration.md`（生產檔案 7 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `megaui/env.example` 與 `megaui/docs/configuration.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `僅限 server-only 執行；JWT 禁止寫入 log 或回傳前端`

**Performance budget:** `單次請求逾時 10s，有界重試僅限冪等 GET`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-engine-orion2-client-jwt; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=4/8; landing=2; prod-files=7; scope=M; deps=INT-42; writeset=megaui-engine-orion2-exports-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-15: `megaui` BFF 新增 `orion2` 唯讀查詢路由（任務、目標與 Worker）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `megaui/apps/web/lib/adapter/` 註冊 `orion2` 唯讀查詢 BFF 處理器（`GET /api/mega/orion/tasks`、`/tasks/[taskId]`、`/attempts/[attemptId]/targets`、`/workers`），強制驗證登入 session、脫敏回應並在 `orion2` 未配置/不可達時回 `503` fail-closed。

**Out of scope:** 不實作 `POST` 寫入/控制路由與 CSRF 守衛（拆至 `INT-31`）；不包含 SSE 串流（`INT-16`）與 CL `checks` 切換（`INT-17`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/lib/adapter/handlers/` 無任何 Orion/Build 處理器；web package 實名為 `@megaui/web` | `megaui/apps/web/lib/adapter/handlers/`、`megaui/apps/web/package.json:2` |

**Acceptance criteria (5 atomic predicates):**

- [ ] 新增唯讀 BFF 路由：`GET /api/mega/orion/tasks`、`/tasks/[taskId]`、`/attempts/[attemptId]/targets`、`/workers`。
- [ ] 全部路由經 `resolveWebActor` 驗證登入 session（未登入回 `401`），伺服器端即時簽發最小 `task.read` scope 短效 JWT，不信任前端提交之 `actor`/`environment_id`/`Authorization`。
- [ ] `orion2` 未配置或不可達時回傳 `503` 結構化錯誤，絕不回退 mock 資料，且回應標頭與內容絕不洩露 `orion2` 內網 URL、`Bearer ` 或 JWT。
- [ ] 確認 `apps/web/next.config.ts` 維持無直通 `rewrites()` 繞過 BFF。
- [ ] 新增契約測試 `apps/web/tests/contract/mega-orion-read.spec.ts` 覆蓋 `401` 拒絕、正例代理、`503` fail-closed 與零憑證洩露。

**Verification:**

- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/mega-orion-read.spec.ts` 退出碼 0（`passed >= 4, failed = 0`）。
- [ ] `pnpm --dir ../megaui --filter @megaui/web build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-14`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/lib/adapter/orion2/index.ts`、`megaui/apps/web/lib/adapter/handlers/orion.ts`、`megaui/apps/web/lib/adapter/router.ts`、`megaui/apps/web/tests/contract/mega-orion-read.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A：內部 BFF 路由由契約測試覆蓋`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `嚴守 `PT-09`/`P-04`：瀏覽器不接觸 Service JWT`

**Performance budget:** `列表透傳 `limit` 上限 100`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-bff-orion-read-routes; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=INT-14; writeset=megaui-web-adapter-read-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-31: `megaui` BFF 新增 `orion2` 寫入控制路由與共用同源 CSRF 防護

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作共用 Cookie 寫入同源 CSRF 守衛 `requireSameOriginCsrf(request)`，並註冊 `orion2` 寫入控制 BFF 路由（`POST /api/mega/orion/tasks`、`/tasks/[taskId]/retry`、`/tasks/[taskId]/cancel`），強制驗證登入 session、同源 `Origin`、寫入 RBAC 與結構化審計。

**Out of scope:** 不包含 SSE 串流（`INT-16`）與 CL 觸發路由（`INT-32`，將複用本卡 `requireSameOriginCsrf`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 現行通用 `apps/web/app/api/mega/[...segments]/route.ts:30-81` 僅檢查 `resolveWebActor` session，未執行 `Origin`/`Sec-Fetch-Site` CSRF 驗證 | `megaui/apps/web/app/api/mega/[...segments]/route.ts:30-81` |

**Acceptance criteria (5 atomic predicates):**

- [ ] 新增共用 `requireSameOriginCsrf(request)` 守衛：要求非空且精確匹配允許網站來源的 `Origin` 頭；缺失 `Origin`、跨站 `Origin` 或 `Sec-Fetch-Site: cross-site` 一律 fail-closed 回 `403 CSRF_ORIGIN_REJECTED`。
- [ ] 註冊 `POST /api/mega/orion/tasks`、`/tasks/[taskId]/retry`、`/tasks/[taskId]/cancel`，強制依序通過 `requireSameOriginCsrf`、`resolveWebActor`（`401`）與寫入 RBAC（`403`）；其中 `POST /api/mega/orion/tasks` 與 `POST /api/mega/orion/tasks/[taskId]/retry` **強制要求瀏覽器提供合法穩定 `Idempotency-Key` 標頭（嚴禁由 BFF 缺鍵自行生成；缺漏或非法一律 fail-closed 回 `400 IDEMPOTENCY_KEY_REQUIRED` 零上游呼叫）**，原樣透傳至 `orion2` 並寫入結構化審計以對接 `INT-12` 原鍵重播契約。
- [ ] `actor` 僅自伺服器端 `WebActor` 衍生為合法 `orion2` `sub`（無 `:`），以最小 `task.write` scope 簽發 60s JWT 並記錄結構化審計。
- [ ] `orion2` 未配置/不可達時回 `503` 且絕不洩露 JWT 或內網 URL。
- [ ] 新增契約測試 `apps/web/tests/contract/mega-orion-write-csrf.spec.ts` 覆蓋同源正例與 `Idempotency-Key` 原樣透傳、缺/非法 `Idempotency-Key` `400 IDEMPOTENCY_KEY_REQUIRED`（零呼叫上游）、缺/跨站 `Origin` 與 `Sec-Fetch-Site: cross-site` `403`、`401`、無 RBAC `403` 及 `503`。

**Verification:**

- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/mega-orion-write-csrf.spec.ts` 退出碼 0（`passed >= 8, failed = 0`）。
- [ ] `pnpm --dir ../megaui --filter @megaui/web build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-15`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/lib/adapter/orion2/csrf.ts`、`megaui/apps/web/lib/adapter/handlers/orion.ts`、`megaui/apps/web/lib/adapter/router.ts`、`megaui/apps/web/tests/contract/mega-orion-write-csrf.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A：安全規則由契約測試覆蓋`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `所有 Cookie 認證 Orion 寫入路由強制同源 `Origin` CSRF 防護 + RBAC + 審計`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-bff-orion-write-routes-and-csrf; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=INT-15; writeset=megaui-web-adapter-write-csrf-plan; release=independent; split-from=INT-15; exception=N/A`

---

### Task INT-16: `megaui` BFF SSE 日誌串流代理與權威 Session 限時複查有界斷流

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts` 實作專用 SSE 串流代理，透傳 `Last-Event-ID`/`after`、拒絕跨站來源，並以具嚴格單次查詢逾時（`ORION2_SSE_RECHECK_TIMEOUT_MS`，預設 `2_000ms`）與異常 fail-closed 之權威 `resolveWebActor`（`disableCookieCache: true` 直查 PG）定時複查（預設 `15_000ms`），確保撤權、DB 錯誤或逾時皆於 `<= 18s` 內中止上下游串流。

**Out of scope:** 不實作前端日誌元件（由 `INT-18`/`INT-19` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/[...segments]/route.ts` 無 Orion SSE 代理；`enterprise-session.ts:112-121,188-218` 之 `resolveWebActor` 使用 `disableCookieCache: true` 直查權威 PG session | `megaui/apps/web/app/api/mega/[...segments]/route.ts`、`megaui/apps/web/lib/enterprise-session.ts:112-121,188-218` |

**Acceptance criteria (6 atomic predicates):**

- [ ] 建連前驗證 `resolveWebActor`（`401`）、讀取 RBAC（`403`）及跨站來源拒絕（不符允許來源之 `Origin` 或 `Sec-Fetch-Site: cross-site` 一律回 `403`）。
- [ ] 透傳 `Last-Event-ID`/`after` 至 `orion2`，回應 `text/event-stream`、`Cache-Control: no-cache, no-transform`、`X-Accel-Buffering: no`，流式轉發事件且絕不洩露上游 URL 或 JWT。
- [ ] 下游 `request.signal` 中斷時立即觸發上游 `AbortController.abort()` 並清理全部計時器。
- [ ] 串流期間每 `ORION2_SSE_RECHECK_INTERVAL_MS`（預設 `15_000ms`）以單次查詢逾時 `ORION2_SSE_RECHECK_TIMEOUT_MS`（預設 `2_000ms`）包裹權威 `resolveWebActor`（`disableCookieCache: true` 直查 PG）與 RBAC；凡撤權、DB 錯誤或查詢逾時一律 fail-closed 中止上下游串流（總上界 `<= interval + timeout + 1s`，預設 `<= 18s`）。
- [ ] 達有界單次串流上限（預設 `600s`）或上游提前結束時發送 `retry:` 並正常關閉串流，引導瀏覽器帶 `Last-Event-ID` 換新 60s JWT 無縫續傳。
- [ ] 新增契約測試 `apps/web/tests/contract/orion-sse.spec.ts` 覆蓋續傳、跨站 `403`、下游斷線清理、撤權斷流、PG 查詢逾時/異常 fail-closed 斷流與平滑重連。

**Verification:**

- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/orion-sse.spec.ts` 退出碼 0（`passed >= 6, failed = 0`）。
- [ ] `pnpm --dir ../megaui --filter @megaui/web build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-31`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts`、`megaui/apps/web/lib/adapter/orion2/sse.ts`、`megaui/apps/web/tests/contract/orion-sse.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Origin/Sec-Fetch-Site 校驗 + 權威直查 DB session 限時複查（逾時/異常 fail-closed）`

**Performance budget:** `零整檔快取，純流式 `ReadableStream` 轉發`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-bff-sse-log-proxy; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=INT-31; writeset=megaui-web-sse-route-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-17: `megaui` CL Checks 讀取 BFF 切換至 `orion2` 並移除舊本機 `checksView` 殘留

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 將 `GET /api/mega/cls/[n]/checks` 從讀取本機 `mega_content.body_json.checksView` 切換為依 `mega_cls.link` 查詢 `orion2`（任務列表 + 最新 attempt 的 target statuses），並徹底移除無寫入者之本機 `checksView` 讀寫殘留。

**Out of scope:** 不新增 `POST /api/mega/cls/[n]/checks/trigger`（拆至 `INT-32`）；不修改前端視覺細節（`INT-18`）；不移除 `mega_cls` 表本身。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `GET /api/mega/cls/[n]/checks` 呼叫本機 `cls.getCLChecks(number)`，永遠回空 | `megaui/apps/web/lib/adapter/handlers/cls.ts:63-65`、`megaui/packages/engine/src/services/cls/checks.ts:129-210` |
| `mega_cls.link` 已存在並用於查詢 `mega2` commits | `megaui/packages/database/src/schema/mega/mega-cls.ts:44`、`megaui/apps/web/lib/adapter/handlers/cls.ts:40-53` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [ ] `GET /api/mega/cls/[n]/checks` 解析 `mega_cls.link` 後查詢 `orion2` `GET /v1/tasks?cl_link=<link>` 與最新 attempt 的 `targets`，映射為 `taskId`/`attemptId`/`status`/`targets` DTO（無 `link` 回明確空態，`orion2` 不可達回 `503`）。
- [ ] 移除 `packages/engine/src/services/cls/checks.ts` 中依賴 `checksView` 的 `getCLChecks`/`upsertCLCheckRun`/`deleteCLCheckRun` 函式並清理 `envelope.ts`/`index.ts` 導出。
- [ ] 更新 `apps/web/tests/contract/mega-content.spec.ts` 與 `packages/engine/src/services/cls/` 測試，證明零依賴 `checksView` 並覆蓋正負向查詢案例。
- [ ] 大小寫不敏感零命中守衛確認 `packages/engine/src` 與 `apps/web/lib` 零殘留 `checksView`/`upsertCLCheckRun`/`deleteCLCheckRun`。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `megaui/packages/engine/README.md` 反映 `checksView` 移除。

**Verification:**

- [ ] 零命中守衛（`megaui`）：
  ```bash
  if rg -ni "checksView|upsertCLCheckRun|deleteCLCheckRun" ../megaui/packages/engine/src ../megaui/apps/web/lib; then
    echo "FAIL: legacy local checksView remnant found"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
    echo "OK: zero hits"
  fi
  ```
- [ ] `pnpm --dir ../megaui test packages/engine/src/services/cls` 退出碼 0（`passed >= 1, failed = 0`）。
- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/mega-content.spec.ts` 退出碼 0（`passed >= 1, failed = 0`）。
- [ ] `pnpm --dir ../megaui turbo run build` 退出碼 0（命中 `T-3`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `T-3: 移除舊 `@megaui/engine` `checksView` 導出`

**Dependencies:** `INT-16`

**Deliverables:** N/A

**Implementation write set:** `megaui/packages/engine/src/services/cls/`、`megaui/packages/engine/src/index.ts`、`megaui/packages/engine/README.md`、`megaui/apps/web/lib/adapter/handlers/cls.ts`、`megaui/apps/web/tests/contract/mega-content.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `megaui/packages/engine/README.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：不破壞既有 DB 表結構`

**Security and privacy:** `Inherited`

**Performance budget:** `單次 CL checks 查詢最多 2 次有界 `orion2` API 呼叫`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-cl-checks-read-switch-and-cleanup; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=4/8; landing=3; prod-files=5; scope=M; deps=INT-16; writeset=megaui-engine-cls-web-cls-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-32: `megaui` BFF 新增 `POST /api/mega/cls/[n]/checks/trigger`（含 CSRF 與 `mega2` Commit 解析）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 新增 `POST /api/mega/cls/[n]/checks/trigger` BFF 路由：強制通過 `INT-31` 之 `requireSameOriginCsrf`、寫入 RBAC 與必填穩定 `Idempotency-Key`，先呼叫 `INT-12` 權威重播端點 `GET /v1/tasks/idempotency/{Idempotency-Key}`（同時覆蓋已提交 task 與在途 `reserved`/`mega2_pending` intent 及 `aborted` 終態），確保縱使首次請求仍在途或已提交＋已 retry 且強推／rebase 已移除原 commit `A` 甚至清空 `mega2` CL commit 集合，同鍵重送仍絕不誤回 `400 INVALID_CL_COMMIT` 並回傳不可變原始建立結果（`attempt_number = 1`）；全新操作則必經 `mega2` 核驗 `commit_sha` 屬當前 CL 集合後方提交。

**Out of scope:** 不修改前端 UI（`INT-18`）；不信任瀏覽器提交的 `cl_link`、`repo_path` 或未經重播／`mega2` 核驗之偽造 `commit_sha`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| CL 頁面尚無伺服器端觸發 `orion2` 建置並綁定 `cl_link` 的 BFF 路由；且 `mega2` `cl_storage.rs:517,600` 與 `branch.rs:139` 在強推／rebase 更新 CL 時會刪除重建甚至清空 `(from_hash, to_hash]` commit 集合 | `megaui/apps/web/lib/adapter/handlers/cls.ts:40-65`、`mega2/src/jupiter/storage/cl_storage.rs:517,600`、`mega2/src/ceres/api_service/mono_api_service/branch.rs:139` |

**Acceptance criteria (4 atomic predicates):**

- [ ] 新增 `POST /api/mega/cls/[n]/checks/trigger`，強制先驗證 `requireSameOriginCsrf(request)`（`403`）、`resolveWebActor`（`401`）、寫入 RBAC（`403`）、**客戶端必填穩定 `Idempotency-Key` 標頭（嚴禁 BFF 缺鍵自生成；缺漏或非法回 `400 IDEMPOTENCY_KEY_REQUIRED` 零上游呼叫）**及必填 `commit_sha`（40/64 小寫 hex）。
- [ ] **兩階段權威重播（含 Step B 失敗前二次權威重查消除競態）＋統一無歧義回應 DTO**：伺服器端先自本機 DB 解析權威 `mega_cls.link`，(a) **Step A 權威重播查詢**：經 `INT-14` `lookupTaskByIdempotencyKey` 呼叫 `INT-12` `GET /v1/tasks/idempotency/{Idempotency-Key}`（涵蓋已提交 `tasks`＋在途 `reserved`/`mega2_pending` intent＋`aborted`）：若回 `200` 先驗 `resp.source.cl_link == server_cl_link && resp.source.commit_sha == req.commit_sha`（不符回 `409 IDEMPOTENCY_CONFLICT`）；匹配時——`state == "committed"` 直接回傳統一冪等回應 DTO **`200 OK { taskId, attemptId: initial_attempt_id, status: "accepted" }`**（鎖定不可變 `attempt_number = 1`，不輸出易誤導之 `replayed` 布林，與 `orion2 POST /v1/tasks` 冪等回應語義 100% 一致）；**`state == "in_flight"` 回 `503 TRIGGER_IN_FLIGHT_RETRYABLE`（附 `Retry-After: 2`，嚴禁跌落 Step B 回 `400 INVALID_CL_COMMIT`）**；`state == "aborted"` 原樣重播持久錯誤 `(error_status, error_code, error_message)`；(b) **Step B 全新操作核驗與二次重查屏障**：**僅當 `INT-14` 客戶端精確解析標準 `404 ErrorEnvelope { namespace: "orion.v1", version: 1, error: { code: "idempotency_key_not_found", message, request_id } }` 判定為 `not_found` 時**，向 `mega2` 查詢該 CL 當前 commit 集合：若 `req.commit_sha` 確屬其中，以伺服器端鎖定 `repo_path`/`cl_link` 與 `req.commit_sha` 透傳 `Idempotency-Key` 提交至 `orion2 POST /v1/tasks`——上游回 `200` 時回傳相同形狀 **`200 OK { taskId, attemptId, status: "accepted" }`**；**若上游 `POST /v1/tasks` 回傳 `INT-12` 凍結之 `503`＋`ErrorEnvelope { error.code: "intent_in_flight" }`＋`Retry-After: 2`（由真實 `INT-14` 分類器解析為 `OrionIntentInFlightError`），BFF 明確轉換並回傳 `503 TRIGGER_IN_FLIGHT_RETRYABLE`（透傳 `Retry-After: 2`），由客戶端保留原鍵重送收斂至同一不可變 `200` DTO；其他一般 `503 unavailable`（如 `orion2`/`mega2` 不可達）則明確回傳 `503 UPSTREAM_UNAVAILABLE` 以資區分**；**若 `req.commit_sha` 不在當前集合（或空集合），回傳 `400 INVALID_CL_COMMIT` 前必再執行一次 `GET /v1/tasks/idempotency/{Idempotency-Key}` 二次權威重查**——若此時命中 `200`（`committed`/`in_flight`/`aborted`）即完全按 Step A 規則處理（依 `reserve < PUT(pending) < force-push < Step B miss < 二次重查` happens-before 消除查詢後預留再強推時間窗），僅二次重查仍經 `INT-14` 解析為標準 `404 idempotency_key_not_found` 方回 `400 INVALID_CL_COMMIT` 零呼叫 `POST /v1/tasks`。
- [ ] 記錄結構化審計（含 `Idempotency-Key`、`commit_sha` 與實際執行路徑 `path: "lookup_replay" | "post_submit" | "recheck_replay"`）；`orion2`/`mega2` 不可達回明確 `503 UPSTREAM_UNAVAILABLE`。
- [ ] 新增契約測試 `apps/web/tests/contract/mega-cl-checks-trigger.spec.ts`（**透過真實 `INT-14` `@megaui/engine/services/orion2` 客戶端與錯誤分類器對接原始 HTTP `ErrorEnvelope` 回應，僅替換 HTTP transport**）覆蓋：**首次全新觸發經真實 `INT-14` 客戶端解析標準 `404 ErrorEnvelope { error.code: "idempotency_key_not_found" }` 進入 Step B 並原樣透傳 `Idempotency-Key`**、確定性交錯屏障測試（重送 Step A 收到標準 `404 ErrorEnvelope` → 首次請求預留 intent 或提交 → 強推移除 `A` → 重送 Step B 查 `mega2` 未命中後經二次權威重查見 `in_flight`/`committed` 回 `503`/`200` 絕不誤回 `400 INVALID_CL_COMMIT`）、**併發雙 `404` 雙情境交錯測試：(1) 固定第二個 `POST /v1/tasks` 於第一個 intent 仍持有效租約時抵達上游（收到原始 `503 ErrorEnvelope { error.code: "intent_in_flight" }`＋`Retry-After: 2`）→ 經真實 `INT-14` 分類器轉 `OrionIntentInFlightError(retryAfterSec=2)` 再由 BFF 輸出 `503 TRIGGER_IN_FLIGHT_RETRYABLE`（`Retry-After: 2`），原鍵重送收斂回同一 `200 { taskId, attemptId, status: "accepted" }`；(2) 首位已提交後抵達 → 兩者皆回一致 `200` DTO 且審計記錄 `path`；(3) 原始 `503 ErrorEnvelope { error.code: "unavailable" }` 明確映射為 `503 UPSTREAM_UNAVAILABLE`**、首次回應遺失且任務已 retry（`attempt_number = 2`）後原鍵重送仍回不可變 `initial_attempt_id`（`attempt_number = 1`）、強推/rebase 移除 `A` 及清空 CL commit 集合已提交重播、`aborted` 重播、同鍵異 `commit_sha`/`cl_link` 回 `409 IDEMPOTENCY_CONFLICT`、新鍵偽造/空集合二次重查仍 `404` 回 `400 INVALID_CL_COMMIT`、缺鍵 `400 IDEMPOTENCY_KEY_REQUIRED`、CSRF `403` 與無權限 `403`。

**Verification:**

- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/mega-cl-checks-trigger.spec.ts` 退出碼 0（`passed >= 16, failed = 0`）。
- [ ] `pnpm --dir ../megaui --filter @megaui/web build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-17`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/lib/adapter/handlers/cls.ts`、`megaui/apps/web/lib/adapter/router.ts`、`megaui/apps/web/tests/contract/mega-cl-checks-trigger.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `複用 `requireSameOriginCsrf` + 伺服器端解析 `cl_link`/`commit_sha` 防偽造`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-cl-checks-trigger-bff; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=INT-17; writeset=megaui-web-cls-trigger-plan; release=independent; split-from=INT-17; exception=N/A`

---

### Task INT-18: `megaui` CL Checks 前端分頁接入真實目標狀態、SSE 日誌與操作

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 升級 `megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx`，接通真實 `orion2` targets 表格、透過 BFF SSE 串流的即時/歷史日誌檢視元件（支援 `after` 續傳與有界緩衝），以及手動觸發、失敗重試與執行中取消按鈕。

**Out of scope:** 不新增獨立 Builds 頂層頁（由 `INT-19` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `checks/page.tsx` 僅顯示摘要與空表，未接日誌串流、重試與取消按鈕 | `megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx:1-172` |
| `packages/i18n/src/locales/{en,zh-CN}.ts` 已存在多數 checks 文案鍵 | `megaui/packages/i18n/src/locales/en.ts:1821-1858` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] CL `checks` 分頁呈現 `orion2` 任務與 attempt 摘要、每個 target 的 `target_path`/`action`/`status` 及多任務/attempt 切換。
- [ ] 新增共用純文字轉義 SSE 日誌檢視元件（`orion-log-viewer.tsx`，禁 `dangerouslySetInnerHTML`，連線 `GET /api/mega/orion/attempts/[attemptId]/logs`），支援有界渲染、斷線帶 `after` 重連、`log.complete` 終止與 `unavailable` 提示。
- [ ] 提供「觸發建置」、「重試（僅 `failed`）」與「取消（僅 `accepted`/`running`）」按鈕；每次邏輯操作開始時由瀏覽器生成並持久綁定穩定 `{ idempotencyKey: crypto.randomUUID(), commitSha }`（觸發鎖定當下顯示之 `commit_sha`，重試鎖定 `taskId`），網路中斷或回應遺失重送沿用完全相同的 `Idempotency-Key` 與請求體（縱使期間 CL head 由 `A -> B` 變更亦送出原 `commit_sha = A` 以收斂至原結果，僅收到終態回應或使用者顯式切換為新操作時重置），操作後刷新快取並呈現錯誤回饋。
- [ ] `en` 與 `zh-CN` i18n 文案鍵補齊且瀏覽器端零引入 `ORION2_*` 環境變數或 JWT 邏輯。
- [ ] 更新 `workspace-cl-files.spec.ts` 與元件單元測試 `apps/web/tests/unit/orion-log-viewer.test.tsx` 覆蓋純文字轉義/有界日誌、真實表格、SSE 串流、觸發/重試/取消互動，以及**模擬觸發回應遺失（涵蓋在途 `503 TRIGGER_IN_FLIGHT_RETRYABLE` 重試與已提交＋已 retry 情境）且期間強推／rebase 移除 `A`（甚至清空 CL commit 集合）後，瀏覽器沿用完全相同 `Idempotency-Key` 與 `commit_sha = A` 經 BFF 權威重播收斂至不可變原始建立結果（零 `400`/`409`）之端到端測試**。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 依 `megaui/AGENTS.md:64` `CMD-07` 同步更新 `megaui/apps/web/tests/e2e/catalog/workspace-cl-files.md` 與 `megaui/apps/web/tests/e2e/TEST-CATALOG.md` 記錄新增之 SSE 日誌與回應遺失重送案例。

**Verification:**

- [ ] `pnpm --dir ../megaui test apps/web/tests/unit/orion-log-viewer.test.tsx` 退出碼 0（`passed >= 2, failed = 0`）。
- [ ] `pnpm --dir ../megaui exec playwright test apps/web/tests/e2e/workspace-cl-files.spec.ts` 退出碼 0。
- [ ] `pnpm --dir ../megaui turbo run build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-32`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/`、`megaui/apps/web/app/[lang]/workspace/components/orion-log-viewer.tsx`、`megaui/apps/web/tests/unit/orion-log-viewer.test.tsx`、`megaui/packages/i18n/src/locales/{en,zh-CN}.ts`、`megaui/apps/web/tests/e2e/workspace-cl-files.spec.ts`、`megaui/apps/web/tests/e2e/catalog/workspace-cl-files.md`、`megaui/apps/web/tests/e2e/TEST-CATALOG.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `更新 `megaui/apps/web/tests/e2e/catalog/workspace-cl-files.md` 與 `TEST-CATALOG.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `日誌渲染純文字轉義，禁止 `dangerouslySetInnerHTML`；零瀏覽器 JWT`

**Performance budget:** `日誌視窗有界緩衝，避免長日誌記憶體膨脹`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-cl-checks-ui-sse-actions; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=4; scope=M; deps=INT-32; writeset=megaui-web-cls-checks-i18n-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-19: `megaui` 新增工作區 Builds 導覽入口與 `/[lang]/workspace/builds` 總覽頁

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `megaui` 頂層導覽新增 `Builds` 入口，實作 `/[lang]/workspace/builds` 總覽頁（任務分頁列表、狀態/CL/commit 篩選、Worker 狀態面板、手動提交表單與 `503` 錯誤態）。

**Out of scope:** 不實作 `/[lang]/workspace/builds/[taskId]` 任務詳情與重試/取消頁（拆至 `INT-47`）；不包含 VM/Image Catalog/Terminal 介面。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 頂層導覽僅 8 項且 `nav-config.test.ts:18` 精確斷言長度 8 與 ID 清單；無 Builds/CI 入口與總覽頁；`megaui/AGENTS.md:64` `CMD-07` 要求新 E2E 同步維護 `catalog/<spec>.md` 與 `TEST-CATALOG.md` | `megaui/packages/ui/src/shell/nav-config.ts:11-42`、`megaui/packages/ui/src/shell/nav-config.test.ts:17-22`、`megaui/AGENTS.md:64` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [ ] `packages/ui/src/shell/nav-config.ts` 新增 `builds` 第 9 項導覽，同步更新 `packages/ui/src/shell/nav-config.test.ts`（長度 8→9、含 `builds` 之 ID 順序與 `/workspace/builds` 及子路由 `activeNavId` 斷言），並補齊 `packages/ui/src/query/keys.ts`、`packages/ui/src/query/keys.test.ts`（`builds` 域覆蓋）與 `en`/`zh-CN` 雙語翻譯鍵。
- [ ] `/[lang]/workspace/builds` 呈現 `GET /api/mega/orion/tasks` 分頁任務列表，支援狀態/CL/commit 篩選與游標分頁。
- [ ] 同頁 Worker 狀態面板串接 `GET /api/mega/orion/workers` 顯示線上/離線與活躍租約。
- [ ] 同頁提供手動提交表單：每次邏輯提交開始時由瀏覽器生成並保存穩定 `Idempotency-Key`（失敗／回應遺失重送沿用同一原鍵，僅輸入變更或完成後換新鍵），帶標頭呼叫 `POST /api/mega/orion/tasks` 並於成功後刷新列表。
- [ ] `orion2` 不可用（`503`）時呈現明確錯誤與重試態，不顯示空白或假數據。
- [ ] 新增 Playwright E2E `apps/web/tests/e2e/workspace-builds.spec.ts` 覆蓋列表、篩選、Worker 面板、手動提交與 `503` 錯誤態。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 依 `megaui/AGENTS.md:64` `CMD-07` 新增逐 spec 目錄卡 `megaui/apps/web/tests/e2e/catalog/workspace-builds.md` 並更新總目錄 `megaui/apps/web/tests/e2e/TEST-CATALOG.md` 登記 `workspace-builds.spec.ts`。

**Verification:**

- [ ] `pnpm --dir ../megaui test packages/ui/src/shell/nav-config.test.ts packages/ui/src/query/keys.test.ts` 退出碼 0（`passed >= 2, failed = 0`）。
- [ ] `pnpm --dir ../megaui exec playwright test apps/web/tests/e2e/workspace-builds.spec.ts` 退出碼 0。
- [ ] `pnpm --dir ../megaui turbo run build` 退出碼 0（命中 `T-1`）。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `T-1: 修改共享套件 `@megaui/ui` `nav-config``

**Dependencies:** `INT-18`

**Deliverables:** N/A

**Implementation write set:** `megaui/packages/ui/src/shell/{nav-config,nav-config.test}.ts`、`megaui/packages/ui/src/query/{keys,keys.test}.ts`、`megaui/packages/i18n/src/locales/{en,zh-CN}.ts`、`megaui/apps/web/app/[lang]/workspace/builds/page.tsx`、`megaui/apps/web/tests/e2e/workspace-builds.spec.ts`、`megaui/apps/web/tests/e2e/catalog/workspace-builds.md`、`megaui/apps/web/tests/e2e/TEST-CATALOG.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 5 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `新增 `megaui/apps/web/tests/e2e/catalog/workspace-builds.md` 並更新 `TEST-CATALOG.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `任務列表每頁預設 25 筆（上限 100）`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-workspace-builds-overview-page; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=3; prod-files=5; scope=M; deps=INT-18; writeset=megaui-web-builds-overview-ui-nav-i18n-docs-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-47: `megaui` 新增 `/[lang]/workspace/builds/[taskId]` 任務詳情、SSE 日誌與控制頁

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `/[lang]/workspace/builds/[taskId]` 任務詳情頁：呈現任務與 attempt 詳情、每個 target 狀態表，複用 `INT-18` 的純文字轉義 `orion-log-viewer.tsx` 即時/歷史 SSE 日誌元件，並提供失敗重試與執行中取消控制按鈕。

**Out of scope:** 不修改 Builds 總覽頁或導覽列（`INT-19`）；不修改 `Home`/`Code`（`INT-20`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 工作區尚無獨立任務詳情路由與 SSE 日誌/控制操作介面 | `megaui/apps/web/app/[lang]/workspace/`、`INT-18`、`INT-19` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] `/[lang]/workspace/builds/[taskId]` 串接 `GET /api/mega/orion/tasks/[taskId]` 與 `GET /api/mega/orion/attempts/[attemptId]/targets`，呈現任務元資料、attempt 切換與目標狀態表。
- [ ] 複用 `INT-18` 的 `orion-log-viewer.tsx`（純文字轉義、有界緩衝、帶 `after` 重連）呈現即時與歷史 SSE 日誌。
- [ ] 提供「重試（僅 `failed`）」與「取消（僅 `accepted`/`running`）」按鈕；重試操作開始時由瀏覽器生成並保存穩定 `Idempotency-Key`（失敗／回應遺失重送沿用同一原鍵直至收斂），操作後刷新快取並顯示明確錯誤回饋。
- [ ] `404`/`503` 狀態呈現明確錯誤與返回入口，不顯示空白或假數據。
- [ ] 新增 Playwright E2E `apps/web/tests/e2e/workspace-build-detail.spec.ts` 覆蓋詳情渲染、SSE 日誌、重試（含模擬回應遺失後瀏覽器重送沿用同一 `Idempotency-Key` 標頭）/取消操作與 `404`/`503` 錯誤態。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 依 `megaui/AGENTS.md:64` `CMD-07` 新增逐 spec 目錄卡 `megaui/apps/web/tests/e2e/catalog/workspace-build-detail.md` 並更新總目錄 `megaui/apps/web/tests/e2e/TEST-CATALOG.md` 登記 `workspace-build-detail.spec.ts`。

**Verification:**

- [ ] `pnpm --dir ../megaui exec playwright test apps/web/tests/e2e/workspace-build-detail.spec.ts` 退出碼 0。
- [ ] `pnpm --dir ../megaui turbo run build` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-19`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/app/[lang]/workspace/builds/[taskId]/`、`megaui/packages/i18n/src/locales/{en,zh-CN}.ts`、`megaui/apps/web/tests/e2e/workspace-build-detail.spec.ts`、`megaui/apps/web/tests/e2e/catalog/workspace-build-detail.md`、`megaui/apps/web/tests/e2e/TEST-CATALOG.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `新增 `megaui/apps/web/tests/e2e/catalog/workspace-build-detail.md` 並更新 `TEST-CATALOG.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `複用純文字轉義 `orion-log-viewer.tsx`；零瀏覽器 JWT`

**Performance budget:** `有界 SSE 日誌緩衝`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-workspace-build-detail-page; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=INT-19; writeset=megaui-web-builds-taskId-i18n-docs-plan; release=independent; split-from=INT-19; exception=N/A`

---

### Task INT-20: `megaui` `Home`/`Code` `mainCI` 與 `Package.ci` 接入真實 `orion2` 狀態

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 移除 `megaui/apps/web/lib/adapter/home.ts` 硬編碼的 `mainCI: "skipped"` 與 `megaui/packages/engine/src/services/mega2/mappers.ts` 硬編碼的 `ci: "passing"`，改由伺服器端依據 `mega2` 最新 commit 與 `orion2` 任務查詢推導真實 CI 狀態。

**Out of scope:** 不變更 `mega2` `/api/v1/latest-commit` 回傳格式。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `home.ts` 寫死 `mainCI: "skipped"` 與過時註解 | `megaui/apps/web/lib/adapter/home.ts:5,144` |
| `mappers.ts` 寫死 `Package.ci: "passing"` | `megaui/packages/engine/src/services/mega2/mappers.ts:89-101` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `apps/web/lib/adapter/home.ts` 查詢 `orion2` 對應最新 commit 任務狀態（限時 2s）並映射為 `passing`/`failing`/`running`/`queued`/`skipped`（無任務或不可達時降級 `skipped` 記告警）。
- [ ] `packages/engine/src/services/mega2/mappers.ts` 的 `toPackage` 移除寫死 `ci: "passing"`，改接受可選真實 CI 狀態映射表（預設 `"skipped"`），由 `apps/web/lib/adapter/code.ts` 注入。
- [ ] 移除 `home.ts:5` 過時註解 `until WA-08/EG-11 package CI is wired` 並通過大小寫不敏感零命中守衛。
- [ ] 新增單元測試 `packages/engine/src/services/mega2/mappers.test.ts` 與契約測試 `apps/web/tests/contract/home-ci.spec.ts` 驗證 5 種狀態映射（`succeeded`/`failed`/`running`/`accepted`/空任務）。
- [ ] 受影響 E2E（`workspace-home.spec.ts`、`workspace-code.spec.ts`）維持通過。

**Verification:**

- [ ] 零命中守衛（`megaui`）：
  ```bash
  if rg -ni "until WA-08/EG-11 package CI is wired" ../megaui/apps/web/lib; then
    echo "FAIL: stale hardcoded mainCI comment found"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
    echo "OK: zero hits"
  fi
  ```
- [ ] `pnpm --dir ../megaui test packages/engine/src/services/mega2/mappers.test.ts` 退出碼 0（`passed >= 2, failed = 0`）。
- [ ] `pnpm --dir ../megaui test apps/web/tests/contract/home-ci.spec.ts` 退出碼 0（`passed >= 3, failed = 0`）。
- [ ] `pnpm --dir ../megaui exec playwright test apps/web/tests/e2e/workspace-home.spec.ts apps/web/tests/e2e/workspace-code.spec.ts` 退出碼 0。
- [ ] `(ER-04 強制門，依 G-03 不計入上限)` `pnpm --dir ../megaui turbo run typecheck build lint` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-47`

**Deliverables:** N/A

**Implementation write set:** `megaui/apps/web/lib/adapter/{home,code}.ts`、`megaui/packages/engine/src/services/mega2/{mappers,mappers.test}.ts`、`megaui/apps/web/tests/contract/home-ci.spec.ts`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上寫集（生產檔案 3 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `Home/Code CI 狀態查詢限時 2s，避免阻塞首屏`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui-home-and-code-live-ci-status; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=4/8; landing=2; prod-files=3; scope=M; deps=INT-47; writeset=megaui-adapter-mappers-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-21: 三倉隔離橋接 Compose 拓撲定義（`deploy/trinity-compose.yml`）與參數化非重疊埠

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 建立獨立隔離橋接之三倉聯調編排檔 `deploy/trinity-compose.yml` 與專屬 `deploy/trinity-nginx.conf`（零修改 `deploy/compose.yaml`/`deploy/nginx.conf` 宿主契約，亦與 `plan-20261120-worker-runner.md` `compose.worker.yaml`/`compose.fullstack-debug.yaml` 零檔名及零埠衝突），**顯式依賴 `DEP-INT-03`（`WK-19` `ORION_ALLOW_CONTAINER_BRIDGE=1`）**，支援 Review/Trunk 參數化模式配置與隔離資料卷。

**Out of scope:** 不實作憑證/測試 CA 生成與啟停腳本（`INT-33`）；不實作煙霧與 Playwright 腳本（`INT-22`/`INT-45`/`INT-34`）；不引入真實 `scorpiofs`/`buck2` 容器。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server`/`orion-logs` 橋接能力由 `WK-19` `ORION_ALLOW_CONTAINER_BRIDGE=1` 提供；`compose.fullstack-debug.yaml` 預設佔用 `127.0.0.1:9000/7001/7002/8080/2725` | `orion2/docs/plan/plan-20261120-worker-runner.md:1531-1535,2743-2999` |

**Acceptance criteria (5 atomic predicates):**

- [ ] `deploy/trinity-compose.yml` 定義獨立隔離橋接網 `trinity-net`（預設 `172.30.0.0/24`，零 `network_mode: host`），且全部宿主觀測埠僅綁定 `127.0.0.1` 並預設非重疊埠（`18000` `mega2`、`18443` `orion-proxy`、`17001` `megaui`、`17002` `megaui-collab`）。
- [ ] `mega2`（獨立 `mega2-postgres`/`mega2-redis`/`mega2-rustfs`）與 `orion2`（獨立 `orion-postgres`/`orion-rustfs`）資料面完全隔離（`GC-13`），全部憑證經 `${VAR:?}` 或唯讀 secret/CA 卷掛載（零硬編碼密鑰）。
- [ ] `orion-server` 顯式啟用 `ORION_ALLOW_CONTAINER_BRIDGE=1`（`ORION_LISTEN=0.0.0.0:8080`、`ORION_S3_ENDPOINT=http://orion-rustfs:9000`），配置 `mega2` 依參數化設定檔啟動 `review` 或 `trunk` 模式、`staging-worker` 與 `megaui`（含 `NODE_EXTRA_CA_CERTS`）。
- [ ] `deploy/trinity-nginx.conf` 終結 `orion-proxy:8443` TLS（驗測試 CA），`allow` 隔離子網 CIDR＋`127.0.0.1/32`＋`deny all`，放行全部 `orion.v1` 與雙入站端點，維持 `/v1/ready` 與未列路徑回 `404`。
- [ ] 靜態校驗 `docker compose -f deploy/trinity-compose.yml config --quiet`、`check-orion2-hygiene.sh` 與既有 `python3 scripts/deploy/check-proxy.py` 均通過。

**Verification:**

- [ ] 帶佔位參數執行 `docker compose -f deploy/trinity-compose.yml config --quiet` 退出碼 0。
- [ ] `bash scripts/deploy/check-orion2-hygiene.sh` 退出碼 0。
- [ ] `python3 scripts/deploy/check-proxy.py` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `INT-20`、`DEP-02`、`DEP-INT-03`

**Deliverables:** `orion2/deploy/trinity-compose.yml`、`orion2/deploy/trinity-nginx.conf`

**Implementation write set:** `orion2/deploy/trinity-compose.yml`、`orion2/deploy/trinity-nginx.conf`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 4 檔（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（運維操作手冊隨啟停腳本於 `INT-33` 交付）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `零硬編碼密鑰；全部宿主埠僅綁 `127.0.0.1`；`GC-13` 獨立資料面`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-compose-topology-definition; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=1; prod-files=2; scope=M; deps=INT-20,DEP-02,DEP-INT-03; writeset=orion2-deploy-trinity-compose-nginx-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-33: 三倉雙模式（Review / Trunk）動態 CA・憑證與啟停腳本（`orion2-${RUN_ID}`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 實作 `scripts/deploy/trinity-up.sh --mode review|trunk` 與 `scripts/deploy/trinity-down.sh`：複用 `scripts/test-infra/common.sh:37-58` `require_run_id`（最長 49 字元 `^[a-z0-9][a-z0-9-]{0,48}$`）與統一專案名 **`orion2-${RUN_ID}`**、動態測試 CA（`gen-test-ca.sh`），啟動後實測四條容器內跨網路徑並於停機零殘留回收。

**Out of scope:** 不執行業務端對端建置煙霧（`INT-22`/`INT-45`）與 Playwright E2E（`INT-34`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scripts/test-infra/common.sh:42,50` 規定 `RUN_ID` 合法正則 `^[a-z0-9][a-z0-9-]{0,48}$`（最長 49 字元）與 `COMPOSE_PROJECT="orion2-${RUN_ID}"`；`gen-test-ca.sh` 提供本機 CA/SAN 憑證生成 | `orion2/scripts/test-infra/common.sh:37-58`、`orion2/scripts/deploy/gen-test-ca.sh` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] `trinity-up.sh` 支援 `--mode review|trunk`（預設 `review`），啟動前呼叫 `common.sh` `require_run_id`（`^[a-z0-9][a-z0-9-]{0,48}$`，最長 49 字元）並以 `orion2-${RUN_ID}` 命名專案，於 `.tmp/test-infra/trinity/${RUN_ID}/`（`0700`/`0600`）生成 `runtime.env`、模式專屬 `mega2.toml`、隨機憑證及 `DNS:orion-proxy` 測試 CA 憑證。
- [ ] `trinity-up.sh` 啟動後自容器內實測四條跨容器網路路徑皆通：`mega2 -> https://orion-proxy:8443/v1/health`、`orion-server -> http://orion-rustfs:9000`（`/v1/ready`）、`megaui -> https://orion-proxy:8443/v1/health`、`staging-worker -> http://mega2:8000/api/v1/status`＋WS 上線。
- [ ] `trinity-down.sh` 僅憑 `RUN_ID` 即可在乾淨新 shell 銷毀 `orion2-${RUN_ID}` 全部容器、網路、卷與 `.tmp/test-infra/trinity/${RUN_ID}/` 並驗證零殘留。
- [ ] 實測 `--mode review`（`RUN_ID=int33-rev`）與 `--mode trunk`（`RUN_ID=int33-trk`）皆可獨立啟動、通過四條探測並零殘留回收。
- [ ] 確認 `.gitignore` 與 `.libraignore` 一致，零執行期憑證落入版本庫（`GC-14`）。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 新增 `orion2/docs/operations/trinity-local.md` 記錄 Review/Trunk 雙模式啟停、四跳網路表、父/子 `RUN_ID` 長度規範（子 ID `<= 49`、父 ID `<= 42`）及與 `compose.fullstack-debug.yaml` 的分工。

**Verification:**

- [ ] `bash -n scripts/deploy/trinity-up.sh scripts/deploy/trinity-down.sh` 退出碼 0。
- [ ] `RUN_ID=int33-rev bash scripts/deploy/trinity-up.sh --mode review && RUN_ID=int33-rev bash scripts/deploy/trinity-down.sh` 退出碼 0（缺 `DEP-02`/`DEP-INT-03` 時誠實標記 `blocked`）。
- [ ] `RUN_ID=int33-trk bash scripts/deploy/trinity-up.sh --mode trunk && RUN_ID=int33-trk bash scripts/deploy/trinity-down.sh` 退出碼 0（缺 `DEP-02`/`DEP-INT-03` 時誠實標記 `blocked`）。

**Full-suite trigger:** `none`

**Dependencies:** `INT-21`

**Deliverables:** `orion2/scripts/deploy/trinity-up.sh`、`orion2/scripts/deploy/trinity-down.sh`

**Implementation write set:** `orion2/scripts/deploy/trinity-up.sh`、`orion2/scripts/deploy/trinity-down.sh`、`orion2/docs/operations/trinity-local.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 5 檔（生產檔案 2 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `新增 `orion2/docs/operations/trinity-local.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `動態憑證與 CA 僅落於 `0700` `.tmp/test-infra/trinity/${RUN_ID}/`；`mega2 -> orion-proxy` 強制 HTTPS 驗測試 CA`

**Performance budget:** `單模式冷啟動就緒 <= 120s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-up-down-scripts-and-live-network-probes; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=2; scope=M; deps=INT-21; writeset=orion2-scripts-deploy-trinity-up-down-docs-plan; release=independent; split-from=INT-21; exception=N/A`

---

### Task INT-22: 三倉聯調單一編排器（父 `RUN_ID <= 42` 校驗、外層 `trap`）與 Stage 1 Review 正向鏈煙霧

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 建立單一端對端編排腳本 `orion2/scripts/deploy/trinity-smoke.sh`：啟動前凍結校驗父 `RUN_ID`（最長 42 字元 `^[a-z0-9][a-z0-9-]{0,41}$`，保證衍生 `-review` `<= 49` 與 `-trunk` `<= 48` 通過 `common.sh:42`）、外層 `trap` 雙子環境零殘留回收、Stage 1 Review 正向鏈（初次 push `ClCreated`、推進 push `ClUpdated` 與 `update_branch` `ClUpdated`）及 `--with-e2e` 存活掛鉤。

**Out of scope:** 不實作 Stage 1 重試線性化與負向安全矩陣（拆至 `INT-46`）；不實作 Stage 2 Trunk 業務斷言（`INT-45`）；不撰寫 Playwright 腳本本體（`INT-34`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `common.sh:42` 允許 `RUN_ID` 最長 49 字元，追加 `-review`（+7）須限制父 `RUN_ID <= 42` 字元 | `orion2/scripts/test-infra/common.sh:42,50`、`INT-33` |

**Acceptance criteria (6 atomic predicates):**

- [ ] 啟動前驗證父 `RUN_ID` 符合 `^[a-z0-9][a-z0-9-]{0,41}$`（最長 42 字元），衍生 `REVIEW_RUN_ID=${RUN_ID}-review`（`<= 49`）與 `TRUNK_RUN_ID=${RUN_ID}-trunk`（`<= 48`）均通過 `common.sh:42`；內建 `--self-test-run-id` 驗證 42 字元合法、43 字元啟動前失敗與雙子環境清理。
- [ ] 外層 `trap` 確保無論成功或失敗皆呼叫 `trinity-down.sh` 清除 `orion2-${RUN_ID}-review` 與 `orion2-${RUN_ID}-trunk` 並驗證零殘留。
- [ ] Stage 1 初次 Review `libra push` 觸發 `ClCreated` V2 → `staging-worker` 兩段拉碼與 SSE `Last-Event-ID` 續傳 → Merge Box `CiStatus = PASSED`。
- [ ] Stage 1 第二次 Review `libra push` 推進 head 立即失效舊 `PASSED`（拒併）並觸發 `ClUpdated` → 新 head 達 `PASSED`。
- [ ] Stage 1 `update_branch` 失效舊 `PASSED` 並自動觸發 `ClUpdated` → 新 head 達可合併 `PASSED`。
- [ ] 預留 `--with-e2e` 存活掛鉤於 Stage 1 銷毀前呼叫外部 E2E（預設 `--review-only`），並輸出結構化斷言計數。

**Verification:**

- [ ] `bash -n scripts/deploy/trinity-smoke.sh && bash scripts/deploy/trinity-smoke.sh --self-test-run-id` 退出碼 0。
- [ ] `RUN_ID=int22-rev bash scripts/deploy/trinity-smoke.sh --review-only` 退出碼 0（輸出正向斷言計數，且驗證零 `orion2-int22-rev-*` 殘留）。

**Full-suite trigger:** `none`

**Dependencies:** `INT-33`

**Deliverables:** `orion2/scripts/deploy/trinity-smoke.sh`

**Implementation write set:** `orion2/scripts/deploy/trinity-smoke.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 3 檔（生產檔案 1 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `N/A（完整聯調與 E2E 使用範例於 `INT-34` 同步 `TEST-CATALOG.md`）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `啟動前父/子 `RUN_ID` 長度邊界防護與外層 `trap` 零殘留回收`

**Performance budget:** `Stage 1 Review 正向煙霧耗時 <= 90s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-smoke-orchestrator-and-review-positive-stage; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=1; prod-files=1; scope=M; deps=INT-33; writeset=orion2-scripts-deploy-trinity-smoke-Stage-1-pos-plan; release=independent; split-from=N/A; exception=N/A`

---

### Task INT-46: 擴展 `trinity-smoke.sh` Stage 1 Review CI 線性化與 `A -> B -> A` 防重放煙霧

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `trinity-smoke.sh` Stage 1 Review 存活環境內驗證跨倉權威 CI 線性化與防過期/防重放不變量：同 head 重試 Mega2-First `PENDING` 拒併、較小 `ci_generation` `409 stale_generation`、舊 commit `409 stale_commit` 以及 `A -> B -> A` 回復後舊 A `passed` 遭 `409` 拒絕。

**Out of scope:** 不實作簽章/認證/JWT/`stale_lease` 負向拒單矩陣（拆至 `INT-49`）；不實作 Stage 2 Trunk（`INT-45`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 端對端 Review 煙霧須實機驗證同 head 重試、`409` 過期拒寫與 `A -> B -> A` 防重放，且獨立切片嚴守 `G-03` 8 獨立謂詞上限 | `ADR-INT-04`、`INT-22` |

**Acceptance criteria (5 atomic predicates):**

- [ ] 同 head 重試驗證：對已 `PASSED` head 發起重試，驗證執行期間 Mega2 立即呈 `PENDING` 且合併被拒。
- [ ] 舊世代回呼拒寫：對進行中之新世代注入較小 `ci_generation` 遲來回呼，驗證回 `409 stale_generation` 且不覆蓋狀態。
- [ ] 舊提交回呼拒寫：對新 head 注入舊 `commit_sha` 回呼，驗證回 `409 stale_commit` 且不覆蓋當前 `PASSED`。
- [ ] `A -> B -> A` 防重放驗證：推進 `A -> B` 再回復 `A` 驗證 `INVALIDATED` 保留高水位，遲來舊 A `passed` 回呼遭 `409` 拒絕且合併仍被阻斷。
- [ ] 新代完成 `PASSED` 後解鎖合併，`RUN_ID=int46-lin bash scripts/deploy/trinity-smoke.sh --review-only` 通過且零殘留。

**Verification:**

- [ ] `bash -n scripts/deploy/trinity-smoke.sh` 退出碼 0。
- [ ] `RUN_ID=int46-lin bash scripts/deploy/trinity-smoke.sh --review-only` 退出碼 0（輸出 CI 線性化斷言計數，且驗證零 `orion2-int46-lin-*` 殘留）。

**Full-suite trigger:** `none`

**Dependencies:** `INT-22`

**Deliverables:** N/A

**Implementation write set:** `orion2/scripts/deploy/trinity-smoke.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 3 檔（生產檔案 1 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `端對端驗證 Mega2-First 線性化與 `A -> B -> A` 高水位防重放`

**Performance budget:** `Stage 1 線性化煙霧耗時 <= 120s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-smoke-review-ci-linearization-and-aba-replay; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=INT-22; writeset=orion2-scripts-deploy-trinity-smoke-Stage-1-CI-lin-plan; release=independent; split-from=INT-22; exception=N/A`

---

### Task INT-49: 擴展 `trinity-smoke.sh` Stage 1 Review 認證・簽章與 `stale_lease` 負向拒單煙霧

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `trinity-smoke.sh` Stage 1 Review 存活環境內補齊 6 項獨立認證、簽章與租約負向拒單斷言（錯 V2 簽章、篡改時間戳、舊 V1 簽章、錯 CI token、跨環境 JWT 與 `stale_lease`），單卡嚴格 6 個獨立 pass/fail 謂詞。

**Out of scope:** 不修改 CI 線性化斷言（`INT-46`）與 Stage 2 Trunk（`INT-45`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 認證、簽章與租約 6 項負向拒單各自為獨立可失敗斷言，自 `INT-46` 拆出以嚴格滿足 `plan-template.md` `G-03` 8 獨立謂詞上限 | `plan-template.md:298-306`、`INT-46` |

**Acceptance criteria (6 atomic predicates):**

- [ ] 錯 `X-Mega-Signature-V2` 請求回 `401` 且零任務建立。
- [ ] 篡改 `X-Mega-Timestamp`（或超出 ±300s 視窗）請求回 `401`/`400` 且零任務建立。
- [ ] 僅帶舊 V1 `X-Mega-Signature`（無 `X-Mega-Signature-V2`）請求回 `401` 且零任務建立。
- [ ] 錯 `[ci_checks]` Bearer token 呼叫 `PUT /api/v1/cl/{link}/checks/ci` 回 `401` 且不變更 `check_result`。
- [ ] 跨 `environment_id` JWT 呼叫 `orion2` 端點遭拒（`403`/`404`），無法讀寫目標環境任務。
- [ ] 取消執行中任務後以舊 `lease_id` 發送 WS 寫幀收到 `stale_lease` 且不覆寫 `cancelled`。

**Verification:**

- [ ] `bash -n scripts/deploy/trinity-smoke.sh` 退出碼 0。
- [ ] `RUN_ID=int49-neg bash scripts/deploy/trinity-smoke.sh --review-only` 退出碼 0（輸出 6 項負向拒單皆通過之計數，且驗證零 `orion2-int49-neg-*` 殘留）。

**Full-suite trigger:** `none`

**Dependencies:** `INT-46`

**Deliverables:** N/A

**Implementation write set:** `orion2/scripts/deploy/trinity-smoke.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 3 檔（生產檔案 1 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `端對端逐項實測 6 類認證/簽章/隔離/租約負向安全邊界`

**Performance budget:** `Stage 1 總耗時 <= 135s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-smoke-review-auth-signature-negative-checks; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=INT-46; writeset=orion2-scripts-deploy-trinity-smoke-Stage-1-auth-neg-plan; release=independent; split-from=INT-46; exception=N/A`

---

### Task INT-45: 擴展 `trinity-smoke.sh` Stage 2 Trunk Push 隔離環境煙霧與雙模式收口

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 在 `orion2/scripts/deploy/trinity-smoke.sh` 補齊 Stage 2 Trunk 模式閉環：於 Stage 1（`orion2-${RUN_ID}-review`）徹底拆毀後，以獨立 `orion2-${RUN_ID}-trunk` 啟動 `trinity-up.sh --mode trunk`，驗證真實 Trunk `libra push` → `storage_events` → `staging-worker` 與錯 `hex:` HMAC 拒單，並由同一外層 `trap` 零殘留清理。

**Out of scope:** 不撰寫 Playwright E2E（`INT-34`）；不改動 Stage 1 Review 斷言。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| Trunk 模式（`push_policy=trunk`、`storage_events` `repo.push`、`cl_link = None`）須獨立於 Review 模式環境實測與清理 | `mega2/src/jupiter/service/storage_event_emitter.rs:110-149`、`INT-22` |

**Acceptance criteria (4 atomic predicates):**

- [ ] `trinity-smoke.sh --backend-only` 於 Stage 1 銷毀後拉起獨立 `orion2-${RUN_ID}-trunk`（`trinity-up.sh --mode trunk`），並受同一外層 `trap` 保證雙子專案零殘留清理。
- [ ] 執行真實 Trunk `libra push` 觸發 `storage_events` `repo.push` → `https://orion-proxy:8443/v1/integrations/mega2/storage-events` → `staging-worker` 建置完成，驗證 `cl_link = None` 與零 Merge Box 回呼。
- [ ] 查詢 `orion2` `GET /v1/tasks` 驗證已反映最新 trunk commit SHA。
- [ ] 負向驗證：錯 `hex:` HMAC 簽章或篡改 `X-Mega2-Timestamp` 回 `401` 且零任務建立。

**Verification:**

- [ ] `bash -n scripts/deploy/trinity-smoke.sh` 退出碼 0。
- [ ] `RUN_ID=int45-full bash scripts/deploy/trinity-smoke.sh --backend-only` 退出碼 0（輸出雙模式正負向斷言計數，且驗證零 `orion2-int45-full-*` 殘留）。
- [ ] `bash scripts/ci/run-integration.sh` 退出碼 0（`failed = 0`）。

**Full-suite trigger:** `none`

**Dependencies:** `INT-49`

**Deliverables:** N/A

**Implementation write set:** `orion2/scripts/deploy/trinity-smoke.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 3 檔（生產檔案 1 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `驗證 Trunk `hex:` HMAC 簽章與時間戳防護`

**Performance budget:** `雙模式後端煙霧總耗時 <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-smoke-trunk-stage; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=INT-49; writeset=orion2-scripts-deploy-trinity-smoke-Stage-2-plan; release=independent; split-from=INT-22; exception=N/A`

---

### Task INT-34: 真實三倉環境 Playwright E2E（`trinity-orion-live.spec.ts`）與單一編排生命週期整合

**Task type:** `implementation`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 撰寫真實三倉 Playwright E2E（`megaui/apps/web/tests/e2e/trinity-orion-live.spec.ts`），於 `megaui/playwright.config.ts` 顯式排除該檔案並建立獨立 `megaui/playwright.trinity-live.config.ts`（無存活環境時 fail-closed 非零失敗、絕不靜默 skip），並接通 `scripts/deploy/trinity-smoke.sh --with-e2e` 在 Stage 1（`orion2-${RUN_ID}-review`）存活期間執行，最後統一進入 Stage 2 與外層 `trap` 零殘留回收。

**Out of scope:** 不讓預設 stub-only `playwright.config.ts` 收集 `trinity-orion-live.spec.ts`；不在無存活三倉環境時靜默 skip。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `megaui/playwright.config.ts:11-12` 預設收集整個 `apps/web/tests/e2e` 目錄（無 `testIgnore`），須顯式排除 Live E2E 並另建獨立 live 設定檔 | `megaui/playwright.config.ts:11-35`、`megaui/apps/web/tests/e2e/TEST-CATALOG.md:33`、`INT-22` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [ ] 更新 `megaui/playwright.config.ts` 新增 `testIgnore: ["**/trinity-orion-live.spec.ts"]`，確保預設 stub-only `playwright test --list` 完全不收集 Live E2E；新增獨立 `megaui/playwright.trinity-live.config.ts`（`testDir: "apps/web/tests/e2e"`、`testMatch: ["**/trinity-orion-live.spec.ts"]`、不啟動本機 `webServer`，讀取 `TRINITY_MEGAUI_URL`）。
- [ ] 新增 `megaui/apps/web/tests/e2e/trinity-orion-live.spec.ts`：於 `test.beforeEach` 強制校驗 `TRINITY_LIVE === "1"` 且 `TRINITY_MEGAUI_URL` 非空可達，缺失或不可達時一律拋出含固定錯誤碼 `TRINITY_LIVE_ENV_REQUIRED` 之錯誤（fail-closed 非零失敗、零 `test.skip`、`stats.unexpected >= 1` 且 `stats.skipped === 0`）；連線存活三倉實例時驗證 Builds 頁與 CL `checks` 分頁呈現真實任務、目標狀態與即時 SSE 日誌。
- [ ] 驗證真實互動：觸發失敗建置後點擊「重試」、觸發執行中任務後點擊「取消」、以及 `Home` `mainCI` 反映真實狀態。
- [ ] 驗證瀏覽器安全不變量：攔截所有前端請求/回應斷言零 `orion2` Service JWT／S3 憑證／內網 URL 外洩，並驗證缺/跨站 `Origin` 寫入回 `403 CSRF_ORIGIN_REJECTED`。
- [ ] 接入 `scripts/deploy/trinity-smoke.sh --with-e2e` 於 Stage 1 存活窗口執行 `pnpm --dir ../megaui exec playwright test -c playwright.trinity-live.config.ts` 並斷言 `passed >= 1, skipped = 0`，完畢後統一執行 Stage 2 與外層 `trap` 雙專案零殘留清理，且三倉全量靜態與測試門全綠收口。
- [ ] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 依 `megaui/AGENTS.md:64` `CMD-07` 新增逐 spec 目錄卡 `megaui/apps/web/tests/e2e/catalog/trinity-orion-live.md` 並更新總目錄 `megaui/apps/web/tests/e2e/TEST-CATALOG.md` 登記 `trinity-orion-live.spec.ts`、`playwright.trinity-live.config.ts` 與 `trinity-smoke.sh --with-e2e` 執行方式。

**Verification:**

- [ ] 驗證預設 Playwright 收集本身成功（退出碼 0、列出既有 stub spec）且排除 Live spec（採 here-string 避免 `pipefail` + `rg -q` SIGPIPE 誤判，並區分未命中 `1` 與錯誤退出碼）：
  ```bash
  set -euo pipefail
  list_out="$(pnpm --dir ../megaui exec playwright test --list)"
  rg -q 'workspace-cl-files\.spec\.ts' <<< "$list_out"
  rc=0
  rg -q 'trinity-orion-live\.spec\.ts' <<< "$list_out" || rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "FAIL: default playwright config collected trinity-orion-live.spec.ts"; exit 1
  elif [ "$rc" -ne 1 ]; then
    echo "ERROR: rg failed with exit $rc"; exit "$rc"
  fi
  echo "OK: default playwright --list succeeded and excluded live spec"
  ```
- [ ] 驗證缺環境 fail-closed（未設 `TRINITY_LIVE`/`TRINITY_MEGAUI_URL` 時非零退出，且 Playwright JSON 報告斷言無載入錯誤、`unexpected >= 1`、`skipped == 0`、`expected == 0` 且測試錯誤含 `TRINITY_LIVE_ENV_REQUIRED`）：
  ```bash
  set -euo pipefail
  tmp_json="$(mktemp)"
  tmp_err="$(mktemp)"
  trap 'rm -f "$tmp_json" "$tmp_err"' EXIT
  rc=0
  env -u TRINITY_LIVE -u TRINITY_MEGAUI_URL pnpm --dir ../megaui exec playwright test -c playwright.trinity-live.config.ts --reporter=json > "$tmp_json" 2> "$tmp_err" || rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "FAIL: live spec unexpectedly exited 0 without live env"; exit 1
  fi
  python3 -c 'import json,sys
data=json.loads(open(sys.argv[1], encoding="utf-8").read())
errs=data.get("errors", [])
assert errs == [], errs
st=data["stats"]
assert st["unexpected"] >= 1 and st["skipped"] == 0 and st["expected"] == 0, st
msgs=[]
def walk(suites):
    for s in suites:
        for sp in s.get("specs", []):
            for t in sp.get("tests", []):
                for r in t.get("results", []):
                    for e in r.get("errors", []):
                        msgs.append(e.get("message", ""))
                    if r.get("error"):
                        msgs.append(r["error"].get("message", ""))
        walk(s.get("suites", []))
walk(data.get("suites", []))
assert any("TRINITY_LIVE_ENV_REQUIRED" in m for m in msgs), msgs
' "$tmp_json"
  echo "OK: live spec failed-closed with TRINITY_LIVE_ENV_REQUIRED (unexpected>=1, skipped=0)"
  ```
- [ ] `RUN_ID=int34-e2e bash scripts/deploy/trinity-smoke.sh --with-e2e` 退出碼 0（Stage 1 後端＋Live Playwright `passed >= 1, skipped = 0`＋Stage 2 Trunk＋零殘留）。
- [ ] `bash scripts/ci/run-integration.sh` 退出碼 0（`failed = 0`）。
- [ ] 三倉全量門通過：`orion2`（`cargo fmt/clippy/test/build` + `check-proxy.py`）、`mega2`（`cargo fmt/clippy/test`）、`megaui`（`pnpm --dir ../megaui turbo run typecheck build lint && pnpm --dir ../megaui test`）。

**Full-suite trigger:** `T-5: 全鏈路驗收收口前全量門`

**Dependencies:** `INT-45`

**Deliverables:** `megaui/playwright.config.ts`（`testIgnore` 更新）、`megaui/playwright.trinity-live.config.ts`、`megaui/apps/web/tests/e2e/trinity-orion-live.spec.ts`

**Implementation write set:** `megaui/playwright.config.ts`、`megaui/playwright.trinity-live.config.ts`、`megaui/apps/web/tests/e2e/trinity-orion-live.spec.ts`、`megaui/apps/web/tests/e2e/catalog/trinity-orion-live.md`、`megaui/apps/web/tests/e2e/TEST-CATALOG.md`、`orion2/scripts/deploy/trinity-smoke.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261119-mega-integration.md`

**Release write set:** N/A

**Files likely touched:** 同上 8 檔（生產檔案 4 檔，公開行為變更 1 處）

**Docs and compatibility impact:** `新增 `megaui/apps/web/tests/e2e/catalog/trinity-orion-live.md` 並更新 `TEST-CATALOG.md``

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `E2E 斷言瀏覽器零憑證外洩 + 跨站 CSRF `403` + 全部日誌脫敏`

**Performance budget:** `完整 `--with-e2e` 雙模式＋Playwright 總耗時 <= 240s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=trinity-live-playwright-e2e-integration; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=5/8; landing=2; prod-files=4; scope=M; deps=INT-45; writeset=megaui-e2e-playwright-configs-orion2-trinity-smoke-docs-plan; release=independent; split-from=INT-22; exception=N/A`

---

### Task INT-23: 三倉文檔、分域零殘留複驗與 `plan-long.md` / `plan-status.md` 收口

**Task type:** `docs`

**Lifecycle / Acceptance:** `pending` / 空

**Description:** 執行跨三倉分域零殘留最終複驗，核對全部 API/維運文檔、OpenAPI snapshots 與 `.gitignore`/`.libraignore` 同步，並更新 `orion2/docs/plan/plan-long.md` 與 `orion2/docs/plan/plan-status.md` 完成收口（誠實保留 `plan-20261120-worker-runner.md` 之 `PT-05` 與 `PT-06`～`PT-08` 獨立邊界）。

**Out of scope:** 不修改任何生產源碼；不把尚未執行的 `plan-20261120-worker-runner.md`（`PT-05` 容器化 `orion-worker`）或 `PT-06`～`PT-08` 誤標為已完成。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 收口時須同步三倉文件與 `plan-status.md` 單一視圖，且須與 `plan-20261120-worker-runner.md` 誠實對齊 `DEFER-INT-01` 與 `PT-05` 承接狀態 | `orion2/docs/plan/plan-template.md:29-31,471-478`、`orion2/docs/plan/plan-20261120-worker-runner.md:86` |

**Acceptance criteria (6 atomic predicates):**

- [ ] 跨三倉分域零殘留聚合守衛全數通過：`mega2/scripts/check-no-legacy-orion.sh`（含 `--self-test`）、`orion2/scripts/deploy/check-orion2-hygiene.sh`（含 `--self-test`）與 `megaui` 大小寫不敏感零命中。
- [ ] `orion2/docs/api/orion-v1.md`、OpenAPI snapshot、`orion2/docs/operations/{server,db,staging,trinity-local}.md` 與實際實作一致。
- [ ] `orion2/docs/plan/plan-long.md` 準確記錄 `DEFER-BCP-01`、`DEFER-BCP-06` 已關閉，以及 `PT-09`（建置/檢查子集）與 `PT-10`（本機三倉聯調）完成邊界，並保留 `plan-20261120-worker-runner.md` 與 `PT-06`～`PT-08`/Terminal 之準確狀態。
- [ ] `orion2/docs/plan/plan-status.md` 全部 `INT-01`～`INT-50` 標記 `done / complete`，UTC 時間戳與實施證據已回填（不誤改 `WK-01`～`WK-38` 狀態）。
- [ ] 三倉 `.gitignore` 與 `.libraignore` 規則一致，未在 `orion2/docs/plan/` 新建任何證據目錄或零散證據檔。
- [ ] 本計劃「完成判據」與「兼容與文檔收口」逐項核對勾選。

**Verification:**

- [ ] 跨三倉分域零殘留聚合守衛：
  ```bash
  bash ../mega2/scripts/check-no-legacy-orion.sh --self-test
  bash ../mega2/scripts/check-no-legacy-orion.sh
  bash scripts/deploy/check-orion2-hygiene.sh --self-test
  bash scripts/deploy/check-orion2-hygiene.sh
  if rg -ni "checksView|upsertCLCheckRun|deleteCLCheckRun|github-actions|designChecksSnapshot|until WA-08/EG-11 package CI is wired" ../megaui/packages/engine/src ../megaui/apps/web/lib ../megaui/apps/web/tests/e2e ../megaui/packages/engine/README.md; then
    echo "FAIL: megaui legacy remnant found"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
  fi
  echo "OK: all 3 repos zero legacy remnants"
  ```
- [ ] 檢查 `orion2/docs/plan/` 無新建 `evidence/` 子目錄或散落證據檔。
- [ ] 核對 `.gitignore` 與 `.libraignore` 在三倉無意外漂移。
- [ ] 核對 `plan-long.md` 與 `plan-status.md` 內部連結全部可解析，且本計劃「實施證據匯總」已完整登記全部 49 張非收口卡驗證結果。

**Full-suite trigger:** `N/A`

**Dependencies:** `INT-34`

**Deliverables:** 更新後的 `orion2/docs/plan/plan-20261119-mega-integration.md`、`orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md`

**Implementation write set:** `orion2/docs/plan/plan-20261119-mega-integration.md`、`orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md`

**Release write set:** N/A

**Files likely touched:** 同上 3 檔（生產檔案 0 檔，公開行為變更 0 處）

**Docs and compatibility impact:** `本卡即為最終文檔與狀態收口卡`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；核對實施證據無 secret/JWT/私有路徑（`ER-11`）`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `no-release`

**C/D coverage from:** `self`

**Granularity:** `type=docs; axis=trinity-integration-closeout; recovery=revert; complete=yes; self-contained=yes; AC=6/20; VER=4/20; landing=1; prod-files=0; scope=S; deps=INT-34; writeset=three-repos-docs-plan-long-plan-status; release=no-release; split-from=N/A; exception=N/A`

---

## 測試矩陣

| 類別 | 必須覆蓋 | Target / command |
|---|---|---|
| 分域零殘留守衛 | 三倉大小寫不敏感零舊 Orion/Bellatrix/mock CI 殘留、精確保護歷史 migration、放行 `ORION_ALLOW_CONTAINER_BRIDGE=1` 橋接 Compose | `bash ../mega2/scripts/check-no-legacy-orion.sh --self-test && bash ../mega2/scripts/check-no-legacy-orion.sh`、`bash scripts/deploy/check-orion2-hygiene.sh --self-test && bash scripts/deploy/check-orion2-hygiene.sh`、`INT-04`/`INT-17`/`INT-20`/`INT-23` `rg -ni` 守衛 |
| `orion2` 契約 | `TaskSourceRef`、`TaskCancelResponse`/`WsMessage::Cancel`、`TaskSummaryItem`/`TaskListResponse`+cursor、`WorkerSessionListResponse`、OpenAPI/Schema snapshot 與負向拒絕 | `cargo test -p orion-contracts --test wire_fixtures`、`--test schema_snapshot`、`--test rejection_cases` |
| `orion2` 數據、鎖序、命名空間與 Outbox | `0003`/`0004` 非空庫前向升級、`tasks.idempotency_namespace` 同字串雙提交隔離、全域行鎖偏序與 `cancel_task` `Barrier` 並發、單調 `lease_epoch` 全 4 項轉換 fencing、`aborted` 重播、`claim_expired_ci_intents`（`'reserved'`＋`'mega2_pending'`）與持久 outbox | `cargo test -p orion-db --test migrate -- --ignored`、`--test source_binding -- --ignored`、`--test cancel_and_lock_order -- --ignored`、`--test ci_generation_and_outbox -- --ignored` |
| `orion2` 控制面與代理 | 來源綁定、列表、取消/`stale_lease`、Worker 狀態、命名空間對齊複合鍵＋`lease_epoch` 過期持有者攔截＋嚴格 `PENDING` 回應核驗＋跨 head `A -> B -> 墓碑 -> A -> 遲來 PENDING` 屏障＋`reserved` 崩潰無重送恢復、持久 outbox 交付工作器、分離之 `storage-events` 與 `cl-webhooks` (V2) 入站、`check-proxy.py` | `cargo test -p orion-server --test task_source_binding -- --ignored`、`--test task_cancel -- --ignored`、`--test task_list_query -- --ignored`、`--test worker_status_list -- --ignored`、`--test mega2_first_intent_linearization -- --ignored`、`--test mega2_outbox_delivery -- --ignored`、`--test mega2_storage_events_ingress -- --ignored`、`--test mega2_cl_webhooks_ingress -- --ignored`、`python3 scripts/deploy/check-proxy.py`、`bash scripts/ci/run-integration.sh` |
| `staging-worker` 驗證器 | 對齊 `WK-07` 之兩段 Libra argv 拉碼（含淺歷史外舊 commit 回退）、`setpgid`+`ESRCH` 停妥取消與可選 `--upload-artifact` | `cargo test -p orion-test-support`、`cargo build -p orion-test-support --bin staging-worker` |
| `mega2` 權威 CI、B3 合併與雙事件 | `check_result.ci_generation`＋`ci_aborted_generations` 遷移、`PUT /checks/ci` 結構化回應 DTO（跨 head 撤銷屏障不依賴 `cl.to_hash`、`PUT(pending)` 命中終態/墓碑回 `409`、禁空列/`INVALIDATED` 寫 `passed`）、`run_checks` 隔離、head 原位 `INVALIDATED`（`A -> B -> A`）、Merge Box＋入隊檢查、B3 `enabled`-gated 重驗＋head 綁定＋`Barrier` 並發、`update_existing_cl`/`update_branch` 雙分支派發、Webhook V2 `60s` 總 deadline（可控時鐘＋慢 DNS/慢回應）與 golden vector、雙傳輸器 DNS pinning | `cargo test --manifest-path ../mega2/Cargo.toml ci_check_result_metadata`、`ci_status_write`、`ci_write_isolation_and_invalidation`、`ci_merge_box_and_precheck`、`b3_allows_merge_without_ci_when_ci_checks_disabled`、`b3_rejects_`、`b3_concurrent_with_head_update_and_ci_write`、`validate_storage_events_target_url`、`storage_event_transport`、`review_push_webhook_dispatch`、`update_branch_webhook_dispatch_and_recovery`、`webhook_v2_signature`、`webhook_private_pinning`、`test_load_str_rejects_removed_orion_sections`、以及真全量 `cargo test --manifest-path ../mega2/Cargo.toml` |
| `megaui` BFF、CSRF、SSE 與單路由介面 | HS256 JWT（60s）、`./services/orion2` 匯出與 `lint:deps`、瀏覽器端穩定 `Idempotency-Key`＋BFF 缺鍵 `400 IDEMPOTENCY_KEY_REQUIRED`（回應遺失重送沿用原鍵 E2E）、唯讀/寫入 BFF、同源 `Origin` CSRF `403`、權威 PG 2s 逾時 fail-closed SSE（`<= 18s`）、CL checks 切換與 `checksView` 零殘留、Builds 總覽/詳情/Home/Code UI | `pnpm --dir ../megaui test`（根目錄 `vitest run` 覆蓋 `packages/engine`/`packages/ui`/`apps/web`）、`pnpm --dir ../megaui lint:deps`、`pnpm --dir ../megaui turbo run typecheck build lint`、Playwright `workspace-cl-files`/`workspace-builds`/`workspace-build-detail`/`workspace-home`/`workspace-code` |
| 隔離橋接雙模式全鏈路＋Playwright 單一編排 | `trinity-up/down.sh --mode review\|trunk` 四條容器內探測、`trinity-smoke.sh --self-test-run-id`（42/43 邊界）、`trinity-smoke.sh --with-e2e`（Stage 1 正向＋線性化/`A -> B -> A`＋認證簽章負向＋Live Playwright → Stage 2 Trunk → 外層 `trap` 雙清理零殘留） | `bash scripts/deploy/trinity-smoke.sh --self-test-run-id`、`RUN_ID=int34-e2e bash scripts/deploy/trinity-smoke.sh --with-e2e` |

執行階段只跑與本卡相關的行；`REL-INT-01`（`INT-43`）、`REL-INT-02`（`INT-44`）與收口前須跑對應具名非零通過測試與真全量門。

## 追溯表

| 任務 | 來源/證據 | 落點倉庫與目錄 | 文檔 | 指定測試 |
|---|---|---|---|---|
| INT-01 | GAP-01 (`mega2/src/api/api_doc.rs:25`, `authz_write_points_guard.sh:68-69`, `m20260912_000100_drop_orion_build_tables.rs:1`) | `mega2/src/`、`mega2/scripts/` | N/A | `check-no-legacy-orion.sh --self-test`、`authz_write_points_guard.sh`、`rejects_removed_orion_sections` |
| INT-02 | GAP-01 (`mega2/docs/plan/plan-long.md:1406-1503`, `vault.md:652`, `augmentcode.md:151-153`) | `mega2/docs/` | `mega2/docs/` | `rg -ni` 零命中與連結檢查 |
| INT-03 | GAP-02 (`orion2/deploy/orion-server.env.example:2`, `plan-long.md:5,25-32`) | `orion2/deploy/`、`orion2/scripts/deploy/`、`orion2/docs/plan/` | `plan-long.md` | `check-orion2-hygiene.sh --self-test`、`check-proxy.py`、`orion-contracts` |
| INT-04 | GAP-03 (`megaui/apps/web/tests/e2e/workspace-cl-files.spec.ts:86`, `packages/engine/README.md:57,189`) | `megaui/apps/web/tests/`、`megaui/packages/engine/` | `megaui/packages/engine/README.md` | `rg -ni` 零命中、`pnpm --dir ../megaui test packages/engine` |
| INT-05 | GAP-04 (`DEFER-BCP-01`, `ADR-INT-03`, `Worker 計劃 DEP-WK-01`) | `orion2/crates/orion-contracts` | `orion2/docs/api/orion-v1.md` | `wire_fixtures`、`schema_snapshot`、`rejection_cases` |
| INT-25 | GAP-04 (`ADR-INT-03`, `Worker 計劃 DEP-WK-01`, `orion-contracts/src/ws.rs:12-80`) | `orion2/crates/orion-contracts` | `orion2/docs/api/orion-v1.md` | `wire_fixtures`、`schema_snapshot`、`rejection_cases` |
| INT-06 | GAP-04 (`0001_schema_v1.sql:20-66`, `tasks.rs`) | `orion2/crates/orion-db`、`orion2/scripts/ci/` | `orion2/docs/operations/db.md` | `migrate`、`source_binding` |
| INT-27 | GAP-04 (`leases.rs:573-605`, `target_status.rs:42-73`, `ADR-INT-03`) | `orion2/crates/orion-db`、`orion2/scripts/ci/` | `orion2/docs/operations/db.md` | `cancel_and_lock_order` |
| INT-07 | GAP-04 (`orion-server/src/http.rs:239-251`, `Worker 計劃 DEP-WK-01`) | `orion2/crates/orion-server`、`orion2/scripts/ci/` | `orion2/docs/api/orion-v1.md`（移除過渡拒絕註記） | `task_source_binding` |
| INT-08 | GAP-04 (`orion-server/src/http.rs:239-251`, `Worker 計劃 DEP-WK-01`) | `orion2/crates/orion-server`、`orion2/scripts/ci/` | `orion2/docs/operations/server.md`、`orion2/docs/api/orion-v1.md` | `task_cancel`、`check-proxy.py`、`run-integration.sh` |
| INT-40 | GAP-04 (`ADR-INT-03`, `orion-contracts/src/http.rs`) | `orion2/crates/orion-contracts` | `orion2/docs/api/orion-v1.md` | `wire_fixtures`、`schema_snapshot`、`rejection_cases` |
| INT-41 | GAP-04 (`orion-server/src/http.rs:239-251`, `INT-40`) | `orion2/crates/orion-db`、`orion2/crates/orion-server`、`orion2/scripts/ci/` | N/A（已於 `INT-40` 同步 `orion-v1.md`） | `task_list_query`、`check-proxy.py` |
| INT-26 | GAP-04 (`ADR-INT-03`, `orion-contracts/src/openapi.rs`) | `orion2/crates/orion-contracts` | `orion2/docs/api/orion-v1.md` | `wire_fixtures`、`schema_snapshot`、`rejection_cases` |
| INT-28 | GAP-04 (`orion-server/src/http.rs:239-251`, `scripts/deploy/check-proxy.py:23-57`) | `orion2/crates/orion-db`、`orion2/crates/orion-server`、`orion2/deploy/` | `orion2/docs/operations/server.md` | `worker_status_list`、`check-proxy.py` |
| INT-29 | GAP-05 (`mega2/src/callisto/check_result.rs:10-21`, `cl_storage.rs:481-497`) | `mega2/src/jupiter/migration/`、`mega2/src/callisto/` | N/A | `ci_check_result_metadata` |
| INT-09 | GAP-05 (`mega2/src/jupiter/storage/cl_storage.rs:481-497`, `cl_router.rs`) | `mega2/src/config/`、`mega2/src/api/router/`、`mega2/src/jupiter/storage/` | `mega2/config/config-review.toml` | `ci_status_write`、`rejects_removed_orion_sections` |
| INT-35 | GAP-05 (`merge_checker/mod.rs:195-217`, `code_edit/model.rs:270-278`, `branch.rs:32,131-207`) | `mega2/src/ceres/`、`mega2/src/jupiter/storage/` | N/A | `ci_write_isolation_and_invalidation`、`run_checks_fails_closed_under_trunk` |
| INT-37 | GAP-05 (`cl_router.rs:530-540`, `merge.rs:41-61,226-243`) | `mega2/src/api/router/`、`mega2/src/ceres/api_service/` | N/A | `ci_merge_box_and_precheck` |
| INT-48 | GAP-05 (`push_queue_service.rs:3281-3439`, `merge.rs:96-145`) | `mega2/src/jupiter/service/`、`mega2/src/jupiter/storage/` | N/A | `b3_allows_merge_without_ci_when_ci_checks_disabled`、`b3_rejects_*`、`b3_concurrent_with_head_update_and_ci_write` |
| INT-36 | GAP-05, GAP-06 (`ADR-INT-04`, `0001_schema_v1.sql:34`, `tasks.rs:79,239,265`) | `orion2/crates/orion-db`、`orion2/scripts/ci/` | `orion2/docs/operations/db.md` | `migrate`、`ci_generation_and_outbox` |
| INT-12 | GAP-06 (`0001_schema_v1.sql:34`, `tasks.rs:79,239,265`, `INT-09`, `INT-36`, `INT-48`) | `orion2/crates/orion-server`、`orion2/scripts/ci/` | `orion2/docs/operations/server.md`、`orion-v1.md` | `mega2_first_intent_linearization` |
| INT-50 | GAP-06 (`ws.rs:840-873`, `INT-09`, `INT-36`, `INT-12`) | `orion2/crates/orion-server`、`orion2/scripts/ci/` | `orion2/docs/operations/server.md` | `mega2_outbox_delivery` |
| INT-43 | GAP-05, GAP-06 (`G-08`, `REL-INT-01`) | `mega2` + `orion2` 整合邊界 | `plan-status.md` | 具名 `mega2`/`orion2` CI+B3+Intent+EpochFencing+CrossHeadBarrier+Outbox 測試與兩倉真全量門 |
| INT-10 | GAP-05 (`mega2/src/config/validate.rs:1051`, `storage_event_transport.rs:217,420-455`) | `mega2/src/config/`、`mega2/src/jupiter/service/` | `mega2/docs/refactoring/storage-events.md` | `validate_storage_events_target_url`、`storage_event_transport` |
| INT-11 | GAP-06 (`storage_event_transport.rs:257-324`, `storage_event_emitter.rs:110-149`) | `orion2/crates/orion-server`、`orion2/deploy/`、`orion2/scripts/` | `orion2/docs/api/orion-v1.md`、`server.md` | `mega2_storage_events_ingress`、`check-proxy.py` |
| INT-24 | GAP-05 (`code_edit/model.rs:256-292,352-388`, `branch.rs:57-59,131-223`) | `mega2/src/ceres/code_edit/`、`mega2/src/ceres/api_service/` | N/A | `review_push_webhook_dispatch`、`update_branch_webhook_dispatch_and_recovery` |
| INT-38 | GAP-05 (`webhook_service.rs:38-45,140-165,244-287`, `ADR-INT-04`) | `mega2/src/jupiter/service/` | `mega2/docs/refactoring/storage-events.md` | `webhook_v2_signature` |
| INT-39 | GAP-05 (`webhook_service.rs:244-287`, `webhook_router.rs`, `INT-10`) | `mega2/src/jupiter/service/`、`mega2/src/api/router/`、`mega2/src/config/` | `mega2/config/config-review.toml`、`storage-events.md` | `webhook_private_pinning` |
| INT-30 | GAP-06 (`webhook_service.rs:38-68,245-287`, `INT-38`) | `orion2/crates/orion-server`、`orion2/deploy/`、`orion2/scripts/` | `orion2/docs/api/orion-v1.md`、`server.md` | `mega2_cl_webhooks_ingress`、`check-proxy.py` |
| INT-44 | GAP-05, GAP-06 (`G-08`, `REL-INT-02`) | `mega2` + `orion2` Review Webhook 邊界 | `plan-status.md` | 具名 `mega2`/`orion2` Webhook 測試、`check-proxy.py` 與兩倉真全量門 |
| INT-13 | GAP-06 (`staging-worker.rs`, `Worker 計劃 WK-07:1005`) | `orion2/crates/orion-test-support` | `orion2/docs/operations/staging.md` | `orion-test-support` 測試 |
| INT-42 | GAP-06 (`staging-worker.rs`, `INT-13`) | `orion2/crates/orion-test-support` | `orion2/docs/operations/staging.md` | `orion-test-support artifact_upload` |
| INT-14 | GAP-07 (`megaui/packages/engine/package.json:7-11`, `megaui/package.json:15-16`, `megaui/env.example:95-115`) | `megaui/packages/engine/src/services/orion2`、`megaui/packages/engine/package.json` | `megaui/env.example`、`configuration.md` | `pnpm --dir ../megaui test packages/engine/src/services/orion2/client.contract.test.ts packages/engine/src/exports.test.ts`、`lint:deps` |
| INT-15 | GAP-07 (`megaui/apps/web/lib/adapter/handlers/`, `apps/web/package.json:2`) | `megaui/apps/web/lib/adapter/` | N/A | `pnpm --dir ../megaui test apps/web/tests/contract/mega-orion-read.spec.ts` |
| INT-31 | GAP-07 (`megaui/apps/web/app/api/mega/[...segments]/route.ts:30-81`) | `megaui/apps/web/lib/adapter/` | N/A | `pnpm --dir ../megaui test apps/web/tests/contract/mega-orion-write-csrf.spec.ts` |
| INT-16 | GAP-07 (`enterprise-session.ts:112-121,188-218`, `ADR-INT-05`) | `megaui/apps/web/app/api/mega/orion/`、`megaui/apps/web/lib/adapter/orion2/` | N/A | `pnpm --dir ../megaui test apps/web/tests/contract/orion-sse.spec.ts` |
| INT-17 | GAP-03, GAP-07 (`cls/checks.ts:129-210`, `handlers/cls.ts:63-65`) | `megaui/packages/engine/src/services/cls/`、`megaui/apps/web/lib/adapter/` | `megaui/packages/engine/README.md` | `pnpm --dir ../megaui test packages/engine/src/services/cls`、`mega-content.spec.ts`、零命中守衛 |
| INT-32 | GAP-07 (`megaui/apps/web/lib/adapter/handlers/cls.ts:40-65`, `INT-31`) | `megaui/apps/web/lib/adapter/` | N/A | `pnpm --dir ../megaui test apps/web/tests/contract/mega-cl-checks-trigger.spec.ts` |
| INT-18 | GAP-07 (`checks/page.tsx:1-172`, `locales/en.ts:1821-1858`, `megaui/AGENTS.md:64`) | `megaui/apps/web/app/[lang]/workspace/cls/`、`components/` | `catalog/workspace-cl-files.md`、`TEST-CATALOG.md` | `pnpm --dir ../megaui test apps/web/tests/unit/orion-log-viewer.test.tsx`、`workspace-cl-files.spec.ts` |
| INT-19 | GAP-07 (`megaui/packages/ui/src/shell/nav-config.ts:11-42`, `nav-config.test.ts:17-22`, `megaui/AGENTS.md:64`) | `megaui/apps/web/app/[lang]/workspace/builds/`、`packages/ui/` | `catalog/workspace-builds.md`、`TEST-CATALOG.md` | `pnpm --dir ../megaui test packages/ui/src/shell/nav-config.test.ts packages/ui/src/query/keys.test.ts`、`workspace-builds.spec.ts` |
| INT-47 | GAP-07 (`INT-18`, `INT-19`, `megaui/AGENTS.md:64`) | `megaui/apps/web/app/[lang]/workspace/builds/[taskId]/` | `catalog/workspace-build-detail.md`、`TEST-CATALOG.md` | `workspace-build-detail.spec.ts` |
| INT-20 | GAP-03 (`home.ts:5,144`, `mappers.ts:89-101`) | `megaui/apps/web/lib/adapter/`、`packages/engine/src/services/mega2/` | N/A | `mappers.test.ts`、`home-ci.spec.ts`、`workspace-home/code.spec.ts` |
| INT-21 | GAP-08 (`Worker 計劃 WK-19`, `ADR-INT-06`) | `orion2/deploy/` | N/A | `docker compose config`、`check-orion2-hygiene.sh`、`check-proxy.py` |
| INT-33 | GAP-08 (`common.sh:37-58`, `gen-test-ca.sh`, `INT-21`) | `orion2/scripts/deploy/` | `orion2/docs/operations/trinity-local.md` | `trinity-up.sh --mode review|trunk` / `trinity-down.sh` |
| INT-22 | GAP-08 (`common.sh:42`, `INT-33`, `ADR-INT-04`, `ADR-INT-06`) | `orion2/scripts/deploy/` | N/A | `trinity-smoke.sh --self-test-run-id`、`trinity-smoke.sh --review-only` |
| INT-46 | GAP-08 (`ADR-INT-04`, `INT-22`) | `orion2/scripts/deploy/` | N/A | `trinity-smoke.sh --review-only` |
| INT-49 | GAP-08 (`ADR-INT-04`, `INT-46`) | `orion2/scripts/deploy/` | N/A | `trinity-smoke.sh --review-only` |
| INT-45 | GAP-08 (`storage_event_emitter.rs:110-149`, `INT-22`) | `orion2/scripts/deploy/` | N/A | `trinity-smoke.sh --backend-only`、`run-integration.sh` |
| INT-34 | GAP-08 (`megaui/playwright.config.ts:11-35`, `TEST-CATALOG.md:33`, `megaui/AGENTS.md:64`, `INT-22`, `INT-45`) | `megaui/playwright*.config.ts`、`megaui/apps/web/tests/e2e/`、`orion2/scripts/deploy/` | `catalog/trinity-orion-live.md`、`TEST-CATALOG.md` | `playwright test --list` 排除、`playwright.trinity-live.config.ts` fail-closed、`trinity-smoke.sh --with-e2e` |
| INT-23 | 收口 (`plan-template.md:29-31,471-478`, `Worker 計劃:86`) | 三倉 `docs/` | `plan-long.md`、`plan-status.md` | 跨三倉分域零殘留聚合守衛 |

## 里程碑驗收與回滾

| 里程碑 | 完成條件 | 發布/證據 | 回滾或前滾 |
|---|---|---|---|
| M0：分域殘留清零 | `INT-01`～`INT-04` 全部 `done/complete` | 三倉分域守衛（含 `--self-test`）與既有測試全綠 | 單卡 `revert` |
| M1A：`DEP-WK-01` 解鎖里程碑 | `INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08` 全部 `done/complete` | `orion-contracts` `wire_fixtures`/`schema_snapshot`、`orion-db` 鎖序與 `orion-server` `run-integration.sh` 全綠 | `INT-06` `forward-only`，其餘單卡 `revert` |
| M1B：`orion2` 列表與 Worker 狀態 API | `INT-40`、`INT-41`、`INT-26`、`INT-28` 完成 | `task_list_query`、`worker_status_list`、`check-proxy.py` 全綠 | 單卡 `revert` |
| M2A：`REL-INT-01` 複合鍵 Mega2-First、`ABORTED` 墓碑與 B3 閘門發布 | `INT-29`、`INT-09`、`INT-35`、`INT-37`、`INT-48`、`INT-36`、`INT-12`、`INT-50` → `INT-43`（`release`）完成 | `INT-43` 全部具名非零通過測試與兩倉真全量門全綠 | `INT-29`/`INT-36` `forward-only`，其餘維持預設關閉逆序 `revert` |
| M2B/2C/2D：雙事件通道（`REL-INT-02`）與拉碼驗證器 | `INT-10`、`INT-11`、`INT-24`、`INT-38`、`INT-39`、`INT-30` → `INT-44`（`release`）、`INT-13`、`INT-42` 完成 | `INT-44` 具名測試、共享 V2 golden vector、`60s` deadline 測試、`orion-test-support` 與兩倉真全量門全綠 | 單卡或按 `REL-INT-02` 逆序 `revert` |
| M3：`megaui` BFF、CSRF、限時 SSE 與單路由介面 | `INT-14`、`INT-15`、`INT-31`、`INT-16`、`INT-17`、`INT-32`、`INT-18`、`INT-19`、`INT-47`、`INT-20` 完成 | `megaui` typecheck/build/lint + Vitest + stub E2E 全綠 | 單卡 `revert` |
| M4：隔離橋接雙模式單一編排 E2E 與收口 | `INT-21`、`INT-33`、`INT-22`、`INT-46`、`INT-49`、`INT-45`、`INT-34`、`INT-23` 完成（前提 `DEP-INT-03` = `WK-19` 已落地） | `trinity-smoke.sh --self-test-run-id`、`--with-e2e`＋分域零殘留複驗全綠 | 獨立聯調配置 `revert` |

### 故障恢復矩陣

| 故障點 | 可接受殘留 | 恢復動作 | 禁止結果 |
|---|---|---|---|
| 同環境 `create_task` 與 `webhook_cl`/`storage_event` 使用相同鍵字串，或瀏覽器回應遺失重送 | 各命名空間獨立 `(task_id, attempt_id, G)` | `tasks` 唯一鍵升級為 `(environment_id, idempotency_namespace, idempotency_key)` 端到端對齊複合 intent 鍵；瀏覽器生成並保留原 `Idempotency-Key`（BFF 缺鍵回 `400` 絕不自生成）；`committed` 零呼叫 Mega2、`aborted` 重播原錯 | 跨環境／跨命名空間碰撞、瀏覽器重送換鍵重複建置或產生無主世代 |
| 舊持有者 (`epoch=1`) 暫停逾租約，新持有者 (`epoch=2`) 接管後舊持有者恢復並嘗試 `mark`/`commit`/`abort`/`release` | 僅 `epoch=2` 繼續完成操作 | `ci_attempt_intents` 全 4 項轉換原子驗證 `(lease_owner, lease_epoch, lease_expires_at > now())`；舊持有者全回 `StaleIntentLease` 零寫入零 outbox | 過期持有者誤撤銷新持有者之有效操作或送出錯誤墓碑 |
| `PENDING(G, A)` 延遲在途，期間 CL 切至 `B` 或 `[ci_checks]` 暫時關閉，`ABORTED(G, A)` 抵達後切回 `A`／重啟，隨後遲到 `PENDING(G, A)` 抵達 | `ci_aborted_generations(cl_link, G)` 永久留存，`B` 狀態不受污染 | `INT-09` 關閉固定回 `503 ci_checks_disabled`、CL 缺失回 `404 cl_not_found`；`PUT(aborted)` 無視 `cl.to_hash`/`cl.status` 落盤 `ci_aborted_generations`；`INT-50` 遇 `503 ci_checks_disabled` 與通用 `404` 一律保留重試直到落盤；遲來 `PENDING` 先查屏障回 `409 generation_aborted` | 墓碑因 `stale_commit` 或誤判 `404` 被丟棄、遲來 `PENDING` 復活、或 `already_terminal` 誤當成功 |
| Mega2 已提交 `PENDING`，`orion-server` 於 `'reserved'` 或 `mark_ci_intent_mega2_pending` 後、DB 提交前崩潰且客戶端不再重送 | 暫態 `'reserved'`/`'mega2_pending'`（最長 15s 租約後由協調器接管 `epoch+1`） | 背景協調器以 `(reconciler_owner, epoch + 1)` 同時處理逾期 `'reserved'` 與 `'mega2_pending'`：若無 attempt 則於 60s 預算內重送冪等 `PUT(G, pending)` 確認 `200 PENDING` 後依 `request_payload_json` 提交（遇 `409`/永久錯誤/超預算原子撤銷並落盤屏障；遇 `5xx`/逾時釋租約下輪重試） | Mega2 永久停在無對應 attempt 之 `PENDING` |
| `A (gen=11)` 執行中 CL 經歷 `A -> B -> A`，舊 A `PASSED` 回呼在新 A 註冊前抵達 | `check_result` 原位保持 `status = INVALIDATED` 與 `ci_generation = 11` 高水位 | `INT-35` 原位設 `INVALIDATED` 保留高水位；`INT-09` 嚴禁於空列或 `INVALIDATED` 直接寫一般終態（回 `409 not_registered`）；B3 拒併直到新 A 註冊 `gen=12 PENDING` 並通過 | 遲來舊 A `PASSED` 重新寫入並放行合併 |
| `mega2 PENDING` 成功後 `orion-db` 提交遇到回應遺失（實際已 `COMMIT`）或暫時連線中斷 | `mega2` 保持 `PENDING`（fail-closed）直至協調判定 | 絕不盲目撤銷：先以複合鍵重查（已 `'committed'` 直接回 `200`/`201`）；僅於 `abort_ci_intent_if_uncommitted` 原子確認未提交並鎖 `'aborted'` 方排程 `ABORTED` 墓碑 | 對已提交執行中的 attempt 誤發 `FAILED`/`ABORTED` |
| CL 入隊合併後、B3 實際落地前 head 推進至 B 或新重試開始 `PENDING`（含重啟切 `enabled=true`） | 佇列任務標 `MergeFailure`，main ref 未變更 | B3 事務鎖 `mega_cl FOR UPDATE` 驗 `cl.to_hash == row.new_id`；`ci_checks.enabled == true` 時鎖 `check_result FOR UPDATE` 重驗當前 `PASSED`；`enabled == false` 維持既有非 CI 合併 | 未驗證新 head 落地、預設關閉誤阻斷既有合併或 `40P01` 死鎖 |
| `update_existing_cl` 或 `update_branch` 推進 head 後 Webhook 達 `60s` 總 deadline 或 3 次重試全敗 | 新 head 已提交、`CiStatus` 原位 `INVALIDATED`、`mega_webhook_delivery` 記失敗審計 | 到達 `60s` 總 deadline 立即停止投遞；CL 維持 fail-closed 拒併，由 `INT-32` 手動觸發或受權 `orion2 POST /v1/tasks` 對最新 `new_head` 恢復 | 回滾已提交 push/branch update、送出逾時請求或誤放行舊 `PASSED` |
| 任務取消與 `complete`/`output`/`target_status`/`expire_leases` 並發，或 WS 推送失敗 | 已取消前 chunk 保留 | `orion-db` 全域行鎖偏序消除反序，`tasks FOR UPDATE` 提交為唯一線性化點；取消先提交則舊 `lease_id` 寫幀必回 `stale_lease` | PostgreSQL 死鎖或已取消任務被改寫為 `succeeded`/`failed` |
| `megaui` 收到缺/跨站 `Origin` 寫入，或 SSE 期間撤權/PG 查詢逾時（`> 2s`） | SSE 最多單週期＋逾時內舊日誌（`<= 18s`） | 寫入回 `403 CSRF_ORIGIN_REJECTED`；SSE 權威複查失敗/逾時/異常一律 fail-closed 立即中止上下游串流；600s 正常切斷發 `retry:` 帶 `Last-Event-ID` 續傳 | 跨站偽造操作、查詢掛起無限放行或遺漏日誌 |
| 雙模式編排輸入 43～49 字元父 `RUN_ID` | 無任何容器啟動 | `trinity-smoke.sh` 啟動前校驗 `^[a-z0-9][a-z0-9-]{0,41}$`（`<= 42`）失敗立即非零退出 | 啟動中途因非法子 ID 中斷並留下孤兒容器 |

## 風險登記

| 風險 | 影響 | 緩解 | 任務 |
|---|---|---|---|
| 跨倉協議半切換（`mega2` 與 `orion2` CI 狀態、墓碑 DTO 或 Review V2 簽章不一致） | 高 | 依 `G-08` 設 `REL-INT-01`（`INT-43`）與 `REL-INT-02`（`INT-44`）`Task type = release` 發布點，凍結全狀態非空 JSON DTO，兩端預設關閉並以具名非零測試＋兩倉真全量門守門 | INT-29、INT-09、INT-35、INT-37、INT-48、INT-36、INT-12、INT-50、INT-43、INT-24、INT-38、INT-39、INT-30、INT-44 |
| `mega2` B3 合併、head 更新與外部 CI 寫入並發產生死鎖或 `A -> B -> A` 重放 | 高 | 全 `mega2` 統一 `mega_cl FOR UPDATE -> check_result FOR UPDATE` 鎖序、原位 `INVALIDATED` 保留高水位、終態禁寫無註冊列，以 `Barrier` 與 `A -> B -> A` 測試驗證 | INT-09、INT-35、INT-48 |
| `mega2` 雙傳輸器放開私網白名單引發 SSRF、DNS rebinding 或慢 DNS 耗盡驗簽視窗 | 高 | 預設關閉、禁通配/link-local/metadata、全 IP 核驗＋每請求 IP-pinned `reqwest::Client`＋`60s` 全程總 deadline（可控時鐘與慢 DNS 測試） | INT-10、INT-38、INT-39 |
| `INT-21`～`INT-34` 依賴 `plan-20261120-worker-runner.md` `WK-19` 尚未落地 | 中 | 顯式登記 `DEP-INT-03`；Phase 0～4 不受阻塞（且 Phase 1A 6 卡先行解鎖 `DEP-WK-01`），`INT-21` 起在 `WK-19` 完成前誠實標 `blocked` | INT-08、INT-21、INT-33 |
| 兩份計劃共用 `orion2` 檔案或本機 Compose 埠/專案名衝突 | 中 | 跨計劃 `ER-12` 串行窗口、父 `RUN_ID <= 42`/子 `<= 49` 校驗、非重疊預設埠與分域 `check-orion2-hygiene.sh` | INT-03、INT-21、INT-33、INT-22、INT-46、INT-49、INT-45、INT-23 |

## 性能與容量摘要

| 操作 | 單次成本 | 累積成本 | 預算/上限 | 驗證 |
|---|---|---|---|---|
| `GET /v1/tasks` / `GET /v1/workers/status` | `O(limit)` 索引掃描 | 有界分頁 | `limit` 預設 50，硬上限 100 | `INT-06`、`INT-41`、`INT-28` |
| `orion2` → `mega2` 複合鍵 `ci_attempt_intents`＋Mega2-First＋Outbox | 1 次單行複合鍵鎖 + 1 次 HTTP PUT | 有界併發 8 | 同步註冊逾時 5s；協調器租約 15s/預算 60s；outbox 退避上限 30s | `INT-36`、`INT-12`、`INT-50` |
| `mega2` B3 合併事務 `CiStatus` 重驗 | 主鍵鎖定 2 行（`mega_cl` + `check_result`） | 純本地 PG，零網路 I/O | `O(1)` 毫秒級 | `INT-48` |
| `mega2` Review Webhook 投遞（`INT-38`/`INT-39`） | 單嘗試上限 `min(10s, remaining)` | 最多 3 次嘗試 | 全程總 deadline `60s << 300s`（含 DNS/連線/讀取/排程） | `INT-38`、`INT-39` |
| `POST /v1/integrations/mega2/{storage-events,cl-webhooks}` | 1 次 HMAC + 1 次冪等事務 | 受 `pending cap = 100/env` 節流 | body 上限 65536 bytes，時間窗 ±300s | `INT-11`、`INT-30` |
| `megaui` SSE 日誌代理 | 流式轉發，零整檔快取 | 每連線 1 上游 stream | 每 15s 權威 PG 複查（2s 逾時 fail-closed，上界 `<= 18s`），600s 平滑重連 | `INT-16` |
| `megaui` `Home`/`Code` CI 摘要 | 最多 1 次有界 `listTasks` | 不阻塞主文渲染 | 單次逾時 2s | `INT-20` |

## 兼容與文檔收口

- [ ] `orion2/docs/api/orion-v1.md` 與 OpenAPI / JSON Schema snapshots 已同步。
- [ ] `orion2/docs/operations/{server,db,staging,trinity-local}.md` 與 `orion2/scripts/deploy/check-proxy.py` 已同步。
- [ ] `mega2/docs/plan/plan-long.md`、`mega2/docs/refactoring/{storage-events,vault,augmentcode}.md` 與 `mega2/config/config-review.toml` 已同步。
- [ ] `megaui/env.example`、`megaui/docs/configuration.md`、`megaui/packages/engine/README.md`、`megaui/apps/web/tests/e2e/catalog/{workspace-cl-files,workspace-builds,workspace-build-detail,trinity-orion-live}.md` 與 `megaui/apps/web/tests/e2e/TEST-CATALOG.md` 已同步。
- [ ] `orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md` 與 `orion2/docs/plan/plan-20261120-worker-runner.md`（`DEP-WK-01` 精確 6 卡集）已同步。
- [ ] 三倉 `.gitignore` 與 `.libraignore` 無新增差異。

## Codex review log

Result 只允許 `PASS` 或 `FAIL`。

| Round | Scope | Result | P0/P1 | P2 處置 | Evidence |
|---|---|---|---|---|---|
| R1 | 初稿（23 卡 `INT-01`～`INT-23`）對照已終審之 `plan-20261120-worker-runner.md`（R28 `PASS`）、`plan-status.md` 與三倉實碼審查 | `FAIL` | P0×0；P1×11（雙事件不相容、單一 push 模式矛盾、`check_result` 缺元資料與防舊覆新、三倉 Compose 網路/CA、SSRF DNS pinning、守衛大小寫/歷史 migration、Worker 計劃協調、DTO/相容矩陣、`orion-db` 行鎖反序、BFF CSRF/SSE、`G-03`/`G-04`/`G-08` 寫集） | P2×3（兩段 Libra＋停妥取消、`check-proxy.py`＋`@megaui/web`、更新 Worker 計劃關係） | Codex `gpt-6.1-terra` R1（2026-11-21 01:27:28 UTC）；於 2026-11-21 01:45:51 UTC 修訂為 32 卡 |
| R2 | 32 卡修訂版（`INT-01`～`INT-32`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×6（Review push `update_existing_cl` 漏 `ClUpdated`、終態 `occurred_at` 排序競態、Merge Box/閘門缺 `commit_id == cl.to_hash`、`run_checks` 覆蓋 `CiStatus`、`ADR-INT-04` 簽章公式誤代入日期、雙模式與 Playwright 生命週期） | P2×4（舊 commit 全量 fetch、SSE 2s 查詢逾時、`DEP-WK-01` 6 卡同步、拆出 `INT-33`/`INT-34`/`INT-35`） | Codex `gpt-6.1-terra` R2（2026-11-21 01:48:36 UTC）；於 2026-11-21 02:03:26 UTC 修訂為 35 卡 |
| R3 | 35 卡修訂版（`INT-01`～`INT-35`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×4（同 head 重試未終態窗口、B3 原子重驗與 head 綁定、`update_branch` 雙分支派發與恢復、獨立謂詞粒度與 `G-08` 家族發布點） | P2×2（`branch.rs` 納入寫集、凍結父 `RUN_ID <= 42` 與子 `<= 49` 邊界） | Codex `gpt-6.1-terra` R3（2026-11-21 02:05:52 UTC）；於 2026-11-21 02:22:47 UTC 修訂為 45 卡 |
| R4 | 45 卡修訂版（`INT-01`～`INT-45`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×3（先 Orion 後 Mega2 跨庫合併窗口、B3 預設關閉與開關切換語義、`INT-22`/`INT-19`/`INT-37` 粒度） | P2×3（`plan-status.md` `DEFER-INT-03`/`DEFER-BCP-01`、`INT-43`/`INT-44` 具名非零計數與真全量門、移除無入口延遲重送承諾） | Codex `gpt-6.1-terra` R4（2026-11-21 02:25:28 UTC）；於 2026-11-21 02:37:09 UTC 修訂為 48 卡 |
| R5 | 48 卡修訂版（`INT-01`～`INT-48`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×4（重送無主世代、`A -> B -> A` 舊終態、不確定 DB 提交盲目補償、`INT-46` 謂詞數） | P2×2（全狀態非空 DTO、`INT-38` 60s 全程總 deadline） | Codex `gpt-6.1-terra` R5（2026-11-21 02:39:37 UTC）；於 2026-11-21 02:50:11 UTC 修訂為 50 卡 |
| R6 | 50 卡修訂版（`INT-01`～`INT-50`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×4（`reserved` 崩潰無重送恢復、補償早於延遲 `PENDING` 殘留、扁平 `op_key` 缺多環境隔離、retry 誤用可變 `attempt_count`） | P2×1（`aborted` 持久終態重播） | Codex `gpt-6.1-terra` R6（2026-11-21 02:52:31 UTC）；於 2026-11-21 03:01:39 UTC 修訂完成（維持 50 卡） |
| R7 | 50 卡修訂版（`INT-01`～`INT-50`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×4（跨 head 丟棄墓碑、`lease_epoch` 未覆蓋全轉換、`tasks` 命名空間未對齊、`PUT(pending)` 將 `already_terminal` 回 `200`） | P2×1（移除 BFF 缺鍵自生成改 `400 IDEMPOTENCY_KEY_REQUIRED`＋瀏覽器穩定鍵） | Codex `gpt-6.1-terra` R7（2026-11-21 03:03:59 UTC）；於 2026-11-21 03:14:26 UTC 修訂完成（維持 50 卡） |
| R8 | 50 卡修訂版（`INT-01`～`INT-50`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `FAIL` | P0×0；P1×2（`404` 混淆端點關閉與 CL 缺失、協調器 `'mega2_pending'` 缺恢復分支） | P2×2（CL 觸發綁定 `{ idempotencyKey, commitSha }`、統一全 4 項 `lease_expires_at > now()`） | Codex `gpt-6.1-terra` R8（2026-11-21 03:16:28 UTC）；於 2026-11-21 03:20:50 UTC 修訂完成（維持 50 卡） |
| R9 | 50 卡修訂版（`INT-01`～`INT-50`）與 `plan-status.md`、`plan-20261120-worker-runner.md` 及三倉實碼複審 | `PASS` | P0×0；P1×0（R8 全部 2 項 P1 完全閉環） | P2×3（CL 觸發強推重播、`running`/`cancelled` 凍結、持久化 `recovery_deadline_at`） | Codex `gpt-6.1-terra` R9（2026-11-21 03:23:01 UTC，`VERDICT: PASS`）；於 2026-11-21 03:27:27 UTC 修訂 P2 |
| R10 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R9 P2 收口與三倉實碼複審 | `FAIL` | P0×0；P1×0（零 P0/P1） | P2×4（遷移後新增 `GET /v1/tasks/idempotency/{key}` 覆蓋在途與 attempt 1、統一 `CANCELLED` 與 `aborted`） | Codex `gpt-6.1-terra` R10（2026-11-21 03:29:31 UTC）；於 2026-11-21 03:33:22 UTC 修訂 |
| R11 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R10 4 項 P2 收口複審 | `FAIL` | P0×0；P1×0（零 P0/P1；R10 P2-2/3/4 全數閉環） | P2×1（`INT-32` Step B 二次權威重查＋統一無歧義 DTO） | Codex `gpt-6.1-terra` R11（2026-11-21 03:35:01 UTC）；於 2026-11-21 03:36:54 UTC 修訂 |
| R12 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R11 唯一 P2 複審 | `FAIL` | P0×0；P1×0（零 P0/P1；二次重查與無歧義 DTO 已閉環） | P2×1（對齊 `INT-32` 併發雙 `404` 與 `INT-12` 在途租約 `503` 語義） | Codex `gpt-6.1-terra` R12（2026-11-21 03:38:32 UTC）；於 2026-11-21 03:40:19 UTC 修訂 |
| R13 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R12 唯一 P2 複審 | `FAIL` | P0×0；P1×0（零 P0/P1） | P2×1（凍結 `INT-12` `503 intent_in_flight` → `INT-14` → `INT-32` 跨服務契約） | Codex `gpt-6.1-terra` R13（2026-11-21 03:41:41 UTC）；於 2026-11-21 03:43:44 UTC 修訂 |
| R14 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R13 跨服務 `503` 契約複審 | `FAIL` | P0×0；P1×1（`404` 簡寫 JSON 與 `ErrorEnvelope` 衝突） | P2×1（`INT-14` 明列兩種 `503`＋`404` 測試、`INT-32` 貫穿真實分類器） | Codex `gpt-6.1-terra` R14（2026-11-21 03:45:21 UTC）；於 2026-11-21 03:47:31 UTC 修訂 |
| R15 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R14 1 P1 + 1 P2 複審 | `FAIL` | P0×0；P1×2（`@megaui/{engine,ui}` 無 `test` script、`packages/engine/package.json` 缺 `./services/orion2` 匯出） | P2×0 | Codex `gpt-6.1-terra` R15（2026-11-21 03:49:28 UTC）；於 2026-11-21 03:53:44 UTC 修訂 |
| R16 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R15 2 項 P1 複審 | `FAIL` | P0×0；P1×1（`INT-19` 寫入集漏列 `nav-config.test.ts`） | P2×1（`INT-18`/`19`/`47`/`34` 補 `catalog/<spec>.md`） | Codex `gpt-6.1-terra` R16（2026-11-21 03:56:02 UTC）；於 2026-11-21 03:58:27 UTC 修訂 |
| R17 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R16 1 P1 + 1 P2 複審 | `FAIL` | P0×0；P1×1（`INT-34` 未於 `megaui/playwright.config.ts` 排除 live spec 且未定義獨立 live 設定檔） | P2×1（`INT-18` 追溯表文檔欄同步） | Codex `gpt-6.1-terra` R17（2026-11-21 04:00:18 UTC）；於 2026-11-21 04:01:49 UTC 修訂 |
| R18 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R17 1 P1 + 1 P2 複審 | `FAIL` | P0×0；P1×1（`INT-34` 兩條 Playwright 驗證門未檢 `--list` 退出碼且缺環境測試接受任意非零退出未斷言錯誤碼與零 skipped） | P2×2（`INT-34` Deliverables 補列預設設定檔、修正 R17 修訂紀錄） | Codex `gpt-6.1-terra` R18（2026-11-21 04:03:20 UTC）；於 2026-11-21 04:08:00 UTC 修訂 |
| R19 | 50 卡修訂版（`INT-01`～`INT-50`）針對 R18 1 P1 + 2 P2 複審 | `FAIL` | P0×0；P1×1（`INT-34` VER #1 同時使用 `pipefail` 與 `printf \| rg -q`，長輸出觸發 SIGPIPE 時可能誤判） | P2×0（R18 缺環境 JSON 驗證、`Deliverables` 與修訂紀錄全數閉環） | Codex `gpt-6.1-terra` R19（2026-11-21 04:09:19 UTC）；於 2026-11-21 04:10:27 UTC 改用 here-string 與顯式退出碼分流，交付 R20 終審確認 |
| R20 | 50 卡最終修訂版（`INT-01`～`INT-50`）與 `plan-20261120-worker-runner.md`（R28 `PASS`）、`plan-status.md` 及三倉實碼最終複審 | `PASS` | P0×0；P1×0（R19 唯一 P1 完全閉環，here-string＋退出碼 `0`/`1`/error 分流、50 卡與狀態表逐卡依賴無差異、`DEP-WK-01` 精確 6 卡與 `DEP-INT-03 = WK-19` 完全一致） | P2×0（全部 P2 歸零） | Codex `gpt-6.1-terra` R20（2026-11-21 04:11:58 UTC，`VERDICT: PASS — P0：0 / P1：0 / P2：0`）；於 2026-11-21 04:12:12 UTC 登記終審紀錄 |

## 非目標與延後項

| ID | 延後內容 | 原因 | 重啟條件 | 承接位置 |
|---|---|---|---|---|
| DEFER-INT-01 | 正式容器化 Buck2 Runner 執行引擎、CoW 快取隔離與宿主機防逃逸加固 | 本計劃聚焦三倉整合契約與閉環（以 `staging-worker` 驗證協議）；容器化測試部署子集（`orion-worker` + `scorpiofs` + `buck2`）已由 `plan-20261120-worker-runner.md`（`WK-01`～`WK-38`）獨立承接，生產級宿主機加固續留 `DEFER-WK-02`/`06`/`08` | Phase 1A 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）落地即解鎖 `DEP-WK-01` | `orion2/docs/plan/plan-20261120-worker-runner.md`（`PT-05` 容器化測試子集）及 `plan-long.md` `PT-08` |
| DEFER-INT-02 | VM Image Catalog HTTP / S3 presign 與 `orion-scheduler` / KVM / 互動式 Terminal | 屬宿主機虛擬化與調度器範疇，與三倉建置整合可解耦推進 | `PT-05` 啟動或排入宿主機排期時 | `orion2/docs/plan/plan-long.md` `PT-06`～`PT-08`、`PT-09`（Terminal 子集） |
| DEFER-INT-04 | 清理 `mega2` 歷史 Orion `m2026*` migration 檔案 | 既有遷移鏈須保持 SeaORM checksum 完整（註：原 `DEFER-INT-03` 持久 outbox 已取消延後，改納入本計劃 `INT-36`/`INT-12`/`INT-50`/`INT-43` 待執行） | `mega2` 決定重建全新 baseline migration 時 | `mega2` 獨立維護計劃 |

## 實施證據匯總

新計劃的運行證據只寫在這裡。成稿時僅保留表頭。

| 時間 | 任務 | 命令或 CI | 結果 | 備註 |
|---|---|---|---|---|
| 2026-11-21 10:03:35 UTC | INT-05 | `cargo test -p orion-contracts --test wire_fixtures` (5 passed); `--test schema_snapshot` (7 passed); `--test rejection_cases` (15 passed); `cargo test --workspace && cargo build --workspace --tests && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 凍結並實作 `TaskSourceRef`、`source: Option<TaskSourceRef>` 於 `TaskCreateRequest`/`TaskGetResponse`/`WsMessage::Task`（`None` 省略鍵值）、更新 OpenAPI/JSON Schema snapshots、正負向 fixtures 與 `docs/api/orion-v1.md`（為 `DEP-WK-01` 6 卡之第 1 卡） |
| 2026-11-21 10:19:32 UTC | INT-25 | `cargo test -p orion-contracts --test wire_fixtures` (6 passed); `--test schema_snapshot` (7 passed); `--test rejection_cases` (16 passed); `cargo test --workspace && cargo build --workspace --tests && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 凍結並實作 `TaskCancelResponse` 與 `WsMessage::Cancel`（`type = "cancel"`）、註冊 `ws.cancel` inventory、更新 OpenAPI (`POST /v1/tasks/{task_id}/cancel`) 與 JSON Schema snapshots、正負向 fixtures 及 `docs/api/orion-v1.md`（為 `DEP-WK-01` 6 卡之第 2 卡） |
| 2026-11-21 11:10:21 UTC | INT-06 | `RUN_ID=int06-run-3 with-run.sh`: `migrate` (7 passed), `assert-schema.sh` (`schema v1+v2+v3 confirmed`), `source_binding` (4 passed), `tasks` (18 passed), `forward_upgrade` (2 passed); `validate-workflow.py`; `cargo test --workspace && cargo build --workspace --tests && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 新增 forward-only 遷移 `0003_source_binding.sql`（`tasks` 四來源欄、成對非空/格式 CHECK、兩複合索引及 `task.cancelled`/`task.cancel` 約束擴展）、實作 `SubmitTask`/`TaskRecord` `source` 持久化與冪等衝突檢測、接入 `assert-schema.sh` 與 CI 腳本並更新 `docs/operations/db.md`（為 `DEP-WK-01` 6 卡之第 3 卡） |
| 2026-11-21 11:39:00 UTC | INT-27 | `RUN_ID=int27-run-2 with-run.sh`: `cancel_and_lock_order` (4 passed), `leases` (23 passed), `target_status` (11 passed), `crash_windows` (15 passed), `log_lease` (9 passed), `tasks` (18 passed); `validate-workflow.py`; `cargo test --workspace && cargo build --workspace --tests && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 統一 `orion-db` 全域行鎖偏序 `environments < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`（含多行批次 PK 升序加鎖）、實作原子 `cancel_task` 與 `validate_active_lease_for_output`、新增確定性 `pg_locks` 阻塞交錯＋`Barrier` 對撞測試驗證零 `40P01` 死鎖、接入 CI 證據腳本並更新 `docs/operations/db.md`（為 `DEP-WK-01` 6 卡之第 4 卡） |
| 2026-11-21 11:51:34 UTC | INT-07 | `RUN_ID=int07-run-1 with-run.sh`: `task_source_binding` (3 passed), `http` (24 passed), `ws` (9 passed); `cargo test -p orion-server --lib`; `validate-workflow.py`; `cargo test --workspace && cargo build --workspace --tests && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 移除 `INT-05` 暫時性 `reject_unsupported_source` 守衛並接通 `POST /v1/tasks`、`GET /v1/tasks/{task_id}` 與 WS `WsMessage::Task` 之 `TaskSourceRef` 驗證/持久化/下發（`None` 省略鍵值）、新增 `task_source_binding` 整合測試並接入 CI 證據腳本、更新 `docs/api/orion-v1.md`（為 `DEP-WK-01` 6 卡之第 5 卡） |
| 2026-11-21 12:36:00 UTC | INT-08 | `RUN_ID=int08-full-2`: `scripts/ci/run-integration.sh` + `collect-evidence.sh` + `check-evidence.sh` (`evidence ok`, 37 targets all passed, 0 failed; `production_bootstrap` 42 passed, `staging_worker` 8 passed, A/B isolation + 1 GiB restore RTO passed); `RUN_ID=int08-r2-1`: `task_cancel` (6 passed), `ws` (9 passed), `ws_ack` (7 passed), `ws_output` (9 passed); `check-proxy.py` (`topology`/`tls`/`forwarding` ok); `validate-workflow.py`; `cargo fmt/clippy/test/build` | PASS | 實作 `POST /v1/tasks/{task_id}/cancel`、DB 提交後全域 50ms 有界 `WsMessage::Cancel` 推送（與 `try_dispatch` 共用 `dispatch` 鎖並重驗活躍租約防止 `Task` 晚於 `Cancel` 入隊、非 panic stderr 告警）、斷線/背壓通道滿權威取消與 `stale_lease` 寫幀拒絕、新增 6 項 `task_cancel` 整合測試與 `int08_cancel_delivery_is_bounded_when_worker_channel_is_full` 單元測試、同步 `production_bootstrap` schema v3 斷言與 `docs/operations/server.md`/`docs/api/orion-v1.md`；**解鎖 `plan-20261120-worker-runner.md` `DEP-WK-01`（精確 6 卡全部完工）** |

## 完成判據

- [ ] 全部 50 張任務卡（`INT-01`～`INT-50`）滿足 `G-01`～`G-11`（實作/遷移/清理卡按獨立謂詞計 `AC <= 7/8`、非 ER-04 `VER <= 4/8`、至多 1 公開行為軸；`REL-INT-01`/`REL-INT-02` 具 `Task type = release` 發布點），粒度審計表已填。
- [ ] 所有非 `DEFER-*` 任務（`INT-01`～`INT-50`）為 `Lifecycle=done` 且 `Acceptance=complete`。
- [ ] 每張卡的 `Verification` 已運行，結果於同變更寫入「實施證據匯總」與 `plan-status.md`。
- [ ] 收口全量已跑：`orion2`（`cargo fmt/clippy/test/build` + `check-proxy.py` + `run-integration.sh`）、`mega2`（`cargo fmt/clippy/test`）、`megaui`（`pnpm --dir ../megaui turbo run typecheck build lint && pnpm --dir ../megaui test`），以及 `trinity-smoke.sh --self-test-run-id` 與 `--with-e2e`（含 Live Playwright `passed >= 1, failed = 0, skipped = 0` 與雙模式零殘留清理）。
- [ ] 跨三倉分域大小寫不敏感零殘留守衛（含 `--self-test`）全部通過。
- [ ] 必要的 API、維運文檔與 OpenAPI/Schema snapshots 已更新。
- [ ] 每張卡的 `Rollback mode` 已驗證，或寫明為何不能在本環境驗證。
- [ ] review 最終為 `PASS`，P0/P1 已關閉。
- [ ] 本計劃未新建證據目錄或證據檔案。
- [ ] `orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md` 與 `plan-20261120-worker-runner.md`（`DEP-WK-01`）已同步。
- [ ] `orion2` `0003_source_binding.sql`、`0004_ci_generation_and_outbox.sql` 與 `mega2` `m20261120_000100_ci_check_result_metadata.rs` 已於非空測試庫驗證前向升級與 `forward-only` 復原策略。

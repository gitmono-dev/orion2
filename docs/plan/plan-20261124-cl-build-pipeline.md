# mega2、megaui 與 orion2 端對端 CL 建置鏈路打通計劃（2026-11-24）

## 文檔職責

**執行版本：** 本文件是基於最新三倉程式碼基線（`orion2@896e2fe`、`../mega2@c8b49fc` (`v0.44.0`)、`../megaui@16ac5e7`（含 `12b35b0` 工作區重塑））制定之端對端 ChangeList（CL）→ Buck2 真實建置 → CI 狀態回寫 → MegaUI 展示與互動打通計劃，模板為 `plan-template.md` `v2.14-orion`。**本計劃經用戶明確授權，涵蓋並規劃跨 `orion2`、`../mega2`、`../megaui` 及相關同層倉庫的協同修改。**

本文解決兩項核心問題：
1. **打通 `mega2`（CL 單調 `head_revision`／事務外箱／Merge Box／B3 合併閘門）↔ `orion2`（`orion-server` 控制面＋持久重放保護與 outbox＋真實 `orion-worker`＋`buck2-agent`＋`libra` 後端）完整自動化與手動觸發 CL 建置閉環**：每次 CL 建立或 head 推進於同一事務遞增 `mega_cl.head_revision`、失效舊 CI 並寫入 `cl_webhook_outbox`；經規範 V2 簽章信封（每次重試／redrive 採新鮮時間戳與簽章，保留不可變 `event_id` 與 payload）與 `lease_epoch` 租約隔離投遞 `orion-server`；`orion-server` 透過每 CL 單調水位線（涵蓋自動 webhook 與手動 `POST /v1/tasks` 觸發）拒絕亂序與過期 revision、自動取消舊 revision 在途任務、由 `orion-worker`（`libra` 後端拉取未合併 `refs/cl/<link>` 與精確 `commit_sha`）於 `buck2-agent` 執行真實 `buck2 build`，串流日誌落入 RustFS，並經具 `lease_epoch` 隔離與 dead-letter redrive 之 `ci_callback_outbox` 將精確綁定 `(head_revision, commit_sha, ci_generation)` 之 CI 狀態回寫 `mega2` Merge Box 與 B3 合併閘門。
2. **補齊最新 `megaui`（`16ac5e7`）在移除手動建 CL 入口（`12b35b0`）後的真實 `mega2` CL 投影與強制 Cedar 資源授權保護之 `orion2` BFF／前端閉環**：先以無 `Host` 信任之規範來源 CSRF 守衛保護全站 `/api/mega/` Cookie 寫入，再以不持久化可變欄位之即時 `mega2` 投影讓 `/api/mega/cls/*` 顯示並操作真實 `mega2` CL，並透過 `mega2` 強制執行之 fail-closed 資源授權端點（`GET /api/v1/cl/{link}/ci-authz?action=read|write`，區分 `viewRepo` 與 `editMergeRequest`，`off`/`shadow` 模式一律拒絕）＋60s 短效 HS256 Service JWT＋穩定 `Idempotency-Key`＋與背壓解耦之權威 PG session 與資源授權複查 SSE 日誌代理（`<= 18s` 撤權收口），讓瀏覽器安全檢視即時 Buck2 日誌、觸發／重試／取消建置並在 CI 通過後完成合併。

本文只規劃任務，不宣稱實現完成。落地時每張卡先按 `ER-02` 刷新目標倉庫源碼錨點，再按任務卡逐項驗收，並於每卡同變更同步更新 [`plan-status.md`](plan-status.md) 與本文件「實施證據匯總」。

### 適用範圍

- **`orion2`**：`crates/orion-contracts`、`crates/orion-db`（forward-only 遷移 `0004_cl_ci_bridge.sql`）、`crates/orion-server`、`crates/orion-worker`、`deploy/nginx.conf`、`deploy/compose.fullstack-debug.yaml`、`scripts/deploy/check-proxy.py`、`scripts/deploy/check-worker-deploy.sh`、`scripts/deploy/cl-e2e-smoke.sh`、`scripts/ci/run-integration.sh`、`docs/api/`、`docs/operations/`、`docs/plan/`。
- **`../mega2`**：`src/jupiter/migration/`、`src/callisto/`、`src/config/`、`src/api/router/`（`cl_router.rs`、`webhook_router.rs`）、`src/ceres/`（`code_edit/model.rs`、`merge_checker/mod.rs`、`model/change_list.rs`、`model/issue.rs`、`api_service/mono_api_service/branch.rs`、`api_service/mono_api_service/merge.rs`）、`src/jupiter/service/`（`push_queue_service.rs`、`webhook_service.rs`）、`src/jupiter/storage/`、`src/contract/policy/guard/guarded_endpoints.json`（絕不恢復舊版 `[build]`／`[orion_server]`／`orion_tasks`）。
- **`../megaui`**：`packages/engine/src/services/orion2/`、`packages/engine/src/services/mega2/`、`packages/engine/package.json`、`packages/i18n/src/locales/`、`apps/web/lib/adapter/`、`apps/web/app/api/mega/`、`apps/web/app/[lang]/workspace/cls/`。

### 非目標

- 不將舊版 Orion / Bellatrix / `orion_tasks` / `build_triggers` 裝回 `mega2`，不移除 `[build]`/`[orion_server]` fail-closed 拒絕檢查。
- 不遷移、不雙讀、不雙寫或回填舊 Mega 歷史構建資料（維持 `GC-13`）。
- 不在本計劃內實現 `mega2` MST/2 對任意未合併 CL 發布固定 `namespace_view_id`（維持 `DEFER-WK-07`；CL 建置使用已驗收之 `orion-worker` `libra` 後端拉取 `refs/cl/<link>`）。
- 不交付宿主機防逃逸安全加固（`DEFER-WK-02`/`06`/`08`）、VM Image Catalog HTTP/presign（`PT-06`）、`orion-scheduler`／KVM／Terminal（`PT-07`/`PT-08`/`PT-09` Terminal 子集）。
- 不修改歷史 `docs/plan/evidence/` 目錄或刪除 `mega2` 歷史遷移鏈；不觸碰遠端 production 環境。

### 成功定義

- `orion2` 交付 `GET /v1/tasks`、`GET /v1/workers/status`、`0004_cl_ci_bridge.sql`、帶 `head_revision` 與水位驗證之 `POST /v1/tasks`、可選冪等 `POST /v1/tasks/{id}/retry`、規範 V2 簽章＋重放保護＋單調 `head_revision` 水位線之 `POST /v1/integrations/mega2/cl-webhooks`、具 `lease_epoch` 隔離與新鮮重簽之 `ci_callback_outbox` 分派器及 `POST /v1/integrations/mega2/outbox/redrive`，以及 `orion-worker` `libra` 後端未合併 `refs/cl/<link>` 拉碼建置驗證。
- `mega2` 交付 `mega_cl.head_revision`／`check_result`／`ci_callback_nonces`／`cl_webhook_outbox` 遷移與設定、規範 V2 `PUT /api/v1/cl/{link}/checks/ci`、強制 Cedar 執行之 `GET /api/v1/cl/{link}/ci-authz`、原子 `head_revision` 遞增＋原位 `INVALIDATED`＋事務外箱入隊、非 panic `Condition::from` 與擴充 CL DTO、`[ci_checks].enabled`-gated Merge Box／B3 精確 revision 閘門，以及具 `90s` 租約＋`lease_epoch` 隔離＋新鮮時間戳重簽＋`60s` deadline＋DNS pinning＋redrive 之 `WebhookService`。
- `megaui` 交付規範來源 CSRF 守衛（全 `/api/mega/` Cookie 寫入）、60s JWT `orion2` client、即時無寫回 `mega2` CL 投影、強制 Cedar 資源授權 BFF（CL Checks／Trigger／Orion 讀寫）、背壓解耦 SSE 日誌代理（設定上界驗證＋`<= 18s` 總撤權上界）與 CL Checks／MergeBox 前端頁面。
- `scripts/deploy/cl-e2e-smoke.sh` 於隔離 Compose 專案 `orion2-${RUN_ID}` 實測完整 15 容器閉環並零殘留回收，全 37 張卡（`CLB-01`～`CLB-37`）均達 `done / complete`。

## 事實基線

> 行號於 2026-11-24 11:41:00 UTC 核對三倉最新 checkout（`orion2@896e2fe`、`../mega2@c8b49fc`、`../megaui@16ac5e7`、`../scorpiofs@326e48b`、`../libra@7b990d6`）；開工當天依 `ER-02` 刷新。過期錨點只作線索。

| 類別 | 當前事實 | 證據 |
|---|---|---|
| `orion2` workspace | 6 個 crate：`orion-contracts`、`orion-db`、`orion-logs`、`orion-server`、`orion-test-support`、`orion-worker`；`plan-20261120-worker-runner.md` 38/38 已完成關閉 | `orion2/Cargo.toml:1-55`、`orion2/docs/plan/plan-status.md:18` |
| `orion2` server 入口與契約 | 已掛載 `/v1/health`、`/v1/ready`、`POST /v1/tasks`、`GET /v1/tasks/{task_id}`、`POST /v1/tasks/{task_id}/retry`、`POST /v1/tasks/{task_id}/cancel`、`GET /v1/attempts/{attempt_id}/logs`、`GET /v1/attempts/{attempt_id}/targets`、`GET /v1/workers`；`TaskSourceRef` 尚無 `head_revision`；無 `GET /v1/tasks`、`GET /v1/workers/status`、CL webhook 入站、outbox 或 redrive；`check-proxy.py` 硬檢查 `deploy/nginx.conf` 白名單與 `proxy_pass` 計數 | `orion2/crates/orion-server/src/http.rs:243-256`、`orion2/crates/orion-server/src/lib.rs:118-119`、`orion2/crates/orion-contracts/src/http.rs:20-80`、`orion2/scripts/deploy/check-proxy.py:23-57`、`orion2/deploy/nginx.conf:30-63` |
| `orion2` DB 與 `orion-worker` | 3 個 forward-only 遷移（`0001`～`0003`）；`tasks` 含 `repo_path`/`commit_sha`/`cl_link`/`ref_name`；`orion-worker` 已實現 `scorpiofs` 與 `libra` 雙後端及 `buck2-agent`；`libra.rs` 兩段拉碼 `fetch origin <ref> --depth 1` → 回退全量 `fetch` → `switch --detach` | `orion2/crates/orion-db/migrations/0003_source_binding.sql:4-56`、`orion2/crates/orion-worker/src/libra.rs:677-800`、`orion2/deploy/compose.fullstack-debug.yaml:88-479` |
| `mega2` CL、Cedar 與 Smart HTTP | `mega_cl` 已有 TP-07 `revision: i64`，尚無獨立 `head_revision`；Cedar `decide_guard` 已實現但預設 `enforcement = "off"` 且 `detail` 僅對應 `viewRepo`；`push_policy=review` 時 `monorepo.rs` 廣播 `refs/cl/<cl_link>`；`create_new_cl` 於事務外派發 `ClCreated`；`update_existing_cl` 未派發 `ClUpdated`；`cl_router.rs` `update_branch` 在 `"Already up-to-date"` 誤派發 `ClUpdated`；`CLDetailRes`/`ItemRes` 缺 `from_hash`/`to_hash`/`head_revision`/`base_branch` | `../mega2/src/callisto/mega_cl.rs:8-27`、`../mega2/src/contract/policy/guard/cedar_guard.rs:196-240`、`../mega2/src/contract/policy/guard/guarded_endpoints.json:21`、`../mega2/src/ceres/pack/monorepo.rs:140-153,980-1048`、`../mega2/src/ceres/code_edit/model.rs:244-356`、`../mega2/src/ceres/api_service/mono_api_service/branch.rs:57-223`、`../mega2/src/api/router/cl_router.rs:490-505` |
| `mega2` CI 檢查、Merge Box、B3 與 Webhook | `check_result` 缺 CI 欄位；缺 `ci_callback_nonces` 與 `cl_webhook_outbox`；`Condition::from` 呼叫 `.parse().unwrap()` 遇 `PENDING`/`INVALIDATED` 會 panic；`merge.rs`/`push_queue_service.rs` 僅驗 GPG；`WebhookService` 僅 V1 簽章且無事務外箱／DNS pinning／`60s` deadline；MST/2 僅解析 trunk head | `../mega2/src/callisto/check_result.rs:10-21`、`../mega2/src/ceres/model/change_list.rs:291-303`、`../mega2/src/ceres/merge_checker/mod.rs:182-218`、`../mega2/src/ceres/api_service/mono_api_service/merge.rs:41-61`、`../mega2/src/jupiter/service/push_queue_service.rs:3281-3388`、`../mega2/src/jupiter/service/webhook_service.rs:155-287,440-470` |
| `megaui` 最新現況（`16ac5e7`） | `12b35b0` 已移除 agent 介面與手動建 CL 按鈕；`handlers/cls.ts` 僅讀寫本機 `mega_cls` 與空殼 `checksView`；`code-backend.ts` 僅有 5 個唯讀端點；`[...segments]/route.ts` 無 CSRF 檢查；無 `orion2` client、資源授權守衛或 SSE 代理 | `../megaui/apps/web/app/[lang]/workspace/cls/page.tsx:75-127`、`../megaui/apps/web/lib/adapter/handlers/cls.ts:26-149`、`../megaui/packages/engine/src/services/cls/checks.ts:129-210`、`../megaui/apps/web/app/api/mega/[...segments]/route.ts:29-121`、`../megaui/apps/web/lib/enterprise-session.ts:144-173` |
| 外部參照 | `../mega2`（`c8b49fc`，2026-11-24）、`../megaui`（`16ac5e7`，2026-11-24）、`../scorpiofs`（`326e48b`，2026-11-24）、`../libra`（`7b990d6`，2026-11-24） | 同層倉庫 `libra log -n 1`（2026-11-24） |

### 當前缺口

| ID | 缺口 | 影響 | 證據 | 計劃動作 |
|---|---|---|---|---|
| GAP-01 | `orion2` 缺 `GET /v1/tasks` 與 `GET /v1/workers/status` 查詢端點 | `megaui` 與運維無法按 `cl_link`/`commit_sha`/`attempt_id` 查詢建置或檢視線上 worker | `orion2/crates/orion-server/src/http.rs:243-256` | `CLB-01`、`CLB-02` |
| GAP-02 | `orion2` 缺 `0004` CI 橋接表、`TaskSourceRef.head_revision` 契約與手動觸發水位校驗、冪等 retry、規範 V2 webhook 入站、具 `lease_epoch` 隔離之 outbox 分派器與 dead-letter redrive | 無法抵禦重放／亂序／過期手動觸發，重啟或長斷線會遺失 CI 回呼 | `orion2/crates/orion-contracts/src/http.rs:20-80`、`orion2/crates/orion-db/migrations/0003_source_binding.sql:1-82` | `CLB-03`、`CLB-04`、`CLB-05`、`CLB-06`、`CLB-07`、`CLB-08` |
| GAP-03 | `orion-worker` `libra` 後端尚未對未合併 `refs/cl/<link>` 做實測驗證 | 未合併 CL 拉碼若 refspec 處理不當會回報 `commit_not_found` | `orion2/crates/orion-worker/src/libra.rs:677-783` | `CLB-09` |
| GAP-04 | `mega2` 缺 `mega_cl.head_revision`、CI 欄位、重放表、事務外箱、路徑綁定 V2 回呼端點、強制 Cedar CI 授權端點、原位 `INVALIDATED`、非 panic `Condition::from` 與 B3 精確 revision 閘門 | 無法防禦 `A -> B -> A` 延遲回呼與崩潰漏派、無 fail-closed 資源授權決策、Merge Box 遇 `PENDING` 會 panic、不阻斷未過 CI 合併 | `../mega2/src/callisto/mega_cl.rs:8-27`、`../mega2/src/contract/policy/guard/cedar_guard.rs:196-240`、`../mega2/src/ceres/model/change_list.rs:291-303`、`../mega2/src/jupiter/service/push_queue_service.rs:3281-3388` | `CLB-10`、`CLB-11`、`CLB-13`、`CLB-14`、`CLB-15`、`CLB-16`、`CLB-17` |
| GAP-05 | `mega2` `WebhookService` 缺事務外箱租約隔離分派、新鮮時間戳規範 V2 簽章、`60s` deadline、DNS pinning 與 redrive | 長斷線逾越 300s 簽章窗後無法 redrive 恢復，慢投遞可能遭重複領取覆寫，且無法安全聯調 | `../mega2/src/jupiter/service/webhook_service.rs:155-287,440-470`、`../mega2/src/api/router/webhook_router.rs:95-125` | `CLB-10`、`CLB-12`、`CLB-18` |
| GAP-06 | `megaui` 缺規範來源 CSRF、真實 `mega2` CL 投影、強制 Cedar 資源授權 BFF、背壓解耦 SSE 日誌代理與 CL Checks／MergeBox 真實 UI | `libra push` 於 `mega2` 建立之 CL 在 `megaui` 不可見，寫入缺 CSRF，缺資源授權與即時 Buck2 日誌介面 | `../megaui/apps/web/lib/adapter/handlers/cls.ts:26-149`、`../megaui/apps/web/app/api/mega/[...segments]/route.ts:29-121` | `CLB-19`～`CLB-34` |
| GAP-07 | `deploy/compose.fullstack-debug.yaml` 固定 `push_policy=trunk` 與 `cedar.enforcement=off`，缺 Review CL 全鏈路實戰 E2E 腳本 | 無法一鍵驗證真實 15 容器 CL→Buck2→Mega2→MegaUI 完整閉環 | `orion2/deploy/compose.fullstack-debug.yaml:108-235,315-469` | `CLB-35`、`CLB-36`、`CLB-37` |

## 與其它計劃的關係

| 計劃/文檔 | 關係 | 本計劃處理 |
|---|---|---|
| [`plan-20261120-worker-runner.md`](plan-20261120-worker-runner.md) | 已關閉前置計劃（38/38 `done / complete`），交付真實 `orion-worker`、`buck2-agent`、`scorpiofs`/`libra` 後端與 `compose.fullstack-debug.yaml` | 直接複用 `orion-worker`（`libra` 後端）、`buck2-agent`、`ORION_ALLOW_CONTAINER_BRIDGE=1` 與 `compose.fullstack-debug.yaml`，並保持既有 trunk `fullstack-debug.sh smoke` 零回歸 |
| [`plan-20261119-mega-integration.md`](plan-20261119-mega-integration.md) | 已部分實現並由本計劃取代（Phase 1A 6 卡 `INT-05`/`25`/`06`/`27`/`07`/`08` 已完成；其餘 44 卡成稿於 `orion-worker` 交付與 `megaui` `12b35b0` 重塑前） | 於 [`plan-status.md`](plan-status.md) 標為已關閉、部分實現並註明舊 pending 卡禁止派工，統一由本計劃 `CLB-01`～`CLB-37` 承接 |
| [`plan-long.md`](plan-long.md) | 承接 `DEFER-BCP-04`、`DEFER-PRD-03`、`PT-09`（CL Checks／Builds BFF 與 UI 子集）及 `PT-10`（本機三倉真實 Buck2 CL 聯調子集） | 由 `CLB-37` 誠實同步已完成子集，保留 `PT-06`～`PT-08` 與 `PT-09` Terminal 獨立狀態 |
| [`plan-status.md`](plan-status.md) | 單一執行狀態視圖 | 登記本計劃與 37 張任務卡（`CLB-01`～`CLB-37`），每卡同變更同步更新 |

## 評審結論與修訂記錄

成稿與 Codex R1～R6（`gpt-6.1-terra`）審查按 `plan-template.md` 十二維度核查並全數收口 R6 1 項 P1 與 1 項 P2：

| 維度 | 結論 | 修訂動作 |
|---|---|---|
| 合理性 | 基於三倉最新實碼與已完成 `orion-worker`，打通真實 `libra push`／手動觸發 → CL → `buck2` → `mega2` 閘門 → `megaui` UI 全閉環 | 採 37 張單軸卡逐段安全推進 |
| 可行性 | 以 `mega_cl.head_revision`＋`TaskSourceRef.head_revision` 統一涵蓋自動 webhook 與手動 `POST /v1/tasks` 觸發；以 `mega2` `GET /api/v1/cl/{link}/ci-authz` 提供強制 Cedar 決策 | 消除手動觸發缺 revision 與 `detail`/`off`/`shadow` 假授權問題 |
| 任務卡粒度 | 依獨立 pass/fail 謂詞逐卡重數並拆分全部多軸與重負載卡（拆出 `CLB-04` `head_revision` 契約、`CLB-08` outbox redrive、`CLB-10`/`11`/`12` `mega2` 遷移與 `[ci_checks]`/`[webhook_delivery]` 設定校驗、`CLB-14` `ci-authz`、`CLB-23` `orion-authz`、`CLB-24` `GET /checks`、`CLB-25` `POST /trigger`、`CLB-26`～`CLB-30` 單軸 Orion 讀寫 BFF、`CLB-31` `sse-proxy` 核心、`CLB-32` SSE 路由），精確對齊每卡落點與生產檔數 | 全 37 卡嚴格遵守 `G-01`～`G-11`、`AC <= 8/8`、`VER <= 4/8`、`S`/`M`、零 `EX-*` |
| 依賴與順序 | 單一嚴格無環串行鏈 `CLB-01 -> ... -> CLB-37`；先落地全站規範來源 CSRF（`CLB-20`）再掛載任何寫入代理（`CLB-22`/`25`/`29`/`30`） | DAG、審計表、追溯表與 `plan-status.md` 100% 同步 |
| 完整性 | 覆蓋歷史 attempt 授權查詢、完整單調 CI 回呼狀態機、重試過期水位阻斷、有界重放＋跨過期持久冪等、啟動配置與並發批次租約不變量、強制 Cedar 讀寫分離、慢客戶端 SSE 撤權與 15 容器實戰 E2E | 無遺留 R1/R2/R3/R4/R5/R6 開放缺口 |
| 安全性 | 雙向規範 V2 簽章信封（每次嘗試新鮮時間戳）＋持久重放保護；`GET /ci-authz` 區分 `viewRepo`/`editMergeRequest` 且於 `off`/`shadow`/store 不可用時 fail-closed 拒絕；規範來源 CSRF 零 `Host` 信任 | 全面封閉重放、橫向越權、唯讀提權、CSRF 與跨路徑替換 |
| 功能正確性 | `TaskSourceRef.head_revision` 於 `POST /v1/tasks` 與 webhook 共用 `cl_head_watermarks FOR UPDATE` 單調序列化；雙向 outbox 租約皆大於單輪操作上界並以 `lease_epoch` 隔離過期確認 | 封閉手動觸發競態、`A->B->A` 延遲回呼與逾租約覆寫 |
| 接口兼容 | `orion.v1` 僅新增可選 `TaskSourceRef.head_revision`（非 CL 任務零影響）；`mega2` 旗標預設關閉；`megaui` 保留本地 PG 模式與既有 `data-mega-cls` 選擇器 | 維持三倉既有測試 100% 通過 |
| 資料流與控制流 | 三倉獨立 PostgreSQL（`GC-13`）、B3 鎖內零網路 I/O、雙向事務外箱可重試且 `lease_epoch` 隔離 | 更新 Mermaid 時序圖涵蓋 `ci-authz` 與 `head_revision` 手動觸發 |
| 性能與容量 | 列表上界 `100`、body `<= 65536` bytes、`mega2` 外箱租約 `90s > 60s` deadline、`orion2` 外箱租約 `45s > 10s` timeout、SSE 背壓解耦獨立複查 `<= 18s` | 納入性能與容量摘要表 |
| 可靠性與容錯 | 雙向 outbox 重試與 redrive 均採新鮮時間戳與重算簽章（保留原 `event_id`/`nonce` 與 payload），長斷線 `> 300s` 仍可完全收斂 | 納入 `CLB-07`/`08`/`18` 逾越簽章窗與逾租約測試 |
| 可維護性 | 每個測試目標與過濾器均獨立斷言非零通過數（杜絕單一目標遮蔽零測試）；嚴格執行 `ER-04`/`05`/`13`/`14` 與 `CLB-37` `C/D coverage from: CLB-36` | 全部過濾命令皆具獨立機械非零守衛 |

### 修訂歷史

| 時間 | 觸發 | 變更內容 | 原卡 → 新卡 | 受影響的引用 |
|---|---|---|---|---|
| 2026-11-24 10:34:42 UTC | 初稿成稿 | 按 `v2.14-orion` 模板與三倉最新實碼建立端對端 CL 建置鏈路打通計劃（`CLB-01`～`CLB-22`） | 無 → `CLB-01`～`CLB-22` | `plan-status.md`、`plan-long.md` |
| 2026-11-24 10:49:05 UTC | Codex R1 FAIL（0 P0 / 9 P1 / 3 P2） | 收口規範 V2 簽章信封與重放保護、`mega_cl.head_revision` 與 `cl_head_watermarks`、事務外箱與 redrive、先導規範來源 CSRF、無寫回投影、ER 對齊與 26 卡拆分 | 22 卡 → 26 卡（`CLB-01`～`CLB-26`） | 全部 ADR、DAG、審計表、測試矩陣、追溯表、`plan-status.md` |
| 2026-11-24 11:00:17 UTC | Codex R2 FAIL（0 P0 / 4 P1 / 2 P2） | 收口全數 4 P1＋2 P2：(1) 新增 `mega2` 強制 Cedar 執行之 `GET /api/v1/cl/{link}/ci-authz?action=read\|write`（`viewRepo`/`editMergeRequest`，`off`/`shadow` 拒 `403`、不可用拒 `503`）作為 `megaui` BFF 與 SSE 唯一資源授權真相（`CLB-12`/`21`）；(2) 雙向 outbox 重試與 redrive 均保留原 `event_id`/`nonce`＋payload 並每次產生新鮮時間戳重簽，支援 `> 300s` 長斷線恢復（`CLB-07`/`08`/`16`）；(3) `TaskSourceRef.head_revision` 納入 `POST /v1/tasks` 並與 `cl_head_watermarks` 原子序列化（`CLB-04`/`23`）；(4) 依單一行為軸與獨立謂詞拆分為 32 卡（拆出 `CLB-04`/`08`/`12`/`21`/`22`/`23`/`26`/`27`）；(5) 雙向 outbox 租約皆大於單輪操作（`90s > 60s`、`45s > 10s`）並以 `lease_epoch` 隔離過期確認；(6) 每個測試 target/filter 皆採獨立機械非零通過守衛 | 26 卡 → 32 卡（`CLB-01`～`CLB-32`） | 全部 ADR、DAG、審計表、測試矩陣、追溯表、`plan-status.md` |

## 已決議設計決策

偏離本節必須先改計劃。

### ADR-CLB-01: 三倉邊界與真實 `orion-worker`（`libra` 後端）CL 執行架構

- **Status:** Accepted
- **Context:** `mega2` 已永久刪除舊 Orion/Bellatrix 控制面；`orion2` 已交付真實 `orion-worker`（`scorpiofs` 與 `libra` 雙後端）與 `buck2-agent`；`mega2` `review` 模式於 Smart HTTP `git-upload-pack` 廣播 `refs/cl/<cl_link>`（`monorepo.rs:140-153`），而 MST/2 當前僅發布 trunk head（`DEFER-WK-07`）。
- **Decision:**
  - `orion2` 是唯一建置控制面與執行器，擁有獨立 PostgreSQL 與 RustFS，絕不讀寫 `mega2` 或 `megaui` 資料庫（`GC-13`）。
  - 所有 CL 建置任務（自動 webhook 與手動 `POST /v1/tasks`）均攜帶 `TaskSourceRef { repo_path, commit_sha, cl_link: Some(link), ref_name: Some("refs/cl/<link>"), head_revision: Some(rev) }`，由 `orion-worker`（`ORION_WORKER_WORKSPACE_BACKEND=libra`）拉取精確未合併 CL commit 並於 `buck2-agent` 執行真實 `buck2 build`。
  - `mega2` 絕不恢復 `[build]`/`[orion_server]`/`orion_tasks` 或於 B3 鎖內執行跨網 RPC；僅作為程式碼、CL、事務外箱 Webhook 來源、Cedar 資源授權決策點與 CI 狀態接收／閘門真相源。
  - `megaui` BFF 是唯一瀏覽器入口與 `orion2` HTTP/SSE 呼叫端；瀏覽器絕不接觸 `orion2` Service JWT 或 S3 憑證。
- **Alternatives considered:** 於本計劃同步擴展 `mega2` MST/2 支援未合併 CL 視圖（延後至 `DEFER-WK-07`）。
- **Consequences:** CL 建置閉環以真實 `buck2` 跑通且零破壞既有 `scorpiofs` trunk 路徑。
- **Revisit when:** `DEFER-WK-07` 於 `mega2` MST/2 落地 CL 視圖後。

### ADR-CLB-02: 雙向規範 V2 簽章信封、新鮮重試時間戳、持久重放保護與 DNS Pinning

- **Status:** Accepted
- **Context:** R1/R2 指出：(1) 簽章必須涵蓋版本、方法、路徑、時間戳、事件 ID／nonce、事件類型與 body 摘要，防標頭／URL 替換；(2) 若重試或長斷線後 redrive 沿用過期時間戳，將永遠被 `±300s` 窗拒收。
- **Decision:**
  - **雙向統一規範 V2 簽章信封**：
    ```text
    canonical_input =
      "orion-mega-v2\n"
      + HTTP_METHOD_UPPER + "\n"
      + NORMALIZED_PATH + "\n"
      + TIMESTAMP_ASCII + "\n"
      + EVENT_ID_OR_NONCE + "\n"
      + EVENT_TYPE_OR_EMPTY + "\n"
      + LOWERCASE_SHA256_HEX(raw_http_body_bytes)
    ```
    以 `>= 32` bytes 密鑰計算 `HMAC-SHA256(secret, canonical_input)`，標頭格式 `sha256=<lowercase_hex>`，常數時間比對，時間戳容忍窗 `±300s`（可配置）。
  - **新鮮時間戳＋跨服務共享 7 天硬邊界＋雙層持久去重（覆蓋 ACK 遺失、重放過期與 Head 推進）**：每次投遞嘗試（含重試與逾越 300s 斷線後之 redrive）**嚴格保留原 `event_id`（或 `nonce`）與完全一致之 `raw_http_body_bytes`，但產生新鮮 `Utc::now().timestamp()` 並重新計算 V2 簽章**。為消除跨服務設定漂移，兩服務於啟動時各自強制同方向共享硬邊界：**寄件端上限 `max_redrive_age_secs ∈ [3600, 604800]`（硬上限 `7d`）**、**收件端下限 `replay_retention_secs >= 604800`（硬下限 `7d`）**，由傳遞性在雙向均數學保證 **`receiver.replay_retention >= 7d >= sender.max_redrive_age`**（超齡列由 redrive 跳過並計入 `skipped_expired_count`）；此外雙端均具備**跨重放表過期後仍安全收斂之業務層去重**：
    - **`mega2 → orion2`（`POST /v1/integrations/mega2/cl-webhooks`）**：標頭 `X-Mega-Event`、`X-Mega-Event-Id`、`X-Mega-Timestamp`、`X-Mega-Signature-V2`（保留 `X-Mega-Signature` 相容）。`mega2` 啟動強制 `webhook_delivery.max_redrive_age_secs ∈ [3600, 604800]`，`orion2` 啟動強制 `ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS >= 604800`。第一層由 `webhook_replay_events(environment_id, event_id)` 比對 `(event_type, body_sha256)`（同回原結果、異回 `409 conflict`）；第二層由永久存於 `tasks` 之唯一冪等鍵 `(environment_id, 'mega2-webhook', 'mega2-cl:{cl_link}:rev:{head_revision}')` 與水位線兜底：若重放表已過期清理後才因 ack 遺失重送，同 revision 回 `200 { action: "deduplicated", task_id, attempt_id }`、若 head 已推進則回 `200 { action: "ignored_stale_revision" }`，兩種情況均零建重複任務。
    - **`orion2 → mega2`（`PUT /api/v1/cl/{link}/checks/ci`）**：標頭 `X-Orion-Timestamp`、`X-Orion-Nonce`（綁定單筆 outbox 列）、`X-Orion-Signature-V2`（路徑綁定 `/api/v1/cl/{link}/checks/ci`）。`orion2` 啟動強制 `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS ∈ [3600, 604800]`，`mega2` 啟動強制 `ci_checks.nonce_retention_secs >= 604800`。第一層由 `ci_callback_nonces(nonce)` 比對 `(cl_link, body_sha256)`（同放行、異回 `409 nonce_conflict`）；第二層若 nonce 記錄已清理後因 ack 遺失重送：(a) 若 CL head 未推進（`req.head_revision == cl.head_revision && req.commit_sha == cl.to_hash` 且 `Open`），`check_result` 單調狀態機回 `200` 零寫入；(b) 若 CL head 已推進（`req.head_revision != cl.head_revision`）或非 `Open`，`mega2` 回永久 `409 stale_head_revision`（或 `409 cl_not_open`）零寫入，而 `orion2` `CLB-07` 分派器將 `409` 視為**永久終態確認**（經 `lease_epoch` 隔離結案並停止重試），雙方確定收斂零污染。
  - **`mega2` `[webhook_delivery]` 與 DNS Pinning**：預設僅允公網 HTTPS；顯式 opt-in `allowed_private_cidrs`（永禁 `0.0.0.0/0`、`::/0` 與 `169.254.0.0/16`）、`allow_loopback_http`、`allow_private_http`（隔離橋接測試）與 `extra_ca_cert_file`；每次投遞解析並驗證全部 IP，建立 IP-pinned `reqwest::Client`（`resolve_to_addrs` + `no_proxy()` + `Policy::none()`）；啟動強制校驗 `total_deadline_secs ∈ [5, 60]`（預設 `60s`）、`outbox_lease_secs >= total_deadline_secs + 30`（預設 `90s`）、單請求逾時 `min(10s, remaining)` 與 `max_in_flight ∈ [1, 16]`（預設 `4`）。
- **Alternatives considered:** 重試／redrive 凍結舊時間戳（拒絕：R2 P1-2 證明長斷線逾 300s 後永久失效）。
- **Consequences:** 兼具嚴格防重放／防替換、有界長斷線 redrive（預設 7 天）與跨重放過期 ack-loss 零重複副作用。
- **Revisit when:** 導入 mTLS / SPIFFE 雙向憑證時。

### ADR-CLB-03: 單調 `mega_cl.head_revision`、全來源水位序列化與 `lease_epoch` 隔離雙向事務外箱

- **Status:** Accepted
- **Context:** 自動 webhook 與手動 `POST /v1/tasks` 都必須受單調 `head_revision` 水位約束，以免疫 `A -> B -> A` 與亂序競態；同時 outbox 租約長度必須嚴格大於單輪投遞上限並具 `lease_epoch` 隔離，防止慢投遞被接手後過期 worker 覆寫狀態（R2 P1-3、P2-2）。
- **Decision:**
  - **單調 `mega_cl.head_revision`（獨立於 TP-07 `mega_cl.revision`）**：新建 CL 為 `1`，每次 `update_existing_cl` 與 `update_branch` 變更 head 同事務遞增 `+1`、原位設 `CiStatus = INVALIDATED`（保留 `ci_generation`）並落盤 `cl_webhook_outbox`。
  - **全來源單調水位序列化（`orion2`：Webhook + 手動建立 + Retry）**：`TaskSourceRef` 新增可選 `head_revision: Option<i64>`（`cl_link.is_some()` 時強制必填 `>= 1`，非 CL 任務必須為 `None`）。全域行鎖偏序為 **`environments < cl_head_watermarks < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`**。無論來自 `POST /v1/integrations/mega2/cl-webhooks`、`POST /v1/tasks`（手動觸發）或 `POST /v1/tasks/{id}/retry`（CL 任務重試），事務內一律先鎖定 `cl_head_watermarks FOR UPDATE`：
    - 水位不存在（含手動觸發早於 webhook 抵達）：建立水位 `(rev, commit_sha)`。
    - `rev < accepted_head_revision`：webhook 回 `200 ignored_stale_revision`、手動 `POST /v1/tasks` 與 `POST /v1/tasks/{id}/retry` 一律回 **`409 stale_head_revision`**（零建立、零新增 attempt、零取消）。
    - `rev == accepted_head_revision` 且 `commit_sha != head_commit_sha`：回 `409 conflict`。
    - `rev > accepted_head_revision`（建立／webhook）：推進水位、原子取消 `cl_head_revision < rev` 之舊活躍任務並建立新任務（提交後推播 WS `Cancel`）。
  - **完整單調 CI 回呼狀態機與精確 `head_revision` 閘門**：`mega2` `PUT /api/v1/cl/{link}/checks/ci`、Merge Box、合併預檢與 B3 `push_queue_service`（鎖內零網路 I/O）皆強制精確 **`head_revision == cl.head_revision && commit_id == cl.to_hash`**。在同 `head_revision` 內：`req.ci_generation < row.ci_generation` 回 `200 { applied: false, reason: "stale_generation" }` 零寫入；`req.ci_generation > row.ci_generation` 推進世代並更新為新狀態；**同 `ci_generation` 強制單調狀態秩 `PENDING (0) < RUNNING (1) < TERMINAL (2: PASSED|FAILED|CANCELLED)`**：高秩覆寫低秩、同狀態冪等回 `200`、低秩回退（`RUNNING -> PENDING`、`TERMINAL -> PENDING|RUNNING`）回 `200 { applied: false, reason: "stale_status_transition" }` 零寫入、同代異終態回 `409 already_terminal`；`[ci_checks].enabled == true` 時僅 `status == "PASSED"` 放行。
  - **`lease_epoch` 隔離、配置不變量與並發有界批次之雙向事務外箱**：
    - `mega2` `cl_webhook_outbox`：啟動校驗強制 `total_deadline_secs ∈ [5, 60]`、`outbox_lease_secs >= total_deadline_secs + 30`（預設 `90s >= 60s + 30s`）與 `max_in_flight ∈ [1, 16]`（預設 `4`）；每輪最多領取 `batch_size <= max_in_flight` 筆並**以有界並發同時派發**（零批次內排隊等待），每次領取原子遞增 `lease_epoch = lease_epoch + 1`。
    - `orion2` `ci_callback_outbox`：啟動校驗強制 `callback_request_timeout_secs ∈ [2, 15]`（預設 `10s`）、`outbox_lease_secs >= callback_request_timeout_secs + 30`（預設 `45s >= 10s + 30s`）與 `max_in_flight ∈ [1, 16]`（預設 `8`）；每輪最多領取 `batch_size <= max_in_flight` 筆並**以有界 `JoinSet` 同時派發**（消除舊 50 筆序行隊頭超時風險），每次領取原子遞增 `lease_epoch = lease_epoch + 1`。
    - 雙端全部狀態轉換（`mark_delivered`/`reschedule`/`mark_dead_letter`）一律原子檢查 `WHERE id = $id AND lease_owner = $owner AND lease_epoch = $epoch AND lease_expires_at > now()`，失配影響 0 列即安全放棄；雙端皆提供有界 `max_redrive_age`（預設 `7d`）dead-letter redrive。
- **Alternatives considered:** 30s 租約配 60s deadline 或手動 `POST /v1/tasks` 不帶 `head_revision`（拒絕：R2 P1-3、P2-2 已指出競態與過期覆寫）。
- **Consequences:** 自動與手動觸發路徑語義完全一致，慢投遞與長斷線皆確定收斂。
- **Revisit when:** 遷移至外部持久化事件串流平台時。

### ADR-CLB-04: `megaui` 不可變 `link <-> number` 映射與即時無寫回 `mega2` CL 投影

- **Status:** Accepted
- **Context:** 最新 `megaui@16ac5e7`（`12b35b0`）移除手動建 CL 入口後，`/api/mega/cls/*` 仍僅讀本機 `mega_cls` 表；若回寫可變欄位至 `mega_cls`，並發刷新亂序回傳會覆蓋更新鮮狀態。
- **Decision:**
  - `MEGA_CODE_DATA_BACKEND === "mega2"` 時，`mega_cls` **僅持久化不可變 `(link <-> number)` 身分映射**（以 `link` 唯一索引＋advisory lock 冪等配發穩定 `!{number}`），絕不持久化或回讀可變 `head`/`state`/`files`/`mergeBox`。
  - 所有讀取一律即時投影自當次 `mega2` 回應；所有變更（合併／關閉／重開／更新分支／留言）在規範來源 CSRF 保護下直接呼叫 `mega2`；`MEGA_CODE_DATA_BACKEND !== "mega2"` 時 100% 保留本機 PG 行為。
- **Alternatives considered:** 於每次查詢回寫 `mega_cls` 快取欄位（拒絕：存在並發覆蓋競態）。
- **Consequences:** 徹底消除投影寫回競態並讓 `libra push` 產生的 CL 即時可見。
- **Revisit when:** `mega2` 自身原生提供單調數字 CL 編號時。

### ADR-CLB-05: 規範來源 CSRF、強制 Cedar 資源授權端點與背壓解耦權威 SSE 複查

- **Status:** Accepted
- **Context:** R2 P1-1 指出 `GET /api/v1/cl/{link}/detail` 僅對應 `viewRepo` 且 `mega2` Cedar 預設 `off`/`shadow` 放行，無法作為 fail-closed 資源讀寫授權決策；同時 SSE 撤權上界須防配置越界與慢客戶端寫入阻塞。
- **Decision:**
  - **規範來源 CSRF（先導落地 `CLB-20`）**：`requireSameOriginCsrf(request)` 嚴格僅自伺服端 `APP_BASE_URL`、`BETTER_AUTH_URL`、`BETTER_AUTH_TRUSTED_ORIGINS` 推導白名單 origin（零 `Host`/`X-Forwarded-Host` 信任），套用於全部 `/api/mega/` Cookie 認證寫入路由（含既有 CL 變更與新 Checks／Orion 寫入路由），違規回 `403 CSRF_ORIGIN_REJECTED`。
  - **強制 Cedar 執行之 `mega2` 資源授權端點（`CLB-14` + `CLB-23`）**：
    - `mega2` 新增 `GET /api/v1/cl/{link}/ci-authz?action=read|write`：強制 `LoginUser`（`401`）、合法 `action`（`400`）、存在之 CL（`404`）；**若 `config.cedar.enforcement != "enforce"` 一律 fail-closed 回 `403 { code: "ci_authz_policy_not_enforced" }`**；若 entity store 不可用回 `503 { code: "ci_authz_unavailable" }`；於 `enforce` 模式下對 `action=read` 評估 Cedar `viewRepo`、對 `action=write` 評估 Cedar `editMergeRequest`（`decide_guard(Enforcement::Enforce, ...)`），拒絕即回 `403 { code: "ci_authz_denied" }`。
    - `megaui` BFF 於簽發任何 `orion2` Service JWT 前強制先通過 `assertWorkspaceMember(db, actor.userId)` 與轉發呼叫者 cookie 呼叫 `mega2` `GET /api/v1/cl/{link}/ci-authz?action=read|write`（唯讀／日誌用 `read`，觸發／重試／取消用 `write`）；任務／attempt 端點先以伺服端綁定之 `ORION2_ENVIRONMENT_ID` 經 `GET /v1/tasks?attempt_id=`（跨歷史與最新 attempt 查表，`CLB-01`）或 `GET /v1/tasks/{taskId}` 查出 `source.cl_link`（不存在、缺 `cl_link` 或跨環境一律 `403`）再驗對應 `read`/`write` 授權；`GET /api/mega/orion/tasks` 強制必填 `cl_link`。
  - **可驗證上界之背壓解耦 SSE 代理（`CLB-31` + `CLB-32`）**：強制校驗設定上界（`interval ∈ [1000, 15000]`、`timeout ∈ [200, 2000]`、`teardown ∈ [100, 1000]`、`maxDuration ∈ [10000, 600000]`，越界即 fail-closed 拒絕）；獨立於下游背壓之計時器每輪同時複查權威 `resolveWebActor`（`disableCookieCache: true`）與 `mega2` `GET /ci-authz?action=read`，任一登出／撤權／超時於有界拆流內立即中止上下游（最壞 `15s + 2s + 1s <= 18s`）。
- **Alternatives considered:** 以 `GET /cl/{link}/detail` 或僅登入狀態當授權依據（拒絕：R2 P1-1 證明在 `off`/`shadow` 或唯讀用戶下不具 fail-closed 保護）。
- **Consequences:** 讀寫授權嚴格分離、非強制策略必拒、且 SSE 撤權於慢客戶端與 Cedar 策略變更下皆確定收口。
- **Revisit when:** 導入統一外置授權閘道時。

### ADR-CLB-06: 隔離全鏈路 Review 模式 Compose 參數化與單一實戰 E2E 編排器

- **Status:** Accepted
- **Context:** `deploy/compose.fullstack-debug.yaml` 已驗收 15 容器，預設 `push_policy=trunk` 與 `cedar.enforcement=off`。
- **Decision:** 以具向後相容預設值之環境變數參數化 `deploy/compose.fullstack-debug.yaml`（預設維持 `trunk`／`off`／`ci_checks.enabled=false`，既有 `fullstack-debug.sh smoke` 零回歸），並新增 `scripts/deploy/cl-e2e-smoke.sh`（隔離 `orion2-${RUN_ID}`＋外層 `trap` 零殘留清理），於 `review`＋`cedar.enforcement=enforce`＋`ci_checks.enabled=true`＋`libra` 後端實測完整 15 容器閉環。
- **Alternatives considered:** 複製第二份 Compose（拒絕：違反 `GC-02`）。
- **Consequences:** 單一 Compose 同時覆蓋 trunk 與強制 Cedar Review CL 兩條實戰鏈路。
- **Revisit when:** 遷移至 Kubernetes 測試叢集時。

### 端對端 CL 建置與合併時序圖

```mermaid
sequenceDiagram
    autonumber
    actor Dev as 開發者 / 瀏覽器
    participant UI as megaui (Next.js + CSRF + Authz BFF)
    participant Mega as mega2 (Monorepo / CL / Cedar / Outbox / B3)
    participant Orion as orion-server (PG Watermark + Outbox + RustFS)
    participant Worker as orion-worker (libra backend)
    participant Buck2 as buck2-agent (real buck2)

    Note over Dev,Buck2: 1. 推送或更新 CL → 單調 head_revision + 失效舊 CI + 事務內 cl_webhook_outbox
    Dev->>Mega: libra push (push_policy=review) 或 update-branch
    Mega->>Mega: 單一事務：更新 refs/cl/<link>、head_revision += 1、原位 CiStatus=INVALIDATED、寫入 cl_webhook_outbox
    Mega-->>Orion: Outbox (90s 租約 + lease_epoch) POST /v1/integrations/mega2/cl-webhooks<br/>新鮮時間戳規範 V2 簽章 (DNS pinning, 60s deadline)
    Orion->>Orion: 驗規範 V2 簽章/±300s/replay_events；鎖 cl_head_watermarks 拒舊 rev、取消舊 rev、建 task (head_revision, refs/cl/<link>)、寫 ci_callback_outbox(pending)
    Orion-->>Worker: WS Cancel (舊 rev) + WS Task (TaskSourceRef)
    Orion->>Mega: Outbox (45s 租約 + lease_epoch) PUT /api/v1/cl/{link}/checks/ci (新鮮時間戳規範 V2 簽章 + X-Orion-Nonce)
    Mega->>Mega: 驗規範 V2 簽章/nonce；鎖 mega_cl -> check_result：驗精確 head_revision & to_hash & G → 寫 PENDING

    Note over Dev,Buck2: 2. 真實拉取未合併 CL commit 並執行 Buck2 建置與即時日誌
    Worker->>Mega: libra fetch origin refs/cl/<link> (--depth 1 / full fallback) + switch --detach <commit_sha>
    Worker->>Buck2: POST /v1/execute (cwd=src_dir, targets=//...)
    loop 建置執行中
        Buck2-->>Worker: stdout/stderr chunk + target status
        Worker-->>Orion: WS output / target_status (RustFS + DB)
    end
    Buck2-->>Worker: exit_code
    Worker-->>Orion: WS complete
    Orion->>Orion: 事務更新終態 + 寫入 ci_callback_outbox (head_revision, passed|failed|cancelled)
    Orion->>Mega: Outbox PUT /api/v1/cl/{link}/checks/ci (規範 V2 簽章)
    Mega->>Mega: 鎖 mega_cl -> check_result：驗精確 head_revision & to_hash & G → 寫 PASSED / FAILED

    Note over Dev,Buck2: 3. MegaUI 規範來源 CSRF + 強制 Cedar 授權 + 即時無寫回投影 + 背壓解耦 SSE
    Dev->>UI: GET /workspace/cls/[n]/checks 或 POST /checks/trigger (同源 Origin + 穩定 Idempotency-Key)
    UI->>Mega: GET /api/v1/cl/{link}/ci-authz?action=read|write (強制 Cedar enforce: viewRepo / editMergeRequest)
    UI->>Orion: 通過授權後簽 60s JWT → GET /v1/tasks?cl_link=... 或 POST /v1/tasks (帶 head_revision 驗水位)
    Dev->>UI: EventSource GET /api/mega/orion/attempts/{id}/logs (Last-Event-ID)
    UI->>Orion: 驗 ci-authz(read) 後簽 60s JWT (log.read) → 背壓解耦獨立複查 session + ci-authz(read) (<=18s fail-closed)
    Dev->>UI: 點擊 Merge → POST /api/mega/cls/[n]/transition (CSRF) -> Mega POST /api/v1/cl/{link}/merge
    Mega->>Mega: precheck + B3 事務鎖 mega_cl -> check_result：enabled=true 時強制 head_revision==cl.head_revision && commit_id==to_hash && status==PASSED → 落地 main
```

## 全局工程約束

- **GC-01 现状核实前置:** 開工前重讀計劃錨點、源碼、測試與配置。已實現的卡改為補測試、補文檔或關閉。
- **GC-02 单一事实源:** DTO、OpenAPI、JWT 校驗、規範 V2 簽章、狀態機與 Compose 各自只有一份權威實現。
- **GC-03 协议边界:** `orion.v1` 不相容舊 Mega `/v2`；絕不在 `mega2` 恢復舊 `[build]`/`[orion_server]`/`orion_tasks`。
- **GC-04 错误契约:** `orion2` HTTP 使用 `ErrorEnvelope`（`invalid_jwt`/`invalid_signature` 401、`not_found` 404、`conflict`/`stale_lease`/`stale_head_revision` 409、`unavailable` 503、其餘契約錯 400）；`megaui` BFF 使用統一錯誤信封與明確錯誤碼。
- **GC-05 文档同步:** 公開 HTTP／WS／SSE／配置行為變更同卡更新 `docs/api/`、`docs/operations/`、OpenAPI snapshot 與 proxy 校驗。
- **GC-06 测试目标:** 新增需要服務之 `orion2` integration target 必須納入 `scripts/ci/run-integration.sh` 與 `scripts/ci/validate-workflow.py`。
- **GC-07 安全默认:** 認證、強制 Cedar 資源授權、規範 V2 簽章、重放檢查、規範來源 CSRF、SSRF／私網投遞、URL／路徑與 schema 失敗一律 fail-closed。
- **GC-08 原子性与恢复:** 任務、重試、webhook 外箱與入站、CI outbox、CL 編號映射皆具冪等鍵、事務邊界與 `lease_epoch` 隔離租約；schema 變更 forward-only。
- **GC-09 资源生命周期:** DB 連線、HTTP client、SSE 代理、背景分派器與 Compose 堆疊皆須可優雅關閉且以 `RUN_ID` 隔離零殘留。
- **GC-10 容量:** 禁止無界 body（`<= 65536` bytes）、無界列表（`limit <= 100`）與整檔快取日誌；SSE 採串流 chunk 轉發。
- **GC-11 生产 panic 禁止:** 生產路徑不得新增未說明之 `unwrap()`/`expect()`/`panic!()`；不可失敗不變量須標 `// INVARIANT:`。
- **GC-12 精确暂存:** 僅 `libra add` 本卡路徑；禁止 `libra commit -a`、`reset` 或 `clean` 無關髒檔。
- **GC-13 PostgreSQL 作用域:** `orion2`、`mega2`、`megaui` 各自擁有獨立 PostgreSQL 資料庫，嚴禁跨庫讀寫；測試以 `RUN_ID` 隔離，不預設提供 down migration。
- **GC-14 双忽略档:** `.gitignore` 與 `.libraignore` 有效規則一致；`Cargo.lock` 僅在依賴變更時由工具鏈刷新。

## 执行检查必备需求（强制）

1. **ER-01 开工前安全检查:** 於受影響倉庫執行 `libra status --short --branch`；發現未確認髒檔先報告不覆蓋。
2. **ER-02 先核对后实现:** 刷新本卡源碼錨點、測試 target 與外部倉庫路徑後再改程式碼。
3. **ER-03 粒度门禁:** 開工前逐欄位核對 `Granularity`；範圍變大時先修計劃再寫碼。
4. **ER-04 每卡验收门:** A 表面 focused 門 + B 類型門 + C 收口門 + 適用時 D 遠端門。`Lifecycle` 為 `pending | in-progress | blocked | done`；`Acceptance` 為 `空 | locally-accepted | remote-pending | complete`。`Lifecycle=done` 必以 `Acceptance=complete` 為前提。
   - **終止鏈末端的 D 組例外協議（`plan-template.md:31`）**：`CLB-37`（純文檔收口與最終登記提交，`Release boundary = no-release`，`C/D coverage from = CLB-36`）推送後之遠端 CI 結果允許於下一次 `plan-status.md` 例行同步補記，不重啟本計劃終止鏈。
5. **ER-05 review:** 本地驗收後必須呼叫 Codex 獨立審查；P0/P1 必關閉並重跑受影響門，僅明確 `PASS` 方可繼續推送；P2 可由具名維護者書面接受。
6. **ER-06 文档与兼容:** 公開契約與運維變更同卡更新對應文檔、OpenAPI snapshot 與 proxy 校驗；不適用則寫 `N/A` 及理由。
7. **ER-07 Libra 提交:** 全三倉皆由 Libra 管理。提交一律使用 `libra add <路徑>` 與 `libra commit -s --conventional -m "..."`（遵守各倉 `commit.gpgSign` / `vault.signing` 規則與 `Signed-off-by`）；一律在 `main` 分支推進，不起新分支與 PR；無版本發版要求時 `Version increment = N/A`（若需 bump 僅允許 patch）。
8. **ER-08 版本与发布:** 本計劃開發卡預設 `Version increment = N/A`，`Release write set` 僅在依賴實際改動導致工具鏈刷新 `Cargo.lock`/`pnpm-lock.yaml` 時包含 lockfile，否則 `N/A`。`no-release` 卡（`CLB-37`）`Release write set = N/A` 且繼承承載卡 `CLB-36` 之 C/D 覆蓋。
9. **ER-09 push 失败:** 非 fast-forward 先合併並重驗；認證／網路失敗不盲目重試。
10. **ER-10 有界重试:** 確定性錯誤不重試；超軸修復新建 `FIX-*` 並將當前卡設 `blocked`；暫時性錯誤最多 5 次、合計不超 30 分鐘。
11. **ER-11 证据卫生:** 禁止將真實密鑰、JWT、presigned URL、未脫敏 payload 或私有絕對路徑寫入計劃正文或證據；以 `scripts/deploy/check-worker-deploy.sh --check-docs` 守門。
12. **ER-12 串行发布:** 全 37 卡嚴格串行提交推送至各倉 `main`，禁止並發推同一倉庫。
13. **ER-13 测试分层:** 每卡跑本卡 focused 門＋所屬倉靜態門（`orion2`/`mega2`: `cargo fmt --all --check`＋clippy；`megaui`: `typecheck`＋`lint:deps`）；命中 `T-1`～`T-6` 時 `orion2` C 組第 5 步改跑全量 `cargo test --workspace` 與 `cargo build --workspace --tests`；`CLB-37` 收口重跑全三倉全量門與實戰 E2E。
14. **ER-14 集成测试执行器:** `orion2` 所有需要 PostgreSQL／RustFS 服務之 ignored 集成測試（`#[ignore = "requires test infrastructure"]`）一律登記於 `scripts/ci/run-integration.sh` 並透過 `RUN_ID=... bash scripts/ci/run-integration.sh </dev/null` 執行驗證（含 readiness 檢查、`evidence ok` 與零殘留清理），禁止跳過執行器宣稱通過。

## 實施順序

`A -> B` 表示 A 必須先於 B。因每張卡均於同變更同步更新 `orion2/docs/plan/plan-status.md` 與本計劃「實施證據匯總」，全 37 張任務卡組成單一嚴格無環串行鏈（符合 `G-10`）。

```text
Phase 1 (orion2 查詢 API、0004 遷移、head_revision 契約與手動觸發水位、Retry 冪等、規範 V2 入站、Outbox 分派、Redrive 與 Worker CL 拉碼，9 卡):
  CLB-01 -> CLB-02 -> CLB-03 -> CLB-04 -> CLB-05 -> CLB-06 -> CLB-07 -> CLB-08 -> CLB-09

Phase 2 (mega2 遷移與實體、`[ci_checks]` 設定、`[webhook_delivery]` 設定、規範 V2 CI 回呼、強制 Cedar ci-authz、原子 head_revision/失效/外箱、安全 CL DTO、B3 閘門與 Webhook 外箱分派，9 卡):
  CLB-09 -> CLB-10 -> CLB-11 -> CLB-12 -> CLB-13 -> CLB-14 -> CLB-15 -> CLB-16 -> CLB-17 -> CLB-18

Phase 3 (megaui Engine/BFF：orion2 Client/JWT、全站規範來源 CSRF、mega2 CL Client、無寫回投影、強制 Cedar 授權層、Checks、Trigger、Orion Tasks/Targets/Workers 讀、Retry/Cancel 寫、SSE 引擎與路由，14 卡):
  CLB-18 -> CLB-19 -> CLB-20 -> CLB-21 -> CLB-22 -> CLB-23 -> CLB-24 -> CLB-25 -> CLB-26 -> CLB-27 -> CLB-28 -> CLB-29 -> CLB-30 -> CLB-31 -> CLB-32

Phase 4 (megaui 前端介面：CL Checks 真實目標/控制/即時日誌與 Merge Box CI 閘門，2 卡):
  CLB-32 -> CLB-33 -> CLB-34

Phase 5 (全鏈路 Review＋Cedar Enforce 模式 Compose 參數化、真實 Buck2 CL E2E 煙霧與跨倉文檔收口，3 卡):
  CLB-34 -> CLB-35 -> CLB-36 -> CLB-37
```

### 依賴登記表

| ID | 方向 | 類型 | 對象 | Owner | 可用判據 | 失敗策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付控制面與執行器 | `orion2`（PT-01～PT-05，`orion-contracts`/`db`/`logs`/`server`/`worker`） | `orion2` maintainer | `cargo test --workspace` 通過且 `plan-20261120-worker-runner.md` 38/38 `complete` | 先修復既有回歸再開始 Phase 1 |
| DEP-02 | incoming | 基礎設施 | Docker Engine + `docker compose` v2 + PostgreSQL / RustFS / `/dev/fuse` | workspace maintainer | `scripts/test-infra/check-ready.sh` 與 `docker compose version` | 集成與 E2E 聯調卡設 `blocked` |
| DEP-CLB-01 | bidirectional | 協同倉庫 | `../mega2`（v0.44.0，`c8b49fc`） | `mega2` maintainer（本計劃授權修改） | `libra status` 乾淨且 `cargo check` 可編譯 | 記錄阻斷並隔離修改 |
| DEP-CLB-02 | bidirectional | 協同倉庫 | `../megaui`（`16ac5e7`） | `megaui` maintainer（本計劃授權修改） | `libra status` 乾淨且 `pnpm --dir ../megaui turbo run typecheck` 通過 | 記錄阻斷並隔離修改 |
| DEP-CLB-03 | incoming | 工具鏈 | 本機 `libra` CLI、`deploy/Dockerfile.buck2` 與 `../scorpiofs` | workspace maintainer | `libra --version`、`docker compose -f deploy/compose.fullstack-debug.yaml config` | 實戰 E2E 卡設 `blocked` |

### 發布分組與併發窗口

| ID | 成員 | 發布點 | 窗口內禁止 | 失敗時 |
|---|---|---|---|---|
| 獨立切片卡（36 張 `independent` + 1 張 `no-release`） | `CLB-01`～`CLB-37`（`CLB-37` 為 `no-release`，`C/D coverage from: CLB-36`） | 各自獨立 review、驗收、簽名提交與推送至對應倉庫 `main` | 禁止並發修改同一倉庫或共享之 `plan-status.md`；禁止於 `CLB-35` 前開啟 `mega2` 預設 `[ci_checks].enabled = true` | 業務代碼卡採 `revert`，遷移卡（`CLB-03`、`CLB-10`）採 `forward-only` 前滾修復 |

發布者為單一協調者，依 `ER-12` 嚴格串行提交與推送。

### Phase 1: `orion2` 查詢 API、0004 遷移、`head_revision` 契約、Retry 冪等、規範 V2 入站、Outbox／Redrive 與 Worker CL 拉碼（`CLB-01`～`CLB-09`）

- 入口條件：`DEP-01`、`DEP-02` 就緒，`orion2` 工作樹乾淨。
- **退出條件：** `CLB-01`～`CLB-09` 全數通過各自獨立非零守衛與 `scripts/ci/run-integration.sh` 集成驗收。

### Phase 2: `mega2` 遷移與設定、規範 V2 回呼、強制 Cedar `ci-authz`、原子 `head_revision`／失效／外箱、安全 DTO、合併閘門與 Webhook 分派（`CLB-10`～`CLB-18`）

- 入口條件：`CLB-09` 與 `DEP-CLB-01` 就緒，`../mega2` 工作樹乾淨。
- **退出條件：** `CLB-10`～`CLB-18` 全數通過單元／DB 測試且預設關閉旗標下零回歸。

### Phase 3: `megaui` `orion2` Client/JWT、全站規範來源 CSRF、無寫回 `mega2` CL 投影與強制 Cedar 資源授權 BFF／SSE（`CLB-19`～`CLB-32`）

- 入口條件：`CLB-18` 與 `DEP-CLB-02` 就緒，`../megaui` 工作樹乾淨。
- **退出條件：** `CLB-19`～`CLB-32` 全數通過獨立非零 Vitest 守衛、`lint:deps` 與 `typecheck`。

### Phase 4: `megaui` 前端 CL Checks／即時日誌與 Merge Box CI 閘門介面（`CLB-33`～`CLB-34`）

- 入口條件：`CLB-32` 完成。
- **退出條件：** `CLB-33`～`CLB-34` 全數通過 Vitest、`typecheck`、`lint:deps` 與 `turbo run build`，既有 `data-mega-cls` 選擇器零破壞。

### Phase 5: 全鏈路 Review＋Cedar Enforce 模式 Compose、實戰 CL→Buck2→Mega2→MegaUI E2E 與收口（`CLB-35`～`CLB-37`）

- 入口條件：`CLB-34`、`DEP-02`、`DEP-CLB-03` 就緒。
- **退出條件：** `scripts/deploy/cl-e2e-smoke.sh` 實戰通過零殘留、既有 trunk `fullstack-debug.sh smoke` 零回歸、跨三倉全量門與文檔衛生全綠，全部 37 卡達 `done / complete`。

## 任務卡

任務 ID 被引用後不重排。拆出的新卡追加編號。執行順序以依賴邊為準。

### 任務卡粒度規則（强制）

- **G-01 单一行为轴：** 一張卡只有一個可獨立恢復的行為軸。`Rollback mode` 為 `revert`、`forward-only`、`compensating`、`immutable-release` 之一。
- **G-02 完整可交付：** 同一行為軸的實現、測試和必要文檔在同一張卡。
- **G-03 条目上限：** 按獨立 pass/fail 謂詞計數（每條 checkbox 嚴格對應單一可證偽謂詞）。ER-04 強制門和 ER-06 同卡文檔門不計入。`implementation`/`migration` 上限 `8/8`，`docs` 上限 `20/20`。
- **G-04 规模：** 開工卡僅允許 `S` 或 `M`。`S` `<= 2` 落點、`<= 3` 生產檔、無公開變更；`M` `<= 4` 落點、`<= 12` 生產檔、最多 1 處公開行為變化。測試、強制文檔與 lockfile 不計入生產檔數但必列於寫集。
- **G-05 可独立执行：** 不依賴「見上卡」；`Verification` 為可複製命令。
- **G-06 依赖无环：** 依賴僅引用任務 ID 或 `DEP-*`，與「實施順序」一致。
- **G-07 发布切片：** 程式碼卡為 `independent`；`docs` 卡為 `no-release`。
- **G-07a：** 不得以批次收口推遲本卡已宣告的發布動作。
- **G-08 家族卡：** 跨倉協議變更皆採預設關閉向後相容旗標，確保每卡可獨立安全發布。
- **G-09 拆分：** 原編號留給主軸，新卡追加編號並於修訂歷史記 UTC 時間。
- **G-10 写集：** 全 37 卡採單串行鏈消除寫集交集。
- **G-11 任务类型：** `implementation`、`migration`、`docs`；`migration` 明確宣告 `GC-13` 資料庫作用域。

#### 粒度反模式速查

| 反模式 | 處理 |
|---|---|
| 巨型卡／多公開變化混裝 | 每張 `M` 卡嚴格限單一行為軸與最多 1 處公開契約變更 |
| 單一 checkbox 塞入多條獨立謂詞 | 每條 AC 嚴格撰寫為單一可證偽謂詞，逐條精算 `AC <= 8` |
| 幽靈驗收或合併守衛遮蔽 0 測試 | 每個 `--test` target 與每個 filter 均獨立執行並單獨斷言非零通過數 |
| 繞過 `ER-14` 直跑 ignored 測試 | `orion2` 需服務測試一律登記並經 `scripts/ci/run-integration.sh` 驗證 |

#### Verification 判定口徑

多目標／多過濾測試一律逐項單獨執行並各自斷言非零通過數（禁止合併擷取輸出讓其一遮蔽另一項 0 測試）：
```bash
for t in <target1> <target2>; do
  out="$(cargo test -p <crate> --test "$t" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1
done
```
`vitest` 每個指定測試檔／目錄同樣獨立斷言 `Tests[[:space:]]+[1-9][0-9]* passed`；`rg` 零命中守衛必區分退出碼 `0`/`1`/`>1`；`orion2` 需服務測試透過 `scripts/ci/run-integration.sh` 執行並核驗 `evidence ok`。

#### 字段全局默認與例外

取默認值的欄位以模板定義為準：
- **Release boundary 默認:** `independent`（`CLB-37` 為 `no-release`）
- **Task type 默認:** `implementation`
- **Rollback mode 默認:** `revert`
- **Migration and rollback 默認:** `N/A：無 schema 遷移`
- **Security and privacy 默認:** 繼承 `GC-07`、`GC-11`、`ER-11`
- **Performance budget 默認:** 繼承 `GC-10`
- **Version increment 默認:** `N/A`
- **Release write set 默認:** 依賴變更導致工具鏈更新 `Cargo.lock`/`pnpm-lock.yaml` 時包含，否則 `N/A`

本計劃 **0 個規則 waiver（無 `EX-*`）**。

#### 任務卡粒度審計表

| 任務 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| `CLB-01` | `implementation` | GET /v1/tasks list API | `revert` | `yes` | `yes` | `6/8` | `3/8` | `3/6` | `M` | `DEP-01, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-02` | `implementation` | GET /v1/workers/status API | `revert` | `yes` | `yes` | `5/8` | `3/8` | `4/8` | `M` | `CLB-01, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-03` | `migration` | orion-db 0004 CL CI bridge, watermarks, replay and lease-fenced outbox | `forward-only` | `yes` | `yes` | `7/8` | `2/8` | `1/6` | `M` | `CLB-02, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-04` | `implementation` | TaskSourceRef head_revision contract and POST /v1/tasks watermark check | `revert` | `yes` | `yes` | `6/8` | `3/8` | `3/5` | `M` | `CLB-03, DEP-02` | serial | `independent` | `CLB-03` | `N/A` |
| `CLB-05` | `implementation` | idempotent retry with Idempotency-Key and stale watermark guard | `revert` | `yes` | `yes` | `6/8` | `2/8` | `2/2` | `M` | `CLB-04, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-06` | `implementation` | orion-server canonical V2 CL webhook ingress and watermark ordering | `revert` | `yes` | `yes` | `7/8` | `4/8` | `3/6` | `M` | `CLB-05, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-07` | `implementation` | durable CI callback outbox dispatcher with lease_epoch fencing | `revert` | `yes` | `yes` | `6/8` | `3/8` | `1/6` | `M` | `CLB-06, DEP-02` | serial | `independent` | `CLB-06` | `N/A` |
| `CLB-08` | `implementation` | orion-server dead-letter outbox redrive endpoint | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/3` | `M` | `CLB-07, DEP-02` | serial | `independent` | `CLB-06` | `N/A` |
| `CLB-09` | `implementation` | orion-worker libra refs/cl fetch verification | `revert` | `yes` | `yes` | `4/8` | `2/8` | `1/1` | `S` | `CLB-08, DEP-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-10` | `migration` | mega2 head_revision, CI columns, nonces and lease_epoch outbox schema migration | `forward-only` | `yes` | `yes` | `5/8` | `2/8` | `2/9` | `M` | `CLB-09, DEP-CLB-01` | serial | `independent` | `CLB-10` | `N/A` |
| `CLB-11` | `implementation` | mega2 ci_checks config model, validation and redaction | `revert` | `yes` | `yes` | `5/8` | `2/8` | `1/3` | `S` | `CLB-10, DEP-CLB-01` | serial | `independent` | `CLB-11` | `N/A` |
| `CLB-12` | `implementation` | mega2 webhook_delivery config model and hard-bound startup validation | `revert` | `yes` | `yes` | `7/8` | `2/8` | `1/2` | `S` | `CLB-11, DEP-CLB-01` | serial | `independent` | `CLB-11` | `N/A` |
| `CLB-13` | `implementation` | mega2 canonical V2 PUT /checks/ci endpoint and monotonic state machine | `revert` | `yes` | `yes` | `8/8` | `3/8` | `4/4` | `M` | `CLB-12, DEP-CLB-01` | serial | `independent` | `N/A` | `N/A` |
| `CLB-14` | `implementation` | mega2 fail-closed enforced Cedar GET /cl/{link}/ci-authz endpoint | `revert` | `yes` | `yes` | `6/8` | `2/8` | `2/2` | `M` | `CLB-13, DEP-CLB-01` | serial | `independent` | `CLB-20` | `N/A` |
| `CLB-15` | `implementation` | mega2 atomic head_revision increment, CI invalidation and transactional outbox enqueue | `revert` | `yes` | `yes` | `5/8` | `2/8` | `3/4` | `M` | `CLB-14, DEP-CLB-01` | serial | `independent` | `CLB-10` | `N/A` |
| `CLB-16` | `implementation` | mega2 non-panicking Condition conversion and additive CL DTO metadata | `revert` | `yes` | `yes` | `4/8` | `2/8` | `2/3` | `M` | `CLB-15, DEP-CLB-01` | serial | `independent` | `CLB-10` | `N/A` |
| `CLB-17` | `implementation` | mega2 enabled-gated Merge Box and B3 exact head_revision merge gate | `revert` | `yes` | `yes` | `6/8` | `2/8` | `4/4` | `M` | `CLB-16, DEP-CLB-01` | serial | `independent` | `N/A` | `N/A` |
| `CLB-18` | `implementation` | mega2 WebhookService 90s lease_epoch outbox worker, fresh V2 signing and DNS pinning | `revert` | `yes` | `yes` | `7/8` | `2/8` | `3/3` | `M` | `CLB-17, DEP-CLB-01` | serial | `independent` | `N/A` | `N/A` |
| `CLB-19` | `implementation` | megaui server-only orion2 client and 60s JWT | `revert` | `yes` | `yes` | `6/8` | `3/8` | `2/6` | `M` | `CLB-18, DEP-CLB-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-20` | `implementation` | megaui canonical-origin CSRF guard across all /api/mega/ mutations | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/2` | `M` | `CLB-19, DEP-CLB-02` | serial | `independent` | `CLB-16` | `N/A` |
| `CLB-21` | `implementation` | megaui engine mega2 CL and ci-authz client | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/3` | `M` | `CLB-20, DEP-CLB-02` | serial | `independent` | `CLB-16` | `N/A` |
| `CLB-22` | `implementation` | megaui live non-mutating mega2 CL projection and route wiring | `revert` | `yes` | `yes` | `6/8` | `3/8` | `2/3` | `M` | `CLB-21, DEP-CLB-02` | serial | `independent` | `CLB-16` | `N/A` |
| `CLB-23` | `implementation` | megaui shared fail-closed Cedar resource authz module | `revert` | `yes` | `yes` | `5/8` | `3/8` | `1/1` | `S` | `CLB-22, DEP-CLB-02` | serial | `independent` | `CLB-20` | `N/A` |
| `CLB-24` | `implementation` | megaui GET /api/mega/cls/[n]/checks real aggregation | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/2` | `M` | `CLB-23, DEP-CLB-02` | serial | `independent` | `CLB-20` | `N/A` |
| `CLB-25` | `implementation` | megaui POST /api/mega/cls/[n]/checks/trigger with CSRF, Cedar write authz and head_revision | `revert` | `yes` | `yes` | `8/8` | `3/8` | `1/1` | `M` | `CLB-24, DEP-CLB-02` | serial | `independent` | `CLB-20` | `N/A` |
| `CLB-26` | `implementation` | megaui /api/mega/orion/tasks read BFF routes | `revert` | `yes` | `yes` | `6/8` | `3/8` | `1/3` | `M` | `CLB-25, DEP-CLB-02` | serial | `independent` | `CLB-26` | `N/A` |
| `CLB-27` | `implementation` | megaui GET /api/mega/orion/attempts/[attemptId]/targets BFF route | `revert` | `yes` | `yes` | `6/8` | `3/8` | `1/1` | `S` | `CLB-26, DEP-CLB-02` | serial | `independent` | `CLB-26` | `N/A` |
| `CLB-28` | `implementation` | megaui GET /api/mega/orion/workers/status BFF route | `revert` | `yes` | `yes` | `5/8` | `3/8` | `1/1` | `S` | `CLB-27, DEP-CLB-02` | serial | `independent` | `CLB-26` | `N/A` |
| `CLB-29` | `implementation` | megaui POST /api/mega/orion/tasks/[taskId]/retry BFF route | `revert` | `yes` | `yes` | `8/8` | `3/8` | `1/1` | `S` | `CLB-28, DEP-CLB-02` | serial | `independent` | `CLB-27` | `N/A` |
| `CLB-30` | `implementation` | megaui POST /api/mega/orion/tasks/[taskId]/cancel BFF route | `revert` | `yes` | `yes` | `7/8` | `3/8` | `1/1` | `S` | `CLB-29, DEP-CLB-02` | serial | `independent` | `CLB-27` | `N/A` |
| `CLB-31` | `implementation` | megaui backpressure-decoupled SSE proxy engine | `revert` | `yes` | `yes` | `6/8` | `3/8` | `1/1` | `S` | `CLB-30, DEP-CLB-02` | serial | `independent` | `CLB-23` | `N/A` |
| `CLB-32` | `implementation` | megaui SSE log route wiring with session and Cedar authz recheck | `revert` | `yes` | `yes` | `8/8` | `3/8` | `1/1` | `M` | `CLB-31, DEP-CLB-02` | serial | `independent` | `CLB-23` | `N/A` |
| `CLB-33` | `implementation` | megaui CL Checks live targets, controls and SSE log UI | `revert` | `yes` | `yes` | `6/8` | `3/8` | `2/4` | `M` | `CLB-32, DEP-CLB-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-34` | `implementation` | megaui Merge Box CI gate and CL list CI badge | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/5` | `M` | `CLB-33, DEP-CLB-02` | serial | `independent` | `N/A` | `N/A` |
| `CLB-35` | `implementation` | fullstack-debug Compose review and Cedar parameterization | `revert` | `yes` | `yes` | `5/8` | `3/8` | `2/3` | `M` | `CLB-34, DEP-02, DEP-CLB-03` | serial | `independent` | `N/A` | `N/A` |
| `CLB-36` | `implementation` | full-stack live 15-container CL->Buck2->Mega2->MegaUI E2E smoke | `revert` | `yes` | `yes` | `7/8` | `3/8` | `1/1` | `M` | `CLB-35, DEP-02, DEP-CLB-03` | serial | `independent` | `N/A` | `N/A` |
| `CLB-37` | `docs` | CL pipeline ops guide and tri-repo closeout | `revert` | `yes` | `yes` | `6/20` | `5/20` | `2/0` | `S` | `CLB-36` | serial | `no-release` | `N/A` | `N/A` |

### Task CLB-01: `orion2` `GET /v1/tasks` 任務列表與篩選 API

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-contracts`、`orion-db` 與 `orion-server` 實作 `GET /v1/tasks`（`task.read` JWT），支援按 `cl_link`/`commit_sha`/`repo_path`/`status`/`attempt_id` 篩選與 `(created_at DESC, task_id DESC)` 鍵集游標分頁（`limit 1..=100`，預設 `50`）；其中 `attempt_id` 篩選透過 `EXISTS (SELECT 1 FROM build_attempts ...)` 匹配所屬環境下**任意歷史或最新 attempt** 並返回其所屬任務（含 `source.cl_link` 與 `matched_attempt_id`），並同步 OpenAPI／schema snapshot、`scripts/ci/run-integration.sh` 與 `docs/api/`。

**Out of scope:** 不包含 `GET /v1/workers/status`（`CLB-02`）或 DB 遷移（`CLB-03`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` `/v1/tasks` 僅掛載 `POST` | `orion2/crates/orion-server/src/http.rs:247` |
| `0003_source_binding.sql` 已建 `idx_tasks_env_cl_created` 與 `idx_tasks_env_repo_commit_created` | `orion2/crates/orion-db/migrations/0003_source_binding.sql:52-56` |

**Acceptance criteria:**

- [x] `orion-contracts` 新增 `TaskSummaryItem`（含可選 `matched_attempt_id`）與 `TaskListResponse`（`namespace = "orion.v1"`、`version = 1`、`#[serde(deny_unknown_fields)]`）並同步 OpenAPI 與 JSON Schema snapshot。
- [x] `orion-db` 新增 `list_tasks`，依 `environment_id` 隔離並支援 `cl_link`/`commit_sha`/`repo_path`/`status` 篩選與 `(created_at DESC, task_id DESC)` 穩定鍵集分頁。
- [x] `list_tasks` 收到 `attempt_id` 篩選時，以 `EXISTS (SELECT 1 FROM build_attempts ba WHERE ba.environment_id = t.environment_id AND ba.task_id = t.task_id AND ba.attempt_id = $attempt_id)` 匹配**任意歷史或最新 attempt**，返回所屬任務（含 `source.cl_link`、`matched_attempt_id` 與最新 `attempt_id`）；跨環境或未知 `attempt_id` 回空列表。
- [x] `orion-server` 掛載 `GET /v1/tasks`（`task.read`），非法 `limit`（`0` 或 `> 100`）、非法游標或非法篩選值回 `400 invalid_request`。
- [x] 缺／錯 scope JWT 拒答 `401`，跨環境隔離與「retry 後以舊 `attempt_id` 仍可反查所屬任務與 `source.cl_link`」均通過 `run-integration.sh` 驗證。
- [x] `scripts/deploy/check-proxy.py`、`scripts/ci/run-integration.sh` 與 `docs/api/` 全數同步。

**Verification:**

- [x] `for t in wire_fixtures schema_snapshot; do out="$(cargo test -p orion-contracts --test "$t" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `RUN_ID="clb01-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `for sub in topology tls forwarding; do python3 scripts/deploy/check-proxy.py "$sub" || exit 1; done && python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-1: 修改共享 crate orion-contracts 公開型別`

**Dependencies:** `DEP-01`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-contracts/`, `orion2/crates/orion-db/`, `orion2/crates/orion-server/`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-contracts/src/http.rs`, `crates/orion-contracts/src/lib.rs`, `crates/orion-contracts/src/openapi.rs`, `crates/orion-db/src/tasks.rs`, `crates/orion-db/src/store.rs`, `crates/orion-server/src/http.rs`（6 生產檔）＋測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/` 與 OpenAPI／JSON Schema snapshot；純新增端點向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `limit <= 100`（預設 `50`），命中複合索引（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=GET /v1/tasks list API; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=3; prod-files=6; scope=M; deps=DEP-01,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-02: `orion2` `GET /v1/workers/status` Worker 狀態查詢 API

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-contracts`、`orion-db` 與 `orion-server` 實作 `GET /v1/workers/status`（`task.read` JWT），依 `worker_id ASC` 分頁回傳所屬環境 worker session 狀態與即時連線標記，並同步 OpenAPI／schema snapshot、`deploy/nginx.conf`、`scripts/deploy/check-proxy.py`、`scripts/ci/run-integration.sh` 與 `docs/api/`。

**Out of scope:** 不修改 WebSocket 握手協議或新增 worker 寫入端點。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 僅掛載 `GET /v1/workers` WS 端點 | `orion2/crates/orion-server/src/http.rs:252` |
| `deploy/nginx.conf` 與 `check-proxy.py` 白名單不含 `/v1/workers/status` | `orion2/deploy/nginx.conf:52-55`、`orion2/scripts/deploy/check-proxy.py:23-32` |

**Acceptance criteria:**

- [x] `orion-contracts` 新增 `WorkerSessionItem` 與 `WorkerSessionListResponse`（`namespace = "orion.v1"`、`version = 1`、`#[serde(deny_unknown_fields)]`）並同步 OpenAPI 與 JSON Schema snapshot。
- [x] `orion-db` 新增 `list_worker_sessions`，依 `environment_id` 隔離並按 `worker_id ASC` 鍵集分頁（`limit 1..=100`，預設 `50`）。
- [x] `orion-server` 掛載 `GET /v1/workers/status`（`task.read`），結合 `WorkerRegistry` 回傳 `connected` 布林標記，非法參數回 `400`。
- [x] `deploy/nginx.conf` 加入 `location = /v1/workers/status` 並同步更新 `scripts/deploy/check-proxy.py`。
- [x] 跨環境隔離與未授權 `401` 測試納入 `run-integration.sh` 通過。

**Verification:**

- [x] `for t in wire_fixtures schema_snapshot; do out="$(cargo test -p orion-contracts --test "$t" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `RUN_ID="clb02-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `for sub in topology tls forwarding; do python3 scripts/deploy/check-proxy.py "$sub" || exit 1; done && python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-1: 修改共享 crate orion-contracts 公開型別`

**Dependencies:** `CLB-01`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-contracts/`, `orion2/crates/orion-db/`, `orion2/crates/orion-server/`, `orion2/deploy/nginx.conf`, `orion2/scripts/deploy/check-proxy.py`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-contracts/src/http.rs`, `crates/orion-contracts/src/lib.rs`, `crates/orion-contracts/src/openapi.rs`, `crates/orion-db/src/leases.rs`, `crates/orion-db/src/store.rs`, `crates/orion-server/src/http.rs`, `crates/orion-server/src/ws.rs`, `deploy/nginx.conf`（8 生產檔）＋`check-proxy.py`／測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/`、OpenAPI snapshot 與 `deploy/nginx.conf` 白名單；純新增唯讀端點。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `limit <= 100`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=GET /v1/workers/status API; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=4; prod-files=8; scope=M; deps=CLB-01,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-03: `orion-db` 前向遷移 `0004_cl_ci_bridge.sql` 與水位／重放／`lease_epoch` Outbox 儲存層

**Task type:** `migration`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 為 `orion2` 獨立 PostgreSQL（嚴格遵守 `GC-13`）新增 forward-only 遷移 `0004_cl_ci_bridge.sql`，升級 `tasks`（`idempotency_namespace`、`cl_head_revision`）與 `build_attempts`（`idempotency_key`、`ci_generation`），建立 `cl_head_watermarks`、`webhook_replay_events` 與具 `lease_owner`/`lease_epoch`/`lease_expires_at` 隔離之 `ci_callback_outbox`，並實作所有事務儲存方法（嚴守全域行鎖偏序 `environments < cl_head_watermarks < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`）。

**Out of scope:** 不修改公開 HTTP DTO（`CLB-04`）或新增 HTTP 端點／背景分派器（`CLB-05`～`CLB-08`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-db` 最新遷移為 `0003_source_binding.sql`，無命名空間、水位線、重放表或 CI outbox | `orion2/crates/orion-db/migrations/0003_source_binding.sql:1-82` |

**Acceptance criteria:**

- [x] `0004_cl_ci_bridge.sql` 升級 `tasks`（`idempotency_namespace TEXT NOT NULL DEFAULT 'create_task'`、`cl_head_revision BIGINT`、唯一約束 `(environment_id, idempotency_namespace, idempotency_key)`）並新增 `build_attempts.idempotency_key`（partial unique index）與 `build_attempts.ci_generation`（序列 `build_attempts_ci_gen_seq`）。
- [x] 建立 `cl_head_watermarks(environment_id, cl_link, accepted_head_revision, head_commit_sha, updated_at)` 與 `webhook_replay_events(environment_id, event_id, event_type, body_sha256, task_id, attempt_id, expires_at)`。
- [x] 建立 `ci_callback_outbox`（`UNIQUE (attempt_id, status)`、含 `head_revision`、`nonce`、`lease_owner`、`lease_epoch BIGINT NOT NULL DEFAULT 0`、`lease_expires_at`、`state IN ('pending','delivered','dead_letter')`、`attempt_count`、`next_retry_at`）。
- [x] 實作 `submit_cl_task_with_watermark_in_txn`：依全域行鎖偏序鎖定 `cl_head_watermarks FOR UPDATE`，水位不存在時初始化、低於水位回 `StaleHeadRevision`、等於水位且 commit 不符回 `Conflict`、高於水位推進並原子取消舊 revision 活躍任務。
- [x] 實作 `accept_cl_webhook_in_txn`：先驗 `webhook_replay_events`（同 `event_id` 異 `(event_type, body_sha256)` 回 `Conflict`），並以永久存於 `tasks` 之 `(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:{rev}')` 唯一冪等鍵確保重放表清理後之同 revision ack-loss redrive 零重複建任務。
- [x] 實作 `claim_due_ci_callbacks(limit <= 16, lease_secs)`（原子遞增 `lease_epoch = lease_epoch + 1`）、`lease_epoch` 隔離之 `mark_ci_callback_delivered`/`reschedule_ci_callback`/`mark_ci_callback_dead_letter`（失配回 0 列零覆寫）及有界 `redrive_dead_letter_ci_callbacks(limit <= 100, max_age)`。
- [x] 空庫遷移、`0003 -> 0004` 升級、重放衝突、亂序水位拒收、過期 `lease_epoch` 隔離與 redrive 均納入 `run-integration.sh` 通過。

**Verification:**

- [x] `RUN_ID="clb03-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-1: 修改 crates/orion-db/migrations/**`

**Dependencies:** `CLB-02`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-db/`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-db/migrations/0004_cl_ci_bridge.sql`, `crates/orion-db/src/lib.rs`, `crates/orion-db/src/store.rs`, `crates/orion-db/src/tasks.rs`, `crates/orion-db/src/leases.rs`, `crates/orion-db/src/ci_outbox.rs`（6 生產檔）＋測試／`run-integration.sh`

**Docs and compatibility impact:** `N/A`：純 `orion-db` 內部 forward-only 遷移與儲存方法。

**Rollback mode:** `forward-only`

**Migration and rollback:** 嚴格作用於 `orion2` 獨立 PostgreSQL（`GC-13`），forward-only 前滾修復。

**Security and privacy:** `Inherited`

**Performance budget:** `claim_due_ci_callbacks` 批次 `<= max_in_flight (<= 16)`，`redrive_dead_letter_ci_callbacks` 批次 `<= 100`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=migration; axis=orion-db 0004 CL CI bridge, watermarks, replay and lease-fenced outbox; recovery=forward-only; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=6; scope=M; deps=CLB-02,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-04: `orion2` `TaskSourceRef.head_revision` 契約與 `POST /v1/tasks` 原子水位校驗

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-contracts` 為 `TaskSourceRef` 新增可選欄位 `head_revision: Option<i64>`（`cl_link.is_some()` 時強制必填 `>= 1`，非 CL 任務必須為 `None`），並讓 `orion-server` `POST /v1/tasks` 對 CL 任務透過 `CLB-03` 原子鎖定 `cl_head_watermarks`（處理手動觸發早於 webhook 抵達、拒絕過期手動觸發 `409 stale_head_revision`、高 revision 推進水位並取消舊任務），確保自動與手動觸發皆綁定精確 `head_revision` 並同步 OpenAPI／schema snapshot 與 `docs/api/`。

**Out of scope:** 不修改 `retry`（`CLB-05`）或 webhook 入站（`CLB-06`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `TaskSourceRef` 僅有 `repo_path`/`commit_sha`/`cl_link`/`ref_name`，無 `head_revision` | `orion2/crates/orion-contracts/src/http.rs:20-58` |
| `create_task` 未對 `cl_link` 任務做 `cl_head_watermarks` 序列化校驗 | `orion2/crates/orion-server/src/http.rs:457-515` |

**Acceptance criteria:**

- [x] `TaskSourceRef` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub head_revision: Option<i64>` 並同步 OpenAPI 與 JSON Schema snapshot（非 CL 任務 `head_revision == None` 100% 向後相容）。
- [x] `TaskSourceRef::validate` 強制：`cl_link.is_some()` 必配 `head_revision >= Some(1)`，`cl_link.is_none()` 必為 `head_revision == None`，否則回 `400 invalid_request`。
- [x] `POST /v1/tasks` 收到帶 `cl_link` 任務時原子鎖定 `cl_head_watermarks`：水位未建立時初始化為 `(head_revision, commit_sha)` 並入隊 `ci_callback_outbox(pending)`。
- [x] 手動觸發攜帶低於當前水位之 `head_revision` 時，回 `409 stale_head_revision` 且零建立任務、零取消活躍任務。
- [x] 手動觸發攜帶高於當前水位之 `head_revision` 時，推進水位、原子取消舊 revision 活躍任務並於提交後推播 WS `Cancel`。
- [x] 契約與 `run-integration.sh` 測試覆蓋上述全部路徑（含手動觸發早於 webhook、過期觸發競態 `409` 與回呼外箱攜帶精確 `head_revision`）。

**Verification:**

- [x] `for t in wire_fixtures schema_snapshot; do out="$(cargo test -p orion-contracts --test "$t" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `RUN_ID="clb04-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-1: 修改共享 crate orion-contracts 公開型別`

**Dependencies:** `CLB-03`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-contracts/`, `orion2/crates/orion-db/`, `orion2/crates/orion-server/`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-contracts/src/http.rs`, `crates/orion-contracts/src/openapi.rs`, `crates/orion-db/src/tasks.rs`, `crates/orion-server/src/http.rs`, `crates/orion-server/src/ws.rs`（5 生產檔）＋測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/` 與 OpenAPI／JSON Schema snapshot；非 CL 請求 100% 向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `O(1)` 單行水位鎖定。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=TaskSourceRef head_revision contract and POST /v1/tasks watermark check; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=3; prod-files=5; scope=M; deps=CLB-03,DEP-02; writeset=serial; release=independent; split-from=CLB-03; exception=N/A`

---

### Task CLB-05: `orion-server` `POST /v1/tasks/{task_id}/retry` 可選 `Idempotency-Key` 與過期水位阻斷

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 讓 `POST /v1/tasks/{task_id}/retry` 支援可選 `Idempotency-Key` 標頭與 CL 水位保護：非 CL 任務與省略鍵時維持向後相容；攜帶合法鍵時於 `build_attempts(task_id, idempotency_key)` 冪等重播同一 `attempt_id`；對帶有 `source.cl_link` 之 CL 任務，依全域行鎖偏序先鎖定 `cl_head_watermarks FOR UPDATE`，若 `task.cl_head_revision < accepted_head_revision`（或同 revision commit 不符）一律拒絕回 `409 stale_head_revision`（零建新 attempt），並更新 `docs/api/`。

**Out of scope:** 不修改 `POST /v1/tasks` 或新增端點。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `retry_task` 未讀取 `Idempotency-Key` 且未在重試 CL 任務前核驗 `cl_head_watermarks` | `orion2/crates/orion-server/src/http.rs:378-421` |

**Acceptance criteria:**

- [x] 非 CL 任務省略 `Idempotency-Key` 時與既有行為 100% 一致。
- [x] 攜帶合法 `Idempotency-Key` 重複重試同一 `task_id` 回 `200` 並返回原 `attempt_id` 且零新增 attempt 或 outbox 列。
- [x] 攜帶非法 `Idempotency-Key` 回 `400 invalid_request`。
- [x] 重試具 `source.cl_link` 之任務時，於事務內先鎖定 `cl_head_watermarks FOR UPDATE`：若 `task.cl_head_revision < accepted_head_revision` 拒答 `409 stale_head_revision` 且零新增 attempt 或 outbox 列。
- [x] `run-integration.sh` 測試覆蓋冪等重播、非 CL 兼容、舊 revision 遭取消後重試被拒 `409 stale_head_revision`，以及並發重試與 head 推進競態。
- [x] 更新 `docs/api/` 記錄可選 `Idempotency-Key` 與 `409 stale_head_revision`。

**Verification:**

- [x] `RUN_ID="clb05-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-4: 更新 scripts/ci/run-integration.sh`

**Dependencies:** `CLB-04`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-server/`, `orion2/crates/orion-db/`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-server/src/http.rs`, `crates/orion-db/src/tasks.rs`（2 生產檔）＋測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/`；可選標頭向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=idempotent retry with Idempotency-Key and stale watermark guard; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=CLB-04,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-06: `orion-server` 規範 V2 CL Webhook 入站端點（`POST /v1/integrations/mega2/cl-webhooks`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-server` 新增 `POST /v1/integrations/mega2/cl-webhooks` 與對應設定項，驗證 `ADR-CLB-02` 規範 V2 簽章信封（版本／方法／路徑／時間戳／`X-Mega-Event-Id`／`X-Mega-Event`／body SHA-256，常數時間比對、`±300s`），透過 `CLB-03` 持久重放保護與 `cl_head_watermarks` 單調序列化拒絕亂序舊 revision、取消舊 revision 活躍任務並建立帶 `refs/cl/<link>` 與 `cl_head_revision` 之建置任務，同步更新 `deploy/nginx.conf`、`check-proxy.py`、`run-integration.sh` 與 `docs/api/`。

**Out of scope:** 不實作背景出站分派器（`CLB-07`）或 redrive 端點（`CLB-08`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 無 `mega2` webhook 入站端點與設定 | `orion2/crates/orion-server/src/http.rs:243-256`、`orion2/crates/orion-server/src/config.rs:27-43` |
| `validate_target`、`targets_target_path_check` 與 `validate_worker_target` 均禁止 `..`，故 `ORION_MEGA2_DEFAULT_TARGETS` 預設為合法 Buck2 根包萬用字元 `//:` | `orion2/crates/orion-contracts/src/ids.rs:42-62`、`orion2/crates/orion-db/migrations/0001_schema_v1.sql:135` |

**Acceptance criteria:**

- [x] `ServerConfig` 支援可選 `ORION_MEGA2_CL_WEBHOOK_SECRET`/`_FILE`（設定時強制 `>= 32` bytes 且不入 `Debug`）、`ORION_MEGA2_DEFAULT_ENV_ID`、`ORION_MEGA2_DEFAULT_TARGETS`（預設 `//:`，啟動依 `validate_target` 校驗）、`ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS`（預設 `300`）與 `ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS`（預設 `604800`，啟動強制 `>= 604800` 否則 fail-closed 拒啟）；未設密鑰回 `503 unavailable`。
- [x] 以規範 V2 信封 `"orion-mega-v2\nPOST\n/v1/integrations/mega2/cl-webhooks\n{ts}\n{event_id}\n{event}\n{body_sha256}"` 常數時間驗簽與 `±max_skew` 時間戳；缺漏、過期、錯誤或標頭替換一律回 `401 invalid_signature`。
- [x] 僅受理 `cl.created`/`cl.updated` 且 `cl.status == "open"` 與 `cl.head_revision >= 1`（其餘回 `200 { action: "ignored" }` 並同事務佔位防 `event_id` 重用），建立任務綁定 `cl_head_revision` 與 `ref_name = "refs/cl/<link>"`。
- [x] 相同 `X-Mega-Event-Id` 同 `(event, body_sha256)` 冪等回原 `(task_id, attempt_id)`，異內容回 `409 conflict`；即使模擬重放記錄已過期刪除，同 `(cl_link, head_revision, commit_sha)` 經由永久 `tasks` 唯一鍵 `(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:{rev}')` 仍回 `200 { action: "deduplicated", task_id, attempt_id }` 零建重複任務。
- [x] 低於 `cl_head_watermarks.accepted_head_revision` 之亂序事件回 `200 { action: "ignored_stale_revision" }` 且零取消較新任務；較高 revision 原子取消舊任務並提交後推播 WS `Cancel` 與派發新任務。
- [x] `deploy/nginx.conf` 掛載 `location = /v1/integrations/mega2/cl-webhooks`（轉發 `X-Mega-*`）並通過 `check-proxy.py`。
- [x] 單元與 `run-integration.sh` 測試覆蓋 `ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS < 604800` 啟動拒絕、標頭替換 `401`、重放衝突 `409`、刪除重放列後模擬 ack-loss redrive（同 revision `deduplicated` 與 head 推進後 `ignored_stale_revision` 均零重複任務）、亂序 `B(2) -> A(1)`、`A(1) -> B(2) -> A(3)` 與並發同 CL 事件序列化。

**Verification:**

- [x] `out="$(cargo test -p orion-server --lib mega2_webhook 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `RUN_ID="clb06-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `for sub in topology tls forwarding; do python3 scripts/deploy/check-proxy.py "$sub" || exit 1; done`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-4: 更新 scripts/ci/run-integration.sh`

**Dependencies:** `CLB-05`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-server/`, `orion2/deploy/nginx.conf`, `orion2/scripts/deploy/check-proxy.py`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-server/src/config.rs`, `crates/orion-server/src/http.rs`, `crates/orion-server/src/lib.rs`, `crates/orion-server/src/mega2_webhook.rs`, `deploy/nginx.conf`, `crates/orion-server/Cargo.toml`（6 生產檔）＋`check-proxy.py`／測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/`、`deploy/nginx.conf` 與 `check-proxy.py`；純新增入站路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範 V2 信封、body `<= 65536` bytes、持久重放保護與常數時間比對（`GC-07`）。

**Performance budget:** 單次事件 `O(1)` 事務（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server canonical V2 CL webhook ingress and watermark ordering; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=4/8; landing=3; prod-files=6; scope=M; deps=CLB-05,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-07: `orion-server` 持久 `ci_callback_outbox` `lease_epoch` 隔離背景分派器

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-server` 實作可選背景 CI 回呼分派器（由 `ORION_MEGA2_CALLBACK_BASE_URL` 與 `ORION_MEGA2_CALLBACK_SECRET`/`_FILE` 控制）：以 `45s` 租約（`> 10s` 單請求逾時）＋遞增 `lease_epoch` 領取 `ci_callback_outbox`，首次投遞前於 `0005_ci_outbox_payload.sql` 新增之 `payload_json` 原子凍結不可變 payload bytes，每次嘗試皆以新鮮時間戳計算規範 V2 簽章信封（保留不可變 `nonce` 與 payload）送出 `PUT {base}/api/v1/cl/{link}/checks/ci`，全部確認／退避／轉 `dead_letter` 皆受 `lease_epoch` 隔離，並納入優雅關機生命週期。

**Out of scope:** 不新增 redrive HTTP 端點（由 `CLB-08` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 無出站 CI 回呼分派器與設定 | `orion2/crates/orion-server/src/config.rs:27-43`、`orion2/crates/orion-server/src/lib.rs:1-140` |

**Acceptance criteria:**

- [x] `ServerConfig` 支援可選 `ORION_MEGA2_CALLBACK_BASE_URL`（僅允無路徑前綴之 HTTPS 或 loopback HTTP；設定時必配 `>= 32` bytes `ORION_MEGA2_CALLBACK_SECRET`/`_FILE`）、`ORION_MEGA2_DETAILS_URL_BASE`、`ORION_MEGA2_CALLBACK_TIMEOUT_SECS`（`∈ [2, 15]`，預設 `10`）、`ORION_MEGA2_OUTBOX_LEASE_SECS`（預設 `45`）、`ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT`（`∈ [1, 16]`，預設 `8`），啟動強制校驗 **`outbox_lease_secs >= callback_timeout_secs + 30`** 否則 fail-closed 拒絕啟動。
- [x] 分派器使用 `Policy::none()` 與配置之單請求逾時之 `reqwest::Client`，首次送出前以 `lease_epoch` 隔離凍結 `payload_json`，每次投遞嘗試（含重試）以新鮮 `Utc::now().timestamp()` 計算規範 V2 信封 `"orion-mega-v2\nPUT\n/api/v1/cl/{link}/checks/ci\n{ts}\n{nonce}\n\n{body_sha256}"` 送出 `X-Orion-Timestamp`、`X-Orion-Nonce`、`X-Orion-Signature-V2`。
- [x] 每輪最多領取 **`batch_size = max_in_flight`（預設 `8`，上限 `16`）** 筆並以有界並發 `JoinSet` 同時派發（消除批次內序行隊頭排隊等待），每次領取原子遞增 `lease_epoch`。
- [x] `200`、白名單認定之永久性 `409`（`stale_head_revision`/`cl_not_open`/`stale_commit`/`already_terminal`/`nonce_conflict`）與 `404(cl_not_found)` 均經 `lease_epoch` 隔離標記終態結案（停止重試並記錄結構化原因）；未認定 `404`/`409` 與 `503`/`5xx`/`429`/網路錯經 `lease_epoch` 隔離指數退避（`2s..=60s`，20 次後轉 `dead_letter`）；過期持有者寫入影響 0 列絕不覆寫接手者狀態。
- [x] 任務建立／領取／完成／取消時以 `Notify` 喚醒分派器，並綁定 `orion-server` shutdown token 優雅退出（`GC-09`）。
- [x] 單元與 `run-integration.sh` 測試覆蓋非法 `lease < timeout + 30` 與帶路徑前綴 URL 啟動拒絕、規範 V2 簽章、有界並發批次派發、重試新鮮時間戳與重啟改設定後凍結 payload 不變、永久 `409`/`404` 停止重試與未認定 `404`/`409` 續重試、過期 `lease_epoch` 無法確認 `409`（0 列更新）與在途請求優雅關機。

**Verification:**

- [x] `out="$(cargo test -p orion-server --lib ci_callback 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `RUN_ID="clb07-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-1: 新增前向遷移 0005_ci_outbox_payload.sql；T-4: 更新 scripts/ci/run-integration.sh`

**Dependencies:** `CLB-06`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-db/`, `orion2/crates/orion-server/`, `orion2/scripts/test-infra/assert-schema.sh`, `orion2/scripts/ci/run-integration.sh`, `orion2/scripts/ci/validate-workflow.py`, `orion2/docs/operations/server.md`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-server/Cargo.toml`, `crates/orion-server/src/config.rs`, `crates/orion-server/src/ci_callback.rs`, `crates/orion-server/src/http.rs`, `crates/orion-server/src/ws.rs`, `crates/orion-server/src/lib.rs`（6 生產檔）＋測試／`run-integration.sh`／`docs/operations/server.md`

**Docs and compatibility impact:** 更新 `orion2/docs/operations/server.md`；純可選背景分派器，無新增公開 HTTP 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範路徑綁定 V2 簽章、禁重導向、密鑰不入 `Debug`/日誌（`GC-07`）。

**Performance budget:** 每輪領取 `<= max_in_flight`（預設 `8`、上限 `16`）並發派發，強制 `lease >= timeout + 30s`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=durable CI callback outbox dispatcher with lease_epoch fencing; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=6; scope=M; deps=CLB-06,DEP-02; writeset=serial; release=independent; split-from=CLB-06; exception=N/A`

---

### Task CLB-08: `orion-server` `POST /v1/integrations/mega2/outbox/redrive` Dead-Letter 恢復端點

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion-server` 新增受 `task.write` JWT 保護之 `POST /v1/integrations/mega2/outbox/redrive` 端點（嚴格限定 `claims.environment_id`、`limit 1..=100`），將 `dead_letter` 狀態之 `ci_callback_outbox` 列重排為 `pending`（重置 `attempt_count = 0`、`next_retry_at = now()`，保留不可變 `nonce` 與 payload）並即時喚醒分派器以新鮮時間戳重新簽章送達，同步更新 `deploy/nginx.conf`、`check-proxy.py` 與 `docs/api/`。

**Out of scope:** 不修改 `mega2` 端點。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 無 `dead_letter` outbox 恢復端點 | `orion2/crates/orion-server/src/http.rs:243-256` |

**Acceptance criteria:**

- [x] 掛載 `POST /v1/integrations/mega2/outbox/redrive`（要求 `task.write` JWT），非法 `limit`（`0` 或 `> 100`）回 `400 invalid_request`。
- [x] 啟動強制校驗 `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS ∈ [3600, 604800]`（預設 `604800`，違規 fail-closed 拒啟）；端點僅重排所屬 `claims.environment_id` 且未超齡之 `dead_letter` 列為 `pending` 並立即喚醒 `CLB-07` 分派器，超齡列跳過並回傳 `{ redriven_count, skipped_expired_count }`。
- [x] 重排後分派器以**新鮮時間戳與重算之規範 V2 簽章**（保留原 `nonce` 與 payload）成功送達 `mega2`，克服逾越 `300s` 簽章窗之有界長斷線。
- [x] 同步更新 `deploy/nginx.conf`、`scripts/deploy/check-proxy.py` 與 `docs/api/`。
- [x] `run-integration.sh` 測試覆蓋非法 `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS > 604800` 啟動拒絕、跨環境隔離、未授權 `401`、超齡列計入 `skipped_expired_count` 與模擬逾 `300s` 斷線後 redrive 收斂至 `delivered`。

**Verification:**

- [x] `RUN_ID="clb08-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `for sub in topology tls forwarding; do python3 scripts/deploy/check-proxy.py "$sub" || exit 1; done`
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`

**Full-suite trigger:** `T-4: 更新 scripts/ci/run-integration.sh`

**Dependencies:** `CLB-07`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-server/`, `orion2/deploy/nginx.conf`, `orion2/scripts/deploy/check-proxy.py`, `orion2/scripts/ci/run-integration.sh`, `orion2/docs/api/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-server/src/http.rs`, `crates/orion-server/src/ci_callback.rs`, `deploy/nginx.conf`（3 生產檔）＋`check-proxy.py`／測試／`run-integration.sh`／`docs/api/`

**Docs and compatibility impact:** 更新 `orion2/docs/api/`、`deploy/nginx.conf` 與 `check-proxy.py`；純新增恢復端點。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 需 `task.write` JWT 並按 `claims.environment_id` 隔離（`GC-07`）。

**Performance budget:** 單次 redrive 批次 `<= 100`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server dead-letter outbox redrive endpoint; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=CLB-07,DEP-02; writeset=serial; release=independent; split-from=CLB-06; exception=N/A`

---

### Task CLB-09: `orion-worker` `libra` 後端 `refs/cl/<link>` 未合併 CL 拉碼驗證與修復

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實測並加固 `crates/orion-worker/src/libra.rs` 對未合併 CL 引用（`source.ref_name = Some("refs/cl/<link>")`、`source.cl_link = Some("<link>")`）的兩段 `libra fetch` 與 `switch --detach <commit_sha>` 行為，並於 `crates/orion-worker/tests/libra_to_buck2.rs` 新增僅存在於 `refs/cl/<link>`（不在 `main`）之未合併 commit 真實拉碼＋建置回歸測試。

**Out of scope:** 不修改 `scorpiofs` MST/2 後端（`DEFER-WK-07`），不修改 `buck2-agent`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `libra.rs` 尚無針對未合併 `refs/cl/<link>` 之實測覆蓋 | `orion2/crates/orion-worker/src/libra.rs:677-783` |

**Acceptance criteria:**

- [x] 以真實 `libra` CLI 驗證 `fetch_checkout` 面對僅存在於 `refs/cl/<link>` 之未合併 commit 時，成功拉取對象、執行 `switch --detach <commit_sha>` 且驗證 `HEAD == commit_sha`。
- [x] 若真實 `libra fetch` 對 `refs/cl/*` 需顯式 refspec 或 `--no-tags`，於 `libra.rs` 修正並保持既有 branch/commit 拉碼測試全綠。
- [x] `source.cl_link.is_some()` 且 `source.ref_name.is_none()` 時安全推導 `refs/cl/<cl_link>` 並通過 `validate_ref_name`。
- [x] `libra_to_buck2` 新增未合併 `refs/cl/<link>` 端對端測試並透過 `scripts/ci/run-integration.sh` 通過。

**Verification:**

- [x] `out="$(cargo test -p orion-worker --lib libra 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `RUN_ID="clb09-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-08`, `DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/libra.rs`, `orion2/crates/orion-worker/tests/libra_to_buck2.rs`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `crates/orion-worker/src/libra.rs`（1 生產檔）＋`crates/orion-worker/tests/libra_to_buck2.rs`

**Docs and compatibility impact:** `N/A`：純 `orion-worker` 內部拉碼加固與測試。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker libra refs/cl fetch verification; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=CLB-08,DEP-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-10: `mega2` `head_revision`、CI 欄位、重放表與 `lease_epoch` 事務外箱遷移及實體

**Task type:** `migration`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 於 `../mega2` 新增 forward-only SeaORM 遷移 `m20261124_000100_add_cl_ci_check_columns.rs`（`mega_cl.head_revision`、`check_result` CI 欄位、`ci_callback_nonces` 與含 `lease_epoch` 之 `cl_webhook_outbox`）並同步全部 `callisto` 實體定義。

**Out of scope:** 不新增 `[ci_checks]`/`[webhook_delivery]` 設定與驗證（由 `CLB-11`～`CLB-12` 承接）、不掛載 HTTP 端點（`CLB-13`～`CLB-14`）或修改 `WebhookService`（`CLB-18`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega_cl` 缺 `head_revision`，`check_result` 缺 CI 欄位，庫中無 `ci_callback_nonces` 與 `cl_webhook_outbox` | `../mega2/src/callisto/mega_cl.rs:8-27`、`../mega2/src/callisto/check_result.rs:10-21`、`../mega2/src/jupiter/migration/mod.rs:1-60` |

**Acceptance criteria:**

- [x] 新增並於 `src/jupiter/migration/mod.rs` 註冊 forward-only 遷移 `m20261124_000100_add_cl_ci_check_columns.rs`，為 `mega_cl` 新增 `head_revision BIGINT NOT NULL DEFAULT 1`（不觸碰 TP-07 `revision`）。
- [x] 同遷移為 `check_result` 新增 `head_revision BIGINT NOT NULL DEFAULT 0`、`ci_generation BIGINT NOT NULL DEFAULT 0`、`ci_task_id TEXT`、`ci_attempt_id TEXT`、`details_url TEXT`。
- [x] 同遷移建立 `ci_callback_nonces(nonce TEXT PK, cl_link TEXT, body_sha256 TEXT, expires_at TIMESTAMP)`。
- [x] 同遷移建立 `cl_webhook_outbox(id BIGINT PK, event_id TEXT UNIQUE, event_type TEXT, cl_link TEXT, cl_path TEXT, head_revision BIGINT, payload_json TEXT, state TEXT, lease_owner TEXT, lease_epoch BIGINT NOT NULL DEFAULT 0, lease_expires_at TIMESTAMP, attempt_count INT, next_retry_at TIMESTAMP, last_error TEXT, created_at TIMESTAMP, updated_at TIMESTAMP)` 及其 `(state, next_retry_at)` 索引。
- [x] 同步 `callisto` 實體（`mega_cl.rs`、`check_result.rs`、`entity_ext/check_result.rs`、`ci_callback_nonces.rs`、`cl_webhook_outbox.rs`、`mod.rs`、`prelude.rs`）。

**Verification:**

- [x] `out="$(cd ../mega2 && cargo test --lib migration:: 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-09`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/jupiter/migration/`, `../mega2/src/callisto/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/jupiter/migration/m20261124_000100_add_cl_ci_check_columns.rs`, `../mega2/src/jupiter/migration/mod.rs`, `../mega2/src/callisto/mega_cl.rs`, `../mega2/src/callisto/check_result.rs`, `../mega2/src/callisto/entity_ext/check_result.rs`, `../mega2/src/callisto/ci_callback_nonces.rs`, `../mega2/src/callisto/cl_webhook_outbox.rs`, `../mega2/src/callisto/mod.rs`, `../mega2/src/callisto/prelude.rs`（9 生產檔）

**Docs and compatibility impact:** `N/A`：純新增欄位與新表之 forward-only schema 遷移，向後相容。

**Rollback mode:** `forward-only`

**Migration and rollback:** 嚴格作用於 `mega2` 獨立 PostgreSQL（`GC-13`），forward-only；保留所有歷史遷移鏈。

**Security and privacy:** `Inherited`

**Performance budget:** `ci_callback_nonces` 主鍵點查與 `cl_webhook_outbox` `(state, next_retry_at)` 索引（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=migration; axis=mega2 head_revision, CI columns, nonces and lease_epoch outbox schema migration; recovery=forward-only; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=9; scope=M; deps=CLB-09,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-10; exception=N/A`

---

### Task CLB-11: `mega2` `[ci_checks]` 設定模型、啟動校驗與脫敏

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 於 `../mega2/src/config/` 新增預設安全關閉之 `[ci_checks]` 設定結構，實作 fail-closed 啟動校驗（`enabled == true` 必配 `>= 32` bytes `hmac_secret`、收件端重放保留期硬下界 `nonce_retention_secs >= 604800`、保留既有 `[build]`/`[orion_server]` 拒收測試）與 `SecretString` 脫敏。

**Out of scope:** 不新增 `[webhook_delivery]` 設定（由 `CLB-12` 承接）、不掛載 HTTP 端點（`CLB-13`～`CLB-14`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `src/config/model.rs` 尚無 `[ci_checks]` 設定結構、校驗與脫敏規則 | `../mega2/src/config/model.rs:10-650`、`../mega2/src/config/validate.rs:1-120`、`../mega2/src/config/redaction.rs:1-80` |

**Acceptance criteria:**

- [x] `Config` 新增預設安全關閉之 `ci_checks: CiChecksConfig`（`enabled = false`、型別 `Option<SecretString>` 之 `hmac_secret`、`max_skew_secs = 300`、`nonce_retention_secs = 604800`）。
- [x] `validate.rs` 強制 `ci_checks.enabled == true` 時必具 `>= 32` bytes `hmac_secret`，否則啟動 fail-closed 拒絕。
- [x] `validate.rs` 強制收件端重放保留期下界 `ci_checks.nonce_retention_secs >= 604800`（`7d`），低於 `7d` 一律啟動拒絕。
- [x] `validate.rs` 保留既有 `[build]` 與 `[orion_server]` 舊設定節 fail-closed 拒絕回歸測試。
- [x] `redaction.rs` 對 `ci_checks.hmac_secret` 完整脫敏（序列化與日誌輸出均不洩漏明文）。

**Verification:**

- [x] `out="$(cd ../mega2 && cargo test --lib config:: 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-10`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/config/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/config/model.rs`, `../mega2/src/config/validate.rs`, `../mega2/src/config/redaction.rs`（3 生產檔）

**Docs and compatibility impact:** `N/A`：新增預設關閉 `[ci_checks]` 設定節，既有配置 100% 向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `ci_checks.hmac_secret` 採 `SecretString` 與脫敏；強制收件端 7 天重放保留下界（`GC-07`）。

**Performance budget:** `O(1)` 啟動校驗。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 ci_checks config model, validation and redaction; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=3; scope=S; deps=CLB-10,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-11; exception=N/A`

---

### Task CLB-12: `mega2` `[webhook_delivery]` 設定模型與啟動硬邊界校驗

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 於 `../mega2/src/config/` 新增預設公網 HTTPS 之 `[webhook_delivery]` 設定結構與逐項 fail-closed 啟動校驗：寄件端 7 天重派上限、單輪總 deadline 範圍、租約嚴格大於 deadline + 30s、有界並發上限、禁通配網段與禁雲端 metadata 網段。

**Out of scope:** 不修改 `WebhookService` 執行邏輯（由 `CLB-18` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `src/config/model.rs` 尚無 `[webhook_delivery]` 設定結構與啟動邊界校驗 | `../mega2/src/config/model.rs:10-650`、`../mega2/src/config/validate.rs:1-120` |

**Acceptance criteria:**

- [x] `Config` 新增預設公網 HTTPS 之 `webhook_delivery: WebhookDeliveryConfig`（`total_deadline_secs = 60`、`outbox_lease_secs = 90`、`max_in_flight = 4`、`max_redrive_age_secs = 604800`）。
- [x] `validate.rs` 強制寄件端重派年齡 `webhook_delivery.max_redrive_age_secs ∈ [3600, 604800]`（`7d` 上限），越界啟動拒絕。
- [x] `validate.rs` 強制單輪投遞總上限 `total_deadline_secs ∈ [5, 60]`，越界啟動拒絕。
- [x] `validate.rs` 強制租約下界 `outbox_lease_secs >= total_deadline_secs + 30`，小於下界啟動拒絕。
- [x] `validate.rs` 強制並發度 `max_in_flight ∈ [1, 16]`，越界啟動拒絕。
- [x] `validate.rs` 拒絕 `allowed_private_cidrs` 包含通配網段（`0.0.0.0/0`、`::/0`）。
- [x] `validate.rs` 拒絕 `allowed_private_cidrs` 包含雲端 metadata 網段（`169.254.0.0/16`）。

**Verification:**

- [x] `out="$(cd ../mega2 && cargo test --lib config:: 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-11`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/config/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/config/model.rs`, `../mega2/src/config/validate.rs`（2 生產檔）

**Docs and compatibility impact:** `N/A`：新增預設公網 HTTPS `[webhook_delivery]` 設定節，既有配置 100% 向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 強制寄件端 7 天重派上限、租約大於投遞 deadline 與禁通配／metadata CIDR（`GC-07`）。

**Performance budget:** `O(1)` 啟動校驗。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 webhook_delivery config model and hard-bound startup validation; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=CLB-11,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-11; exception=N/A`

---

### Task CLB-13: `mega2` 規範 V2 簽章 CI 回呼端點（`PUT /api/v1/cl/{link}/checks/ci`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 於 `../mega2` 實作 `PUT /api/v1/cl/{link}/checks/ci`（註冊於 `guarded_endpoints.json`，採路徑綁定規範 V2 簽章＋`ci_callback_nonces` 防重放），於 `mega_cl FOR UPDATE -> check_result FOR UPDATE` 事務內強制精確 `head_revision == cl.head_revision && commit_sha == cl.to_hash` 與同 revision 單調 `ci_generation` 狀態機，並讓 `CheckerRegistry::run_checks` 顯式跳過 `CheckType::CiStatus`。

**Out of scope:** 不新增 `ci-authz` 端點（`CLB-14`）、不修改 head 變更邏輯（`CLB-15`）或 Merge Box／B3 閘門（`CLB-17`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `cl_router.rs` 無 `PUT /{link}/checks/ci`，`CheckerRegistry::run_checks` 未隔離 `CiStatus` | `../mega2/src/api/router/cl_router.rs:31-52`、`../mega2/src/ceres/merge_checker/mod.rs:195-217` |

**Acceptance criteria:**

- [x] `cl_router.rs` 掛載 `PUT /{link}/checks/ci` 並於 `guarded_endpoints.json` 登記 `put: { "/{link}/checks/ci": "unprotectedRequest" }`；`[ci_checks].enabled == false` 固定回 `503 { code: "ci_checks_disabled" }`。
- [x] 啟用時以規範 V2 信封 `"orion-mega-v2\nPUT\n/api/v1/cl/{link}/checks/ci\n{ts}\n{nonce}\n\n{body_sha256}"` 常數時間驗簽與 `±max_skew_secs`（缺漏／過期／篡改／跨 CL 路徑替換一律 `401`）。
- [x] `ci_callback_nonces`（保留期由 `CLB-11` 強制 `>= 7d`）核驗重放：同 `nonce` 同 `(cl_link, body_sha256)` 冪等放行；異路徑或異 body 回 `409 nonce_conflict`。
- [x] 校驗請求欄位（`commit_sha`、`head_revision >= 1`、`task_id`、`attempt_id`、`ci_generation > 0`、`occurred_at`、`status ∈ {pending,running,passed,failed,cancelled}`）；CL 不存在回 `404 { code: "cl_not_found" }`。
- [x] `mega_cl FOR UPDATE -> check_result FOR UPDATE` 事務內強制 `Open`（`409 cl_not_open`）、`req.head_revision == cl.head_revision`（`409 stale_head_revision`）與 `req.commit_sha == cl.to_hash`（`409 stale_commit`）。
- [x] 實作完整單調狀態機（同 `head_revision`）：`req.ci_generation < row.ci_generation` 回 `200 stale_generation` 零寫入；`req.ci_generation > row.ci_generation` 推進世代並更新；同 `ci_generation` 按 `PENDING(0) < RUNNING(1) < TERMINAL(2)` 規則：高階覆寫低階、同狀態回 `200`、回退回 `200 stale_status_transition` 零寫入、異終態回 `409 already_terminal`（nonce 過期清理後，head 未變回 `200` 零寫入，head 已推進則由 AC5 回永久 `409 stale_head_revision` 零寫入）。
- [x] `CheckerRegistry::run_checks` 顯式跳過 `CheckType::CiStatus`。
- [x] 測試覆蓋 `503`、`401`（含路徑替換）、`409 nonce_conflict`、`404`、`A->B->A` 舊 `rev=1` 被拒、同代 `RUNNING->PENDING`／`PASSED->RUNNING` 零寫入、同代異終態 `409`、刪除 nonce 列模擬過期後（head 未變回 `200` 與 head 推進回 `409 stale_head_revision` 雙分支）ack-loss 重送及 `run_checks` 隔離。

**Verification:**

- [x] `for f in cl_ci_check merge_checker:: contract::policy::guard::; do out="$(cd ../mega2 && cargo test --lib "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `(cd ../mega2 && cargo fmt --all --check)`
- [x] `out="$(cd ../mega2 && cargo test --lib api::router::tests 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-12`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`, `../mega2/src/ceres/merge_checker/mod.rs`, `../mega2/src/contract/policy/guard/guarded_endpoints.json`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`, `../mega2/src/ceres/merge_checker/mod.rs`, `../mega2/src/contract/policy/guard/guarded_endpoints.json`（4 生產檔）

**Docs and compatibility impact:** 新增 `PUT /api/v1/cl/{link}/checks/ci`（附 `#[utoipa::path]`）；預設關閉下回 `503`。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範路徑綁定 V2 簽章＋nonce 防重放＋常數時間比對（`ADR-CLB-02`、`GC-07`）。

**Performance budget:** `O(1)` 鎖定點查（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 canonical V2 PUT /checks/ci endpoint and monotonic state machine; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=4; prod-files=4; scope=M; deps=CLB-12,DEP-CLB-01; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-14: `mega2` 強制 Cedar 資源授權端點（`GET /api/v1/cl/{link}/ci-authz`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `../mega2` 新增 `GET /api/v1/cl/{link}/ci-authz?action=read|write` 專責 fail-closed 資源授權決策端點，供 `megaui` BFF 與 SSE 複查在簽發 `orion2` Service JWT 前驗權：強制 `LoginUser`（`401`），當 `config.cedar.enforcement != "enforce"` 一律回 `403 ci_authz_policy_not_enforced`，當 entity store 不可用一律回 `503 ci_authz_unavailable`，於 `enforce` 模式下對 `action=read` 嚴格評估 Cedar `viewRepo`、對 `action=write` 嚴格評估 Cedar `editMergeRequest`。

**Out of scope:** 不修改既有其他路由的 Cedar `off`/`shadow` 預設行為。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega2` 既有 `GET /cl/{link}/detail` 僅對應 `viewRepo`，且 Cedar 預設 `off`/`shadow` 放行，缺強制 fail-closed 讀寫分離授權端點 | `../mega2/src/contract/policy/guard/guarded_endpoints.json:21`、`../mega2/src/contract/policy/guard/cedar_guard.rs:196-240` |

**Acceptance criteria:**

- [x] `cl_router.rs` 掛載 `GET /{link}/ci-authz`（附 `#[utoipa::path]`）並於 `guarded_endpoints.json` 登記 `get: { "/{link}/ci-authz": "unprotectedRequest" }`，由端點自身執行嚴格強制授權。
- [x] 未登入請求回 `401`；缺漏或非法 `action`（非 `read`/`write`）回 `400`；未知 `link` 回 `404`。
- [x] 當 `Enforcement::parse(&config.cedar.enforcement) != Enforcement::Enforce`（包含 `off` 與 `shadow`）時，一律 fail-closed 回 `403 { code: "ci_authz_policy_not_enforced" }`。
- [x] 當 `state.storage.entity_store().snapshot()` 為 `None` 時，一律 fail-closed 回 `503 { code: "ci_authz_unavailable" }`。
- [x] 於 `Enforce` 模式對 `action=read` 呼叫 `decide_guard(Enforcement::Enforce, &snapshot, "User", &user.username, "viewRepo", &GuardResource::Path(cl.path))`，對 `action=write` 改以 `"editMergeRequest"`；授權通過回 `200 { allowed: true, action, cl_link, principal }`，拒絕回 `403 { code: "ci_authz_denied" }`。
- [x] 單元／路由測試覆蓋唯讀用戶（`read=200`、`write=403`）、無權限成員（`read=403`、`write=403`）、`off` 模式（`403`）、`shadow` 模式（`403`）與 entity store 不可用（`503`）。

**Verification:**

- [x] `for f in cl_ci_authz contract::policy::guard::; do out="$(cd ../mega2 && cargo test --lib "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-13`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/contract/policy/guard/guarded_endpoints.json`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/contract/policy/guard/guarded_endpoints.json`（2 生產檔）

**Docs and compatibility impact:** 純新增 `GET /api/v1/cl/{link}/ci-authz`（附 OpenAPI），不影響既有路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 強制 fail-closed 讀寫分離 Cedar 評估（`GC-07`）。

**Performance budget:** 純記憶體 Cedar snapshot 評估＋單次 CL 查詢 `O(1)`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 fail-closed enforced Cedar GET /cl/{link}/ci-authz endpoint; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=2; scope=M; deps=CLB-13,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-20; exception=N/A`

---

### Task CLB-15: `mega2` 原子 `head_revision` 遞增、原位 `INVALIDATED` 與事務內 `cl_webhook_outbox` 入隊

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 閉合 `../mega2` 全部 CL 建立與 head 推進事務（`create_new_cl`、`update_existing_cl`、`update_branch` 雙變更 head 分支）：於同一 DB 事務內將 `mega_cl.head_revision` 原子 `+1`（新建為 `1`）、原位設既有 `CiStatus` 為 `INVALIDATED`（保留 `ci_generation` 高水位），並於同一事務將含 `head_revision` 之 `cl.created`/`cl.updated` 事件寫入 `cl_webhook_outbox`（`update_branch` `"Already up-to-date"` 零入隊）。

**Out of scope:** 不修改 `Condition::from`/DTO（`CLB-16`）、Merge Box／B3 閘門（`CLB-17`）或 `WebhookService` 背景投遞（`CLB-18`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `create_new_cl` 事務外派發 `ClCreated`；`update_existing_cl`/`update_branch` 未遞增 `head_revision`、未失效 CI 且無事務外箱 | `../mega2/src/ceres/code_edit/model.rs:244-356`、`../mega2/src/ceres/api_service/mono_api_service/branch.rs:57-223`、`../mega2/src/api/router/cl_router.rs:490-505` |

**Acceptance criteria:**

- [x] `ClStorage` 新增事務內方法 `invalidate_ci_check_in_txn`（原位設 `INVALIDATED`、清 `ci_task_id`/`ci_attempt_id` 並保留 `ci_generation`）與 `enqueue_cl_webhook_outbox_in_txn`（產生不可變 `event_id` 並寫入含 `head_revision` 之 payload）。
- [x] `create_new_cl` 於建 CL 同事務寫入 `head_revision = 1` 並落盤 `cl.created` 至 `cl_webhook_outbox`。
- [x] `update_existing_cl` 在 head 實際變更時同事務執行 `head_revision = head_revision + 1`、`invalidate_ci_check_in_txn` 並落盤 `cl.updated` 至 `cl_webhook_outbox`。
- [x] `update_branch`（雙變更 head 事務）同事務執行 `head_revision = head_revision + 1`、`invalidate_ci_check_in_txn` 並落盤 `cl.updated`；`"Already up-to-date"` 零寫入外箱並移除 `cl_router.rs:499-503` 重複派發。
- [x] 單元／DB 測試驗證 `create -> update_existing_cl -> update_branch` 使 `head_revision` 為 `1 -> 2 -> 3`、舊 CI 轉 `INVALIDATED` 保高水位、事務回滾時外箱零殘留，且 `"Already up-to-date"` 零外箱列。

**Verification:**

- [x] `for f in code_edit:: cl_head_revision_outbox; do out="$(cd ../mega2 && cargo test --lib "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-14`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/ceres/code_edit/model.rs`, `../mega2/src/ceres/api_service/mono_api_service/branch.rs`, `../mega2/src/api/router/cl_router.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/ceres/code_edit/model.rs`, `../mega2/src/ceres/api_service/mono_api_service/branch.rs`, `../mega2/src/api/router/cl_router.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`（4 生產檔）

**Docs and compatibility impact:** `N/A`：純內部事務一致性與外箱入隊。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 atomic head_revision increment, CI invalidation and transactional outbox enqueue; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=3; prod-files=4; scope=M; deps=CLB-14,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-10; exception=N/A`

---

### Task CLB-16: `mega2` 非 Panic `Condition::from` 與擴充 CL 列表／詳情 DTO

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 移除 `../mega2` `Condition::from` 的 `.parse().unwrap()` panic 風險（新增 `ConditionResult::PENDING` 並安全映射所有 CI 狀態且 `MergeBoxRes` 僅全 `PASSED` 方 `MERGEABLE`），並於 `CLDetailRes` 與 `ItemRes` 補齊向後相容之 `from_hash`、`to_hash`、`head_revision`、`base_branch`、`author`、`path` 欄位。

**Out of scope:** 不修改 Merge Box `PENDING` 合成規則或 B3 閘門（`CLB-17`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `Condition::from` 呼叫 `.parse().unwrap()`；`CLDetailRes`/`ItemRes` 缺 `from_hash`/`to_hash`/`head_revision`/`base_branch` | `../mega2/src/ceres/model/change_list.rs:38-66,291-303`、`../mega2/src/ceres/model/issue.rs:7-34` |

**Acceptance criteria:**

- [x] `ConditionResult` 新增 `PENDING` 變體並實作非 panic 映射（`PASSED`→`PASSED`，`PENDING`→`PENDING`，其餘與未知值→`FAILED`），移除 `Condition::from` 之 `.unwrap()`（`GC-11`）。
- [x] `Condition` 附加可選 `commit_id`、`head_revision`、`ci_task_id`、`ci_attempt_id`、`ci_generation`、`details_url`、`raw_status`；`MergeBoxRes::from_condition` 凡任一條件 `!= PASSED` 皆判 `UNMERGEABLE`。
- [x] `CLDetailRes` 新增 `from_hash`、`to_hash`、`head_revision`、`base_branch`、`author`；`ItemRes` 新增 `path`、`from_hash`、`to_hash`、`head_revision`、`base_branch`。
- [x] 單元測試驗證全部 CI 狀態無 panic 轉換、`MergeBoxRes` 狀態判定與新 DTO 欄位序列化。

**Verification:**

- [x] `out="$(cd ../mega2 && cargo test --lib change_list 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-15`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/ceres/merge_checker/mod.rs`, `../mega2/src/ceres/model/change_list.rs`, `../mega2/src/ceres/model/issue.rs`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/ceres/merge_checker/mod.rs`, `../mega2/src/ceres/model/change_list.rs`, `../mega2/src/ceres/model/issue.rs`（3 生產檔）

**Docs and compatibility impact:** `CLDetailRes`/`ItemRes`/`Condition` 附 `ToSchema` 自動同步 OpenAPI；純新增欄位向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** `Inherited`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 non-panicking Condition conversion and additive CL DTO metadata; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=3; scope=M; deps=CLB-15,DEP-CLB-01; writeset=serial; release=independent; split-from=CLB-10; exception=N/A`

---

### Task CLB-17: `mega2` `[ci_checks].enabled` Merge Box 與 B3 精確 `head_revision` 合併閘門

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `../mega2` 將精確 `(head_revision, commit_id, status == "PASSED")` `CiStatus` 驗證接入 Merge Box（`cl_router.rs`）、合併預檢（`merge.rs`）與 B3 最終合併事務（`push_queue_service.rs`，鎖內零網路 I/O）；預設 `[ci_checks].enabled == false` 維持既有行為零回歸。

**Out of scope:** 不修改 `WebhookService`（`CLB-18`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `merge_box`/`merge.rs`/`push_queue_service.rs` 尚無 `CiStatus` 與精確 `head_revision` 合併閘門 | `../mega2/src/api/router/cl_router.rs:530-544`、`../mega2/src/ceres/api_service/mono_api_service/merge.rs:41-61`、`../mega2/src/jupiter/service/push_queue_service.rs:3281-3388` |

**Acceptance criteria:**

- [x] `merge_box`：`config.ci_checks.enabled == true` 且 Open CL 缺 `CiStatus` 列或 `head_revision != cl.head_revision || commit_id != cl.to_hash` 時，合成 `CheckType::CiStatus`（`ConditionResult::PENDING`），使 `MergeBoxRes.state == UNMERGEABLE`。
- [x] `merge.rs` `ensure_merge_entry_prechecks` 呼叫 `ensure_ci_check_passed(&cl)`：`enabled == false` 放行；`enabled == true` 強制 `head_revision == cl.head_revision && commit_id == cl.to_hash && status == "PASSED"`。
- [x] `push_queue_service.rs` B3 鎖定 `mega_cl FOR UPDATE` 後始終核驗 `cl.to_hash == row.new_id`；`enabled == true` 時於同一事務內重驗 `check_result` 滿足 `head_revision == cl.head_revision && commit_id == cl.to_hash && status == "PASSED"`（零網路 I/O）。
- [x] `enabled == false` 下既有合併測試 100% 通過。
- [x] 單元／DB 測試驗證 `enabled == true` 時缺列、`PENDING`、`FAILED`、`INVALIDATED`、`CANCELLED` 與同 `commit_id` 舊 `head_revision`（`A->B->A`）皆遭預檢與 B3 拒絕，僅精確匹配 `PASSED` 放行。
- [x] 測試驗證入隊後推進 CL head（即使改回原 commit）於 B3 亦遭阻斷。

**Verification:**

- [x] `for f in ci_merge_gate mono_api_service::merge; do out="$(cd ../mega2 && cargo test --lib "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-16`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/ceres/api_service/mono_api_service/merge.rs`, `../mega2/src/jupiter/service/push_queue_service.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/api/router/cl_router.rs`, `../mega2/src/ceres/api_service/mono_api_service/merge.rs`, `../mega2/src/jupiter/service/push_queue_service.rs`, `../mega2/src/jupiter/storage/cl_storage.rs`（4 生產檔）

**Docs and compatibility impact:** `N/A`：由預設關閉旗標 `[ci_checks].enabled` 控制。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** B3 鎖內僅本地 PG 查詢（零網路 I/O），fail-closed 拒併（`GC-07`）。

**Performance budget:** `O(1)` 唯一索引點查（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 enabled-gated Merge Box and B3 exact head_revision merge gate; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=4; prod-files=4; scope=M; deps=CLB-16,DEP-CLB-01; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-18: `mega2` `WebhookService` 外箱 `90s` 租約／`lease_epoch` 隔離、新鮮 V2 重簽與 DNS Pinning

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 升級 `../mega2` `WebhookService` 與 `webhook_router.rs`：新增背景 `cl_webhook_outbox` 分派器（**`90s` 租約嚴格大於 `60s` 總 deadline**＋遞增 `lease_epoch` 隔離全部狀態轉換＋`redrive_dead_letter_cl_webhooks` 恢復入口），每次投遞嘗試（含重試與逾越 300s 長斷線後之 redrive）皆保留不可變 `event_id` 與 payload 並以**新鮮時間戳重算規範 V2 簽章信封**，並強制每請求 IP-pinned `reqwest::Client` 與 `[webhook_delivery]` 策略校驗。

**Out of scope:** 不修改 `orion2` 端點。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WebhookService` 採非持久 `tokio::spawn`、V1 簽章、無總 deadline 與 DNS pinning | `../mega2/src/jupiter/service/webhook_service.rs:114-287,440-470`、`../mega2/src/api/router/webhook_router.rs:95-100` |

**Acceptance criteria:**

- [x] `WebhookService` 背景分派循環每輪以 `FOR UPDATE SKIP LOCKED` 領取**最多 `batch_size = max_in_flight`（預設 `4`，上限 `16`）筆** `cl_webhook_outbox` 並**並發派發**（零批次內隊頭排隊），設定 `lease_expires_at = now() + outbox_lease_secs`（啟動校驗強制 `>= total_deadline_secs + 30s`，預設 `90s > 60s`）並原子遞增 `lease_epoch = lease_epoch + 1`。
- [x] 全部外箱轉換（`mark_delivered`/`reschedule`/`mark_dead_letter`）原子核驗 `lease_owner = $owner AND lease_epoch = $epoch AND lease_expires_at > now()`，失配回 0 列零覆寫。
- [x] 每次投遞嘗試（含重試與 redrive）嚴格保留不可變 `X-Mega-Event-Id` 與 `payload_json`，但即時生成新鮮 `X-Mega-Timestamp` 並重算規範 V2 信封 `"orion-mega-v2\nPOST\n{path}\n{ts}\n{event_id}\n{event}\n{body_sha256}"` 送出 `X-Mega-Signature-V2`（保留 `X-Mega-Signature` 相容）。
- [x] 單輪重試受 `total_deadline_secs`（`∈ [5, 60]`，預設 `60s`）約束、單請求逾時 `min(10s, remaining)`；逾重試上限進 `dead_letter` 發結構化告警並提供有界 `redrive_dead_letter_cl_webhooks(limit <= 100, max_redrive_age)`（超齡列跳過不重排）。
- [x] 預設拒非 HTTPS、loopback、私網與 `169.254.0.0/16`；依 `[webhook_delivery]` opt-in 放行並以 `resolve_to_addrs` 建 IP-pinned `reqwest::Client`（`no_proxy()` + `Policy::none()`）；`webhook_router.rs` 共用同一策略校驗。
- [x] 單元／DB 測試驗證非法 `outbox_lease_secs < total_deadline_secs + 30` 啟動拒收、滿批次並發派發不互相擠壓逾租約、規範 V2 golden vector 與 `orion2` 一致及預設拒私網／metadata。
- [x] 測試驗證逾租約慢投遞遭接手後舊 worker 確認被 `lease_epoch` 隔離（零覆寫），以及模擬逾 `300s` 長斷線進 `dead_letter` 後 redrive 以新鮮時間戳重簽成功送達（含超齡跳過斷言）。

**Verification:**

- [x] `out="$(cd ../mega2 && cargo test --lib webhook_service:: 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed'`
- [x] `(cd ../mega2 && cargo fmt --all --check)`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-17`, `DEP-CLB-01`

**Deliverables:** `N/A`

**Implementation write set:** `../mega2/src/jupiter/service/webhook_service.rs`, `../mega2/src/api/router/webhook_router.rs`, `../mega2/src/jupiter/storage/mod.rs`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../mega2/src/jupiter/service/webhook_service.rs`, `../mega2/src/api/router/webhook_router.rs`, `../mega2/src/jupiter/storage/mod.rs`（3 生產檔）

**Docs and compatibility impact:** 保留 `X-Mega-Signature` 並新增規範 V2 標頭；預設嚴格公網 HTTPS。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範 V2 新鮮時間戳簽章、DNS pinning、禁重導向與永禁 `169.254.0.0/16`（`GC-07`）。

**Performance budget:** `batch_size <= max_in_flight` 並發派發、強制 `outbox_lease_secs >= total_deadline_secs + 30s`、單請求 `<= 10s`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=mega2 WebhookService 90s lease_epoch outbox worker, fresh V2 signing and DNS pinning; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=3; prod-files=3; scope=M; deps=CLB-17,DEP-CLB-01; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-19: `megaui` `@megaui/engine/services/orion2` Server-Only Client 與 60s Service JWT

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `../megaui/packages/engine/src/services/orion2/` 建立純伺服端 `orion2` HTTP/SSE 客戶端與短效 HS256 Service JWT 簽發器（`TTL = 60s`、帶 `kid`、唯一 `jti`、單一最小 `scope`），支援 `TaskSourceRef.head_revision` 並透過 `packages/engine/package.json` 公開 `./services/orion2` 子路徑匯出。

**Out of scope:** 不新增 Next.js API 路由或前端元件（`CLB-20`～`CLB-34`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `packages/engine/src/services/` 無 `orion2/` 模組，`package.json` 未匯出 `./services/orion2` | `../megaui/packages/engine/package.json:7-11` |

**Acceptance criteria:**

- [x] `config.ts` 解析 `ORION2_*` 變數：未設 URL 時 `isOrion2Configured()` 回 `false`；已設 URL 時密鑰缺漏或 `< 32` bytes 一律 fail-closed 拋錯。
- [x] `jwt.ts` 使用 `node:crypto` 簽發 HS256 JWT（`alg=HS256`、`kid`、`iss`、`aud`、`sub`、`scope`、`environment_id`、`jti`、`exp = iat + 60`），單請求限單一最小 scope。
- [x] `types.ts` 定義全套 Zod wire schemas（含 `TaskSourceRef.head_revision`、`TaskListResponse`、`TaskGetResponse`、`TaskCreateResponse`、`RetryResponse`、`TaskCancelResponse`、`TargetStatusListResponse`、`WorkerSessionListResponse`、`ErrorEnvelope`）。
- [x] `client.ts` 實作 `listTasks`、`getTask`、`createTask`（含 `head_revision` 與 `Idempotency-Key`）、`retryTask`、`cancelTask`、`listAttemptTargets`、`listWorkers`、`openAttemptLogStream`（`redirect: "error"`）與 `OrionClientError`。
- [x] `packages/engine/package.json` 公開 `"./services/orion2": "./src/services/orion2/index.ts"` 並通過 `lint:deps`。
- [x] Vitest 契約測試以獨立非零守衛驗證 JWT、全部 HTTP 方法、錯誤信封分類與短密鑰 fail-closed。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test packages/engine/src/services/orion2/client.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-18`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/packages/engine/src/services/orion2/`, `../megaui/packages/engine/package.json`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/packages/engine/src/services/orion2/config.ts`, `../megaui/packages/engine/src/services/orion2/jwt.ts`, `../megaui/packages/engine/src/services/orion2/types.ts`, `../megaui/packages/engine/src/services/orion2/client.ts`, `../megaui/packages/engine/src/services/orion2/index.ts`, `../megaui/packages/engine/package.json`（6 生產檔）＋`client.test.ts`

**Docs and compatibility impact:** 新增 server-only 子路徑 `./services/orion2`。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 僅限伺服端、60s TTL、單一最小 scope、密鑰不入錯誤訊息（`ADR-CLB-05`、`GC-07`）。

**Performance budget:** 預設請求逾時 15s（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui server-only orion2 client and 60s JWT; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=6; scope=M; deps=CLB-18,DEP-CLB-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-20: `megaui` 規範來源 CSRF 守衛（全 `/api/mega/` Cookie 寫入路由）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在任何 `mega2` CL 或 `orion2` 寫入代理上線前，先行於 `../megaui/apps/web/lib/adapter/csrf.ts` 建立嚴格規範來源 `requireSameOriginCsrf(request)`（僅採伺服端設定之 `APP_BASE_URL`/`BETTER_AUTH_URL`/`BETTER_AUTH_TRUSTED_ORIGINS`，**絕不信任 `Host` 或 `X-Forwarded-Host`**），並立即套用於 `apps/web/app/api/mega/[...segments]/route.ts` 全部 `POST`/`PUT`/`DELETE` Cookie 認證路由。

**Out of scope:** 不修改 `mega2` CL client（`CLB-21`）或新增 Checks／Orion 路由（`CLB-24`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/[...segments]/route.ts` `POST`/`PUT`/`DELETE` 無 CSRF 檢查 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:57-121` |

**Acceptance criteria:**

- [x] `csrf.ts` 僅從伺服端設定 `APP_BASE_URL`、`BETTER_AUTH_URL`、`BETTER_AUTH_TRUSTED_ORIGINS` 推導白名單 origin 集合（皆未設定即 fail-closed 拒絕；絕不信任 `Host`/`X-Forwarded-Host` 或 `request.url`）。
- [x] `requireSameOriginCsrf(request)` 對 `Sec-Fetch-Site: cross-site`、缺漏 `Origin` 或非白名單 `Origin` 回 `403 { error: { code: "CSRF_ORIGIN_REJECTED", ... } }`。
- [x] `[...segments]/route.ts` 的 `POST`、`PUT`、`DELETE` 均於 `dispatchMegaRequest` 前執行 `requireSameOriginCsrf`（`GET` 維持唯讀不受阻）。
- [x] 單元與路由測試覆蓋同源通過、缺 `Origin` `403`、跨站 `Origin` `403`、`Sec-Fetch-Site: cross-site` `403` 與偽造 `Host` 標頭 `403`。
- [x] 既有 `megaui` 單元測試全數維持通過。

**Verification:**

- [x] `for f in apps/web/lib/adapter/csrf.test.ts apps/web/app/api/mega/\[...segments\]/route.test.ts; do out="$(pnpm --dir ../megaui test "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed' || exit 1; done`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-19`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/lib/adapter/csrf.ts`, `../megaui/apps/web/lib/adapter/csrf.test.ts`, `../megaui/apps/web/app/api/mega/[...segments]/route.ts`, `../megaui/apps/web/app/api/mega/[...segments]/route.test.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/lib/adapter/csrf.ts`, `../megaui/apps/web/app/api/mega/[...segments]/route.ts`（2 生產檔）＋測試檔

**Docs and compatibility impact:** 強化同源 Cookie 寫入安全，正當瀏覽器同源請求自動帶 `Origin` 零影響。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 規範來源白名單，零 `Host` 標頭信任（`GC-07`）。

**Performance budget:** `O(1)` 記憶體集合比對。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui canonical-origin CSRF guard across all /api/mega/ mutations; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=2; scope=M; deps=CLB-19,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-16; exception=N/A`

---

### Task CLB-21: `megaui` `@megaui/engine/services/mega2` CL 讀寫與 `ci-authz` Client

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `../megaui/packages/engine/src/services/mega2/cl-backend.ts` 建立 Zod 驗證、轉發瀏覽器 `cookie` 之 `mega2` CL 讀寫與授權決策客戶端（封裝 `list`/`detail`/`files-list`/`files-changed`/`merge-box`/`merge`/`close`/`reopen`/`update-branch`/`comment` 及 `checkMega2ClCiAuthz` 呼叫 `GET /api/v1/cl/{link}/ci-authz?action=read|write`），並從 `@megaui/engine` 匯出。

**Out of scope:** 不修改 `apps/web/lib/adapter/handlers/cls.ts`（`CLB-22`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `packages/engine/src/services/mega2/code-backend.ts` 僅封裝 5 個唯讀 code/commits 端點 | `../megaui/packages/engine/src/services/mega2/code-backend.ts:57-126` |

**Acceptance criteria:**

- [x] `cl-backend.ts` 定義嚴格 Zod schemas 對應 `ItemRes`、`CLDetailRes`（含 `head_revision`）、`ClFilesRes`、`FilesChangedPage`、`MergeBoxRes`（含 `PENDING` 與 CI 欄位）及 `CiAuthzRes`。
- [x] 實作並匯出 10 個 CL 操作函式，僅轉發 `cookie` 標頭並 fail-closed 映射 `401`/`403`/`404`/`5xx` 為 `Mega*Error`。
- [x] 實作並匯出 `checkMega2ClCiAuthz(link, action, options)` 呼叫 `GET /api/v1/cl/{link}/ci-authz?action=read|write`，明確區分 `200 allowed`、`401`、`403`（含 `ci_authz_policy_not_enforced`/`ci_authz_denied`）、`404` 與 `503`（`ci_authz_unavailable`）。
- [x] 透過 `packages/engine/src/services/mega2/index.ts` 與 `packages/engine/src/index.ts` 匯出並通過 `lint:deps`。
- [x] Vitest 契約測試以獨立非零守衛驗證全部端點之正常解析、schema 不符與錯誤分類。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test packages/engine/src/services/mega2/cl-backend.contract.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-20`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/packages/engine/src/services/mega2/`, `../megaui/packages/engine/src/index.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/packages/engine/src/services/mega2/cl-backend.ts`, `../megaui/packages/engine/src/services/mega2/index.ts`, `../megaui/packages/engine/src/index.ts`（3 生產檔）＋`cl-backend.contract.test.ts`

**Docs and compatibility impact:** 純新增 engine 導出函式，向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 僅轉發 `cookie`，嚴格 Zod 邊界校驗（`GC-07`）。

**Performance budget:** 預設請求逾時 15s、列表上限 50（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui engine mega2 CL and ci-authz client; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=CLB-20,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-16; exception=N/A`

---

### Task CLB-22: `megaui` 即時無寫回 `mega2` CL 投影與受 CSRF 保護 CL 路由接線

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 建立 `../megaui/apps/web/lib/adapter/mega2/cl-projection.ts` 並接線 `apps/web/lib/adapter/handlers/cls.ts`：於 `MEGA_CODE_DATA_BACKEND === "mega2"` 模式時，`mega_cls` **僅持久化不可變 `(link <-> number)` 身分映射**（以 `link` 唯一索引＋advisory lock 冪等分配），所有可變欄位（`title`/`state`/`headCommit`/`headRevision`/`files`/`mergeBox`/`ci`/`merge`）一律即時投影自當次 `mega2` 回應且絕不回寫 `mega_cls`，並將所有 CL 變更在 `CLB-20` CSRF 保護下直接代理至 `mega2`。

**Out of scope:** 不修改 `/api/mega/cls/[n]/checks`（`CLB-24`）或前端元件（`CLB-33`～`CLB-34`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `handlers/cls.ts` 僅呼叫本機 `createClsService(db)`，`mega2` CL 在 `megaui` 不可見 | `../megaui/apps/web/lib/adapter/handlers/cls.ts:26-149` |

**Acceptance criteria:**

- [x] `cl-projection.ts` 僅將不可變 `(link <-> number)` 身分映射寫入 `mega_cls`（advisory lock＋冪等查詢，同 `link` 永返同一 `!{number}`），絕不將可變狀態寫回或讀作權威真相。
- [x] `MEGA_CODE_DATA_BACKEND === "mega2"` 時，`GET /api/mega/cls`、`GET /api/mega/cls/[n]` 與 `GET /api/mega/cls/[n]/commits` 即時從 `mega2` 投影為 `@megaui/core` `CL` DTO（附 `link`/`repoPath`/`headCommit`/`headRevision`/`mergeBox`）。
- [x] `MEGA_CODE_DATA_BACKEND === "mega2"` 時，`POST /api/mega/cls/[n]/transition` 與 `POST /api/mega/cls/[n]/comments` 均於 `CLB-20` CSRF 守衛下轉發 `mega2` 並即時回傳最新狀態。
- [x] `MEGA_CODE_DATA_BACKEND !== "mega2"` 時 100% 保留既有本機 PG `createClsService` 行為，`cls.test.ts` 全綠。
- [x] 單元測試驗證重疊並發刷新（舊請求後回傳）不覆蓋較新 `headRevision`/狀態，且每個代理寫入均覆蓋跨站 CSRF 拒絕測試。
- [x] `pnpm --dir ../megaui lint:deps` 與 `turbo run typecheck` 全綠。

**Verification:**

- [x] `for f in apps/web/lib/adapter/mega2/cl-projection.test.ts packages/engine/src/services/cls/cls.test.ts; do out="$(pnpm --dir ../megaui test "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed' || exit 1; done`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-21`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/lib/adapter/mega2/cl-projection.ts`, `../megaui/apps/web/lib/adapter/mega2/cl-projection.test.ts`, `../megaui/apps/web/lib/adapter/handlers/cls.ts`, `../megaui/packages/database/src/schema/mega/mega-cls.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/lib/adapter/mega2/cl-projection.ts`, `../megaui/apps/web/lib/adapter/handlers/cls.ts`, `../megaui/packages/database/src/schema/mega/mega-cls.ts`（3 生產檔）＋`cl-projection.test.ts`

**Docs and compatibility impact:** 維持既有 `/api/mega/cls/*` 路徑與 `@megaui/core` `CL` 相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 所有寫入受 `CLB-20` 規範來源 CSRF 保護（`GC-07`）。

**Performance budget:** 單次列表投影限制 `per_page <= 50`（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui live non-mutating mega2 CL projection and route wiring; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=CLB-21,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-16; exception=N/A`

---

### Task CLB-23: `megaui` 共用強制 Cedar 資源授權守衛（`orion-authz.ts`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 建立 `../megaui/apps/web/lib/adapter/orion-authz.ts` 單一事實源資源授權模組，為後續所有 CL Checks、Orion BFF 與 SSE 路由提供 `authorizeClRead`、`authorizeClWrite` 與 `authorizeTaskAccess`：先驗 `assertWorkspaceMember(db, actor.userId)`，再轉發呼叫者 cookie 呼叫 `mega2` `GET /api/v1/cl/{link}/ci-authz?action=read|write`（強制 Cedar `enforce` 決策，任一拒絕、`off`/`shadow` 或 store 不可用一律 fail-closed 拒發 `orion2` Service JWT）。

**Out of scope:** 不掛載或變更任何公開 HTTP 路由（由 `CLB-24`～`CLB-32` 消費）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/lib/adapter/` 尚無 `orion2` 資源級授權守衛模組 | `../megaui/apps/web/lib/adapter/handlers/cls.ts:26-71` |

**Acceptance criteria:**

- [x] `authorizeClRead(actor, clLink, headers)` 與 `authorizeClWrite(actor, clLink, headers)` 皆先呼叫 `assertWorkspaceMember(db, actor.userId)`，再呼叫 `checkMega2ClCiAuthz(clLink, "read"|"write", { headers })`。
- [x] 當 `mega2` 回 `403 ci_authz_denied`、`403 ci_authz_policy_not_enforced`、`401`、`404` 或 `503 ci_authz_unavailable` 時一律拋出對應失敗錯誤，絕不放行或簽發 `orion2` JWT。
- [x] `authorizeTaskAccess(actor, { taskId | attemptId }, action, headers)` 先以伺服端綁定之 `ORION2_ENVIRONMENT_ID` 解析所屬任務（`taskId` 走 `GET /v1/tasks/{taskId}`，`attemptId` 走 `CLB-01` `GET /v1/tasks?attempt_id=` 跨**歷史與最新 attempt** 反查所屬任務），無 `cl_link`、不存在或跨環境一律 `403`，再依 `action` 執行 `authorizeClRead` 或 `authorizeClWrite`。
- [x] 單元測試覆蓋唯讀用戶（`read` 通過、`write` 拒 `403`）、非工作區成員（`403`）、無權限成員（`403`）、`mega2` `off`/`shadow`（`403`）、`mega2` 不可用（`503`）、無 `cl_link` 任務（`403`）、歷史 attempt 授權通過／未授權 CL `403` 與跨環境 `attempt_id` `403`。
- [x] `pnpm --dir ../megaui lint:deps` 與 `turbo run typecheck` 全綠。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/lib/adapter/orion-authz.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-22`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/lib/adapter/orion-authz.ts`, `../megaui/apps/web/lib/adapter/orion-authz.test.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/lib/adapter/orion-authz.ts`（1 生產檔）＋`orion-authz.test.ts`

**Docs and compatibility impact:** `N/A`：純內部共用授權模組，無公開介面變更。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 強制 Cedar 讀寫分離 fail-closed 決策（`GC-07`）。

**Performance budget:** `O(1)` 單次 `ci-authz` 查詢。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui shared fail-closed Cedar resource authz module; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-22,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-20; exception=N/A`

---

### Task CLB-24: `megaui` `GET /api/mega/cls/[n]/checks` 真實 `mega2`＋`orion2` 聚合

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 建立 `../megaui/apps/web/lib/adapter/orion-checks.ts` 並更新 `handlers/cls.ts` 之 `GET /api/mega/cls/[n]/checks`：當 `isOrion2Configured()` 且 CL 具 `mega2` `link` 時，先通過 `CLB-23` `authorizeClRead`，再以 60s `task.read` JWT 聚合 `orion2` 任務／最新 attempt 目標與 `mega2` Merge Box `CiStatus` 為向後相容之 `CLChecksView`；未配置 `orion2` 時回退既有 `cls.getCLChecks`。

**Out of scope:** 不新增 `POST /checks/trigger`（`CLB-25`）或 `/api/mega/orion/*`（`CLB-26`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `GET /api/mega/cls/[n]/checks` 僅讀本機空殼 `checksView` | `../megaui/apps/web/lib/adapter/handlers/cls.ts:63-65`、`../megaui/packages/engine/src/services/cls/checks.ts:129-133` |

**Acceptance criteria:**

- [x] `isOrion2Configured()` 且 CL 具 `link` 時，先驗證 `authorizeClRead(actor, link, headers)`；拒權或 `off`/`shadow` 一律回 `403` 且零呼叫 `orion2`。
- [x] 授權通過後以 60s `task.read` JWT 查詢 `orion2` `listTasks({ clLink: link })` 與最新 attempt `listAttemptTargets`，並結合 `mega2` `fetchMega2ClMergeBox` 組裝 `CLChecksView`（保留全部既有欄位，附加可選 `clLink`/`headCommit`/`headRevision`/`repoPath`/`latestTask`/`tasks`/`mergeBoxCi`）。
- [x] 未配置 `ORION2_BASE_URL` 或 CL 無 `link` 時維持回退既有 `cls.getCLChecks`，零破壞現有測試。
- [x] 回應絕不含 `orion2` JWT 或內部憑證。
- [x] Vitest 測試覆蓋授權拒絕 `403`、未配置回退、空任務列表與真實 `mega2`＋`orion2` 目標聚合。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/lib/adapter/orion-checks.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-23`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/lib/adapter/orion-checks.ts`, `../megaui/apps/web/lib/adapter/orion-checks.test.ts`, `../megaui/apps/web/lib/adapter/handlers/cls.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/lib/adapter/orion-checks.ts`, `../megaui/apps/web/lib/adapter/handlers/cls.ts`（2 生產檔）＋`orion-checks.test.ts`

**Docs and compatibility impact:** 擴展 `GET /api/mega/cls/[n]/checks` 回應附加可選欄位，100% 向後相容。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 先過 `authorizeClRead` 方簽 60s `task.read` JWT（`ADR-CLB-05`、`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui GET /api/mega/cls/[n]/checks real aggregation; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=2; scope=M; deps=CLB-23,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-20; exception=N/A`

---

### Task CLB-25: `megaui` `POST /api/mega/cls/[n]/checks/trigger` 手動觸發路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/cls/[n]/checks/trigger/route.ts`：依序驗證 `requireSameOriginCsrf`（`403`）、`resolveWebActor`（`401`）、`authorizeClWrite`（強制 Cedar `editMergeRequest`，`403`/`503`）與客戶端必填合法 `Idempotency-Key`（缺漏回 `400`），向 `mega2` 即時取得 Open CL 之 `(link, path, to_hash, head_revision)` 並以 60s `task.write` JWT 呼叫 `orion2` `POST /v1/tasks`（攜帶 `head_revision` 與 `refs/cl/<link>`，遇過期 revision 透明傳回 `409`）。

**Out of scope:** 不新增 `/api/mega/orion/*` 路由（`CLB-26`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/` 無 `cls/[n]/checks/trigger` 路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 跨站或缺 `Origin` 請求遭 `requireSameOriginCsrf(request)` 拒答 `403 CSRF_ORIGIN_REJECTED`。
- [x] 未登入請求遭 `resolveWebActor(request.headers)` 拒答 `401` 且零呼叫 `orion2`。
- [x] 無寫權限（唯讀用戶、非工作區成員或 `mega2` Cedar `off`/`shadow`）遭 `authorizeClWrite` 拒答 `403`（entity store 不可用回 `503`），且零呼叫 `orion2`。
- [x] 缺漏或非法 `Idempotency-Key` 標頭回 `400 IDEMPOTENCY_KEY_REQUIRED`（嚴禁 BFF 自行生成）。
- [x] 目標 CL 非 `Open` 狀態時拒答 `409` 且零呼叫 `orion2`。
- [x] 目標 CL 為 `Open` 時，即時向 `mega2` 讀取 `(link, path, to_hash, head_revision)` 並以 60s `task.write` JWT 呼叫 `orion2` `POST /v1/tasks` 帶入 `source = { repo_path: path, commit_sha: to_hash, cl_link: link, ref_name: "refs/cl/<link>", head_revision }` 與原 `Idempotency-Key`。
- [x] 當 `orion2` 因併發 head 推進回 `409 stale_head_revision` 時原樣透傳 `409`。
- [x] 任何成功或錯誤回應之主體與標頭均絕不含 `orion2` Service JWT 或內部密鑰。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/cls/\[n\]/checks/trigger/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-24`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/cls/[n]/checks/trigger/route.ts`, `../megaui/apps/web/app/api/mega/cls/[n]/checks/trigger/route.test.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/cls/[n]/checks/trigger/route.ts`（1 生產檔）＋`route.test.ts`

**Docs and compatibility impact:** 純新增 `POST /api/mega/cls/[n]/checks/trigger` 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範來源 CSRF＋強制 Cedar `editMergeRequest`＋必填穩定 `Idempotency-Key`＋`head_revision` 綁定（`ADR-CLB-03`/`05`）。

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui POST /api/mega/cls/[n]/checks/trigger with CSRF, Cedar write authz and head_revision; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=CLB-24,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-20; exception=N/A`

---

### Task CLB-26: `megaui` `GET /api/mega/orion/tasks` 與 `GET /api/mega/orion/tasks/[taskId]` 唯讀 BFF 路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `../megaui/apps/web/app/api/mega/orion/` 建立共用輔助 `shared.ts` 與任務唯讀路由 `GET /tasks`（強制必填合法 `cl_link`＋`authorizeClRead`）與 `GET /tasks/[taskId]`（`authorizeTaskAccess({ taskId }, "read")`），固定綁定伺服端 `ORION2_ENVIRONMENT_ID` 並以 60s `task.read` JWT 查詢 `orion2`。

**Out of scope:** 不包含 attempt targets 路由（`CLB-27`）、workers status 路由（`CLB-28`）、寫入路由（`CLB-29`～`CLB-30`）或 SSE（`CLB-31`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/` 下無 `orion/tasks` 唯讀路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 時一律回 `503 ORION2_UNCONFIGURED`。
- [x] 未登入請求遭 `resolveWebActor` 拒答 `401` 且零呼叫 `orion2`。
- [x] `GET /api/mega/orion/tasks` 缺漏或非法 `cl_link` 回 `400`，經 `authorizeClRead` 拒絕／`off`/`shadow` 回 `403`（`mega2` 不可用回 `503`），通過後以 60s `task.read` JWT 查詢。
- [x] `GET /api/mega/orion/tasks/[taskId]` 非法路徑 ID 回 `400`，經 `authorizeTaskAccess({ taskId }, "read")` 驗證屬伺服端環境、帶 `cl_link` 且具 Cedar `viewRepo` 權限（否回 `403`）。
- [x] 瀏覽器回應絕不洩漏 `orion2` JWT 或內部憑證。
- [x] Vitest 路由測試以獨立非零通過數守衛覆蓋兩端點之 `400`/`401`/`403`/`503` 與正向查詢。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/tasks/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-25`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/shared.ts`, `../megaui/apps/web/app/api/mega/orion/tasks/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/shared.ts`, `../megaui/apps/web/app/api/mega/orion/tasks/route.ts`, `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/route.ts`（3 生產檔）＋`tasks/route.test.ts`

**Docs and compatibility impact:** 純新增任務唯讀 BFF 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 強制 Cedar `viewRepo` 資源授權與環境隔離（`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui /api/mega/orion/tasks read BFF routes; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=3; scope=M; deps=CLB-25,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-26; exception=N/A`

---

### Task CLB-27: `megaui` `GET /api/mega/orion/attempts/[attemptId]/targets` 唯讀 BFF 路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/targets/route.ts`：透過 `CLB-23` `authorizeTaskAccess({ attemptId }, "read")`（底層呼叫 `CLB-01` 跨歷史與最新 attempt 查表）驗證 `attemptId` 所屬任務屬於伺服端環境、帶 `cl_link` 且呼叫者具強制 Cedar `viewRepo` 權限，通過後方以 60s `task.read` JWT 查詢 `GET /v1/attempts/{attemptId}/targets`。

**Out of scope:** 不包含 workers status（`CLB-28`）、寫入路由（`CLB-29`～`CLB-30`）或 SSE 日誌路由（`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/attempts/` 尚無 `targets` 查詢路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 回 `503 ORION2_UNCONFIGURED`。
- [x] 非法 `attemptId` 格式回 `400` 且零呼叫 `orion2`。
- [x] 未登入請求遭 `resolveWebActor` 拒答 `401` 且零呼叫 `orion2`。
- [x] 經 `authorizeTaskAccess({ attemptId }, "read")` 跨歷史 attempt 解析所屬任務：未知 ID、跨環境、缺 `cl_link` 或無 Cedar `viewRepo`（含 `off`/`shadow`）一律回 `403`（`mega2` 不可用回 `503`）。
- [x] 授權通過後以 60s `task.read` JWT 查詢 `GET /v1/attempts/{attemptId}/targets`（支援已被 retry 取代之歷史 attempt）。
- [x] 任何回應均絕不洩漏 `orion2` JWT 或內部憑證。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/attempts/\[attemptId\]/targets/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-26`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/targets/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/targets/route.ts`（1 生產檔）＋`targets/route.test.ts`

**Docs and compatibility impact:** 純新增 attempt targets 唯讀 BFF 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 歷史 attempt 歸屬反查與強制 Cedar `viewRepo` 授權（`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui GET /api/mega/orion/attempts/[attemptId]/targets BFF route; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-26,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-26; exception=N/A`

---

### Task CLB-28: `megaui` `GET /api/mega/orion/workers/status` 唯讀 BFF 路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/orion/workers/status/route.ts`：驗證 `resolveWebActor`（`401`）與 `assertWorkspaceMember`（`403`）後，固定使用伺服端綁定之 `ORION2_ENVIRONMENT_ID` 與 60s `task.read` JWT 查詢 `orion2` `GET /v1/workers/status`。

**Out of scope:** 不包含任務寫入路由（`CLB-29`～`CLB-30`）或 SSE（`CLB-31`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/workers/` 尚無 `status` 查詢路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 回 `503 ORION2_UNCONFIGURED`。
- [x] 未登入請求回 `401`，非工作區成員經 `assertWorkspaceMember` 拒答 `403` 且零呼叫 `orion2`。
- [x] 固定使用伺服端 `ORION2_ENVIRONMENT_ID`（忽略客戶端環境參數）以 60s `task.read` JWT 查詢 `GET /v1/workers/status`。
- [x] 瀏覽器回應絕不洩漏 `orion2` JWT 或內部憑證。
- [x] Vitest 路由測試以獨立非零守衛覆蓋 `503`/`401`/`403` 與正向查詢。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/workers/status/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-27`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/workers/status/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/workers/status/route.ts`（1 生產檔）＋`status/route.test.ts`

**Docs and compatibility impact:** 純新增 workers status 唯讀 BFF 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ADR-CLB-05` 工作區成員驗證與固定伺服端環境隔離（`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui GET /api/mega/orion/workers/status BFF route; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-27,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-26; exception=N/A`

---

### Task CLB-29: `megaui` `POST /api/mega/orion/tasks/[taskId]/retry` 重試寫入 BFF 路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/retry/route.ts`：依序驗證 `requireSameOriginCsrf`（`403`）、`resolveWebActor`（`401`）、客戶端必填合法 `Idempotency-Key`（`400`）與 `authorizeTaskAccess({ taskId }, "write")`（強制 Cedar `editMergeRequest`），通過後以 60s `task.write` JWT 轉發 `POST /v1/tasks/{taskId}/retry` 並透傳 `409 stale_head_revision`。

**Out of scope:** 不包含取消路由（`CLB-30`）或 SSE（`CLB-31`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/tasks/[taskId]/` 尚無 `retry` 路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 回 `503 ORION2_UNCONFIGURED`。
- [x] 跨站或缺 `Origin` 請求遭 `requireSameOriginCsrf` 拒答 `403 CSRF_ORIGIN_REJECTED`。
- [x] 未登入請求遭 `resolveWebActor` 拒答 `401` 且零呼叫 `orion2`。
- [x] 缺漏或非法 `Idempotency-Key` 標頭回 `400 IDEMPOTENCY_KEY_REQUIRED`。
- [x] 經 `authorizeTaskAccess({ taskId }, "write")` 驗證任務屬伺服端環境、帶 `cl_link` 且具強制 Cedar `editMergeRequest`（唯讀用戶／非成員／`off`/`shadow` 回 `403`，不可用回 `503`，零呼叫 `orion2`）。
- [x] 授權通過後以 60s `task.write` JWT 轉發 `POST /v1/tasks/{taskId}/retry` 並原樣傳遞 `Idempotency-Key`。
- [x] 當 `orion2` 因舊 revision 拒重試回 `409 stale_head_revision` 時原樣透傳 `409`。
- [x] 任何成功或錯誤回應均絕不洩漏 `orion2` JWT 或內部憑證。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/tasks/\[taskId\]/retry/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-28`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/retry/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/retry/route.ts`（1 生產檔）＋`retry/route.test.ts`

**Docs and compatibility impact:** 純新增任務重試 BFF 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範來源 CSRF＋強制 Cedar `editMergeRequest`＋必填穩定 `Idempotency-Key`（`ADR-CLB-05`）。

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui POST /api/mega/orion/tasks/[taskId]/retry BFF route; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-28,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-27; exception=N/A`

---

### Task CLB-30: `megaui` `POST /api/mega/orion/tasks/[taskId]/cancel` 取消寫入 BFF 路由

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/cancel/route.ts`：依序驗證 `requireSameOriginCsrf`（`403`）、`resolveWebActor`（`401`）與 `authorizeTaskAccess({ taskId }, "write")`（強制 Cedar `editMergeRequest`），通過後以 60s `task.write` JWT 呼叫 `POST /v1/tasks/{taskId}/cancel`。

**Out of scope:** 不包含 SSE 引擎或路由（`CLB-31`～`CLB-32`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/tasks/[taskId]/` 尚無 `cancel` 路由 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 回 `503 ORION2_UNCONFIGURED`。
- [x] 跨站或缺 `Origin` 請求遭 `requireSameOriginCsrf` 拒答 `403 CSRF_ORIGIN_REJECTED`。
- [x] 未登入請求遭 `resolveWebActor` 拒答 `401` 且零呼叫 `orion2`。
- [x] 非法 `taskId` 格式回 `400` 且零呼叫 `orion2`。
- [x] 經 `authorizeTaskAccess({ taskId }, "write")` 驗證任務屬伺服端環境、帶 `cl_link` 且具強制 Cedar `editMergeRequest`（唯讀用戶／非成員／`off`/`shadow` 回 `403`，不可用回 `503`，零呼叫 `orion2`）。
- [x] 授權通過後以 60s `task.write` JWT 轉發 `POST /v1/tasks/{taskId}/cancel`。
- [x] 任何成功或錯誤回應均絕不洩漏 `orion2` JWT 或內部憑證。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/tasks/\[taskId\]/cancel/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-29`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/cancel/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/tasks/[taskId]/cancel/route.ts`（1 生產檔）＋`cancel/route.test.ts`

**Docs and compatibility impact:** 純新增任務取消 BFF 路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 規範來源 CSRF＋強制 Cedar `editMergeRequest`（`ADR-CLB-05`）。

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui POST /api/mega/orion/tasks/[taskId]/cancel BFF route; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-29,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-27; exception=N/A`

---

### Task CLB-31: `megaui` 背壓解耦 SSE 代理引擎（`sse-proxy.ts`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 建立可獨立測試之 `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/sse-proxy.ts` 核心引擎：嚴格驗證設定上界（`interval ∈ [1000, 15000]`、`timeout ∈ [200, 2000]`、`teardown ∈ [100, 1000]`、`maxDuration ∈ [10000, 600000]`），以獨立於下游 `ReadableStream` 寫入背壓之計時器週期呼叫可注入之 `recheckAuth()`，遇失敗／逾時於有界 `teardown` 內中止上游並關閉下游（總上界 `<= 18s`），達 `maxDuration` 輸出 `retry: 1000\n\n` 平滑關閉。

**Out of scope:** 不掛載 Next.js `route.ts` HTTP 入口（由 `CLB-32` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/` 尚無 SSE 串流與背壓解耦複查引擎 | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] `parseSseProxyConfig(env)` 強制校驗上界與下界（`recheckIntervalMs ∈ [1000, 15000]`、`recheckTimeoutMs ∈ [200, 2000]`、`teardownTimeoutMs ∈ [100, 1000]`、`maxDurationMs ∈ [10000, 600000]`），越界值一律 fail-closed 拋錯。
- [x] `createGuardedSseStream` 逐 chunk 轉發上游位元組而不累積完整日誌（`GC-10`）。
- [x] 複查計時器獨立於下游 `ReadableStream` 拉取／背壓運作，不因慢客戶端停止讀取而延遲觸發。
- [x] 任一次 `recheckAuth()` 返回 `false`、拋錯或逾越 `recheckTimeoutMs` 時，立即呼叫上游 `AbortController.abort()` 並於 `teardownTimeoutMs` 內關閉／錯誤結束下游流。
- [x] 達 `maxDurationMs` 時寫出 `retry: 1000\n\n` 後關閉並清理上游與所有計時器；客戶端取消讀取時同步清理（`GC-09`）。
- [x] Vitest 單元測試覆蓋越界配置拒絕、正常串流、**慢速／阻塞下游客戶端（stalled client）下撤權即時中止**、**`recheckAuth()` 掛起逾時 fail-closed**與 `maxDuration` `retry:`。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/attempts/\[attemptId\]/logs/sse-proxy.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-30`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/sse-proxy.ts`, `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/sse-proxy.test.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/sse-proxy.ts`（1 生產檔）＋`sse-proxy.test.ts`

**Docs and compatibility impact:** `N/A`：純內部 SSE 引擎模組，無公開路由變更。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 可驗證設定上界＋背壓解耦複查＋有界拆流（`ADR-CLB-05`、`GC-07`）。

**Performance budget:** 零整檔快取、最壞撤權延遲 `<= 18s`、最長連線 `600s`（`GC-09`/`GC-10`）。

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui backpressure-decoupled SSE proxy engine; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=CLB-30,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-23; exception=N/A`

---

### Task CLB-32: `megaui` `GET /api/mega/orion/attempts/[attemptId]/logs` SSE 路由接線

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts`，將 `CLB-31` `sse-proxy.ts` 接上真實 pre-connect 驗證（`attemptId` 校驗、`Sec-Fetch-Site != cross-site`、`resolveWebActor`、`authorizeTaskAccess(attemptId, "read")`）與串流中每次複查（同時重驗權威 `resolveWebActor` 與 `mega2` 強制 Cedar `authorizeClRead`），以 60s `log.read` JWT 轉發 `orion2` SSE 並傳遞 `Last-Event-ID`。

**Out of scope:** 不包含前端 `EventSource` UI 元件（`CLB-33`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `apps/web/app/api/mega/orion/attempts/[attemptId]/logs/` 尚無 `route.ts` | `../megaui/apps/web/app/api/mega/[...segments]/route.ts:1-121` |

**Acceptance criteria:**

- [x] 未配置 `ORION2_BASE_URL` 回 `503 ORION2_UNCONFIGURED`。
- [x] 非法 `attemptId` 格式回 `400` 且零呼叫 `orion2`。
- [x] `Sec-Fetch-Site: cross-site` 請求拒答 `403` 且零呼叫 `orion2`。
- [x] 未登入請求遭 `resolveWebActor` 拒答 `401` 且零呼叫 `orion2`。
- [x] 建連前經 `authorizeTaskAccess({ attemptId }, "read")`（經 `CLB-01` 跨歷史 attempt 反查所屬任務）驗權：未知 ID、跨環境、缺 `cl_link` 或無 Cedar `viewRepo`（含 `off`/`shadow`）一律回 `403`（`mega2` 不可用回 `503`）。
- [x] 授權通過後以 60s `log.read` JWT 連線 `GET /v1/attempts/{attemptId}/logs` 並原樣轉傳 `Last-Event-ID` 標頭。
- [x] 回應設定 `Content-Type: text/event-stream`、`Cache-Control: no-cache, no-transform`、`X-Accel-Buffering: no`。
- [x] 注入 `CLB-31` `recheckAuth` 同時呼叫權威 `resolveWebActor` 與 `authorizeClRead(actor, clLink, request.headers)`，任一登出或 Cedar 撤權即 fail-closed 中止上下游。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/api/mega/orion/attempts/\[attemptId\]/logs/route.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-31`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts`, `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.test.ts`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts`（1 生產檔）＋`route.test.ts`

**Docs and compatibility impact:** 純新增 SSE 代理路由。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 建連與週期複查皆同時驗權威 PG session 與強制 Cedar `viewRepo`（`ADR-CLB-05`）。

**Performance budget:** 繼承 `CLB-31`。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui SSE log route wiring with session and Cedar authz recheck; recovery=revert; complete=yes; self-contained=yes; AC=8/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=CLB-31,DEP-CLB-02; writeset=serial; release=independent; split-from=CLB-23; exception=N/A`

---

### Task CLB-33: `megaui` CL Checks 頁面升級（真實 Buck2 目標、穩定控制鍵與即時 SSE 日誌）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 升級 `../megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx` 與 `build-log-viewer.tsx`（含中英文 i18n 文案），呈現真實 `orion2` 任務與 Buck2 目標、提供帶瀏覽器端穩定 `Idempotency-Key` 之 Trigger／Retry／Cancel 控制列、以 `EventSource` 串流顯示即時 Buck2 日誌並於執行中自動輪詢，同時 100% 保留既有 `data-mega-cls` 選擇器。

**Out of scope:** 不修改 Merge Box 或 CL 列表頁（`CLB-34`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `checks/page.tsx` 僅靜態渲染 `ChecksView`，無控制列與即時 SSE 日誌 | `../megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx:57-172` |

**Acceptance criteria:**

- [x] 完整保留既有選擇器（`data-mega-cls="checks"`、`checks-hero`、`checks-empty`、`checks-failed`、`checks-table`、`check-row`、`retry`），對既有 stub 回應渲染不變。
- [x] 當 `ChecksView` 包含 `clLink`/`latestTask`/`tasks` 時呈現最新任務資訊與 **Trigger Build**／**Retry Build**／**Cancel Build** 按鈕。
- [x] Trigger 與 Retry 在瀏覽器端生成並保存綁定 `{ action, commitSha/taskId }` 之穩定 `Idempotency-Key`，網路失敗重試沿用原鍵，成功或 commit 變更後輪換。
- [x] `build-log-viewer.tsx` 透過 `EventSource('/api/mega/orion/attempts/<attemptId>/logs')` 串流顯示輸出（上限 5000 行防 DOM OOM），卸載或切換 attempt 時關閉連線（`GC-09`）。
- [x] 狀態為 `queued`/`running` 時每 3s 自動重刷 Checks，終態停止輪詢。
- [x] 補齊 `en.ts` 與 `zh-CN.ts` 文案鍵並通過獨立非零單元測試、`lint:deps` 與 `typecheck`。

**Verification:**

- [x] `for f in apps/web/app/\[lang\]/workspace/cls/\[n\]/checks/page.test.tsx packages/i18n/; do out="$(pnpm --dir ../megaui test "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed' || exit 1; done`
- [x] `pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run typecheck`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-32`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/`, `../megaui/packages/i18n/src/locales/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx`, `../megaui/apps/web/app/[lang]/workspace/cls/[n]/checks/components/build-log-viewer.tsx`, `../megaui/packages/i18n/src/locales/en.ts`, `../megaui/packages/i18n/src/locales/zh-CN.ts`（4 生產檔）＋`page.test.tsx`

**Docs and compatibility impact:** 保留全部既有 `data-mega-cls` 屬性與 i18n 結構。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 瀏覽器端僅呼叫同源 BFF，零接觸 JWT（`ADR-CLB-05`）。

**Performance budget:** 日誌視圖有界上限 5000 行（`GC-10`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui CL Checks live targets, controls and SSE log UI; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=4; scope=M; deps=CLB-32,DEP-CLB-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-34: `megaui` CL 詳情 Merge Box CI 閘門與 CL 列表 CI 狀態整合

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 更新 `../megaui/apps/web/app/[lang]/workspace/cls/components/merge-box.tsx`、`cls/[n]/layout.tsx` 與 `cls/page.tsx`：於 CL 列表與詳情頂部呈現即時 CI 狀態徽章（連往 Checks），於 Merge Box 呈現 CI 阻斷原因（CI 未通過時禁止合併按鈕；CI 通過且 `mega2` 回 `MERGEABLE` 時啟用合併），維持既有 E2E 選擇器 100% 相容。

**Out of scope:** 不修改 `orion2` Compose 或 E2E 腳本（`CLB-35`～`CLB-36`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mergeVisual` 未呈現 CI 阻斷原因；`cls/page.tsx` 未展示 `cl.ci` | `../megaui/apps/web/app/[lang]/workspace/cls/components/merge-box.tsx:30-63`、`../megaui/apps/web/app/[lang]/workspace/cls/page.tsx:112-125` |

**Acceptance criteria:**

- [x] `cls/page.tsx` 每筆 CL 列顯示具 `data-mega-cls="row-ci"` 標記之即時 CI 狀態徽章。
- [x] `cls/[n]/layout.tsx` 詳情頂部呈現 CI 狀態並連往 `checks` 頁籤；當 `cl.merge === "queue-ready"` 且 `cl.ci === "passing"` 時允許授權使用者觸發合併，當 `cl.ci` 為 `failing`/`running`/`queued` 時禁止合併。
- [x] `merge-box.tsx` 於 CI 未通過時呈現明確阻斷說明與 Checks 連結，對既有 `passing`＋`queue-ready` 維持完全相同渲染與選擇器。
- [x] 單元測試覆蓋 `mergeVisual` 全部 CI 與合併狀態組合並通過獨立非零守衛。
- [x] `pnpm --dir ../megaui turbo run typecheck`、`lint:deps` 與 `turbo run build` 全綠。

**Verification:**

- [x] `out="$(pnpm --dir ../megaui test apps/web/app/\[lang\]/workspace/cls/components/merge-box.test.ts 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed'`
- [x] `pnpm --dir ../megaui turbo run typecheck && pnpm --dir ../megaui lint:deps`
- [x] `pnpm --dir ../megaui turbo run build`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-33`, `DEP-CLB-02`

**Deliverables:** `N/A`

**Implementation write set:** `../megaui/apps/web/app/[lang]/workspace/cls/components/merge-box.tsx`, `../megaui/apps/web/app/[lang]/workspace/cls/components/merge-box.test.ts`, `../megaui/apps/web/app/[lang]/workspace/cls/[n]/layout.tsx`, `../megaui/apps/web/app/[lang]/workspace/cls/page.tsx`, `../megaui/packages/i18n/src/locales/`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `../megaui/apps/web/app/[lang]/workspace/cls/components/merge-box.tsx`, `../megaui/apps/web/app/[lang]/workspace/cls/[n]/layout.tsx`, `../megaui/apps/web/app/[lang]/workspace/cls/page.tsx`, `../megaui/packages/i18n/src/locales/en.ts`, `../megaui/packages/i18n/src/locales/zh-CN.ts`（5 生產檔）＋`merge-box.test.ts`

**Docs and compatibility impact:** 保留全部既有 `data-mega-cls` 屬性。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 合併最終權限由 `mega2` 伺服端 fail-closed 決定（`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=megaui Merge Box CI gate and CL list CI badge; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=CLB-33,DEP-CLB-02; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-35: `orion2` `deploy/compose.fullstack-debug.yaml` Review＋Cedar Enforce 模式參數化

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/compose.fullstack-debug.yaml` 以向後相容預設值參數化 `mega2`（`MEGA_MONOREPO__PUSH_POLICY`、`MEGA_CEDAR__ENFORCEMENT`、`MEGA_CI_CHECKS__*`、`MEGA_WEBHOOK_DELIVERY__*`、`MEGA_WEBHOOK_SECRET_ENC_KEY`）、`orion-server`（CL webhook／callback／default env & targets）與 `megaui`（`ORION2_*`），確保 `scripts/deploy/check-worker-deploy.sh` 與既有 trunk `fullstack-debug.sh smoke` 100% 通過零回歸。

**Out of scope:** 不實作新 CL E2E 腳本（`CLB-36`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `compose.fullstack-debug.yaml` 硬寫 `push_policy=trunk` 與 `cedar.enforcement=off`，未參數化 CL／Orion2 變數 | `orion2/deploy/compose.fullstack-debug.yaml:108-235,315-365` |

**Acceptance criteria:**

- [x] `mega2` 參數化 `MEGA_MONOREPO__PUSH_POLICY`（預設 `trunk`）、`MEGA_CEDAR__ENFORCEMENT`（預設 `off`）、`MEGA_CI_CHECKS__ENABLED`（預設 `false`）、`MEGA_CI_CHECKS__HMAC_SECRET`、`MEGA_WEBHOOK_SECRET_ENC_KEY`、`MEGA_WEBHOOK_DELIVERY__ALLOW_PRIVATE_HTTP`（預設 `false`）與 `MEGA_WEBHOOK_DELIVERY__ALLOWED_PRIVATE_CIDRS`。
- [x] `orion-server` 參數化可選 CL webhook secret、callback base URL、callback secret 與預設 env／targets，零硬編碼憑證。
- [x] `megaui` 參數化可選 `ORION2_BASE_URL`、`ORION2_JWT_HMAC_SECRET`、`ORION2_JWT_ISSUER`、`ORION2_JWT_AUDIENCE`、`ORION2_JWT_KEY_ID`、`ORION2_ENVIRONMENT_ID`。
- [x] `bash scripts/deploy/check-worker-deploy.sh` 與 `--self-test` 全綠。
- [x] 既有 trunk `fullstack-debug.sh smoke` 維持 100% 通過且零殘留。

**Verification:**

- [x] `bash scripts/deploy/check-worker-deploy.sh && bash scripts/deploy/check-worker-deploy.sh --self-test`
- [x] `RUN_ID="clb35-trunk-$(date -u +%H%M%S)" bash scripts/deploy/fullstack-debug.sh smoke`
- [x] `docker compose -f deploy/compose.fullstack-debug.yaml config >/dev/null`（帶臨時 env 檔退出碼 0）

**Full-suite trigger:** `none`

**Dependencies:** `CLB-34`, `DEP-02`, `DEP-CLB-03`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/deploy/compose.fullstack-debug.yaml`, `orion2/scripts/deploy/check-worker-deploy.sh`, `orion2/scripts/deploy/fullstack-debug.sh`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `deploy/compose.fullstack-debug.yaml`, `scripts/deploy/check-worker-deploy.sh`, `scripts/deploy/fullstack-debug.sh`（3 生產檔）

**Docs and compatibility impact:** 維持預設 trunk 行為零回歸。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 所有憑證均透過 `${VAR}` 或 `/run/secrets` 參數化（`ER-11`、`GC-07`）。

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=fullstack-debug Compose review and Cedar parameterization; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=CLB-34,DEP-02,DEP-CLB-03; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-36: `orion2` `scripts/deploy/cl-e2e-smoke.sh` 15 容器全鏈路實戰 E2E

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `orion2/scripts/deploy/cl-e2e-smoke.sh` 隔離編排腳本（`orion2-${RUN_ID}`＋外層 `trap` 零殘留清理），以 `review`＋`MEGA_CEDAR__ENFORCEMENT=enforce`＋`MEGA_CI_CHECKS__ENABLED=true`＋`ORION_WORKER_WORKSPACE_BACKEND=libra` 啟動全棧，完整實測 `libra push` → `mega2` CL → 事務外箱 V2 webhook → `orion-server` → `orion-worker` → 真實 `buck2 build //...` → RustFS 日誌 → `mega2` CI 回呼 → `megaui` BFF（CL 列表／詳情／Checks／SSE／CSRF／強制 Cedar 讀寫授權／帶 `head_revision` 冪等觸發）→ 破壞推送失效並於 B3 阻斷合併 → 修復推送通過並經 `megaui` 合併至 `main`。

**Out of scope:** 不觸碰遠端環境或 production 資源。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scripts/deploy/` 尚無 Review CL 全閉環實戰 E2E 腳本 | `orion2/scripts/deploy/fullstack-debug.sh:1-120` |

**Acceptance criteria:**

- [x] 強制校驗 `RUN_ID`，動態於 `0700` 臨時目錄生成密鑰，外層 `trap` 無論成敗皆拆毀 `orion2-${RUN_ID}` 容器／卷與臨時檔並斷言零殘留。
- [x] 步驟 1（建 CL + 自動 Buck2 通過）：配置強制 Cedar 策略（授權測試開發者 `viewRepo`＋`editMergeRequest`，唯讀用戶僅 `viewRepo`），推送含 `.buckconfig`/`BUCK` 之 CL 至 `mega2` 並註冊 webhook，驗證 `orion2` 接獲規範 V2 webhook、`orion-worker` (`libra`) 拉取 `refs/cl/<link>` 跑通真實 `buck2 build //...`、`mega2` Merge Box 收到 `CiStatus = PASSED` 且 `MERGEABLE`。
- [x] 步驟 2（`megaui` 真實 Session BFF 與 SSE）：驗證 `GET /api/mega/cls` 列出該 CL、`GET /api/mega/cls/1` 與 `/checks` 顯示真實資料、`GET /api/mega/orion/attempts/{id}/logs` 串流真實 Buck2 日誌。
- [x] 步驟 3（CSRF、強制 Cedar 授權與冪等觸發）：驗證 `POST /checks/trigger` 缺 `Origin` 回 `403`、偽造 `Host` 回 `403`、唯讀用戶回 `403`、缺 `Idempotency-Key` 回 `400`，授權用戶帶合法標頭成功觸發且同鍵冪等回原 `taskId`。
- [x] 步驟 4（破壞推送 → `head_revision` 遞增＋失效舊 CI＋B3 阻斷合併）：推送破壞 `BUCK` 之 commit 至同一 CL，驗證舊 CI 轉 `INVALIDATED`、新 `buck2` 失敗回寫 `FAILED`，嘗試合併遭 `mega2` 拒絕。
- [x] 步驟 5（修復推送 → 通過並經 `megaui` 合併）：推送修復 commit，驗證真實 `buck2` 通過並回寫 `PASSED`，經 `megaui` `POST /api/mega/cls/1/transition`（帶合法 `Origin`）合併成功，`mega2` CL 為 `Merged` 且新程式碼落地 `main`。
- [x] 提供 `--self-test` 離線檢查（`RUN_ID` 邊界與語法）且完整 live E2E 實跑退出碼 `0`。

**Verification:**

- [x] `bash -n scripts/deploy/cl-e2e-smoke.sh && bash scripts/deploy/cl-e2e-smoke.sh --self-test`
- [x] `RUN_ID="clb36-e2e-$(date -u +%H%M%S)" bash scripts/deploy/cl-e2e-smoke.sh`
- [x] `bash scripts/deploy/check-worker-deploy.sh`

**Full-suite trigger:** `none`

**Dependencies:** `CLB-35`, `DEP-02`, `DEP-CLB-03`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/cl-e2e-smoke.sh`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`, `orion2/docs/plan/plan-status.md`

**Release write set:** `Inherited`

**Files likely touched:** `scripts/deploy/cl-e2e-smoke.sh`（1 生產檔）

**Docs and compatibility impact:** 新增實戰 E2E 腳本。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 臨時密鑰於 `trap` 銷毀，日誌零輸出密鑰或 JWT（`ER-11`）。

**Performance budget:** 所有輪詢均設有界超時（單次建置 `<= 180s`、健康檢查 `<= 180s`）。

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=full-stack live 15-container CL->Buck2->Mega2->MegaUI E2E smoke; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=CLB-35,DEP-02,DEP-CLB-03; writeset=serial; release=independent; split-from=N/A; exception=N/A`

---

### Task CLB-37: 端對端 CL 鏈路運維文檔、計劃同步與三倉全量收口

**Task type:** `docs`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 編寫 `orion2/docs/operations/cl-pipeline.md` 端對端 CL 建置運維與排錯指南，同步 `orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md` 與本計劃「實施證據匯總」及「完成判據」，並於 `orion2`、`../mega2`、`../megaui` 執行最終收口全量驗證（每個過濾器獨立斷言非零通過數）、文檔衛生與雙忽略檔一致性檢查。

**Out of scope:** 不修改任何生產程式碼（若全量門暴露回歸，另開 `FIX-*` 卡修復）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `docs/operations/` 尚無端對端 CL 建置鏈路操作與排錯文檔 | `orion2/docs/operations/worker.md:1-60` |

**Acceptance criteria:**

- [x] 新增 `orion2/docs/operations/cl-pipeline.md`，涵蓋三倉架構、設定／密鑰、規範 V2 簽章、強制 Cedar `ci-authz`、單調 `head_revision` 狀態機、outbox redrive 與 `cl-e2e-smoke.sh` 操作指南。
- [x] 同步 `orion2/docs/plan/plan-long.md` 與 `orion2/docs/plan/plan-status.md`，誠實記錄 `PT-09`/`PT-10` 已完成子集並保留未交付項獨立狀態。
- [x] `orion2` 收口全量門全綠：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`、`scripts/ci/run-integration.sh`、`scripts/deploy/check-worker-deploy.sh --check-docs`。
- [x] `../mega2` 靜態門與每個受影響模組測試皆單獨通過非零通過數守衛。
- [x] `../megaui` 全量門全綠：`turbo run typecheck`、`lint:deps`、`test`（非零守衛）、`turbo run build`。
- [x] 三倉 `.gitignore` 與 `.libraignore` 對照計劃基線無新增差異（`orion2`/`../mega2` 零差異；`../megaui` 自 `16ac5e7..HEAD` 僅 `CLB-31` 同改 `logs`→`/logs`），無新建計劃證據目錄或殘留容器／卷。

**Verification:**

- [x] `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests`
- [x] `RUN_ID="clb32-ci-$(date -u +%H%M%S)" bash scripts/ci/run-integration.sh </dev/null`
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/plan/plan-20261124-cl-build-pipeline.md docs/plan/plan-status.md docs/plan/plan-long.md docs/operations/cl-pipeline.md`
- [x] `(cd ../mega2 && cargo fmt --all --check) && for f in config:: migration:: cl_ci_check cl_ci_authz code_edit:: change_list ci_merge_gate webhook_service::; do out="$(cd ../mega2 && cargo test --lib "$f" 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done`
- [x] `pnpm --dir ../megaui turbo run typecheck && pnpm --dir ../megaui lint:deps && out="$(pnpm --dir ../megaui test 2>&1)" && printf '%s\n' "$out" && printf '%s\n' "$out" | grep -Eq 'Tests[[:space:]]+[1-9][0-9]* passed' && pnpm --dir ../megaui turbo run build`

**Full-suite trigger:** `T-5: 計劃最終收口全量驗證`

**Dependencies:** `CLB-36`

**Deliverables:** `orion2/docs/operations/cl-pipeline.md`, `orion2/docs/plan/plan-long.md`, `orion2/docs/plan/plan-status.md`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`

**Implementation write set:** `orion2/docs/operations/cl-pipeline.md`, `orion2/docs/plan/plan-long.md`, `orion2/docs/plan/plan-status.md`, `orion2/docs/plan/plan-20261124-cl-build-pipeline.md`

**Release write set:** `N/A`

**Files likely touched:** 同上寫集（0 生產檔）。

**Docs and compatibility impact:** 交付 `orion2/docs/operations/cl-pipeline.md` 並完成 `plan-long.md`/`plan-status.md` 同步。

**Rollback mode:** `revert`

**Migration and rollback:** `Inherited`

**Security and privacy:** 嚴守 `ER-11`，零私有路徑與零明文憑證。

**Performance budget:** `N/A`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `no-release`

**C/D coverage from:** `CLB-36`

**Granularity:** `type=docs; axis=CL pipeline ops guide and tri-repo closeout; recovery=revert; complete=yes; self-contained=yes; AC=6/20; VER=5/20; landing=2; prod-files=0; scope=S; deps=CLB-36; writeset=serial; release=no-release; split-from=N/A; exception=N/A`

---

## 測試矩陣

| 類別 | 必須覆蓋 | Target / command |
|---|---|---|
| `orion2` 契約 | `TaskListResponse`、`WorkerSessionListResponse`、`TaskSourceRef.head_revision`、OpenAPI 與 JSON Schema snapshot | `for t in wire_fixtures schema_snapshot; do out="$(cargo test -p orion-contracts --test "$t" 2>&1)" && printf '%s\n' "$out" | grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed' || exit 1; done` |
| `orion2` 集成（`ER-14`） | `0004` 遷移、列表查詢、`POST /v1/tasks` 水位校驗、冪等 retry、規範 V2 webhook 入站／重放／亂序水位、outbox `lease_epoch`／redrive、`libra_to_buck2` 未合併 `refs/cl/<link>` | `RUN_ID=<id> bash scripts/ci/run-integration.sh </dev/null`、`for sub in topology tls forwarding; do python3 scripts/deploy/check-proxy.py "$sub" || exit 1; done` |
| `mega2` CI、授權與 Webhook | 遷移與設定、規範 V2 `PUT /checks/ci`、強制 Cedar `GET /ci-authz`、原子 `head_revision`＋失效＋事務外箱、非 panic `Condition::from`、B3 精確 `head_revision` 閘門、外箱 `90s` 租約／`lease_epoch`／新鮮重簽／DNS pinning／redrive | `for f in config:: migration:: cl_ci_check cl_ci_authz code_edit:: change_list ci_merge_gate webhook_service::; do ...; done` |
| `megaui` BFF 與 UI | `orion2` client/JWT、全站規範來源 CSRF、`mega2` CL＋`ci-authz` client、無寫回投影、`orion-authz`、Checks/Trigger、Orion 讀寫 BFF、背壓解耦 SSE（含 stalled client／Cedar 撤權／timeout）、Checks/MergeBox UI 與建置 | `pnpm --dir ../megaui turbo run typecheck && pnpm --dir ../megaui lint:deps && pnpm --dir ../megaui test && pnpm --dir ../megaui turbo run build` |
| 三倉實戰 E2E | 真實 15 容器（Review＋Cedar enforce）`libra push` → `mega2` CL → V2 webhook → `orion-server` → `orion-worker` (`libra`) → 真實 `buck2` → `mega2` CI 回呼 → `megaui` BFF/SSE/CSRF/強制 Cedar 授權 → 破壞阻斷合併 → 修復合併 | `bash scripts/deploy/cl-e2e-smoke.sh`、`bash scripts/deploy/fullstack-debug.sh smoke` |

## 追溯表

| 任務 | 來源/證據 | 落點倉庫/模組 | 文檔 | 指定測試 |
|---|---|---|---|---|
| `CLB-01` | GAP-01 / `http.rs:247` | `orion2` (`orion-contracts`/`db`/`server`) | `docs/api/`、OpenAPI | `wire_fixtures`, `schema_snapshot`, `run-integration.sh`, `check-proxy.py` |
| `CLB-02` | GAP-01 / `http.rs:252` | `orion2` (`orion-contracts`/`db`/`server`, `deploy/nginx.conf`) | `docs/api/`、OpenAPI | `wire_fixtures`, `schema_snapshot`, `run-integration.sh`, `check-proxy.py` |
| `CLB-03` | GAP-02 / `0003_source_binding.sql` | `orion2` (`orion-db`) | `N/A` | `run-integration.sh` (`migrations`, `cl_ci_outbox`, `tasks_and_leases`) |
| `CLB-04` | GAP-02 / `contracts/http.rs:20-58` | `orion2` (`orion-contracts`/`db`/`server`) | `docs/api/`、OpenAPI | `wire_fixtures`, `schema_snapshot`, `run-integration.sh` |
| `CLB-05` | GAP-02 / `http.rs:378-421` | `orion2` (`orion-server`, `orion-db`) | `docs/api/` | `run-integration.sh` (`retry_idempotency_http`) |
| `CLB-06` | GAP-02 / `http.rs:243-256` | `orion2` (`orion-server`, `deploy/nginx.conf`) | `docs/api/` | `mega2_webhook`, `run-integration.sh`, `check-proxy.py` |
| `CLB-07` | GAP-02 / `config.rs:27-43` | `orion2` (`orion-server`) | `docs/operations/server.md` | `ci_callback`, `run-integration.sh` |
| `CLB-08` | GAP-02 / `http.rs:243-256` | `orion2` (`orion-server`, `deploy/nginx.conf`) | `docs/api/` | `run-integration.sh`, `check-proxy.py` |
| `CLB-09` | GAP-03 / `libra.rs:677-783` | `orion2` (`orion-worker`) | `N/A` | `libra`, `run-integration.sh` (`libra_to_buck2`) |
| `CLB-10` | GAP-04/05 / `mega_cl.rs`, `check_result.rs` | `../mega2` (`migration`/`callisto`) | `N/A` | `migration::` |
| `CLB-11` | GAP-04 / `config/model.rs`, `validate.rs`, `redaction.rs` | `../mega2` (`config` `[ci_checks]`) | `N/A` | `config::` |
| `CLB-12` | GAP-05 / `config/model.rs`, `validate.rs` | `../mega2` (`config` `[webhook_delivery]`) | `N/A` | `config::` |
| `CLB-13` | GAP-04 / `cl_router.rs`, `merge_checker/mod.rs` | `../mega2` (`cl_router`/`cl_storage`/`merge_checker`/`guarded_endpoints.json`) | OpenAPI (`utoipa`) | `cl_ci_check`, `merge_checker::`, `contract::policy::guard::` |
| `CLB-14` | GAP-04 / `cedar_guard.rs:196-240` | `../mega2` (`cl_router`/`guarded_endpoints.json`) | OpenAPI (`utoipa`) | `cl_ci_authz`, `contract::policy::guard::` |
| `CLB-15` | GAP-04 / `code_edit/model.rs`, `branch.rs` | `../mega2` (`code_edit`/`branch`/`cl_router`/`cl_storage`) | `N/A` | `code_edit::`, `cl_head_revision_outbox` |
| `CLB-16` | GAP-04 / `change_list.rs`, `issue.rs` | `../mega2` (`merge_checker`/`model`) | OpenAPI (`utoipa`) | `change_list` |
| `CLB-17` | GAP-04 / `merge.rs`, `push_queue_service.rs` | `../mega2` (`cl_router`/`merge`/`push_queue_service`/`cl_storage`) | `N/A` | `ci_merge_gate`, `mono_api_service::merge` |
| `CLB-18` | GAP-05 / `webhook_service.rs`, `webhook_router.rs` | `../mega2` (`webhook_service`/`webhook_router`/`storage`) | `N/A` | `webhook_service::` |
| `CLB-19` | GAP-06 / `packages/engine/package.json` | `../megaui` (`packages/engine/src/services/orion2`) | `N/A` | `services/orion2/client.test.ts` |
| `CLB-20` | GAP-06 / `[...segments]/route.ts` | `../megaui` (`apps/web/lib/adapter`, `app/api/mega/[...segments]`) | `N/A` | `csrf.test.ts`, `[...segments]/route.test.ts` |
| `CLB-21` | GAP-06 / `code-backend.ts` | `../megaui` (`packages/engine/src/services/mega2`) | `N/A` | `cl-backend.contract.test.ts` |
| `CLB-22` | GAP-06 / `handlers/cls.ts`, `mega-cls.ts` | `../megaui` (`apps/web/lib/adapter`, `packages/database`) | `N/A` | `cl-projection.test.ts`, `cls.test.ts` |
| `CLB-23` | GAP-06 / `adapter/` | `../megaui` (`apps/web/lib/adapter/orion-authz.ts`) | `N/A` | `orion-authz.test.ts` |
| `CLB-24` | GAP-06 / `handlers/cls.ts`, `checks.ts` | `../megaui` (`apps/web/lib/adapter/orion-checks.ts`, `handlers/cls.ts`) | `N/A` | `orion-checks.test.ts` |
| `CLB-25` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/cls/[n]/checks/trigger`) | `N/A` | `trigger/route.test.ts` |
| `CLB-26` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/orion/tasks`) | `N/A` | `orion/tasks/route.test.ts` |
| `CLB-27` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/orion/attempts/[attemptId]/targets`) | `N/A` | `targets/route.test.ts` |
| `CLB-28` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/orion/workers/status`) | `N/A` | `workers/status/route.test.ts` |
| `CLB-29` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/orion/tasks/[taskId]/retry`) | `N/A` | `retry/route.test.ts` |
| `CLB-30` | GAP-06 / `app/api/mega/` | `../megaui` (`apps/web/app/api/mega/orion/tasks/[taskId]/cancel`) | `N/A` | `cancel/route.test.ts` |
| `CLB-31` | GAP-06 / `enterprise-session.ts` | `../megaui` (`apps/web/app/api/mega/orion/attempts/[attemptId]/logs/sse-proxy.ts`) | `N/A` | `sse-proxy.test.ts` |
| `CLB-32` | GAP-06 / `enterprise-session.ts` | `../megaui` (`apps/web/app/api/mega/orion/attempts/[attemptId]/logs/route.ts`) | `N/A` | `logs/route.test.ts` |
| `CLB-33` | GAP-06 / `cls/[n]/checks/page.tsx` | `../megaui` (`apps/web/app/[lang]/workspace/cls/[n]/checks`, `packages/i18n`) | `N/A` | `checks/page.test.tsx`, `packages/i18n/` |
| `CLB-34` | GAP-06 / `merge-box.tsx`, `cls/page.tsx`, `layout.tsx` | `../megaui` (`apps/web/app/[lang]/workspace/cls`, `packages/i18n`) | `N/A` | `merge-box.test.ts`, `turbo run build` |
| `CLB-35` | GAP-07 / `compose.fullstack-debug.yaml` | `orion2` (`deploy/`, `scripts/deploy/`) | `N/A` | `check-worker-deploy.sh`, `fullstack-debug.sh smoke` |
| `CLB-36` | GAP-07 / `scripts/deploy/` | `orion2` (`scripts/deploy/cl-e2e-smoke.sh`) | `N/A` | `cl-e2e-smoke.sh --self-test`, `cl-e2e-smoke.sh` |
| `CLB-37` | 收口 | `orion2` (`docs/operations/`, `docs/plan/`) | `docs/operations/cl-pipeline.md`, `plan-long.md`, `plan-status.md` | 三倉獨立非零全量門＋`--check-docs` |

## 里程碑驗收與回滾

| 里程碑 | 完成條件 | 發布/證據 | 回滾或前滾 |
|---|---|---|---|
| M1 (`CLB-01`～`CLB-09`) | `orion2` 查詢、遷移、`head_revision` 水位、規範 V2 入站、Outbox／Redrive 與 Worker CL 拉碼全綠 | `orion2` `main` 簽名提交＋`run-integration.sh` 證據 | 程式碼 `revert`，`0004` 遷移 `forward-only` |
| M2 (`CLB-10`～`CLB-18`) | `mega2` 遷移、規範 V2 回呼、強制 Cedar `ci-authz`、原子 `head_revision`＋外箱、安全 DTO、B3 閘門與 Webhook 分派全綠 | `../mega2` `main` 簽名提交＋測試證據 | 程式碼 `revert`／旗標預設關閉，遷移 `forward-only` |
| M3 (`CLB-19`～`CLB-34`) | `megaui` 全站 CSRF、強制 Cedar 資源授權 BFF、無寫回 CL 投影、背壓解耦 SSE 與前端 UI 全綠 | `../megaui` `main` 簽名提交＋Vitest／`lint:deps`／`build` 證據 | 程式碼 `revert`／環境變數關閉 |
| M4 (`CLB-35`～`CLB-37`) | 15 容器實戰 E2E 通過零殘留＋文檔與三倉全量收口 | `cl-e2e-smoke.sh`、`run-integration.sh` 與三倉全量門證據 | 腳本與文檔 `revert` |

### 故障恢復矩陣

| 故障點 | 可接受殘留 | 恢復動作 | 禁止結果 |
|---|---|---|---|
| `mega2` 建 CL 或推進 head 後立即崩潰 | `cl_webhook_outbox` 同事務已持久化 `pending` | 重啟後分派器領取並以新鮮時間戳簽章投遞 | 不可遺失 `cl.created`/`cl.updated` 事件 |
| 投遞中途崩潰或慢投遞逾越租約 | 租約過期前短暫停留 `pending` | 租約逾時（`90s`/`45s`）自動由接手者以 `lease_epoch + 1` 重送；舊持有者確認遭 `lease_epoch` 隔離（影響 0 列） | 不可卡死或由過期持有者覆寫已接手列 |
| 跨服務斷線超過 `300s` 簽章窗並進 `dead_letter` | `dead_letter` 列＋結構化告警；CL 維持 fail-closed | 呼叫 `POST /v1/integrations/mega2/outbox/redrive` 或 `redrive_dead_letter_cl_webhooks`，以不可變 `event_id`/`nonce`＋新鮮時間戳重簽送達 | 不可因舊時間戳過期導致 redrive 永久失敗 |
| 亂序 webhook、過期手動觸發或 `A -> B -> A` 延遲舊終態 | 舊請求被拒回 `200 ignored_stale_revision` 或 `409 stale_head_revision` | 較新 `head_revision` 任務正常執行並寫回最終狀態 | 舊 `head_revision` 絕不可取消新任務或解鎖 B3 合併 |
| SSE 串流中登出、Cedar 策略撤權、慢客戶端阻塞或 DB 掛起 | 最多 `<= 18s` 內已發出之片段 | 背壓解耦獨立複查計時器同時重驗 session＋`ci-authz(read)` 並於 `15s + 2s + 1s` 內強制拆流 | 不可在撤權或慢客戶端下無限續傳日誌 |
| `cl-e2e-smoke.sh` 中途失敗或收到訊號 | 無 | 外層 `trap` 強制 `docker compose -p orion2-${RUN_ID} down -v --remove-orphans` 並清除臨時密鑰 | 不可殘留容器、volume 或臨時憑證 |

## 風險登記

| 風險 | 影響 | 緩解 | 任務 |
|---|---|---|---|
| `libra fetch` 對 `refs/cl/<link>` refspec 存在 CLI 參數邊界 | 高 | 於 `CLB-09` 直接以真實 `libra` CLI 測試未合併 `refs/cl/<link>` 並納入 `run-integration.sh` | `CLB-09` |
| `mega2` `Condition::from` `.parse().unwrap()` 遇 `PENDING`/`INVALIDATED` 引發 500 panic | 高 | 於 `CLB-16` 移除 `.unwrap()` 改為完整非 panic 映射 | `CLB-16` |
| 強制 Cedar `ci-authz` 於 `cl-e2e-smoke.sh` 需正確載入測試實體與策略 | 中 | 於 `CLB-14` 與 `CLB-36` 明確測試 `enforce` 授權（開發者 `viewRepo`＋`editMergeRequest`、唯讀用戶僅 `viewRepo`）與 `off`/`shadow` 拒絕 | `CLB-14`、`CLB-36` |
| 全站規範來源 CSRF（`CLB-20`）影響未帶 `Origin` 的既有 `megaui` API 測試 | 中 | 於 `CLB-20` 同步更新受影響合法測試請求標頭並以跨站／偽造 `Host` 測試鎖死 | `CLB-20` |
| `orion2` 新增 HTTP 路由未同步 `deploy/nginx.conf` 與 `check-proxy.py` | 中 | `CLB-01`/`02`/`06`/`08` 顯式將 `check-proxy.py` 列為必跑門 | `CLB-01`、`CLB-02`、`CLB-06`、`CLB-08` |

## 性能與容量摘要

| 操作 | 單次成本 | 累積成本 | 預算/上限 | 驗證 |
|---|---|---|---|---|
| `GET /v1/tasks` / `GET /v1/workers/status` | `O(limit)` 索引掃描 | 有界分頁 | `limit <= 100`（預設 `50`） | `CLB-01`、`CLB-02` |
| `POST /v1/integrations/mega2/cl-webhooks` | `O(1)` 事務 | 持久重放＋業務鍵雙層去重 | body `<= 65536` bytes，重放窗 `±300s`，保留 `>= max_redrive_age (7d)` | `CLB-06` |
| `mega2` `WebhookService` 外箱投遞 | 單次 `<= 10s` | `batch_size <= max_in_flight` 並發＋有界 7d redrive | 啟動強制 `lease >= deadline + 30s`（預設 `90s > 60s`）＋`lease_epoch` | `CLB-18` |
| `orion2` `ci_callback_outbox` 分派器 | 單筆 `<= 10s` | `batch_size <= max_in_flight (<= 16)` 並發＋有界 7d redrive `<= 100` | 啟動強制 `lease >= timeout + 30s`（預設 `45s > 10s`）＋`lease_epoch` | `CLB-07`、`CLB-08` |
| `mega2` `GET /ci-authz` 與 B3 `CiStatus` 檢查 | `O(1)` 記憶體 Cedar＋點查 | 零外部網路 I/O | 耗時 `< 5ms` | `CLB-14`、`CLB-17` |
| `megaui` SSE 日誌代理 | 逐 chunk 串流 | 零整檔快取 | 獨立複查 `<= 15s`＋逾時 `<= 2s`＋拆流 `<= 1s`（`<= 18s`），單連線 `<= 600s` | `CLB-31`、`CLB-32` |

## 兼容與文檔收口

- [x] `orion2/docs/api/` 已同步（`GET /v1/tasks`、`GET /v1/workers/status`、`TaskSourceRef.head_revision`、冪等與水位保護 `retry`、`POST /v1/integrations/mega2/cl-webhooks`、`POST /v1/integrations/mega2/outbox/redrive`）。
- [x] `orion2/docs/operations/server.md` 與 `orion2/docs/operations/cl-pipeline.md` 已同步。
- [x] `orion-contracts` OpenAPI 與 JSON Schema snapshot 已同步。
- [x] `orion2/docs/plan/plan-long.md` 與 `orion2/docs/plan/plan-status.md` 已同步。
- [x] 三倉 `.gitignore` 與 `.libraignore` 無新增差異，且 `scripts/deploy/check-worker-deploy.sh --check-docs` 退出碼 `0`。

## Codex review log

Result 只允許 `PASS` 或 `FAIL`。

| Round | Scope | Result | P0/P1 | P2 處置 | Evidence |
|---|---|---|---|---|---|
| R1 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（初稿 22 卡） | `FAIL` | 0 P0 / 9 P1（簽章缺標頭路徑綁定、A→B→A 缺單調 `head_revision`、亂序 webhook 缺水位、缺 `mega2` 事務外箱與 redrive、BFF 缺資源授權、CSRF 遲於寫入代理且信 `Host`、投影並發覆蓋、多軸拆分與謂詞重數、`ER-05`/`ER-14`/`C/D`/零測試守衛） | 3 P2 全數收口（精確 prod-files 重數、`plan-status.md` 誠實化、SSE 設定上界與背壓解耦） | 2026-11-24 10:49:05 UTC 改版為 26 卡進入 R2 |
| R2 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（26 卡） | `FAIL` | 0 P0 / 4 P1（`detail` 僅 `viewRepo` 且 Cedar `off`/`shadow` 未 fail-closed、redrive 沿用過期時間戳、手動 `POST /v1/tasks` 缺 `head_revision` 與水位驗證、`CLB-18`/`21` 仍具多軸與複合謂詞） | 2 P2 全數收口（每個 target/filter 獨立非零測試守衛、`mega2`/`orion2` 外箱租約大於單輪操作且具 `lease_epoch` 隔離） | 2026-11-24 11:41:00 UTC 改版為 32 卡（`CLB-01`～`CLB-32`）進入 R3 |
| R3 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（32 卡） | `FAIL` | 0 P0 / 4 P1（歷史 attempt 反查契約不足、同代 CI 回呼狀態機未禁低階覆寫、過期 CL 任務可被 retry、`CLB-23`/`24` 仍具多路由與複合謂詞） | 2 P2 全數收口（`replay_retention >= max_redrive_age (7d)`＋跨重放過期持久業務冪等；啟動強制 `lease >= deadline + 30s`＋`batch_size <= max_in_flight` 並發派發） | 2026-11-24 11:25:00 UTC 改版為 35 卡（`CLB-01`～`CLB-35`）進入 R4 |
| R4 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（35 卡） | `FAIL` | 0 P0 / 1 P1（`CLB-10`/`23`/`30` 仍殘留複合謂詞且 `G-10` 殘留 32 卡字樣） | 2 P2 全數收口（雙服務改採跨服務共享 7 天硬邊界契約消除異向比較；釐清 nonce 過期後 head 未變回 `200` 與 head 推進回永久 `409 stale_head_revision` 終態結案雙分支） | 2026-11-24 11:32:00 UTC 改版為 36 卡（`CLB-01`～`CLB-36`）進入 R5 |
| R5 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（36 卡） | `FAIL` | 0 P0 / 1 P1（`CLB-11` 仍合併多條啟動校驗規則於單一 checkbox） | 1 P2 全數收口（`CLB-07` 修正 `lease < timeout + 30` 並補齊永久 `409` 停止重試與過期 `lease_epoch` 無法確認該 `409` 測試） | 2026-11-24 11:36:00 UTC 改版為 37 卡（`CLB-01`～`CLB-37`）進入 R6 |
| R6 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（37 卡） | `FAIL` | 0 P0 / 1 P1（Phase 2～5 入口與退出閘門殘留舊卡號） | 1 P2 全數收口（缺口表、與其它計劃關係表、評審表與 `CLB-19`/`20`/`22` `Out of scope` 全面對齊 37 卡最新編號） | 2026-11-24 11:41:00 UTC 全面同步引用進入 R7 |
| R7 | `plan-20261124-cl-build-pipeline.md` + `plan-status.md`（37 卡） | `PASS` | 0 P0 / 0 P1 | 0 P2 | 2026-11-24 11:40:52 UTC Codex `gpt-6.1-terra` 明確輸出 `VERDICT: PASS`，可簽名提交並開始逐卡實施 |

## 非目標與延後項

| ID | 延後內容 | 原因 | 重啟條件 | 承接位置 |
|---|---|---|---|---|
| DEFER-CLB-01 | `mega2` MST/2 服務端對未合併 CL 發布固定 `namespace_view_id`（`scorpiofs` CoW FUSE 建置 CL） | 既有 `DEFER-WK-07`；本計劃以 `orion-worker` `libra` 後端直接拉取 `refs/cl/<link>` 打通真實 Buck2 CL 建置 | `mega2` MST/2 支援任意 CL commit 視圖發布後 | `DEFER-WK-07` / `mega2` MST/2 後續計劃 |
| DEFER-CLB-02 | `mega2` 依變更檔案自動推導細粒度 Buck2 目標子集（替代預設目標清單 `ORION_MEGA2_DEFAULT_TARGETS`） | 先打通穩定可驗證之端對端閉環 | 單倉大規模專案需增量目標篩選時 | 後續建置加速日期計劃 |
| DEFER-CLB-03 | `megaui` 獨立全域 Builds 總覽導覽頁與 Terminal | 本計劃聚焦 CL 詳情 Checks／即時日誌與操作閉環 | 需跨 CL 全域建置面板與互動終端時 | `plan-long.md` `PT-09` 後續子計劃 |

## 實施證據匯總

新計劃的運行證據只寫在這裡。

| 時間 | 任務 | 命令或 CI | 结果 | 備註 |
|---|---|---|---|---|
| 2026-11-24 12:21:08 UTC | `CLB-01` | `wire_fixtures` 7/7、`schema_snapshot` 7/7、`cargo fmt/clippy/test/build`、`check-proxy.py topology/tls/forwarding`、`validate-workflow.py`、`run-integration.sh` (`clb01-r2-120357`, `isolation-test passed`)、`with-run.sh task_list` (`clb01-dup-121957`)、Codex Review R2 `PASS` | `complete` | `GET /v1/tasks` 含歷史 `attempt_id` `EXISTS` 反查與重複 query param fail-closed 400；無新建證據目錄 |
| 2026-11-24 12:46:21 UTC | `CLB-02` | `wire_fixtures` 8/8、`schema_snapshot` 7/7、`cargo fmt/clippy/test/build`、`check-proxy.py topology/tls/forwarding`、`validate-workflow.py`、`workers_status` 實時 WS 集成測試、`run-integration.sh` (`clb02-123025`, `isolation-test passed`)、Codex Review `PASS` | `complete` | `GET /v1/workers/status`、`deploy/nginx.conf` 白名單同步與重複／未知查詢鍵 fail-closed 400；無新建證據目錄 |
| 2026-11-24 13:55:19 UTC | `CLB-03` | `cargo fmt/clippy/test/build`、`validate-workflow.py`、`run-integration.sh` (`clb03-132831`, `migrate` 7/7, `forward_upgrade` 3/3, `cl_ci_outbox` 3/3, `production_bootstrap` 42/42, `isolation-test passed`)、R1/R2 修復後 `with-run.sh` 8 套件 (`clb03-r3-135319`, `migrate`/`forward_upgrade`/`tasks`/`leases`/`cancel_and_lock_order`/`cl_ci_outbox`/`http`/`task_list` 全綠)、Codex Review R3 `PASS` | `complete` | `0004_cl_ci_bridge.sql`、全域表序批次鎖定水位線取消、升級相容未帶 revision CL 任務 fail-closed 重試拒收與首次水位取消、`lease_epoch` 隔離 Outbox 與 `[3600, 604800]` 有界 Redrive；無新建證據目錄 |
| 2026-11-24 14:33:00 UTC | `CLB-04` | `wire_fixtures` 8/8、`schema_snapshot` 7/7、`rejection_cases` 16/16、`cargo fmt/clippy/test/build`、`validate-workflow.py`、`run-integration.sh` (`clb04-140834`, `source_binding` 4/4, `cl_ci_outbox` 4/4, `task_source_binding` 4/4, `task_list` 1/1, `production_bootstrap` 42/42, `isolation-test passed`)、R1/R2 修復後 `with-run.sh` (`clb04-r2-142731`、`clb04-r3-142946`, `task_source_binding` 5/5)、Codex Review R3 `PASS` | `complete` | `TaskSourceRef.head_revision` 寫入嚴格校驗與升級 v3 唯讀/WS `validate_read()` 相容、`POST /v1/tasks` 原子水位校驗與 `409 stale_head_revision`、8 輪 `Barrier` 並發競態驗證、OpenAPI/Schema snapshot 與 `docs/api/orion-v1.md` 同步；無新建證據目錄 |
| 2026-11-24 15:15:00 UTC | `CLB-05` | `cargo fmt/clippy/test/build`、`validate-workflow.py`、`run-integration.sh` (`clb05-144137`, `task_retry` 4/4, `isolation-test passed`)、R1～R5 修復後 `with-run.sh` (`clb05-r2-150340` 5 套件全綠、`clb05-r5-151320` `task_retry` 5/5 全綠)、Codex Review R5 `PASS` | `complete` | `POST /v1/tasks/{task_id}/retry` 可選 `Idempotency-Key` 單值校驗與 `RetryTaskResult.replayed` 禁重派、水位檢查先於鍵重播 (`409 stale_head_revision`)、雙 WS Worker＋Ping/Pong 同步驗證重播零派發與 4 表零新增列、`docs/api/orion-v1.md` 與 `run-integration.sh`/`validate-workflow.py` 同步；無新建證據目錄 |
| 2026-11-24 15:49:00 UTC | `CLB-06` | `cargo fmt/clippy/test/build`、`mega2_webhook` 單元 2/2、`check-proxy.py topology/tls/forwarding`、`validate-workflow.py`、Codex Review R3 `PASS`、完整 `run-integration.sh` (`clb06-153300`, `mega2_webhook` 4/4, `isolation-test passed`) | `complete` | `POST /v1/integrations/mega2/cl-webhooks` 規範 V2 常數時間驗簽、7 天重放保留啟動守衛、忽略事件事務內 `event_id` 佔位防重用、JSON 前優先重放衝突 `409`、重放過期 ack-loss 業務鍵去重、`B(2)->A(1)` 與 `A(1)->B(2)->A(3)` 實時 WS `Cancel`/`Task` 推播、`deploy/nginx.conf` 與 `docs/api/orion-v1.md` 同步（`ORION_MEGA2_DEFAULT_TARGETS` 依 `validate_target`/`targets_target_path_check` 預設 `//:`）；無新建證據目錄 |
| 2026-11-24 16:25:00 UTC | `CLB-07` | `cargo fmt/clippy/test/build`、`ci_callback` 單元 2/2、`validate-workflow.py`、`with-run.sh` 4 套件 (`clb07-r2-160442`)、Codex Review R2 `PASS`、完整 `run-integration.sh` (`clb07-160955`, `ci_callback` 3/3, `migrate` 7/7, `production_bootstrap` 42/42, `isolation-test passed`) | `complete` | 持久 `ci_callback_outbox` `lease_epoch` 隔離背景分派器、`0005_ci_outbox_payload.sql` 凍結不可變 `payload_json`、`lease >= timeout + 30` 與無路徑前綴 base URL 啟動守衛、`JoinSet` 有界並發派發、白名單永久 `409`/`404` 停止重試與未認定 `404`/`409` 續重試、`Notify` 喚醒與在途請求優雅關機、`docs/operations/server.md` 同步；無新建證據目錄 |
| 2026-11-24 16:49:00 UTC | `CLB-08` | `cargo fmt/clippy/test/build`、`ci_callback` 單元 2/2、`check-proxy.py topology/tls/forwarding`、`validate-workflow.py`、Codex Review R1 `PASS`、完整 `run-integration.sh` (`clb08-163430`, `outbox_redrive` 2/2, `isolation-test passed`) | `complete` | `POST /v1/integrations/mega2/outbox/redrive` 受 `task.write` JWT 保護與環境隔離、`ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS ∈ [3600, 604800]` 啟動守衛、`limit ∈ [1, 100]` 與 `skipped_expired_count` 統計、重排後以新鮮時間戳與不可變 `nonce`/`payload_json` 重簽送達、`deploy/nginx.conf`、`check-proxy.py`、`docs/api/orion-v1.md` 同步；無新建證據目錄 |
| 2026-11-24 17:13:00 UTC | `CLB-09` | `cargo fmt/clippy`、`orion-worker --lib libra` 4/4、`libra_fetch` 6/6、`libra_to_buck2` 5/5 + 真實 `libra` E2E 1/1、`validate-workflow.py`、Codex Review R1 `PASS`、完整 `run-integration.sh` (`clb09-165944`, `libra_to_buck2` 1/1, `isolation-test passed`) | `complete` | 實測修正真實 `libra` CLI 拒收無 destination 之 `refs/cl/*`（改發顯式 `+<ref>:refs/remotes/origin/<suffix>`）、`cl_link` 安全推導 `refs/cl/<cl_link>`、Stage 2 `.libra/shallow` 重置全量回退與真實 `libra`+`git-http-backend` 未合併 CL 端對端測試；Phase 1（`CLB-01`～`CLB-09`）全數收口，無新建證據目錄 |
| 2026-11-24 17:54:00 UTC | `CLB-10` | `../mega2` `cargo +nightly fmt --all --check`、`cargo check --all-targets`、`cargo test --lib m20261124_000100_add_cl_ci_check_columns::` 2/2、`cargo test --lib migration::` 68/68、Codex Review R2 `PASS` | `complete` | `mega2` 前向遷移 `m20261124_000100_add_cl_ci_check_columns.rs`（`mega_cl.head_revision`、`check_result` 5 CI 欄、`ci_callback_nonces`、`cl_webhook_outbox`＋`(state, next_retry_at)` 索引）與全部 `callisto` 實體及既有資料升級相容測試；無新建證據目錄 |
| 2026-11-24 18:08:30 UTC | `CLB-11` | `../mega2` `cargo +nightly fmt --all --check`、`cargo test --lib config::` 272/272、Codex Review R1 `PASS` | `complete` | `mega2` 預設安全關閉 `[ci_checks]` 設定、`>= 32B` `hmac_secret` 與 `>= 604800s` 收件端重放保留期 fail-closed 啟動校驗、`known_fields`/`is_sensitive_source_field_path`/`reload.rs` 登記與 `SecretString`/`redaction.rs` 完整脫敏；無新建證據目錄 |
| 2026-11-24 18:21:00 UTC | `CLB-12` | `../mega2` `cargo +nightly fmt --all --check`、`cargo test --lib config::` 273/273、Codex Review R1 `PASS` | `complete` | `mega2` 預設公網 HTTPS `[webhook_delivery]` 設定、`ParsedCidr` 與全部啟動硬邊界校驗（`max_redrive_age ∈ [3600, 604800]`、`total_deadline ∈ [5, 60]`、`outbox_lease >= deadline + 30`、`max_in_flight ∈ [1, 16]`、禁通配與雲端 metadata `169.254.0.0/16` / `::ffff:169.254.0.0/112`）；無新建證據目錄 |
| 2026-11-24 19:01:00 UTC | `CLB-13` | `../mega2` `cargo +nightly fmt --all --check`、`cl_ci_check` 5/5、`merge_checker::` 30/30、`contract::policy::guard::`、`api::router::tests`、Codex Review R4 `PASS` | `complete` | `PUT /api/v1/cl/{link}/checks/ci` 規範 V2 常數時間驗簽、`pg_advisory_xact_lock` 序列化 nonce 重放檢查（先於 JSON 解析）、`mega_cl -> check_result` 鎖序與新 `head_revision` 優先覆蓋＋同 revision 單調 `ci_generation`/狀態秩機（含 `{ applied, reason }` 契約）、提交後 `SKIP LOCKED` 過期清理與 `CheckerRegistry::run_checks` 顯式跳過 `CiStatus`；無新建證據目錄 |
| 2026-11-24 19:23:10 UTC | `CLB-14` | `../mega2` `cargo +nightly fmt --all --check`、`cl_ci_authz` 1/1（含正式 `cedar_guard` middleware 與 `Cache-Control: no-store` 斷言）、`contract::policy::guard::` 50/50、`api::router::tests` 4/4、Codex Review R2 `PASS` | `complete` | `GET /api/v1/cl/{link}/ci-authz?action=read|write` 強制 `LoginUser` (`401`)、嚴格 `action` 查詢解析 (`400`)、非 `Enforce` 模式 fail-closed (`403 ci_authz_policy_not_enforced`)、缺 snapshot (`503 ci_authz_unavailable`)、讀寫分離評估 (`viewRepo` vs `editMergeRequest`)、全回應 `Cache-Control: no-store` 與 server-side 錯誤日誌隔離（`../mega2` `d72e871`）；無新建證據目錄 |
| 2026-11-24 19:45:40 UTC | `CLB-15` | `../mega2` `cargo +nightly fmt --all --check`、`code_edit::` 14/14、`cl_head_revision_outbox` 3/3、`update_branch_signs_commit_and_backfills_references` 1/1、Codex Review R2 `PASS` | `complete` | `cas_update_cl_hashes_in_txn` 原子 `head_revision + 1`、`invalidate_ci_check_in_txn` 原位 `INVALIDATED`（清 `ci_task_id`/`ci_attempt_id`/`details_url` 保留 `ci_generation`）、`enqueue_cl_webhook_outbox_in_txn` 落盤不可變 `event_id` 與含 `head_revision` 負載、`create_new_cl` 同事務納入 `CLRefUpdateAcceptor`（`OneditVisitor` `refs/cl/<link>` 原子一致）並移除 `create_new_cl`／`cl_router::update_branch` 事務外重複派發（`../mega2` `070b2e7`）；無新建證據目錄 |
| 2026-11-24 20:04:10 UTC | `CLB-16` | `../mega2` `cargo +nightly fmt --all --check`、`change_list` 5/5、`api::router::tests` 4/4、Codex Review R2 `PASS` | `complete` | `ConditionResult::PENDING` 與無 panic `from_status`（`PASSED`/`PENDING`/其餘→`FAILED`）、以無 panic `TryFrom<check_result::Model>` 取代 `.unwrap()`/`.expect()` 並覆蓋退役 `CodeReview`/`ClaSign` 變體、`Condition` 補齊 7 個可選 CI 中繼欄位、`MergeBoxRes::from_condition` 強制全 `PASSED` 方 `MERGEABLE`、`CLDetailRes`/`ItemRes` 補齊向後相容欄位（`../mega2` `f0d46a9`）；無新建證據目錄 |
| 2026-11-24 20:34:30 UTC | `CLB-17` | `../mega2` `cargo +nightly fmt --all --check`、`ci_merge_gate` 4/4、`mono_api_service::merge` 3/3、`mono_api_service::authz` 28/28、`queue_merge_add_rejects` 2/2、Codex Review R3 `PASS` | `complete` | `[ci_checks].enabled` 門控 Merge Box 合成 `CiStatus` `PENDING`→`UNMERGEABLE`、`ensure_merge_entry_prechecks` 接入 `ensure_ci_check_passed(&cl)`、`MergePayload` 持久化 `expected_head_revision`、B3 鎖定 `mega_cl FOR UPDATE` 後始終核驗 `cl.to_hash == row.new_id` 並對缺失／失配 `expected_head_revision` fail-closed 拒併（阻斷全情境入隊後 `A->B->A` 含舊負載與新 `rev=3 PASSED`）、鎖內零網路 I/O 重驗 `(head_revision, commit_id, PASSED)`（`../mega2` `c738e56`）；無新建證據目錄 |
| 2026-11-24 21:51:00 UTC | `CLB-18` | `../mega2` `cargo +nightly fmt --all --check`、`cargo test --lib webhook_service::` 25/25、Codex Review R7 `PASS` | `complete` | `WebhookService` 背景 `cl_webhook_outbox` 有界連續並發池（`max_in_flight`）、啟動校驗 `outbox_lease_secs ∈ [total_deadline_secs + 30, 86400]`、顯式事務 `FOR UPDATE SKIP LOCKED` + `clock_timestamp()` `lease_epoch` 隔離（含關機／提交異常單輪 `jsonb_to_recordset` 批次隔離釋放與全轉換路徑 5s/關機上界）、每輪新鮮 `X-Mega-Timestamp` 規範 V2 重簽（golden vector 與 `orion2` 一致）、每請求 IP-pinned `reqwest::Client`（`no_proxy` + `Policy::none` + 永禁 metadata/link-local/unspecified/multicast 與 `webhook_router` 共用策略）、有界 `redrive_dead_letter_cl_webhooks(limit <= 100, max_redrive_age)`（`../mega2` `131e07c`）；Phase 2（`CLB-10`～`CLB-18`）全數收口並已清理 `docker-compose.test.yml`，無新建證據目錄 |
| 2026-11-24 22:03:00 UTC | `CLB-19` | `../megaui` `vitest` `client.test.ts` 14/14、`pnpm lint:deps`（1044 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R4 `PASS` | `complete` | `@megaui/engine/services/orion2` 純伺服端客戶端、`ORION2_*` fail-closed 設定（禁密鑰 `< 32B`、禁內嵌憑證與路徑前綴）、`node:crypto` 60s HS256 JWT（精確對齊 `orion-contracts::JwtClaims` `nbf`/`exp`/`aud[]`/`kid` 與單一最小 scope）、全套嚴格 Zod schemas（`validate_target` `<= 256B` 與 RFC3339 時間戳對齊）、全流程 body 逾時與自訂 abort 原因非重試分類、`redirect: "error"` 與 `./services/orion2` 子路徑匯出（`../megaui` `c27ad1b`）；無新建證據目錄 |
| 2026-11-24 22:15:00 UTC | `CLB-20` | `../megaui` `csrf.test.ts` 5/5、`[...segments]/route.test.ts` 2/2、`env-sample.test.ts` 2/2、`apps/web/tests/unit` 25/25 檔、`pnpm lint:deps`（1048 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R4 `PASS` | `complete` | `apps/web/lib/adapter/csrf.ts` 規範來源白名單守衛（僅讀 `APP_BASE_URL`/`BETTER_AUTH_URL`/`BETTER_AUTH_TRUSTED_ORIGINS`、對齊 Better Auth 同協議同埠 `localhost <-> 127.0.0.1` 別名、絕不信 `Host`/`X-Forwarded-Host`/`request.url`）、全 `/api/mega/` `POST`/`PUT`/`DELETE` 前置 `403 CSRF_ORIGIN_REJECTED` 防護，並同步補齊 5 個 Playwright E2E、7 個契約測試與 `playwright.config.ts`/`env.example` 合法 `Origin`（`../megaui` `8f0d4ec`）；無新建證據目錄 |
| 2026-11-24 22:25:00 UTC | `CLB-21` | `../megaui` `cl-backend.contract.test.ts` 5/5、`pnpm lint:deps`（1050 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R4 `PASS` | `complete` | `@megaui/engine/services/mega2/cl-backend.ts` 嚴格 `.strict()` Zod wire schemas（精確對齊 `mega2` `CheckType`/`ConvType`/`MergeStatus`）、全部 10 個 CL 操作（僅轉發 `cookie`、`per_page <= 50`、`Mega2ClRequestOptions` 精簡表面、fail-closed 映射 `Mega*Error`）、`checkMega2ClCiAuthz` 嚴格錯誤碼分類與 `./services/mega2` 子路徑匯出（`../megaui` `7261428`）；無新建證據目錄 |
| 2026-11-24 22:59:41 UTC | `CLB-22` | `../megaui` `schema.test.ts` 2/2、`migrate.test.ts` 11/11、`cl-projection.test.ts` 6/6、`cls.test.ts` 10/10（獨立 `postgres:16` 容器＋`db:migrate`）、`drizzle-kit generate` 零差異驗證、`pnpm lint:deps`（1052 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R11 `PASS` | `complete` | 獨立不可變 `mega_cl_links` 身分映射表（`0022_mega_cl_links.sql` + `0022_snapshot.json`，零 user FK、零寫入 `mega_cls`、與本地 `createCL` 共用 `CL_NUMBER_LOCK_NS` 跨雙表取最大編號）、無寫回即時投影（`open`/`closed` 列表＋有界並發 `MERGE_BOX_CONCURRENCY = 8`＋403/404 排除＋`files-changed` 頁數語義完整分頁＋精確 hunk `++`/`--` 計數＋保留 `mega2Action`/`oldPath`＋無證據不偽造 `passing`）、全路由強制登入與 `ViewRepo` 授權、CSRF 防護與嚴謹留言歸屬（`../megaui` `7f24560`）；無新建證據目錄 |
| 2026-11-24 23:16:04 UTC | `CLB-23` | `../megaui` `orion-authz.test.ts` 6/6、`pnpm lint:deps`（1054 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R6 `PASS` | `complete` | 共用強制 Cedar 資源授權守衛 `apps/web/lib/adapter/orion-authz.ts`（`authorizeClRead`/`authorizeClWrite`/`authorizeTaskAccess`）與 `@megaui/engine` 匯出 `assertWorkspaceMember`；以 `@/lib/mega2-session` 單一事實源（`feishuMega2Principal`/`deriveMega2Actor`）區分大小寫綁定 `mega2` principal、查表驗證全工作區主體唯一性（含 `legacy<->legacy`、`blank-name email`、`legacy<->Feishu` 四向衝突 fail-closed `403 ci_authz_principal_conflict`）、拒停權帳號與缺 cookie 請求、跨歷史 attempt 反查與 `fetched.task_id === rawId` 核驗（`../megaui` `fc7440f`）；無新建證據目錄 |
| 2026-11-24 23:25:06 UTC | `CLB-24` | `../megaui` `orion-checks.test.ts` 5/5、`pnpm lint:deps`（1056 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R3 `PASS` | `complete` | `apps/web/lib/adapter/orion-checks.ts`、`errors.ts`（`OrionAuthzError` 400/401/403/404/503 映射）與 `handlers/cls.ts` `GET /api/mega/cls/[n]/checks` 接線；先過 `authorizeClRead` 方以 60s `task.read` JWT 完整游標分頁查詢 `listTasks` 與 `listAttemptTargets`（含游標循環與頁數上界 fail-closed `503`），嚴格綁定當下 `(head_revision, to_hash)` 避免舊版通過結果偽裝為當前頭 CI，本地模式亦優先查 `mega_cl_links` 且未配置／無 `link` 完整回退既有行為，零憑證洩漏（`../megaui` `6270b78`）；無新建證據目錄 |
| 2026-11-24 23:34:21 UTC | `CLB-25` | `../megaui` `checks/trigger/route.test.ts` 5/5、`pnpm lint:deps`（1060 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R3 `PASS` | `complete` | `POST /api/mega/cls/[n]/checks/trigger` 完整實作：規範來源 CSRF (`403 CSRF_ORIGIN_REJECTED`) → 登入 (`401`) → 必填單值合法 `Idempotency-Key` (`400 IDEMPOTENCY_KEY_REQUIRED`) → 串流 `32 KiB` 主體上界 (`413 PAYLOAD_TOO_LARGE`) → 強制 Cedar `editMergeRequest` (`authorizeClWrite`) → 即時 `mega2` Open CL 與 `detail.link === authz.clLink` 核驗 (`409 CL_NOT_OPEN`/`503`) → 60s `task.write` JWT 呼叫 `POST /v1/tasks` 帶入 `head_revision` 與 `refs/cl/<link>`、白名單透傳 `409 stale_head_revision`、全回應 `Cache-Control: no-store` 且零憑證洩漏（`../megaui` `a1be687`）；無新建證據目錄 |
| 2026-11-24 23:42:46 UTC | `CLB-26` | `../megaui` `orion/tasks/route.test.ts` 3/3、`pnpm lint:deps`（1064 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R3 `PASS` | `complete` | 建立共用輔助 `apps/web/app/api/mega/orion/shared.ts` 與 `GET /api/mega/orion/tasks`、`GET /api/mega/orion/tasks/[taskId]` 唯讀 BFF 路由；未配置回 `503 ORION2_UNCONFIGURED`、未登入回 `401`、嚴格單值查詢參數白名單（拒 `environment_id` 與重複／未知鍵 `400`）、強制 `authorizeClRead`/`authorizeTaskAccess("read")` 並將缺失 CL (`404`) 統一映射為與 Cedar `ci_authz_denied` 逐位元組一致之 `403`、以 60s `task.read` JWT 查詢且全回應 `Cache-Control: no-store` 零憑證洩漏（`../megaui` `9cb5e25`）；無新建證據目錄 |
| 2026-11-24 23:48:16 UTC | `CLB-27` | `../megaui` `orion/tasks/route.test.ts` 3/3、`orion/attempts/[attemptId]/targets/route.test.ts` 2/2、`pnpm lint:deps`（1066 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R2 `PASS` | `complete` | `GET /api/mega/orion/attempts/[attemptId]/targets` 唯讀 BFF 路由：校驗配置 (`503`)、登入 (`401`)、合法 `attemptId` 與 `limit`/`cursor` 單值查詢參數 (`400`)，經 `authorizeTaskAccess({ attemptId }, "read")` 支援歷史與最新 attempt 歸屬反查與強制 Cedar `viewRepo` 驗權，同步於 `shared.ts` 將全部 `OrionAuthzError(403/404)` 歸一化為逐位元組一致之 `403 ci_authz_denied` 消除授權路徑側信道，通過後以 60s `task.read` JWT 查詢且零憑證洩漏（`../megaui` `94af637`）；無新建證據目錄 |
| 2026-11-24 23:53:03 UTC | `CLB-28` | `../megaui` `orion/workers/status/route.test.ts` 2/2、`pnpm lint:deps`（1068 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R2 `PASS` | `complete` | `GET /api/mega/orion/workers/status` 唯讀 BFF 路由：依序校驗配置 (`503 ORION2_UNCONFIGURED`)、登入 (`401`) 與有效非停權工作區成員 (`assertWorkspaceMember` + `!banned`，先於查詢參數校驗，非成員／停權回 `403`、成員 DB 故障回 `503`，零呼叫 Orion2)，嚴格校驗 `status`/`limit`/`cursor` 並固定綁定伺服端 `ORION2_ENVIRONMENT_ID`（忽略客戶端 `environment_id`）以 60s `task.read` JWT 查詢 `GET /v1/workers/status`，全回應 `Cache-Control: no-store` 且零憑證洩漏（`../megaui` `668e5d9`）；無新建證據目錄 |
| 2026-11-24 23:56:24 UTC | `CLB-29` | `../megaui` `orion/tasks/[taskId]/retry/route.test.ts` 2/2、`pnpm lint:deps`（1070 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R1 `PASS` | `complete` | `POST /api/mega/orion/tasks/[taskId]/retry` 重試寫入 BFF 路由：依序執行規範來源 CSRF (`403 CSRF_ORIGIN_REJECTED`)、配置 (`503`)、登入 (`401`)、零未預期查詢與合法 `taskId` (`400`)、必填單值 `Idempotency-Key` (`400 IDEMPOTENCY_KEY_REQUIRED`) 及 `authorizeTaskAccess({ taskId }, "write")` 強制 Cedar `editMergeRequest` 驗權（唯讀／非成員／`off`/`shadow`／跨環境／缺 `cl_link` 統一回 `403`，不可用回 `503`），通過後以 60s `task.write` JWT 轉發並原樣傳遞 `Idempotency-Key`、白名單透傳 `409 stale_head_revision` 且全回應 `Cache-Control: no-store` 零憑證洩漏（`../megaui` `d74ef1e`）；無新建證據目錄 |
| 2026-11-24 23:59:20 UTC | `CLB-30` | `../megaui` `orion/tasks/[taskId]/cancel/route.test.ts` 2/2、`pnpm lint:deps`（1072 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R1 `PASS` | `complete` | `POST /api/mega/orion/tasks/[taskId]/cancel` 取消寫入 BFF 路由：依序執行規範來源 CSRF (`403 CSRF_ORIGIN_REJECTED`)、配置 (`503`)、登入 (`401`)、零未預期查詢與合法 `taskId` (`400`) 及 `authorizeTaskAccess({ taskId }, "write")` 強制 Cedar `editMergeRequest` 驗權（唯讀／非成員／`off`/`shadow`／跨環境／缺 `cl_link` 統一回 `403`，不可用回 `503`），通過後以 60s `task.write` JWT 轉發 `POST /v1/tasks/{taskId}/cancel` 且全回應 `Cache-Control: no-store` 零憑證洩漏（`../megaui` `fa23993`）；無新建證據目錄 |
| 2026-11-25 00:06:05 UTC | `CLB-31` | `../megaui` `attempts/[attemptId]/logs/sse-proxy.test.ts` 5/5、`pnpm lint:deps`（1074 模組零違規）、`pnpm turbo run typecheck`（12/12 套件，cache miss 實測）、Codex Review R2 `PASS` | `complete` | 背壓解耦 SSE 代理引擎 `sse-proxy.ts`：`parseSseProxyConfig` 與 `validateSseProxyConfig` 強制上下界（`interval ∈ [1000,15000]`、`timeout ∈ [200,2000]`、`teardown ∈ [100,1000]`、`maxDuration ∈ [10000,600000]`）、pull-driven `highWaterMark: 1` 逐 chunk 串流零整檔快取、獨立計時器於 stalled client／掛起／拋錯下有界中止上下游、`maxDurationMs` 追蹤末位元組對未換行 chunk 補前導 `\n` 後送 `retry: 1000\n\n`、有界 `cancel()` 與零殘留計時器，並同步將 `.gitignore`/`.libraignore` 之 `logs` 收窄為 `/logs` 避免路由目錄被忽略（`../megaui` `db62501`）；無新建證據目錄 |
| 2026-11-25 00:11:24 UTC | `CLB-32` | `../megaui` `attempts/[attemptId]/logs/route.test.ts` 4/4、`pnpm lint:deps`（1076 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R2 `PASS` | `complete` | `GET /api/mega/orion/attempts/[attemptId]/logs` SSE 路由接線：依序校驗配置與 SSE 邊界 (`503`)、拒 `Sec-Fetch-Site: cross-site` (`403`)、登入 (`401`)、原始未修剪 `after`/`Last-Event-ID` 與 `attemptId` (`400`)，建連前經 `authorizeTaskAccess({ attemptId }, "read")` 跨歷史 attempt 反查與強制 Cedar `viewRepo` 驗權，建連期間即時轉發客戶端 `AbortSignal`，以 60s `log.read` JWT 連線 Orion2 並設定 `text/event-stream` / `no-cache, no-transform` / `X-Accel-Buffering: no`，串流中注入 `CLB-31` `recheckAuth` 雙重驗證 `resolveWebActor`（含 `sessionId`/`kind` 綁定）與 `authorizeClRead`，任一登出或撤權即時中止上下游（`../megaui` `426ea10`）；Phase 3 BFF 與 SSE 全數收口，無新建證據目錄 |
| 2026-11-25 00:23:06 UTC | `CLB-33` | `../megaui` `checks/page.test.tsx` 3/3、`packages/i18n/` 20/20、`pnpm lint:deps`（1078 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、Codex Review R3 `PASS` | `complete` | 升級 `apps/web/app/[lang]/workspace/cls/[n]/checks/page.tsx` 與 `build-log-viewer.tsx`（含 `en.ts`/`zh-CN.ts` 對等文案）：100% 保留既有 `data-mega-cls` 選擇器與 stub 回應相容，呈現 Orion2 任務控制列（Trigger/Retry/Cancel＋含重試歷史 attempt 切換）、瀏覽器端綁定 `{ action, commitSha/taskId }` 之穩定 `Idempotency-Key`（失敗重用、成功／換 commit 輪換）、`EventSource` 跨 chunk 行拼接與僅對 `log.chunk` 單調 `sequence` 去重之 5000 行上限日誌視圖、卸載／切換自動斷線，以及任一 `queued`/`running` 項目存在即每 3s 自動輪詢（`../megaui` `1327389`）；無新建證據目錄 |
| 2026-11-25 00:40:31 UTC | `CLB-34` | `../megaui` `merge-box.test.ts` 2/2（5×5 窮盡開／合矩陣）、`packages/i18n/` 20/20、`pnpm lint:deps`（1081 模組零違規）、`pnpm turbo run typecheck`（12/12 套件）、`pnpm turbo run build`（12/12 套件含全部 8 條新 API 路由）、Codex Review R7 `PASS` | `complete` | 整合 Merge Box CI 阻斷與 CL 列表／詳情即時 CI 狀態：`merge-box.tsx` 對所有非 `passing` CI 呈現明確狀態原因與 `data-mega-cls="merge-box-checks-link"` 且維持 `passing`+`queue-ready` 零變動，`cls/[n]/layout.tsx` 顯示 `data-mega-cls="detail-ci"` 連結、即時輪詢、非破壞性背景重整錯誤提示、合併失敗回饋與 `mega2` 合併權限範圍界定，`cls/page.tsx` 顯示 `data-mega-cls="row-ci"` 與即時輪詢，並同步確保 `page.tsx`/`files/page.tsx`/`revisions/page.tsx` 在共用 CL 背景輪詢錯誤時保留快取與依賴查詢（`../megaui` `0a18f7c`）；Phase 4 UI 全數收口，無新建證據目錄 |
| 2026-11-25 01:19:56 UTC | `CLB-35` | `check-worker-deploy.sh` + `--self-test`（61 例＋零臨時檔洩漏）+ `--check-compose deploy/compose.fullstack-debug.yaml`（15 服務）、`docker compose config`、`RUN_ID=clb35-trunk-011632 bash scripts/deploy/fullstack-debug.sh smoke`（全通＋零殘留）、`../mega2` `webhook_delivery_allowed_private_cidrs_parses_comma_env_and_rejects_empty` 1/1（`../mega2` `3ea3fa7`，Codex R2 `PASS`）、Codex Review R1 `PASS` | `complete` | 參數化 `deploy/compose.fullstack-debug.yaml`：`mega2` 參數化 `MEGA_CONFIG`／`MEGA_MONOREPO__ADMIN`／`MEGA_MONOREPO__PUSH_POLICY`／`MEGA_CEDAR__ENFORCEMENT`／`MEGA_GIT__*`／`MEGA_OCI__ENABLED`／`MEGA_CI_CHECKS__*`／`MEGA_WEBHOOK_SECRET_ENC_KEY`／`MEGA_WEBHOOK_DELIVERY__ALLOW_HTTP`（對齊 `CLB-12` 實碼欄位名）與 `ALLOW_LOOPBACK`／`ALLOWED_PRIVATE_CIDRS`，於 entrypoint 清除空可選變數以保留 `mega2` 嚴格 fail-closed 校驗；`orion-server` 參數化 `ORION_MEGA2_*_FILE` 與 callback/default 設定且零硬編碼憑證；`megaui` 參數化可選 `ORION2_*`；並同步修復 `../mega2` `with_list_parse_key("webhook_delivery.allowed_private_cidrs")` 與打包 `config-review.toml`；既有 trunk 煙霧零回歸且無新建證據目錄 |
| 2026-11-25 03:24:43 UTC | `CLB-36` | `bash -n scripts/deploy/cl-e2e-smoke.sh`、`cl-e2e-smoke.sh --self-test`（4 valid / 8 invalid RUN_ID）、`check-worker-deploy.sh`（+ `--check-compose deploy/compose.fullstack-debug.yaml`）、實戰 15 容器全鏈路 E2E `RUN_ID=clb36-e2e-032204`（Steps 1–5 全通＋零殘留）、Codex Review R5 `PASS` | `complete` | 新增 `scripts/deploy/cl-e2e-smoke.sh`（動態 `0700` 密鑰、`GIT_ASKPASS`/隔離 `HOME` 零 PAT 入 argv/URL、全程 `timeout` 守衛、外層 `trap` 零殘留清理）實測 Review＋`MEGA_CEDAR__ENFORCEMENT=enforce`＋`libra` 後端＋真實 `buck2 build //...` 完整 5 步閉環（Step 1 CL `OOCUNFFQ` 自動建置 `PASSED`/`MERGEABLE`；Step 2 `megaui` BFF `/cls`/`/cls/1`/`/checks` 與即時 SSE 3168B 日誌含 `CL_E2E_BUCK2_STEP1_LOG_OK`＋`BUILD SUCCEEDED`；Step 3 缺 `Origin`/偽造 `Host`/唯讀 Cedar `403`、缺 `Idempotency-Key` `400` 與授權冪等觸發；Step 4 破壞 `BUCK` 推送 `head_revision=2` 失效舊 CI→`FAILED` 並遭 `mega2` HTTP `409` 與 `megaui` `409 MEGA_CONFLICT` 雙重阻斷合併；Step 5 修復推送 `head_revision=3` `PASSED` 並經 `megaui` 合併落地 `main`）；同卡於 `deploy/compose.fullstack-debug.yaml` 以 `pg_isready -h 127.0.0.1` 消除 Postgres initdb Unix socket 競態，實戰期同步修復並推送跨倉缺陷 `../mega2` (`1de1120`、`80d534d`、`101623b`、`da9de36`) 與 `../megaui` (`16d4a60`)（全數經獨立測試與 Codex `PASS`）；無新建證據目錄 |
| 2026-11-25 09:50:15 UTC | `CLB-37` | `orion2`: `cargo fmt/clippy/test/build`、`run-integration.sh`（`clb37-ci-085317`, `isolation-test passed`, `libra_to_buck2` 1/1, `staging_worker` 8/8, `restore-db-lifecycle`, `restore-rto-smoke`）、遠端 `orion2 CI` run `45582445013`（`7d8a0fc`）`success`、`check-worker-deploy.sh --check-docs`（4 files OK）；`../mega2`: `cargo +nightly fmt --all --check`＋8 個獨立過濾器全綠（`config::` 274/274、`migration::` 68/68、`cl_ci_check` 5/5、`cl_ci_authz` 1/1、`code_edit::` 14/14、`change_list` 5/5、`ci_merge_gate` 6/6、`webhook_service::` 25/25，合計 398/398）；`../megaui`: `turbo run typecheck`（12/12）、`lint:deps`（1081 模組零違規）、Vitest（318 檔 / 3075 passed）、`turbo run build`（12/12）、遠端 `ci` run `45542202709`（`063a564`）`success`；忽略檔對帳（`orion2`/`mega2` 零差異、`megaui` `libra diff --old 16ac5e7 --new HEAD -- .gitignore .libraignore` 兩檔同改 `logs->/logs` 零新增差異）；Codex Review R2 `PASS` | `complete` | 新增運維指南 `docs/operations/cl-pipeline.md`（同步收口 R2 P2 明確說明 `environment_id` 於 `/tasks` 拒絕、於 `/workers/status` 忽略），同步 `docs/plan/plan-long.md`（誠實標註 `PT-09`/`PT-10` 已交付子集並保留未交付項為獨立 `候選`）與 `docs/plan/plan-status.md`（全 37 卡 `done / complete`，本計劃關閉）；零生產檔改動；`docs/plan/evidence/` 無新建目錄（僅維持既有 `pt01`/`pt02`/`pt03`）、測試容器／卷與暫存檔零殘留；`CLB-01`～`CLB-36` 已簽名提交並推送至三倉 `main`，`CLB-37` 經 Codex Review R2 `PASS` 後以收口提交簽名落地並推送 `orion2` `main`（依終止鏈末端 `no-release` 協議） |

## 完成判據

- [x] 所有任務卡（`CLB-01`～`CLB-37`）滿足 `G-*`，粒度審計表已核對。
- [x] 全部 37 張非 `DEFER-*` 任務卡為 `Lifecycle=done` 且 `Acceptance=complete`（`CLB-37` 依終止鏈末端 `no-release` 收口協議於本收口提交完成登記）。
- [x] 每張卡的 `Verification` 均已實際執行，結果記錄於「實施證據匯總」。
- [x] `orion2` 收口全量已跑：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`、`scripts/ci/run-integration.sh`（`passed >= 1`、`failed = 0`、`evidence ok`）。
- [x] `../mega2` 與 `../megaui` 收口全量門已跑並全綠（每個過濾器獨立非零通過數守衛）。
- [x] 實戰 15 容器全鏈路 E2E（`scripts/deploy/cl-e2e-smoke.sh`）與既有 trunk 煙霧（`scripts/deploy/fullstack-debug.sh smoke`）均通過且零殘留。
- [x] 必要 API、運維文檔、OpenAPI snapshot 與 `check-worker-deploy.sh --check-docs` 全綠。
- [x] 每張卡的 `Rollback mode` 已驗證或於證據寫明範圍；前向遷移均針對對應獨立 DB namespace 驗證升級。
- [x] 計劃（R7）與 `CLB-01`～`CLB-36` 各卡 Codex review 均達明確 `PASS`，P0/P1 全數關閉（`CLB-37` 經本輪收口 review `PASS` 後即時提交）。
- [x] 本計劃未新建任何證據目錄或證據檔案。
- [x] `plan-long.md` 與 `plan-status.md` 已同步，`CLB-01`～`CLB-36` 修改倉庫均已簽名提交並推送至 `main`（`CLB-37` 隨本收口提交簽名推送 `orion2` `main`）。

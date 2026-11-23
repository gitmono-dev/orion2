# orion2 新版 Worker（`orion-worker` / PT-05）容器化測試部署開發計劃（2026-11-20）

## 文檔職責

**執行版本：** 本文件是 `orion2` 新版構建執行端 **`orion-worker`**（承接 `plan-long.md` `PT-05：新 runner agent`、`DEFER-BCP-02`、`DEFER-PRD-01` 及 `plan-20261119-mega-integration.md` `DEFER-INT-01` 的容器化測試與 Buck2 執行子集）的現行日期計劃，模板為 `plan-template.md` `v2.14-orion`。

**設計原則（依用戶明確決議）：**
1. **以測試與部署簡潔性為最高優先，暫不考慮宿主機層面安全加固**：先以最簡潔、可一鍵啟動維護的架構打通完整業務鏈路與 `docker compose` 端對端測試；所有重型宿主機隔離／防逃逸加固（雙帳號最小能力、`pivot_root` 命名空間、cgroup v2 委託、定容 `tmpfs` 硬上限守衛、多因子反偽造掛載驗證與生產憑證基礎設施）統一移入「非目標與延後項」（`DEFER-WK-02`、`DEFER-WK-06`、`DEFER-WK-08`），待後續生產加固或 `PT-08` VM 階段承接。
2. **四核心服務全採靜態容器一次性部署，不做動態建立容器**：`orion-server`、`scorpiofs`、`orion-worker` 與 `buck2` 四個服務全部容器化，透過單一 **`deploy/compose.worker.yaml`** 執行 **`docker compose up -d --build --wait`** 一次性拉起（零動態建立／銷毀容器、零掛載 `/var/run/docker.sock`、統一使用 `orion2-${RUN_ID}` Compose 專案名以對齊 `ER-14`）。

本文解決三項核心問題：
1. **補齊 `orion2` 正式執行端 `crates/orion-worker` 並打通四容器靜態拓撲**：
   - `orion-server` 容器（搭配 `postgres`、`rustfs`、`rustfs-init`，並透過顯式 opt-in `ORION_ALLOW_CONTAINER_BRIDGE=1` 支援 Compose 橋接網路，預設維持 100% 既有 `127.0.0.1` 限制）負責任務排程、WebSocket 控制面與 SSE 日誌查詢；
   - `scorpiofs` 容器（透過 Compose 檔案相對路徑 `build.context: ../../scorpiofs` 直接複用 `../scorpiofs/Dockerfile` `v0.4.1`，由單一 `orion-worker` 1:1 獨佔控制）提供每任務寫時複製（CoW）FUSE OverlayFs 工作區隔離（唯讀 MST/2 快照下層 ＋ 每任務私有可寫 `upper` 層），以 `bind propagation: rshared` 暴露位於宿主機非 named-volume `shared` 掛載點下的共享目錄；
   - `buck2` 常駐容器（`deploy/Dockerfile.buck2`，鎖定 Buck2 `2026-10-31` 並附 SHA-256 校驗與 `orion-worker buck2-agent`）以 `bind propagation: rslave` 掛載同一共享 `scorpiofs` 目錄，並與 `orion-worker` 在相同容器路徑 `/var/lib/orion-worker/attempts` 共掛共享 attempt 卷 `orion-worker-attempts`（供可選 `ORION_WORKER_WORKSPACE_BACKEND=libra` 檢出交付），直接於對應工作區目錄內以單層 `--isolation-dir <attempt_iso>` 與每任務專屬 `HOME=/var/lib/orion-buck2-state/<attempt_iso>` 執行 `buck2 build --no-buckd --console=simple`；建置結束或取消後即刻回收進程組並刪除 `<cwd>/buck-out/<attempt_iso>` 與 `<state_root>/<attempt_iso>`（啟動時亦清空 `<state_root>/*` 孤兒目錄）；
   - `orion-worker` 容器（`deploy/Dockerfile.worker`，含 `orion-worker`、`orion-mst2-fixture` 與自 `../../libra` 建置之 `libra`）以 `rslave` 掛載同一共享 `scorpiofs` 目錄（供啟動核對 `scorpiofs` 重啟後之磁碟殘留）並掛載共享卷 `/var/lib/orion-worker/attempts`（私有認證暫存置於未共享之 `/var/lib/orion-worker/auth`），連接 `orion-server` WS（`/v1/workers`）、透過獨佔互斥鎖序列化向 `scorpiofs` 容器建立／清理／銷毀工作區、透過內網 HTTP+NDJSON 驅動 `buck2` 容器並串流 `Output`/`TargetStatus`/`Complete`，且僅於確認整個建置進程組完全停止（`ESRCH`）與 `buck2-agent` 清理成功（`cleanup_ok=true`）後，方負責刪除 `scorpiofs` 工作區或 `/var/lib/orion-worker/attempts/<attempt_id>` 與私有 `/var/lib/orion-worker/auth/<attempt_id>`（未確認停止或清理失敗則保留共用現場並轉 `Degraded`）。
2. **交付一鍵 `docker compose` 離線 Worker Smoke（`deploy/compose.worker.yaml`）**：交付規範 MST/2 離線 fixture 服務（`orion-mst2-fixture`，基於 `mst2-codec`）與純離線 Starlark Buck2 fixture（`//smoke:ok`、`//smoke:fail`，零外部 prelude 下載），由 `scripts/deploy/worker-compose-smoke.sh` 實測成功建置、失敗建置、實機 `500 SNAPSHOT_ERROR` 回收、SSE 日誌、`targets` API、CoW 隔離無交叉污染、`scorpiofs` 重啟恢復與零殘留清理。
3. **交付全鏈路調試基礎設施 Compose（`deploy/compose.fullstack-debug.yaml`，含 `mega2` 與 `megaui`）**：在單一隔離橋接網路下一次性拉起 `mega2`（`build.context: ../../mega2`、含獨立 PG/Redis/RustFS 與 `MEGA_MST2__ENABLED=true`）、`megaui`（`build.context: ../../megaui`，含 `megaui-db-init`、`megaui-collab`、`megaui`）、`orion-server`（獨立 PG/RustFS，嚴守 `GC-13`）、`scorpiofs`（`rshared` 連 `http://mega2:8000`）、`buck2`（`rslave`）與 `orion-worker`（`rslave`），搭配 `scripts/deploy/fullstack-debug.sh`（於 `.tmp/test-infra/fullstack-debug/${RUN_ID}/` 動態生成憑證，零硬編碼密鑰）驗證全 6 服務健康探針、`mega2 → scorpiofs → orion-server → orion-worker → buck2` 真實建置閉環，以及同 `RUN_ID` 新 shell 與可控部分啟動失敗後 `down` 完整回收（MegaUI 瀏覽器建置頁→Orion2 BFF 互動待 `plan-20261119-mega-integration.md` `INT-14`～`INT-20` 合入後自動啟用）。

本文只規劃任務，不宣稱實現完成。落地時每張卡先按 ER-02 刷新目標倉庫源碼錨點，再按任務卡逐項驗收，並於每卡同變更同步更新對應運維文檔（`ER-06`）、`plan-status.md` 與本文件「實施證據匯總」。

### 適用範圍

- **`orion2` 新增 crate 與橋接測試 opt-in**：
  - `crates/orion-worker`（庫 ＋ `orion-worker` 主二進位含 `run`/`buck2-agent` 子命令 ＋ `orion-mst2-fixture` 測試二進位，納入根 `Cargo.toml` workspace members）；
  - `crates/orion-server` 與 `crates/orion-logs`（新增預設關閉之 `ORION_ALLOW_CONTAINER_BRIDGE=1` opt-in，保留 100% 既有 `127.0.0.1` 限制測試）。
- **契約與整合介面**：複用 `crates/orion-contracts`（含 `plan-20261119-mega-integration.md` Phase 1 精確卡集（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）凍結的 `TaskSourceRef` 與 `WsMessage::Cancel`）與 `crates/orion-server` `GET /v1/workers` WebSocket 通道；透過 Compose 內網消費 `scorpiofs`（`../scorpiofs` `v0.4.1`）`/v3/workspaces` HTTP API；保留顯式可選 `ORION_WORKER_WORKSPACE_BACKEND=libra`（Libra Smart HTTP 拉碼）與可選 `mega2` Artifacts 上傳。
- **容器佈署、Compose 測試／全鏈路調試、CI 與文檔**：`deploy/Dockerfile.server`、`deploy/Dockerfile.worker`、`deploy/Dockerfile.buck2`、`deploy/compose.worker.yaml`、`deploy/compose.fullstack-debug.yaml`、`deploy/worker-scorpio.toml.example`、`deploy/orion-worker.env.example`、`scripts/deploy/{check-worker-deploy.sh,worker-compose-smoke.sh,fullstack-debug.sh}`、`scripts/ci/{run-integration.sh,collect-evidence.sh,check-evidence.sh,validate-workflow.py}`、`docs/operations/{ci.md,server.md,worker.md}`、`docs/plan/{plan-long.md,plan-status.md}`。

### 非目標

- **不實作宿主機安全加固與防逃逸沙箱**（雙帳號最小 4 能力、`pivot_root`、兩段式唯讀重掛載、`CLONE_NEWPID`/`NEWNET`/`NEWIPC`、cgroup v2 委託與 `pids.max`、定容 `tmpfs` 硬上限驗證與反偽造掛載驗證）：依用戶要求本期專注測試部署簡潔性，全數登記於 `DEFER-WK-02`、`DEFER-WK-06`、`DEFER-WK-08`。
- **不做動態建立／銷毀建置容器**：不引入 `/var/run/docker.sock` 或 `docker-socket-proxy`；`orion-server`、`scorpiofs`、`orion-worker`、`buck2` 全部由 `docker compose up` 一次性靜態部署（動態一次性容器或 KVM VM 留待 `PT-08`）。
- **不在本計劃實作 MegaUI 瀏覽器建置頁面／BFF 到 Orion2 之整合**（屬 `plan-20261119-mega-integration.md` `INT-14`～`INT-20`）；本計劃 `WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 提供已連通之 6 服務全鏈路調試 Compose 並驗證 `mega2 → scorpiofs → orion-server → orion-worker → buck2` 與 `megaui`/`megaui-collab` 健康就緒。
- 不實作 `PT-06`（VM Image Catalog HTTP / S3 presign）、`PT-07`/`PT-08`（`orion-scheduler` 宿主機 daemon、KVM/QEMU VM 與 Terminal）。
- 不相容舊 Mega Orion `/v2` Worker 協議，亦不使用 `scorpiofs` 已退役的 `/antares/*` 或 `/api/fs/*` 介面。
- 不修改 `../mega2`、`../megaui` 或 `../scorpiofs` 倉庫源碼（`mega2` MST/2 歷史 commit / 未合併 CL 視圖發布納入 `DEFER-WK-07`）。
- 不刪除或破壞 `crates/orion-test-support` 既有的 `fake_worker` 與 `staging-worker` 回歸測試。
- 不觸碰遠端 production 環境；未獲遠端推送授權前不執行 `libra push`。

### 成功定義

- `orion2` workspace 納入 `crates/orion-worker` 並可編譯產出 `orion-worker` 與 `orion-mst2-fixture` 二進位，生產路徑無 `unwrap()`/`expect()`/`panic!()`（`GC-11`）。
- `orion-worker` 通過 `FakeBuck2Executor` 下的真實 `orion-server` 整合與故障測試（同卡接入 `scripts/ci/run-integration.sh` 與 `validate-workflow.py`）：`Register` → `Heartbeat` → `Task` → `Ack` → `TargetStatus`/`Output` → SSE 續傳 → `Complete`、純文字錯誤碼（`conflict`/`invalid_jwt`/`stale_lease`/`unavailable`）、WS 斷線重連、憑證到期重連、`WsMessage::Cancel` 與 `SIGTERM` 優雅退出。
- `deploy/compose.worker.yaml` 一鍵啟動 `postgres`、`rustfs`、`rustfs-init`、`orion-server`（`ORION_ALLOW_CONTAINER_BRIDGE=1`）、`mst2-fixture`、`scorpiofs`（`rshared`）、`buck2`（`rslave`）與 `orion-worker`（`rslave`）全靜態容器組，`scripts/deploy/worker-compose-smoke.sh` 實測通過：
  - 每次任務透過 `scorpiofs` `/v3/workspaces` 以固定 `view_id` 掛載獨立 CoW FUSE 工作區，於 `buck2` 容器驗證 `rslave` FUSE 可見，執行純離線 Starlark 目標 `//smoke:ok`（`status=succeeded`、SSE 日誌非空、`targets` API 含 `success`）與 `//smoke:fail`（`status=failed`、失敗日誌可讀）；
  - 驗證未知 `commit_sha` 觸發 `scorpiofs` 實機 `500 SNAPSHOT_ERROR` fail-closed 並清除 `Failed` 條目；
  - 連續兩次建置在 `scorpiofs` 私有 `upper` 層零交叉污染；任務結束後 `GET /v3/workspaces`、`<store>/workspaces-v3` 與 `buck2` `/var/lib/orion-buck2-state` 均為空；驗證 `scorpiofs` 中斷重啟後啟動清理行為；
  - 測試結束透過 `trap` 攜帶同一 `--env-file` 執行 `docker compose -p "orion2-${RUN_ID}" ... down -v --remove-orphans` 完整回收。
- `deploy/compose.fullstack-debug.yaml` 搭配 `scripts/deploy/fullstack-debug.sh` 可一鍵拉起含 `mega2`（MST/2）、`megaui`（含 `megaui-db-init`、`megaui-collab`）、`orion-server`、`scorpiofs`、`buck2` 與 `orion-worker` 之全鏈路調試環境，資料庫與物件儲存嚴格隔離（`GC-13`）、零硬編碼密鑰、全部 6 服務健康探針就緒、`mega2 → scorpiofs → orion-server → orion-worker → buck2` 真實建置通過，且同 `RUN_ID` 新 shell `down` 與可控部分啟動失敗後同 `RUN_ID` `down` 完整回收。
- 全部 38 張卡（`WK-01`～`WK-38`）依 `plan-template.md:201-244`、`ER-06`、`ER-12` 與終止鏈 D 組協議完成驗證、同卡更新 `docs/operations/{ci.md,server.md,worker.md}`，並於 `WK-14` 完成 `plan-long.md`（清理既有私有路徑）與 `plan-status.md` 最終對帳收口。

## 事實基線

> 行號於 2026-11-20 核對，開工當天依 ER-02 刷新。過期錨點只作線索。

| 類別 | 當前事實 | 證據 |
|---|---|---|
| workspace | 5 個 crate：`orion-contracts`、`orion-db`、`orion-logs`、`orion-server`、`orion-test-support`；edition 2024，`rust-version = "1.98.0"`，無 `orion-worker` crate；`.gitignore` 與 `.libraignore` 僅忽略 `.tmp/test-infra/` | `orion2/Cargo.toml:1-47`、`orion2/rust-toolchain.toml:1-4`、`orion2/.gitignore:11-12` |
| `orion-server` 與 `orion-logs` 網路限制 | `orion-server` `parse_loopback_listen` 僅允許 `127.0.0.1:<port>`、`health_check()` 要求 `ORION_LISTEN` 為 loopback、`load_config_with_secret_files` 強制使用 `*_FILE` 且拒絕 `TEST_JWT_POLICY.iss`；`orion-logs` `validate_loopback_endpoint` 僅允許 `http://127.0.0.1:<port>` | `orion2/crates/orion-server/src/config.rs:178-190,304-405`、`orion2/crates/orion-server/src/main.rs:159-167,196-200`、`orion2/crates/orion-logs/src/s3.rs:64-85` |
| `scorpiofs` (`v0.4.1`) 容器、設定鍵、鎖與 v3 HTTP 契約 | 單一二進位 `scorpio`；官方 `Dockerfile` 使用 `rust:1.98-slim-bookworm` → `debian:bookworm-slim`；有效設定鍵僅為扁平 `store_path`/`mst2_base_url`/`mst2_auth_token`/`log_level` 或分區 `[server]`(`store_path`/`log_level`)＋`[mst2]`(`base_url`/`auth_token`)；`docker-compose.yml:133-176` 預設使用 named volume `scorpiofs-data`，`bind propagation: rshared` 範例要求宿主源目錄位於 `shared` 掛載點且不嵌套於 Docker named volume（`deploy/README.md:101-120`）。v3 路由共 8 條；`entries` 為純記憶體表（重啟後為空），`WorkspaceStatus` 無客戶端關聯 ID；`create()` 全程持有 `workspace.runtime.lock()` 導致準備期 `list()` 阻塞；`SnapshotError` 回 HTTP `500` `code="SNAPSHOT_ERROR"` 並留存 `MountState::Failed`；`shutdown_cleanup()` 保留磁碟 dirty `upper` | `../scorpiofs/Dockerfile:10,40,91-97`、`../scorpiofs/src/util/config.rs:8-13,146-155`、`../scorpiofs/scorpio.toml.example:1-9`、`../scorpiofs/docker-compose.yml:133-176`、`../scorpiofs/deploy/README.md:101-120`、`../scorpiofs/src/workspace/service.rs:159-167,314-395,658-671,849-965` |
| `scorpiofs` CoW FUSE 與 MST/2 要求 | `SnapshotReader::resolve_request` 強制 canonical MST/2 profile（`require_canonical=true`），需 `GET /api/v2/snapshots/capabilities`、`POST /resolve`、`POST /{sid}/metadata/pages`、`POST /{sid}/objects`（或 `/blob`），由 `mst2-codec = "=0.4.0"`（rev `dc5ec7650a221ec07a62f4dea4be9ddf17ad924e`）編解碼；每個 workspace 掛載於 `<store_path>/workspaces-v3/<uuid>/mount`（`f_type=0x65735546`、`allow_other`） | `../scorpiofs/Cargo.toml:63`、`../scorpiofs/src/snapshot/reader.rs:500-540`、`../scorpiofs/src/snapshot/capabilities.rs:152-215`、`../scorpiofs/src/workspace/mount.rs:23-78,221` |
| `buck2` CLI 與隔離目錄實測事實 | 本機實測 `buck2 2026-10-31-e8edae33cd7cbc6d042c58bb55a2a900ac6ad489`：`--isolation-dir <name>` 僅接受**單層目錄名**（不可含 `/`），建置輸出位於 `<cwd>/buck-out/<name>`，daemon 狀態資訊寫入 `$HOME/.buck/buckd/...`；無 prelude 時不存在內建 `genrule`，須以最小 Starlark `.bzl` 規則（`ctx.actions.run`）實作純離線建置 | 本機實測 `buck2 --version`、`buck2 build --help`、`buck2 --isolation-dir iso-test-1 build --no-buckd --console=simple //smoke:ok`（2026-11-20） |
| `mega2` MST/2 快照視圖契約 | `POST /api/v2/snapshots/resolve` 要求 `delivery = "full"`；`view_id = sha256("mega.mst2.namespaceview\0" || commit_oid_bytes)`（格式 `sha256:<64位小寫hex>`），未命中回傳 `VIEW_NOT_FOUND`；開啟 `MEGA_MST2__ENABLED=true` 並推送至 `/project` 後即時發布 MST/2 頭端視圖 | `../mega2/src/ceres/snapshot/view.rs:18-30`、`../mega2/src/api/router/snapshot_router.rs:587-675,766-776`、`../scorpiofs/tests/mst2-e2e/acceptance.sh:58-95` |
| server WS 入口與錯誤幀 | `GET /v1/workers` 僅於 WS 升級時驗證 `SERVER_RUNNER_JWT_POLICY`（`aud=orion.v1.server`、`scope=runner.connect`、`max_ttl_secs=900`）；首幀須於 5s 內送出 `Register`；執行期錯誤（`invalid_jwt`/`conflict`/`stale_lease`/`unavailable`）於升級後以純文字幀回傳；Ping 5s / Pong 10s；出站通道上限 256 | `orion2/crates/orion-contracts/src/jwt.rs:45-50`、`orion2/crates/orion-server/src/ws.rs:25-33,101-121,284-285,318-347,932-940` |
| WS 契約幀與 Target 校驗 | 現有 7 種 `WsMessage`（`deny_unknown_fields`）；`validate_target` 檢查 `//` 前綴、禁 `..`/`\`/`\0` 及長度 `<= 256`；`TaskSourceRef` 與 `WsMessage::Cancel` 由三倉整合計劃 `INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08` 補齊 | `orion2/crates/orion-contracts/src/ws.rs:10-80`、`orion2/crates/orion-contracts/src/ids.rs:41-62`、`orion2/docs/plan/plan-20261119-mega-integration.md:127-140` |
| Libra CLI 能力 | 支援 `init --vault false`、`auth login --host <host> --username <user> --with-token`、`fetch origin <ref> --depth 1`、`switch --detach <commit>`、`rev-parse --verify`、`status --porcelain -z` 與 `LIBRA_NO_HOOKS=1`（`LIBRA_CONFIG_GLOBAL_DB` 優先於 `XDG_CONFIG_HOME`） | `../libra/src/command/init.rs:45`、`../libra/src/command/auth.rs:22,48-55,280`、`../libra/src/internal/config.rs:1491`、`../libra/src/command/status/input.rs:28-36`、`../libra/src/internal/repo_hooks.rs:27` |
| 測試基礎設施與 Compose 現況 | `scripts/test-infra/common.sh:50` 規範 `COMPOSE_PROJECT="orion2-${RUN_ID}"`；`scripts/ci/run-integration.sh` 執行所有 PG/RustFS ignored 整合測試；`../mega2/Dockerfile`、`../megaui/apps/web/Dockerfile`（`db-init`/`runner`）、`../megaui/apps/collab-server/Dockerfile` 提供容器建置檔；`megaui` 之 Orion2 BFF/建置頁待 `INT-14`～`INT-20` 落地 | `orion2/scripts/test-infra/common.sh:37-58`、`orion2/scripts/ci/run-integration.sh:24-284`、`../mega2/linux-megaui-compose.yml:25-236`、`../megaui/apps/web/Dockerfile:58-97`、`orion2/docs/plan/plan-20261119-mega-integration.md:60` |

### 當前缺口

| ID | 缺口 | 影響 | 證據 | 計劃動作 |
|---|---|---|---|---|
| GAP-WK-01 | `orion2` workspace 缺乏正式 `orion-worker` crate、權威環境鍵註冊表設定載入器與短效憑證管理 | 無法作為獨立容器進程連接 `orion-server` 或 fail-closed 拒絕未知設定鍵 | `orion2/Cargo.toml:3-9`、`orion2/crates/orion-server/src/ws.rs:284-285` | WK-01、WK-15、WK-02 |
| GAP-WK-02 | 缺乏處理伺服器純文字錯誤碼幀、退避重連、Lease 柵欄、取消中斷（`WsMessage::Cancel`）與憑證到期重連的 WS 與協調器 | 重複註冊、過期 JWT 或取消請求會導致協定誤判或 `stale_lease` | `orion2/crates/orion-server/src/ws.rs:25-33,284-285,318-347,932-940` | WK-03、WK-04 |
| GAP-WK-03 | 缺乏整合 `scorpiofs v0.4.1` `/v3/workspaces` 的 CoW FUSE 工作區供應器（含 1:1 獨佔互斥序列化、`view_id` 鎖定、`500 SNAPSHOT_ERROR`、總時限有界模糊逾時／未確認停止保留現場 fail-closed `Degraded` 與重啟磁碟殘留清理）及可選 Libra／Artifacts 模組 | 無法在多任務間以 `scorpiofs` CoW 安全隔離源碼並防止在執行端仍運作時誤刪共用目錄 | `../scorpiofs/src/workspace/service.rs:159-167,314-395,658-671,902-965`、`../mega2/src/ceres/snapshot/view.rs:18-30` | WK-05、WK-06、WK-16、WK-07、WK-17 |
| GAP-WK-04 | 缺乏 `BuildExecutor` 抽象（`FakeBuck2Executor` ＋ 常駐 `buck2` 容器執行端 `buck2-agent` 含鎖前孵化 `PreLockSpawner`（雙重 `fork`＋四角色關 FD＋測試專用 `test_m_pre_exit_gate`/`test_pre_setpgid_gate` 雙屏障確定性 `(H1)`/`(H2)` 握手）、`go_pipe`/`err_pipe`、`admission_mutex` 內 `ExecLifecycle`＋`op_gen` 追蹤擁有權（`tracked_by_reconcile_gen: Option<u64>`）及逾時即時撤銷／`reconcile_outcomes`／`watch`、`.agent_degraded.json` 與 `.boot_epoch.lock`/`.worker_instance.lock`＋`POST /v1/recover/clear-degraded`／`RemoteBuck2Executor`／`OutputChunker`）、進度解析與主進程組裝 | 無法在靜態 `buck2` 容器內零鎖繼承、零競態確定驗證握手與逾時遲到零殘留並安全執行／取消／對帳恢復 | `orion2/docs/plan/plan-long.md:152-158`、本機 `buck2` 實測 | WK-08、WK-09、WK-36、WK-18、WK-10、WK-38 |
| GAP-WK-05 | `orion-server` 與 `orion-logs` 硬編碼限制 `127.0.0.1` 無法於橋接容器網路啟動，且缺乏規範離線 MST/2 fixture 服務與純離線 Starlark Buck2 fixture | 四容器橋接 Compose 無法啟動控制面或驅動 `scorpiofs` 離線 Smoke | `orion2/crates/orion-server/src/config.rs:178-190`、`orion2/crates/orion-logs/src/s3.rs:64-85`、`../scorpiofs/src/snapshot/reader.rs:534` | WK-19、WK-20、WK-28、WK-22 |
| GAP-WK-06 | 缺乏四容器一次性 `deploy/compose.worker.yaml`、靜態／文檔與負向 fixture 衛生檢查器、離線 Smoke 與重啟對帳雙後端故障恢復驗證、含 `mega2`＋`megaui` 之全鏈路調試 `deploy/compose.fullstack-debug.yaml`（含可選 `libra` 後端跨容器共享卷至 `buck2` 整合驗證）與運維收口文檔（及清理 `plan-long.md` 既有私有路徑） | 無法一鍵完成離線 Worker 測試、雙後端重啟不誤刪驗證、全端聯調、`libra` 跨容器建置與 `PT-05` 收口 | `orion2/deploy/`、`../mega2/linux-megaui-compose.yml`、`orion2/docs/plan/plan-long.md:5,25-32` | WK-11、WK-29、WK-32、WK-21、WK-23、WK-12、WK-30、WK-24、WK-13、WK-33、WK-34、WK-31、WK-27、WK-25、WK-26、WK-35、WK-37、WK-14 |

## 與其它計劃的關係

| 計劃/文檔 | 關係 | 本計劃處理 |
|---|---|---|
| `orion2/docs/plan/plan-long.md` | 承接 `PT-05：新 runner agent`，解除 `DEFER-BCP-02`、`DEFER-PRD-01` 之容器化測試部署路徑 | 已於 `plan-long.md:42` 連結至本計劃（維持誠實 `候選` 狀態）；完工後由 `WK-14` 清理 `plan-long.md:5,25-32` 既有私有路徑並更新進度 |
| `orion2/docs/plan/plan-20261119-mega-integration.md` | 承接 `DEFER-INT-01` 的容器化 Buck2 執行測試子集（生產主機安全加固仍留 `DEFER-WK-02`/`06`/`08`）；依賴 Phase 1 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）凍結的 `TaskSourceRef` 與 `WsMessage::Cancel`；與 `INT-21`（`deploy/trinity-compose.yml`）互不覆蓋；MegaUI 瀏覽器建置頁→Orion2 BFF 整合由其 `INT-14`～`INT-20` 負責 | `WK-01`、`WK-15`、`WK-02`、`WK-03` 可先行；`WK-04` 起依賴 `DEP-WK-01`（`INT-08`）；`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 另以 `deploy/compose.fullstack-debug.yaml` 提供 6 服務調試拓撲，與 `trinity-compose.yml` 零檔案衝突 |
| `../scorpiofs` (`v0.4.1`)、`../libra` (`0.30.147`)、`../mega2`、`../megaui` | 外部同層專案，分別提供 `scorpiofs`、`libra` CLI、`mega2`（MST/2＋Libra Smart HTTP）與 `megaui`（`web`/`collab-server`） | 透過 `deploy/compose.worker.yaml`（`../../scorpiofs`、`additional_contexts.libra: ../../libra`）與 `deploy/compose.fullstack-debug.yaml`（`../../mega2`、`../../megaui`、`../../scorpiofs`、`../../libra`）直接編排建置，不修改四者倉庫源碼 |
| `orion2/docs/plan/plan-20261027-basic-control-plane.md` & `plan-20261030-production-rollout.md` | 前置已關閉計劃（`PT-04` 控制面與測試設施） | 複用 `orion-contracts`、`orion-server`、`scripts/test-infra`（統一 `orion2-${RUN_ID}` 命名）與 `scripts/ci/run-integration.sh` |
| `orion2/docs/plan/plan-status.md` | 單一執行狀態視圖 | 每張卡推進時同變更更新 `plan-status.md` 與本文件「實施證據匯總」；`WK-14` 負責最終對帳與終止鏈收口 |

## 評審結論與修訂記錄

成稿前與歷輪 Codex Review（含 R8～R28）按 `plan-template.md:137-150` 十二維度逐一審查並修訂：

| 維度 | 結論 | 修訂動作 |
|---|---|---|
| 合理性 | 以四容器靜態一次性部署打通 `PT-05` 測試鏈路，將宿主機防逃逸加固誠實延後，投入產出最合理 | 聚焦測試簡潔性，宿主機安全項目全數登記於 `DEFER-WK-02`/`06`/`08` |
| 可行性 | 實測驗證本機 `buck2 2026-10-31`、`scorpiofs v0.4.1` 設定結構／canonical MST/2／`runtime.lock()` 行為、`orion-server`/`orion-logs` loopback 限制、`rshared` 宿主前提，並補齊可選 `libra` 後端在 `orion-worker` 與 `buck2` 容器間之共享 attempt 掛載與跨進程停止對帳 | 修正 `--isolation-dir` 為單層名＋獨立 `HOME`；於 `orion-worker` 與 `buck2` 同路徑 `/var/lib/orion-worker/attempts` 共掛共享卷、劃分兩段清理與啟動對帳（`/v1/reconcile`）＋斷流取消確認等待；新增 `WK-35`、`WK-36`、`WK-37`、`WK-38` |
| 任務卡粒度 | R8～R15 嚴格按 `G-03` 與 `G-02` 逐單一服務／完整失敗交付與獨立可證偽 pass/fail 結果核計並拆卡 | 依 `G-09` 保留原編號主軸並追加 `WK-15`～`WK-38`（將 `buck2-agent` 清理失敗語義＋測試併回 `WK-09` 確保同卡完整可發布，`WK-36` 專注 `/cancel`、`/v1/reconcile` 與世代柵欄），全部 38 卡嚴格滿足 `AC <= 7/8`、非 ER-04 `VER <= 4/8`（`WK-14` `5/20`/`4/20`）、零 `EX-*` |
| 依賴與順序 | 全倉 38 張卡形成單一無環串行鏈（`G-06`、`G-10`、`ER-12`），消除 `plan-status.md`、`docs/operations/worker.md` 與跨卡共用寫集衝突 | 刷新 DAG、依賴登記表、`plan-status.md` 阻塞欄與每卡寫集（全部含 `plan-status.md` 與本計劃） |
| 完整性 | 補齊每張部署與恢復驗證卡同卡更新 `docs/operations/worker.md`（嚴守 `ER-06` 與 `G-02`）、`WK-11` Dockerfile（參數白名單 `curl -f`/`wget`＋`urlparse`＋13 負向＋`verify_503_probe_result` 解耦含 `125` 模擬）、真實 `scorpio config validate` 搭白名單＋`check-env-file`、`WK-09` 專責核心執行／`PreLockSpawner`／雙測試屏障與內部握手逾時降級（無端點依賴）、`WK-36` 專責 `/cancel`／`/v1/reconcile` 端點級 `(H1)`/`(H2)` 請求＋`tracked_by_reconcile_gen`（逾時撤銷）／`reconcile_outcomes`／`watch`＋回 `200` 前重檢、`WK-05`/`10`/`38`/`37` 與 `WK-14` 終止鏈 | `WK-11`/`29`/`32`/`12`/`30`/`24`/`13`/`33`/`34`/`31`/`27`/`25`/`26`/`35`/`37` 同卡維護 `docs/operations/worker.md`；明確切分 `WK-09` 核心門禁／逾時測試與 `WK-36` 端點 `(H1)`/`(H2)` 測試 |
| 安全性 | 在「不做重型宿主機安全加固」邊界內仍嚴守憑證脫敏、零硬編碼密鑰、零 shell 拼接、雙重 target 防注入、`GC-13` 分庫分桶、預設 `127.0.0.1` 限制，且 `libra` 暫存認證置於未共享之 `/var/lib/orion-worker/auth` 不暴露予 `buck2` | 動態憑證置於 `.tmp/test-infra/...`（`0700`/`0600`）；`ORION_ALLOW_CONTAINER_BRIDGE=1` 顯式 opt-in；全宿主調試端口綁定 `127.0.0.1` |
| 功能正確性 | 依真實 `scorpiofs` `service.rs:360,658` 鎖語義修正模糊建立處理；修正可選 `libra` 後端跨容器交付至 `buck2` 之共享路徑、清理失敗 fail-closed 回報及斷流／重啟時序防誤刪 | `WK-05`/`WK-16`/`WK-08`/`WK-09`/`WK-36`/`WK-18`/`WK-10`/`WK-37` 鎖定停妥確認與隔離目錄／狀態目錄失敗即轉 `AgentDegraded` 且保留現場契約 |
| 接口兼容 | 嚴守 `orion.v1` 與 `scorpiofs v0.4.1` `/v3/workspaces` 契約；預設不改變 `orion-server`/`orion-logs` loopback 行為；誠實界定 `WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 與 `INT-14`～`INT-20` 邊界 | `WK-19` 保持 100% 既有測試相容；`WK-37` 與 `WK-25`/`WK-26`/`WK-35` 實測 6 服務健康＋雙後端真實建置與重啟對帳 |
| 資料流與控制流 | 單併發 Lease、單調 `sequence`；`WK-09`/`10` 先孵化 `PreLockSpawner` 後開 `.agent_instance.lock`（零鎖繼承），明定四角色關 FD、兩階段握手及**成對測試專用屏障 `test_m_pre_exit_gate`（`M` 寫 `pid_pipe` 後 `_exit` 前通報並阻塞）與 `test_pre_setpgid_gate`（`child` `setpgid` 前通報 `'B'` 並阻塞）**，精確對接 `(H1)`/`(H2)` 放行與 `'T'` 停止確認時序；`WK-36` 嚴守 **`.agent_instance.lock -> reconcile_queue_mutex -> admission_mutex -> .recovery.lock`** 與 `tracked_by_reconcile_gen: Option<u64>` 逾時撤銷，保證終態表歸零 | `WK-05`/`16`/`08`/`09`/`36`/`18`/`10`/`38`/`37` 鎖定 `M`／`child` 專用測試屏障與 `op_gen` 撤銷契約；統一 `orion2-${RUN_ID}` |
| 性能與容量 | WS 幀 `<= 64 KiB`、佇列 256、`scorpiofs` 響應 `<= 4 MiB`、模糊清理總時限 30s、`OutputChunker` `8 KiB`／`250ms`／`64 MiB` 排空防死鎖、每任務即建即毀零累積（僅未確認停止／清理失敗 fail-closed 保現場並標 `Degraded` 供人工介入） | 納入性能與容量摘要表並在各卡驗證 |
| 可靠性與容錯 | 覆蓋 WS 斷線、憑證到期、`Cancel`/`stale_lease`、斷流確認、組長先退後代延遲退出（`ESRCH`）、`SIGSTOP`＋`SIGKILL` 立即取鎖、`WK-09` 雙專用測試門 `test_m_pre_exit_gate`/`test_pre_setpgid_gate` 握手階段與核心內部握手逾時／取消降級，及 `WK-36` 經 `/cancel` 與 `/v1/reconcile` 兩端點各自執行之完整 `(H1)`/`(H2)` 拒絕 `200`＋降級實測、排空失敗拒 `200`、有界 EOF、對帳逾時撤銷追蹤＋遲到結算雙表歸零測試、`spawning` 與 `.boot_epoch.lock` | 納入故障恢復矩陣與 `WK-09`/`36`/`10`/`38`/`37` 自動化測試與雙後端實機 `--test-worker-recovery` |
| 可維護性 | `orion-contracts` 為唯一 WS/JWT 事實源；`SUPPORTED_ENV_KEYS` 權威註冊表配 `--check-config`／`check-env-file` 為唯一環境鍵事實源；`orion-mst2-fixture` 鎖定與 `scorpiofs` 相同 `mst2-codec` 版本；ADR 按序整理並標明廢棄決策；`ER-13` 觸發理由精確對齊模板 | 整理 `ADR-WK-01`～`ADR-WK-06`、`WK-20` 標 `T-5` 並同步 `plan-status.md` 單視圖 |

### 修訂歷史

| 時間 | 觸發 | 變更內容 | 原卡 → 新卡 | 受影響的引用 |
|---|---|---|---|---|
| 2026-11-20 03:44:47 UTC | 初稿成稿 | 建立 `orion-worker` 開發計劃（`WK-01`～`WK-12`） | 無 → `WK-01`～`WK-12` | `plan-status.md`、`plan-long.md` |
| 2026-11-20 05:27:42 UTC | 用戶要求 | 將版本控制工具由 Git 統一改為 Libra | 無 | `ADR-WK-05`、`WK-06`、`plan-status.md` |
| 2026-11-20 06:35:00 UTC ～ 07:48:00 UTC | Codex Review R1～R6 ＋ 引入 `scorpiofs` | 歷經 R1～R6 強化主機安全隔離並導入 `scorpiofs v0.4.1` CoW FUSE 隔離層（演進至 `WK-01`～`WK-23`） | 歷次拆卡 | 歷史演進記錄保留於 Codex review log |
| 2026-11-20 08:25:00 UTC | Codex R7 ＋ 用戶新需求 | 暫停 Review，過渡評估容器化與 Buck2 容器化 | 暫存過渡版 | `plan-status.md` |
| 2026-11-20 09:05:00 UTC | 用戶最終架構原則決議 | 依「不考慮主機安全、專注測試部署簡潔性」與「四服務靜態一次性容器部署」重構為 13 張卡（`WK-01`～`WK-13`） | 重構為 `WK-01`～`WK-13` | 全部 ADR、DAG、審計表、`plan-status.md` |
| 2026-11-20 09:40:00 UTC | 用戶確認長期運行策略（策略 1） | 維持每任務即建即毀並補齊 `buck2` 隔離狀態清理 | 卡數不變 | `ADR-WK-01`、`ADR-WK-04`、`GC-WK-03`、`plan-status.md` |
| 2026-11-20 09:58:00 UTC | 用戶新增全鏈路調試 Compose 需求 | 新增 `WK-13`（全鏈路調試 Compose）並將文檔收口卡順移為 `WK-14` | 新增 `WK-13`＋`WK-14` | `ADR-WK-06`、DAG、審計表、`plan-status.md` |
| 2026-11-20 11:41:51 UTC | Codex R8 FAIL（2 P0 + 11 P1 + 3 P2）＋ 實碼核查 | 修正 `buck2 --isolation-dir`、Compose `../../` context、新增 `WK-19`/`WK-20`、拆分 `WK-15`～`WK-18`/`WK-21`、統一 `orion2-${RUN_ID}` 命名與終止鏈協議 | 14 卡 → 21 卡（`WK-01`～`WK-21`） | 全部 ADR、DAG、審計表、`plan-status.md` |
| 2026-11-20 11:51:04 UTC | Codex R9 FAIL（0 P0 + 5 P1 + 2 P2） | 拆分 `WK-22`～`WK-25`、重寫 `scorpiofs` 獨佔鎖序列化＋總時限模糊 `Degraded`、補條件實機 `buck2` 與同 `RUN_ID` `down` 驗證、排除 `/var/lib/docker/volumes`、`WK-20` 標 `T-5` | 21 卡 → 25 卡（`WK-01`～`WK-25`） | `ADR-WK-06`、DAG、審計表、`plan-status.md` |
| 2026-11-20 11:58:41 UTC | Codex R10 FAIL（0 P0 + 4 P1 + 1 P2） | 強化 `WK-22` `set -euo pipefail`、統一 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1`（`rc=42` + `partial-up.marker`）、拆出 `WK-26`/`WK-27`/`WK-28`、全部部署卡同卡更新 `docs/operations/worker.md` | `WK-20`→`WK-20`,`WK-28`；`WK-13`→`WK-13`,`WK-27`；`WK-25`→`WK-25`,`WK-26`（共 28 卡） | DAG、審計表、Phase 4 各卡、`plan-status.md` |
| 2026-11-20 12:08:19 UTC | Codex R11 FAIL（0 P0 + 2 P1 + 1 P2） | 拆解 `WK-11`→`WK-11`,`WK-29`、`WK-12`→`WK-12`,`WK-30`、`WK-13`→`WK-13`,`WK-31`（共 31 卡）；修正 `WK-27` `docker` 查詢獨立賦值與 `WK-22` 單一根暫存目錄 `trap` | `WK-11`→`WK-11`,`WK-29`；`WK-12`→`WK-12`,`WK-30`；`WK-13`→`WK-13`,`WK-31`（共 31 卡） | DAG、審計表、Phase 4 各卡、`plan-status.md` |
| 2026-11-20 12:19:28 UTC | Codex R12 FAIL（0 P0 + 1 P1 + 2 P2） | 拆解 `WK-29`→`WK-29`,`WK-32`、`WK-13`→`WK-13`,`WK-33`,`WK-34`（共 34 卡，單一服務 1:1 謂詞）；強化 `WK-11` 驗證與 `WK-27` 失敗清理 `trap` | `WK-29`→`WK-29`,`WK-32`；`WK-13`→`WK-13`,`WK-33`,`WK-34`（共 34 卡） | DAG、審計表、Phase 4 各卡、`plan-status.md` |
| 2026-11-20 12:28:40 UTC | Codex R13 FAIL（0 P0 + 1 P1 + 1 P2） | 1) 修正可選 `libra` 後端跨容器交付至 `buck2`：在 `compose.worker.yaml`（`WK-32`）與 `compose.fullstack-debug.yaml`（`WK-31`）於 `orion-worker` 與 `buck2` 同路徑 `/var/lib/orion-worker/attempts` 共掛共享卷 `orion-worker-attempts`（`orion-worker` 透過 `additional_contexts.libra: ../../libra` 打包 `libra` 且私有認證置於未共享之 `/var/lib/orion-worker/auth`），明定雙端無重疊清理職責（`buck2-agent` 退場前清 `buck-out/<iso>` 與 `<state_root>/<iso>`，`WorkspaceManager` 於收到終態 `exit` 後刪 `/var/lib/orion-worker/attempts/<attempt_id>` 與 `/var/lib/orion-worker/auth/<attempt_id>`），並新增 `WK-35` 交付 Rust 整合測試 `tests/libra_to_buck2.rs` 及實機 `fullstack-debug.sh smoke --backend libra` 跨容器建置與清理驗證（共 35 卡）；2) 升級 `WK-11` 驗證：實際解析非註解 Dockerfile 指令與 `FROM`/`COPY --from=` 多階段結構，並依 `../scorpiofs/src/util/config.rs:146-155` 精確 schema 驗證 `worker-scorpio.toml.example`，且將 `orion-worker.env.example` 每條鍵名比對已實作 `crates/orion-worker/src/` 環境變數白名單 | 新增 `WK-35`（共 35 卡） | `ADR-WK-01`/`04`/`05`/`06`、架構圖、DAG、依賴表、審計表、`WK-05`/`WK-07`/`WK-11`/`WK-32`/`WK-31`/`WK-35`/`WK-14`、測試矩陣、追溯表、里程碑、`plan-status.md` |
| 2026-11-20 13:00:22 UTC | Codex R14 FAIL（0 P0 + 2 P1 + 2 P2） | 1) 修補斷流與單容器重啟對帳時序：新增 `buck2-agent` `POST /v1/reconcile` 與 `/cancel` 停止確認等待、`ExecError::{UnconfirmedStop, CleanupFailedDegraded}`，`orion-worker` 啟動須先經 `/v1/reconcile` 確認無活躍建置後方可 `cleanup_orphans(true)`／`scorpio.reconcile_startup(true)`，斷流後亦須 `/cancel` 確認後方可刪工作區，否則一律保留工作區並維持 `Degraded`，同步新增 `WK-37` 實測雙後端（`scorpiofs` 與 `libra`）重啟／斷流恢復；2) 補齊 `WK-09`→`WK-36`（拆出 `/cancel`、`/v1/reconcile` 與 `<cwd>/buck-out/<iso>`／`<state_root>/<iso>` 任一失敗即發出 `exit { success: false, cleanup_ok: false }`＋`AgentDegraded` 契約）；3) 強化 `WK-11` Dockerfile 解析（實際 `RUN`、末階段 `COPY --from=` 二進位、有效 `HEALTHCHECK ... CMD` 拒 `NONE`＋4 組負向樣本）與 `scorpiofs` 負向 TOML 樣本；4) 以權威 `SUPPORTED_ENV_KEYS` 註冊表（`WK-15`/`WK-02`）配 `WK-38`（`--check-config`/`check-env-file` 真實 `WorkerConfig::from_env_map` 校驗並拒未知鍵，供 `WK-11` 取代正則掃描並附負向鍵測試）（共 38 卡） | `WK-09`→`WK-09`,`WK-36`；`WK-10`→`WK-10`,`WK-38`；`WK-35`→`WK-35`,`WK-37`（共 38 卡） | 全部 ADR、架構圖、DAG、依賴表、審計表、`WK-15`/`02`/`05`/`16`/`08`/`09`/`36`/`18`/`10`/`38`/`19`/`11`/`37`/`14`、測試矩陣、追溯表、里程碑、故障恢復矩陣、兼容與文檔收口、完成判據、`plan-status.md` |
| 2026-11-20 13:09:02 UTC | Codex R15 FAIL（0 P0 + 4 P1 + 3 P2） | 1) 全進程組停止確認（`WK-09`/`WK-36`/`WK-10`）：於 `buck2-agent` 啟用 `PR_SET_CHILD_SUBREAPER`、循環回收 `waitpid(-pgid, WNOHANG)` 並以 `kill(-pgid, 0) == ESRCH` 證明同組後代全數退出後方可清目錄回 `200`（未獲 `ESRCH` 回 `500`＋`AgentDegraded`），新增組長先退後代延遲退出與逾時測試；2) `/v1/reconcile` 與在途 `/v1/exec` 世代柵欄（`WK-36`/`WK-18`/`WK-10`/`WK-37`）：新增 `admission_mutex`＋`(bound_session_id, agent_epoch)` 單調世代柵欄，重啟後經 `/v1/reconcile` 遞增 `agent_epoch`，延遲到達之舊世代 `/v1/exec` 原子拒絕 `409 STALE_WORKER_SESSION` 絕不啟動 `buck2`（附延遲代理驗證）；3) `CleanupFailedDegraded` 與 `UnconfirmedStop` 一律保留共用工作區（`WK-05`/`WK-16`/`WK-08`/`WK-18`/`ADR-WK-04`/`GC-WK-03`）：明定兩種錯誤皆不得刪除 `scorpiofs` 或 `/attempts/<id>` 且轉 `Degraded`，覆蓋雙 provider 與雙目錄各自失敗注入測試；4) 修復 `WK-09` 同卡完整性（`G-02`）：將雙目錄清理失敗終態 `exit { success: false, cleanup_ok: false }`＋`AgentDegraded` 與雙目錄各自注入測試並入 `WK-09`（`AC=7/8`、`VER=3/8`），`WK-36` 專責 `/cancel`、`/reconcile`、後代 `ESRCH` 與世代柵欄（`AC=6/8`、`VER=3/8`）；5) P2 全收口：`WK-11` 升級具體 Cargo/Buck2 `RUN` 命令正則、精確 `COPY --from=` `/usr/local/bin/<bin>` 目的操作數與 `:2730/health` `HEALTHCHECK`＋7 組負向樣本，並納入真實 `scorpio config validate` 正向驗證（`WK-11` 條件執行、`WK-12` 容器必跑）搭白名單拒絕未知鍵；`WK-37` `--test-worker-recovery` 補齊雙 Compose 拓撲實機斷流（確認清理＋失敗保留） | 不增卡數（38 卡不變：`WK-09`/`36`/`18`/`08`/`05`/`16`/`11`/`12`/`37` 更新） | `ADR-WK-01`/`04`、架構圖、`GC-WK-03`、Phase 3/4 退出條件、審計表、`WK-05`/`16`/`08`/`09`/`36`/`18`/`10`/`11`/`12`/`37`/`14`、測試矩陣、里程碑、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:18:21 UTC | Codex R16 FAIL（0 P0 + 2 P1 + 1 P2） | 1) 補齊單調所有權與抗延遲／重試／重放 `/v1/reconcile` 柵欄（`WK-10`/`WK-36`/`WK-18`/`WK-37`/`ADR-WK-04`）：`orion-worker` 透過私有持久卷 `auth/.boot_epoch`（`flock`+`fsync`+原子 `rename`）分配嚴格遞增 `worker_boot_seq` 搭 `(session_id, reconcile_seq)`；`buck2-agent` 於 `admission_mutex` 內將 `(owner_boot_seq, owner_session_id, owner_reconcile_seq, agent_epoch)` 持久化至 `<state_root>/.reconcile_owner.json`，原子拒絕過期 `boot_seq`（`409 STALE_RECONCILE_EPOCH`）、同 `boot_seq` 異 `session_id`（`409 CONFLICT`）及重放/非遞增 `reconcile_seq`（`409 REPLAYED_RECONCILE`），並由 `WK-36`＋`WK-37` 實測舊 `/v1/reconcile` 於新世代成功後補達被拒；2) 補齊 `AgentDegraded` 與未清理現場跨 agent＋Worker 重啟之持久化契約與可驗證恢復（`WK-09`/`WK-36`/`WK-05`/`WK-16`/`WK-18`/`WK-10`/`WK-38`/`WK-32`/`WK-31`/`WK-37`）：`buck2-agent` 於 `<state_root>/.inflight_execs/` 與 `.agent_degraded.json` 持久記錄執行意圖與停止／清理失敗（啟動保留控制檔絕不自動抹除，且 `.agent_degraded.json`／未結算 `.inflight_execs` 令重啟後 `GET /health`/`/v1/exec` 維持 `503` 且 `/v1/reconcile` 回 `409/500 DEGRADED_PRESERVED`）；Worker 側同步寫入私有 `auth/.worker_dirty_workspaces.json` 跨重啟保留 `scorpiofs` 與 `/attempts/<id>` 並維持 `Degraded`；新增可驗證 `clear-degraded --verify-clean`／`clear-dirty-state --verify-clean`（`WK-36`/`WK-05`/`WK-38`）及 `orion-buck2-state`/`orion-worker-auth` 持久卷（`WK-32`/`WK-31`），並於 `WK-37` 對雙失敗、雙後端實測 agent＋Worker 重啟保留與恢復；3) 修復 `WK-11` P2：`check_multistage` 改用 `shlex.shlex` 拆解 shell 子命令核對實際可執行命令與真實 `curl`/`wget` 健康探針、新增 `run_echo_cargo_spoof` 與 `hc_echo_spoof` 兩組負向樣本（共 9 組）並於存在 Docker 時實機建置與執行容器 `HEALTHCHECK` 命令驗證退出碼 | 不增卡數（38 卡不變：`WK-05`/`16`/`09`/`36`/`18`/`10`/`38`/`11`/`32`/`31`/`37` 同步升級） | `ADR-WK-01`/`04`/`06`、架構圖、`GC-WK-03`、Phase 3/4 退出條件、審計表、`WK-05`/`16`/`09`/`36`/`18`/`10`/`38`/`11`/`32`/`31`/`37`、測試矩陣、里程碑、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:24:43 UTC | Codex R17 FAIL（0 P0 + 3 P1 + 1 P2） | 1) 解決本進程在途 `.inflight_execs` 與啟動崩潰遺留之衝突（`ADR-WK-04`/`WK-09`/`WK-36`/`WK-37`）：僅於 `buck2-agent` **啟動時**掃描未結算 `.inflight_execs/*` 轉換寫入 `.agent_degraded.json`；穩態期 `.inflight_execs/*` 僅屬本進程已知 `active_execs`（不阻塞 `reconcile`！），並明定 `POST /v1/reconcile` 嚴格順序——(a) `.reconcile_owner.json` 單調所有權（優先回 `409` 護住新建置不被舊 `reconcile` 推翻）、(b) `.agent_degraded.json`（回 `DEGRADED_PRESERVED`）、(c) 持久化新所有權並停止／`ESRCH`／雙刪當前 `active_execs` 回 `200 clean`（`WK-36`/`WK-37` 覆蓋在途建置重啟＋遲來舊 `reconcile` `409` 並發交錯）；2) 強化 `--verify-clean` 崩潰窗口、雙目錄與兩側清污互鎖（`ADR-WK-04`/`WK-05`/`WK-09`/`WK-36`/`WK-38`/`WK-37`）：`WK-09` 新增寫入 `.inflight_execs`（先置 `spawning`）＋兩段 `go_pipe` 同步屏障（父寫持久 `(pgid, leader_start_ticks)` `fsync+rename` 後才送 `'G'` 允許子進程 `exec` `buck2`，消除 `spawn`-記 `pgid` 崩潰窗口）；`verify_clean_and_clear_degraded` 於 `.recovery.lock` 下嚴拒損壞／缺欄位記錄、檢查 `-pgid` `ESRCH`＋`/proc` 掃描、並同時檢查 `<state_root>` 與 `<cwd>/buck-out/<attempt_iso>`；恢復順序強制先 `agent clear-degraded` 後 `worker clear-dirty-state`（於 `.worker_recovery.lock` 下強制驗證 agent `/reconcile` `200 clean` 方許刪 `.worker_dirty_workspaces.json`，補足缺失/損壞記錄、殘留 `buck-out` 與活躍進程不可清污測試）；3) 修復 `.boot_epoch` 替換鎖 inode 競爭（`ADR-WK-04`/`WK-10`）：改用永不替換之獨立鎖檔 `<work_root>/auth/.boot_epoch.lock`（`flock`），於臨界區讀改寫 `.boot_epoch.tmp`＋`fsync`＋`rename`＋目錄 `fsync`，對損壞／`u64::MAX` 溢位 fail-closed 並新增並行啟動＋`.tmp` 崩潰窗口測試；4) 修復 `WK-11` P2：嚴格限定 `HEALTHCHECK CMD` 為無 shell 串接之單一 `curl`/`wget`（含 `-f`/`--fail` 與 `urlparse` 精確 `(http, 127.0.0.1, 2730, /health)`），擴充 12 負向樣本（含 `|| true`、錯 URL、缺 `-f`），有 Docker 時改跑 `docker inspect` 實際 `Healthcheck.Test` 正負向執行驗證 | 不增卡數（38 卡不變：`WK-05`/`09`/`36`/`10`/`38`/`11`/`37` 升級） | `ADR-WK-01`/`04`、架構圖、`GC-WK-03`、Phase 3/4 退出條件、審計表、`WK-05`/`09`/`36`/`18`/`10`/`38`/`11`/`37`、測試矩陣、追溯表、里程碑、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:33:36 UTC | Codex R18 FAIL（0 P0 + 3 P1 + 1 P2） | 1) 修復 `Command::spawn` `pre_exec` 阻塞 `go_pipe` 死鎖（`ADR-WK-04`/`WK-09`）：改用顯式異步信號安全 `fork()`＋雙管道（`go_pipe`＋`FD_CLOEXEC` `err_pipe`）＋`execve()` 協議（子進程不依賴 Rust `Command::spawn` 內部 error-pipe，`setpgid(0,0)` 後阻塞讀 `go_pipe` `'G'`，遇 EOF 立即 `_exit(125)` 零執行；父進程先取 `pid`/`/proc/<pid>/stat` starttime 寫入 `running` `.inflight_execs` 後再寫 `'G'` 放行 `chdir`＋`execve`，並透過 `err_pipe` 取回執行錯誤），補齊正常啟動、各屏障點崩潰與 `go_pipe` EOF 單元測試；2) 建立 Agent 與 Worker 跨進程互斥及常駐 Agent 記憶體刷新協議（`ADR-WK-01`/`04`/`WK-05`/`36`/`10`/`38`/`37`）：常駐 `buck2-agent` 啟動起持有 `<state_root>/.agent_instance.lock`（`flock(LOCK_EX | LOCK_NB)`）並開放 **`POST /v1/recover/clear-degraded`** 於單一 `admission_mutex` 內執行 `verify_clean_and_clear_degraded_locked`、遇在途建置拒 `409 AGENT_BUSY_ACTIVE_EXECS`、清理磁碟後**同步重置記憶體 `persistent_degraded = None`** 令 `/health` 立即回 `200` 且 `/reconcile` 回 `200 clean`；CLI `clear-degraded --verify-clean [--agent-url]` 傳入 URL 時直呼該端點，省略時嘗試 `LOCK_NB` 取 `.agent_instance.lock` 並在常駐存活時 `EWOULDBLOCK` fail-closed 拒單；對等於 Worker 側由 `orion-worker run` 終身持有 `auth/.worker_instance.lock`（`LOCK_NB`），`clear-dirty-state` 取該鎖（在線拒 `EWOULDBLOCK`）＋`.worker_recovery.lock`＋`.boot_epoch.lock` 取新 `boot_seq` 調 agent `/v1/reconcile` 得 `200 clean` 方解除，並新增並發／清污後 `/health`＋`/reconcile` 測試；3) 明定合法 `spawning` 崩潰遺留之四要素可驗證恢復規則（`ADR-WK-04`/`WK-36`/`WK-38`/`WK-37`）：損壞 JSON 與缺 `pgid` 之 `state="running"` 仍一律 fail-closed 拒清；`state="spawning"`（合法無 `pgid`）唯在同時滿足（i）結構合法為 `spawning`、（ii）位於在線 `admission_mutex`（`exec_id ∉ active_execs`）或離線獨佔 `.agent_instance.lock`（證明 `go_pipe` 寫端已關／EOF）、（iii）同 UID `/proc` 掃描 fail-closed 證實零存活 `ORION_EXEC_ID`/`HOME`/`--isolation-dir` 進程、（iv）`<state_root>/<iso>` 與（存在且無 `EIO`/`ENOTCONN` 之）`<cwd>/buck-out/<iso>` 皆淨空後方可恢復並納入單元與實機測試；4) 修復 `WK-11` P2 與追溯表：將 `HEALTHCHECK` 解析器改為嚴格選項與操作數白名單（拒 `-o -f`、未知選項與多 URL，強制真 `curl -f`/`--fail` 與精確唯一 `http://127.0.0.1:2730/health`），增補負向夾具 #13 `hc_o_dash_f`、於 Docker 實測增補實際 HTTP `503`（`AgentDegraded`）失敗驗證，並同步審計／追溯表／矩陣為 `13 負向` | 不增卡數（38 卡不變：`WK-05`/`09`/`36`/`10`/`38`/`11`/`37` 升級） | `ADR-WK-01`/`04`、架構圖、`GC-WK-03`、Phase 3/4 退出條件、審計表、`WK-05`/`09`/`36`/`10`/`38`/`11`/`37`、測試矩陣、追溯表、里程碑、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:39:24 UTC | Codex R19 FAIL（0 P0 + 2 P1 + 1 P2） | 1) 修復 `fork()` 子進程繼承 `.agent_instance.lock` 風險（`ADR-WK-04`/`WK-09`/`WK-10`）：強制 `.agent_instance.lock`、`.recovery.lock`、`.worker_instance.lock`、`.boot_epoch.lock` 及全部 daemon 描述符以 `O_CLOEXEC` 開啟；且在 `fork()` 後、子進程阻塞讀 `go_pipe` 前即顯式關閉繼承的實例鎖 FD 並執行異步信號安全 `close_range`（fallback 有界關閉迴圈），嚴格實施子進程保留 FD 白名單（`execve` 前僅 `{0, 1, 2, go_r(CLOEXEC), err_w(CLOEXEC)}`，`execve` 後僅 `{0, 1, 2}`）；`WK-09` 新增測試於放行長時子進程後 `SIGKILL` agent，確認後代存活且不含鎖 FD、新 agent 可立即可取得 `.agent_instance.lock` 進入降級對帳；2) 明定世代檢查→啟動預留→屏障→退場之 `ExecLifecycle` 原子狀態機與鎖序（`ADR-WK-04`/`WK-36`）：於同一 `admission_mutex` 內完成 `persistent_degraded`/`reconcile_in_progress`/`(session_id, agent_epoch)` 校驗與 **`ReservedSpawning`** 預留登記；`fork()` 取 `pid` 後在 Lock #2 轉入 `WaitingGate { pgid }`；落盤 `running` 後、寫 `'G'` 前在 Lock #3 再檢 `!aborted && !reconcile_in_progress` 轉 `Running { pgid }`（任一失敗／取消由 RAII `Drop` 守衛負責安全回收與 `done.notify_waiters()`）；`/v1/reconcile` 於 `admission_mutex` 內置 `reconcile_in_progress = true` 標記全體在途與預留 `aborted = true`、等待全部完成或至 `ESRCH`＋雙目錄淨空後方回 `200 clean`；`POST /v1/recover/clear-degraded` 拒任何 `reconcile_in_progress || !active_execs.is_empty()`（`409`）並嚴守固定偏序 `.agent_instance.lock -> admission_mutex -> .recovery.lock`；`WK-36` 增補「世代檢查後 `fork` 前」與「`fork` 後寫 `'G'` 前」注入並發 `/v1/reconcile` 與清污測試；3) 修復 `WK-11` P2：新增 `verify_503_probe_result` 分離並獨立校驗 Docker 啟動退出碼（`d_rc == 0`）、`OBS_503=1` 觀察標記與探針退出碼 `PROBE_RC`（嚴拒 `0` 與 shell 執行錯誤 `>= 126`），並加入模擬 `docker run` 失敗（`rc=125`/假鏡像）、缺 `503` 及 `rc=127` 之負向測試 | 不增卡數（38 卡不變：`WK-09`/`36`/`10`/`11` 升級） | `ADR-WK-04`、架構圖、`GC-WK-03`、Phase 3/4 退出條件、審計表、`WK-09`/`36`/`10`/`11`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:44:46 UTC | Codex R20 FAIL（0 P0 + 2 P1 + 1 P2） | 1) 修復 `fork()` 後關鎖前實例鎖繼承窗口（`ADR-WK-04`/`WK-09`/`WK-10`）：改採**鎖前孵化（`PreLockSpawner`）無繼承架構**——`buck2-agent` 啟動先建立匿名 `socketpair(SOCK_SEQPACKET | SOCK_CLOEXEC)` 並孵化常駐輕量 `spawner`（清空 FD 至僅 `{0,1,2,sock_c}` 並回報 `'R'`）後，**方才開啟並鎖定 `<state_root>/.agent_instance.lock`（`O_CLOEXEC`）**；每次啟動建置透過 `SCM_RIGHTS` 交付 `(go_r, err_w, stdout_w, stderr_w)` 由 `spawner` 雙重 `fork`（中間進程 `M` 同步寫回 `pid` 後立即退出，由具 `PR_SET_CHILD_SUBREAPER` 之 agent 直接接管收養並 `waitpid(-pgid)`/`ESRCH`），保證子進程／後代自 `fork` 瞬間起便**從未存在 `.agent_instance.lock` FD**；`WK-09` 新增於 `fork` 後尚未送 `'G'` 時 **`SIGSTOP` 暫停子進程＋`SIGKILL` 強殺父 agent**，實測重啟新 agent／離線 CLI 仍立即一次取得 `.agent_instance.lock` 並進入 `AgentDegraded`；2) 修復並發 `/v1/reconcile` 互斥與世代擁有權（`ADR-WK-04`/`WK-36`）：以具嚴格單調 **`op_gen: u64`** 之 **`active_reconcile: Option<ActiveReconcile>`** 搭配固定鎖偏序 **`.agent_instance.lock -> reconcile_queue_mutex -> admission_mutex -> .recovery.lock`** 取代單一布林旗標——僅當持有 `my_op_gen == active_reconcile.op_gen` 並完成全部預留／進程組排空后，方許在 `admission_mutex` 內清除 `active_reconcile` 與回覆 `200 clean { agent_epoch }`；重疊 `/v1/reconcile` 依 `reconcile_queue_mutex` 有界串行排隊（逾時回 `409 RECONCILE_IN_PROGRESS`）絕不並發排空、排隊中任何 `/v1/exec` 與 `POST /v1/recover/clear-degraded` 一律拒 **`409`**；`WK-36` 新增兩個合法重疊 `/v1/reconcile`（前序延遲完成）之 `/exec`、`clear-degraded` 與遞增 `agent_epoch` 測試；3) 修復 R20 P2（防漏喚醒完成註冊契約；`ADR-WK-04`/`WK-36`）：於 `ActiveExecEntry` 引入受 `admission_mutex` 保護之狀態型 **`watch::Sender<bool>`（`completed: bool`）**，`/v1/reconcile` **必須於釋放 `admission_mutex` 前訂閱 `done_rx = entry.done_tx.subscribe()`**，醒來後於 `admission_mutex` 內以 `while` 循環重查 `completed && !active_execs.contains_key(&id)`（外加有界 `drain_timeout` 超時轉 `.agent_degraded.json`＋`500`）；`WK-36` 補齊「釋鎖後、等待註冊前已完成退出」確定性防漏喚醒測試 | 不增卡數（38 卡不變：`WK-09`/`36`/`10` 升級） | `ADR-WK-04`、架構圖、`GC-WK-03`、Phase 3 退出條件、審計表、`WK-09`/`36`/`10`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:49:33 UTC | Codex R21 FAIL（0 P0 + 3 P1 + 1 P2） | 1) 修復雙重 `fork` PID 回報與過繼/`setpgid` 競態（`ADR-WK-04`/`WK-09`）：引入顯式過繼＋PGID 握手 `HandshakePending -> WaitingGate`——新增 `rdy_pipe` (`O_CLOEXEC`) 由 `buck2-child` 於 `setpgid(0, 0)` 完成後寫入 `'P'` 並立即 `close(rdy_w)`，且 **`M` 關閉 FD 寫回 `child_pid` 後即 `_exit(0)`，由 `spawner` 同步 `waitpid(M)` 確認 `M` 已退後始回傳 `(child_pid, m_reaped)`**；agent 更須接獲 `rdy_r` `'P'` 及檢證 `/proc/<pid>/stat` (`ppid == agent_pid && pgrp == pid`) 方進 `WaitingGate`；**完成握手前嚴禁將 `kill(-pgid, 0) == ESRCH` 當停妥**（失敗／逾時／取消一律寫 `.agent_degraded.json` 拒 `/cancel` `500` 與 `/reconcile` `500`）；`WK-09` 新增於 PID 回報後同時 `SIGSTOP` `M` 與 child 並觸發取消／對帳之確定性 fail-closed 測試；2) 修復 `/v1/reconcile` 排空期新降級被 `200 clean` 掩蓋風險（`ADR-WK-04`/`WK-36`）：明定完成通知僅代表「已結束」，於同 `admission_mutex` 下維護 **`recent_terminal_outcomes`（`ExecTerminalOutcome::{Clean, Degraded(reason)}`）**，並要求 **`POST /v1/reconcile` 回覆 `200 clean` 前必須重檢**：(i) 匹配的 `op_gen`、(ii) 記憶體 `persistent_degraded.is_none()` 與磁碟 `.agent_degraded.json` 不存在、(iii) 所有排空條目皆為 `Clean`（任一失敗寫 `.agent_degraded.json` 回 `500`）；`WK-36` 新增對帳進行中注入停妥確認超時及 `<cwd>/buck-out/<iso>`、`<state_root>/<iso>` 各自清理失敗測試；3) 修復 `SCM_RIGHTS` 寫端關閉契約防止 EOF 永久掛起（`ADR-WK-04`/`WK-09`）：明列 `agent`、`spawner`、`M`、`child` 四角色針對 `go_r`/`err_w`/`rdy_w`/`out_w`/`err_out_w` 之成功與失敗即時關閉點——agent 於 `sendmsg` 返回後立即關 5 隻副本；`spawner` 於 `fork(M)` 成功或失敗後立即關 5 隻副本並回收 `M`；`M` 關副本後 `_exit(0)`；`child` 僅留 `{0, 1, 2, go_r, err_w, rdy_w}`，寫 `'P'` 關 `rdy_w` 後剩 `{0, 1, 2, go_r, err_w}`，`execve` 後僅 `{0, 1, 2}`；`WK-09` 新增成功 `execve` 時 `err_r` 有界 EOF、退場 stdout/stderr 有界 EOF 及失敗路徑關閉測試；4) 修復 R21 P2（移除條目後可重查完成謂詞與多條目/關閉語義；`ADR-WK-04`/`WK-36`）：將完成與清理結果同時保存於 `admission_mutex` 保護之 `recent_terminal_outcomes: HashMap<ExecId, ExecTerminalOutcome>` 與狀態型 `watch::Sender<Option<ExecTerminalOutcome>>`（條目自 `active_execs` 移除後終態仍留存至對帳消費確認，sender 異常斷開視同 fail-closed `Degraded`，支援多條目並發等待），並保留釋鎖後、訂閱前或註冊前完成退場之確定性測試驗證移除後終態仍可讀 | 不增卡數（38 卡不變：`WK-09`/`36` 升級） | `ADR-WK-04`、`GC-WK-03`、Phase 3 退出條件、審計表、`WK-09`/`36`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:53:20 UTC | Codex R22 FAIL（0 P0 + 1 P1 + 2 P2） | 1) 修復過繼握手測試與協議時序矛盾（`ADR-WK-04`/`WK-09`/`WK-36`/`故障恢復矩陣`）：明確區分 **`M` 寫內部 `pid_pipe`（尚在 `_exit` 前）** 與 **`spawner` 完成 `waitpid(M)` 後向 agent 回報 `child_pid`（使 agent 進入 `HandshakePending`）**——將原矛盾敘述拆成兩個可精確執行的確定性屏障測試：(H1) 於測試側通道攔截 `M` 寫 `pid_pipe` 後、`_exit(0)` 前同時 `SIGSTOP` `M` 與 `child`，對仍在 `ReservedSpawning` 之請求觸發 `/cancel`/`reconcile` 驗證逾時寫 `.agent_degraded.json` 並拒回 `200 clean`；(H2) 待 `M` 退出並被 `spawner` `waitpid(M)` 回收、agent 已入 `HandshakePending { child_pid }` 但 `child` 尚未設 PGID／送 `'P'` 時僅 `SIGSTOP` `child`，驗證禁止將 `kill(-pgid, 0) == ESRCH` 當停妥且必降級保留現場；2) 修復終態表無界增長（`ADR-WK-04`/`WK-36`/`測試矩陣`）：明定 `ActiveExecEntry` 內置 `tracked_by_reconcile: bool`（對帳開始時僅為在途條目標為 `true`）；一般正常建置結束且 `tracked_by_reconcile == false` 時直接自 `active_execs` 移除並廣播 `done_tx.send(Some(outcome))`、**完全不寫入 `reconcile_outcomes`**；唯對 `tracked_by_reconcile == true` 之條目寫入 `reconcile_outcomes`，並於該輪對帳收尾（無論 `200 clean`、`500 DEGRADED_PRESERVED` 或逾時）全數移除消費，使閒置期 `reconcile_outcomes.len() == 0` 嚴格有界，並於 `WK-36` 新增大量正常建置（無對帳）＋並發對帳有界性壓力測試；3) 修復終態表型別與寫／讀操作一致性（`ADR-WK-04`/`WK-36`）：嚴格定義 `enum ExecTerminalOutcome { Clean, Degraded(String) }`（移除不存在之 `Pending`），活躍態只存在 `active_execs: HashMap<ExecId, ActiveExecEntry>`，終態表為 `reconcile_outcomes: HashMap<ExecId, ExecTerminalOutcome>`，插入一律直接存入 `ExecTerminalOutcome`（`reconcile_outcomes.insert(id, outcome)`），查詢一律透過 `reconcile_outcomes.get(&id)` 取得 `Option<&ExecTerminalOutcome>`（`None` 表示尚未結算，`Some(outcome)` 為確定終態），全文語法與型別 100% 一致 | 不增卡數（38 卡不變：`WK-09`/`36` 升級） | `ADR-WK-04`、架構圖、`GC-WK-03`、Phase 3 退出條件、審計表、`WK-09`/`36`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 13:57:22 UTC | Codex R23 FAIL（0 P0 + 1 P1 + 1 P2） | 1) 修復 H2 握手屏障缺少阻止 child 提前設 PGID／送 `'P'` 之確定性同步機制（`ADR-WK-04`/`WK-09`/`WK-36`/`測試矩陣`）：新增測試專用 child 屏障 `test_pre_setpgid_gate`（依相同四角色 FD 關閉契約管理），`child` 於呼叫 `setpgid(0, 0)` 與寫 `'P'` 至 `rdy_w` 前先寫 `'B'` 通知測試程式並阻塞；測試程式收 `'B'` 並斷言此時 `child` 尚未設 `pgrp == child_pid` 且尚未送 `'P'` 後，方允許 `M` 退出並等待 agent 進入 **`HandshakePending { child_pid }`**，隨即對 `child` 發送並確認 **`SIGSTOP` 生效（`/proc/<pid>/stat` 呈 `'T'`）**，最後觸發 `/cancel` 或 `/v1/reconcile` 驗證禁判 `ESRCH` 與必降級；同時明確 `(H1)` 須驗證 `M` 與 `child` 雙雙進入 `'T'` 停止態後方發請求；2) 修復對帳逾時後遲到結算仍寫入已回收 `reconcile_outcomes`（`ADR-WK-04`/`WK-36`/`故障恢復矩陣`）：將原布林追蹤改為代次擁有權 **`tracked_by_reconcile_gen: Option<u64>`**（初始 `None`，對帳設為 `Some(my_op_gen)`）；對帳無論成功、失敗或逾時收尾，於匹配 `op_gen` 下之同一 `admission_mutex` 臨界區將**仍活躍條目 `tracked_by_reconcile_gen == Some(my_op_gen)` 全數撤銷回 `None`** 並消費清空本批 `reconcile_outcomes`；結算路徑僅當 **`owner_gen.is_some() && active_reconcile.as_ref().map(|r| r.op_gen) == owner_gen`** 時始寫入 `reconcile_outcomes`（逾時後遲到結算因已撤銷且無匹配活躍對帳而零寫入）；`WK-36` 新增確定性測試：令對帳先逾時收尾後放行原活躍條目遲到結算，驗證 `active_execs` 與 `reconcile_outcomes` 嚴格歸零且後續新對帳（`op_gen+1`）完全不受舊代殘留干擾 | 不增卡數（38 卡不變：`WK-09`/`36` 升級） | `ADR-WK-04`、`GC-WK-03`、Phase 3 退出條件、審計表、`WK-09`/`36`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 14:00:20 UTC | Codex R24 FAIL（0 P0 + 1 P1 + 0 P2） | 修復 H1/H2 中 `M` 缺乏專用通知／放行同步屏障（`ADR-WK-04`/`WK-09`/`WK-36`/`測試矩陣`）：新增僅限測試建置啟用之 `M` 專用屏障 **`test_m_pre_exit_gate` `(mn_w, mr_r)`**，並完整訂明跨四角色 FD 所有權、設定點與失敗關閉規則——`agent` 經 `SCM_RIGHTS` 傳後立即關閉副本（成敗皆同）；`spawner` `fork(M)` 後（成敗皆同）立即關閉副本；**`child` `fork` 返回 `0` 後即刻關閉繼承之 `(mn_w, mr_r)`**（決不持有）；`M` 先 `fork(child)`、關 5 隻請求 FD 並寫 `child_pid` 至 `pid_pipe` 後，始向 `mn_w` 寫出 `(m_pid, child_pid)` 並關 `mn_w`，隨後阻塞讀 `mr_r` 等待測試放行或 EOF（於失敗／EOF 時亦即關 `mr_r` 並 `_exit(0)`）。藉此建立嚴格無競態時序：**`(H1)`** `M` 阻塞於 `mr_r`、寫完 `pid_pipe` 未 `_exit(0)`→測試雙停 `M`+`child` 並驗 `'T'`（`ReservedSpawning`）後觸發請求；**`(H2)`** 雙啟用 `test_m_pre_exit_gate`＋`test_pre_setpgid_gate`→收 `child` `'B'`（斷言未設 `pgrp`、未寫 `'P'`）→寫 `'R'` 至 `mr_w` 放行 `M` 退出並待 agent 入 `HandshakePending`→`SIGSTOP` 並確認 `child` 呈 `'T'` 後觸發請求 | 不增卡數（38 卡不變：`WK-09`/`36` 升級） | `ADR-WK-04`、`GC-WK-03`、Phase 3 退出條件、審計表、`WK-09`/`36`、測試矩陣、故障恢復矩陣、`plan-status.md` |
| 2026-11-20 14:03:18 UTC | Codex R25 FAIL（0 P0 + 1 P1 + 0 P2） | 修復 `WK-09` 驗收與其範圍排除 `/cancel`/`/v1/reconcile` 之衝突（`ADR-WK-04`、Phase 3 退出條件、審計表、`WK-09`、`WK-36`、`測試矩陣`）：明確切分卡級測試職責——`WK-09` 限定交付 `PreLockSpawner`、四角色 FD 關閉、`test_m_pre_exit_gate`/`test_pre_setpgid_gate` 雙屏障、握手階段轉移及**核心握手逾時／內部取消降級單元測試（完全不呼叫尚未實作之 `/cancel` 或 `/v1/reconcile`）**；將 `(H1)` 與 `(H2)` 各自經 **`/cancel`** 及 **`/v1/reconcile`** 兩端點之完整請求、禁早判 `ESRCH`、拒絕 `200 clean` 與持久化 `.agent_degraded.json` 測試明確劃歸 `WK-36`，並確認 `R24` `M` 同步屏障與 `R23` 逾時撤銷閉環維持不變 | 不增卡數（38 卡不變：`WK-09`/`36` 職責切分與引用同步） | `ADR-WK-04`、Phase 3 退出條件、審計表、`WK-09`/`36`、測試矩陣、`plan-status.md` |
| 2026-11-20 14:06:54 UTC | Codex R26 FAIL（0 P0 + 1 P1 + 1 P2） | 1) 修復 `ADR-WK-04`（及同步 `GC-WK-02`）Buck2 啟動機制描述衝突：移除殘留之 `Command::new(&buck2_bin)` 表述，明確改為預先構造並校驗 `execve` `argv`／環境變數陣列，經 `PreLockSpawner` 雙重 `fork`（`M -> child`）、`setpgid(0, 0)`＋`'P'` 握手及 `go_pipe` 放行後由 `child` 直接 `chdir`＋`execve`，保留零 shell 拼接與參數校驗，並**嚴禁以 `Command::spawn` 搭配阻塞 `pre_exec` 實現該屏障**；2) 修復 `測試矩陣` 缺口：於「執行引擎」行命令欄補齊 `cargo test -p orion-worker --lib executor::buck2_agent`（明確標註 `WK-09 >= 16`、`WK-36 >= 29` 卡級門檻），確認 R25 `WK-09`/`WK-36` 職責切分與既有閉環維持不變 | 不增卡數（38 卡不變：`ADR-WK-04`、`GC-WK-02`、測試矩陣修正） | `ADR-WK-04`、`GC-WK-02`、測試矩陣、`plan-status.md` |
| 2026-11-20 14:09:33 UTC | Codex R27 PASS（0 P0 + 0 P1 + 1 P2） | 雖已獲 `VERDICT: PASS`，仍依 R27 唯一 P2 建議補強 `SCM_RIGHTS` 接收端 `FD_CLOEXEC` 契約（`ADR-WK-04`、`WK-09`）：明定 `spawner` 必須以 `recvmsg(..., MSG_CMSG_CLOEXEC)` 接收並防禦性以 `fcntl(fd, F_SETFD, FD_CLOEXEC)` 確保所有傳入 FD 與 `pid_pipe` 具備 `FD_CLOEXEC`，`child` `execve` 前顯式設定並驗證 `go_r`/`err_w`/`rdy_w` 帶 `FD_CLOEXEC`，並將 `FD_CLOEXEC` 接收端驗證明確納入 `WK-09` AC 與既有有界 EOF 單元測試，預備 R28 零遺留複審確認 | 不增卡數（38 卡不變：`ADR-WK-04`、`WK-09` R27 P2 補強） | `ADR-WK-04`、`WK-09`、`plan-status.md` |
| 2026-11-21 02:03:26 UTC | 跨計劃引用同步（`plan-20261119-mega-integration.md` R2 拆卡對齊） | 將 `DEP-WK-01` 引用由原 `INT-05`～`INT-08` 精確同步為拆卡後之 6 卡集合（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`），並於可用判據增列 `plan-status.md` 6 卡完成狀態與 `orion-contracts` `wire_fixtures`/`schema_snapshot` 線格式驗證；38 張 `WK-*` 任務卡與 R28 `PASS` 技術內容不變 | 不增卡數（38 卡不變，僅同步跨計劃引用） | `DEP-WK-01`、`WK-04` 證據、風險登記、`plan-status.md` |

## 已決議設計決策

偏離本節必須先改計劃。

### ADR-WK-01: 獨立 `crates/orion-worker` 與多角色二進位（`run`、`buck2-agent`、`orion-mst2-fixture`）

- **Status:** Accepted
- **Context:** `orion-worker` 與 `buck2` 皆為一次性部署的常駐容器，且不動態創建容器也不掛載 `/var/run/docker.sock`；同時離線 Smoke 需要真實可運行的 canonical MST/2 fixture 服務。
- **Decision:**
  - 在 `orion2` workspace 新增 `crates/orion-worker`（直接依賴 `orion-contracts`，**不依賴 `orion-db` 或 `orion-logs`**，`GC-WK-01`），產出主二進位 `orion-worker` 與測試輔助二進位 `orion-mst2-fixture`：
    1. `orion-worker run`（運行於 **`orion-worker` 容器**）：零對外業務監聽埠，啟動取得未共享私有目錄持久鎖 `<work_root>/auth/.worker_instance.lock`（`flock(LOCK_EX | LOCK_NB)` 持有至進程結束，與離線維護 CLI 互斥），主動外連 `orion-server` WS（`/v1/workers`）、1:1 獨佔之 `scorpiofs` 容器 HTTP（`/v3/workspaces`）與常駐 `buck2` 容器內網代理（`http://buck2:2730`），以 `rslave` 掛載共享 `scorpiofs` 儲存根目錄（供啟動核對磁碟殘留），並與 `buck2` 容器在相同路徑 `/var/lib/orion-worker/attempts` 共掛共享 attempt 卷 `orion-worker-attempts`（供可選 `libra` 後端交付檢出；私有認證暫存置於未共享之 `/var/lib/orion-worker/auth`）。
    2. `orion-worker buck2-agent`（運行於常駐 **`buck2` 容器**）：僅於 Compose 內網監聽 `0.0.0.0:2730`、啟動取得 `<state_root>/.agent_instance.lock`（`flock(LOCK_EX | LOCK_NB)` 持有至關閉，阻止雙重 daemon 或離線 CLI 競爭同一 `--state-root /var/lib/orion-buck2-state`），並同時掛載 `scorpiofs` 共享目錄（`rslave`）與共享 attempt 卷 `/var/lib/orion-worker/attempts`（rw，與 `orion-worker` 同路徑），提供 `GET /health`、`POST /v1/exec`（NDJSON 串流＋`(session_id, agent_epoch)` 世代柵欄）、`POST /v1/exec/{exec_id}/cancel`、對帳端點 `POST /v1/reconcile { worker_boot_seq, session_id, reconcile_seq }`、`POST /v1/recover/clear-degraded`（於同一 `admission_mutex` 內驗證清污並同步重置記憶體降級狀態），以及可直連常駐 agent（`--agent-url`）或離線加實例鎖運行之 `clear-degraded --verify-clean`。啟動**僅於初始化階段**讀取 `.agent_degraded.json` 並將上輪異常崩潰遺留之 `.inflight_execs/*`（含 `spawning` 與 `running`）轉換寫入 `.agent_degraded.json`，有異常即跨重啟維持 `AgentDegraded`；僅於潔淨狀態清空非控制檔之 `<state_root>/*` 孤兒目錄。
    3. `orion-mst2-fixture`（運行於 `compose.worker.yaml` 的 **`mst2-fixture` 容器**，基於 `mst2-codec`）：讀取最小 Starlark Buck2 fixture 目錄並提供 canonical MST/2 端點供 `scorpiofs` 離線掛載與測試未知 `view_id` `404 VIEW_NOT_FOUND`。
  - 保留 `crates/orion-test-support` 的 `staging-worker` 與 `fake_worker` 不動。
- **Alternatives considered:** 掛載 `/var/run/docker.sock` 動態建容器，或將 `orion-worker` 與 `buck2` 混在同一容器（均違反用戶四容器靜態部署決議）。
- **Consequences:** 全部服務職責完全分離，一次 `docker compose up` 即全部就緒。
- **Revisit when:** 後續引入每任務一次性容器或 KVM VM（`PT-08`）時。

### ADR-WK-02: Runner 短效憑證管理與 WS 到期重連

- **Status:** Accepted
- **Context:** `orion-server` 僅在 WS 升級時驗證 `SERVER_RUNNER_JWT_POLICY`（`aud=orion.v1.server`、`scope=runner.connect`、`max_ttl_secs=900`，`ws.rs:284-285`）。
- **Decision:**
  - 支援兩種互斥模式：
    1. **憑證檔輪換模式（`ORION_WORKER_JWT_FILE`）**：每次連線重開檔案讀取最新短效 JWT（支援原子 `rename()`）。
    2. **測試本機簽發模式（`ORION_WORKER_LOCAL_SIGNING=1` ＋ `ORION_WORKER_JWT_HMAC_SECRET_FILE`）**：直接簽發符合 `SERVER_RUNNER_JWT_POLICY` 的短效 HS256 JWT（搭配 `ORION_JWT_ISSUER`/`ORION_JWT_AUDIENCE`/`ORION_JWT_CURRENT_KEY_ID`）。
  - 解析 JWT `exp`/`nbf`/`sub`/`environment_id`，抵達 `renewal_deadline = exp - renewal_margin`（預設 60s）時先柵欄業務幀並立即關閉舊 WS，清理活躍任務後以新 token 重連。
  - `Debug`/`Error` 輸出對憑證內容與路徑脫敏，零 token 或 secret 明文洩露。
- **Alternatives considered:** 引入 mTLS 或外部 KMS（移入 `DEFER-WK-03`）。
- **Consequences:** 測試環境開箱即用，同時保留與標準 JWT 檔輪換的介面相容。
- **Revisit when:** 進入生產安全加固或啟用 mTLS（`DEFER-WK-03`）時。

### ADR-WK-03: 早期宿主機雙帳號／`pivot_root`／cgroup v2 沙箱設計（已取代）

- **Status:** Superseded by `ADR-WK-06` and deferred to `DEFER-WK-02`, `DEFER-WK-06`, `DEFER-WK-08`
- **Context:** 早期 R1～R6 曾規劃宿主機層面防逃逸加固；2026-11-20 09:05 UTC 用戶明定本期以容器化測試與部署簡潔性為最高優先。
- **Decision:** 保留 ID 追溯歷史修訂記錄，全部宿主機防逃逸加固項目統一移入「非目標與延後項」（`DEFER-WK-02`、`DEFER-WK-06`、`DEFER-WK-08`）。

### ADR-WK-04: 可插拔 `BuildExecutor`、合法單層 `--isolation-dir`、雙重 Target 校驗與有界輸出分片

- **Status:** Accepted
- **Context:** `orion-worker` 需在 CI 無 `buck2` 環境支援 `FakeBuck2Executor`，在四容器 Compose 環境透過內網呼叫常駐 `buck2` 容器執行真實建置；實測 `buck2 2026-10-31` 要求 `--isolation-dir` 必須為單層目錄名（不可含 `/`），建置產物寫於 `<cwd>/buck-out/<name>`，daemon 狀態寫於 `$HOME/.buck/buckd/...`。
- **Decision:**
  - 定義 `BuildExecutor` async trait，由 `ORION_WORKER_EXECUTOR=buck2|fake` 顯式選擇（預設 `buck2`）。
  - `buck2` 模式由 `RemoteBuck2Executor` 透過內網 HTTP+NDJSON 呼叫常駐 `buck2` 容器（`http://buck2:2730/v1/exec`）；`buck2-agent` 側執行雙重 target 校驗（`orion_contracts::ids::validate_target` ＋ 拒絕控制字元／前後空白／`-` 開頭旗標注入）與單層合法目錄名 `attempt_iso` 校驗（`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`），預先構造並校驗供 `execve` 使用之 `argv` 參數陣列與專屬環境變數陣列（含 `HOME=<state_root>/<attempt_iso>`、`ORION_EXEC_ID=<exec_id>` 等且零 shell／NUL 拼接，`GC-WK-02`），經下方 `PreLockSpawner` 雙重 `fork`（`M -> child`）、`setpgid(0, 0)`＋`'P'` 兩階段握手及 `go_pipe` 放行後由 `child` 直接 `chdir`＋`execve` 啟動 `buck2 --isolation-dir <attempt_iso> build --no-buckd --console=simple -- <targets>`（**嚴禁以 `Command::spawn` 搭配阻塞 `pre_exec` 實現該屏障**）。
  - **每任務即建即毀雙端無重疊清理職責與重啟／斷流確認協議（長時間運行零累積、防 `EBUSY` 與跨容器競態）**：
    1. **`buck2-agent` 鎖前孵化（`PreLockSpawner`）零鎖繼承、四角色 FD 生命週期、收養與 PGID 確認握手及原子 `ExecLifecycle`**：
       - **鎖前孵化零繼承架構**：`buck2-agent` 啟動**嚴格早於開啟 `<state_root>/.agent_instance.lock`** 先建立匿名 `socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC)` 並孵化輕量 `PreLockSpawner` 子進程（`spawner` 立即 `close_range` 清除多餘 FD 僅留 `{0, 1, 2, sock_c}` 並寫回 `'R'` 就緒訊號）；`buck2-agent` 收到 `'R'` 後**方開啟並鎖定 `<state_root>/.agent_instance.lock`（`flock(LOCK_EX | LOCK_NB)`, `O_CLOEXEC`）**，啟用 `prctl(PR_SET_CHILD_SUBREAPER, 1)` 且僅於開機轉換 `.agent_degraded.json`／遺留 `.inflight_execs/*`（故即使 `fork` 後立即 `SIGSTOP` 子進程並 `SIGKILL` 父 agent，重啟新 agent／離線 CLI 亦必立即可取得實例鎖）。
       - **四角色 FD 所有權與即時關閉契約（涵蓋成功／`fork` 與傳送失敗路徑）**：agent 每次建立均配置 `O_CLOEXEC` 管道 `go_pipe(go_r, go_w)`、`err_pipe(err_r, err_w)`、`rdy_pipe(rdy_r, rdy_w)`、`stdout(out_r, out_w)`、`stderr(eo_r, eo_w)`。
         1) **`agent`**：以 `SCM_RIGHTS` 將 5 隻傳遞端 `(go_r, err_w, rdy_w, out_w, eo_w)` 送交 `spawner`，無論 `sendmsg` 成功或失敗**立即關閉本地該 5 隻 FD 副本**，僅獨自保有 `(go_w, err_r, rdy_r, out_r, eo_r)`。
         2) **`spawner`**：以 **`recvmsg(..., MSG_CMSG_CLOEXEC)`** 收妥請求並防禦性透過 `fcntl(fd, F_SETFD, FD_CLOEXEC)` 確保全部接收之請求 FD 帶 `FD_CLOEXEC`，建立內部 `pid_pipe`（`O_CLOEXEC`）後 `fork(M)`；**無論 `fork(M)` 成功或失敗立即關閉 `spawner` 持有之該 5 隻請求 FD 副本與 `pid_pipe` 寫端**，並必跑 `waitpid(M, 0)` 確認中間進程 `M` 已完全退出（失敗亦須關清全部副本方回錯），因此常駐 `spawner` **絕不持有任何建置寫端**（不會造成 `err_r`／輸出流 EOF 永久掛起）。
         3) **`M`（中間進程）**：關閉 `pid_pipe` 讀端後 `fork(child)`，無論 `fork` 成敗**立即關閉 `M` 持有之 `(go_r, err_w, rdy_w, out_w, eo_w)` 及 `child` 專用測試屏障副本（若有）**，寫回 `child_pid` 至 `pid_pipe`（若啟用測試專用 **`test_m_pre_exit_gate = (mn_w, mr_r)`**——同樣由 `agent` `sendmsg` 成敗後即關、`spawner` `fork(M)` 成敗後即關、且 **`child` 於 `fork` 返回即刻關閉（成敗均關清）**——則 `M` 於寫完 `pid_pipe` 後、`_exit(0)` 前先向 `mn_w` 寫出 `(m_pid, child_pid)` 並關 `mn_w`，再阻塞 `read(mr_r, 1)` 等待測試寫 `'R'` 放行或遇 EOF／讀錯即關 `mr_r`），隨後立即 `_exit(0)`（由 `spawner` `waitpid(M)` 回收確認已徹底退出、由 `PR_SET_CHILD_SUBREAPER` agent 過繼收養）。
         4) **`child`**：關閉 `sock_c`/`pid_pipe` 與（若有之）`test_m_pre_exit_gate` 副本，將 `/dev/null`、`out_w`、`eo_w` `dup2` 至 `0/1/2` 並關閉原 FD，`execve` 前顯式設定並驗證 `FD_CLOEXEC`（不依賴 `SCM_RIGHTS` 傳送端繼承）且僅保留白名單 `{0, 1, 2, go_r(CLOEXEC), err_w(CLOEXEC), rdy_w(CLOEXEC)}`（測試建置另允許同規即時關閉並設 `FD_CLOEXEC` 之可選 `test_pre_setpgid_gate`）；**若啟用測試專用 `test_pre_setpgid_gate`，`child` 於 `setpgid(0, 0)` 與寫 `'P'` 前先寫 `'B'` 通報測試程式並阻塞等放行（遇 EOF 則關閉門 FD 立即退出）**；正常執行先行 `setpgid(0, 0)` 並向 `rdy_w` 寫入 **`'P'`** 後立即 `close(rdy_w)`，隨後阻塞 `read(go_r, 1)`（EOF 或非 `'G'` 立即 `_exit(125)`），收 `'G'` 方 `chdir`＋`execve`（失敗寫 4 位元組 `errno` 至 `err_w` `_exit(127)`；成功則 `FD_CLOEXEC` 關閉唯一殘存 `err_w` 與 `go_r`，`buck2` 僅餘 `{0, 1, 2}`）。
       - **過繼＋PGID 兩段顯式握手契約與禁止過早 `ESRCH`**：`ExecLifecycle` 包含 **`ReservedSpawning -> HandshakePending { child_pid } -> WaitingGate { pgid } -> Running { pgid }`**，明確區分 **(階段 1) `M` 寫入內部 `pid_pipe`** 與 **(階段 2) `spawner` 完成 `waitpid(M, 0)` 後經 `sock_c` 回報 `child_pid` 予 agent**。**在兩階段完成並證實過繼與 PGID 前，嚴禁將 `kill(-pgid, 0) == ESRCH` 當停妥！** 唯有 `spawner` 確認 `M` 已完全退出並回報 `child_pid`，agent 方轉入 `HandshakePending { child_pid }`，再於有界 `handshake_timeout` 內完成：(i) 自 `rdy_r` 讀得 **`'P'`**（證明 `child` 已設 `setpgid(0, 0)`），及 (ii) 透過 `/proc/<pid>/stat`（`ppid == agent_pid && pgrp == pid`）與 `waitpid(pid, WNOHANG)` 確認收養完成，始轉 `WaitingGate { pgid }`。兩項確定性屏障之**核心機制與測試職責切分**如下：`WK-09` 實作 `test_m_pre_exit_gate`／`test_pre_setpgid_gate`、握手階段轉移及不涉外部控制端點之內部握手逾時降級單元測試；`WK-36` 則於實作 `/cancel` 與 `/v1/reconcile` 後執行完整端點級 `(H1)`/`(H2)` 請求驗證——**`(H1)`** 啟用 `test_m_pre_exit_gate`（＋可選 `test_pre_setpgid_gate`）：`M` 寫完 `pid_pipe` 後向 `mn_w` 通知並阻塞讀 `mr_r`，測試收到 `(m_pid, child_pid)`（此時 agent 尚處 `ReservedSpawning`）對 `M` 與 `child` 雙雙施加 `SIGSTOP` 並確認 `/proc` 皆呈 **`'T'` 停止態**後再分別觸發 `/cancel` 與 `/v1/reconcile`；**`(H2)`** 雙啟用 `test_m_pre_exit_gate` ＋ `test_pre_setpgid_gate`：測試同時確認 `M` 阻塞於 `test_m_pre_exit_gate` 且收到 `child` 的 `'B'`（斷言 `child` 尚未設 `pgrp == child_pid`、尚未寫 `'P'`）→ 寫 `'R'` 至 `mr_w` 放行 `M` 退出、待 `spawner` `waitpid(M)` 結束並確認 agent 已進入 **`HandshakePending { child_pid }`** → 對阻塞中之 `child` 發送並確認 `SIGSTOP` 生效（呈 `'T'` 停止態）後方分別觸發 `/cancel` 與 `/v1/reconcile`。兩端點皆須逾時降級、寫 `.agent_degraded.json`、保留現場且拒回 `200 clean`。
       - **代次擁有權 `tracked_by_reconcile_gen`、有界純型別 `reconcile_outcomes` 與三段鎖時序**：`enum ExecTerminalOutcome { Clean, Degraded(String) }` 僅含兩態（無 `Pending` 變體）；活躍與未結算執行**唯獨存在於** `active_execs: HashMap<ExecId, ActiveExecEntry>`（含 **`tracked_by_reconcile_gen: Option<u64>`** 與 `done_tx: Arc<watch::Sender<Option<ExecTerminalOutcome>>>`，`init = None` ＋ `RAII Drop` 守衛）；終態表 **`reconcile_outcomes: HashMap<ExecId, ExecTerminalOutcome>`** **僅儲存對帳有效持有代次之已結算終態（絕不無界增長，亦不受逾時後遲到結算污染！）**。(i) **Lock #1**：同 `admission_mutex` 驗 `persistent_degraded.is_none()`、`active_reconcile.is_none()`（`409`）與 `(session_id, agent_epoch)`（`409`）後僅插入 `active_execs`（`tracked_by_reconcile_gen = None`）；(ii) 握手入 `WaitingGate` → 落盤 `running` → Lock #3 覆核寫 `'G'` 轉 `Running`；(iii) 結算（含正常／失敗／取消／`Drop` 守衛）於 `admission_mutex` 內從 `active_execs` 移除該條目並取得 `owner_gen = entry.tracked_by_reconcile_gen`，決定 `outcome: ExecTerminalOutcome`（失敗即寫 `.agent_degraded.json`＋設記憶體 `persistent_degraded`），**僅當 `owner_gen.is_some() && active_reconcile.as_ref().map(|r| r.op_gen) == owner_gen` 時始執行 `reconcile_outcomes.insert(exec_id, outcome.clone())`**（無對帳建置及已逾時撤銷之遲到結算均不寫入 `reconcile_outcomes`！），再廣播 `done_tx.send(Some(outcome))`；查詢以 `reconcile_outcomes.get(&exec_id)`（`Option<&ExecTerminalOutcome>`）判定。
    2. **不替換鎖檔單調 `worker_boot_seq`、並發 `/v1/reconcile`（回 `200` 前重檢排空期新降級）、多條目終態驗證與全域鎖偏序**：`orion-worker` 透過 `.boot_epoch.lock` 分配單調 `worker_boot_seq`。`buck2-agent` 全域嚴守 **`.agent_instance.lock -> reconcile_queue_mutex -> admission_mutex -> .recovery.lock`**，並以具唯一 `op_gen: u64` 之 **`active_reconcile: Option<ActiveReconcile>`** 取代布林值：
       - **串行對帳、標記追蹤代次與鎖內訂閱**：進入 `POST /v1/reconcile` 先取得有界 `reconcile_queue_mutex`（逾時回 `409`），於 `admission_mutex` 完成 (a) 單調所有權 `409`、(b) `.agent_degraded.json` / `persistent_degraded` 後，(c) 持久化 `.reconcile_owner.json`（`agent_epoch += 1`）、分配 `my_op_gen` 置 `active_reconcile`，對 `active_execs` 全體條目（含 `ReservedSpawning`/`HandshakePending`/`WaitingGate`/`Running`）設 **`aborted = true` 與 `tracked_by_reconcile_gen = Some(my_op_gen)`**（並關可見 `go_w`），**於釋放 `admission_mutex` 前收集 `(exec_id, done_tx.subscribe())` 訂閱列表！**
       - **安全重查循環、逾時撤銷追蹤、全數消費回收與回 `200` 前重檢**：放鎖後於有界 `drain_timeout` 內等候全數 `rx.wait_for(|o| o.is_some())`（`RecvError` 或逾時一律 fail-closed 持久化 `.agent_degraded.json`）；每輪醒來重取 `admission_mutex` 以 **`while` 循環重查每個 `exec_id` 皆滿足 `!active_execs.contains_key(&id)` 且 `reconcile_outcomes.get(&id)` 回 `Some(outcome)`**。完成通知**僅代表已結束**——**回覆 `200 clean` 前必須在同一 `admission_mutex` 內強制重檢**：**(i) `active_reconcile.op_gen == Some(my_op_gen)`**、**(ii) 記憶體 `persistent_degraded.is_none()` 與磁碟 `.agent_degraded.json` 皆無**、**(iii) 本輪所有條目經 `reconcile_outcomes.get(&id)` 皆為 `Some(ExecTerminalOutcome::Clean)`**。**無論最終回 `200 clean`、回 `500 DEGRADED_PRESERVED` 或逾時收尾，只要持有匹配 `op_gen`，必須於同一 `admission_mutex` 臨界區內（1）將任何仍留存於 `active_execs` 且 `tracked_by_reconcile_gen == Some(my_op_gen)` 之條目撤銷回 `None`（阻止逾時後遲到結算寫入！）、（2）從 `reconcile_outcomes` 全數移除該批次條目、（3）清除 `active_reconcile = None`**——保證終態表嚴格歸零且絕不干擾後續新代次對帳！
    3. **跨進程實例互斥、記憶體狀態刷新、`spawning` 四要素恢復與有序清污（`--verify-clean`）**：凡發生 `UnconfirmedStop`／`CleanupFailedDegraded`，協調器與雙工作區供應器寫入私有 `.worker_dirty_workspaces.json` 並跨雙方重啟保留現場。人工清場後必須依**強制跨進程順序與規則**：
       - **(1) Agent 側清污與 `spawning`/`running` 分支驗證**：
         * **在線模式（常駐 agent 存活時必用 `--agent-url`，CLI 呼叫 `POST /v1/recover/clear-degraded`）**：常駐 agent 按固定鎖序 **`admission_mutex -> .recovery.lock`** 執行——若 **`active_reconcile.is_some() || !active_execs.is_empty()`（涵蓋對帳中及 `ReservedSpawning`、`WaitingGate` 與 `Running` 任何預留或執行！）**一律拒 **`409 AGENT_BUSY_ACTIVE_EXECS`**；否則呼叫 `verify_clean_and_clear_degraded_locked`，全數通過並移除 `.agent_degraded.json`/`.inflight_execs/*`（`fsync`）後，**於同一 `admission_mutex` 臨界區內將記憶體 `persistent_degraded` 同步重置為 `None`（歸零降級態）**，令後續 `GET /health` 立即回 `200` 且 `POST /v1/reconcile` 回 `200 clean`（無需重啟容器）。
         * **離線模式（`clear-degraded --verify-clean` 省略 `--agent-url`）**：先以 `flock(LOCK_EX | LOCK_NB)` 搶佔 `<state_root>/.agent_instance.lock`，**若遇 `EWOULDBLOCK`（常駐 agent 仍在線）一律 fail-closed 非零拒單並指示改用 `--agent-url`**；僅當確定離線取得 `.agent_instance.lock`（確保前代 `go_pipe` 寫端必已關閉 EOF）＋`.recovery.lock` 後，始執行 `verify_clean_and_clear_degraded_locked` 清除磁碟標記。
         * **`running` vs `spawning` 與 fail-closed 證據規則**：對 `.agent_degraded.json`/`.inflight_execs/*` 遇任何損壞 JSON、缺 `exec_id`/`cwd`/`attempt_iso`/`state`，或 `state == "running"` 缺 `pgid`/`leader_start_ticks` 者**一律 fail-closed 拒清**。針對 `running` 記錄須驗證 `kill(-pgid, 0) == ESRCH`＋`/proc` 零存活進程＋雙目錄皆空。針對**合法無 `pgid` 之 `state == "spawning"` 崩潰記錄**，唯同時滿足四條件方許恢復：(i) 結構合法且確為 `state == "spawning"`；(ii) 處於在線 `admission_mutex`（且 `exec_id ∉ active_execs`）或離線獨佔 `.agent_instance.lock`（保證無活躍父進程或未關閉 `go_pipe` 可寫 `'G'`）；(iii) 同 UID `/proc` 全量掃描成功（非 `ESRCH` 讀取失敗一律 fail-closed）且證實零存活進程攜帶 `ORION_EXEC_ID=<exec_id>`、`HOME=<state_root>/<attempt_iso>` 或 `--isolation-dir <attempt_iso>`；(iv) `<state_root>/<attempt_iso>` 與（`cwd` 存在時之）`<cwd>/buck-out/<attempt_iso>`（遇 `EIO`/`ENOTCONN` 亦拒清）皆已淨空。
       - **(2) Worker 側有序清污（`clear-dirty-state --verify-clean --buck2-agent-url <url>`）**：`orion-worker run` 啟動即終身持有 `<work_root>/auth/.worker_instance.lock`（`flock(LOCK_EX | LOCK_NB)`）；`clear-dirty-state` 必須先以 `LOCK_EX | LOCK_NB` 取得 `.worker_instance.lock`（**若 `orion-worker run` 在線持有則 `EWOULDBLOCK` 拒單**）＋`.worker_recovery.lock`，於 `.boot_epoch.lock` 取得遞增 `worker_boot_seq` 呼叫 agent **`POST /v1/reconcile` 取得 `200 clean`**，並驗證 `.worker_dirty_workspaces.json` 完整無損、`/attempts/<id>` 與 `scorpiofs` 目標皆已清空，方准刪除 `.worker_dirty_workspaces.json` 並隨後啟動或重連 `orion-worker run`。
  - `OutputChunker` 並發讀取 stdout/stderr（單 chunk `<= 8 KiB`、刷新 `<= 250ms`、單 attempt 上限 `64 MiB`，超限送截斷提示並持續排空防死鎖）。
  - 取消或逾時時，`RemoteBuck2Executor` 呼叫 `POST /v1/exec/{exec_id}/cancel` 令 `buck2-agent` 對 `-pgid` 送出 `SIGTERM`（3s 後 `SIGKILL`）、確認全進程組 `kill(-pgid, 0) == ESRCH` 並刪除雙目錄確認成功後再回 `200`，方由 `orion-worker` 清理工作區。
- **Alternatives considered:** 直接傳絕對路徑給 `--isolation-dir`（已被實測 `buck2 2026-10-31` 拒絕）；直接由 `orion-worker` 透過 `docker exec` 呼叫（違反零 `docker.sock` 原則）。
- **Consequences:** 100% 符合真實 `buck2 2026-10-31` 行為且長期運行無磁碟累積、無 FUSE `EBUSY` 殘留。
- **Revisit when:** 支援額外 Buck2 BXL/Test 子命令或 `PT-08` VM 執行器時。

### ADR-WK-05: 早期以 Libra 作為預設拉碼後端（已調整為顯式可選後端）

- **Status:** Superseded as default by `ADR-WK-06`（保留為顯式可選後端 `ORION_WORKER_WORKSPACE_BACKEND=libra`，由 `WK-07` 交付）
- **Context:** 2026-11-20 05:27 UTC 將版本控制由 Git 統一改為 Libra；後續引入 `scorpiofs v0.4.1` CoW FUSE 作為預設每任務源碼隔離層。
- **Decision:** `scorpiofs` 為預設工作區後端；`ORION_WORKER_WORKSPACE_BACKEND=libra` 保留為顯式可選後端（`WK-07`），用於尚未發布 MST/2 視圖的獨立倉庫或 CL commit 測試。為使常駐 `buck2` 容器能直接存取 `libra` 檢出之工作區，兩份 Compose 檔（`WK-32`、`WK-31`）均在 `orion-worker` 與 `buck2` 容器相同路徑 `/var/lib/orion-worker/attempts` 掛載共享卷 `orion-worker-attempts`（`orion-worker` 透過 BuildKit `additional_contexts.libra: ../../libra` 打包 `libra` 並將暫存認證置於未共享之 `/var/lib/orion-worker/auth`），由 `WK-35` 驗證端對端 `libra`→`buck2` 整合與雙端無重疊清理職責。

### ADR-WK-06: 四容器一次性靜態編排、橋接網路 opt-in、`scorpiofs` 1:1 獨佔 CoW 隔離與雙 Compose 分層

- **Status:** Accepted
- **Context:** 四核心服務須在隔離橋接網路下由單一 `docker compose` 一次性啟動；但現行 `orion-server` 與 `orion-logs` 硬編碼限制 `127.0.0.1`（`config.rs:178-190`、`s3.rs:64-85`），且 `scorpiofs` `rshared` 綁定要求宿主源目錄位於非 named-volume 之 `shared` 掛載點，其 `entries` 為純記憶體表、無客戶端關聯 ID、控制操作於 detached task 執行且 `create()` 期間持有 `workspace.runtime.lock()` 會阻塞 `list()`。
- **Decision:**
  1. **顯式 opt-in 橋接網路（`WK-19`）**：為 `orion-server` 與 `orion-logs` 新增預設關閉之 `ORION_ALLOW_CONTAINER_BRIDGE=1`；未設定時 100% 保留既有 `127.0.0.1` 限制測試，啟用時僅額外允許 `ORION_LISTEN=0.0.0.0:<port>`（`health-check` 探測 `127.0.0.1:<port>`）與 `ORION_S3_ENDPOINT=http://<rfc1123-host>:<port>`。
  2. **一次性四容器靜態拓撲（`deploy/Dockerfile.*` 與 `deploy/compose.worker.yaml`，`WK-11`、`WK-29`、`WK-32`）**：
     - 統一以 `orion2/deploy/` 為基準解析相對 `build.context`：`orion2` 映像（`Dockerfile.{server,worker,buck2}`）使用 `context: ..`（`orion-worker` 另附 `additional_contexts: { libra: ../../libra }`），`scorpiofs` 使用 **`context: ../../scorpiofs`**。
     - 單一橋接網路靜態編排：`postgres`、`rustfs`、`rustfs-init`、`orion-server`（`ORION_ALLOW_CONTAINER_BRIDGE=1`＋掛載 runtime `/run/secrets:ro`）、`mst2-fixture`（`orion-mst2-fixture` 服務最小 Starlark Buck2 fixture）、`scorpiofs`（`SCORPIO_MST2_BASE_URL=http://mst2-fixture:8090`、`/dev/fuse`、`SYS_ADMIN`/`DAC_READ_SEARCH`、`apparmor:unconfined`、`stop_grace_period: 45s`、`rshared`）、`buck2`（`rslave`＋持久卷 `orion-buck2-state:/var/lib/orion-buck2-state`＋共享卷 `/var/lib/orion-worker/attempts`）與 `orion-worker`（`rslave`＋共享卷 `/var/lib/orion-worker/attempts`＋私有持久卷 `orion-worker-auth:/var/lib/orion-worker/auth`）。
  3. **`rshared` → `rslave` 宿主前提預檢與雙共享掛載**：
     - `DEP-WK-04` 明確要求宿主機具備 `/dev/fuse`、同層 `../scorpiofs/Dockerfile` 與 `../libra/Cargo.toml`、`${SCORPIO_HOST_STORE_DIR}` 所在父掛載點之 `findmnt -no PROPAGATION --target <parent>` 含 `shared`，且規範化路徑不位於 Docker named volume 根目錄（`/var/lib/docker/volumes`）之下（依 `../scorpiofs/deploy/README.md:101-120`）；不滿足時預檢輸出 `BLOCKED: DEP-WK-04 ...` 並回非零退出碼。
     - `scorpiofs` 以 `bind propagation: rshared` 掛載 `${SCORPIO_HOST_STORE_DIR}` 至 `/var/lib/scorpiofs/store`；`buck2` 與 `orion-worker` 以 `bind propagation: rslave` 掛載至相同容器路徑 `/var/lib/scorpiofs/store`，並於相同容器路徑 `/var/lib/orion-worker/attempts` 共掛共享 attempt 卷 `orion-worker-attempts` 支援可選 `libra` 後端。
  4. **1:1 獨佔序列化、總時限約束模糊清理與重啟磁碟恢復（`WK-06`、`WK-16`）**：
     - 每個 `orion-worker` 實例 1:1 獨佔其側車 `scorpiofs` 容器；`ScorpioWorkspaceProvider` 以單一進程內互斥鎖（`tokio::sync::Mutex<()>`）**嚴格序列化全部 `reconcile_startup`、`create_workspace`、`destroy_workspace` 與失敗清理操作**，消除並發呼叫導致快照差異誤刪他任務工作區之可能。
     - 每次 `create_workspace` 取得互斥鎖後先快照 `GET /v3/workspaces`，送出固定 `view_id`、`scope`、`delivery: "full"`、`upper_policy: "private"`，驗證 `mount_state == "mounted"`、`metadata_ready == true` 與 `mountpoint` 路徑。
     - 遇**確定性 HTTP 非 2xx**（含 `500 SNAPSHOT_ERROR`，此時 `scorpiofs` 已釋放 `workspace.runtime.lock()`）：立即 fail-closed 絕不退回 `latest`，於同一互斥鎖內在有界 10s 時限下透過 `GET /v3/workspaces` 找出新增之 `Failed` 條目並呼叫 `destroy(discard_dirty=true)`；清理成功且確認為空則維持健康，否則轉 `Degraded`。
     - 遇**模糊結果**（`POST /v3/workspaces` 客戶端逾時、連線重設或 EOF——此時 `scorpiofs` 可能仍持有 `runtime.lock()` 導致 `list()` 阻塞，或請求延遲於插入 `entries` 之前導致 `list()` 暫時回空）：以單一**總時限**（`reconcile_deadline = now + 30s`）嚴格約束每一次 `GET /v3/workspaces` 與 `POST /v3/workspaces/{id}/destroy` 的單次 HTTP 超時（`min(default_http_timeout, remaining)`）執行盡力清理；**無論該次盡力清理讀到條目並銷毀、阻塞超時或讀到空陣列，任何模糊建立結果一律 fail-closed 轉入 `Degraded` 拒接新任務**，直至容器／進程重啟靜止後經 `reconcile_startup()` 驗證乾淨方可恢復。
     - 啟動 `reconcile_startup()` 於互斥鎖內先對 `GET /v3/workspaces` 全部條目呼叫 `destroy(discard_dirty=true)`，再掃描透過 `rslave` 掛入的 `/var/lib/scorpiofs/store/workspaces-v3/`：自動刪除 `scorpiofs` 優雅關閉遺留之未掛載目錄；若發現活體或失效 FUSE 掛載點（`statfs` `0x65735546` 或 `ENOTCONN`）則 fail-closed 轉 `Degraded` 拒接新單。
  5. **雙 Compose 分層、同卡運維文檔與統一 `orion2-${RUN_ID}` 專案名（`WK-11`/`WK-29`/`WK-32`/`WK-12`/`WK-30`/`WK-24`/`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37`）**：
     - **`deploy/compose.worker.yaml` ＋ `scripts/deploy/worker-compose-smoke.sh`**：快速離線四容器＋`mst2-fixture` Smoke（`<= 180s`），暫存憑證與 `runtime.env` 落於已忽略之 `.tmp/test-infra/worker-smoke/${RUN_ID}/`（`0700`/`0600`），統一使用 `-p "orion2-${RUN_ID}"`。
     - **`deploy/compose.fullstack-debug.yaml` ＋ `scripts/deploy/fullstack-debug.sh`**：單一橋接網路編排 `mega2`（`context: ../../mega2`、`MEGA_MST2__ENABLED=true`、獨立 PG/Redis/RustFS）、`megaui`（`context: ../../megaui`、`megaui-db-init`＋`megaui-collab`＋`megaui`）、`orion-server`（`context: ..`、`ORION_ALLOW_CONTAINER_BRIDGE=1`、獨立 PG/RustFS 嚴守 `GC-13`）、`scorpiofs`（`context: ../../scorpiofs`、連 `http://mega2:8000`、`rshared`）、`buck2`（`rslave`＋共享卷 `/var/lib/orion-worker/attempts`）與 `orion-worker`（`rslave`＋共享卷 `/var/lib/orion-worker/attempts`＋`additional_contexts.libra: ../../libra`）；全部宿主端口僅綁定 `127.0.0.1`（`7001`/`7002`/`8080`/`9000`/`2725`）；暫存憑證與 `runtime.env` 落於 `.tmp/test-infra/fullstack-debug/${RUN_ID}/`（`0700`/`0600`），`up`/`smoke`/`down` 均帶同一 `-p "orion2-${RUN_ID}" --env-file ...`。`WK-27` 實測同 `RUN_ID` 新 shell 與 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` 部分啟動失敗後 `down` 回收；`WK-25`/`WK-26` 實測 6 服務健康＋`scorpiofs` 模式真實建置；`WK-35` 實測可選 `ORION_WORKER_WORKSPACE_BACKEND=libra` 經共享卷 `/var/lib/orion-worker/attempts` 至 `buck2` 真實建置與雙端清理職責；`WK-37` 實測 Worker＋Agent 重啟（含遲來舊 `/v1/reconcile` `409`、在途 `/v1/exec` `409`、持久化 `.agent_degraded.json`/`.worker_dirty_workspaces.json` 跨重啟保留與 `--verify-clean` 恢復）及實機斷流跨 `scorpiofs` 與 `libra` 雙後端恢復；MegaUI 瀏覽器建置頁互動歸屬 `plan-20261119-mega-integration.md` `INT-14`～`INT-20`。
     - **同卡文檔義務（`ER-06`、`G-02`）**：`docs/operations/worker.md` 由 `WK-11` 同卡建立，並由 `WK-29`/`WK-32`/`WK-12`/`WK-30`/`WK-24`/`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 各自同卡增量同步所引入之部署介面與指令，絕不延後至 `WK-14`。
- **Alternatives considered:** 依賴 `GET /v3/workspaces` 輪詢 `creating` 狀態並在空清單時假設無孤兒建立（已被 `scorpiofs` 實碼 `service.rs:377,664` 鎖語義與延遲插入競態證偽）；允許多任務共用同一無關聯 ID 之 `scorpiofs` 並做快照差刪除（有誤刪風險）。
- **Consequences:** 離線 Smoke 與全鏈路基礎設施聯調皆可獨立一鍵執行與完整回收，且每張部署卡本身皆自包含對應運維說明。
- **Revisit when:** 進入生產多租戶／宿主機防逃逸加固階段（`DEFER-WK-08`、`PT-08`）或 `INT-14`～`INT-20` 合入後擴展 MegaUI E2E 時。

### `orion-worker` 四容器一次性部署架構流程圖（`docker compose`）

```mermaid
flowchart TD
    subgraph UPSTREAM["MST/2 上游 (compose.worker: mst2-fixture / fullstack: mega2)"];
        M_Mst2["MST/2 Snapshot API (/api/v2/snapshots/*)"]
        M_Repo["Libra Smart HTTP (可選 libra 後端)"]
        M_Art["Artifacts API (/api/v1/repos/{repo}/artifacts/*)"]
    end

    subgraph SERVER["容器 1: orion-server (+ postgres / rustfs, ORION_ALLOW_CONTAINER_BRIDGE=1)"];
        S_WS["WebSocket 端點 (GET /v1/workers)"]
    end

    subgraph SCORPIO["容器 2: scorpiofs (v0.4.1, 1:1 獨佔, /dev/fuse, rshared 共享目錄)"];
        SC_API["v3 Workspace HTTP (http://scorpiofs:2725/v3/workspaces)"]
        SC_FUSE["FUSE OverlayFs (唯讀 Mst2Fuse + 每任務私有 upper)"]
    end

    subgraph WORKER["容器 3: orion-worker (orion-worker run, rslave 掛載供啟動核對)"];
        W_Cfg["Config 與 CredentialProvider (JWT 檔 / 本機簽發)"]
        W_WS["WS Client (純文字錯誤碼 + JSON 雙解碼 / 退避重連)"]
        W_Coord["TaskCoordinator (單併發 Lease / Cancel / 到期重連)"]
        W_Scp["ScorpioWorkspaceProvider (獨佔互斥鎖 / view_id / 總時限 Degraded / 磁碟恢復)"]
        W_Libra["LibraFetcher (可選 libra 後端)"]
        W_Exec["RemoteBuck2Executor / FakeBuck2Executor"]
        W_Parse["TargetStatusParser (容錯進度映射)"]
    end

    subgraph BUCK2["容器 4: buck2 (常駐, buck2 2026-10-31 + buck2-agent, rslave + attempts 共享卷)"];
        B_Agent["內網執行代理 (http://buck2:2730, .agent_instance.lock + .agent_degraded + POST /v1/recover/clear-degraded)"]
        B_Proc["buck2 --isolation-dir <iso> build --no-buckd (SUBREAPER + ESRCH 全組停妥 + 退場雙刪)"]
    end

    W_Exec -->|"0. Worker 持 .worker_instance.lock + .boot_epoch.lock 取 boot_seq 並 POST /v1/reconcile (409 -> degraded -> 排水ESRCH)"| B_Agent
    W_Cfg -->|"1. 載入設定與短效 JWT"| W_WS
    W_WS <-->|"2. WS Register / Heartbeat / 純文字錯誤碼"| S_WS
    S_WS -->|"3. WsMessage::Task (lease_id / targets / source)"| W_WS
    W_WS -->|"4. 回送 Ack"| W_Coord
    W_Coord -->|"5a. 預設 scorpiofs: 獨佔鎖內快照 + POST /v3/workspaces (固定 view_id)"| W_Scp
    W_Scp -->|"5b. HTTP http://scorpiofs:2725"| SC_API
    SC_API -->|"5c. 拉取 canonical MST/2 快照下層"| M_Mst2
    SC_API -->|"5d. rshared 掛載 FUSE 至 /workspaces-v3/<id>/mount"| SC_FUSE
    W_Coord -.->|"5e. 可選 libra 後端: 檢出至共享 /attempts/<id>/src (私有 auth 隔離)"| W_Libra
    W_Libra -.->|"5f. Libra Smart HTTP"| M_Repo
    W_Coord -->|"6. POST http://buck2:2730/v1/exec (cwd=工作區路徑, attempt_iso, targets)"| W_Exec
    W_Exec -->|"7. NDJSON 串流請求"| B_Agent
    SC_FUSE -.->|"8a. rslave 零拷貝共享 /workspaces-v3/<id>/mount (或共享卷 /attempts)"| B_Proc
    B_Agent -->|"8b. 雙重 target + 單層 iso 校驗 -> 啟動進程組"| B_Proc
    S_WS -.->|"8c. Cancel / 斷流 / 逾時 -> POST /cancel 等確認停止 (未確認則保留工作區轉 Degraded)"| W_Coord
    B_Proc -->|"9. 分片 (<=8KiB) + ESRCH 停妥後退場雙刪 (任一失敗 exit cleanup_ok=false + AgentDegraded)"| B_Agent
    B_Agent -->|"10. NDJSON 回傳 chunk 與最終 exit(cleanup_ok) 至 orion-worker"| W_Exec
    W_Exec -->|"11. 映射 TargetStatus 與 Output (UnconfirmedStop/CleanupFailedDegraded -> 保留工作區並轉 Degraded)"| W_Parse
    W_Parse -->|"12. WS 上報 Output / TargetStatus / Complete"| S_WS
    W_Coord -.->|"13. 可選上傳建置摘要"| M_Art
    W_Coord -->|"14. 僅於 ESRCH 且 cleanup_ok=true 後 scorpiofs destroy 或刪 /attempts/<id>"| W_Scp
```

## 全局工程約束

本計劃遵循 `plan-template.md` 的 `GC-01` 至 `GC-14`、`ER-01` 至 `ER-14`、`G-01` 至 `G-11`，並補充：
- **GC-WK-01 零資料庫與零物件儲存憑證：** `crates/orion-worker` 不得依賴 `orion-db`、`orion-logs`、`sqlx` 或 S3 SDK；所有日誌與狀態僅透過 `orion-server` WebSocket 上報。
- **GC-WK-02 零 Shell 拼接與 Target／Isolation 校驗：** 呼叫 `libra` 一律使用 `Command::new` 參數陣列；呼叫 `buck2` 一律預先構造並校驗 `execve` 之 `argv`／環境變數陣列，經 `PreLockSpawner` 雙重 `fork`＋握手＋`go_pipe` 放行後由 `child` 直接 `execve`（嚴禁任何 shell 拼接，亦嚴禁以 `Command::spawn` 搭配阻塞 `pre_exec` 實現啟動屏障）；target 同時通過 `orion_contracts::ids::validate_target` 與 Worker 控制字元／旗標注入校驗；`attempt_iso` 嚴格為不含 `/` 與 `..` 的單層目錄名；`libra` 強制設 `LIBRA_NO_HOOKS=1`。
- **GC-WK-03 四容器靜態一次性部署與 1:1 獨佔 `scorpiofs` CoW 隔離：** `orion-server`、`scorpiofs`、`orion-worker` 與 `buck2` 全部由 `deploy/compose.worker.yaml` 一次性拉起（無動態建容器、無 `/var/run/docker.sock`、統一 `orion2-${RUN_ID}` 專案名），單一 `orion-worker` 1:1 獨佔 `scorpiofs` 並以互斥鎖序列化所有控制操作；啟動（鎖前孵化 `PreLockSpawner`＋四角色即時關 FD＋`test_m_pre_exit_gate`/`test_pre_setpgid_gate` 確定性兩段握手＋`.worker_instance.lock`/`.boot_epoch.lock`＋`POST /v1/reconcile` 嚴守鎖偏序、代次擁有權 `tracked_by_reconcile_gen` 與逾時撤銷之有界純終態表 `reconcile_outcomes`／`watch` 與回 `200` 前重檢）及斷流（`/cancel`）須確認握手成功、全組 `ESRCH`、雙目錄皆空且無持久 `.agent_degraded.json`/`.worker_dirty_workspaces.json`，方可銷毀 `scorpiofs` 或 `/attempts/<attempt_id>`；任一失敗跨雙方重啟保留現場，且經在線 `POST /v1/recover/clear-degraded`（含合法 `spawning` 四要素證明）→ `clear-dirty-state --verify-clean` 有序恢復；欠缺 Docker、`/dev/fuse` 或非 named-volume `shared` 掛載傳播時實機卡誠實標記 `blocked`。

## 執行檢查必備需求（強制）

- 嚴格執行 `plan-template.md` `ER-01` 至 `ER-14` 與 `GC-06`。
- **每卡狀態、證據與公開運維文檔同變更同步（`plan-template.md:29-30,247`）**：每張任務卡（`WK-01`～`WK-38`）在進入與完成時皆於同一變更更新 `orion2/docs/plan/plan-status.md` 與本文件「實施證據匯總」及對應卡 `Lifecycle / Acceptance`；引入部署／操作介面的卡片（`WK-11`/`WK-29`/`WK-32`/`WK-12`/`WK-30`/`WK-24`/`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37`）皆同卡建立／增量更新 `orion2/docs/operations/worker.md`（嚴守 `ER-06` 與 `G-02`），全部已列入各卡 `Implementation write set` 並因嚴格串行提交（`ER-12`）而零併發衝突。
- **`ER-14` 整合與 FUSE 部署 Smoke 協調規則**：
  1. 所有依賴 PostgreSQL/RustFS 的 `#[ignore = "requires test infrastructure"]` 測試（`WK-04` `coordinator_lifecycle`、`WK-08` `fake_buck2_flow`）嚴格由既有 `scripts/ci/run-integration.sh` 執行並由 `scripts/ci/validate-workflow.py` 鎖定，絕不另外起爐灶；
  2. 需要宿主 `/dev/fuse` 與 `rshared` 掛載傳播的部署 Smoke（`WK-12`/`WK-30`/`WK-24` `scripts/deploy/worker-compose-smoke.sh`、`WK-27`/`WK-25`/`WK-26`/`WK-35` `scripts/deploy/fullstack-debug.sh`，以及 `WK-37` 雙腳本 `--test-worker-recovery`）無法在純 PG/RustFS 的 `docker-compose.test.yml` 內運行，故由專用部署腳本執行，並**嚴格複用與 `scripts/test-infra/common.sh:50` 相同的 `RUN_ID` 校驗與統一 Compose 專案名 `orion2-${RUN_ID}`**（零新造第二套專案命名規則），暫存憑證與狀態置於已忽略之 `.tmp/test-infra/{worker-smoke,fullstack-debug}/${RUN_ID}/` 並由 `trap` 確保 `down -v --remove-orphans` 零殘留回收；缺 `DEP-02`/`DEP-WK-04`/`DEP-WK-05` 時誠實標記 `blocked`，嚴禁跳過充當通過。
- **串行窗口（`ER-12`）與遠端推送授權**：已獲授權時逐卡完成 A/B/C(1–5)＋獨立 Review `PASS`＋簽名提交（`libra add` + `libra commit -s`）→ `libra push` → 取得 D 組 CI 全綠收口後推進下一張卡；未獲推送授權時依 `plan-template.md:202,244` 於首張 `remote-pending` 卡暫停等授權或模板修訂。
- **終止鏈末端 D 組協議（`WK-14`，依 `plan-template.md:31` 預登記）**：`WK-14` 為純文檔整合、清理 `plan-long.md` 與狀態收口之最終提交（`Task type: docs`、`Release boundary: no-release`、`C/D coverage from: self`）。其本地 B 門與獨立 Review `PASS` 完成並提交（獲授權時推送 `main`）後，因該提交觸發的 `orion2 CI`（D 組）僅能於推送後觀察，允許不在 `WK-14` 自身提交內回寫該筆 D 組結果；其 SHA、run ID、結論與 UTC 觀察時間由下一次 `plan-status.md` 例行同步補記。若至下一工作日仍無例行同步，操作者撰寫一筆僅維護 `plan-status.md` 的例行同步補記提交；該提交不屬本計劃終止鏈，亦不重啟終止鏈。

## 實施順序

全倉 38 張卡依單一無環串行依賴鏈執行（執行順序以依賴邊為準，不以編號大小為準，遵循 `plan-template.md:294` 與 `G-10`）：

```text
Phase 0 (Crate 骨架、完整設定與註冊表、憑證管理，無外部契約依賴):
  DEP-01 -> WK-01 -> WK-15 -> WK-02

Phase 1 (WS 雙解碼與任務協調器含同卡 CI，WK-04 依賴 DEP-WK-01):
  WK-02 -> WK-03 -> WK-04 (DEP-WK-01, DEP-02)

Phase 2 (工作區管理與未確認停止保留門禁、scorpiofs v3 供應器／獨佔鎖／重啟恢復、可選 Libra 與產物上傳):
  WK-04 -> WK-05 -> WK-06 -> WK-16 -> WK-07 -> WK-17

Phase 3 (Fake 含同卡 CI、buck2-agent 核心含持久退場清理失敗＋ESRCH、/cancel＋/reconcile 雙向世代柵欄＋clear-degraded、RemoteExecutor/Chunker、Parser/SIGTERM/持久髒狀態啟動柵欄與維護 CLI):
  WK-17, DEP-02 -> WK-08 -> WK-09 -> WK-36 -> WK-18 -> WK-10 -> WK-38

Phase 4 (橋接 opt-in、離線 MST/2 發現＋內容二進位＋Starlark Fixture、Dockerfile 與設定範例、四容器 Compose 控制面／執行端、靜態與衛生檢查器、離線 Smoke 核心／負向／隔離重啟、全鏈路調試 Mega2／MegaUI／Orion／執行端／生命週期／健康／建置／Libra→Buck2 整合／雙後端重啟與斷流恢復、終止鏈收口):
  WK-38 -> WK-19 -> WK-20 -> WK-28 -> WK-22
    -> WK-11 -> WK-29 -> WK-32 -> WK-21 -> WK-23
    -> WK-12 (DEP-02, DEP-WK-04) -> WK-30 (DEP-02, DEP-WK-04) -> WK-24 (DEP-02, DEP-WK-04)
    -> WK-13 -> WK-33 -> WK-34 -> WK-31 -> WK-27 (DEP-02, DEP-WK-04, DEP-WK-05)
    -> WK-25 (DEP-02, DEP-WK-04, DEP-WK-05) -> WK-26 (DEP-02, DEP-WK-04, DEP-WK-05)
    -> WK-35 (DEP-02, DEP-WK-04, DEP-WK-05) -> WK-37 (DEP-02, DEP-WK-04, DEP-WK-05) -> WK-14
```

### 依賴登記表

| ID | 方向 | 類型 | 對象 | Owner | 可用判據 | 失敗策略 |
|---|---|---|---|---|---|---|
| DEP-01 | incoming | 已交付控制面 | `orion2` PT-01～PT-04（`orion-contracts`/`orion-db`/`orion-logs`/`orion-server`） | `orion2` maintainer | `cargo test --workspace` 通過 | 先修既有回歸再執行 Phase 0 |
| DEP-02 | incoming | 容器基礎設施 | 本機 Docker Engine ＋ `docker compose` v2 ＋ PostgreSQL 15 / RustFS | `orion2` maintainer | `docker compose version && scripts/test-infra/check-ready.sh` 退出碼 0 | `WK-04`/`WK-08`/`WK-12`/`WK-30`/`WK-24`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 設為 `blocked` |
| DEP-WK-01 | incoming | 前置計劃契約 | `plan-20261119-mega-integration.md` Phase 1 精確 6 卡（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`：`TaskSourceRef` 與 `WsMessage::Cancel`） | `orion2` maintainer | 該 6 卡於 `plan-status.md` 均為 `done / complete` 且 `cargo test -p orion-contracts --test wire_fixtures --test schema_snapshot` 驗證 `TaskSourceRef` 與 `WsMessage::Cancel` 通過 | `WK-04` 起設為 `blocked`；`WK-01`/`WK-15`/`WK-02`/`WK-03` 可先行 |
| DEP-WK-04 | incoming | `scorpiofs`/`libra` 同層源碼、Linux FUSE、非 named-volume `shared` 掛載傳播 | `../scorpiofs/Dockerfile`（`v0.4.1`）、`../libra/Cargo.toml`（`0.30.147`）、宿主 `/dev/fuse`、`${SCORPIO_HOST_STORE_DIR}` 父掛載點 `findmnt -no PROPAGATION` 含 `shared` 且規範化路徑不位於 `/var/lib/docker/volumes`（Docker named volume 根）之下 | workspace maintainer | `STORE_PARENT="${SCORPIO_HOST_STORE_PARENT:-/tmp}"; REAL_PARENT="$(realpath -m "$STORE_PARENT")"; test -c /dev/fuse && test -f ../scorpiofs/Dockerfile && test -f ../libra/Cargo.toml && findmnt -no PROPAGATION --target "$REAL_PARENT" \| grep -qw shared && case "$REAL_PARENT" in /var/lib/docker/volumes\|/var/lib/docker/volumes/*) exit 1;; esac` | `WK-12`/`WK-30`/`WK-24`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 實機驗證標為 `blocked`（`WK-06`/`WK-16` 採 mock 不阻塞） |
| DEP-WK-05 | incoming | 同層 `mega2` 與 `megaui` 容器建置檔 | `../mega2/Dockerfile`、`../megaui/apps/web/Dockerfile`、`../megaui/apps/collab-server/Dockerfile`（供全鏈路調試 Compose 建置） | workspace maintainer | 三個 Dockerfile 皆存在於同層工作區 | `WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 實機啟動驗證標為 `blocked` |

### 發布分組與併發窗口

| ID | 成員 | 發布點 | 窗口內禁止 | 失敗時 |
|---|---|---|---|---|
| `N/A` | 全部代碼／配置卡（`WK-01`～`WK-13`、`WK-15`～`WK-38`）皆為 `independent`；`WK-14` 為 `no-release` | 各自獨立發布切片 | 同一時刻僅允許單張卡處於已提交未收口狀態（`ER-12`） | 依卡內 `Rollback mode` 獨立 `revert` |

發布者為 `orion2` maintainer；所有 38 張卡於 `orion2` 倉庫內嚴格串行提交與驗收（`ER-12`）。

### Phase 0: Crate 骨架、完整設定與憑證管理（`WK-01`、`WK-15`、`WK-02`）

- 入口條件：`orion2` 工作樹乾淨（`ER-01`），`DEP-01` 就緒。
- **退出條件：** `crates/orion-worker` 納入 workspace 且可編譯，所有設定欄位 fail-closed 校驗與 `CredentialProvider` 通過測試。

### Phase 1: WS 雙解碼與任務協調器（`WK-03`、`WK-04`）

- 入口條件：Phase 0 完成（`WK-02`），`WK-04` 另需 `DEP-WK-01` 與 `DEP-02`。
- **退出條件：** WS 客戶端通過純文字錯誤碼、退避重連與到期重連測試；`TaskCoordinator` 通過真實 `orion-server` 整合測試並同卡接入 `scripts/ci/`。

### Phase 2: 工作區管理、`scorpiofs` 供應器與對帳恢復、可選 Libra／Artifacts（`WK-05`、`WK-06`、`WK-16`、`WK-07`、`WK-17`）

- 入口條件：Phase 1 完成（`WK-04`）。
- **退出條件：** `WorkspaceManager`、`ScorpioWorkspaceProvider`（含 1:1 獨佔互斥鎖序列化、`view_id`、`500 SNAPSHOT_ERROR`、總時限約束之模糊建立清理＋fail-closed `Degraded`、重啟 API＋磁碟殘留恢復）、可選 `LibraFetcher` 與可選 `ArtifactUploader` 全部通過測試。

### Phase 3: Fake（含 CI）、`buck2-agent`、取消／對帳／清理失敗契約、遠端串流與主進程組裝（`WK-08`、`WK-09`、`WK-36`、`WK-18`、`WK-10`、`WK-38`）

- 入口條件：Phase 2 完成（`WK-17`），`WK-08` 需 `DEP-02`。
- **退出條件：** `FakeBuck2Executor` 實 server SSE 續傳與雙錯保留現場整合接入 CI；`buck2-agent`（`WK-09` 含單層 `--isolation-dir`、雙重 target 防注入、`PreLockSpawner`＋四角色關 FD 與有界 EOF、兩段握手＋`test_m_pre_exit_gate`/`test_pre_setpgid_gate` 雙屏障與核心握手逾時降級測試（不依賴 `/cancel`/`/reconcile`）；`WK-36` 含經 `/cancel` 及 `/v1/reconcile` 兩端點實測之完整 `(H1)`/`(H2)`（含 `'T'` 停止與禁早判 `ESRCH`）、`ExecLifecycle`＋`op_gen`/`tracked_by_reconcile_gen`（逾時撤銷）、`reconcile_outcomes`/`watch`、回 `200` 前重檢、逾時遲到／500+ 壓力／排空失敗／重疊／雙屏障／失喚測試、`POST /v1/recover/clear-degraded` 與 `spawning` 四要素）、`OutputChunker`、`RemoteBuck2Executor`、`TargetStatusParser`/`.worker_instance.lock`＋`.boot_epoch.lock`／有序恢復與 `check-env-file` 全部通過測試。

### Phase 4: 橋接 opt-in、離線 Fixture、Dockerfile／四容器 Compose、靜態與衛生檢查器、Smoke、全鏈路調試、`libra`→`buck2` 整合、雙後端重啟斷流與收口（`WK-19`、`WK-20`、`WK-28`、`WK-22`、`WK-11`、`WK-29`、`WK-32`、`WK-21`、`WK-23`、`WK-12`、`WK-30`、`WK-24`、`WK-13`、`WK-33`、`WK-34`、`WK-31`、`WK-27`、`WK-25`、`WK-26`、`WK-35`、`WK-37`、`WK-14`）

- 入口條件：Phase 3 完成（`WK-38`），`WK-12`/`WK-30`/`WK-24` 需 `DEP-02` 與 `DEP-WK-04`，`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 另需 `DEP-WK-05`。
- **退出條件：** `orion-server`/`orion-logs` 橋接 opt-in 測試通過；`orion-mst2-fixture` 與最小 Starlark Buck2 fixture 驗證通過；`Dockerfile.{server,worker,buck2}`（嚴格參數白名單 `curl -f`/`wget`＋`urlparse` 精確單一 `:2730/health`＋13 負向 incl. `curl -o -f`＋`verify_503_probe_result` 獨立校驗含 `125` 負向模擬＋有 Docker 時 `503`/`200` 實測）、設定範例（真實 `scorpio config validate`＋白名單未知鍵測試＋真實 `check-env-file`）、`compose.worker.yaml`（含持久 `orion-buck2-state`/`orion-worker-auth`）、`docs/operations/worker.md` 與 `check-worker-deploy.sh` 通過檢查；`worker-compose-smoke.sh` 與 `compose.fullstack-debug.yaml`＋`fullstack-debug.sh` 通過回收、健康、雙後端建置及 `WK-37` 雙後端跨重啟持久保留／延遲 reconcile `409`／實機斷流恢復驗證；`WK-14` 完成最終收口。

## 任務卡

執行順序以「實施順序」依賴邊為準。**每條 AC 與非 ER-04 Verification 嚴格按 `plan-template.md:300,324`（`G-03`）逐獨立可證偽 pass/fail 結果計數（ER-04 強制門與 ER-06 同卡文檔門明文標註且不計入上限），每卡嚴守 `G-02`（實現、測試與必要文檔同卡）**。每張卡的 `Implementation write set` 均包含 `orion2/docs/plan/plan-status.md` 與本計劃檔案以於推進時同變更記帳（依 `G-04` 強制計劃與運維文檔不計入 `prod-files`）。

### 字段全局默認與例外

取默認值的字段遵循 `plan-template.md` 規定；全部 38 張卡皆滿足 `G-01`～`G-11`、`S`/`M` 規模、`AC <= 7/8`、非 ER-04 `VER <= 4/8`（`WK-14` `5/20` / `4/20`），無需 `EX-*` 例外。

| 例外 ID | 任務 | 豁免項 | 理由與補償 | Approver | Review round | 證據 | 有效期 |
|---|---|---|---|---|---|---|---|
| N/A | N/A | 無豁免 | 全部 38 張卡逐單一服務與獨立可證偽 pass/fail 結果核計均符合 `G-01`～`G-11`（`AC <= 7/8`, `VER <= 4/8`） | N/A | N/A | N/A | N/A |

### 任務卡粒度審計表

| 任務 | type | axis | recovery | complete | self-contained | AC | VER | landing / prod-files | scope | deps | writeset | release | split-from | exception |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| WK-01 | implementation | orion-worker crate 骨架、依賴與核心身份／路徑設定 | revert | yes | yes | 6/8 | 3/8 | 2/5 | M | DEP-01 | Cargo.toml + worker skeleton/config + plan docs | independent | N/A | N/A |
| WK-15 | implementation | WorkerConfig 後端／執行器／端點 URL、上限與 SUPPORTED_ENV_KEYS 註冊表 | revert | yes | yes | 6/8 | 3/8 | 1/1 | M | WK-01 | worker config + plan docs | independent | WK-01 | N/A |
| WK-02 | implementation | CredentialProvider (JWT 檔輪換、本機簽發、效期解析與認證鍵註冊) | revert | yes | yes | 6/8 | 3/8 | 1/3 | M | WK-15 | worker auth/config/lib + plan docs | independent | N/A | N/A |
| WK-03 | implementation | WS 雙解碼 (純文字錯誤碼/JSON)、到期重連與退避 | revert | yes | yes | 6/8 | 3/8 | 1/3 | M | WK-02 | worker ws/tls/lib + plan docs | independent | N/A | N/A |
| WK-04 | implementation | TaskCoordinator、Lease/Cancel、到期重連與同卡 CI | revert | yes | yes | 6/8 | 4/8 | 2/6 | M | WK-03, DEP-WK-01, DEP-02 | worker coord + scripts/ci + ci.md + plan docs | independent | N/A | N/A |
| WK-05 | implementation | WorkspaceManager (共享 attempts、.worker_instance.lock/.worker_recovery.lock 與先 agent clean 之 clear-dirty-state) | revert | yes | yes | 7/8 | 2/8 | 1/2 | S | WK-04 | worker workspace/lib + plan docs | independent | N/A | N/A |
| WK-06 | implementation | ScorpioWorkspaceProvider 核心 HTTP、view_id、建立與 500 清理 | revert | yes | yes | 6/8 | 2/8 | 1/2 | M | WK-05 | worker scorpio/lib + plan docs | independent | N/A | N/A |
| WK-16 | implementation | ScorpioWorkspaceProvider 獨佔鎖、跨重啟停妥/髒狀態保留現場、模糊 Degraded 與驗證恢復 | revert | yes | yes | 7/8 | 3/8 | 1/1 | M | WK-06 | worker scorpio + plan docs | independent | WK-06 | N/A |
| WK-07 | implementation | 可選 LibraFetcher (隔離 auth、檢出至共享 attempts 與兩段檢出) | revert | yes | yes | 6/8 | 2/8 | 1/2 | M | WK-16 | worker libra/lib + plan docs | independent | N/A | N/A |
| WK-17 | implementation | 可選 mega2 ArtifactUploader (預設關閉、容錯與脫敏) | revert | yes | yes | 5/8 | 2/8 | 1/2 | M | WK-07 | worker artifacts/lib + plan docs | independent | WK-07 | N/A |
| WK-08 | implementation | BuildExecutor、FakeBuck2Executor、雙錯(UnconfirmedStop/CleanupFailedDegraded)保留工作區門禁與同卡 CI | revert | yes | yes | 7/8 | 3/8 | 2/9 | M | WK-17, DEP-02 | worker exec/coord/ws + scripts/ci + ci.md + plan docs | independent | N/A |
| WK-09 | implementation | 常駐 buck2-agent 核心 (PreLockSpawner關FD+EOF、雙測試門與核心握手逾時降級+雙刪) | revert | yes | yes | 7/8 | 3/8 | 1/2 | M | WK-08 | worker executor/buck2_agent + plan docs | independent | N/A | N/A |
| WK-36 | implementation | buck2-agent /cancel、/v1/reconcile (端點級H1/H2+op_gen撤銷+reconcile_outcomes+回200重檢)、熱刷新與壓力 | revert | yes | yes | 7/8 | 3/8 | 1/1 | M | WK-09 | worker executor/buck2_agent + plan docs | independent | WK-09 | N/A |
| WK-18 | implementation | OutputChunker (64MiB 排空) 與 RemoteBuck2Executor (boot_seq/reconcile_seq 世代憑證、斷流/持久降級實測) | revert | yes | yes | 6/8 | 3/8 | 1/3 | M | WK-36 | worker executor/chunker,buck2_remote + plan docs | independent | WK-09 | N/A |
| WK-10 | implementation | TargetStatusParser、SIGTERM、PreLockSpawner＋O_CLOEXEC .worker_instance/.agent_instance/.boot_epoch.lock 組裝 | revert | yes | yes | 6/8 | 3/8 | 1/4 | M | WK-18 | worker parser/shutdown/main/lib + plan docs | independent | N/A | N/A |
| WK-38 | implementation | CLI --check-config、check-env-file 與跨進程互斥 clear-degraded(--agent-url/EWOULDBLOCK)/clear-dirty-state | revert | yes | yes | 5/8 | 3/8 | 1/2 | S | WK-10 | worker main/config/tests cli_check_config + plan docs | independent | WK-10 | N/A |
| WK-19 | implementation | orion-server 與 orion-logs 橋接測試網路 opt-in (ORION_ALLOW_CONTAINER_BRIDGE) | revert | yes | yes | 5/8 | 3/8 | 2/3 | M | WK-38 | orion-server config/main + orion-logs s3 + server.md + plan docs | independent | N/A | N/A |
| WK-20 | implementation | 規範 MST/2 Fixture 核心 (mst2-codec、/health、/capabilities、/resolve 正負向) | revert | yes | yes | 5/8 | 2/8 | 1/3 | M | WK-19 | worker Cargo.toml/mst2_fixture/lib + plan docs | independent | N/A | N/A |
| WK-28 | implementation | 規範 MST/2 Fixture 內容端點 (/metadata/pages、/objects、/blob) 與獨立二進位 | revert | yes | yes | 5/8 | 2/8 | 1/2 | M | WK-20 | worker mst2_fixture + bin/orion-mst2-fixture + plan docs | independent | WK-20 | N/A |
| WK-22 | implementation | 純離線最小 Starlark Buck2 Fixture 與嚴格條件實機 buck2 驗證 | revert | yes | yes | 5/8 | 2/8 | 1/0 | S | WK-28 | worker tests/fixtures/minimal_buck2 + plan docs | independent | WK-20 | N/A |
| WK-11 | implementation | 三份容器 Dockerfile (參數白名單curl -f＋13負向＋verify_503_probe_result含125模擬＋Docker實測)、範例與 worker.md | revert | yes | yes | 6/8 | 3/8 | 2/5 | M | WK-22 | deploy/Dockerfile.* + deploy/*.example + worker.md + plan docs | independent | N/A | N/A |
| WK-29 | implementation | 四容器 Compose 控制面服務 (postgres、rustfs、rustfs-init、orion-server) 與 worker.md | revert | yes | yes | 6/8 | 2/8 | 2/1 | M | WK-11 | deploy/compose.worker.yaml + worker.md + plan docs | independent | WK-11 | N/A |
| WK-32 | implementation | 四容器 Compose 執行端與 FUSE 服務 (mst2-fixture、scorpiofs、buck2、orion-worker) 與 worker.md | revert | yes | yes | 6/8 | 3/8 | 2/1 | M | WK-29 | deploy/compose.worker.yaml + worker.md + plan docs | independent | WK-29 | N/A |
| WK-21 | implementation | Compose 與部署靜態檢查器 (check-worker-deploy.sh 預設與 --check-compose) | revert | yes | yes | 5/8 | 3/8 | 1/1 | S | WK-32 | scripts/deploy/check-worker-deploy.sh + plan docs | independent | WK-11 | N/A |
| WK-23 | implementation | 文檔衛生與狀態白名單檢查 (--check-docs 與 --check-status-allowlist) | revert | yes | yes | 4/8 | 2/8 | 1/1 | S | WK-21 | scripts/deploy/check-worker-deploy.sh + plan docs | independent | WK-21 | N/A |
| WK-12 | implementation | 四容器離線 Smoke 正向主流程 (預檢、//smoke:ok、targets、SSE、rslave、trap 與 worker.md) | revert | yes | yes | 7/8 | 3/8 | 2/1 | S | WK-23, DEP-02, DEP-WK-04 | scripts/deploy/worker-compose-smoke.sh + worker.md + plan docs | independent | N/A | N/A |
| WK-30 | implementation | 離線 Smoke 負向路徑 (//smoke:fail、失敗 SSE、未知 commit_sha 500 清理與 worker.md) | revert | yes | yes | 4/8 | 2/8 | 2/1 | S | WK-12, DEP-02, DEP-WK-04 | scripts/deploy/worker-compose-smoke.sh + worker.md + plan docs | independent | WK-12 | N/A |
| WK-24 | implementation | 離線 Smoke CoW 隔離、三處空態、scorpiofs 重啟恢復與 worker.md | revert | yes | yes | 5/8 | 2/8 | 2/1 | S | WK-30, DEP-02, DEP-WK-04 | scripts/deploy/worker-compose-smoke.sh + worker.md + plan docs | independent | WK-12 | N/A |
| WK-13 | implementation | 全鏈路調試 Compose Mega2 服務組 (5 服務＋MST/2＋${VAR:?}) 與 worker.md | revert | yes | yes | 7/8 | 2/8 | 2/1 | M | WK-24 | deploy/compose.fullstack-debug.yaml + worker.md + plan docs | independent | N/A | N/A |
| WK-33 | implementation | 全鏈路調試 Compose MegaUI 服務組 (db-init、collab、web) 與 worker.md | revert | yes | yes | 5/8 | 2/8 | 2/1 | M | WK-13 | deploy/compose.fullstack-debug.yaml + worker.md + plan docs | independent | WK-13 | N/A |
| WK-34 | implementation | 全鏈路調試 Compose Orion-server 服務組 (4 服務＋GC-13 分庫分桶) 與 worker.md | revert | yes | yes | 6/8 | 2/8 | 2/1 | M | WK-33 | deploy/compose.fullstack-debug.yaml + worker.md + plan docs | independent | WK-13 | N/A |
| WK-31 | implementation | 全鏈路調試 Compose 執行端接線 (scorpiofs、buck2、worker、127.0.0.1 5 埠、--check-compose) 與 worker.md | revert | yes | yes | 7/8 | 2/8 | 2/1 | M | WK-34 | deploy/compose.fullstack-debug.yaml + worker.md + plan docs | independent | WK-13 | N/A |
| WK-27 | implementation | fullstack-debug.sh up/down 生命週期、失敗勾子、同 RUN_ID 新 shell 回收與 worker.md | revert | yes | yes | 6/8 | 2/8 | 2/1 | M | WK-31, DEP-02, DEP-WK-04, DEP-WK-05 | scripts/deploy/fullstack-debug.sh + worker.md + plan docs | independent | WK-13 | N/A |
| WK-25 | implementation | fullstack-debug.sh smoke 6 服務健康探針、trap 清理與 worker.md | revert | yes | yes | 7/8 | 2/8 | 2/1 | S | WK-27, DEP-02, DEP-WK-04, DEP-WK-05 | scripts/deploy/fullstack-debug.sh + worker.md + plan docs | independent | WK-13 | N/A |
| WK-26 | implementation | fullstack-debug.sh smoke 推碼 mega2 與端對端真實建置驗證及 worker.md | revert | yes | yes | 5/8 | 2/8 | 2/1 | S | WK-25, DEP-02, DEP-WK-04, DEP-WK-05 | scripts/deploy/fullstack-debug.sh + worker.md + plan docs | independent | WK-25 | N/A |
| WK-35 | implementation | 可選 libra 後端共享卷至 buck2 整合測試 (Rust＋實機跨容器建置與雙端清理) 與 worker.md | revert | yes | yes | 6/8 | 3/8 | 2/1 | S | WK-26, DEP-02, DEP-WK-04, DEP-WK-05 | worker tests/libra_to_buck2.rs + fullstack-debug.sh + worker.md + plan docs | independent | WK-26 | N/A |
| WK-37 | implementation | 雙容器重啟持久保留＋--verify-clean 恢復、遲來 reconcile/exec 409 與實機斷流跨雙後端驗證及 worker.md | revert | yes | yes | 7/8 | 3/8 | 2/1 | S | WK-35, DEP-02, DEP-WK-04, DEP-WK-05 | worker tests/worker_recovery_dual_backend.rs + smoke scripts + worker.md + plan docs | independent | WK-35 | N/A |
| WK-14 | docs | worker.md 總整併、plan-long 私有路徑清理與終止鏈收口 | revert | yes | yes | 5/20 | 4/20 | 2/0 | S | WK-37 | docs/operations/worker.md + docs/plan/* | no-release | N/A | N/A |

---

### Task WK-01: 建立 `crates/orion-worker` 骨架、核心依賴與身份／WS／根路徑設定校驗

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2` workspace 新增 `crates/orion-worker`（庫 + `orion-worker` 二進位，於 `Cargo.toml` 一次宣告本計劃所需之非 DB/S3 基礎依賴以固定後續卡之 `Cargo.lock`），並實作 `WorkerConfig::from_env()` 之伺服器 WS URL、身份識別碼、三大根目錄絕對路徑校驗與 `Debug` 脫敏。

**Out of scope:** 不實作後端／執行器／端點 URL 與運行上限校驗（`WK-15`）；不實作憑證讀取／簽發（`WK-02`）；不做宿主機掛載表安全檢查（`DEFER-WK-06`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion2/Cargo.toml` 已納入 `crates/orion-worker`，核心 `WorkerConfig` 單元測試 `7 passed, 0 failed`（原基線 `Cargo.toml:3-9` 尚無該成員） | `orion2/Cargo.toml:3-10`、`orion2/crates/orion-worker/src/config.rs` |

**Acceptance criteria (6 atomic predicates):**

- [x] 根 `Cargo.toml` 納入 `crates/orion-worker` 並可編譯產出 `orion-worker` 二進位。
- [x] `crates/orion-worker/Cargo.toml` 不依賴 `orion-db`、`orion-logs` 或 `sqlx`（`GC-WK-01`）。
- [x] `WorkerConfig::from_env()` 校驗 `ORION_WORKER_SERVER_WS_URL` 僅允許 `wss://` 或測試內網 `ws://` 且路徑必為 `/v1/workers`。
- [x] `WorkerConfig::from_env()` 以 `orion_contracts::ids::validate_id` 驗證 `worker_id`、`environment_id` 與 `hostname`。
- [x] `WorkerConfig::from_env()` 校驗 `work_root`、`cache_root` 與 `scorpio_store_root` 皆為不含 `..` 且不指向 `/` 之絕對路徑。
- [x] `WorkerConfig` 的 `Debug` 實作對憑證路徑欄位脫敏（輸出不含明文憑證路徑內容）。

**Verification:**

- [x] `cargo test -p orion-worker --lib config`（`passed >= 6, failed = 0`）。
- [x] `cargo build -p orion-worker --bin orion-worker` 退出碼 0。
- [x] 零控制面儲存依賴守衛：
  ```bash
  if rg -n "orion-db|orion-logs|sqlx" crates/orion-worker/Cargo.toml; then
    echo "FAIL: forbidden control-plane storage dependency in orion-worker"; exit 1
  else
    rc=$?
    if [ "$rc" -ne 1 ]; then echo "ERROR: rg failed with exit $rc"; exit "$rc"; fi
    echo "OK: zero hits"
  fi
  ```
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-1: 修改 workspace Cargo.toml（刷新 Cargo.lock）`

**Dependencies:** `DEP-01`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/Cargo.toml`、`orion2/crates/orion-worker/Cargo.toml`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/src/main.rs`、`orion2/crates/orion-worker/src/config.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `Cargo.lock`

**Files likely touched:** 同上 7 檔 + `Cargo.lock`（生產檔案 5 檔）

**Docs and compatibility impact:** `N/A：新增內部 workspace 成員與設定型別`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A：無 schema 遷移`

**Security and privacy:** `Inherited；拒絕非法路徑，Debug 脫敏憑證欄位`

**Performance budget:** `啟動解析 O(1)`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-crate-and-core-config; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=DEP-01; writeset=cargo-toml-and-worker-core-config; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-15: 實作 `WorkerConfig` 後端、執行器、端點 URL、上限校驗與 `SUPPORTED_ENV_KEYS` 註冊表

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 補齊 `WorkerConfig::from_env()` / `from_env_map()` 的運行模式與端點校驗：`workspace_backend`（`scorpiofs` 預設／`libra`）、`executor`（`buck2` 預設／`fake`）、`scorpiofs` 與 `buck2-agent` 內網 HTTP(S) 端點 URL 校驗、逾時／分片／容量上限正整數校驗，並於 `config.rs` 匯出權威環境變數註冊表 `SUPPORTED_ENV_KEYS` 且對任何未識別 `ORION_WORKER_*` 鍵名 fail-closed 拒絕。

**Out of scope:** 不實作憑證讀取與簽發（`WK-02`）；不發起任何網路連線。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `crates/orion-worker/src/config.rs` 已實作後端／執行器／端點 URL／上限校驗與 `WorkerConfig::SUPPORTED_ENV_KEYS`（`config` 單元測試 `13 passed, 0 failed`） | `orion2/crates/orion-worker/src/config.rs`、`ADR-WK-01`、`ADR-WK-06`、`WK-01` |

**Acceptance criteria (6 atomic predicates):**

- [x] `ORION_WORKER_WORKSPACE_BACKEND` 僅接受 `scorpiofs`（預設）或 `libra`，未知值 fail-closed。
- [x] `ORION_WORKER_EXECUTOR` 僅接受 `buck2`（預設）或 `fake`，未知值 fail-closed。
- [x] `ORION_WORKER_SCORPIO_ENDPOINT`（預設 `http://scorpiofs:2725`）校驗為無 userinfo／query／fragment 之合法 HTTP(S) URL。
- [x] `ORION_WORKER_BUCK2_AGENT_URL`（預設 `http://buck2:2730`）校驗為無 userinfo／query／fragment 之合法 HTTP(S) URL。
- [x] 各項逾時、分片大小、輸出上限與最小剩餘空間參數均校驗為合法正整數（拒絕 0、負值或超界）。
- [x] 匯出權威常數 `WorkerConfig::SUPPORTED_ENV_KEYS` 涵蓋全部設定與後續註冊鍵，且 `from_env_map()`／`validate_env_keys()` 對任何未識別 `ORION_WORKER_*` 鍵名 fail-closed 拒絕。

**Verification:**

- [x] `cargo test -p orion-worker --lib config::tests::rejects_invalid_backend_executor_and_endpoints -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib config::tests::rejects_unrecognized_worker_env_keys -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib config`（`passed >= 12, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-01`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/config.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 3 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `N/A：尚未暴露部署與 CLI 入口，完整環境變數表由交付部署入口的 WK-11 同卡寫入 docs/operations/worker.md`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；未知模式、未知設定鍵與畸形 URL 一律 fail-closed`

**Performance budget:** `啟動解析 O(1)`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-endpoint-limits-and-registry-config; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=WK-01; writeset=orion-worker-config-endpoints; release=independent; split-from=WK-01; exception=N/A`

---

### Task WK-02: 實作 `CredentialProvider`（JWT 檔輪換、本機測試簽發與效期解析）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作 `CredentialProvider`，支援從 `ORION_WORKER_JWT_FILE` 讀取並追蹤原子輪換之預簽 JWT，以及於 `ORION_WORKER_LOCAL_SIGNING=1` 搭配 `ORION_WORKER_JWT_HMAC_SECRET_FILE`（及 `ORION_JWT_ISSUER`/`ORION_JWT_AUDIENCE`/`ORION_JWT_CURRENT_KEY_ID`）時本機簽發符合 `SERVER_RUNNER_JWT_POLICY` 的短效 HS256 JWT，並解析 `exp`/`nbf`/`sub`/`environment_id` 供 WS 到期重連使用。

**Out of scope:** 不實作 mTLS 或外部憑證代理（`DEFER-WK-03`）；不建立 WS 連線（`WK-03`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `crates/orion-worker/src/auth.rs` 已實作 `CredentialProvider`（`file_atomic_rename_rotation`、`local_hs256_signing_passes_server_policy` 等 `auth` 單元測試 `7 passed, 0 failed`），對齊 `SERVER_RUNNER_JWT_POLICY` | `orion2/crates/orion-worker/src/auth.rs`、`orion2/crates/orion-contracts/src/jwt.rs:45-50` |

**Acceptance criteria (6 atomic predicates):**

- [x] `ORION_WORKER_JWT_FILE` 每次讀取皆依路徑重開以觀察原子 `rename()`，拒絕空檔或大小 `> 16 KiB`。
- [x] `ORION_WORKER_LOCAL_SIGNING=1` 搭配 secret 檔（`>= 32` bytes）時簽發通過 `SERVER_RUNNER_JWT_POLICY` 驗證之短效 JWT（`TTL <= 900s`），並將 `ORION_WORKER_JWT_*`/`ORION_WORKER_LOCAL_SIGNING`/`ORION_JWT_*` 認證鍵納入 `WorkerConfig::SUPPORTED_ENV_KEYS` 驗證。
- [x] 同時設定兩種憑證模式或皆未設定時 fail-closed 拒絕啟動。
- [x] 解析 JWT payload 驗證 `sub == worker_id`、`environment_id` 吻合且未過期，回傳 `ActiveCredential { token, nbf, exp }`。
- [x] 憑證檔遭刪除、清空或已過期時回傳 `CredentialUnavailableOrExpired`。
- [x] `Debug`/`Error` 輸出零 token 或 secret 原文洩露。

**Verification:**

- [x] `cargo test -p orion-worker --lib auth::tests::file_atomic_rename_rotation -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib auth::tests::local_hs256_signing_passes_server_policy -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib auth`（`passed >= 6, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-15`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/auth.rs`、`orion2/crates/orion-worker/src/config.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 3 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Debug/Error 零明文洩露；拒絕過期與跨環境 token`

**Performance budget:** `單次憑證載入/簽發 <= 10ms`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-credential-provider; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=3; scope=M; deps=WK-15; writeset=orion-worker-auth; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-03: 實作 WS 雙路徑解碼（純文字錯誤碼／JSON）、到期重連與退避

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作對接 `orion-server` `GET /v1/workers` 的 WebSocket 客戶端（支援 TLS `wss://` 與 Compose 測試內網 `ws://`），正確區分伺服器純文字錯誤碼幀與 JSON `WsMessage` 幀，實作 `Register`、`Heartbeat`、協議 Ping/Pong、有界指數退避重連與抵達 `renewal_deadline` 時主動斷開舊 WS 以新 token 重連。

**Out of scope:** 不實作任務派發與執行協調（`WK-04`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `crates/orion-worker/src/{ws,tls}.rs` 已實作 Rustls `wss://`（含自訂 CA 雙向驗證測試）＋內網 IP 核驗 `ws://`、64 KiB 幀/訊息限制、6 種純文字錯誤碼與 JSON 雙解碼、Ping/Pong、Heartbeat、`start_managed` 自動退避重連＋`invalid_jwt` 重載憑證、非丟棄 `ActiveManagedSession` watch、亞秒精度與不受滿佇列阻塞之 `renewal_deadline` <=100ms 關閉柵欄（`ws_session` `10 passed, 0 failed`） | `orion2/crates/orion-worker/src/{ws,tls}.rs`、`orion2/crates/orion-worker/tests/ws_session.rs`、`orion2/crates/orion-server/src/ws.rs:284-285,318-347,932-940` |

**Acceptance criteria (6 atomic predicates):**

- [x] 支援 Rustls `wss://`（可選自訂 CA PEM）與 Compose 測試內網 `ws://`，限制單幀與訊息 `<= 64 KiB`。
- [x] 每次連線注入最新 `ActiveCredential` Bearer header 與新 `X-Request-Id`，升級後 5s 內送出通過 `WsMessage::validate()` 之 `Register` 幀。
- [x] 入站文字幀先精確比對 6 種伺服器純文字錯誤碼（`invalid_jwt`/`conflict`/`stale_lease`/`unavailable`/`not_found`/`invalid_request`）轉為 `IncomingFrame::ServerError(code)`，其餘以 `orion_contracts::decode_ws_message` 解碼。
- [x] 週期發送 `Heartbeat` 並回應協議 `Ping`。
- [x] 遇 `conflict`、`unavailable`、HTTP `401`、`invalid_jwt`（先重載憑證）或斷線時執行帶 jitter 的有界指數退避重連。
- [x] 抵達 `renewal_deadline = exp - renewal_margin` 時立即柵欄業務幀、於 `<= 100ms` 內關閉舊 WS 並通知協調層重連。

**Verification:**

- [x] `cargo test -p orion-worker --test ws_session ws_plaintext_error_codes_and_register_conflict -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test ws_session ws_deadline_closes_old_socket_and_reconnects -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test ws_session`（`passed >= 6, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/ws.rs`、`orion2/crates/orion-worker/src/tls.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/ws_session.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 6 檔（生產檔案 3 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；token 不入日誌`

**Performance budget:** `出站緩衝有界，單幀 <= 64 KiB`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-ws-client; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=3; scope=M; deps=WK-02; writeset=orion-worker-ws; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-04: 實作 `TaskCoordinator`、Lease 柵欄、Cancel／到期處理與同卡 CI 接線

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作 `TaskCoordinator` 管理單併發任務生命週期（`Task` → `Ack` → `Output`/`TargetStatus` → `Complete`），強制 `lease_id` 與單調 `sequence`，響應 `WsMessage::Cancel`、`stale_lease`、WS 斷線與 `renewal_deadline`；同卡交付真實 `orion-server` ignored 整合測試並接入 `scripts/ci/` 與 `docs/operations/ci.md`（嚴守 `GC-06`、`ER-14`）。

**Out of scope:** 不實作 `SIGTERM` 進程訊號迴圈（`WK-10`）；不實作真實 `scorpiofs` 或 `buck2` 呼叫（`WK-06`/`WK-09`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `crates/orion-worker/src/coordinator.rs` 已實作 `TaskCoordinator`/`LeaseBoundEmitter`/`FrameSink`/`TaskRunner`（含 `ws.rs` per-lease 出站／寫入中斷柵欄、嚴格 FIFO 不丟棄 `stale_lease`＋高優先級 `ctrl_tx` 飽和斷線即時中斷、generation-stamped `StampedEvent`/`min_live_generation` 防舊世代覆寫、`deliver_connected` 飽和搶佔、真實 socket flush 確認與 `close_session` 實關連線、以及不可拆分 `(generation, ManagedWsEvent)` 單通道 `TaggedManagedWsHandle`）；`coordinator_lifecycle` 非 ignored 19/19、真實 `orion-server` ignored 3/3、`ws_session` 10/10、`validate-workflow.py` 與 `RUN_ID=wk04-verify bash scripts/ci/run-integration.sh`（38 targets、`evidence ok`）全通過 | `orion2/crates/orion-worker/src/coordinator.rs`、`orion2/crates/orion-worker/src/ws.rs`、`orion2/crates/orion-worker/tests/coordinator_lifecycle.rs`、`orion2/scripts/ci/run-integration.sh`、`orion2/docs/operations/ci.md` |

**Acceptance criteria (6 atomic predicates):**

- [x] 收到 `WsMessage::Task` 僅於 `worker_id`/`environment_id` 吻合、空閒且非 `Degraded` 時回送 `Ack(accepted=true)`，否則 `Ack(accepted=false)`。
- [x] 活躍 attempt 強制嚴格單調 `sequence >= 1`、拒絕空 `chunk` 且全部業務幀鎖定當前 `lease_id`。
- [x] 匹配 `lease_id` 的 `WsMessage::Cancel` 立即中止執行且不送 `Complete`；不匹配者忽略。
- [x] 收到純文字 `stale_lease` 或 WS 斷線立即中止執行並捨棄舊 `lease_id`，重連後不補送舊幀。
- [x] 繁忙中抵達 `AuthExpired` 先關閉舊 WS 再清理活躍 attempt（清理失敗轉 `Degraded`），清理完成前不接新 lease。
- [x] 交付 `#[ignore = "requires test infrastructure"]` 真實 `orion-server` 測試 `coordinator_lifecycle` 並同卡接入 `scripts/ci/{run-integration.sh,collect-evidence.sh,check-evidence.sh,validate-workflow.py}`（同步 `docs/operations/ci.md` 屬 ER-06 不計入）。

**Verification:**

- [x] `cargo test -p orion-worker --test coordinator_lifecycle cancel_and_stale_lease_drop_old_frames -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test coordinator_lifecycle`（`passed >= 6, failed = 0`，非 ignored 單元／模擬測試）。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `RUN_ID=wk04-verify bash scripts/ci/run-integration.sh` 退出碼 0（執行 `-- --ignored` `coordinator_lifecycle` `passed >= 3, failed = 0`、`evidence ok` 與清理通過）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 scripts/ci/**`

**Dependencies:** `WK-03`、`DEP-WK-01`、`DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/coordinator.rs`、`orion2/crates/orion-worker/src/ws.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/coordinator_lifecycle.rs`、`orion2/scripts/ci/run-integration.sh`、`orion2/scripts/ci/collect-evidence.sh`、`orion2/scripts/ci/check-evidence.sh`、`orion2/scripts/ci/validate-workflow.py`、`orion2/docs/operations/ci.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 11 檔（生產檔案 7 檔）

**Docs and compatibility impact:** `更新 orion2/docs/operations/ci.md 登記 coordinator_lifecycle`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited`

**Performance budget:** `單併發控制，事件通道上限 256`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-coordinator-and-ci; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=4/8; landing=2; prod-files=6; scope=M; deps=WK-03,DEP-WK-01,DEP-02; writeset=orion-worker-coord-and-ci; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-05: 實作 `WorkspaceManager`（Attempt 隔離目錄、孤兒清理與基本空間檢核）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作輕量 `WorkspaceManager`：管理與 `buck2` 容器同路徑共享之 attempt 工作目錄（`<work_root>/attempts/<attempt_id>`，容器標準掛載點 `/var/lib/orion-worker/attempts`）、未共享給 `buck2` 之私有認證暫存目錄（`<work_root>/auth/<attempt_id>`）與本機快取目錄（`<cache_root>`），為每次任務分配單層合法目錄名 `<attempt_iso>`（符合 `buck2 --isolation-dir`）；確立啟動與退場停止與清理確認門禁：`cleanup_orphans(agent_confirmed)` 與 `cleanup_attempt(attempt_id, agent_stop_and_clean_confirmed)` **唯有在取得 `buck2-agent` 全進程組退出（`ESRCH`）且清理雙目錄成功（`cleanup_ok=true`）之確認（`true`）後方可刪除共享 `<work_root>/attempts/*`**，若未獲確認（`false`，含 `UnconfirmedStop` 與 `CleanupFailedDegraded`）則一律保留共享目錄免於競態或破壞現場並立即轉入 `Degraded` 拒單；開工前透過可注入 `SpaceProbe` 檢查剩餘空間，快取超上限時執行 LRU 淘汰。

**Out of scope:** 不做宿主機 `tmpfs`/`mountinfo` 硬上限驗證（`DEFER-WK-06`）；不呼叫 `scorpiofs` HTTP（`WK-06`/`WK-16`）；`buck2` 容器內 `<state_root>/<attempt_iso>` 與 `<cwd>/buck-out/<attempt_iso>` 即建即刪由 `buck2-agent`（`WK-09`/`WK-36`）負責。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `crates/orion-worker/src/workspace.rs` 已實作 `WorkspaceManager`（`.worker_instance.lock` 非阻塞 `EWOULDBLOCK`＋`.worker_recovery.lock` `flock`、原子 `fsync+rename` `.worker_dirty_workspaces.json`、`cleanup_orphans`/`cleanup_attempt` 未確認保留轉 `Degraded`、`verify_and_clear_dirty_state(agent_reconcile_clean, scorpio_clean)`、路徑正規化＋`symlink`/canonical 防逃逸＋`<attempt_iso>`、`SpaceProbe`/`StatvfsSpaceProbe` 與真 LRU 快取淘汰）；`--lib workspace` 4/4、`--test workspace_manager` 15/15、`fmt`/`clippy` 全通過 | `orion2/crates/orion-worker/src/workspace.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/workspace_manager.rs` |

**Acceptance criteria (7 atomic predicates):**

- [x] 啟動時（由常駐 `orion-worker run` 持終身 `.worker_instance.lock` 並於 `<work_root>/auth/.worker_recovery.lock` `flock` 保護下）讀取 `.worker_dirty_workspaces.json`（損壞／缺欄位 JSON 一律轉 `Degraded` 且不刪工作區）；`cleanup_orphans(agent_confirmed)` 僅在 `agent_confirmed == true` 且無殘留髒記錄時清除 `<work_root>/attempts/*` 與 `<work_root>/auth/<attempt_id>`（永遠保留控制檔 `.boot_epoch`、`.boot_epoch.lock`、`.worker_dirty_workspaces.json`、`.worker_instance.lock` 與 `.worker_recovery.lock`）。
- [x] 若 `agent_confirmed == false`（或 `cleanup_attempt(attempt_id, false)` 表示 `UnconfirmedStop` 或 `CleanupFailedDegraded`），以 `fsync`＋原子 `rename` 持久化寫入 `<work_root>/auth/.worker_dirty_workspaces.json`（含 `attempt_id`、`backend` 與保留原因）、絕不刪除共享 `<work_root>/attempts` 目錄並轉入 `Degraded` 拒單；重啟啟動讀到此檔時亦繼續保留現場並維持 `Degraded`。
- [x] 提供跨進程互斥恢復方法 `verify_and_clear_dirty_state(agent_reconcile_clean: bool, scorpio_clean: bool)`：先以 `flock(LOCK_EX | LOCK_NB)` 搶佔 `.worker_instance.lock`（**若常駐 Worker 仍在線則 `EWOULDBLOCK` fail-closed 拒絕清除！**）再持 `.worker_recovery.lock`，驗證 **`agent_reconcile_clean == true`**、`.worker_dirty_workspaces.json` 完整無損、且 `/attempts` 與 `scorpio_clean == true` 皆清空後方移除標記（任一未達標一律保留並回錯）。
- [x] Attempt 目錄分配（共享 `<work_root>/attempts/<attempt_id>/src` 與私有 `<work_root>/auth/<attempt_id>`）經路徑正規化拒絕 `..` 與逃逸路徑，並產生單層合法隔離名 `<attempt_iso>`（`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`）。
- [x] 開工前透過可注入 `SpaceProbe` 驗證剩餘空間 `>= min_free_bytes`，不足即 fail-closed 拒絕開工。
- [x] `<cache_root>` 超出 `max_cache_bytes` 時執行 LRU 淘汰。
- [x] 僅在傳入 `agent_stop_and_clean_confirmed = true` 後方由 `WorkspaceManager` 刪除 `<work_root>/attempts/<attempt_id>` 與 `<work_root>/auth/<attempt_id>`，任何檔案刪除失敗皆持久化記錄 `.worker_dirty_workspaces.json` 並轉入 `Degraded` 拒單。

**Verification:**

- [x] `cargo test -p orion-worker --test workspace_manager`（`passed >= 10, failed = 0`，覆蓋停止確認孤兒清理、未確認保留轉 `Degraded`、在線 `.worker_instance.lock` `EWOULDBLOCK`／損壞記錄／agent 未確認清污／殘留 `/attempts` 拒絕清除與恢復順序、路徑逃逸、空間不足、LRU 與刪除失敗轉 `Degraded`）。
- [x] `cargo test -p orion-worker --lib workspace`（`passed >= 3, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-04`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/workspace.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/workspace_manager.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；未確認停止不刪共享目錄並 fail-closed 轉 Degraded`

**Performance budget:** `單次空間檢核與目錄建立 <= 10ms`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-workspace-manager; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=1; prod-files=2; scope=S; deps=WK-04; writeset=orion-worker-workspace; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-06: 實作 `ScorpioWorkspaceProvider` 核心 HTTP 客戶端、`view_id`、建立與 `500 SNAPSHOT_ERROR` 清理

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `crates/orion-worker` 實作 1:1 獨佔 `scorpiofs` CoW 供應器 `src/scorpio.rs` 核心建立路徑：對接 `scorpiofs` 容器 `/health` 與 `/v3/workspaces` HTTP API（禁 redirect、零變更重試、`4 MiB` 響應上限、60s 逾時），實作 `derive_mst2_view_id(commit_sha)`、`create_workspace()` 固定 `view_id` 掛載校驗，以及於獨佔互斥鎖內遇確定性非 2xx（含 `500 SNAPSHOT_ERROR`）fail-closed 並清理新增之 `Failed` 條目。

**Out of scope:** 不實作模糊建立逾時 fail-closed 清理、`destroy` 轉 `Degraded`、並發互斥回歸與重啟磁碟掃描恢復（`WK-16`）；不修改 `../scorpiofs` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs` `v0.4.1` 實作 `POST/GET /v3/workspaces`、`POST /{id}/destroy`、`GET /health`；`SnapshotError` 回 HTTP `500` `code="SNAPSHOT_ERROR"` 並留存 `MountState::Failed` | `../scorpiofs/src/workspace/http.rs:14-56`、`../scorpiofs/src/workspace/types.rs:7-61,150-154`、`../scorpiofs/src/workspace/service.rs:383-391` |
| `mega2` `SnapshotView::from_commit` 計算 `view_id = sha256("mega.mst2.namespaceview\0" || commit_oid_bytes)` | `../mega2/src/ceres/snapshot/view.rs:18-30` |
| `crates/orion-worker/src/scorpio.rs` 已實作 `derive_mst2_view_id`、`ScorpioWorkspaceProvider`（禁 redirect、零變更重試、4 MiB 流式響應上限、60s 逾時、獨佔互斥鎖、固定 `view_id` 契約與掛載路徑驗證、`500 SNAPSHOT_ERROR` 差集清理新增 `Failed` 條目）；`--test scorpio_workspace` 6/6、`fmt`/`clippy` 全通過 | `orion2/crates/orion-worker/src/scorpio.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/scorpio_workspace.rs` |

**Acceptance criteria (6 atomic predicates):**

- [x] `derive_mst2_view_id(commit_sha)` 對文字 commit OID 位元組精確計算 `sha256("mega.mst2.namespaceview\0" || commit_oid_bytes)`（格式 `sha256:<64位小寫hex>`）。
- [x] `buck2` 模式遇 `source = None` fail-closed 回報 `missing_source_ref`。
- [x] HTTP 客戶端禁止 redirect、零變更重試、強制響應 `<= 4 MiB` 與單次逾時 60s，支援 `GET /health`、`GET /v3/workspaces`、`POST /v3/workspaces` 與 `POST /v3/workspaces/{id}/destroy`。
- [x] `create_workspace()` 在獨佔控制互斥鎖內送出固定 `{"kind":"view","view_id":...}`、`scope`、`delivery: "full"`、`upper_policy: "private"`，並驗證 `mount_state == "mounted"`、`metadata_ready == true` 與 `mountpoint` 位於 `<scorpio_store_root>/workspaces-v3/<workspace_id>/mount`。
- [x] `POST /v3/workspaces` 遇確定性非 2xx（含 `500` `{"code":"SNAPSHOT_ERROR",...}`）一律 fail-closed 絕不退回 `{"kind":"latest"}`，並於同一獨佔互斥鎖內對較建立前快照新增之 `Failed` 條目呼叫 `destroy(discard_dirty=true)`。
- [x] 同卡 mock 整合測試 `tests/scorpio_workspace.rs` 覆蓋 `view_id`、redirect／超上限拒絕、建立契約驗證與 `500 SNAPSHOT_ERROR` 回收。

**Verification:**

- [x] `cargo test -p orion-worker --test scorpio_workspace view_id_and_http_guards -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test scorpio_workspace`（`passed >= 5, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-05`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/scorpio.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/scorpio_workspace.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `禁 redirect 與變更重試；嚴格鎖定 view_id 絕不退回 latest`

**Performance budget:** `HTTP 逾時 60s，響應上限 4 MiB`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-scorpio-create-and-guards; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=1; prod-files=2; scope=M; deps=WK-05; writeset=orion-worker-scorpio-core; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-16: 實作 `ScorpioWorkspaceProvider` 獨佔鎖序列化、銷毀、總時限模糊 `Degraded` 與重啟磁碟恢復

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 補齊 `ScorpioWorkspaceProvider` 嚴格符合 `scorpiofs` 真實 `runtime.lock()` 鎖語義的完整故障與重啟恢復協議：以單一 `tokio::sync::Mutex<()>` 序列化該 1:1 獨佔 `scorpiofs` 實例的全部控制操作（消除快照差誤刪風險）；實作 `destroy_workspace()`（`204`/`404`、失敗轉 `Degraded`）；遇 `POST /v3/workspaces` 模糊結果（客戶端逾時／連線重設／EOF）時以單一總時限（30s）約束每次 `list`/`destroy` HTTP 請求做盡力清理，且一律 fail-closed 轉入 `Degraded`（涵蓋 `list` 被 `prepare()` 鎖阻塞超時與延遲插入前空清單兩種真實競態）；並於 `reconcile_startup()` 依序完成 API 清理與 `<scorpio_store_root>/workspaces-v3/` 磁碟殘留掃描。

**Out of scope:** 不做宿主機反偽造 `mountinfo` 卸載代理（`DEFER-WK-08`）；不修改 `../scorpiofs` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs` `create()` 全程持有 `workspace.runtime.lock()`，`list()` 逐一嘗試鎖定同一鎖（導致準備期阻塞）；`WorkspaceStatus` 無客戶端關聯 ID；`entries` 重啟清空且 `shutdown_cleanup()` 保留 dirty `upper` | `../scorpiofs/src/workspace/service.rs:159-167,360-395,658-671,951-965`、`../scorpiofs/src/workspace/types.rs:113-126` |
| `crates/orion-worker/src/scorpio.rs` 已補齊單一 `control_lock` 全序列化、`destroy_workspace`/`release_workspace(_, false)` 強制持久化寫入 `.worker_dirty_workspaces.json` 並轉 `Degraded`、模糊建立單一 `reconcile_deadline`（預設 30s）約束 `min(http_timeout, remaining)` 盡力清理並一律轉 `Degraded`、失敗清理孤兒轉 `Degraded`、`reconcile_startup` 檢查持久髒標記／API 銷毀／磁碟掃描（非 `NotFound` 皆降級）與 `statfs` `0x65735546`/`ENOTCONN` 偵測；`--test scorpio_reconcile` 8/8、`--test scorpio_workspace` 6/6、`fmt`/`clippy` 全通過 | `orion2/crates/orion-worker/src/scorpio.rs`、`orion2/crates/orion-worker/tests/scorpio_reconcile.rs` |

**Acceptance criteria (7 atomic predicates):**

- [x] `ScorpioWorkspaceProvider` 以單一 `tokio::sync::Mutex<()>` 序列化其 1:1 獨佔 `scorpiofs` 實例的全部 `reconcile_startup`、`create_workspace`、`destroy_workspace` 與失敗清理呼叫，杜絕並發快照差誤刪活體工作區。
- [x] 實作 `destroy_workspace()`（接受 HTTP `204`/`404`，其他錯誤持久化寫入髒狀態並轉 `Degraded`）與 `release_workspace(workspace_id, agent_stop_and_clean_confirmed)`：當 `agent_stop_and_clean_confirmed == false`（涵蓋 `UnconfirmedStop` 與 `CleanupFailedDegraded`）時持久化記錄至 `.worker_dirty_workspaces.json`、跳過呼叫 `/destroy`、保留該 `scorpiofs` 工作區並轉 `Degraded` 拒單。
- [x] `POST /v3/workspaces` 遇模糊結果（逾時、連線重設或 EOF）時，以單一總時限 `reconcile_deadline`（預設 30s）約束每次 `GET /v3/workspaces` 與 `POST /v3/workspaces/{id}/destroy` 的單次 HTTP 超時（`min(http_timeout, remaining)`）執行盡力清理，且不論清理到條目、阻塞超時或讀到空陣列，一律 fail-closed 轉入 `Degraded` 拒接新任務直至重啟靜止。
- [x] `reconcile_startup(agent_confirmed, dirty_marker)` 在 `agent_confirmed == false` 或私有持久髒狀態檔（`<work_root>/auth/.worker_dirty_workspaces.json`）仍存未解決 `scorpiofs` 記錄時，不呼叫 `destroy`、不刪除磁碟目錄，直接 fail-closed 維持 `Degraded` 跨重啟拒接新單（直至執行 `--verify-clean` 驗證清空）。
- [x] `reconcile_startup(true)` 在獨佔互斥鎖內先對 `GET /v3/workspaces` 全部 API 可見條目執行 `destroy(discard_dirty=true)`。
- [x] `reconcile_startup(true)` 隨後掃描 `<scorpio_store_root>/workspaces-v3/`：自動清除未掛載殘留目錄；若偵測到活體或失效 FUSE 掛載點（`statfs` `0x65735546` 或 `ENOTCONN`），fail-closed 轉入 `Degraded` 阻止接單。
- [x] 同卡測試 `tests/scorpio_reconcile.rs` 覆蓋阻塞 `list` 受總時限約束、連線重設後延遲插入一律轉 `Degraded`、並發建立互斥序列化、`release_workspace(_, false)` 持久化記錄並於跨重啟 `reconcile_startup(true)` 時仍保留現場且維持 `Degraded`、`reconcile_startup(false)` 保留現場，以及 `scorpiofs` 重啟後磁碟殘留／失效掛載偵測。

**Verification:**

- [x] `cargo test -p orion-worker --test scorpio_reconcile ambiguous_create_bounds_blocked_list_and_degrades -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test scorpio_reconcile concurrent_calls_serialize_without_destroying_live_workspace -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test scorpio_reconcile`（`passed >= 6, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-06`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/scorpio.rs`、`orion2/crates/orion-worker/tests/scorpio_reconcile.rs`、`orion2/crates/orion-worker/tests/scorpio_workspace.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `獨佔鎖防跨任務誤刪；模糊建立與殘留掛載一律 fail-closed 轉 Degraded`

**Performance budget:** `模糊清理總時限 30s，約束每次子請求超時`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-scorpio-reconcile-and-recovery; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=WK-06; writeset=orion-worker-scorpio-reconcile; release=independent; split-from=WK-06; exception=N/A`

---

### Task WK-07: 實作可選 `LibraFetcher`（`ORION_WORKER_WORKSPACE_BACKEND=libra`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作顯式可選之 `LibraFetcher`（`src/libra.rs`，於 `ORION_WORKER_WORKSPACE_BACKEND=libra` 啟用），供尚未發布 MST/2 視圖的獨立倉庫或 CL commit 使用，全程以參數陣列、隔離環境 `LIBRA_NO_HOOKS=1`、stdin `libra auth login --with-token` 與兩段 commit 檢出執行。

**Out of scope:** 不作為預設工作區後端（預設為 `scorpiofs`）；不實作 `ArtifactUploader`（`WK-17`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `libra` 支援 `init --vault false`、`auth login --with-token`、`fetch --depth 1`、`switch --detach`、`rev-parse --verify`、`LIBRA_NO_HOOKS=1` | `../libra/src/command/init.rs:45`、`../libra/src/command/auth.rs:22,280`、`../libra/src/internal/repo_hooks.rs:27` |
| `crates/orion-worker/src/libra.rs` 已實作 `LibraFetcher` 與 `CancellationToken`（受信任 `ORION_WORKER_MEGA2_BASE_URL`＋`repo_path` 嚴格組合、`source=None` 回 `missing_source_ref`、參數陣列、`env_clear()` 最小白名單＋`LIBRA_NO_HOOKS=1`、私有 `<work_root>/auth/<attempt_id>` 隔離與 RAII 用畢即刪、非同步 `<= 16 KiB` token 讀檔＋stdin `auth login --with-token` 脫敏、兩段 `fetch --depth 1`→`rev-parse --verify`→完整 `fetch`→`switch --detach` 驗 `HEAD == commit_sha`、`commit_not_found` 及全程含讀檔／輸出排空之 120s 單一總逾時與進程組終止）；`--lib libra` 2/2、`--test libra_fetch` 6/6、`fmt`/`clippy` 全通過 | `orion2/crates/orion-worker/src/libra.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/libra_fetch.rs` |

**Acceptance criteria (6 atomic predicates):**

- [x] 僅由受信任 `ORION_WORKER_MEGA2_BASE_URL` 與經校驗之 `source.repo_path`（禁 `@`/`?`/空白/`..`）組合遠端 URL，遇 `source = None` 回報 `missing_source_ref`。
- [x] 所有 `libra` 子行程均使用參數陣列、`LIBRA_NO_HOOKS=1`、將工作區檢出至共享 `<work_root>/attempts/<attempt_id>/src`，並將隔離 `HOME`/`XDG_CONFIG_HOME`/`LIBRA_CONFIG_GLOBAL_DB` 置於未共享之私有 `<work_root>/auth/<attempt_id>`（`GC-WK-02`）。
- [x] 認證透過 stdin 執行 `libra auth login --host <host> --username <user> --with-token` 並於檢出結束後立即刪除私有暫存認證目錄 `<work_root>/auth/<attempt_id>`。
- [x] 執行兩段拉取（`fetch origin <ref> --depth 1` → `rev-parse --verify` → 缺失時回退完整 `fetch` 再驗證 → `switch --detach` 驗 `HEAD == commit_sha`），目標缺失時回報 `commit_not_found`。
- [x] 全程響應 `CancellationToken` 與 120s 逾時。
- [x] 同卡整合測試 `tests/libra_fetch.rs` 覆蓋 tip／舊 commit 檢出、認證隔離、`LIBRA_NO_HOOKS=1`、缺失 commit 拒絕與取消中斷。

**Verification:**

- [x] `cargo test -p orion-worker --test libra_fetch`（`passed >= 5, failed = 0`）。
- [x] `cargo test -p orion-worker --lib libra`（`passed >= 2, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-16`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/libra.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/libra_fetch.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `零 shell 拼接；LIBRA_NO_HOOKS=1；認證暫存目錄用畢即刪；token 不入日誌`

**Performance budget:** `libra fetch 逾時 120s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-optional-libra-fetcher; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=1; prod-files=2; scope=M; deps=WK-16; writeset=orion-worker-libra; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-17: 實作可選 `mega2` `ArtifactUploader`

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作預設關閉（`ORION_WORKER_UPLOAD_ARTIFACTS=false`）的 `ArtifactUploader`（`src/artifacts.rs`），顯式啟用時於建置後上傳最小建置摘要 JSON 至受信任 `ORION_WORKER_MEGA2_BASE_URL` 的 Artifacts API，且任何失敗皆容錯不阻塞工作區清理。

**Out of scope:** 不修改 `mega2` 端點；不於預設路徑發起任何出站請求。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega2` 提供 `/api/v1/repos/{repo}/artifacts/{batch,commit}` | `orion2/docs/plan/plan-20261119-mega-integration.md:46` |

**Acceptance criteria (5 atomic predicates):**

- [x] `ORION_WORKER_UPLOAD_ARTIFACTS` 預設為 `false`，關閉時零出站 HTTP 請求。
- [x] 啟用時僅向受信任 `ORION_WORKER_MEGA2_BASE_URL` 發送 `batch` 與 `commit` 請求（禁 redirect、10s 逾時、payload `<= 1 MiB`）。
- [x] 認證 Bearer token 絕不出現在 `Debug`/`Error` 或結構化日誌中。
- [x] 遇 HTTP 5xx、4xx 或逾時一律記錄脫敏告警並正常返回，不中斷後續工作區清理。
- [x] 同卡測試 `tests/artifact_upload.rs` 覆蓋預設關閉、啟用成功、500／逾時容錯與 token 脫敏。

**Verification:**

- [x] `cargo test -p orion-worker --test artifact_upload`（`passed >= 4, failed = 0`）。
- [x] `cargo test -p orion-worker --lib artifacts`（`passed >= 2, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-07`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/artifacts.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/artifact_upload.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `預設關閉；禁 redirect；token 不入日誌`

**Performance budget:** `artifact 上傳逾時 10s、上限 1 MiB`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-optional-artifact-uploader; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=2; scope=M; deps=WK-07; writeset=orion-worker-artifacts; release=independent; split-from=WK-07; exception=N/A`

---

### Task WK-08: 抽象 `BuildExecutor`、`FakeBuck2Executor`、實 server SSE 全鏈路與同卡 CI 接線

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 定義 `BuildExecutor` async trait 與事件模型，實作確定性 `FakeBuck2Executor` 並將其與 `TaskCoordinator`、`WorkspaceManager` 接線；同卡交付真實 `orion-server` + PG + RustFS 的 Fake Buck2 全鏈路（含 SSE `Last-Event-ID` 續傳）整合測試並接入 `scripts/ci/` 與 `docs/operations/ci.md`（嚴守 `GC-06`、`ER-14`）。

**Out of scope:** 不實作常駐 `buck2` 容器代理與真實 `buck2` 呼叫（`WK-09`、`WK-18`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `PT-05` 完成判據要求「fake Buck2 下完成 register → task → output → completion」 | `orion2/docs/plan/plan-long.md:156` |

**Acceptance criteria (7 atomic predicates):**

- [x] 定義 `BuildExecutor` async trait（含 `execute`、`reconcile_startup` 預設 `Ok(())` 與 `ExecutionOutcome`／`ExecError::{UnconfirmedStop, CleanupFailedDegraded}` 明確區分未確認停止與進程已退但清理失敗）。
- [x] `FakeBuck2Executor` 僅於顯式 `ORION_WORKER_EXECUTOR=fake` 啟用（禁止靜默降級），依 `targets` 確定性發出合法 `TargetProgress` 與非空分片日誌。
- [x] `FakeBuck2Executor` 響應 `CancellationToken` 與逾時，於 `<= 50ms` 停止輸出並回傳 `cancelled = true`。
- [x] 完成 `TaskCoordinator` 與 `WorkspaceManager` 正常及已確認停止之執行與清理接線（傳入 `agent_stop_confirmed = true`）。
- [x] 協調器無論遇 `ExecError::UnconfirmedStop` 或 `ExecError::CleanupFailedDegraded`，一律跳過刪除共享工作區（對 `ScorpioWorkspaceProvider` 與 `WorkspaceManager` 均傳入確認 `false`／不呼叫銷毀）、拒絕送出 `Complete(success=true)`（回報失敗）並立即轉入 `Degraded` 拒單。
- [x] 在 `tests/fake_buck2_flow.rs` 交付非 ignored 接線測試（`>= 6` 項，分別驗證 `UnconfirmedStop` 與 `CleanupFailedDegraded` 在 `ScorpioWorkspaceProvider` 及 `WorkspaceManager` 兩種工作區後端均保留工作區、拒絕 `Complete(success=true)` 並轉 `Degraded`）與 `#[ignore = "requires test infrastructure"]` 真實 `orion-server` 測試 `fake_buck2_real_server_sse_replay`（覆蓋 `Register → Task → Ack → TargetStatus/Output → SSE Last-Event-ID 續傳 → Complete → 清理`）。
- [x] 同卡將 `fake_buck2_real_server_sse_replay` 接入 `scripts/ci/{run-integration.sh,collect-evidence.sh,check-evidence.sh,validate-workflow.py}`（同步 `docs/operations/ci.md` 屬 ER-06 不計入）。

**Verification:**

- [x] `cargo test -p orion-worker --test fake_buck2_flow`（非 ignored 測試 `passed >= 6, failed = 0`）。
- [x] `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` 退出碼 0。
- [x] `RUN_ID=wk08-verify bash scripts/ci/run-integration.sh` 退出碼 0（執行 `-- --ignored` `fake_buck2_real_server_sse_replay` `passed >= 1, failed = 0`、`evidence ok` 與清理通過）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-4: 更新 scripts/ci/**`

**Dependencies:** `WK-17`、`DEP-02`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/executor/mod.rs`、`orion2/crates/orion-worker/src/executor/fake.rs`、`orion2/crates/orion-worker/src/coordinator.rs`、`orion2/crates/orion-worker/src/workspace.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/fake_buck2_flow.rs`、`orion2/scripts/ci/run-integration.sh`、`orion2/scripts/ci/collect-evidence.sh`、`orion2/scripts/ci/check-evidence.sh`、`orion2/scripts/ci/validate-workflow.py`、`orion2/docs/operations/ci.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 13 檔（生產檔案 9 檔）

**Docs and compatibility impact:** `更新 orion2/docs/operations/ci.md 登記 fake_buck2_flow`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `禁止生產預設值靜默降級到 FakeBuck2Executor`

**Performance budget:** `事件通道有界，零無界記憶體緩衝`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fake-executor-and-ci; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=2; prod-files=9; scope=M; deps=WK-17,DEP-02; writeset=orion-worker-fake-and-ci; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-09: 實作常駐 `buck2` 容器核心代理（`/health`、`/v1/exec`、全組停止、退場雙刪與清理失敗 `AgentDegraded`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作常駐 `buck2` 容器內網執行服務（`src/executor/buck2_agent.rs`）完整核心執行與退場清理失敗處理契約：實施雙重 target 與單層 `attempt_iso` 校驗、啟動清空 `<state_root>/*` 孤兒目錄（失敗轉 `AgentDegraded`）、提供 `GET /health` 與 `POST /v1/exec`（啟用 `PR_SET_CHILD_SUBREAPER` 與獨立進程組 `setpgid` ＋ 專屬 `HOME=<state_root>/<attempt_iso>`），於退場確認整個進程組已停止（`waitpid`＋`kill(-pgid, 0) == ESRCH`）後方刪除 `<cwd>/buck-out/<attempt_iso>` 與 `<state_root>/<attempt_iso>`，並同卡實作且測試任一目錄刪除失敗即強制發出 `exit { success: false, cleanup_ok: false }` 且永久轉入 `AgentDegraded`（符合 `G-02` 同卡完整交付）。

**Out of scope:** 不實作 `POST /v1/exec/{id}/cancel`、`POST /v1/reconcile` 與 `/v1/exec` 之 `(session_id, agent_epoch)` 世代對帳柵欄（由 `WK-36` 補齊；在此前尚未接入 `RemoteBuck2Executor` `WK-18` 或主進程 `WK-10`）；不實作 `OutputChunker` 64 MiB 排空（`WK-18`）或宿主機安全沙箱（`DEFER-WK-08`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion_contracts::ids::validate_target` 僅檢查 `//`、`..`、`\`、`\0` 與長度 `<= 256` | `orion2/crates/orion-contracts/src/ids.rs:41-62` |
| 實測 `buck2 2026-10-31` 要求 `--isolation-dir` 為單層目錄名，寫入 `<cwd>/buck-out/<name>` 與 `$HOME/.buck/buckd/...`；退場清理必須同卡覆蓋清理失敗顯式終態 | `ADR-WK-04`、本機 `buck2` 實測、`G-02` |

**Acceptance criteria (7 atomic predicates):**

- [x] 每個 target 同時通過 `orion_contracts::ids::validate_target` 與 `validate_worker_target`（額外拒絕所有 ASCII 控制字元 `0x00..=0x1F`/`0x7F`、前後空白與 `-` 開頭旗標注入）。
- [x] `attempt_iso` 嚴格校驗為單層合法目錄名（`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`），拒絕含 `/`、`..` 或控制字元之任何路徑。
- [x] 啟動實施**鎖前孵化（`PreLockSpawner`）無繼承契約**：**先於開啟 `<state_root>/.agent_instance.lock`** 透過 `socketpair(SOCK_SEQPACKET | SOCK_CLOEXEC)` 孵化常駐 `spawner`（清空 FD 至僅 `{0,1,2,sock_c}` 並寫回 `'R'` 就緒），**收到 `'R'` 後始開啟 `.agent_instance.lock`（`O_CLOEXEC`＋`flock(LOCK_EX | LOCK_NB)`，取鎖失敗回收 `spawner` 退出；`.recovery.lock` 與 daemon FD 皆設 `O_CLOEXEC`）**；啟用 `PR_SET_CHILD_SUBREAPER`，僅於開機轉換 `.agent_degraded.json`／前次遺留 `.inflight_execs/*`（`503`），潔淨時清 `<state_root>/*`。
- [x] `POST /v1/exec` 嚴守**四角色 FD 所有權關閉與兩階段過繼／PGID 顯式握手契約**：agent 傳 `(go_r, err_w, rdy_w, out_w, eo_w)` 後不論成敗即關 5 隻副本；`spawner` 必須以 **`recvmsg(..., MSG_CMSG_CLOEXEC)`** 接收並確保設妥 `FD_CLOEXEC`，`fork(M)` 後即關 5 隻副本並待 `waitpid(M, 0)` 回收完 `M` 始回報 `child_pid`；`M` `fork(child)` 關請求 FD 寫 `pid_pipe`（測試專用 **`test_m_pre_exit_gate = (mn_w, mr_r)`** 依同規於 `agent`/`spawner` 成敗即關、`child` `fork` 返回即刻關閉，僅 `M` 於寫 `pid_pipe` 後 `_exit(0)` 前通報 `(m_pid, child_pid)` 並阻塞等 `'R'`／EOF 即關並 `_exit(0)`）；`child` 顯式設定／驗證 `FD_CLOEXEC` 並僅留 `{0,1,2,go_r,err_w,rdy_w}`（`test_pre_setpgid_gate` 於 `setpgid(0, 0)` 前寫 `'B'` 阻塞等放行／EOF），正常設 `setpgid(0, 0)` 寫 `'P'` 關 `rdy_w` 後讀 `go_r`。agent 收齊 **`spawner` 回報、`rdy_r` `'P'` 及 `/proc/<pid>/stat` (`ppid==agent_pid && pgrp==pid`)** 方入 `WaitingGate`；握手前嚴禁判 `ESRCH`，完成握手落盤 `running` 後寫 `'G'` 觸發 `chdir`＋`execve`。
- [x] 建置退場回收並驗 `waitpid(-pgid)`＋`kill(-pgid, 0) == ESRCH`（失敗寫 `.agent_degraded.json`）後雙刪方移 `.inflight_execs` 並發 `exit { success, cleanup_ok: true }`（附單元測試覆蓋 **`SCM_RIGHTS` 接收端 `FD_CLOEXEC` 驗證與 `execve` 後有界 EOF**、`SIGSTOP` child＋`SIGKILL` agent 立即無鎖重啟，以及**不呼叫 `/cancel`／`/v1/reconcile` 端點之核心雙屏障與內部握手逾時降級測試**：確認 `test_m_pre_exit_gate` 暫停 `M`（停於 `ReservedSpawning`）與 `test_pre_setpgid_gate` 斷言 `pgrp != child_pid`／無 `'P'` 後放行 `M` 入 `HandshakePending` 並確認 `'T'` 停止態時，核心執行器內部 `handshake_timeout` 與內部取消路徑絕不誤判 `ESRCH`、關閉 `go_w`、持久化 `.agent_degraded.json` 且保留現場；端點級請求測試歸 `WK-36`）。
- [x] 若退場刪除 `<cwd>/buck-out/<attempt_iso>` 失敗，agent 仍強制持久化寫入 `<state_root>/.agent_degraded.json`（記錄失敗與保留路徑）、發出 `exit { success: false, cleanup_ok: false, cleanup_error }` 並轉入跨重啟持久之 `AgentDegraded`（獨立單元測試驗證重建 agent 後仍回 `503`）。
- [x] 若退場刪除 `<state_root>/<attempt_iso>` 失敗（即使建置退出碼為 0），agent 仍強制持久化寫入 `<state_root>/.agent_degraded.json`、發出 `exit { success: false, cleanup_ok: false, cleanup_error }` 並轉入跨重啟持久之 `AgentDegraded`（獨立單元測試驗證重建 agent 後仍回 `503`）。

**Verification:**

- [x] `cargo test -p orion-worker --lib executor::buck2_agent::tests::rejects_control_chars_flag_injection_and_path_iso -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib executor::buck2_agent::tests::fork_go_pipe_exec_barriers_eof_and_startup_conversion -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib executor::buck2_agent::tests::cleanup_failure_emits_explicit_failure_and_degrades_for_each_dir -- --exact`（`passed = 1`）與 `cargo test -p orion-worker --lib executor::buck2_agent`（`passed >= 16, failed = 0`，含 `test_m_pre_exit_gate`/`test_pre_setpgid_gate` 核心屏障、內部握手逾時降級、有界 EOF 與 `SIGSTOP`/`SIGKILL` 重啟取鎖測試）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-08`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/executor/buck2_agent.rs`、`orion2/crates/orion-worker/src/executor/mod.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `雙重 target 防注入；單層 isolation-dir 校驗；零 shell 拼接；雙目錄清理失敗同卡強制 AgentDegraded`

**Performance budget:** `全組停妥確認與退場清理於送出終態 exit 前完成`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-buck2-agent-core; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=1; prod-files=2; scope=M; deps=WK-08; writeset=orion-worker-buck2-agent; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-36: 實作 `buck2-agent` 全進程組取消、`/v1/reconcile` 原子對帳與 `(session_id, agent_epoch)` 世代柵欄

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `src/executor/buck2_agent.rs` 補齊跨容器全組停止確認、抗遲來/重試/重放 `reconcile` 的持久單調所有權柵欄、常駐熱恢復端點與 `spawning`/`running` 可驗證清理契約：實作 `confirm_pgid_stopped(pgid)`、`POST /v1/exec/{exec_id}/cancel`、`POST /v1/reconcile { worker_boot_seq, session_id, reconcile_seq }`（`admission_mutex`＋`.reconcile_owner.json`）、常駐熱恢復端點 **`POST /v1/recover/clear-degraded`**（於同一 `admission_mutex` 內驗證清污並同步重置記憶體降級狀態使 `/health` 立即 `200` 且 `/reconcile` `200 clean`），以及離線互斥 `.agent_instance.lock` 輔助函數 `verify_clean_and_clear_degraded(state_root)`（含合法 `spawning` 四要素恢復與損壞/無 `pgid` `running` fail-closed）。

**Out of scope:** 不實作 `OutputChunker` 與 `RemoteBuck2Executor` 客戶端（`WK-18`）；不變更 `orion-worker` CLI 入口組裝（`WK-10`/`WK-38`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 僅憑抵達順序鎖定 `/v1/reconcile` 無法阻止新世代已上線後補達的舊 `/v1/reconcile` 推翻新世代；若 `.agent_degraded.json` 不持久化並在 `/v1/reconcile` 拒絕 `clean`，agent 重啟後將抹平失敗事實 | `ADR-WK-04`、`WK-09` |

**Acceptance criteria (7 atomic predicates):**

- [x] 實作 `confirm_pgid_stopped(pgid)`：配合 `PR_SET_CHILD_SUBREAPER` 向 `-pgid` 發出 `SIGTERM`（3s 後 `SIGKILL`），循環回收 `waitpid(-pgid, WNOHANG)` 至 `ECHILD` 並驗證 **`kill(-pgid, 0)` 回傳 `ESRCH`**；逾時未獲 `ESRCH` 一律持久化寫入 `.agent_degraded.json` 並轉 `AgentDegraded`。
- [x] `POST /v1/exec/{exec_id}/cancel` 必須通過 `confirm_pgid_stopped(pgid)`、雙目錄清理與清除 `.inflight_execs/<exec_id>.json` 後方回傳 `200`（未停妥或清理失敗持久化 `.agent_degraded.json` 並回 `500`，快取終態結果供查詢）。
- [x] 建立受單一 `admission_mutex` 保護且持久化至 `<state_root>/.reconcile_owner.json` 之單調所有權柵欄：`/v1/reconcile` **第一步即校驗單調所有權**，拒絕 `worker_boot_seq < owner_boot_seq`（`409 STALE_RECONCILE_EPOCH`）、同 `boot_seq` 異 `session_id`（`409 CONFLICT_WORKER_SESSION`）及同 `(boot_seq, session_id)` 之 `reconcile_seq <= owner_reconcile_seq`（`409 REPLAYED_RECONCILE`），**即使新世代正在進行建置亦保證舊請求必獲 `409` 且不干擾新建置**；`/v1/exec` 拒絕不符 `(owner_session_id, agent_epoch)`（`409 STALE_WORKER_SESSION`）。
- [x] 建立代次追蹤擁有權 `tracked_by_reconcile_gen`、有界純型別 `reconcile_outcomes` 與回 `200` 前重檢契約：`enum ExecTerminalOutcome { Clean, Degraded(String) }`；活躍態僅存 `active_execs`（含 **`tracked_by_reconcile_gen: Option<u64>`** 與 `done_tx: Arc<watch::Sender<Option<ExecTerminalOutcome>>>`），終態表 **`reconcile_outcomes: HashMap<ExecId, ExecTerminalOutcome>`**（`get(&id) -> Option<&ExecTerminalOutcome>`）。結算時**僅當 `owner_gen.is_some() && active_reconcile.as_ref().map(|r| r.op_gen) == owner_gen`** 方插入 `reconcile_outcomes`（無對帳建置及已被撤銷代次均零寫入）；`POST /v1/reconcile`（`.agent_instance.lock -> reconcile_queue_mutex -> admission_mutex -> .recovery.lock`）於同鎖設 `tracked_by_reconcile_gen = Some(my_op_gen)` 與訂閱 `done_tx.subscribe()`，醒來以 `while` 重查 `!active_execs.contains_key(&id)` 且 `reconcile_outcomes.get(&id)` 回 `Some(&outcome)`（異常關視同 `Degraded`），**回 `200` 前重檢匹配 `op_gen`、記憶體／磁碟無降級與全批 `Clean`；不論 `200`/`500`/逾時收尾，匹配 `op_gen` 必於同鎖（1）撤銷仍活躍條目 `tracked_by_reconcile_gen = None`（防遲到結算殘留！）、（2）清空本批 `reconcile_outcomes`、（3）清 `active_reconcile = None`**。
- [x] 實作 `verify_clean_and_clear_degraded_locked` 與 **`POST /v1/recover/clear-degraded`**（嚴守 **`.agent_instance.lock -> admission_mutex -> .recovery.lock`**，遇 **`active_reconcile.is_some() || !active_execs.is_empty()`** 涵蓋 `ReservedSpawning`/`HandshakePending`/`WaitingGate`/`Running` 一律拒 **`409 AGENT_BUSY_ACTIVE_EXECS`**；清污後同鎖重置 `persistent_degraded = None` 令 `/health` `200`、`/reconcile` `200 clean`；離線取 `.agent_instance.lock` `LOCK_NB` 拒在線 `EWOULDBLOCK`＋`.recovery.lock`）：損壞／缺欄位／缺 `pgid` `running` 必拒；合法 `spawning` 驗四要素。
- [x] 單元測試覆蓋組長先退後代延遲退出、熱刷新、**由本卡 `/cancel` 與 `/v1/reconcile` 兩端點各自執行之完整 `(H1)`（`test_m_pre_exit_gate` 停住 `M` 並雙 `SIGSTOP` 確認 `'T'` 於 `ReservedSpawning`）與 `(H2)`（`test_m_pre_exit_gate`＋`test_pre_setpgid_gate` 確認 `'B'` 未設 PGID／無 `'P'`→`'R'` 放 `M` 退入 `HandshakePending`→確認 `child` `'T'`）端點級請求測試（驗證兩端點皆禁判 `ESRCH`、回 `500` 拒 `200 clean`、寫 `.agent_degraded.json` 且保留現場）**、排空期停妥／雙目錄清理失敗必 `500`、雙屏障競爭、重疊對帳、`release-before-subscribe` 多條目防漏喚醒，以及**逾時撤銷遲到結算雙歸零＋500+ 有界壓力測試**。
- [x] 單元測試覆蓋：遲來舊 `boot_seq` `/v1/reconcile` 回 `409 STALE_RECONCILE_EPOCH`；離線恢復於常駐存活時 `.agent_instance.lock` 回 **`EWOULDBLOCK`**；以及 **`spawning` 四要素恢復 vs 損壞 JSON／缺 `pgid` `running`／活躍 `/proc`／殘留 `buck-out`／`EIO` fail-closed 拒清**。

**Verification:**

- [x] `cargo test -p orion-worker --lib executor::buck2_agent::tests::live_clear_degraded_refreshes_memory_and_spawning_recovery_enforces_proof -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib executor::buck2_agent::tests::overlapping_reconcile_mid_drain_degrade_and_persistent_outcome_guard -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --lib executor::buck2_agent`（`passed >= 29, failed = 0`，含本卡 `/cancel` 與 `/v1/reconcile` 完整 `H1`/`H2` 端點請求、`op_gen` 撤銷／逾時遲到歸零、500+ 有界壓力與 `409` 測試）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-09`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/executor/buck2_agent.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 3 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `PR_SET_CHILD_SUBREAPER + ESRCH 全組停妥驗證；admission_mutex + agent_epoch 防重啟延遲建置競態`

**Performance budget:** `進程組取消寬限 3s ＋ ESRCH 驗證有界超時；reconcile 有界回應`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-buck2-agent-reconcile-and-fence; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=1; prod-files=1; scope=M; deps=WK-09; writeset=orion-worker-buck2-agent-reconcile; release=independent; split-from=WK-09; exception=N/A`

---

### Task WK-18: 實作 `OutputChunker`（`8 KiB`／`64 MiB` 排空）與 `RemoteBuck2Executor`（含斷流對帳與清理失敗 fail-closed）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作並發讀流分片器 `OutputChunker`（`src/executor/chunker.rs`，支援 64 MiB 上限截斷並持續排空防死鎖）與 `orion-worker` 側遠端執行客戶端 `RemoteBuck2Executor`（`src/executor/buck2_remote.rs`），完整實作 NDJSON 串流、`cleanup_ok == false` fail-closed（回報 `CleanupFailedDegraded` 絕不成功）、斷流／取消／逾時呼叫 `POST /v1/exec/{exec_id}/cancel` 等待停止確認（未確認則回 `UnconfirmedStop`）及 `reconcile_startup()` 呼叫 `POST /v1/reconcile`，並交付端對端整合測試 `tests/buck2_remote_agent.rs`。

**Out of scope:** 不修改 `TaskCoordinator` 狀態機（`WK-04`/`WK-08`）；不實作 CLI 組裝（`WK-10`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `GC-10` 要求無無界日誌緩衝；`ADR-WK-04` 要求 `RemoteBuck2Executor` 經 NDJSON 驅動常駐 `buck2-agent` 並確保斷流／清理失敗 fail-closed | `plan-template.md:184`、`ADR-WK-04`、`WK-36` |

**Acceptance criteria (6 atomic predicates):**

- [x] `OutputChunker` 並發讀取 stdout/stderr 產出非空 UTF-8 lossy chunk（單 chunk `<= 8 KiB`、刷新延遲 `<= 250ms`）。
- [x] 單次 attempt 總輸出超過 `64 MiB` 時送出一筆截斷提示 chunk 並持續排空 pipe 至 EOF，不 OOM、不死鎖。
- [x] `RemoteBuck2Executor` 於每次 `/v1/exec` 附加最近一次 `reconcile_startup()` 取得之 `(session_id, agent_epoch)` 世代憑證（禁 redirect、單行／響應有界），遇 `409 STALE_WORKER_SESSION` fail-closed 拒單並保留現場；若終態 `exit` 帶 `cleanup_ok == false` 一律轉為 `ExecError::CleanupFailedDegraded`（絕不回傳 `success = true`）。
- [x] 收到 `CancellationToken`、逾時或**於終態 `exit` 前發生 NDJSON 斷流／EOF** 時，主動呼叫 `POST /v1/exec/{exec_id}/cancel` 等待進程退出與清理確認；若 `/cancel` 失敗或逾時則回報 `ExecError::UnconfirmedStop` 阻止上層刪除共享工作區。
- [x] `RemoteBuck2Executor::reconcile_startup(worker_boot_seq)` 持穩唯一 `session_id`（UUID）與嚴格遞增 `reconcile_seq` 呼叫 `POST /v1/reconcile { worker_boot_seq, session_id, reconcile_seq }`，收到 `200 clean` 方保存 `agent_epoch`；若收到 `409 STALE_RECONCILE_EPOCH`/`REPLAYED_RECONCILE`/`DEGRADED_PRESERVED`、非 2xx 或逾時一律 fail-closed 且不許可刪除任何共享工作區。
- [x] 同卡整合測試 `tests/buck2_remote_agent.rs` 連接真實 `buck2-agent`＋stub 二進位實測串流分片、64 MiB 排空、取消退場雙目錄零殘留、分別注入 `<cwd>/buck-out/<iso>` 與 `<state_root>/<iso>` 刪除失敗均回 `CleanupFailedDegraded`（且重啟 agent 後 `reconcile_startup` 仍被 `DEGRADED_PRESERVED` 阻擋）、斷流觸發 `/cancel` 確認與未確認回 `UnconfirmedStop`，以及遲來舊 `worker_boot_seq` `/v1/reconcile`（`409`）與舊 `/v1/exec`（`409`）。

**Verification:**

- [x] `cargo test -p orion-worker --test buck2_remote_agent output_cap_drains_without_deadlock -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test buck2_remote_agent broken_stream_and_cleanup_failure_fail_closed -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test buck2_remote_agent`（`passed >= 10, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-36`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/executor/chunker.rs`、`orion2/crates/orion-worker/src/executor/buck2_remote.rs`、`orion2/crates/orion-worker/src/executor/mod.rs`、`orion2/crates/orion-worker/tests/buck2_remote_agent.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 6 檔（生產檔案 3 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `禁 redirect；有界串流與排空；斷流與清理失敗強制 fail-closed`

**Performance budget:** `chunk <= 8 KiB，刷新延遲 <= 250ms，單 attempt 日誌上限 64 MiB`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-chunker-and-remote-executor; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=3; scope=M; deps=WK-36; writeset=orion-worker-remote-exec; release=independent; split-from=WK-09; exception=N/A`

---

### Task WK-10: 實作 `TargetStatusParser`、`SIGTERM` 優雅關機與 `orion-worker` 雙子命令啟動對帳柵欄組裝

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 實作容錯 `TargetStatusParser` 與 `SIGTERM`/`SIGINT` 優雅關機模組（`shutdown.rs`），並在 `src/main.rs` 組裝全部模組與雙主子命令 `orion-worker run`（嚴格執行 `reconcile_agent_startup()` 先於 `cleanup_orphans()`／`scorpio.reconcile_startup()`，未確認則維持 `Degraded` 且不刪共享工作區）及 `orion-worker buck2-agent --listen <addr> --state-root <dir>`。

**Out of scope:** 不實作 `--check-config` 與 `check-env-file`（拆出至 `WK-38`）；不包含 Dockerfile 與 `compose.worker.yaml`（`WK-11`/`WK-29`/`WK-32`）；不修改 `orion-server`/`orion-logs`（`WK-19`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WsMessage::TargetStatus` 要求合法 `target_path` 與 `status`（`pending`/`running`/`success`/`failed`）；Worker 重啟若先刪工作區再與 `buck2-agent` 同步將引發競態 | `orion2/crates/orion-contracts/src/ws.rs:64-79,204-232`、`ADR-WK-04` |

**Acceptance criteria (6 atomic predicates):**

- [x] `TargetStatusParser` 開工時對請求 `targets` 發出 `running`，並將 Buck2 輸出與終態映射為通過 `WsMessage::validate()` 之 `WsMessage::TargetStatus`。
- [x] 無法辨識或畸形輸出行採容錯忽略並原樣保留於日誌流，絕不中斷建置或 panic（`GC-11`）。
- [x] `src/main.rs` 支援 `orion-worker run` 完整運行組裝：啟動即以 **`O_CLOEXEC`**＋`flock(LOCK_EX | LOCK_NB)` 取得終身實例鎖 **`<work_root>/auth/.worker_instance.lock`**（子進程不繼承），再透過 **`O_CLOEXEC`** 不替換鎖檔 `<work_root>/auth/.boot_epoch.lock`（`flock(LOCK_EX)`）讀改寫 `.boot_epoch`（損壞／非正整數／`u64::MAX` fail-closed；清 `.boot_epoch.tmp`、`.tmp`＋`fsync`＋`rename`＋目錄 `fsync`）取得單調 `worker_boot_seq`，隨後先檢 `.worker_dirty_workspaces.json` 並呼叫 `RemoteBuck2Executor::reconcile_startup(worker_boot_seq)`，全潔淨成功後方可 `cleanup_orphans(true)` 與 `scorpio.reconcile_startup(true)`。
- [x] 若 `reconcile_startup()` 無法確認 `buck2-agent`（`DEGRADED_PRESERVED`／`409`／逾時／斷線／`500`／`503`）或 `.worker_dirty_workspaces.json` 存在未清除條目，`orion-worker run` 傳入 `confirmed = false` 跨重啟保留共享 `/attempts/*` 與 `scorpiofs` 工作區不刪除，並以 `Degraded` 拒接新任務直至恢復潔淨（附順序／跨重啟降級保留測試）。
- [x] `src/main.rs` 支援 `orion-worker buck2-agent --listen <addr> --state-root <dir>`，**啟動先初始化鎖前孵化 `PreLockSpawner`（`socketpair` 確認 `'R'`）後方以 `O_CLOEXEC`＋`LOCK_NB` 取得 `.agent_instance.lock`**、啟用 `PR_SET_CHILD_SUBREAPER`、開機轉換 `.agent_degraded.json`／`.inflight_execs`（潔淨時清 `<state_root>/*`）並掛載 `POST /v1/recover/clear-degraded`，於 `SIGTERM` 停止全組至 `ESRCH` 並清理雙目錄＋回收 `spawner` 後關閉。
- [x] `shutdown.rs` 在 `orion-worker run` 收到 `SIGTERM`/`SIGINT` 時停止接新任務、於寬限期（預設 10s）內取消活躍 attempt、確認進程停止後方銷毀工作區（未獲確認則保留並標記 `Degraded`）並關閉 WS。

**Verification:**

- [x] `cargo test -p orion-worker --lib parser`（`passed >= 4, failed = 0`）。
- [x] `cargo test -p orion-worker --test cli_check_config startup_reconciles_buck2_before_workspace_cleanup_and_degrades_if_unconfirmed -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test cli_check_config`（`passed >= 8, failed = 0`，含雙子命令、`.boot_epoch.lock` 並行啟動無重複＋`.tmp` 崩潰／損壞／溢位 fail-closed、啟動對帳柵欄與 `SIGTERM` 優雅退出）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-18`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/parser.rs`、`orion2/crates/orion-worker/src/shutdown.rs`、`orion2/crates/orion-worker/src/main.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/cli_check_config.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 7 檔（生產檔案 4 檔）

**Docs and compatibility impact:** `N/A`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；啟動與關機確認柵欄防止與存活建置競態誤刪`

**Performance budget:** `單行解析 O(len(line))，零回溯正則；SIGTERM 寬限期 10s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-parser-shutdown-and-main; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=1; prod-files=4; scope=M; deps=WK-18; writeset=orion-worker-parser-main; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-38: 實作 `orion-worker` `--check-config` 預檢與 `check-env-file` 真實設定鍵／值校驗 CLI

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/crates/orion-worker/src/main.rs` 與 `config.rs` 補齊運行前配置與可驗證髒狀態恢復子命令：`orion-worker run --check-config`、`orion-worker check-env-file <path>`（真實 `WorkerConfig::from_env_map()` ＋ `SUPPORTED_ENV_KEYS` 拒絕未知鍵）、`orion-worker clear-dirty-state --verify-clean`（驗證 `attempts` 與 `scorpiofs` 無保留髒現場方清 `.worker_dirty_workspaces.json`）與 `orion-worker buck2-agent --state-root <dir> clear-degraded --verify-clean`（呼叫 `verify_clean_and_clear_degraded` 驗證無殘留 attempt 目錄與存活進程組方清 `.agent_degraded.json`）。

**Out of scope:** 不建立 `deploy/*.example` 檔案本身（`WK-11`）；不連線 `orion-server` WS。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 僅在 Rust 源碼字串掃描 `ORION_*` 無法區分註解／測試字面量與真實實作設定鍵；須經真實 `WorkerConfig` 載入器＋權威 `SUPPORTED_ENV_KEYS` 驗證範例檔 | `WK-15`、`WK-02`、`WK-10` |

**Acceptance criteria (5 atomic predicates):**

- [x] `orion-worker run --check-config` 驗證執行期設定、憑證與可達端點（`scorpiofs` `/health` 與 `buck2-agent` `/health`）後退出（不連線 `orion-server`）。
- [x] `orion-worker check-env-file <path>` 讀取 dotenv 鍵值對並實際透過 `WorkerConfig::from_env_map()` 與 `CredentialProvider` 配置格式校驗（不要求容器期 `/run/secrets` 檔案預先存在宿主磁碟）。
- [x] `check-env-file` 嚴格比對 `WorkerConfig::SUPPORTED_ENV_KEYS`，對任何未識別的 `ORION_WORKER_*`／`ORION_JWT_*` 鍵名或非法值輸出明確錯誤並回非零退出碼。
- [x] 實作 `orion-worker buck2-agent [--state-root <dir>] clear-degraded --verify-clean [--agent-url <url>]`（傳 `--agent-url` 時直呼常駐 `POST /v1/recover/clear-degraded` 在同一 `admission_mutex` 內驗證並同步刷新記憶體降級態；省略 `--agent-url` 時以 `.agent_instance.lock` `LOCK_NB` 互斥並在常駐存活時回 `EWOULDBLOCK` 拒單，離線時持 `.agent_instance.lock`＋`.recovery.lock` 驗 `running`/`spawning` 四要素與雙目錄淨空）與 `orion-worker clear-dirty-state --verify-clean --buck2-agent-url <url>`（以 `.worker_instance.lock` `LOCK_NB` 拒在線 Worker ＋`.worker_recovery.lock`＋`.boot_epoch.lock` 取新 `boot_seq` 必先取得 agent `POST /v1/reconcile` `200 clean` 方清理 `.worker_dirty_workspaces.json`）。
- [x] 在 `tests/cli_check_config.rs` 新增測試覆蓋 `--check-config` 正負向、`check-env-file` 通過／未知鍵拒絕，以及**常駐存活無 `--agent-url` 拒 `EWOULDBLOCK`、`--agent-url` 清污後 `/health` `200`／`/reconcile` `200` 熱刷新、`clear-dirty-state` 在線 `.worker_instance.lock` 互斥、`spawning` 四要素恢復、與缺失／損壞記錄／殘留 `buck-out`／活躍 `/proc`／agent 未先清**時均拒清並於潔淨後依序解除。

**Verification:**

- [x] `cargo test -p orion-worker --test cli_check_config check_env_file_uses_real_loader_and_rejects_unknown_key -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test cli_check_config clear_degraded_and_clear_dirty_require_clean_verification -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test cli_check_config`（`passed >= 10, failed = 0`）與 `cargo build -p orion-worker --bin orion-worker` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-10`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/main.rs`、`orion2/crates/orion-worker/src/config.rs`、`orion2/crates/orion-worker/tests/cli_check_config.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A：檢查工具入口（使用方式將隨 env 範例由 WK-11 寫入 worker.md）`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `未知設定鍵名與非法 URL/路徑/上限於實際設定載入器中 fail-closed 拒絕`

**Performance budget:** `check-env-file <= 50ms`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-cli-check-config-env-and-recovery-reset; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=1; prod-files=2; scope=S; deps=WK-10; writeset=orion-worker-cli-env-check; release=independent; split-from=WK-10; exception=N/A`

---

### Task WK-19: 實作 `orion-server` 與 `orion-logs` 橋接測試網路顯式 opt-in（`ORION_ALLOW_CONTAINER_BRIDGE=1`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在不破壞預設 `127.0.0.1` loopback 防護與全部既有測試的前提下，為 `orion-server`（`config.rs`、`main.rs`）與 `orion-logs`（`s3.rs`）新增顯式 opt-in 環境變數 `ORION_ALLOW_CONTAINER_BRIDGE=1`，使 `orion-server` 可在 Docker Compose 隔離橋接網路內監聽 `0.0.0.0:<port>`、支援 `health-check [--ready]` 與連接同網段 `http://<service-host>:<port>` RustFS 端點；同步更新 `docs/operations/server.md`（ER-06）。

**Out of scope:** 不改變預設行為（未設或非 `1` 時維持嚴格 `127.0.0.1` 限制）；不修改既有 `deploy/compose.yaml` 或 `deploy/orion-server.env.example`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` `parse_loopback_listen` 與 `health_check()` 硬編碼限制 `127.0.0.1`；`orion-logs` `validate_loopback_endpoint` 硬編碼限制 `http://127.0.0.1:<port>` | `orion2/crates/orion-server/src/config.rs:178-190`、`orion2/crates/orion-server/src/main.rs:159-167`、`orion2/crates/orion-logs/src/s3.rs:64-85` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] 預設未設定 `ORION_ALLOW_CONTAINER_BRIDGE` 或值非 `1` 時，`ServerConfig`、`orion-server health-check` 與 `AwsS3Store` 100% 維持既有 `127.0.0.1` 嚴格拒絕行為。
- [x] 設定 `ORION_ALLOW_CONTAINER_BRIDGE=1` 時，`ServerConfig` 額外允許 `ORION_LISTEN=0.0.0.0:<非零埠>`（仍拒絕 0 埠與任意其他非 loopback 位址）。
- [x] 設定 `ORION_ALLOW_CONTAINER_BRIDGE=1` 時，`orion-server health-check [--ready]` 針對 `0.0.0.0:<port>` 自動向 `127.0.0.1:<port>` 發起探測。
- [x] 設定 `ORION_ALLOW_CONTAINER_BRIDGE=1` 時，`AwsS3Store` 額外允許 `http://<合法RFC1123主機名>:<非零埠>`（嚴格拒絕 userinfo、路徑、query、fragment、0 埠與非法字元）。
- [x] 新增單元測試覆蓋 `orion-server` 與 `orion-logs` 之預設拒絕、橋接 opt-in 放行與畸形端點拒絕。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/server.md` 明確標示 `ORION_ALLOW_CONTAINER_BRIDGE=1` 僅用於隔離容器橋接測試網路。

**Verification:**

- [x] `cargo test -p orion-server --lib config`（`passed >= 10, failed = 0`，含預設拒絕與橋接 opt-in 測試）。
- [x] `cargo test -p orion-logs --lib s3`（`passed >= 4, failed = 0`，含預設拒絕與橋接 opt-in 測試）。
- [x] `cargo build -p orion-server --bin orion-server` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-1: 修改共享 crate orion-logs 公開行為與 orion-server 啟動配置`

**Dependencies:** `WK-38`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-server/src/config.rs`、`orion2/crates/orion-server/src/main.rs`、`orion2/crates/orion-logs/src/s3.rs`、`orion2/docs/operations/server.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 6 檔（生產檔案 3 檔）

**Docs and compatibility impact:** `更新 orion2/docs/operations/server.md 說明 ORION_ALLOW_CONTAINER_BRIDGE=1 opt-in 邊界`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `預設關閉維持 127.0.0.1 嚴格限制；橋接模式仍僅允許 0.0.0.0:<port> 與合法 RFC1123 內網服務名`

**Performance budget:** `啟動校驗 O(1)`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-server-logs-container-bridge-optin; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=2; prod-files=3; scope=M; deps=WK-38; writeset=orion-server-logs-bridge; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-20: 實作規範 MST/2 Fixture 核心（`mst2-codec`、`/health`、`/capabilities`、`/resolve`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `crates/orion-worker` 引入 `mst2-codec`（鎖定與 `../scorpiofs/Cargo.toml:63` 一致之 `=0.4.0` rev `dc5ec7650a221ec07a62f4dea4be9ddf17ad924e`），實作 `src/mst2_fixture.rs` 記憶體快照建構器與探索／解析路由（`GET /health`、`GET /api/v2/snapshots/capabilities`、`POST /api/v2/snapshots/resolve` 固定 `view_id` 命中與未知 `view_id` `404 VIEW_NOT_FOUND`）。

**Out of scope:** 不實作 `/metadata/pages`、`/objects`、`/blob` 內容路由與獨立二進位 `orion-mst2-fixture`（拆出至 `WK-28`）；不建立最小 Starlark Buck2 fixture 目錄（`WK-22`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs v0.4.1` `SnapshotReader::resolve_request` 強制 canonical MST/2 profile，編碼器為 `mst2-codec = "=0.4.0"` | `../scorpiofs/Cargo.toml:63`、`../scorpiofs/src/snapshot/reader.rs:500-540`、`../scorpiofs/src/snapshot/capabilities.rs:152-215` |

**Acceptance criteria (5 atomic predicates):**

- [x] `crates/orion-worker/Cargo.toml` 引入 `mst2-codec = { git = "https://github.com/gitmono-dev/mst2-codec", rev = "dc5ec7650a221ec07a62f4dea4be9ddf17ad924e", version = "=0.4.0" }` 並實作從本機目錄建構 canonical `mst2_codec::metapage::Page`、`ServingDescriptor` 與 `view_id = derive_mst2_view_id(commit_sha)`。
- [x] 提供 `GET /health` 回傳 200 JSON 狀態。
- [x] 提供 `GET /api/v2/snapshots/capabilities` 回傳通過 `scorpiofs` canonical 解析的 v2 profile（`frame_encodings: ["identity"]`）。
- [x] 提供 `POST /api/v2/snapshots/resolve` 命中固定 `view_id` 時回傳 canonical descriptor 與 lease。
- [x] `POST /api/v2/snapshots/resolve` 遇任何未知 `view_id` 回傳 canonical `404 VIEW_NOT_FOUND` 錯誤信封（同卡 `tests/mst2_fixture_server.rs` 驗證上述全部 5 項）。

**Verification:**

- [x] `cargo test -p orion-worker --test mst2_fixture_server resolve_known_and_unknown_view_id -- --exact`（`passed = 1`）。
- [x] `cargo test -p orion-worker --test mst2_fixture_server`（`passed >= 4, failed = 0`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` 退出碼 0。

**Full-suite trigger:** `T-5: 計劃正文明確要求（成員 crate 新增外部 git 依賴 mst2-codec 並刷新 Cargo.lock，跑全量門確保 workspace 一致）`

**Dependencies:** `WK-19`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/Cargo.toml`、`orion2/crates/orion-worker/src/mst2_fixture.rs`、`orion2/crates/orion-worker/src/lib.rs`、`orion2/crates/orion-worker/tests/mst2_fixture_server.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `Cargo.lock`

**Files likely touched:** 同上 6 檔 + `Cargo.lock`（生產檔案 3 檔）

**Docs and compatibility impact:** `N/A：離線 MST/2 測試 fixture 庫`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `僅綁定測試內網；只讀載入目錄`

**Performance budget:** `記憶體內快照樹，單次 resolve <= 10ms`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-mst2-fixture-discovery-resolve; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=3; scope=M; deps=WK-19; writeset=orion-worker-mst2-fixture-core; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-28: 實作規範 MST/2 Fixture 內容端點（`/metadata/pages`、`/objects`、`/blob`）與獨立二進位

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `crates/orion-worker/src/mst2_fixture.rs` 補齊 treeframe v2 元資料與檔案內容端點（`POST .../metadata/pages`、`POST .../objects`、`GET .../blob`），並交付獨立可執行二進位 `src/bin/orion-mst2-fixture.rs`（`--root <dir> --commit-sha <sha> --scope <scope> --listen <addr>`）與完整端點整合測試。

**Out of scope:** 不建立最小 Starlark Buck2 fixture 目錄（`WK-22`）；不包含 Dockerfile（`WK-11`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs` canonical FUSE 掛載與讀檔消費 `/metadata/pages`、`/{sid}/objects`（`MetaPayload`/`ObjectPayload` + `EndPayload`）與 `/{sid}/blob` | `../scorpiofs/tests/mst2_manifest_http.rs:370-508` |

**Acceptance criteria (5 atomic predicates):**

- [x] 提供 `POST /api/v2/snapshots/{sid}/metadata/pages` 回傳 `MetaPayload` + `EndPayload` treeframe v2 並附正確 `x-mega-snapshot-id` 與 `x-mega-request-digest` 標頭。
- [x] 提供 `POST /api/v2/snapshots/{sid}/objects` 回傳 `ObjectPayload` + `EndPayload` treeframe v2 並驗證請求摘要。
- [x] 提供 `GET /api/v2/snapshots/{sid}/blob` 驗證 `expected_digest` 並回傳精確檔案位元組（不符回報錯誤）。
- [x] 交付獨立二進位 `src/bin/orion-mst2-fixture.rs` 支援 `--root <dir> --commit-sha <sha> --scope <scope> --listen <addr>` 啟動 HTTP 服務。
- [x] 擴展 `tests/mst2_fixture_server.rs` 驗證 `/metadata/pages`、`/objects`、`/blob` 摘要與檔案內容及 `orion-mst2-fixture` CLI 啟動／健康檢查。

**Verification:**

- [x] `cargo test -p orion-worker --test mst2_fixture_server`（`passed >= 8, failed = 0`）。
- [x] `cargo build -p orion-worker --bin orion-mst2-fixture` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-20`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/src/mst2_fixture.rs`、`orion2/crates/orion-worker/src/bin/orion-mst2-fixture.rs`、`orion2/crates/orion-worker/tests/mst2_fixture_server.rs`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `N/A：離線測試輔助二進位`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `只讀服務 --root 目錄，驗證摘要拒絕越界路徑`

**Performance budget:** `單次 metadata/objects/blob 回應 <= 10ms`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-mst2-fixture-content-and-bin; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=2; scope=M; deps=WK-20; writeset=orion-worker-mst2-fixture-bin; release=independent; split-from=WK-20; exception=N/A`

---

### Task WK-22: 建立純離線最小 Starlark Buck2 Fixture 與嚴格條件實機 `buck2` 驗證

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/crates/orion-worker/tests/fixtures/minimal_buck2/` 交付純離線最小 Buck2 專案（`.buckconfig`、自訂 Starlark `smoke/rules.bzl` `smoke_cmd` 與 `smoke/BUCK` 定義 `//smoke:ok` 及 `//smoke:fail`，零外部 prelude 與網路下載），並於具備 `buck2` 之主機在嚴格 `set -euo pipefail` 腳本內以隔離暫存目錄與單層 `--isolation-dir` 實機驗證成功與失敗目標（缺 `buck2` 時回退結構與零 URL 檢查）。

**Out of scope:** 不包含 Dockerfile 或 Compose 編排（`WK-11`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 實測本機 `buck2 2026-10-31` 無 prelude 時不存在內建 `genrule`，以最小 Starlark `smoke/rules.bzl`（`ctx.actions.run`）可於 0.1s 內純離線建置 `//smoke:ok` | 本機 `buck2` 實測（2026-11-20） |

**Acceptance criteria (5 atomic predicates):**

- [x] 新增 `.buckconfig` 定義本機 `root = .` cell，零外部 repository 設定。
- [x] 新增 `smoke/rules.bzl` 以純 Starlark `ctx.actions.run` 定義 `smoke_cmd` 規則，零外部 prelude import。
- [x] 新增 `smoke/BUCK` 定義 `//smoke:ok`（退出碼 0 並產出檔案）與 `//smoke:fail`（輸出診斷訊息至 stderr 並回非零退出碼）。
- [x] 全部 fixture 檔案零 `http://` 或 `https://` 外部下載位址。
- [x] 條件實機驗證（`set -euo pipefail`）：若主機存在 `buck2`，每個準備步驟與 `//smoke:ok` 皆強制退出碼 0，且 `//smoke:fail` 強制非零退出碼，並於退出後清除暫存工作區與 `HOME`；缺 `buck2` 時僅走結構與零 URL 回退檢查。

**Verification:**

- [x] 檔案結構與零外部 URL 檢查：
  ```bash
  python3 -c 'import pathlib; root=pathlib.Path("crates/orion-worker/tests/fixtures/minimal_buck2"); req=[".buckconfig","smoke/rules.bzl","smoke/BUCK"]; assert all((root/p).is_file() for p in req); txt="\n".join((root/p).read_text() for p in req); assert "http://" not in txt and "https://" not in txt; print("OK: offline fixture files")'
  ```
- [x] 嚴格 `set -euo pipefail` 條件實機 `buck2` 建置驗證（單一暫存父目錄＋立即 `trap`，不可掩蔽任何準備步驟或 `//smoke:ok` 失敗）：
  ```bash
  bash -euo pipefail -c '
    if command -v buck2 >/dev/null 2>&1; then
      TMPROOT="$(mktemp -d)"
      trap "rm -rf -- \"$TMPROOT\"" EXIT
      TMPW="$TMPROOT/work"
      TMPH="$TMPROOT/home"
      mkdir -p "$TMPW" "$TMPH"
      cp -a crates/orion-worker/tests/fixtures/minimal_buck2/. "$TMPW/"
      (cd "$TMPW" && HOME="$TMPH" buck2 --isolation-dir wk22-iso build --no-buckd --console=simple //smoke:ok)
      if (cd "$TMPW" && HOME="$TMPH" buck2 --isolation-dir wk22-iso build --no-buckd --console=simple //smoke:fail); then
        echo "FAIL: //smoke:fail unexpectedly succeeded" >&2
        exit 1
      fi
      echo "OK: real buck2 ok=0 fail=nonzero"
    else
      echo "NOTE: buck2 not installed on host; structural check only"
    fi
  '
  ```
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-28`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/tests/fixtures/minimal_buck2/.buckconfig`、`orion2/crates/orion-worker/tests/fixtures/minimal_buck2/smoke/rules.bzl`、`orion2/crates/orion-worker/tests/fixtures/minimal_buck2/smoke/BUCK`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（測試 fixture 3 檔，生產檔案 0 檔）

**Docs and compatibility impact:** `N/A：純離線測試 fixture`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `純離線 Starlark，零網路存取`

**Performance budget:** `單次建置 <= 5s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-minimal-starlark-buck2-fixture; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=1; prod-files=0; scope=S; deps=WK-28; writeset=orion-worker-minimal-buck2-fixture; release=independent; split-from=WK-20; exception=N/A`

---

### Task WK-11: 交付三份容器 Dockerfile、設定範例、ignore 一致性與初始 `docs/operations/worker.md`

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/` 交付三份多階段容器建置檔（`Dockerfile.server`、`Dockerfile.worker`、`Dockerfile.buck2`）與兩份範例設定檔（`worker-scorpio.toml.example`、`orion-worker.env.example`），驗證 `.gitignore` 與 `.libraignore` 維持一致（`GC-14`），並依 `ER-06`／`G-02` 同卡新建 `orion2/docs/operations/worker.md` 記錄三份映像角色、`ORION_WORKER_*` 環境變數表與 `worker-scorpio.toml` 範例說明。

**Out of scope:** 不包含 `deploy/compose.worker.yaml` 編排（拆出至 `WK-29`）；不實作靜態檢查腳本（`WK-21`/`WK-23`）；不做重型宿主機安全加固（`DEFER-WK-08`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `../scorpiofs/Dockerfile` 使用 `rust:1.98-slim-bookworm` → `debian:bookworm-slim`；`scorpiofs v0.4.1` 有效設定鍵固定於 `src/util/config.rs:146-155`；`../libra/Cargo.toml` 提供 `libra 0.30.147`；本機 `buck2` 版本鎖定 `2026-10-31` | `../scorpiofs/Dockerfile:10,40`、`../scorpiofs/src/util/config.rs:146-155`、`../libra/Cargo.toml:1-5`、`ADR-WK-04` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 新增 `deploy/Dockerfile.server`（多階段 `rust:1.98-slim-bookworm` → `debian:bookworm-slim`，打包 `orion-server`，零密鑰與私有路徑）。
- [x] 新增 `deploy/Dockerfile.worker`（多階段 `rust:1.98-slim-bookworm` → `debian:bookworm-slim`，打包 `orion-worker`、`orion-mst2-fixture` 與來自 named context `libra` 之 `libra` CLI，零密鑰與私有路徑）。
- [x] 新增 `deploy/Dockerfile.buck2`（多階段 `rust:1.98-slim-bookworm` → `debian:bookworm-slim`，鎖定 Buck2 `2026-10-31` 並執行 SHA-256 校驗，打包 `orion-worker` 預設啟動 `orion-worker buck2-agent --listen 0.0.0.0:2730 --state-root /var/lib/orion-buck2-state` 並附 `HEALTHCHECK`）。
- [x] 新增 `deploy/worker-scorpio.toml.example`（透過真實 `scorpio config validate` 介面正向通過，並由額外計劃白名單嚴格拒絕 `scorpiofs` 預設忽略的未知／廢棄鍵、零密鑰與私有路徑）。
- [x] 新增 `deploy/orion-worker.env.example`（每條環境變數鍵名皆精確對應已實作 `crates/orion-worker/src/` 讀取鍵、零不存在鍵、零硬編碼密鑰與私有路徑）。
- [x] `.gitignore` 與 `.libraignore` 有效規則維持完全一致（`GC-14`）。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 新建 `orion2/docs/operations/worker.md`，記錄三份映像角色、`ORION_WORKER_*` 與 `ORION_ALLOW_CONTAINER_BRIDGE=1` 設定表及 `worker-scorpio.toml` 範例說明。

**Verification:**

- [x] 用詞法解析拆解全部 3 份 Dockerfile 之實際可執行 `RUN` 子命令、最終階段 `COPY --from=` 來源檔名與 `/usr/local/bin/<bin>` 精確目的操作數，以及嚴禁 shell 串接／嚴格選項操作數白名單（拒 `curl -o -f` 等偽造）／獨立 `-f`/`--fail`／`urlparse` 精確 `:2730/health`（內置 13 負向樣本＋`verify_503_probe_result` 獨立校驗含模擬 `docker run` `125`／缺 `503`／`rc=127` 負向測試；有 Docker 時執行實際 `Healthcheck.Test` 之關閉埠＋實機 `503`＋啟動 `200`）：
  ```bash
  bash -euo pipefail -c '
    python3 - <<'"'"'PY'"'"'
  import json, pathlib, re, shlex, tempfile, urllib.parse

  def parse_instructions(path):
      raw = pathlib.Path(path).read_text().splitlines()
      out, buf = [], ""
      for line in raw:
          s = line.strip()
          if not s or s.startswith("#"):
              continue
          if s.endswith("\\"):
              buf += s[:-1] + " "
              continue
          full = (buf + s).strip()
          buf = ""
          parts = full.split(None, 1)
          out.append((parts[0].upper(), parts[1] if len(parts) > 1 else ""))
      assert not buf, f"unterminated continuation in {path}"
      return out

  def split_shell_commands(cmd_text):
      s = cmd_text.strip()
      if s.startswith("["):
          arr = json.loads(s)
          assert isinstance(arr, list) and arr, f"invalid JSON cmd array: {cmd_text}"
          return [[str(x) for x in arr]]
      lex = shlex.shlex(s, posix=True, punctuation_chars=True)
      lex.whitespace_split = True
      cmds, cur = [], []
      for tok in lex:
          if tok in ("&&", "||", ";", "|", "&", "\n"):
              if cur:
                  cmds.append(cur)
                  cur = []
          else:
              cur.append(tok)
      if cur:
          cmds.append(cur)
      out = []
      for c in cmds:
          while c and "=" in c[0] and not c[0].startswith("-") and c[0].split("=", 1)[0].isidentifier():
              c = c[1:]
          if c:
              out.append(c)
      return out

  def check_multistage(path, expected_copy_pairs, required_cmd_specs, required_cmd_tokens, require_healthcheck=False):
      ins = parse_instructions(path)
      froms = [arg for op, arg in ins if op == "FROM"]
      assert len(froms) >= 2, f"{path}: expected >=2 FROM stages, got {froms}"
      assert any(f.split()[0] == "rust:1.98-slim-bookworm" for f in froms[:-1]), f"{path}: missing rust builder stage"
      assert froms[-1].split()[0] == "debian:bookworm-slim", f"{path}: final stage not debian:bookworm-slim"
      last_from_idx = max(i for i, (op, _) in enumerate(ins) if op == "FROM")
      builder_cmds = []
      for op, arg in ins[:last_from_idx]:
          if op == "RUN":
              builder_cmds.extend(split_shell_commands(arg))
      for exe_set, required_args in required_cmd_specs:
          matched = False
          for argv in builder_cmds:
              exe = pathlib.PurePosixPath(argv[0]).name
              if exe in exe_set and all(any(req in tok for tok in argv[1:]) for req in required_args):
                  matched = True
                  break
          assert matched, f"{path}: missing executable RUN command {exe_set} with args {required_args}"
      final_ins = ins[last_from_idx + 1:]
      copy_ops = []
      for op, arg in final_ins:
          if op != "COPY":
              continue
          toks = shlex.split(arg)
          if not any(t.startswith("--from=") for t in toks):
              continue
          operands = [t for t in toks if not t.startswith("--")]
          assert len(operands) >= 2, f"{path}: malformed COPY --from= {arg}"
          copy_ops.append((operands[:-1], operands[-1]))
      assert copy_ops, f"{path}: missing COPY --from= in final stage"
      for src_bin, expected_dst in expected_copy_pairs:
          matched = False
          for srcs, dst in copy_ops:
              for s in srcs:
                  if pathlib.PurePosixPath(s).name == src_bin:
                      resolved = dst if not dst.endswith("/") else str(pathlib.PurePosixPath(dst) / src_bin)
                      if resolved == expected_dst:
                          matched = True
          assert matched, f"{path}: missing exact COPY --from= {src_bin} -> {expected_dst}"
      cmd_text = "\n".join(arg for op, arg in final_ins if op in ("CMD", "ENTRYPOINT"))
      for tok in required_cmd_tokens:
          assert tok in cmd_text, f"{path}: missing CMD/ENTRYPOINT token {tok}"
      if require_healthcheck:
          hcs = [arg.strip() for op, arg in final_ins if op == "HEALTHCHECK"]
          assert hcs, f"{path}: missing HEALTHCHECK instruction"
          assert all(not h.upper().startswith("NONE") for h in hcs), f"{path}: HEALTHCHECK NONE forbidden"
          active = [h for h in hcs if "CMD" in h.upper()]
          assert active, f"{path}: HEALTHCHECK missing CMD"
          for h in active:
              idx = h.upper().find("CMD")
              hc_body = h[idx + 3:].strip()
              assert not any(bad in hc_body for bad in ("||", "&&", ";", "|", "$(", "`")), f"{path}: HEALTHCHECK must not chain or mask failure: {hc_body}"
              hc_cmds = split_shell_commands(hc_body)
              assert len(hc_cmds) == 1, f"{path}: HEALTHCHECK must execute exactly 1 probe command, got {hc_cmds}"
              argv = hc_cmds[0]
              exe = pathlib.PurePosixPath(argv[0]).name
              assert exe in ("curl", "wget"), f"{path}: HEALTHCHECK exe must be curl or wget, got {exe}"
              end_opts = False
              has_fail_flag = (exe == "wget")
              urls = []
              i = 0
              args = argv[1:]
              curl_bool_short = set("fsSkLI")
              curl_bool_long = {"--fail", "--fail-with-body", "--silent", "--show-error", "--location", "--head", "--insecure"}
              curl_val_flags = {"-m", "--max-time", "--connect-timeout", "--retry"}
              wget_bool_short = set("qS")
              wget_bool_long = {"--quiet", "--spider", "--server-response"}
              wget_val_flags = {"-O", "--output-document", "-T", "--timeout", "-t", "--tries"}
              while i < len(args):
                  a = args[i]
                  if not end_opts and a == "--":
                      end_opts = True
                      i += 1
                      continue
                  if not end_opts and a.startswith("--"):
                      flag, eq, val = a.partition("=")
                      if exe == "curl":
                          if flag in curl_bool_long:
                              assert not eq, f"{path}: unexpected = in flag {a}"
                              if flag in ("--fail", "--fail-with-body"):
                                  has_fail_flag = True
                          elif flag in curl_val_flags:
                              if not eq:
                                  i += 1
                                  assert i < len(args), f"{path}: missing operand for {flag}"
                                  val = args[i]
                              assert re.fullmatch(r"\d+(?:\.\d+)?", val) and 0 < float(val) <= 300, f"{path}: invalid numeric value for {flag}: {val}"
                          else:
                              raise AssertionError(f"{path}: disallowed curl option {a} in HEALTHCHECK {argv}")
                      else:
                          if flag in wget_bool_long:
                              assert not eq, f"{path}: unexpected = in flag {a}"
                          elif flag in wget_val_flags:
                              if not eq:
                                  i += 1
                                  assert i < len(args), f"{path}: missing operand for {flag}"
                                  val = args[i]
                              if flag != "--output-document":
                                  assert re.fullmatch(r"\d+(?:\.\d+)?", val) and 0 < float(val) <= 300, f"{path}: invalid numeric value for {flag}: {val}"
                          else:
                              raise AssertionError(f"{path}: disallowed wget option {a} in HEALTHCHECK {argv}")
                      i += 1
                      continue
                  if not end_opts and a.startswith("-") and len(a) > 1:
                      if exe == "curl":
                          if a in curl_val_flags:
                              i += 1
                              assert i < len(args), f"{path}: missing operand for {a}"
                              val = args[i]
                              assert re.fullmatch(r"\d+(?:\.\d+)?", val) and 0 < float(val) <= 300, f"{path}: invalid numeric value for {a}: {val}"
                          else:
                              chars = a[1:]
                              assert all(c in curl_bool_short for c in chars), f"{path}: disallowed short curl option {a} in HEALTHCHECK {argv}"
                              if "f" in chars:
                                  has_fail_flag = True
                      else:
                          if a in wget_val_flags:
                              i += 1
                              assert i < len(args), f"{path}: missing operand for {a}"
                              val = args[i]
                              if a != "-O":
                                  assert re.fullmatch(r"\d+(?:\.\d+)?", val) and 0 < float(val) <= 300, f"{path}: invalid numeric value for {a}: {val}"
                          else:
                              chars = a[1:]
                              assert all(c in wget_bool_short for c in chars), f"{path}: disallowed short wget option {a} in HEALTHCHECK {argv}"
                      i += 1
                      continue
                  urls.append(a)
                  i += 1
              assert has_fail_flag, f"{path}: curl HEALTHCHECK missing standalone -f/--fail, got {argv}"
              assert len(urls) == 1, f"{path}: HEALTHCHECK must target exactly 1 URL operand, got {urls}"
              u = urllib.parse.urlparse(urls[0])
              assert (u.scheme, u.hostname, u.port, u.path, u.query, u.fragment) == ("http", "127.0.0.1", 2730, "/health", "", ""), f"{path}: HEALTHCHECK must target exact http://127.0.0.1:2730/health, got {argv}"

  # 1. Negative fixture self-checks covering all 13 spoof vectors (incl. || true, evil URL, missing -f, -o -f)
  srv_specs = [({"cargo"}, ["build", "orion-server"])]
  b2_specs = [({"curl", "wget"}, ["2026-10-31"]), ({"sha256sum"}, ["-c"]), ({"cargo"}, ["build", "orion-worker"])]
  b2_prefix = "FROM rust:1.98-slim-bookworm AS b\nRUN curl -fsSL https://example.invalid/2026-10-31 && sha256sum -c sums && cargo build --bin orion-worker\nFROM debian:bookworm-slim\nCOPY --from=b /app/orion-worker /usr/local/bin/orion-worker\nCOPY --from=b /usr/local/bin/buck2 /usr/local/bin/buck2\n"
  b2_cmd = "CMD [\"orion-worker\",\"buck2-agent\",\"--state-root\",\"/var/lib/orion-buck2-state\"]\n"
  neg_cases = [
      ("env_spoof", "FROM rust:1.98-slim-bookworm AS b\nRUN cargo build --bin other\nFROM debian:bookworm-slim\nENV BIN=orion-server\nCOPY --from=b /etc/hosts /tmp/x\nCMD [\"orion-server\"]\n"),
      ("echo_spoof", "FROM rust:1.98-slim-bookworm AS b\nRUN echo orion-server\nFROM debian:bookworm-slim\nCOPY --from=b /app/orion-server /usr/local/bin/orion-server\nCMD [\"orion-server\"]\n"),
      ("run_echo_cargo_spoof", "FROM rust:1.98-slim-bookworm AS b\nRUN echo \"cargo build --bin orion-server\"\nFROM debian:bookworm-slim\nCOPY --from=b /app/orion-server /usr/local/bin/orion-server\nCMD [\"orion-server\"]\n"),
      ("bad_copy_dst", "FROM rust:1.98-slim-bookworm AS b\nRUN cargo build --bin orion-server\nFROM debian:bookworm-slim\nCOPY --from=b /app/orion-server /tmp/unrelated\nCMD [\"orion-server\"]\n"),
      ("wrong_copy", "FROM rust:1.98-slim-bookworm AS b\nRUN cargo build --bin orion-server\nFROM debian:bookworm-slim\nCOPY --from=b /etc/passwd /etc/passwd\nCMD [\"orion-server\"]\n"),
      ("single_stage", "FROM debian:bookworm-slim\nRUN cargo build --bin orion-server\nCMD [\"orion-server\"]\n"),
      ("hc_none", b2_prefix + "HEALTHCHECK NONE\n" + b2_cmd),
      ("hc_false", b2_prefix + "HEALTHCHECK CMD false\n" + b2_cmd),
      ("hc_echo_spoof", b2_prefix + "HEALTHCHECK CMD echo 127.0.0.1:2730/health\n" + b2_cmd),
      ("hc_swallow_true", b2_prefix + "HEALTHCHECK CMD curl -fsS http://127.0.0.1:2730/health || true\n" + b2_cmd),
      ("hc_wrong_url", b2_prefix + "HEALTHCHECK CMD curl -fsS http://evil.invalid/?r=127.0.0.1:2730/health\n" + b2_cmd),
      ("hc_missing_fail_flag", b2_prefix + "HEALTHCHECK CMD curl -sS http://127.0.0.1:2730/health\n" + b2_cmd),
      ("hc_o_dash_f", b2_prefix + "HEALTHCHECK CMD curl -o -f -s http://127.0.0.1:2730/health\n" + b2_cmd),
  ]
  with tempfile.TemporaryDirectory() as td:
      for name, content in neg_cases:
          p = pathlib.Path(td) / name
          p.write_text(content)
          failed = False
          is_buck2 = name.startswith("hc_")
          pairs = [("orion-worker", "/usr/local/bin/orion-worker"), ("buck2", "/usr/local/bin/buck2")] if is_buck2 else [("orion-server", "/usr/local/bin/orion-server")]
          specs = b2_specs if is_buck2 else srv_specs
          cmds = ["buck2-agent", "/var/lib/orion-buck2-state"] if is_buck2 else ["orion-server"]
          try:
              check_multistage(p, pairs, specs, cmds, require_healthcheck=is_buck2)
          except AssertionError:
              failed = True
          assert failed, f"negative Dockerfile fixture {name} unexpectedly passed!"

  # 2. Validate actual 3 repo Dockerfiles
  check_multistage("deploy/Dockerfile.server", [("orion-server", "/usr/local/bin/orion-server")], [({"cargo"}, ["build", "orion-server"])], ["orion-server"])
  check_multistage("deploy/Dockerfile.worker", [("orion-worker", "/usr/local/bin/orion-worker"), ("orion-mst2-fixture", "/usr/local/bin/orion-mst2-fixture"), ("libra", "/usr/local/bin/libra")], [({"cargo"}, ["build", "orion-worker"]), ({"cargo"}, ["build", "orion-mst2-fixture"]), ({"cargo"}, ["build", "libra"])], ["orion-worker"])
  check_multistage("deploy/Dockerfile.buck2", [("orion-worker", "/usr/local/bin/orion-worker"), ("buck2", "/usr/local/bin/buck2")], b2_specs, ["buck2-agent", "/var/lib/orion-buck2-state"], require_healthcheck=True)
  print("OK: all 3 Dockerfiles and 13 negative fixtures validated")
  PY
    verify_503_probe_result() {
      local d_rc="$1" out="$2" obs="" p_rc=""
      if [ "$d_rc" -ne 0 ]; then
        echo "FAIL: docker run failed with exit code $d_rc" >&2
        return 1
      fi
      obs="$(printf "%s\n" "$out" | awk -F= "/^OBS_503=/{v=\$2} END{print v}")"
      if [ "$obs" != "1" ]; then
        echo "FAIL: HTTP 503 was never observed inside container (OBS_503=$obs)" >&2
        return 1
      fi
      p_rc="$(printf "%s\n" "$out" | awk -F= "/^PROBE_RC=/{v=\$2} END{print v}")"
      case "$p_rc" in
        ""|*[!0-9]*)
          echo "FAIL: missing or non-numeric probe exit code ($p_rc)" >&2
          return 1
          ;;
      esac
      if [ "$p_rc" -lt 1 ] || [ "$p_rc" -ge 126 ]; then
        echo "FAIL: probe failed with invalid exit code $p_rc (expected 1..125)" >&2
        return 1
      fi
      return 0
    }
    if verify_503_probe_result 125 "" 2>/dev/null; then echo "FAIL: mock docker rc=125 accepted" >&2; exit 1; fi
    if verify_503_probe_result 0 "$(printf "OBS_503=0\nPROBE_RC=22")" 2>/dev/null; then echo "FAIL: missing 503 accepted" >&2; exit 1; fi
    if verify_503_probe_result 0 "$(printf "OBS_503=1\nPROBE_RC=127")" 2>/dev/null; then echo "FAIL: shell error 127 accepted" >&2; exit 1; fi
    if verify_503_probe_result 0 "$(printf "OBS_503=1\nPROBE_RC=0")" 2>/dev/null; then echo "FAIL: rc=0 probe pass on 503 accepted" >&2; exit 1; fi
    verify_503_probe_result 0 "$(printf "OBS_503=1\nPROBE_RC=22")"
    if docker buildx version >/dev/null 2>&1; then
      docker buildx build --check -f deploy/Dockerfile.server .
      docker buildx build --check -f deploy/Dockerfile.buck2 .
      if [ -f ../libra/Cargo.toml ]; then
        docker buildx build --check --build-context libra=../libra -f deploy/Dockerfile.worker .
      fi
    fi
    if docker info >/dev/null 2>&1; then
      docker build -t orion-buck2-wk11-test -f deploy/Dockerfile.buck2 .
      HC_CID=""
      cleanup_wk11_img() {
        if [ -n "$HC_CID" ]; then docker rm -f "$HC_CID" >/dev/null 2>&1 || true; fi
        docker rmi -f orion-buck2-wk11-test >/dev/null 2>&1 || true
      }
      trap cleanup_wk11_img EXIT
      HC_JSON="$(docker inspect --format "{{json .Config.Healthcheck.Test}}" orion-buck2-wk11-test)"
      HC_CMD="$(python3 -c "import json,shlex,sys; t=json.loads(sys.argv[1]); assert t and t[0] in (chr(67)+chr(77)+chr(68),chr(67)+chr(77)+chr(68)+chr(45)+chr(83)+chr(72)+chr(69)+chr(76)+chr(76)); print(t[1] if t[0]==chr(67)+chr(77)+chr(68)+chr(45)+chr(83)+chr(72)+chr(69)+chr(76)+chr(76) else shlex.join(t[1:]))" "$HC_JSON")"
      if docker run --rm --entrypoint sh orion-buck2-wk11-test -c "$HC_CMD"; then
        echo "FAIL: actual HEALTHCHECK command unexpectedly succeeded with agent stopped" >&2
        exit 1
      fi
      set +e
      BAD_DOCKER_OUT="$(docker run --rm --entrypoint sh orion-buck2-wk11-nonexistent-neg -c "echo OBS_503=1; echo PROBE_RC=22" 2>&1)"
      BAD_DOCKER_RC=$?
      set -e
      if verify_503_probe_result "$BAD_DOCKER_RC" "$BAD_DOCKER_OUT" 2>/dev/null; then
        echo "FAIL: simulated docker run failure unexpectedly passed verify_503_probe_result" >&2
        exit 1
      fi
      DEG_JSON="$(python3 -c "import json; print(json.dumps({chr(114)+chr(101)+chr(97)+chr(115)+chr(111)+chr(110): chr(119)+chr(107)+chr(49)+chr(49)}))")"
      set +e
      OUT_503="$(docker run --rm --entrypoint sh orion-buck2-wk11-test -c "
        mkdir -p /tmp/deg && printf \"%s\" \"\$2\" > /tmp/deg/.agent_degraded.json
        orion-worker buck2-agent --listen 127.0.0.1:2730 --state-root /tmp/deg >/tmp/agent503.log 2>&1 &
        APID=\$!
        trap \"kill \$APID >/dev/null 2>&1 || true\" EXIT
        CODE=\"\"
        for _ in \$(seq 1 30); do
          CODE=\"\$(curl -s -o /dev/null -w \"%{http_code}\" http://127.0.0.1:2730/health || true)\"
          if [ \"\$CODE\" = \"503\" ]; then break; fi
          sleep 0.2
        done
        if [ \"\$CODE\" != \"503\" ]; then
          echo \"OBS_503=0\"
          exit 2
        fi
        echo \"OBS_503=1\"
        set +e
        sh -c \"\$1\" >/tmp/probe.out 2>/tmp/probe.err
        PROBE_RC=\$?
        set -e
        echo \"PROBE_RC=\$PROBE_RC\"
        exit 0
      " _ "$HC_CMD" "$DEG_JSON" 2>&1)"
      DOCKER_503_RC=$?
      set -e
      verify_503_probe_result "$DOCKER_503_RC" "$OUT_503"
      HC_CID="$(docker run -d orion-buck2-wk11-test)"
      for _ in $(seq 1 30); do
        ST="$(docker inspect --format "{{.State.Health.Status}}" "$HC_CID")"
        if [ "$ST" = "healthy" ]; then break; fi
        sleep 1
      done
      ST="$(docker inspect --format "{{.State.Health.Status}}" "$HC_CID")"
      [ "$ST" = "healthy" ] || { echo "FAIL: actual HEALTHCHECK did not become healthy ($ST)" >&2; exit 1; }
      docker exec "$HC_CID" sh -c "$HC_CMD"
    fi
  '
  ```
- [x] 以真實 **`scorpio config validate`**（正向介面，於存在 `scorpio` CLI 或 `../scorpiofs/Cargo.toml` 時執行，並於 `WK-12` 建置容器必跑）搭配明確**計劃白名單校驗（因 `scorpiofs` 原生載入器預設忽略廢棄／未知鍵，特此補充嚴拒未知鍵及負向測試）**驗證 `worker-scorpio.toml.example`；以 **`orion-worker check-env-file`** 驗證 `orion-worker.env.example` 並掃描零密鑰／私有路徑：
  ```bash
  bash -euo pipefail -c '
    if command -v scorpio >/dev/null 2>&1; then
      scorpio --config-path "$PWD/deploy/worker-scorpio.toml.example" config validate
    elif [ -f ../scorpiofs/Cargo.toml ]; then
      cargo run -q --manifest-path ../scorpiofs/Cargo.toml -- --config-path "$PWD/deploy/worker-scorpio.toml.example" config validate
    fi

    python3 - <<'"'"'PY'"'"'
  import pathlib, re, tomllib, urllib.parse

  # Additional strict unknown/retired key guard (complements scorpio native config validate)
  def validate_scorpio_toml(toml_txt):
      cfg = tomllib.loads(toml_txt)
      allowed_flat = {"store_path", "mst2_base_url", "mst2_auth_token", "log_level"}
      allowed_sections = {"server": {"store_path", "log_level"}, "mst2": {"base_url", "auth_token"}}
      assert cfg, "scorpio toml is empty"
      seen_url = None
      for k, v in cfg.items():
          if isinstance(v, dict):
              assert k in allowed_sections, f"unknown scorpiofs section: [{k}]"
              for sk, sv in v.items():
                  assert sk in allowed_sections[k], f"unknown scorpiofs key: [{k}].{sk}"
                  assert isinstance(sv, str) and not any(c in sv for c in "\0\r\n"), f"invalid value for [{k}].{sk}"
                  if (k, sk) == ("mst2", "base_url"):
                      seen_url = sv
                  if (k, sk) == ("mst2", "auth_token"):
                      assert sv == "", "mst2.auth_token in example must be empty"
          else:
              assert k in allowed_flat, f"unknown scorpiofs flat key: {k}"
              assert isinstance(v, str) and not any(c in v for c in "\0\r\n"), f"invalid value for {k}"
              if k == "mst2_base_url":
                  seen_url = v
              if k == "mst2_auth_token":
                  assert v == "", "mst2_auth_token in example must be empty"
      if seen_url is not None:
          u = urllib.parse.urlparse(seen_url)
          assert u.scheme in ("http", "https") and u.hostname, f"invalid mst2_base_url: {seen_url}"

  neg_ok = False
  try:
      validate_scorpio_toml("unknown_legacy_key = \"x\"\n")
  except AssertionError:
      neg_ok = True
  assert neg_ok, "negative scorpio toml key must fail"
  validate_scorpio_toml(pathlib.Path("deploy/worker-scorpio.toml.example").read_text())

  files = ["deploy/Dockerfile.server","deploy/Dockerfile.worker","deploy/Dockerfile.buck2","deploy/worker-scorpio.toml.example","deploy/orion-worker.env.example","docs/operations/worker.md"]
  hygiene_pat = re.compile(r"BEGIN [A-Z ]*PRIVATE KEY|eyJ[A-Za-z0-9_-]{10,}\.eyJ|ghp_[A-Za-z0-9]{20,}")
  for p in files:
      txt = pathlib.Path(p).read_text()
      assert not hygiene_pat.search(txt), f"secret pattern in {p}"
      assert "/home/" not in txt and "/run/media/" not in txt and "/Users/" not in txt, f"private path in {p}"
  w = pathlib.Path("docs/operations/worker.md").read_text()
  assert "ORION_WORKER_" in w and "worker-scorpio.toml" in w
  print("OK: scorpio config + additional strict whitelist + zero secrets/private paths")
  PY

    cargo run -q -p orion-worker --bin orion-worker -- check-env-file deploy/orion-worker.env.example
    TMP_NEG_ENV="$(mktemp)"
    trap "rm -f -- \"$TMP_NEG_ENV\"" EXIT
    {
      cat deploy/orion-worker.env.example
      printf "\nORION_WORKER_UNRECOGNIZED_KEY=1\n"
    } > "$TMP_NEG_ENV"
    if cargo run -q -p orion-worker --bin orion-worker -- check-env-file "$TMP_NEG_ENV"; then
      echo "FAIL: unrecognized key in env example loader unexpectedly passed" >&2
      exit 1
    fi
    echo "OK: orion-worker.env.example verified via real config loader and negative key rejected"
  '
  ```
- [x] `python3 -c 'import pathlib; g=[l.strip() for l in pathlib.Path(".gitignore").read_text().splitlines() if l.strip() and not l.lstrip().startswith("#")]; li=[l.strip() for l in pathlib.Path(".libraignore").read_text().splitlines() if l.strip() and not l.lstrip().startswith("#")]; assert g==li; print("OK: ignore parity")'` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-22`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/deploy/Dockerfile.server`、`orion2/deploy/Dockerfile.worker`、`orion2/deploy/Dockerfile.buck2`、`orion2/deploy/worker-scorpio.toml.example`、`orion2/deploy/orion-worker.env.example`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 8 檔（生產檔案 5 檔）

**Docs and compatibility impact:** `同卡新建 orion2/docs/operations/worker.md 記錄容器映像角色與 ORION_WORKER_* 設定表`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Buck2 2026-10-31 鎖定 SHA-256 校驗；零硬編碼密鑰與私有路徑`

**Performance budget:** `Inherited`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-dockerfiles-and-examples; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=5; scope=M; deps=WK-22; writeset=orion2-deploy-dockerfiles-examples; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-29: 交付四容器靜態 Compose 控制面服務（`postgres`、`rustfs`、`rustfs-init`、`orion-server`）與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `orion2/deploy/compose.worker.yaml` 並建立單一隔離橋接網路與控制面 4 個服務（`postgres`、`rustfs`、`rustfs-init`、`orion-server`），確保零 `docker.sock`／`network_mode: host` 與憑證參數化，驗證 `docker compose config --quiet`，並依 `ER-06` 同卡更新 `orion2/docs/operations/worker.md`。

**Out of scope:** 不包含 `mst2-fixture`、`scorpiofs`、`buck2` 與 `orion-worker` 服務（拆出至 `WK-32`）；不修改既有 `deploy/compose.yaml`。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-server` 透過 `WK-19` `ORION_ALLOW_CONTAINER_BRIDGE=1` 於隔離橋接網路啟動，並自 `/run/secrets:ro` 載入憑證 | `WK-19`、`ADR-WK-06` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.worker.yaml` 宣告單一隔離橋接網路並配置 `postgres` 服務與健康檢查（憑證參數化，零 `network_mode: host`）。
- [x] 配置 `rustfs` 服務與健康檢查（憑證參數化）。
- [x] 配置 `rustfs-init` 一次性初始化服務建立 `orion2` 專用 bucket。
- [x] 配置 `orion-server` 服務（`build.context: ..`、`Dockerfile.server`、`ORION_ALLOW_CONTAINER_BRIDGE=1`、掛載 `${ORION_SECRET_DIR:?}:/run/secrets:ro`、依賴 `postgres`/`rustfs-init` 就緒）。
- [x] 驗證本階段 `deploy/compose.worker.yaml` 零 `/var/run/docker.sock`、零 `network_mode: host`、零硬編碼密鑰與私有路徑（`GC-WK-03`）。
- [x] `docker compose -f deploy/compose.worker.yaml config --quiet` 驗證本階段控制面語法與插值退出碼 0。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md`，補充 `deploy/compose.worker.yaml` 控制面服務拓撲與橋接設定說明。

**Verification:**

- [x] `docker compose -f deploy/compose.worker.yaml config` 控制面靜態語法驗證：
  ```bash
  ORION_SECRET_DIR=/tmp/dummy-secrets \
    ORION_TEST_PG_PASSWORD=<dummy-pg> ORION_TEST_S3_ACCESS_KEY_ID=<dummy-ak> \
    ORION_TEST_S3_SECRET_ACCESS_KEY=<dummy-sk> \
    docker compose -f deploy/compose.worker.yaml config --quiet
  ```
- [x] 驗證控制面衛生（零 `docker.sock`、`network_mode`、私有路徑）且 `docs/operations/worker.md` 已更新：
  ```bash
  python3 -c 'import pathlib; y=pathlib.Path("deploy/compose.worker.yaml").read_text(); assert all(s in y for s in ("postgres:","rustfs:","rustfs-init:","orion-server:")); assert "/var/run/docker.sock" not in y and "network_mode" not in y and "/home/" not in y and "/run/media/" not in y; assert "compose.worker.yaml" in pathlib.Path("docs/operations/worker.md").read_text(); print("OK: compose.worker control-plane")'
  ```
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-11`

**Deliverables:** `orion2/deploy/compose.worker.yaml`

**Implementation write set:** `orion2/deploy/compose.worker.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 compose.worker.yaml 控制面拓撲`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `零硬編碼密鑰與私有路徑；零 docker.sock；零 network_mode: host`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-control-plane; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-11; writeset=orion2-deploy-worker-compose-cp; release=independent; split-from=WK-11; exception=N/A`

---

### Task WK-32: 補齊四容器靜態 Compose 執行端與 FUSE 服務（`mst2-fixture`、`scorpiofs`、`buck2`、`orion-worker`）與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/compose.worker.yaml` 加入 `mst2-fixture`、`scorpiofs`（`context: ../../scorpiofs`、`rshared`）、`buck2`（`rslave`）與 `orion-worker`（`rslave`）四個服務，驗證完整 8 服務 `docker compose config --quiet` 與已解析 `scorpiofs` build context 指向真實 `Dockerfile`，並依 `ER-06` 同卡更新 `orion2/docs/operations/worker.md`。

**Out of scope:** 不實作靜態檢查腳本（`WK-21`/`WK-23`）；不包含 `worker-compose-smoke.sh`（`WK-12`/`WK-30`/`WK-24`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 自 `orion2/deploy/` 解析同層 `scorpiofs` 須寫 `../../scorpiofs`；`scorpiofs` `rshared` 掛載要求宿主源目錄位於非 named-volume `shared` 掛載點 | `../scorpiofs/docker-compose.yml:133-176`、`../scorpiofs/deploy/README.md:101-120` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.worker.yaml` 加入 `mst2-fixture` 服務（以 `orion-mst2-fixture` 服務 `minimal_buck2` 目錄並附 `HEALTHCHECK`）。
- [x] 加入 `scorpiofs` 服務（`build.context: ../../scorpiofs`、`SCORPIO_MST2_BASE_URL=http://mst2-fixture:8090`、`/dev/fuse`、`SYS_ADMIN`/`DAC_READ_SEARCH`、`apparmor:unconfined`、`stop_grace_period: 45s`、`rshared` 掛載 `${SCORPIO_HOST_STORE_DIR:?}`）。
- [x] 加入 `buck2` 服務（`build.context: ..`、`Dockerfile.buck2`、`rslave` 掛載共享 `scorpiofs` 目錄、掛載持久命名卷 `orion-buck2-state:/var/lib/orion-buck2-state` 保存 `.agent_degraded.json`/`.reconcile_owner.json`/`.inflight_execs`，並於 `/var/lib/orion-worker/attempts` 掛載共享 attempt 卷 `orion-worker-attempts`）。
- [x] 加入 `orion-worker` 服務（`build.context: ..`、`Dockerfile.worker`、`additional_contexts: { libra: ../../libra }`、`ORION_WORKER_WORK_ROOT=/var/lib/orion-worker`、`rslave` 掛載共享 `scorpiofs` 目錄、於同路徑 `/var/lib/orion-worker/attempts` 掛載共享卷 `orion-worker-attempts`、掛載私有持久卷 `orion-worker-auth:/var/lib/orion-worker/auth` 保存認證與 `.boot_epoch`/`.worker_dirty_workspaces.json`、`depends_on` 全部上游服務 `service_healthy`）。
- [x] `docker compose -f deploy/compose.worker.yaml config --quiet` 驗證完整 8 服務語法、零 `docker.sock`/`network_mode: host` 與插值退出碼 0。
- [x] `docker compose -f deploy/compose.worker.yaml config --format json` 已解析之 `scorpiofs` `build.context` 包含實際 `Dockerfile` 且 `orion-worker` 與 `buck2` 同路徑掛載 `orion-worker-attempts`。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md`，補充 `scorpiofs` `rshared`/`rslave` 宿主非 named-volume `shared` 前提、共享卷 `/var/lib/orion-worker/attempts` 清理職責與四容器一鍵啟動步驟。

**Verification:**

- [x] 完整 8 服務 `docker compose -f deploy/compose.worker.yaml config` 靜態語法驗證：
  ```bash
  ORION_SECRET_DIR=/tmp/dummy-secrets SCORPIO_HOST_STORE_DIR=/tmp/dummy-store \
    ORION_TEST_PG_PASSWORD=<dummy-pg> ORION_TEST_S3_ACCESS_KEY_ID=<dummy-ak> \
    ORION_TEST_S3_SECRET_ACCESS_KEY=<dummy-sk> \
    docker compose -f deploy/compose.worker.yaml config --quiet
  ```
- [x] 確認已解析 `scorpiofs` build context 指向真實 `../scorpiofs/Dockerfile`，且 `orion-worker` 與 `buck2` 共掛相同路徑 `/var/lib/orion-worker/attempts`：
  ```bash
  ORION_SECRET_DIR=/tmp/dummy-secrets SCORPIO_HOST_STORE_DIR=/tmp/dummy-store \
    ORION_TEST_PG_PASSWORD=<dummy-pg> ORION_TEST_S3_ACCESS_KEY_ID=<dummy-ak> \
    ORION_TEST_S3_SECRET_ACCESS_KEY=<dummy-sk> \
    docker compose -f deploy/compose.worker.yaml config --format json | \
    python3 -c 'import json,pathlib,sys; c=json.load(sys.stdin); ctx=pathlib.Path(c["services"]["scorpiofs"]["build"]["context"]); assert (ctx/"Dockerfile").is_file(), ctx; wv={(v.get("source"),v.get("target")) for v in c["services"]["orion-worker"]["volumes"]}; bv={(v.get("source"),v.get("target")) for v in c["services"]["buck2"]["volumes"]}; assert ("orion-worker-attempts","/var/lib/orion-worker/attempts") in wv and ("orion-worker-attempts","/var/lib/orion-worker/attempts") in bv; print("OK:", ctx)'
  ```
- [x] 驗證完整 8 服務衛生（零 `docker.sock`/`network_mode`/私有路徑、含 `rshared`/`rslave`）與 `docs/operations/worker.md` 同步：
  ```bash
  python3 -c 'import pathlib; y=pathlib.Path("deploy/compose.worker.yaml").read_text(); assert all(s in y for s in ("mst2-fixture:","scorpiofs:","buck2:","orion-worker:","rshared","rslave")); assert "/var/run/docker.sock" not in y and "network_mode" not in y and "/home/" not in y and "/run/media/" not in y; w=pathlib.Path("docs/operations/worker.md").read_text(); assert "rshared" in w and "rslave" in w; print("OK: compose.worker runner+fuse")'
  ```
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-29`

**Deliverables:** `orion2/deploy/compose.worker.yaml`

**Implementation write set:** `orion2/deploy/compose.worker.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 rshared/rslave 宿主前提與四容器啟動步驟`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `零硬編碼密鑰與私有路徑；零 docker.sock；零 network_mode: host`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-runner-and-fuse; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=1; scope=M; deps=WK-29; writeset=orion2-deploy-worker-compose-rf; release=independent; split-from=WK-29; exception=N/A`

---

### Task WK-21: 交付部署與 Compose 靜態檢查器（`scripts/deploy/check-worker-deploy.sh` 預設與 `--check-compose`）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `scripts/deploy/check-worker-deploy.sh`，實作預設 worker 部署套件驗證（Dockerfile、`compose.worker.yaml` 與設定範例）、通用 `--check-compose <file> [--env-file <file>]` 檢查模式（覆蓋 `docker compose config --quiet`、零 `docker.sock`、零 `network_mode: host`、零密鑰／私有路徑與 `127.0.0.1` 端口限制）與對應 `--self-test`。

**Out of scope:** 不實作 `--check-docs` 與 `--check-status-allowlist`（`WK-23`）；不啟動容器（`WK-12`/`WK-27`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `WK-32`/`WK-31` 需要可複製之靜態 Compose 檢查命令（`G-05`） | `plan-template.md:309` |

**Acceptance criteria (5 atomic predicates):**

- [x] 預設模式驗證 `deploy/Dockerfile.{server,worker,buck2}`、`deploy/compose.worker.yaml`（含 `rshared`/`rslave` 與已解析 `scorpiofs` context 指向真實 `Dockerfile`）及範例設定檔。
- [x] `--check-compose <compose_file> [--env-file <env_file>]` 執行 `docker compose config --quiet` 驗證語法與插值。
- [x] `--check-compose` 拒絕硬編碼密鑰、私有絕對路徑、`/var/run/docker.sock` 與 `network_mode: host`。
- [x] `--check-compose` 驗證全部對外發布之宿主端口僅綁定 `127.0.0.1`。
- [x] `--self-test` 以暫存正／負向樣本驗證預設模式與 `--check-compose` 全部拒絕條件。

**Verification:**

- [x] `bash -n scripts/deploy/check-worker-deploy.sh` 退出碼 0。
- [x] `bash scripts/deploy/check-worker-deploy.sh --self-test` 退出碼 0。
- [x] `bash scripts/deploy/check-worker-deploy.sh` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-32`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/check-worker-deploy.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 3 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `N/A：內部靜態驗證工具`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `負向自測驗證拒絕 docker.sock、network_mode: host、非 loopback 端口、密鑰與私有路徑`

**Performance budget:** `靜態檢查耗時 <= 5s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-static-checker; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=3/8; landing=1; prod-files=1; scope=S; deps=WK-32; writeset=orion2-check-worker-deploy-compose; release=independent; split-from=WK-11; exception=N/A`

---

### Task WK-23: 擴展靜態檢查器支援 `--check-docs` 與 `--check-status-allowlist`

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `scripts/deploy/check-worker-deploy.sh` 新增文檔衛生檢查（`--check-docs <files...>`：零私有路徑、零密鑰樣式、相對連結可解析）與基於 `libra status --porcelain -z` 之狀態白名單守衛（`--check-status-allowlist <files...>`），並將正／負向暫存測試接入 `--self-test`。

**Out of scope:** 不修改任何被檢文檔本身（`WK-14`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `libra status --porcelain -z` 支援 NUL 分隔機器可讀狀態；`WK-14` 需以白名單與文檔衛生門驗收 | `../libra/src/command/status/input.rs:28-36,125-133`、`ER-11` |

**Acceptance criteria (4 atomic predicates):**

- [x] `--check-docs <files...>` 掃描並拒絕任何私有絕對路徑（使用者家目錄或本機掛載絕對路徑）與硬編碼密鑰樣式。
- [x] `--check-docs <files...>` 解析全部相對 Markdown 連結並拒絕斷鏈。
- [x] `--check-status-allowlist <files...>` 透過 `libra status --porcelain -z` 驗證所有工作樹變更嚴格位於白名單內。
- [x] `--self-test` 擴展覆蓋 `--check-docs`（壞連結／私有路徑）與 `--check-status-allowlist`（越界路徑）之正／負向暫存樣本。

**Verification:**

- [x] `bash -n scripts/deploy/check-worker-deploy.sh` 退出碼 0。
- [x] `bash scripts/deploy/check-worker-deploy.sh --self-test` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-21`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/check-worker-deploy.sh`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 3 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `N/A：內部靜態衛生檢查工具`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `NUL 安全解析 Libra 狀態，阻擋私有路徑與密鑰洩露（ER-11）`

**Performance budget:** `靜態檢查耗時 <= 5s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-docs-and-status-checker; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=1; prod-files=1; scope=S; deps=WK-21; writeset=orion2-check-worker-deploy-docs; release=independent; split-from=WK-21; exception=N/A`

---

### Task WK-12: 建立四容器離線 Smoke 正向主流程（預檢、`//smoke:ok`、`targets`、SSE、`rslave`、`trap` 與同卡文檔）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `scripts/deploy/worker-compose-smoke.sh` 正向主幹流程：校驗 `RUN_ID` 與 `DEP-02`/`DEP-WK-04`（含 `/dev/fuse`、`../scorpiofs/Dockerfile`、`findmnt` `shared` 傳播與排除 `/var/lib/docker/volumes`），於 `.tmp/test-infra/worker-smoke/${RUN_ID}/`（`0700`/`0600`）生成執行期憑證並以統一專案名 `-p "orion2-${RUN_ID}"` 拉起 `deploy/compose.worker.yaml`，實機驗證 `//smoke:ok` 建置成功、`targets` API、`//smoke:ok` SSE、`rslave` FUSE 可見性及 `trap` 完整 `down -v --remove-orphans` 回收；同卡更新 `docs/operations/worker.md`（`ER-06`）。

**Out of scope:** 不包含 `//smoke:fail` 與未知 `commit_sha` `500` 負向路徑（拆出至 `WK-30`）；不包含連續建置 CoW 隔離與 `scorpiofs` 重啟恢復（`WK-24`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `PT-05` 判據要求真實最小 Buck2 build 通過；`scorpiofs` `rshared` 掛載要求宿主源目錄位於非 named-volume `shared` 掛載點且 `common.sh:50` 規範專案名 `orion2-${RUN_ID}` | `orion2/docs/plan/plan-long.md:157`、`../scorpiofs/deploy/README.md:101-120`、`orion2/scripts/test-infra/common.sh:37-58` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [x] 啟動前校驗 `RUN_ID`（`^[a-z0-9][a-z0-9-]{0,48}$`）並預檢 `DEP-02` 與 `DEP-WK-04`（`/dev/fuse`、`../scorpiofs/Dockerfile`、`findmnt -no PROPAGATION` 含 `shared`、且排除 `/var/lib/docker/volumes` 下路徑），任一不符輸出 `BLOCKED: <dep>` 並回非零退出碼。
- [x] 於 `.tmp/test-infra/worker-smoke/${RUN_ID}/`（`0700`）動態生成 `0600` 測試憑證、`secrets/` 與 `runtime.env`，並以 `-p "orion2-${RUN_ID}" --env-file ... -f deploy/compose.worker.yaml up -d --build --wait` 一次性拉起全部靜態容器（含於 `scorpiofs` 實建容器內執行 `scorpio --config-path ... config validate` 實測設定）。
- [x] 驗證 `//smoke:ok` 任務達 `status=succeeded`。
- [x] 驗證 `//smoke:ok` 對應 `targets` API 狀態含 `success`。
- [x] 驗證 `//smoke:ok` 之 SSE 日誌串流回傳非空輸出。
- [x] 驗證 `buck2` 容器於建置期透過 `rslave` 實際見到 `scorpiofs` FUSE 掛載點。
- [x] 透過 `trap` 確保成功或失敗結束時 100% 攜帶同一 `--env-file` 執行 `docker compose -p "orion2-${RUN_ID}" ... down -v --remove-orphans`，待確認零殘留後刪除 `.tmp/test-infra/worker-smoke/${RUN_ID}` 與臨時共享掛載目錄。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `worker-compose-smoke.sh` 離線正向測試命令、前置檢查與排障說明。

**Verification:**

- [x] `bash -n scripts/deploy/worker-compose-smoke.sh` 退出碼 0。
- [x] `RUN_ID=wk12-smoke bash scripts/deploy/worker-compose-smoke.sh`（具備 `DEP-02` 與 `DEP-WK-04` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `bash scripts/deploy/check-worker-deploy.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-23`、`DEP-02`、`DEP-WK-04`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/worker-compose-smoke.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 worker-compose-smoke.sh 操作步驟`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `純離線 Starlark；憑證落於 0700/0600 忽略暫存目錄；結束自動 down -v 回收`

**Performance budget:** `單次 Compose smoke 總耗時 <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-smoke-core; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=2; prod-files=1; scope=S; deps=WK-23,DEP-02,DEP-WK-04; writeset=orion2-buck2-smoke-core; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-30: 擴展離線 Smoke 負向路徑（`//smoke:fail`、失敗 SSE、未知 `commit_sha` `500` 清理與同卡文檔）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `scripts/deploy/worker-compose-smoke.sh` 補齊實機負向路徑斷言：驗證 `//smoke:fail` 建置失敗狀態與 SSE 失敗日誌可讀，並驗證提交未知 `commit_sha` 時觸發 `scorpiofs` 實機 `500 SNAPSHOT_ERROR` fail-closed（絕不退回 `latest`）且留存之 `MountState::Failed` 條目隨即清除；依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含連續建置 CoW 隔離、三處空態驗證與 `scorpiofs` 容器重啟恢復（`WK-24`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs` 遇未知 `view_id` 回 HTTP `500` `SNAPSHOT_ERROR` 並留存 `MountState::Failed` 條目；`minimal_buck2` 定義 `//smoke:fail` 輸出診斷訊息並回非零退出碼 | `../scorpiofs/src/workspace/service.rs:383-391`、`WK-22` |

**Acceptance criteria (4 atomic predicates + ER-06 doc gate):**

- [x] 提交 `//smoke:fail` 任務並驗證達 `status=failed`。
- [x] 驗證 `//smoke:fail` 之失敗診斷日誌可經 SSE 端點讀取且非空。
- [x] 提交未知 `commit_sha` 任務，驗證 `scorpiofs` 實機回傳 `500 SNAPSHOT_ERROR` 且任務 fail-closed（絕不退回 `latest`）。
- [x] 驗證未知 `commit_sha` 失敗後留存之 `MountState::Failed` 條目隨即由 `orion-worker` 清除（`GET /v3/workspaces` 回空陣列 `[]`）。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 補充失敗建置診斷與未知 `commit_sha` `500 SNAPSHOT_ERROR` 處置說明。

**Verification:**

- [x] `bash -n scripts/deploy/worker-compose-smoke.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `RUN_ID=wk30-smoke bash scripts/deploy/worker-compose-smoke.sh`（具備 `DEP-02` 與 `DEP-WK-04` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-12`、`DEP-02`、`DEP-WK-04`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/worker-compose-smoke.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄失敗建置與 500 SNAPSHOT_ERROR 排障說明`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；未知 commit_sha 嚴格 fail-closed 絕不退回 latest`

**Performance budget:** `含負向路徑之 smoke <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-smoke-negative-paths; recovery=revert; complete=yes; self-contained=yes; AC=4/8; VER=2/8; landing=2; prod-files=1; scope=S; deps=WK-12,DEP-02,DEP-WK-04; writeset=orion2-buck2-smoke-negative; release=independent; split-from=WK-12; exception=N/A`

---

### Task WK-24: 擴展離線 Smoke CoW 隔離、三處空態、`scorpiofs` 重啟恢復與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `scripts/deploy/worker-compose-smoke.sh` 補齊 CoW 隔離與重啟恢復斷言（連續建置零交叉污染、`GET /v3/workspaces` 空陣列、共享 `<store>/workspaces-v3` 為空、`buck2` `/var/lib/orion-buck2-state` 為空，以及 `scorpiofs` 容器中斷重啟後 `orion-worker` 磁碟恢復），並依 `ER-06` 同卡更新 `docs/operations/worker.md` 補齊長期運行 `scorpiofs` store 清理與重啟排障手冊。

**Out of scope:** 不包含 `mega2`/`megaui` 全鏈路調試編排（`WK-13`/`WK-31`/`WK-27`/`WK-25`/`WK-26`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `scorpiofs` 重啟清空記憶體 `entries` 須靠磁碟掃描核對；每任務 CoW `upper` 層與 `buck2` 隔離狀態須零殘留 | `../scorpiofs/src/workspace/service.rs:159-167`、`ADR-WK-04`、`ADR-WK-06` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] 連續執行兩次建置（首次於工作區寫入暫存檔），驗證第二次建置工作區無第一次殘留（CoW 隔離零交叉污染）。
- [x] 任務結束後驗證 `GET /v3/workspaces` 回傳空陣列 `[]`。
- [x] 任務結束後驗證共享 `<store>/workspaces-v3` 目錄為空（零孤兒工作區殘留）。
- [x] 任務結束後驗證 `buck2` 容器 `/var/lib/orion-buck2-state` 目錄為空（零孤兒狀態殘留）。
- [x] 中斷並重啟 `scorpiofs` 容器後重啟 `orion-worker`，驗證啟動磁碟掃描與恢復邏輯正常運作（後續建置成功或對失效掛載正確 fail-closed）。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 補齊 `scorpiofs` 重啟恢復、可選 `libra` 後端切換與長期運行 store 清理步驟。

**Verification:**

- [x] `bash -n scripts/deploy/worker-compose-smoke.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `RUN_ID=wk24-smoke bash scripts/deploy/worker-compose-smoke.sh`（具備 `DEP-02` 與 `DEP-WK-04` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-30`、`DEP-02`、`DEP-WK-04`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/worker-compose-smoke.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 補齊 scorpiofs 故障恢復與 store 清理手冊`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；測試結束由 trap 完整回收`

**Performance budget:** `含隔離與重啟演練之完整 smoke <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-compose-smoke-isolation-restart; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=1; scope=S; deps=WK-30,DEP-02,DEP-WK-04; writeset=orion2-buck2-smoke-faults; release=independent; split-from=WK-12; exception=N/A`

---

### Task WK-13: 交付全鏈路調試 Compose `mega2` 服務組（5 服務＋MST/2＋`${VAR:?}`）與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `orion2/deploy/compose.fullstack-debug.yaml` 並建立單一隔離橋接網路與 `mega2` 服務組（`mega2-postgres`、`mega2-redis`、`mega2-rustfs`、`mega2-rustfs-init`、`mega2` 含 `MEGA_MST2__ENABLED=true`、僅綁定 `127.0.0.1:9000`），所有憑證參數化為 `${VAR:?}`，並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含 `megaui`（`WK-33`）、`orion-server`（`WK-34`）與 `scorpiofs`/`buck2`/`orion-worker`（`WK-31`）；不修改 `../mega2` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `../mega2/Dockerfile` 與 `../mega2/linux-megaui-compose.yml` 定義 Mega2 及其資料面依賴與 `MEGA_MST2__ENABLED=true` | `../mega2/linux-megaui-compose.yml:25-182` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.fullstack-debug.yaml` 宣告單一隔離橋接網路並配置 `mega2-postgres` 服務與健康檢查（零 `network_mode: host`）。
- [x] 配置 `mega2-redis` 服務與健康檢查。
- [x] 配置 `mega2-rustfs` 服務與健康檢查。
- [x] 配置 `mega2-rustfs-init` 一次性初始化服務建立 Mega2 專用 S3 bucket。
- [x] 配置 `mega2` 服務（`build.context: ../../mega2`、`MEGA_MST2__ENABLED=true`、依賴上述資料面就緒、僅綁定 `127.0.0.1:9000`）。
- [x] 驗證本階段所有 `mega2` 憑證參數化為 `${VAR:?}`（零硬編碼密鑰與私有路徑）。
- [x] `docker compose -f deploy/compose.fullstack-debug.yaml --env-file ... config --quiet` 驗證本階段語法退出碼 0。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄全鏈路調試 `mega2`（MST/2）服務組與 `127.0.0.1:9000` 調試端口。

**Verification:**

- [x] 可複製之全鏈路 `mega2` Compose 語法與衛生驗證：
  ```bash
  bash -euo pipefail -c '
    TMP_ENV="$(mktemp)"
    trap "rm -f -- \"$TMP_ENV\"" EXIT
    cat > "$TMP_ENV" <<'"'"'EOF'"'"'
  MEGA2_PG_PASSWORD=<dummy-mega2-pg>
  MEGA2_S3_ACCESS_KEY=<dummy-mega2-ak>
  MEGA2_S3_SECRET_KEY=<dummy-mega2-sk>
  EOF
    bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"
  '
  ```
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-24`

**Deliverables:** `orion2/deploy/compose.fullstack-debug.yaml`

**Implementation write set:** `orion2/deploy/compose.fullstack-debug.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄全鏈路 mega2 服務組與 127.0.0.1:9000`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `僅綁定 127.0.0.1:9000；全部憑證參數化為 ${VAR:?}；單一橋接網路零 network_mode: host`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-mega2-stack; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-24; writeset=orion2-fullstack-debug-mega2; release=independent; split-from=N/A; exception=N/A`

---

### Task WK-33: 補齊全鏈路調試 Compose `megaui` 服務組（`megaui-db-init`、`megaui-collab`、`megaui`）與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/compose.fullstack-debug.yaml` 加入 `megaui` 三服務（`megaui-db-init`、`megaui-collab` 僅綁定 `127.0.0.1:7002`、`megaui` 僅綁定 `127.0.0.1:7001`），所有憑證參數化為 `${VAR:?}`，並依 `ER-06` 同卡更新 `docs/operations/worker.md` 記錄 `megaui` 端口與 `INT-14`～`INT-20` 接軌邊界。

**Out of scope:** 不包含 `orion-server`（`WK-34`）與 `scorpiofs`/`buck2`/`orion-worker`（`WK-31`）；不修改 `../megaui` 源碼；不實作 MegaUI 瀏覽器建置頁→Orion2 BFF（屬 `INT-14`～`INT-20`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `../megaui/apps/web/Dockerfile`（`db-init`/`runner`）與 `../megaui/apps/collab-server/Dockerfile` 提供 MegaUI 容器建置檔 | `../megaui/apps/web/Dockerfile:58-97`、`../mega2/linux-megaui-compose.yml:183-236` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.fullstack-debug.yaml` 加入 `megaui-db-init` 一次性初始化服務（`build.context: ../../megaui`、`apps/web/Dockerfile` `target: db-init`）。
- [x] 加入 `megaui-collab` 服務（`build.context: ../../megaui`、`apps/collab-server/Dockerfile`、僅綁定 `127.0.0.1:7002` 並附健康檢查）。
- [x] 加入 `megaui` Web 服務（`build.context: ../../megaui`、`apps/web/Dockerfile` `target: runner`、僅綁定 `127.0.0.1:7001` 並附健康檢查）。
- [x] 驗證本階段新增之全部 `megaui` 憑證參數化為 `${VAR:?}`（零硬編碼密鑰、零 `network_mode: host`）。
- [x] 通過 `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file ...` 驗證退出碼 0。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `megaui`（`7001`/`7002`）服務組與 `INT-14`～`INT-20` 接軌邊界。

**Verification:**

- [x] 可複製之全鏈路 `mega2`＋`megaui` Compose 校驗：
  ```bash
  bash -euo pipefail -c '
    TMP_ENV="$(mktemp)"
    trap "rm -f -- \"$TMP_ENV\"" EXIT
    cat > "$TMP_ENV" <<'"'"'EOF'"'"'
  MEGA2_PG_PASSWORD=<dummy-mega2-pg>
  MEGA2_S3_ACCESS_KEY=<dummy-mega2-ak>
  MEGA2_S3_SECRET_KEY=<dummy-mega2-sk>
  MEGAUI_AUTH_SECRET=<dummy-megaui-auth-secret>
  MEGAUI_COLLAB_TOKEN=<dummy-megaui-collab-token>
  MEGAUI_MAIL_BEARER=<dummy-megaui-mail-bearer>
  EOF
    bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"
  '
  ```
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-13`

**Deliverables:** `orion2/deploy/compose.fullstack-debug.yaml`

**Implementation write set:** `orion2/deploy/compose.fullstack-debug.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 megaui 7001/7002 與 INT-14～INT-20 邊界`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `僅綁定 127.0.0.1:7001/7002；全部憑證參數化為 ${VAR:?}`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-megaui-stack; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-13; writeset=orion2-fullstack-debug-megaui; release=independent; split-from=WK-13; exception=N/A`

---

### Task WK-34: 補齊全鏈路調試 Compose `orion-server` 服務組（4 服務＋`GC-13` 分庫分桶）與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/compose.fullstack-debug.yaml` 加入獨立之 `orion-postgres`、`orion-rustfs`、`orion-rustfs-init` 與 `orion-server`（`ORION_ALLOW_CONTAINER_BRIDGE=1`、僅綁定 `127.0.0.1:8080`），嚴守 `GC-13` 與 `mega2` 資料庫及物件儲存完全分離，並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含 `scorpiofs`/`buck2`/`orion-worker` 接線（`WK-31`）；不包含 `fullstack-debug.sh`（`WK-27`/`WK-25`/`WK-26`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `GC-13` 要求 `orion2` 嚴格使用獨立資料庫與物件儲存 bucket，絕不與 `mega2` 共用 | `plan-template.md:187`、`WK-19` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.fullstack-debug.yaml` 加入 `orion-postgres` 獨立資料庫服務與健康檢查（憑證參數化為 `${VAR:?}`）。
- [x] 加入 `orion-rustfs` 獨立物件儲存服務與健康檢查（憑證參數化為 `${VAR:?}`）。
- [x] 加入 `orion-rustfs-init` 一次性初始化服務建立 Orion2 專用 bucket。
- [x] 加入 `orion-server` 服務（`build.context: ..`、`Dockerfile.server`、`ORION_ALLOW_CONTAINER_BRIDGE=1`、掛載 `${ORION_SECRET_DIR:?}:/run/secrets:ro`、僅綁定 `127.0.0.1:8080`）。
- [x] 驗證 `orion-server` 與 `mega2` 嚴格分離資料庫實例與 S3 bucket，絕不共用（`GC-13`）。
- [x] 通過 `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file ...` 驗證退出碼 0。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄全鏈路 `orion-server`（`127.0.0.1:8080`）與 `GC-13` 分庫分桶設計。

**Verification:**

- [x] 可複製之全鏈路 `mega2`＋`megaui`＋`orion-server` Compose 校驗：
  ```bash
  bash -euo pipefail -c '
    TMP_ENV="$(mktemp)"
    trap "rm -f -- \"$TMP_ENV\"" EXIT
    cat > "$TMP_ENV" <<'"'"'EOF'"'"'
  ORION_SECRET_DIR=/tmp/dummy-orion-secrets
  MEGA2_PG_PASSWORD=<dummy-mega2-pg>
  MEGA2_S3_ACCESS_KEY=<dummy-mega2-ak>
  MEGA2_S3_SECRET_KEY=<dummy-mega2-sk>
  MEGAUI_AUTH_SECRET=<dummy-megaui-auth-secret>
  MEGAUI_COLLAB_TOKEN=<dummy-megaui-collab-token>
  MEGAUI_MAIL_BEARER=<dummy-megaui-mail-bearer>
  ORION_PG_PASSWORD=<dummy-orion-pg>
  ORION_S3_ACCESS_KEY=<dummy-orion-ak>
  ORION_S3_SECRET_KEY=<dummy-orion-sk>
  EOF
    bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"
  '
  ```
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-33`

**Deliverables:** `orion2/deploy/compose.fullstack-debug.yaml`

**Implementation write set:** `orion2/deploy/compose.fullstack-debug.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 orion-server 8080 與 GC-13 隔離設計`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `mega2 與 orion2 嚴格分庫分桶（GC-13）；僅綁定 127.0.0.1:8080`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-orion-server-stack; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-33; writeset=orion2-fullstack-debug-orion-server; release=independent; split-from=WK-13; exception=N/A`

---

### Task WK-31: 補齊全鏈路調試 Compose 執行端接線（`scorpiofs`、`buck2`、`orion-worker`、`127.0.0.1` 5 埠、`${VAR:?}` 與同卡文檔）

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/deploy/compose.fullstack-debug.yaml` 加入 `scorpiofs`（對接 `http://mega2:8000`、`rshared`、`127.0.0.1:2725`）、`buck2`（`rslave`）與 `orion-worker`（`rslave`），鎖定全部 5 個宿主對外端口僅綁定 `127.0.0.1`、零 `/var/run/docker.sock`／`network_mode: host`、全部憑證參數化為 `${VAR:?}` 且通過 `check-worker-deploy.sh --check-compose`，並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含 `fullstack-debug.sh` 生命週期與煙霧腳本（`WK-27`/`WK-25`/`WK-26`）；不修改 `../scorpiofs` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `../scorpiofs/docker-compose.yml:87-176` 定義 `scorpiofs` 對接上游 `SCORPIO_MST2_BASE_URL` 與 `rshared` 共享掛載模式 | `../scorpiofs/docker-compose.yml:87-176`、`ADR-WK-06` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [x] 在 `deploy/compose.fullstack-debug.yaml` 加入 `scorpiofs` 服務（`context: ../../scorpiofs`、`SCORPIO_MST2_BASE_URL=http://mega2:8000`、`/dev/fuse`、`SYS_ADMIN`/`DAC_READ_SEARCH`、`apparmor:unconfined`、`rshared`、僅綁定 `127.0.0.1:2725`）。
- [x] 加入 `buck2` 服務（`context: ..`、`Dockerfile.buck2`、`rslave` 掛載共享 `scorpiofs` 目錄、掛載持久命名卷 `orion-buck2-state:/var/lib/orion-buck2-state` 保存 `.agent_degraded.json`/`.reconcile_owner.json`/`.inflight_execs`，並於 `/var/lib/orion-worker/attempts` 掛載共享卷 `orion-worker-attempts`）。
- [x] 加入 `orion-worker` 服務（`context: ..`、`Dockerfile.worker`、`additional_contexts: { libra: ../../libra }`、`ORION_WORKER_WORK_ROOT=/var/lib/orion-worker`、`rslave` 掛載共享 `scorpiofs` 目錄、同路徑 `/var/lib/orion-worker/attempts` 掛載共享卷 `orion-worker-attempts`、掛載私有持久卷 `orion-worker-auth:/var/lib/orion-worker/auth` 保存認證與 `.boot_epoch`/`.worker_dirty_workspaces.json`、連接 `orion-server`/`scorpiofs`/`buck2`）。
- [x] 全檔驗證零 `/var/run/docker.sock` 掛載且零 `network_mode: host`。
- [x] 全部 5 個宿主對外調試連接埠僅綁定 `127.0.0.1`（MegaUI `7001`、Collab `7002`、Orion2 `8080`、Mega2 `9000`、ScorpioFS `2725`）。
- [x] 全檔全部憑證與路徑參數化為 `${VAR:?}`，零硬編碼密鑰與私有路徑。
- [x] 通過 `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file ...` 完整靜態校驗。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 補齊 `scorpiofs`/`buck2`/`orion-worker` 全鏈路接線與 `127.0.0.1` 5 埠調試清單。

**Verification:**

- [x] 可複製之全鏈路 Compose 完整靜態結構與密鑰校驗：
  ```bash
  bash -euo pipefail -c '
    TMP_ENV="$(mktemp)"
    trap "rm -f -- \"$TMP_ENV\"" EXIT
    cat > "$TMP_ENV" <<'"'"'EOF'"'"'
  ORION_SECRET_DIR=/tmp/dummy-orion-secrets
  SCORPIO_HOST_STORE_DIR=/tmp/dummy-scorpio-store
  MEGA2_PG_PASSWORD=<dummy-mega2-pg>
  MEGA2_S3_ACCESS_KEY=<dummy-mega2-ak>
  MEGA2_S3_SECRET_KEY=<dummy-mega2-sk>
  MEGAUI_AUTH_SECRET=<dummy-megaui-auth-secret>
  MEGAUI_COLLAB_TOKEN=<dummy-megaui-collab-token>
  MEGAUI_MAIL_BEARER=<dummy-megaui-mail-bearer>
  ORION_PG_PASSWORD=<dummy-orion-pg>
  ORION_S3_ACCESS_KEY=<dummy-orion-ak>
  ORION_S3_SECRET_KEY=<dummy-orion-sk>
  EOF
    bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"
  '
  ```
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-34`

**Deliverables:** `orion2/deploy/compose.fullstack-debug.yaml`

**Implementation write set:** `orion2/deploy/compose.fullstack-debug.yaml`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 scorpiofs/buck2/worker 全鏈路接線與 127.0.0.1 端口表`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `全宿主端口僅綁定 127.0.0.1；零 docker.sock；零硬編碼密鑰與私有路徑`

**Performance budget:** `靜態 Compose 解析 <= 5s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-worker-wiring; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-34; writeset=orion2-fullstack-debug-wiring; release=independent; split-from=WK-13; exception=N/A`

---

### Task WK-27: 實作 `fullstack-debug.sh` `up`/`down` 生命週期、可控失敗勾子、同 `RUN_ID` 新 shell 回收與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 新增 `orion2/scripts/deploy/fullstack-debug.sh` 的 `up` 與 `down` 子命令：實作前置依賴檢查、`0700`/`0600` `.tmp/test-infra/fullstack-debug/${RUN_ID}/runtime.env` 動態憑證生成、統一 `-p "orion2-${RUN_ID}" --env-file ...` 啟動與完整回收，提供明確的測試勾子 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1`（於資料面容器啟動就緒且寫入 `partial-up.marker` 後印出 `PARTIAL_UP_SIMULATED` 並退出碼 `42`），實測同 `RUN_ID` 新 shell `down` 與部分啟動失敗後同 `RUN_ID` `down` 回收（以獨立賦值嚴格檢查每個 `docker` 查詢退出碼，並設失敗清理 `trap` 保留原退出碼），並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含 `smoke` 子命令之 6 服務健康探針與 `mega2` 推碼真實建置（`WK-25`/`WK-26`）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `compose.fullstack-debug.yaml` 憑證全為 `${VAR:?}`，所有 `docker compose` 呼叫（含新 shell 與失敗後 `down`）皆須傳入 `--env-file` | `WK-13`、`WK-33`、`WK-34`、`WK-31`、`ADR-WK-06` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] `up` 校驗 `RUN_ID` 並預檢 `DEP-02`、`DEP-WK-04`（`/dev/fuse`、`../scorpiofs/Dockerfile`、`findmnt` `shared` 與排除 `/var/lib/docker/volumes`）及 `DEP-WK-05`（三個同層 Dockerfile），缺失即輸出 `BLOCKED: <dep>` 並回非零退出碼。
- [x] `up` 於 `0700` `.tmp/test-infra/fullstack-debug/${RUN_ID}/` 動態生成 `0600` `runtime.env` 與 `secrets/`，以 `-p "orion2-${RUN_ID}" --env-file "${STATE_DIR}/runtime.env" -f deploy/compose.fullstack-debug.yaml up -d --build --wait` 拉起全堆疊並列印全部 `127.0.0.1` 調試位址。
- [x] `up` 實作可控部分啟動失敗勾子 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1`：在資料面容器（`mega2-postgres`/`mega2-redis`/`mega2-rustfs`/`orion-postgres`/`orion-rustfs`）拉起並寫入 `${STATE_DIR}/partial-up.marker` 後輸出 `PARTIAL_UP_SIMULATED` 並以固定退出碼 `42` 失敗。
- [x] `down` 讀取既有 `${STATE_DIR}/runtime.env`（若缺失則產生非秘密插值佔位檔）並傳入 `--env-file` 執行 `docker compose -p "orion2-${RUN_ID}" ... down -v --remove-orphans`，待確認零容器／卷／網路殘留後刪除 `${STATE_DIR}` 與共享掛載目錄。
- [x] 實測同 `RUN_ID` 正常啟動後於乾淨新 shell（`env -i`）執行 `down`，驗證全部容器、卷、網路與狀態目錄完全清除。
- [x] 實測 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` 精確回傳退出碼 `42`、存在 `partial-up.marker` 與已啟動資料面容器後，於乾淨新 shell 以同 `RUN_ID` 執行 `down` 驗證全部容器、卷、網路與狀態目錄完全清除。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `fullstack-debug.sh up`／`down` 操作步驟與環境清理說明。

**Verification:**

- [x] `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] 嚴格 `set -euo pipefail` 同 `RUN_ID` 新 shell 與部分啟動失敗後 `down` 驗證（每個 `docker` 查詢以獨立變數賦值捕獲退出碼，並註冊失敗最佳努力清理 `trap` 以保留原退出碼且不遺留容器／卷／狀態目錄；具備 `DEP-02`/`DEP-WK-04`/`DEP-WK-05` 時退出碼 0，缺失前置則卡標 `blocked`）：
  ```bash
  bash -euo pipefail -c '
    cleanup_on_failure() {
      local orig_rc=$?
      if [ "$orig_rc" -ne 0 ]; then
        set +e
        for rid in wk27-updown wk27-failup; do
          env -i PATH="$PATH" HOME="$HOME" RUN_ID="$rid" bash scripts/deploy/fullstack-debug.sh down >/dev/null 2>&1 || true
        done
      fi
      exit "$orig_rc"
    }
    trap cleanup_on_failure EXIT

    RUN_ID=wk27-updown bash scripts/deploy/fullstack-debug.sh up
    env -i PATH="$PATH" HOME="$HOME" RUN_ID=wk27-updown bash scripts/deploy/fullstack-debug.sh down
    containers="$(docker ps -aq --filter label=com.docker.compose.project=orion2-wk27-updown)"
    test -z "$containers"
    volumes="$(docker volume ls -q --filter label=com.docker.compose.project=orion2-wk27-updown)"
    test -z "$volumes"
    networks="$(docker network ls -q --filter label=com.docker.compose.project=orion2-wk27-updown)"
    test -z "$networks"
    test ! -e .tmp/test-infra/fullstack-debug/wk27-updown

    set +e
    RUN_ID=wk27-failup FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1 bash scripts/deploy/fullstack-debug.sh up
    rc=$?
    set -e
    if [ "$rc" -ne 42 ]; then
      echo "FAIL: expected exit 42 from partial-up hook, got $rc" >&2
      exit 1
    fi
    test -f .tmp/test-infra/fullstack-debug/wk27-failup/partial-up.marker
    partial_containers="$(docker ps -aq --filter label=com.docker.compose.project=orion2-wk27-failup)"
    test -n "$partial_containers"
    env -i PATH="$PATH" HOME="$HOME" RUN_ID=wk27-failup bash scripts/deploy/fullstack-debug.sh down
    containers="$(docker ps -aq --filter label=com.docker.compose.project=orion2-wk27-failup)"
    test -z "$containers"
    volumes="$(docker volume ls -q --filter label=com.docker.compose.project=orion2-wk27-failup)"
    test -z "$volumes"
    networks="$(docker network ls -q --filter label=com.docker.compose.project=orion2-wk27-failup)"
    test -z "$networks"
    test ! -e .tmp/test-infra/fullstack-debug/wk27-failup
    echo "OK: fresh-shell and partial-up-failure teardowns verified"
  '
  ```
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-31`、`DEP-02`、`DEP-WK-04`、`DEP-WK-05`

**Deliverables:** `orion2/scripts/deploy/fullstack-debug.sh`

**Implementation write set:** `orion2/scripts/deploy/fullstack-debug.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 fullstack-debug.sh up/down 指令`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `執行期 .tmp/test-infra/... 0700/0600 動態憑證；down 驗證零殘留後方刪狀態目錄`

**Performance budget:** `鏡像快取命中時 up 就緒 <= 180s`

**Estimated scope:** `M`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-up-down; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=2/8; landing=2; prod-files=1; scope=M; deps=WK-31,DEP-02,DEP-WK-04,DEP-WK-05; writeset=orion2-fullstack-debug-up-down; release=independent; split-from=WK-13; exception=N/A`

---

### Task WK-25: 實作 `fullstack-debug.sh smoke` 6 服務健康探針、`trap` 清理與同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 在 `orion2/scripts/deploy/fullstack-debug.sh` 新增 `smoke` 子命令基礎檢查：拉起全鏈路調試環境並透過 `trap` 綁定同 `RUN_ID` `down`，逐一驗證 6 大核心服務健康探針（`mega2`、`megaui`、`megaui-collab`、`orion-server`、`scorpiofs`、`buck2`），並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不包含 `mega2` 推碼與跨服務真實建置執行驗證（拆出至 `WK-26`）；不宣稱 MegaUI 瀏覽器建置頁→Orion2 BFF 互動（由 `INT-14`～`INT-20` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `mega2`/`megaui`/`megaui-collab`/`orion-server`/`scorpiofs`/`buck2` 各有明確 HTTP 健康端點 | `../mega2/linux-megaui-compose.yml:183-235`、`../scorpiofs/docker-compose.yml:127,175`、`WK-11` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [x] `smoke` 驗證 `mega2` `GET http://127.0.0.1:9000/api/v2/snapshots/capabilities` 回傳 HTTP 200。
- [x] `smoke` 驗證 `megaui` `GET http://127.0.0.1:7001/api/health` 回傳 HTTP 200。
- [x] `smoke` 驗證 `megaui-collab` `GET http://127.0.0.1:7002/health` 回傳 HTTP 200。
- [x] `smoke` 驗證 `orion-server` `GET http://127.0.0.1:8080/v1/ready` 回傳 HTTP 200。
- [x] `smoke` 驗證 `scorpiofs` `GET http://127.0.0.1:2725/health` 回傳 HTTP 200。
- [x] `smoke` 驗證 `buck2` 內網 `GET http://buck2:2730/health` 回傳 HTTP 200。
- [x] `smoke` 透過 `trap` 確保成功或失敗結束皆自動執行同 `RUN_ID` `fullstack-debug.sh down`，結束後零殘留容器／卷／狀態目錄。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `fullstack-debug.sh smoke` 6 服務健康探針驗證流程。

**Verification:**

- [x] `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `RUN_ID=wk25-health bash scripts/deploy/fullstack-debug.sh smoke`（具備 `DEP-02`、`DEP-WK-04`、`DEP-WK-05` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-27`、`DEP-02`、`DEP-WK-04`、`DEP-WK-05`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/fullstack-debug.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 fullstack-debug.sh smoke 健康檢查`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `所有探針僅訪問 loopback 與隔離內網；結束由 trap 自動 down -v 回收`

**Performance budget:** `鏡像快取命中時 smoke <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-smoke-health; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=2/8; landing=2; prod-files=1; scope=S; deps=WK-27,DEP-02,DEP-WK-04,DEP-WK-05; writeset=orion2-fullstack-debug-smoke-health; release=independent; split-from=WK-13; exception=N/A`

---

### Task WK-26: 擴展 `fullstack-debug.sh smoke` 推碼 `mega2` 與端對端真實建置驗證及同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 擴展 `orion2/scripts/deploy/fullstack-debug.sh smoke`：在 6 服務就緒後將最小離線 Starlark Buck2 fixture 推送至實機 `mega2` `/project` 取得 `commit_sha`，以動態簽發之短效 HTTP JWT 向 `orion-server` 提交真實 `//smoke:ok` 任務，驗證 `mega2 → scorpiofs → orion-server → orion-worker → buck2` 建置成功、SSE 日誌非空與工作區清空，並依 `ER-06` 同卡更新 `docs/operations/worker.md`。

**Out of scope:** 不實作或宣稱 MegaUI 瀏覽器建置頁→Orion2 BFF 互動（由 `plan-20261119-mega-integration.md` `INT-14`～`INT-20` 承接）。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `../scorpiofs/tests/mst2-e2e/acceptance.sh:71-95` 驗證推送至開啟 `MEGA_MST2__ENABLED=true` 之 live `mega2` `/project` 後即時發布 MST/2 快照 | `../scorpiofs/tests/mst2-e2e/acceptance.sh:71-95` |

**Acceptance criteria (5 atomic predicates + ER-06 doc gate):**

- [x] `smoke` 將 `crates/orion-worker/tests/fixtures/minimal_buck2/` 推送至實機 `mega2` `/project` 並擷取有效 40 或 64 位小寫 hex `commit_sha`。
- [x] `smoke` 使用動態簽發之短效 HTTP JWT 向 `orion-server` 成功提交 `POST /v1/tasks`（`source = { repo_path: "/project", commit_sha }`、`targets = ["//smoke:ok"]`）。
- [x] 驗證任務經實機 `scorpiofs`（對接 `mega2` MST/2）＋`orion-worker`＋`buck2` 執行並進入 `status=succeeded`。
- [x] 驗證 `GET /v1/attempts/{attempt_id}/logs`（SSE）回傳非空建置日誌。
- [x] 驗證建置完成後 `GET http://127.0.0.1:2725/v3/workspaces` 回傳空陣列 `[]` 且結束時經 `trap` 完整回收。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄全鏈路推碼建置驗證步驟與預期輸出。

**Verification:**

- [x] `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `RUN_ID=wk26-e2e bash scripts/deploy/fullstack-debug.sh smoke`（具備 `DEP-02`、`DEP-WK-04`、`DEP-WK-05` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-25`、`DEP-02`、`DEP-WK-04`、`DEP-WK-05`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/scripts/deploy/fullstack-debug.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 mega2→scorpiofs→orion→buck2 全鏈路實測步驟`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `僅使用執行期動態短效 JWT；結束由 trap 自動 down -v 回收`

**Performance budget:** `鏡像快取命中時完整 smoke <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-fullstack-debug-smoke-build; recovery=revert; complete=yes; self-contained=yes; AC=5/8; VER=2/8; landing=2; prod-files=1; scope=S; deps=WK-25,DEP-02,DEP-WK-04,DEP-WK-05; writeset=orion2-fullstack-debug-smoke-build; release=independent; split-from=WK-25; exception=N/A`

---

### Task WK-35: 驗證可選 `libra` 後端經共享卷至 `buck2` 整合（Rust 整合測試＋實機跨容器建置與雙端清理）及同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 針對顯式可選之 `ORION_WORKER_WORKSPACE_BACKEND=libra` 後端交付端對端整合驗證：新增 Rust 整合測試 `crates/orion-worker/tests/libra_to_buck2.rs` 實測 `WorkspaceManager`＋`LibraFetcher`→共享 `<work_root>/attempts/<attempt_id>/src`→`RemoteBuck2Executor`→`buck2-agent` 交付與兩段無重疊清理職責；並擴展 `scripts/deploy/fullstack-debug.sh smoke --backend libra` 在實機 `mega2`（Libra Smart HTTP）＋`orion-worker`（打包 `libra`）＋`buck2`（共掛 `/var/lib/orion-worker/attempts`）跨容器驗證 `//smoke:ok` 建置成功與雙端零殘留；同卡更新 `docs/operations/worker.md`（`ER-06`）。

**Out of scope:** 不改變預設 `scorpiofs` 後端行為；不修改 `../mega2` 或 `../libra` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `orion-worker` 與 `buck2` 在 `compose.worker.yaml`（`WK-32`）及 `compose.fullstack-debug.yaml`（`WK-31`）於同路徑 `/var/lib/orion-worker/attempts` 共掛共享卷 `orion-worker-attempts`，私有認證隔離於 `/var/lib/orion-worker/auth` | `ADR-WK-04`、`ADR-WK-05`、`WK-05`、`WK-32`、`WK-31` |

**Acceptance criteria (6 atomic predicates + ER-06 doc gate):**

- [x] 新增整合測試 `crates/orion-worker/tests/libra_to_buck2.rs`，串接真實 `WorkspaceManager`、`LibraFetcher`、`RemoteBuck2Executor` 與 `buck2-agent` 共用 `<work_root>/attempts`（私有認證隔離於 `<work_root>/auth` 不暴露予 `buck2-agent`），驗證 `buck2-agent` 退場前先刪 `buck-out/<attempt_iso>` 與 `<state_root>/<attempt_iso>`，隨後 `WorkspaceManager` 刪除 `<work_root>/attempts/<attempt_id>` 與 `<work_root>/auth/<attempt_id>`。
- [x] 擴展 `scripts/deploy/fullstack-debug.sh smoke --backend libra`，切換 `orion-worker` 為 `ORION_WORKER_WORKSPACE_BACKEND=libra`，推送 `minimal_buck2` 至實機 `mega2` `/project` 並由 `orion-worker` 透過 `libra` 檢出至共享卷 `/var/lib/orion-worker/attempts/<attempt_id>/src`。
- [x] 驗證常駐 `buck2` 容器於共享掛載路徑 `/var/lib/orion-worker/attempts/<attempt_id>/src` 執行真實 `buck2 2026-10-31` 建置 `//smoke:ok` 並達 `status=succeeded`（SSE 日誌非空）。
- [x] 驗證建置結束後 `buck2` 容器 `/var/lib/orion-buck2-state` 為空（`buck2-agent` 清理職責）。
- [x] 驗證建置結束後共享卷 `/var/lib/orion-worker/attempts` 為空（`WorkspaceManager` 清理職責）。
- [x] 驗證建置結束後 `orion-worker` 私有 `/var/lib/orion-worker/auth` 為空且 `trap` 執行同 `RUN_ID` `fullstack-debug.sh down` 完整回收。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `ORION_WORKER_WORKSPACE_BACKEND=libra` 共享卷 `/var/lib/orion-worker/attempts` 掛載路徑、雙端無重疊清理職責與 `fullstack-debug.sh smoke --backend libra` 驗證步驟。

**Verification:**

- [x] `cargo test -p orion-worker --test libra_to_buck2`（`passed >= 3, failed = 0`）。
- [x] `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` 退出碼 0。
- [x] `RUN_ID=wk35-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra`（具備 `DEP-02`、`DEP-WK-04`、`DEP-WK-05` 時退出碼 0；缺失前置則卡標 `blocked` 並記錄證據）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-26`、`DEP-02`、`DEP-WK-04`、`DEP-WK-05`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/tests/libra_to_buck2.rs`、`orion2/scripts/deploy/fullstack-debug.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 5 檔（生產檔案 1 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄 libra 後端共享卷路徑、雙端清理職責與 smoke --backend libra 步驟`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Libra 暫存認證嚴格隔離於未共享給 buck2 之 /var/lib/orion-worker/auth，用畢即刪；結束由 trap 自動 down -v 回收`

**Performance budget:** `鏡像快取命中時 libra 模式 smoke <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-libra-to-buck2-integration; recovery=revert; complete=yes; self-contained=yes; AC=6/8; VER=3/8; landing=2; prod-files=1; scope=S; deps=WK-26,DEP-02,DEP-WK-04,DEP-WK-05; writeset=orion2-libra-to-buck2-integration; release=independent; split-from=WK-26; exception=N/A`

---

### Task WK-37: 實作並實測 `orion-worker` 單容器重啟、在途延遲柵欄與實機斷流跨雙後端恢復及同卡文檔

**Task type:** `implementation`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 交付 `orion-worker` 與 `buck2-agent` 重啟持久髒態恢復、遲來 `/v1/reconcile`（`409 STALE_RECONCILE_EPOCH`）與延遲 `/v1/exec`（`409`）原子柵欄及實機 HTTP/NDJSON 斷流保護在 `scorpiofs` 與可選 `libra` 雙後端上的端對端整合與實機恢復驗證：新增 Rust 整合測試 `crates/orion-worker/tests/worker_recovery_dual_backend.rs`，對兩種失敗（未確認停止、雙目錄清理失敗）與雙工作區後端實測 **agent 與 Worker 雙雙重啟後仍持久保留共用工作區並維持 `Degraded`**，直至執行 `--verify-clean` 清空後方恢復；實測舊 Worker 延遲 `/v1/reconcile` 在新世代上線後補達被 `409` 拒絕且不中斷新世代建置；並擴展 `scripts/deploy/worker-compose-smoke.sh --test-worker-recovery` 與 `scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery` 實測單容器／雙容器重啟持久保留＋`--verify-clean` 恢復與實機斷流保護；同卡更新 `docs/operations/worker.md`（`ER-06`）。

**Out of scope:** 不改變已驗證的正常與負向建置邏輯（`WK-12`、`WK-30`、`WK-26`、`WK-35`）；不修改 `../scorpiofs` 或 `../mega2` 源碼。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| 僅單邊測試重啟無法揭露 agent 重啟後抹除 `AgentDegraded`、Worker 重啟後誤刪現場，或舊世代延遲 `/v1/reconcile` 推翻新世代之競態；須在雙失敗、雙後端與實機拓撲覆蓋全路徑 | `ADR-WK-04`、`WK-05`、`WK-16`、`WK-36`、`WK-10`、`WK-38` |

**Acceptance criteria (7 atomic predicates + ER-06 doc gate):**

- [x] 新增 `crates/orion-worker/tests/worker_recovery_dual_backend.rs`（`scorpiofs` 後端雙錯誤＋`spawning` 跨重啟持久與在線熱恢復測試）：建置期 `Worker` 單獨重啟經 `/v1/reconcile` 排水回 `200`；遇未確認 `/cancel`、雙目錄清理失敗或 `fork` `'G'` 屏障前崩潰殘留 `state="spawning"` 時持久保留 `.agent_degraded.json`＋`.worker_dirty_workspaces.json`，**雙重啟後仍保留 `scorpiofs` 工作區**；驗證損壞／缺 `pgid` `running`／殘留 `buck-out`／未 `--agent-url`（`EWOULDBLOCK`）與未清 agent 均阻擋恢復，而在線 `POST /v1/recover/clear-degraded`（含合法 `spawning` 四要素）**免重啟令 agent `/health` 立即 `200`＋`/reconcile` `200 clean`**，續經 `.worker_instance.lock` 執行 `clear-dirty-state` 恢復。
- [x] 同檔（`scorpiofs` 後端雙向世代柵欄交錯測試）：模擬 `Worker-new`（`boot_seq=2`）先完成 `/v1/reconcile` 並正在建置（`.inflight_execs` 與 `active_execs` 活躍）時，可控延遲代理補達 `Worker-old`（`boot_seq=1`）之舊 `/v1/reconcile` 與舊 `/v1/exec`，驗證兩者皆因先檢所有權而回 `409 STALE_*`（絕非 `DEGRADED_PRESERVED`）且不中斷 `Worker-new` 建置與收尾。
- [x] 同檔（`libra` 後端雙錯誤＋`spawning` 跨重啟持久與有序恢復測試）：斷流正常 `/cancel` 確認後刪 `/attempts/<id>`；遇未確認停止、雙目錄清理失敗或 `spawning` 崩潰遺留時**雙雙重啟後仍保留 `/attempts/<id>` 並維持 `Degraded`**，驗證缺失／損壞記錄、缺 `pgid` 之 `running`、殘留 `<cwd>/buck-out/<iso>`、活躍 `/proc`、`.agent_instance.lock`/`.worker_instance.lock` 在線互斥 `EWOULDBLOCK` 與 agent 未清時均拒清，按序先熱刷新 agent 後清 Worker 始恢復。
- [x] 同檔（`libra` 後端雙向世代柵欄交錯測試）：模擬 `Worker-new`（`boot_seq=2`）先完成 `/v1/reconcile` 後，延遲補達之舊 `/v1/reconcile`（`boot_seq=1`）與舊 `/v1/exec` 均被原子拒絕 `409` 且不干擾 `Worker-new` 對 `/attempts/<id>` 的建置與收尾清理。
- [x] 擴展 `scripts/deploy/worker-compose-smoke.sh --test-worker-recovery`（`scorpiofs` 拓撲）：實測建置中僅重啟 `orion-worker` 及測試代理實機中斷 NDJSON 經 `/cancel` 確認停止後均無孤兒 `buck2` 進程、`GET /v3/workspaces` 與 `/var/lib/orion-buck2-state` attempt 子目錄為空，且後續建置恢復成功（`trap` 回收）。
- [x] 擴展 `scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery`（`libra` 拓撲）：實測建置中僅重啟 `orion-worker` 及測試代理實機中斷 NDJSON 經 `/cancel` 確認停止後無孤兒 `buck2` 進程、共享卷 `/var/lib/orion-worker/attempts` 與 state 子目錄為空，且後續建置恢復成功（`trap` 回收）。
- [x] 在上述雙拓撲 `--test-worker-recovery` 中亦實機驗證**斷流且阻斷 `/cancel` 確認後雙重啟 `buck2` 與 `orion-worker` 容器**：確認重啟後持久標記仍保留 `scorpiofs` 工作區與 `/var/lib/orion-worker/attempts/<id>` 並拒接新單，於殘留／在線態實測無 `--agent-url` 拒 `EWOULDBLOCK`、在線 `clear-dirty-state` 拒 `EWOULDBLOCK`、`buck-out` 尚存時拒清；淨空後對在線 `buck2` 執行 `clear-degraded --verify-clean --agent-url http://127.0.0.1:2730` **免重啟即見 agent `/health` `200`**，停止 Worker 經 `clear-dirty-state` 解除後重啟即正常接單恢復（`trap` 回收）。
- [x] `(ER-06 同卡文檔門，依 G-03 不計入上限)` 更新 `orion2/docs/operations/worker.md` 記錄 `--test-worker-recovery`、`409` 雙向世代柵欄、持久髒標記 `.agent_degraded.json`/`.worker_dirty_workspaces.json` 與 `--verify-clean` 恢復操作手冊。

**Verification:**

- [x] `cargo test -p orion-worker --test worker_recovery_dual_backend`（`passed >= 8, failed = 0`，覆蓋雙後端斷流、雙失敗跨 agent＋Worker 重啟保留＋恢復，以及延遲舊 `/v1/reconcile`／`/v1/exec` `409` 交錯）。
- [x] `RUN_ID=wk37-scp bash scripts/deploy/worker-compose-smoke.sh --test-worker-recovery`（具備 `DEP-02`、`DEP-WK-04` 時實測重啟＋斷流成功／失敗保留，退出碼 0；缺失則卡標 `blocked`）。
- [x] `RUN_ID=wk37-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery`（具備 `DEP-02`、`DEP-WK-04`、`DEP-WK-05` 時實測重啟＋斷流成功／失敗保留，退出碼 0；缺失則卡標 `blocked`）。
- [x] `(ER-04 強制門，依 G-03 不計入上限)` `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` 退出碼 0。

**Full-suite trigger:** `none`

**Dependencies:** `WK-35`、`DEP-02`、`DEP-WK-04`、`DEP-WK-05`

**Deliverables:** `N/A`

**Implementation write set:** `orion2/crates/orion-worker/tests/worker_recovery_dual_backend.rs`、`orion2/scripts/deploy/worker-compose-smoke.sh`、`orion2/scripts/deploy/fullstack-debug.sh`、`orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 6 檔（生產檔案 2 檔）

**Docs and compatibility impact:** `同卡更新 orion2/docs/operations/worker.md 記錄雙後端 Worker 單容器重啟與斷流恢復檢查流程`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；未確認停止前絕不刪除共享工作區，結束由 trap 自動 down -v 回收`

**Performance budget:** `單次雙後端重啟與斷流恢復實測 <= 180s`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `independent`

**C/D coverage from:** `self`

**Granularity:** `type=implementation; axis=orion-worker-dual-backend-restart-stream-recovery; recovery=revert; complete=yes; self-contained=yes; AC=7/8; VER=3/8; landing=2; prod-files=2; scope=S; deps=WK-35,DEP-02,DEP-WK-04,DEP-WK-05; writeset=orion2-dual-backend-restart-stream-recovery; release=independent; split-from=WK-35; exception=N/A`

---

### Task WK-14: 總整併 `worker.md`、清理 `plan-long.md` 私有路徑並執行終止鏈收口

**Task type:** `docs`

**Lifecycle / Acceptance:** `done` / `complete`

**Description:** 進行最終文檔整合與計劃收口：統整潤飾已由 `WK-11`/`WK-29`/`WK-32`/`WK-12`/`WK-30`/`WK-24`/`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 同卡增量完成之 `orion2/docs/operations/worker.md`（檢查交叉連結、術語與參數表一致性）；替換 `orion2/docs/plan/plan-long.md:5,25-32` 既有私有絕對路徑並誠實同步 `PT-05`；最終對帳每卡已更新之 `plan-status.md` 與本計劃「實施證據匯總」／「完成判據」；通過 `--check-docs` 與 `--check-status-allowlist` 並依「執行檢查必備需求」之終止鏈 D 組協議收口。

**Out of scope:** 不修改任何 Rust 源碼、Dockerfile、Compose 檔或腳本；不承接未寫完的單卡部署操作文檔（已由各部署卡同卡交付）；不將未實現的 `PT-06`～`PT-10` 標記完成。

**Current evidence:**

| 事實 | 證據 |
|---|---|
| `plan-long.md` L5 與 L25–L32 存在既有私有絕對路徑；`worker.md` 將於 `WK-11`～`WK-37` 同卡建立與增量維護 | `orion2/docs/plan/plan-long.md:5,25-32,42`、`WK-11`、`WK-37` |

**Acceptance criteria (5 atomic predicates):**

- [x] 統整核對 `orion2/docs/operations/worker.md` 全部章節交叉連結、設定鍵名、端口表與排障步驟一致性，無殘留過時描述。
- [x] 將 `orion2/docs/plan/plan-long.md` 既有私有絕對路徑（L5、L25–L32）替換為倉庫相對或中性公開參照，並依實際驗收狀態誠實更新 `PT-05`（註明生產宿主安全加固留待 `DEFER-WK-02`/`06`/`08` 與 `PT-08`）。
- [x] 最終對帳 `orion2/docs/plan/plan-status.md` 與本計劃「實施證據匯總」、「兼容與文檔收口」、「完成判據」，確保全部 `WK-01`～`WK-38` 狀態一致、刷新 UTC 時間戳，且未於 `docs/plan/evidence/` 新建本計劃證據目錄／檔案。
- [x] 通過 `check-worker-deploy.sh --check-docs`（全部 4 份文檔零私有路徑、零密鑰、相對連結全可解析）。
- [x] 通過 `check-worker-deploy.sh --check-status-allowlist`（基於 `libra status --porcelain -z` 驗證所有變更皆位於 4 個文檔白名單內）。

**Verification:**

- [x] `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md docs/plan/plan-20261120-worker-runner.md docs/plan/plan-long.md docs/plan/plan-status.md` 退出碼 0。
- [x] `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist docs/operations/worker.md docs/plan/plan-20261120-worker-runner.md docs/plan/plan-long.md docs/plan/plan-status.md` 退出碼 0。
- [x] 確認未為本計劃新建證據目錄／檔案：
  ```bash
  python3 -c 'import pathlib; hits=[str(p) for p in pathlib.Path("docs/plan/evidence").glob("*") if any(k in p.name.lower() for k in ("pt05","worker","20261120"))]; assert not hits, hits; print("OK: no worker plan evidence dir")'
  ```
- [x] `python3 -c 'import pathlib; g=[l.strip() for l in pathlib.Path(".gitignore").read_text().splitlines() if l.strip() and not l.lstrip().startswith("#")]; li=[l.strip() for l in pathlib.Path(".libraignore").read_text().splitlines() if l.strip() and not l.lstrip().startswith("#")]; assert g==li; print("OK")'` 退出碼 0。

**Full-suite trigger:** `N/A`

**Dependencies:** `WK-37`

**Deliverables:** 總整併後之 `orion2/docs/operations/worker.md`、更新後之 `orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Implementation write set:** `orion2/docs/operations/worker.md`、`orion2/docs/plan/plan-long.md`、`orion2/docs/plan/plan-status.md`、`orion2/docs/plan/plan-20261120-worker-runner.md`

**Release write set:** `N/A`

**Files likely touched:** 同上 4 檔（生產檔案 0 檔）

**Docs and compatibility impact:** `本卡為最終文檔整合與計劃狀態終止鏈收口卡`

**Rollback mode:** `revert`

**Migration and rollback:** `N/A`

**Security and privacy:** `Inherited；清理 plan-long.md 既有私有路徑並驗證零密鑰與 NUL 狀態白名單（ER-11）`

**Performance budget:** `Inherited`

**Estimated scope:** `S`

**Version increment:** `N/A`

**Release boundary:** `no-release`

**C/D coverage from:** `self`（純文檔 B 門 ＋ 終止鏈末端 D 組補記協議，見「執行檢查必備需求」與 `plan-template.md:31`）

**Granularity:** `type=docs; axis=orion-worker-docs-and-closeout; recovery=revert; complete=yes; self-contained=yes; AC=5/20; VER=4/20; landing=2; prod-files=0; scope=S; deps=WK-37; writeset=orion2-worker-docs; release=no-release; split-from=N/A; exception=N/A`

---

## 測試矩陣

| 類別 | 必須覆蓋 | Target / command |
|---|---|---|
| 設定與憑證 | `WorkerConfig` 權威環境鍵註冊表（`SUPPORTED_ENV_KEYS` 拒絕未知鍵）／端點／上限與脫敏、`--check-config`／`check-env-file`、JWT 檔輪換、本機 HS256 簽發與過期檢查 | `cargo test -p orion-worker --lib config`、`--lib auth`、`--test cli_check_config` |
| WS 與協調器（CI 接線） | 純文字錯誤碼、JSON 幀、到期重連、`Cancel`/`stale_lease`、未確認停止／清理失敗 fail-closed `Degraded` 交握；同卡納入 `run-integration.sh` | `cargo test -p orion-worker --test ws_session`、`--test coordinator_lifecycle`、`RUN_ID=wk04-verify bash scripts/ci/run-integration.sh` |
| 工作區、`scorpiofs` 與可選模組 | 孤兒清理、`.worker_instance.lock`（在線拒 `EWOULDBLOCK`）＋`.worker_recovery.lock` 與損壞 fail-closed、`verify_and_clear_dirty_state(agent_clean, scorpio_clean)`、`cleanup_attempt`/`release_workspace(confirmed)` 跨重啟保留＋`Degraded`、LRU、`500 SNAPSHOT_ERROR`、1:1 獨佔互斥序列化、總時限模糊 `Degraded`、重啟恢復、可選模組 | `cargo test -p orion-worker --test workspace_manager`、`--test scorpio_workspace`、`--test scorpio_reconcile`、`--test libra_fetch`、`--test artifact_upload` |
| 執行引擎（CI 接線）、橋接 opt-in 與離線 Fixture | `FakeBuck2Executor` 實 server SSE 續傳與雙錯保留現場、`buck2-agent` `WK-09`（`PreLockSpawner`＋四角色關 FD／有界 EOF＋`test_m_pre_exit_gate`/`test_pre_setpgid_gate` 核心屏障／內部握手逾時降級＋`SIGSTOP`/`SIGKILL` 取鎖）＋`WK-36`（`/cancel` 與 `/v1/reconcile` 兩端點各自執行完整 `(H1)`/`(H2)` 請求＋`ExecLifecycle`＋`op_gen`／`tracked_by_reconcile_gen` 撤銷／有界純型別 `reconcile_outcomes`／`watch`／回 `200` 前重檢＋逾時遲到雙歸零／500+ 壓力／排空失敗／重疊／雙屏障／失喚＋`POST /v1/recover/clear-degraded`＋`spawning` 四要素）、`RemoteBuck2Executor`、`OutputChunker`、`TargetStatusParser`、`.worker_instance.lock`＋`.boot_epoch.lock`、有序 CLI、`SIGTERM`、橋接 opt-in、離線 Fixture | `cargo test -p orion-worker --test fake_buck2_flow`、`RUN_ID=wk08-verify bash scripts/ci/run-integration.sh`、`cargo test -p orion-worker --lib executor::buck2_agent`（`WK-09 >= 16`、`WK-36 >= 29`）、`cargo test -p orion-worker --test buck2_remote_agent`、`cargo test -p orion-server --lib config`、`cargo test -p orion-logs --lib s3`、`cargo test -p orion-worker --test mst2_fixture_server`、`WK-22` 嚴格條件 `buck2` 驗證 |
| 四容器離線 Smoke、全鏈路調試、`libra`→`buck2` 與雙後端重啟斷流恢復 | Dockerfile（參數白名單 `curl -f`/`wget`＋`urlparse`＋13 負向 incl. `curl -o -f`＋`verify_503_probe_result` 獨立校驗含 `125` 負向模擬＋Docker 實測）＋真實 `scorpio config validate`＋白名單＋`check-env-file`、`compose.worker.yaml` 與 `compose.fullstack-debug.yaml`（含持久卷）、四容器離線 Smoke、`WK-27`/`25`/`26`/`35` 與 `WK-37`（在線 `clear-degraded` 熱刷新、實例鎖 `EWOULDBLOCK`、`spawning` 四要素、遲來 `409`、雙後端全恢復） | `bash scripts/deploy/check-worker-deploy.sh --self-test`、`RUN_ID=wk24-smoke bash scripts/deploy/worker-compose-smoke.sh`、`WK-27` 同 `RUN_ID` `up`/`down` 驗證、`RUN_ID=wk26-e2e bash scripts/deploy/fullstack-debug.sh smoke`、`cargo test -p orion-worker --test libra_to_buck2`、`--test worker_recovery_dual_backend`、`RUN_ID=wk35-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra`、`RUN_ID=wk37-scp bash scripts/deploy/worker-compose-smoke.sh --test-worker-recovery`、`RUN_ID=wk37-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery` |

執行階段只跑與本卡相關的行；收口前跑 workspace 全量門、`scripts/ci/run-integration.sh`、`worker-compose-smoke.sh`（含 `--test-worker-recovery`）、`WK-27` 同 `RUN_ID` 回收驗證、`fullstack-debug.sh smoke` 與 `fullstack-debug.sh smoke --backend libra`（含 `--test-worker-recovery`）。

## 追溯表

| 任務 | 來源/證據 | orion2 落點 | 文檔 | 指定測試 |
|---|---|---|---|---|
| WK-01 | GAP-WK-01 (`orion2/Cargo.toml:3-9`) | `crates/orion-worker` | N/A | `config` unit tests + `rg` 零依賴守衛 |
| WK-15 | GAP-WK-01 (`ADR-WK-01`, `ADR-WK-06`) | `crates/orion-worker` | N/A（由 WK-11 寫入 `worker.md`） | `config` `SUPPORTED_ENV_KEYS`/endpoint/limits unit tests |
| WK-02 | GAP-WK-01 (`orion-contracts/src/jwt.rs:45-50`) | `crates/orion-worker` | N/A | `auth` unit tests |
| WK-03 | GAP-WK-02 (`orion-server/src/ws.rs:284-285,318-347,932-940`) | `crates/orion-worker` | N/A | `ws_session` |
| WK-04 | GAP-WK-02 (`orion-contracts/src/ws.rs:25-80`) | `crates/orion-worker`、`scripts/ci/` | `docs/operations/ci.md` | `coordinator_lifecycle` + `run-integration.sh` |
| WK-05 | GAP-WK-03 (`plan-long.md:152,158`) | `crates/orion-worker` | N/A | `workspace_manager`（含 `agent_confirmed=false` 保現場） |
| WK-06 | GAP-WK-03 (`../scorpiofs/src/workspace/http.rs:14-56`, `../mega2/src/ceres/snapshot/view.rs:18-30`) | `crates/orion-worker` | N/A | `scorpio_workspace` |
| WK-16 | GAP-WK-03 (`../scorpiofs/src/workspace/service.rs:159-167,360-395,658-671,951-965`) | `crates/orion-worker` | N/A | `scorpio_reconcile`（含 `agent_confirmed=false` 保現場） |
| WK-07 | GAP-WK-03 (`../libra/src/command/auth.rs:22,280`) | `crates/orion-worker` | N/A | `libra_fetch` |
| WK-17 | GAP-WK-03 (`plan-20261119-mega-integration.md:46`) | `crates/orion-worker` | N/A | `artifact_upload` |
| WK-08 | GAP-WK-04 (`plan-long.md:156`) | `crates/orion-worker`、`scripts/ci/` | `docs/operations/ci.md` | `fake_buck2_flow` + `run-integration.sh`（含 `UnconfirmedStop`/`CleanupFailedDegraded`） |
| WK-09 | GAP-WK-04 (`orion-contracts/src/ids.rs:41-62`, `ADR-WK-04`, 本機 `buck2` 實測) | `crates/orion-worker` | N/A | `buck2_agent` unit tests（`.agent_instance.lock` + `fork`/`go_pipe`/`err_pipe` + 雙目錄失敗） |
| WK-36 | GAP-WK-04 (`ADR-WK-01`, `ADR-WK-04`) | `crates/orion-worker` | N/A | `buck2_agent`（`/cancel`/`reconcile`、`POST /v1/recover/clear-degraded` 熱刷新、`spawning` 四要素） |
| WK-18 | GAP-WK-04 (`plan-template.md:184`, `ADR-WK-04`) | `crates/orion-worker` | N/A | `buck2_remote_agent`（含斷流`/cancel`、雙目錄持久降級與舊 `reconcile` `409`） |
| WK-10 | GAP-WK-04 (`orion-contracts/src/ws.rs:64-79`) | `crates/orion-worker` | N/A | `parser` + `.worker_instance.lock`/`.agent_instance.lock`/`.boot_epoch.lock`＋`/v1/reconcile`＋`SIGTERM` |
| WK-38 | GAP-WK-04 (`WK-15`, `WK-02`, `ADR-WK-06`) | `crates/orion-worker` | N/A | `cli_check_config`（`--check-config` + `check-env-file` + `--agent-url` 熱清／`EWOULDBLOCK`＋`clear-dirty-state`） |
| WK-19 | GAP-WK-05 (`orion-server/src/config.rs:178-190`, `orion-logs/src/s3.rs:64-85`) | `crates/orion-server`、`crates/orion-logs` | `docs/operations/server.md` | `orion-server` `config` + `orion-logs` `s3` |
| WK-20 | GAP-WK-05 (`../scorpiofs/Cargo.toml:63`, `../scorpiofs/src/snapshot/reader.rs:534`) | `crates/orion-worker` | N/A | `mst2_fixture_server`（discovery/resolve） |
| WK-28 | GAP-WK-05 (`../scorpiofs/tests/mst2_manifest_http.rs:370-508`) | `crates/orion-worker` | N/A | `mst2_fixture_server`（content/bin） |
| WK-22 | GAP-WK-05（本機 `buck2` Starlark 實測） | `crates/orion-worker/tests/fixtures/minimal_buck2/` | N/A | 嚴格條件實機 `buck2` + 零 URL 驗證 |
| WK-11 | GAP-WK-06 (`../scorpiofs/Dockerfile:10,40`, `ADR-WK-04`) | `deploy/Dockerfile.*`、`deploy/*.example` | `docs/operations/worker.md`（同卡新建） | 參數白名單 `curl -f`/`wget`＋`urlparse`＋13 負向＋Docker(含`503`)實測 ＋ `scorpio config validate`＋白名單 ＋ `check-env-file` |
| WK-29 | GAP-WK-06 (`WK-19`, `ADR-WK-06`) | `deploy/compose.worker.yaml` | `docs/operations/worker.md`（同卡同步） | `docker compose config`（控制面 4 服務） |
| WK-32 | GAP-WK-06 (`../scorpiofs/docker-compose.yml:133-176`, `../scorpiofs/deploy/README.md:101-120`) | `deploy/compose.worker.yaml` | `docs/operations/worker.md`（同卡同步） | `docker compose config`（完整 8 服務）+ `scorpiofs` context check |
| WK-21 | GAP-WK-06 (`plan-template.md:309`) | `scripts/deploy/` | N/A | `check-worker-deploy.sh --self-test` |
| WK-23 | GAP-WK-06 (`../libra/src/command/status/input.rs:28-36`, `ER-11`) | `scripts/deploy/` | N/A | `check-worker-deploy.sh --self-test`（docs/status） |
| WK-12 | GAP-WK-06 (`plan-long.md:157`, `../scorpiofs/deploy/README.md:101-120`, `common.sh:50`) | `scripts/deploy/` | `docs/operations/worker.md`（同卡同步） | `worker-compose-smoke.sh`（正向主流程） |
| WK-30 | GAP-WK-06 (`../scorpiofs/src/workspace/service.rs:383-391`, `WK-22`) | `scripts/deploy/` | `docs/operations/worker.md`（同卡同步） | `worker-compose-smoke.sh`（`//smoke:fail` + `500` 清理） |
| WK-24 | GAP-WK-06 (`../scorpiofs/src/workspace/service.rs:159-167`, `ADR-WK-06`) | `scripts/deploy/` | `docs/operations/worker.md`（同卡同步） | `worker-compose-smoke.sh`（CoW 隔離／空態／重啟恢復） |
| WK-13 | GAP-WK-06 (`../mega2/linux-megaui-compose.yml:25-182`) | `deploy/compose.fullstack-debug.yaml` | `docs/operations/worker.md`（同卡同步） | `--check-compose`（`mega2` 5 服務） |
| WK-33 | GAP-WK-06 (`../megaui/apps/web/Dockerfile:58-97`, `../mega2/linux-megaui-compose.yml:183-236`) | `deploy/compose.fullstack-debug.yaml` | `docs/operations/worker.md`（同卡同步） | `--check-compose`（`megaui` 3 服務） |
| WK-34 | GAP-WK-06 (`plan-template.md:187`, `WK-19`) | `deploy/compose.fullstack-debug.yaml` | `docs/operations/worker.md`（同卡同步） | `--check-compose`（`orion-server` 4 服務＋`GC-13`） |
| WK-31 | GAP-WK-06 (`../scorpiofs/docker-compose.yml:87-176`, `ADR-WK-06`) | `deploy/compose.fullstack-debug.yaml` | `docs/operations/worker.md`（同卡同步） | `--check-compose`（全 15 服務＋5 埠＋`${VAR:?}`） |
| WK-27 | GAP-WK-06 (`WK-13`, `WK-33`, `WK-34`, `WK-31`, `ADR-WK-06`) | `scripts/deploy/fullstack-debug.sh` | `docs/operations/worker.md`（同卡同步） | 同 `RUN_ID` 新 shell 與 `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` 回收（附失敗清理 `trap`） |
| WK-25 | GAP-WK-06 (`../mega2/linux-megaui-compose.yml:183-235`, `../scorpiofs/docker-compose.yml:127`) | `scripts/deploy/fullstack-debug.sh` | `docs/operations/worker.md`（同卡同步） | `fullstack-debug.sh smoke`（6 服務健康探針） |
| WK-26 | GAP-WK-06 (`../scorpiofs/tests/mst2-e2e/acceptance.sh:71-95`) | `scripts/deploy/fullstack-debug.sh` | `docs/operations/worker.md`（同卡同步） | `fullstack-debug.sh smoke`（推碼 `mega2` 實機建置） |
| WK-35 | GAP-WK-06 (`ADR-WK-04`, `ADR-WK-05`, `WK-05`, `WK-32`, `WK-31`) | `crates/orion-worker/tests/libra_to_buck2.rs`、`scripts/deploy/fullstack-debug.sh` | `docs/operations/worker.md`（同卡同步） | `libra_to_buck2` + `fullstack-debug.sh smoke --backend libra` |
| WK-37 | GAP-WK-06 (`ADR-WK-04`, `WK-05`, `WK-16`, `WK-36`, `WK-10`, `WK-35`) | `crates/orion-worker/tests/worker_recovery_dual_backend.rs`、`scripts/deploy/worker-compose-smoke.sh`、`scripts/deploy/fullstack-debug.sh` | `docs/operations/worker.md`（同卡同步） | `worker_recovery_dual_backend` + `--test-worker-recovery`（重啟＋斷流＋`409` 雙後端） |
| WK-14 | 收口 (`plan-long.md:5,25-32,42`, `plan-template.md:31`) | `docs/operations/`、`docs/plan/` | `worker.md`、`plan-long.md`、`plan-status.md` | `check-worker-deploy.sh --check-docs` + `--check-status-allowlist` |

## 里程碑驗收與回滾

| 里程碑 | 完成條件 | 發布/證據 | 回滾或前滾 |
|---|---|---|---|
| M0：骨架、權威環境鍵設定與憑證就緒 | `WK-01`、`WK-15`、`WK-02` 串行達標 | `orion-worker` 納入 workspace、`SUPPORTED_ENV_KEYS`／設定與憑證測試全綠 | 單卡 `revert` |
| M1：WS 與協調器（CI 接線）就緒 | `WK-03`、`WK-04` 串行達標 | 雙路徑 WS 解碼、`run-integration.sh` 含 `coordinator_lifecycle` 及未確認停止／清理失敗 fail-closed `Degraded` 全綠 | 單卡 `revert` |
| M2：工作區、`scorpiofs` 供應器與對帳恢復、可選模組就緒 | `WK-05`、`WK-06`、`WK-16`、`WK-07`、`WK-17` 串行達標 | `view_id`、`500` 清理、獨佔鎖序列化、總時限模糊／`agent_confirmed=false` 保留現場 `Degraded`、重啟 API＋磁碟掃描與可選模組測試全綠 | 單卡 `revert` |
| M3：Fake（CI 接線）、`buck2-agent` 安全停妥清理＋持久 `Degraded`＋雙向世代柵欄、遠端串流與主進程／維護 CLI 就緒 | `WK-08`、`WK-09`、`WK-36`、`WK-18`、`WK-10`、`WK-38` 串行達標 | `run-integration.sh` 含 `fake_buck2_flow`、`.agent_degraded.json`/`.inflight_execs` 雙目錄失敗跨重啟保留、`ESRCH`、雙向 `(boot_seq, session_id, reconcile_seq)` 柵欄 `409` 與 `--check-config`/`clear-degraded`/`clear-dirty-state` 全綠 | 單卡 `revert` |
| M4：橋接 opt-in、離線 Fixture、四容器 Smoke、全鏈路調試、`libra`→`buck2`、雙後端重啟斷流與終止鏈收口 | `WK-19`、`WK-20`、`WK-28`、`WK-22`、`WK-11`、`WK-29`、`WK-32`、`WK-21`、`WK-23`、`WK-12`、`WK-30`、`WK-24`、`WK-13`、`WK-33`、`WK-34`、`WK-31`、`WK-27`、`WK-25`、`WK-26`、`WK-35`、`WK-37`、`WK-14` 串行達標 | 橋接 opt-in、離線 fixture、`WK-11` 正負向＋真實 `scorpio config validate`、`worker-compose-smoke.sh` 與 `fullstack-debug.sh`（含 `scorpiofs`＋`libra`＋`--test-worker-recovery`）全綠、同卡運維文檔與終止鏈收口 | 單卡 `revert` |

### 故障恢復矩陣

| 故障點 | 可接受殘留 | 恢復動作 | 禁止結果 |
|---|---|---|---|
| WS 網路瞬斷或 `orion-server` 容器重啟 | 執行中 attempt 由伺服器逾時或重試接管 | 呼叫 `buck2-agent` `/cancel` 等待進程組退出並刪雙目錄，僅於確認停止且 `cleanup_ok=true` 後獨佔鎖內呼叫 `scorpiofs` `destroy(discard_dirty=true)` 或刪 `/attempts/<id>`；若 `/cancel` 未確認停止或清理失敗則保留共用工作區並轉 `Degraded` | 孤兒建置進程繼續執行、未停妥即誤刪共用工作區或補送舊 `lease_id` 結果 |
| HTTP/NDJSON 斷流、同組後代未退、遲來舊 `/v1/reconcile` 或 `orion-worker`/`buck2` 重啟 | 未確認全組或開機崩潰遺留跨重啟保留並轉 `Degraded`/`AgentDegraded` | `PreLockSpawner` 零鎖繼承＋四角色即關寫端＋`test_m_pre_exit_gate`/`test_pre_setpgid_gate` 確定驗收 `(H1)`/`(H2)` 握手（禁早判 `ESRCH`）；`reconcile_queue_mutex`＋`op_gen`＋`tracked_by_reconcile_gen`（僅匹配活躍代次寫入 `reconcile_outcomes`，對帳完結或逾時即撤銷追蹤＋清空防遲到殘留）；先 `409`→開機降級→排空，回 `200` 前重檢無降級與全批 `Clean`；在線熱刷新後停機 `clear-dirty-state` | 過繼前誤判 `ESRCH`、child 偷跑破壞 `H2` 窗口、逾時後遲到結算污染終態表、掩蓋排空期新降級或跳步清污 |
| `buck2-agent` `'G'` 屏障前／握手中崩潰或刪除 `<cwd>/buck-out/<iso>`/`<state_root>/<iso>` 任一失敗 | 該共享工作區跨雙方重啟保留並轉 `Degraded`/`AgentDegraded` | `PreLockSpawner`＋`go_pipe`/`err_pipe`/`rdy_pipe` 保證未放行遇 EOF `_exit(125)`（`(H1)`/`(H2)` 握手中超時亦轉 `.agent_degraded.json` 拒回 `200`）；清理失敗寫 `.agent_degraded.json`＋發 `exit { success: false, cleanup_ok: false }`＋匹配活躍批次寫 `reconcile_outcomes` `Degraded` 阻斷 `200`（逾時後即撤銷追蹤防遺留）；雙側經 `POST /v1/recover/clear-degraded`（`spawning` 四要素）後停機 `clear-dirty-state` 解除 | 握手失敗仍放行 `clean`、`pre_exec` 死鎖、遺留 `spawning` 無法恢復、或損壞／殘留 `buck-out`／活躍進程被放行 |
| 憑證抵達 `renewal_deadline` 或憑證檔刪除 | 無 | 先柵欄業務幀並關閉舊 WS、取消並銷毀活躍 attempt 與工作區後以新 token 重連（未確認停妥時照 `Degraded` 規則保留現場） | 續用過期連線或洩露 token 明文 |
| 收到 `WsMessage::Cancel` 或 `stale_lease` | 已上報 chunk 保留 | 立即呼叫 `/cancel` 殺除整個建置進程組並刪除 `buck-out/<iso>` 與 `<state_root>/<iso>`，確認停妥且清理成功後再呼叫 `scorpiofs` `destroy(discard_dirty=true)` 或刪 `/attempts/<id>` | 送出 `Complete(success=true)` 或造成 FUSE `EBUSY` 鎖死 |
| 遠端 MST/2 未發布目標 `view_id`（`500 SNAPSHOT_ERROR`） | 無 | 獨佔鎖內 fail-closed 並銷毀新增之 `MountState::Failed` 條目（絕不退回 `latest`） | 靜默掛載 `latest` 建置錯誤版本或誤刪他任務工作區 |
| `POST /v3/workspaces` 客戶端逾時、連線重設或 EOF（模糊結果） | 轉入 `Degraded` 直到靜止重啟 | 獨佔鎖內以單一 30s 總時限約束每次 `list`/`destroy` HTTP 呼叫做盡力清理，且不論清理到條目、`list` 被 `runtime.lock()` 阻塞超時或回傳空陣列，一律 fail-closed 轉 `Degraded` 拒單 | 無界阻塞、或因空清單誤判無延遲插入而帶傷繼續接單 |
| `scorpiofs` 容器崩潰或優雅重啟（記憶體 `entries` 清空） | 未掛載殘留目錄由啟動自動刪除；活體／失效 FUSE 掛載轉 `Degraded` | 先確認 `POST /v1/reconcile` 通過，再由 `reconcile_startup(true)` 清 API 條目並掃描 `<scorpio_store_root>/workspaces-v3/`；遇殘留 FUSE 掛載 fail-closed 轉 `Degraded` 並以 `down -v` 或宿主 lazy-umount 重置 | 誤認 `GET /v3/workspaces == []` 代表磁碟與掛載表乾淨而帶傷接單 |
| 建置目標產生超大無限輸出 | 保留 64 MiB 內日誌與截斷提示 | 達上限後送出截斷提示並持續排空 pipe 至 EOF | OOM 或 pipe 死鎖 |
| `fullstack-debug.sh up` 部分啟動失敗或於乾淨新 shell 執行同 `RUN_ID` `down` | 無 | `down` 載入 `.tmp/test-infra/fullstack-debug/${RUN_ID}/runtime.env`（缺失時以非秘密佔位 env 檔插值）執行 `down -v --remove-orphans`，驗證零容器／卷／網路後刪除暫存與共享目錄 | 因缺 `--env-file` 導致 `${VAR:?}` 解析失敗而無法清除容器與卷 |

## 風險登記

| 風險 | 影響 | 緩解 | 任務 |
|---|---|---|---|
| 依賴 `plan-20261119-mega-integration.md` Phase 1（`INT-05`、`INT-25`、`INT-06`、`INT-27`、`INT-07`、`INT-08`）尚未落地 | 高 | 標記 `DEP-WK-01`；`WK-01`/`WK-15`/`WK-02`/`WK-03` 可先行，`WK-04` 起等 `INT-08` 合入 | WK-04、WK-06、WK-07 |
| 宿主機共享目錄未位於 `shared` 掛載點、位於 Docker named volume 之下、Docker 為 rootless／`MountFlags=slave` 或缺 `/dev/fuse` 導致 `buck2` 看不到 `scorpiofs` 掛載 | 中 | `DEP-WK-04` 與 `worker-compose-smoke.sh`/`fullstack-debug.sh` 預檢 `/dev/fuse`、`findmnt -no PROPAGATION` 含 `shared` 與排除 `/var/lib/docker/volumes`，缺失即輸出明確 `BLOCKED` 指引 | WK-32、WK-12、WK-27 |
| `mega2` 現行 MST/2 僅發布頭端視圖，尚未發布歷史／未合併 CL 視圖 | 中 | `ScorpioWorkspaceProvider` 對 `500 SNAPSHOT_ERROR` fail-closed；保留可選 `libra` 後端並登記於 `DEFER-WK-07` | WK-06、WK-07 |
| `megaui` 瀏覽器建置頁面→Orion2 BFF 尚在 `plan-20261119-mega-integration.md` `INT-14`～`INT-20` 待執行 | 低 | `WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 誠實定位為全鏈路調試基礎設施（實測 6 服務健康＋雙後端真實建置與重啟恢復），不虛報瀏覽器建置頁已接通 | WK-13、WK-33、WK-34、WK-31、WK-25、WK-26、WK-35、WK-37、WK-14 |
| 長時間運行下 `scorpiofs` 底層唯讀內容快取（blob/snapshot store）隨歷史 commit 緩慢增長 | 低 | 每任務之 FUSE 工作區、`buck-out/<iso>` 與 `<state_root>/<iso>` 均即建即毀零累積（僅未確認停妥／清理失敗 fail-closed 保現場並標 `Degraded`）；於 `WK-24`/`WK-37` 寫入 `docs/operations/worker.md` 記錄清理步驟 | WK-09、WK-36、WK-24、WK-37、WK-14 |
| 本期刻意不實作宿主機安全加固，不可直接暴露於多租戶不可信任生產環境 | 中 | 於 `WK-11` 起同卡撰寫之 `docs/operations/worker.md` 與 `DEFER-WK-08` 明示本計劃定位為測試部署簡潔版，上線前由後續安全加固／`PT-08` VM 計劃補齊 | WK-11、WK-14 |

## 性能與容量摘要

| 操作 | 單次成本 | 累積成本 | 預算/上限 | 驗證 |
|---|---|---|---|---|
| 憑證載入／簽發 | `O(1)` | 連線時 | `<= 10ms`，檔案 `<= 16 KiB` | `WK-02` |
| WS 出站 | `O(1)` 有界佇列 | 單併發任務 | 佇列上限 256，單幀 `<= 64 KiB` | `WK-03`、`WK-04` |
| `scorpiofs` CoW 掛載／模糊清理／銷毀 | 單次內網 HTTP ＋ 共用唯讀 CAS | 單併發獨佔 | HTTP 逾時 60s、響應 `<= 4 MiB`、模糊清理總時限 30s | `WK-06`、`WK-16` |
| 日誌分片（`OutputChunker`） | `O(chunk_size)` | 單 attempt 有界 | 單 chunk `<= 8 KiB`、刷新 `<= 250ms`、總上限 64 MiB | `WK-18` |
| 四容器 Compose Smoke 總耗時 | 單次運行 | 本地／CI 測試 | `worker-compose-smoke.sh <= 180s` | `WK-12`、`WK-30`、`WK-24`、`WK-37` |
| 全鏈路調試 Compose 啟動就緒 | 單次運行 | 本地開發聯調 | 快取命中時 `fullstack-debug.sh smoke <= 180s` | `WK-27`、`WK-25`、`WK-26`、`WK-35`、`WK-37` |

## 兼容與文檔收口

- [x] `docs/operations/server.md` 已同卡（`WK-19`）更新 `ORION_ALLOW_CONTAINER_BRIDGE=1` 橋接測試 opt-in 說明。
- [x] `docs/operations/worker.md` 已由 `WK-11` 同卡新建，並由 `WK-29`/`WK-32`/`WK-12`/`WK-30`/`WK-24`/`WK-13`/`WK-33`/`WK-34`/`WK-31`/`WK-27`/`WK-25`/`WK-26`/`WK-35`/`WK-37` 同卡同步各部署與恢復介面，最後由 `WK-14` 總整併驗證。
- [x] `docs/operations/ci.md` 已同卡同步 `coordinator_lifecycle`（`WK-04`）與 `fake_buck2_flow`（`WK-08`）整合測試目標。
- [x] `docs/plan/plan-long.md`（已清理 L5、L25–L32 既有私有路徑並誠實同步 `PT-05`）與 `docs/plan/plan-status.md`（每卡同步且 `WK-14` 最終對帳）已同步。
- [x] `.gitignore` 與 `.libraignore` 維持一致（所有暫態檔落於既有忽略之 `.tmp/test-infra/`）。
- [x] `orion-contracts` 無私自 wire JSON 分叉（`GC-02`）；對 `../scorpiofs` 僅消費穩定 `/v3/workspaces` HTTP 契約。

## Codex review log

Result 只允許 `PASS` 或 `FAIL`。

| Round | Scope | Result | P0/P1 | P2 處置 | Evidence |
|---|---|---|---|---|---|
| R1～R7 | 早期主機安全強化版與 `scorpiofs` 演進稿（歷史紀錄） | `FAIL` | 歷輪聚焦宿主機安全加固與 G-03 拆卡 | 詳見修訂歷史 | Codex `gpt-6.1-terra` R1～R7（2026-11-20 06:31～07:59 UTC）；後依用戶指示轉向四容器簡潔測試部署重構 |
| R8 | 四容器簡潔版（14 卡 `WK-01`～`WK-14`）與 `plan-status.md` | `FAIL` | P0×2、P1×11（詳見修訂歷史） | P2×3 全數修復 | Codex `gpt-6.1-terra` R8（2026-11-20 11:37:08 UTC）；同步新增 `WK-19`、`WK-20` 並拆為 21 卡 |
| R9 | 21 卡修訂版（`WK-01`～`WK-21`）與 `plan-status.md` | `FAIL` | P0×0；P1×5（詳見修訂歷史） | P2×2 全數修復 | Codex `gpt-6.1-terra` R9（2026-11-20 11:49:59 UTC）；拆為 25 卡並重寫 `scorpiofs` 獨佔鎖＋總時限模糊 `Degraded` |
| R10 | 25 卡修訂版（`WK-01`～`WK-25`）與 `plan-status.md` | `FAIL` | P0×0；P1×4（詳見修訂歷史） | P2×1 全數修復 | Codex `gpt-6.1-terra` R10（2026-11-20 11:58:35 UTC）；拆為 28 卡並補齊同卡 `worker.md` 與具名失敗勾子 |
| R11 | 28 卡修訂版（`WK-01`～`WK-28`）與 `plan-status.md` | `FAIL` | P0×0；P1×2（詳見修訂歷史） | P2×1 全數修復 | Codex `gpt-6.1-terra` R11（2026-11-20 12:04:00 UTC）；拆為 31 卡並修正 `WK-27` 查詢退出碼與 `WK-22` 暫存目錄 `trap` |
| R12 | 31 卡修訂版（`WK-01`～`WK-31`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（詳見修訂歷史） | P2×2 全數修復 | Codex `gpt-6.1-terra` R12（2026-11-20 12:19:19 UTC）；拆為 34 卡並補強 `WK-11` 與 `WK-27` 驗證 |
| R13 | 34 卡修訂版（`WK-01`～`WK-34`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（可選 `libra` 後端檢出落於 `orion-worker` 容器內而未與 `buck2` 容器共享 attempt 路徑，且缺實機 `libra`→`buck2` 整合測試） | P2×1 全數修復（升級 `WK-11` 驗證為真實 Dockerfile 指令解析、比對 `scorpiofs` `src/util/config.rs:146-155` 精確 schema 與比對 `crates/orion-worker/src/` 已實作環境鍵白名單） | Codex `gpt-6.1-terra` R13（2026-11-20 12:28:23 UTC）；於 2026-11-20 12:28:40 UTC 全部修復（共掛共享卷 `/var/lib/orion-worker/attempts`、明定雙端清理職責並新增 `WK-35`，共 35 卡），準備 R14 複審 |
| R14 | 35 卡修訂版（`WK-01`～`WK-35`）與 `plan-status.md` | `FAIL` | P0×0；P1×2（1: `orion-worker` 單容器重啟或 HTTP/NDJSON 斷流未先與 `buck2-agent` 確認停妥即清工作區；2: `WK-09` 刪除 `<cwd>/buck-out/<iso>` 或 `<state_root>/<iso>` 失敗缺 fail-closed 退出狀態與 `Degraded`） | P2×2 全數修復（1: `WK-11` 改解析實際 `RUN`/末階段 `COPY --from=`/有效 `HEALTHCHECK ... CMD` 拒 `NONE`＋4 組負向樣本與 `scorpiofs` 負向 TOML；2: 建立 `SUPPORTED_ENV_KEYS` 權威註冊表與 `WK-38` `--check-config`/`check-env-file` 真實載入器校驗取代正則掃描並附未知鍵負向測試） | Codex `gpt-6.1-terra` R14（2026-11-20 12:38:00 UTC）；於 2026-11-20 13:00:22 UTC 全部修復（拆出 `WK-36`、`WK-38`、`WK-37`，共 38 卡），準備 R15 複審 |
| R15 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×4（1: `/cancel`、`/reconcile` 僅查 `waitpid` 未確認全進程組 `ESRCH`；2: `/v1/reconcile` 與在途 `/v1/exec` 缺原子世代柵欄；3: `CleanupFailedDegraded` 保留共享工作區未落至協調器/`Scorpio` AC 且正文含相反敘述；4: `WK-09` `independent` 卻將清理失敗語義與測試延至 `WK-36`） | P2×3 全數修復（1: `WK-11` Dockerfile 改查具體 Cargo/Buck2 `RUN` 命令、`COPY` 精確 `/usr/local/bin/<bin>` 目的與 `:2730/health` `HEALTHCHECK`＋7 負向樣本；2: `WK-37` `--test-worker-recovery` 納入雙拓撲實機斷流＋確認失敗保留；3: `WK-11`/`12` 以真實 `scorpio config validate` 驗證正向設定並明確補充白名單拒未知鍵） | Codex `gpt-6.1-terra` R15（2026-11-20 13:05:51 UTC）；於 2026-11-20 13:09:02 UTC 全部修復（`PR_SET_CHILD_SUBREAPER`+`ESRCH`、`admission_mutex`+`agent_epoch` `409`、雙錯保留現場、清理失敗＋測試並回 `WK-09` 達成 `G-02`），準備 R16 複審 |
| R16 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×2（1: 延遲到達的舊 `/v1/reconcile` 無單調啟動世代判斷仍可推翻新世代；2: `AgentDegraded` 與未清理現場缺跨 agent 重啟持久化與可驗證恢復） | P2×1 全數修復（`WK-11` Dockerfile 檢查改用 `shlex.shlex` 拆解實際可執行命令＋真實 `curl`/`wget` 探針＋增補 `run_echo_cargo_spoof`/`hc_echo_spoof` 兩類負向樣本至 9 組＋有 Docker 時實建探測） | Codex `gpt-6.1-terra` R16（2026-11-20 13:14:09 UTC）；於 2026-11-20 13:18:21 UTC 全部修復（`auth/.boot_epoch`＋持久 `.reconcile_owner.json` 拒絕過期/重放 `reconcile`；`.agent_degraded.json`/`.inflight_execs`/`.worker_dirty_workspaces.json` 跨雙方重啟保留＋`--verify-clean` 恢復；`WK-37` 雙失敗雙後端實測），準備 R17 複審 |
| R17 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×3（1: 本進程 `.inflight_execs` 被 `/v1/reconcile` 當成 `DEGRADED_PRESERVED` 與在途排水／遲來舊 `reconcile` `409` 衝突；2: `--verify-clean` 缺 `spawn`-記 `pgid` 崩潰窗口防護、漏查 `<cwd>/buck-out/<iso>` 及兩側清污順序互鎖；3: `.boot_epoch` 鎖住被 `rename` 替換之 inode） | P2×1 全數修復（`WK-11` 嚴拒 shell 串接、強制 `curl -f`＋`urlparse` 精確 `:2730/health`、擴充 12 負向樣本並改跑 `docker inspect` 實際 `Healthcheck.Test` 執行正負雙測） | Codex `gpt-6.1-terra` R17（2026-11-20 13:20:01 UTC）；於 2026-11-20 13:24:43 UTC 全部修復（區分開機崩潰轉換 vs 本進程 `active_execs`＋reconcile 三步順序；兩段 `go_pipe` 同步落盤＋`.recovery.lock`/`.worker_recovery.lock` 有序清污；獨立 `.boot_epoch.lock`），準備 R18 複審 |
| R18 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×3（1: `Command::spawn()` 與 `pre_exec` 阻塞 `go_pipe` 形成死鎖；2: 獨立進程 `clear-degraded` CLI 與常駐 `buck2-agent` 無跨進程互斥且未刷新記憶體 `AgentDegraded`；3: 合法無 `pgid` 之 `spawning` 崩潰記錄被恢復規則一律拒清） | P2×1 全數修復（`WK-11` `HEALTHCHECK` 解析器升級選項/操作數白名單、增補 `hc_o_dash_f` 至 13 負向、實機 Docker 增補 HTTP `503` 失敗探測、同步追溯表） | Codex `gpt-6.1-terra` R18（2026-11-20 13:30:00 UTC 審查）；於 2026-11-20 13:33:36 UTC 全部修復（顯式 `fork()`+`go_pipe`/`err_pipe`+`execve()`；`.agent_instance.lock`/`.worker_instance.lock`+`POST /v1/recover/clear-degraded` 同步刷新；`spawning` 四要素恢復規則＋13 負向/`503`），準備 R19 複審 |
| R19 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×2（1: `fork()` 子進程可能繼承 `.agent_instance.lock` FD 致 agent 崩潰後代存活時無法重啟或離線清污；2: 世代檢查與 `active_execs` 啟動預留登記缺原子邊界與取消排空契約） | P2×1 全數修復（`WK-11` 新增 `verify_503_probe_result` 嚴格分離 Docker 退出碼／`OBS_503=1`／`PROBE_RC 1..125`，並加入模擬 `docker run` `rc=125`／缺 `503`／`rc=127` 負向測試） | Codex `gpt-6.1-terra` R19（2026-11-20 13:36:41 UTC 審查）；於 2026-11-20 13:39:24 UTC 全部修復（`O_CLOEXEC`＋子進程顯式關閉鎖 FD／`close_range` 白名單與 `SIGKILL` 測試；`ExecLifecycle` 同鎖預留、`reconcile_in_progress` 排空與雙屏障競態測試；`verify_503_probe_result` 獨立校驗），準備 R20 複審 |
| R20 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×2（1: `fork()` 後關鎖前窗口仍可使暫停子進程繼承 `.agent_instance.lock` 阻塞重啟與離線恢復；2: 並發合法 `/v1/reconcile` 缺單一擁有者與代次互斥而可重疊排空並互清布林旗標） | P2×1（`done.notify_waiters()` 缺釋鎖前等待註冊與受鎖保護完成謂詞而可能漏喚醒）；已將上輪 `WK-11` P2 確認閉環；於 2026-11-20 13:44:46 UTC 全數修復（`PreLockSpawner` 鎖前孵化＋雙重 `fork` 零鎖繼承＋`SIGSTOP`/`SIGKILL` 測試；`reconcile_queue_mutex`＋具 `op_gen` `active_reconcile`；`watch::Sender<bool>` 鎖內訂閱＋循環重查與確定性測試），準備 R21 複審 | Codex `gpt-6.1-terra` R20（2026-11-20 13:41:29 UTC 審查）；於 2026-11-20 13:44:46 UTC 完成 R21 前全數修訂 |
| R21 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×3（1: 雙重 `fork` PID 回報早於 `M` 退出與 child `setpgid` 建立致 agent 過繼前誤將未成組 child 判 `ESRCH`；2: 排空途中新增的停妥確認或雙目錄清理失敗可能被 `/v1/reconcile` 回 `200 clean` 掩蓋；3: `SCM_RIGHTS` 傳入 `spawner` 之 `err_w`/`stdout_w`/`stderr_w` 未明定 `fork` 後即時關閉致正常流卡 EOF） | P2×1（`completed` 僅置於待移除條目而移除後重查資料來源不完整）；R20 鎖前孵化與對帳互斥確認生效＋R19 `WK-11` 維持閉環；於 2026-11-20 13:49:33 UTC 全數修復（`waitpid(M)`＋`rdy_pipe` `'P'` 過繼握手＋未握手禁判 `ESRCH`；四角色 FD 即時關閉表＋有界 EOF；同鎖 `recent_terminal_outcomes`＋`watch<Option<ExecTerminalOutcome>>`＋回 `200` 前重檢記憶體／磁碟降級與全數 `Clean`＋多條目與排空失敗測試），準備 R22 複審 | Codex `gpt-6.1-terra` R21（2026-11-20 13:46:51 UTC 審查）；於 2026-11-20 13:49:33 UTC 完成 R22 前全數修訂 |
| R22 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（過繼握手測試時序矛盾：`spawner` 須先 `waitpid(M)` 後回報 agent，與在 `HandshakePending` 同時暫停 `M` 矛盾） | P2×2（1: 終態表缺正常建置回收規則會無界增長；2: `HashMap<ExecId, ExecTerminalOutcome>` 型別與混寫 `Pending`/`Some(outcome)` 不一致）；確認 R21 排空期新降級阻擋、四角色關 FD／EOF 與 `WK-11` 閉環；於 2026-11-20 13:53:20 UTC 全數修復（區分 `(H1)` `ReservedSpawning` `M` 寫內部 `pid_pipe` 後雙停 `M`+child 與 `(H2)` `M` 已回收 `HandshakePending` 僅停 `child` 兩段測試；正名為有界 `reconcile_outcomes: HashMap<ExecId, ExecTerminalOutcome>` 僅為 `tracked_by_reconcile` 寫入並於對帳完結消費歸零＋僅含 `Clean|Degraded`＋500+ 無對帳壓力測試），準備 R23 複審 | Codex `gpt-6.1-terra` R22（2026-11-20 13:51:17 UTC 審查）；於 2026-11-20 13:53:20 UTC 完成 R23 前全數修訂 |
| R23 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（H2 測試缺少在 `child` `setpgid` 與寫 `'P'` 前阻止偷跑之確定性同步屏障，致測試可能錯過 `HandshakePending` 窗口） | P2×1（對帳逾時收尾後，原標記為追蹤之仍活躍條目遲到結算時仍可寫入 `reconcile_outcomes` 而無消費者清除）；確認 R22 `reconcile_outcomes` 型別一致性已閉環；於 2026-11-20 13:57:22 UTC 全數修復（新增測試專用 `test_pre_setpgid_gate` 通報阻塞→斷言未設 PGID／未寫 `'P'`→放 `M` 退入 `HandshakePending`→確認 `'T'` 停止後發請求並同規確認 `(H1)` `'T'` 停止；改採代次擁有權 `tracked_by_reconcile_gen: Option<u64>`，對帳任何收尾同鎖撤銷仍活躍條目追蹤並清空批次、結算僅為尚活躍匹配 `op_gen` 寫入＋新增逾時遲到結算歸零及後續對帳無舊代干擾測試），準備 R24 複審 | Codex `gpt-6.1-terra` R23（2026-11-20 13:55:12 UTC 審查）；於 2026-11-20 13:57:22 UTC 完成 R24 前全數修訂 |
| R24 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（H1/H2 測試所要求之 `M` 寫 `pid_pipe` 後暫停與待 child `'B'` 後放行 `M` 缺專用同步屏障，致 `M` 可先退出競態） | P2×0（確認 R23 逾時追蹤撤銷與終態表雙歸零設計已閉環）；於 2026-11-20 14:00:20 UTC 完成修復（新增測試專用 `test_m_pre_exit_gate = (mn_w, mr_r)`，明定四角色與 `child` 成敗即關規則及 `(H1)`/`(H2)` 精確放行與 `'T'` 停止時序），準備 R25 複審 | Codex `gpt-6.1-terra` R24（2026-11-20 13:58:59 UTC 審查）；於 2026-11-20 14:00:20 UTC 完成 R25 前修訂 |
| R25 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（`WK-09` 驗收涵蓋依 `/cancel`/`/v1/reconcile` 觸發之 H1/H2 請求測試，與同卡明確將該兩端點排除至 `WK-36` 衝突） | P2×0（確認 R24 `test_m_pre_exit_gate`／FD 契約與 R23 逾時撤銷均已閉環）；於 2026-11-20 14:03:18 UTC 完成修復（將 `WK-09` 明確收斂為雙專用測試門、握手階段與內部逾時降級單元測試，不呼叫未實作端點；並將 H1/H2 各自經 `/cancel` 與 `/v1/reconcile` 之完整端點請求與拒回 `200` 測試明確劃歸 `WK-36`），準備 R26 複審 | Codex `gpt-6.1-terra` R25（2026-11-20 14:01:55 UTC 審查）；於 2026-11-20 14:03:18 UTC 完成 R26 前修訂 |
| R26 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `FAIL` | P0×0；P1×1（`ADR-WK-04` L184 殘留 `Command::new(&buck2_bin)` 與下文 `PreLockSpawner` 雙重 `fork`＋`go_pipe`＋`execve` 矛盾） | P2×1 全數修復（`測試矩陣` 執行引擎行補齊 `cargo test -p orion-worker --lib executor::buck2_agent` 及 `WK-09 >= 16`/`WK-36 >= 29` 門檻）；確認 R25 `WK-09`/`WK-36` 職責切分與 `R24` 屏障／`R23` 逾時撤銷維持閉環；於 2026-11-20 14:06:54 UTC 全數修復（同步更新 `ADR-WK-04`、`GC-WK-02` 改明定預構建 `execve` `argv`/環境＋嚴禁 `Command::spawn` 阻塞 `pre_exec` 屏障，並補全測試矩陣命令欄），準備 R27 複審 | Codex `gpt-6.1-terra` R26（2026-11-20 14:05:23 UTC 審查）；於 2026-11-20 14:06:54 UTC 完成 R27 前修訂 |
| R27 | 38 卡修訂版（`WK-01`～`WK-38`）與 `plan-status.md` | `PASS` | P0×0；P1×0（確認 R26 P1 `ADR-WK-04`/`GC-WK-02` `execve` 統一與 R26 P2 `測試矩陣` 補齊皆已閉環，38 卡／`plan-status.md` 一致且遵守延後邊界） | P2×1（`SCM_RIGHTS` 接收端 `recvmsg` 不自動繼承傳送端 `FD_CLOEXEC`）；已於 R27 後即時補強明定 `spawner` 使用 `recvmsg(..., MSG_CMSG_CLOEXEC)`＋`F_SETFD(FD_CLOEXEC)` 與 `child` 顯式驗證 `FD_CLOEXEC`（含 `WK-09` AC／單元測試），預備 R28 零 P2 終審 | Codex `gpt-6.1-terra` R27（2026-11-20 14:08:51 UTC 審查獲 `VERDICT: PASS`）；於 2026-11-20 14:09:33 UTC 補強 P2 細節 |
| R28 | 38 卡最終版（`WK-01`～`WK-38`）與 `plan-status.md` | `PASS` | P0×0；P1×0（確認 R27 P2 `SCM_RIGHTS` 接收端 `MSG_CMSG_CLOEXEC`＋`F_SETFD(FD_CLOEXEC)` 與 `child` 顯式設檢已閉環，38 卡與 `plan-status.md` 完全一致且嚴守既定範圍邊界） | P2×0（零遺留） | Codex `gpt-6.1-terra` R28（2026-11-20 14:10:59 UTC 審查獲 `VERDICT: PASS — 0 P0、0 P1、0 P2`）；於 2026-11-20 14:11:07 UTC 完成最終對帳收口 |

## 非目標與延後項

| ID | 延後內容 | 原因 | 重启條件 | 承接位置 |
|---|---|---|---|---|
| DEFER-WK-01 | 分散式 Buck2 Remote Execution（RBE）與跨機共用 CAS 快取 | 初期以單機 `scorpiofs` 共用唯讀 MST/2 CAS 滿足 `PT-05` 測試交付 | 多節點大倉構建加速需求明確時 | 後續日期計劃 |
| DEFER-WK-02 | cgroup v2 per-attempt 委託、`pids.max`＋`LimitNPROC` 餘量與 CPU/記憶體 QoS 限額 | 依用戶原則本期專注簡潔容器化測試部署，不引入宿主機 cgroup 委託複雜度 | 進入生產多租戶加固或 `PT-08` 時 | `orion2/docs/plan/plan-long.md` `PT-08` |
| DEFER-WK-03 | mTLS 客戶端憑證與 SPIFFE 自動簽發 | 測試階段對齊短效 HS256 JWT 即可 | 啟用 `DEFER-ORION-05` mTLS profile 時 | `orion2/docs/plan/plan-long.md` `DEFER-ORION-05` |
| DEFER-WK-04 | `orion-worker` 映像檔自動化簽章發布（`Task type = release`） | 須與 `PT-06`/`PT-08` 對齊 artifact ownership | 啟動 `PT-06` / `PT-08` 時 | `orion2/docs/plan/plan-long.md` `PT-06`、`PT-08` |
| DEFER-WK-05 | 伺服器端主動推播憑證撤銷通道與跨重連租約無縫續接 | 現行 `orion-server` 僅於 WS 升級時捕獲 JWT（`ws.rs:284-285`） | 控制面規劃即時撤銷廣播或重認證幀時 | 後續控制面安全計劃 |
| DEFER-WK-06 | 三路徑定容 `tmpfs` 硬上限啟動驗證（`/proc/self/mountinfo` 掃描）、專用區塊裝置／DM／LVM LV 與 project quota | 依用戶原則本期專注簡潔測試部署，先以 `WorkspaceManager` 空間檢查與 LRU 支撐測試 | 需要嚴格防寫爆宿主機磁碟之生產部署時 | 後續生產安全加固計劃 |
| DEFER-WK-07 | `mega2` MST/2 服務端對任意歷史 commit 與未合併 CL 發布固定 `namespace_view_id` 視圖 | 現行 `../mega2/src/api/router/snapshot_router.rs:673-776` 僅提供頭端視圖，本期不改 `../mega2` 源碼，保留可選 `libra` 後端承接 | `mega2` 排期擴展 MST/2 支援歷史與 CL 視圖時 | `mega2` 後續 MST/2 計劃 |
| DEFER-WK-08 | 宿主機防逃逸安全加固（雙帳號最小 4 能力、`pivot_root` 兩段式唯讀重掛載、`CLONE_NEWPID`/`NEWNET`/`NEWIPC`、1:1 容器終止重置代理、多因子反偽造 `mountinfo` 卸載與動態一次性建置容器／KVM VM） | 依用戶明確決議，本期不考慮主機安全且採四容器一次性靜態部署以極簡化測試環境 | 面向不可信任程式碼之生產上線或 `PT-08` 階段 | 後續生產安全加固計劃 / `PT-08` |

## 實施證據匯總

新計劃的運行證據只寫在這裡。成稿時僅保留表頭。

| 時間 | 任務 | 命令或 CI | 结果 | 備註 |
|---|---|---|---|---|
| 2026-11-21 07:55:32 UTC | WK-01 | `cargo test -p orion-worker --lib config` (7 passed, 0 failed); `cargo build -p orion-worker --bin orion-worker`; zero storage dep guard (`OK: zero hits`); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 新增 `crates/orion-worker` 骨架與核心 `WorkerConfig`（`vars_os()` 零非 UTF-8 panic、預設 `ws://` 僅允內網 IP 字面量且橋接服務名需 `ORION_ALLOW_CONTAINER_BRIDGE=1`＋顯式非零埠），同步更新 `orion-contracts`/`orion-logs` `bootstrap` workspace 成員清單測試 |
| 2026-11-21 08:18:07 UTC | WK-15 | `cargo test -p orion-worker --lib config::tests::rejects_invalid_backend_executor_and_endpoints -- --exact` (1 passed); `cargo test -p orion-worker --lib config::tests::rejects_unrecognized_worker_env_keys -- --exact` (1 passed); `cargo test -p orion-worker --lib config` (13 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `WorkspaceBackend`、`ExecutorKind`、HTTP(S) 端點 URL 校驗、各項正整數有界上限及 `WorkerConfig::SUPPORTED_ENV_KEYS` 註冊表與未識別鍵 fail-closed 拒絕 |
| 2026-11-21 08:30:22 UTC | WK-02 | `cargo test -p orion-worker --lib auth::tests::file_atomic_rename_rotation -- --exact` (1 passed); `cargo test -p orion-worker --lib auth::tests::local_hs256_signing_passes_server_policy -- --exact` (1 passed); `cargo test -p orion-worker --lib` (20 passed: auth 7 + config 13, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `CredentialProvider`（JWT 檔原子 `rename` 輪換、本機 HS256 簽發符合 `SERVER_RUNNER_JWT_POLICY`、雙模式互斥、claims 驗證、`Debug`/`Error` 脫敏及 `ORION_WORKER_JWT_*`/`ORION_JWT_*` 註冊） |
| 2026-11-21 09:51:58 UTC | WK-03 | `cargo test -p orion-worker --test ws_session ws_plaintext_error_codes_and_register_conflict -- --exact` (1 passed); `cargo test -p orion-worker --test ws_session ws_deadline_closes_old_socket_and_reconnects -- --exact` (1 passed); `cargo test -p orion-worker --test ws_session` (10 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `WsClient`/`start_managed`/`ActiveManagedSession`/`tls.rs`（真實 `wss://` 自訂 CA 握手與拒絕、`ws://` 內網 IP 核驗、64 KiB 幀限、6 種純文字錯誤碼與 JSON 雙解碼、Heartbeat/Ping-Pong、`conflict`/`unavailable`/`invalid_jwt`/HTTP 401 自動退避重連＋憑證重載、滿載佇列不阻塞錯誤/期限重連且透過 `watch` 暴露新連線 handle、亞秒精度 `renewal_deadline` `>= deadline && <= 100ms` 關閉柵欄） |
| 2026-11-23 02:17:20 UTC | WK-04 | `cargo test -p orion-worker --test coordinator_lifecycle cancel_and_stale_lease_drop_old_frames -- --exact` (1 passed); `cargo test -p orion-worker --test coordinator_lifecycle` (19 passed, 0 failed, 3 ignored); `cargo test -p orion-worker --test ws_session` (10 passed, 0 failed); `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` (workflow ok); `RUN_ID=wk04-verify bash scripts/ci/run-integration.sh` + `collect-evidence.sh` + `check-evidence.sh` (38 targets, `coordinator_lifecycle` 3 passed, `evidence ok`, `isolation-test passed`) & `RUN_ID=wk04-r9-focused` re-verified `coordinator_lifecycle` 3/3; `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成 `TaskCoordinator`/`LeaseBoundEmitter`/`FrameSink`/`TaskRunner` 及 `ws.rs` per-lease 出站與寫入中斷柵欄、嚴格 FIFO 不丟棄 `stale_lease`（相鄰合併＋滿載 fail-closed）、`SessionTermination`＋優先 `ctrl_tx` 飽和斷線即時中斷、`StampedEvent`/`min_live_generation` 防舊世代覆寫、`deliver_connected` 飽和搶佔、`send_message_flushed` socket 落寫確認、`WsOutboundHandle::close_session` 實關連線與 `TaggedManagedWsHandle` 及 CI/文檔接線 |
| 2026-11-23 03:43:41 UTC | WK-05 | `cargo test -p orion-worker --lib workspace` (4 passed, 0 failed); `cargo test -p orion-worker --test workspace_manager` (15 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `WorkspaceManager`（共享 `/attempts/<id>/src`、私有 `0700` `/auth/<id>`、`.worker_instance.lock` 非阻塞 `EWOULDBLOCK`＋`.worker_recovery.lock` `flock` 偏序、原子 `fsync+rename` `.worker_dirty_workspaces.json`、`cleanup_orphans`/`cleanup_attempt` 先轉 `Degraded` 再落盤與刪除失敗全記錄、損壞／缺失標記 fail-closed、`verify_and_clear_dirty_state(agent_reconcile_clean, scorpio_clean)`、路徑正規化＋symlink/canonical 防逃逸＋單層 `<attempt_iso>`、`SpaceProbe`/`StatvfsSpaceProbe` 與 `touch_cache_entry`＋`atime/mtime` 真 LRU 淘汰） |
| 2026-11-23 03:55:16 UTC | WK-06 | `cargo test -p orion-worker --test scorpio_workspace view_id_and_http_guards -- --exact` (1 passed); `cargo test -p orion-worker --test scorpio_workspace` (6 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `ScorpioWorkspaceProvider` 核心（`derive_mst2_view_id` 精確計算 `sha256("mega.mst2.namespaceview\0" \|\| commit_sha)`、`source=None` 回 `missing_source_ref`、禁 redirect、零變更重試、4 MiB 流式響應上限、60s 逾時、獨佔 `control_lock` 固定 `{"kind":"view","view_id":...}` 建立與掛載路徑驗證，以及 `500 SNAPSHOT_ERROR` 差集清理新增 `Failed` 條目） |
| 2026-11-23 04:08:16 UTC | WK-16 | `cargo test -p orion-worker --test scorpio_reconcile ambiguous_create_bounds_blocked_list_and_degrades -- --exact` (1 passed); `cargo test -p orion-worker --test scorpio_reconcile concurrent_calls_serialize_without_destroying_live_workspace -- --exact` (1 passed); `cargo test -p orion-worker --test scorpio_reconcile` (8 passed, 0 failed); `cargo test -p orion-worker --test scorpio_workspace` (6 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成 `ScorpioWorkspaceProvider` 獨佔互斥序列化、`destroy_workspace`/`release_workspace(_, false)` 強制持久化 `.worker_dirty_workspaces.json` 並跨重啟保留、`POST /v3/workspaces` 模糊結果（逾時／EOF／2xx 斷流或超限）單一 `reconcile_deadline`（預設 30s）約束盡力清理並一律轉 `Degraded`、失敗清理孤兒轉 `Degraded`，以及 `reconcile_startup` 檢查髒標記、API 全清與 `<scorpio_store_root>/workspaces-v3/` 磁碟殘留（非 `NotFound` stat 錯亦轉 `Degraded`）／`statfs` `0x65735546`／`ENOTCONN` 偵測 |
| 2026-11-23 04:43:55 UTC | WK-07 | `cargo test -p orion-worker --lib libra` (3 passed, 0 failed); `cargo test -p orion-worker --test libra_fetch` (6 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成可選 `LibraFetcher` 與 `CancellationToken`（受信任 `ORION_WORKER_MEGA2_BASE_URL`＋`repo_path` 嚴格組合、`source=None` 回 `missing_source_ref`、參數陣列、`env_clear()` 最小白名單＋`LIBRA_NO_HOOKS=1`、私有 `<work_root>/auth/<attempt_id>` 隔離與 RAII `Drop` 用畢即刪、非同步 `<= 16 KiB` token 讀檔＋stdin `auth login --with-token`＋token 脫敏、兩段 `fetch --depth 1`→`rev-parse --verify`→完整 `fetch`→`switch --detach` 驗 `HEAD == commit_sha`、`commit_not_found` 及全程含讀檔／輸出排空之 120s 單一總逾時與進程組終止） |
| 2026-11-23 05:01:30 UTC | WK-17 | `cargo test -p orion-worker --lib artifacts` (3 passed, 0 failed); `cargo test -p orion-worker --test artifact_upload` (6 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成可選 `ArtifactUploader` 與 `upload_then_cleanup`（預設 `ORION_WORKER_UPLOAD_ARTIFACTS=false` 零出站請求與零讀檔；啟用時嚴限根路徑受信任 `ORION_WORKER_MEGA2_BASE_URL` 執行 `POST /api/v1/repos/{encoded_repo}/artifacts/batch` → 同源 `PUT .../objects/{oid}` → `POST .../commit` 並驗 `status == "ok"` 且零 `missing_objects`，禁 redirect、零重試、10s 總逾時、payload 與響應皆 `<= 1 MiB`；Bearer token 與檔徑於 `Debug`/`Error`/`ArtifactUploadOutcome` 及 `tracing` 全部欄位全面脫敏；HTTP 5xx/4xx/3xx/跨源 href/`missing_objects`/逾時/超限均記錄脫敏告警並正常返回不阻塞工作區清理） |
| 2026-11-23 06:34:00 UTC | WK-08 | `cargo test -p orion-worker --test fake_buck2_flow` (10 passed, 0 failed, 1 ignored); `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` (`workflow ok`); `RUN_ID=wk08-verify bash scripts/ci/run-integration.sh` + `collect-evidence.sh` + `check-evidence.sh` (39 targets, `fake_buck2_flow` 1 passed, `isolation-test passed`, `evidence ok`) & `RUN_ID=wk08-r2-focused` re-verified live pre-`Complete` SSE `Last-Event-ID=2` replay + `GET /v1/attempts/{id}/targets`; `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成 `BuildExecutor` trait、`ExecutionEvent`/`ExecutionOutcome`/`ExecError::{UnconfirmedStop, CleanupFailedDegraded}`、僅顯式 `ORION_WORKER_EXECUTOR=fake` 啟用之 `FakeBuck2Executor`（`<= 50ms` 取消／逾時回 `cancelled = true`）、`ExecutorTaskRunner` 接線 `TaskCoordinator`＋`WorkspaceManager`/`ScorpioWorkspaceProvider`（正常與已確認取消傳入 `confirmed = true` 清理；準備期間強止零孤兒；遇 `UnconfirmedStop` 或 `CleanupFailedDegraded` 於等出站 forwarder／`Complete` 前立即持久化 `.worker_dirty_workspaces.json` 並降級保留共享工作區／零 `scorpiofs` `/destroy`、拒絕 `Complete(success=true)` 並立即轉 `Degraded`），以及真實 `orion-server` 活體 SSE `Last-Event-ID` 續傳＋`TargetStatus` 持久化驗證與 `scripts/ci/*`＋`docs/operations/ci.md` 接線 |
| 2026-11-23 08:08:00 UTC | WK-09 | `cargo test -p orion-worker --lib executor::buck2_agent::tests::rejects_control_chars_flag_injection_and_path_iso -- --exact` (1 passed); `cargo test -p orion-worker --lib executor::buck2_agent::tests::fork_go_pipe_exec_barriers_eof_and_startup_conversion -- --exact` (1 passed); `cargo test -p orion-worker --lib executor::buck2_agent::tests::cleanup_failure_emits_explicit_failure_and_degrades_for_each_dir -- --exact` (1 passed); `cargo test -p orion-worker --lib executor::buck2_agent` (19 passed, 0 failed); `cargo fmt --all --check && cargo check -p orion-worker --lib --bins && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成常駐 `buck2-agent` 核心服務（`src/executor/buck2_agent.rs`）：雙重 target 校驗與單層 `attempt_iso` 校驗、`PreLockSpawner` 鎖前孵化零鎖繼承與 `O_CLOEXEC` `.agent_instance.lock`/`.recovery.lock`＋`PR_SET_CHILD_SUBREAPER`、四角色 FD 即關與 `SCM_RIGHTS` `MSG_CMSG_CLOEXEC`＋顯式 `FD_CLOEXEC` 驗證、`ReservedSpawning -> HandshakePending -> WaitingGate -> Running` 兩階段收養／PGID 顯式握手（`#[cfg(test)]` 雙屏障 `test_m_pre_exit_gate`/`test_pre_setpgid_gate`）、重複 `exec_id`/`attempt_iso` 拒單（`409`）、與 stdout/stderr 串流並發之 `waitpid(-pgid)`＋`kill(-pgid, 0)==ESRCH` 確認及排除下游背壓之 `ESRCH` 後 pipe EOF 檢查，以及 `<cwd>/buck-out/<iso>`／`<state_root>/<iso>` 任一刪除失敗持久化 `.agent_degraded.json` 並跨重啟回 `503` |
| 2026-11-23 08:40:00 UTC | WK-36 | `cargo test -p orion-worker --lib executor::buck2_agent::tests::live_clear_degraded_refreshes_memory_and_spawning_recovery_enforces_proof -- --exact` (1 passed); `cargo test -p orion-worker --lib executor::buck2_agent::tests::overlapping_reconcile_mid_drain_degrade_and_persistent_outcome_guard -- --exact` (1 passed); `cargo test -p orion-worker --lib executor::buck2_agent` (33 passed, 0 failed); `cargo fmt --all --check && cargo check -p orion-worker --lib --bins && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成 `confirm_pgid_stopped(pgid)`（`SIGTERM`→3s `SIGKILL`→`waitpid(-pgid)==ECHILD`＋`kill(-pgid,0)==ESRCH`）、`POST /v1/exec/{exec_id}/cancel`（雙刪＋單調粘性 `Degraded` 終態快取）、`POST /v1/reconcile` 單調所有權柵欄（`.reconcile_owner.json`、`409 STALE_RECONCILE_EPOCH`/`CONFLICT_WORKER_SESSION`/`REPLAYED_RECONCILE`、`/v1/exec` `409 STALE_WORKER_SESSION`）、獨立任務容斷線保護＋全域鎖偏序 `.agent_instance.lock -> reconcile_queue -> admission -> .recovery.lock`、`tracked_by_reconcile_gen` 逾時撤銷＋有界純型別 `reconcile_outcomes` 與回 `200` 前重檢降級／全 `Clean` 歸零、常駐熱恢復 `POST /v1/recover/clear-degraded`（`409 AGENT_BUSY_ACTIVE_EXECS`＋同鎖重置 `persistent_degraded = None`）與離線 `verify_clean_and_clear_degraded`（`EWOULDBLOCK` 拒在線＋`spawning` 四要素／同 UID `/proc` 掃描與損壞／缺 `pgid`／`EIO` fail-closed），並以 33 項單元測試覆蓋 `/cancel` 與 `/v1/reconcile` 端點級 `(H1)`/`(H2)`、斷線容錯、逾時粘性快取、重疊對帳、多條目排空及 520 次有界壓力驗證 |
| 2026-11-23 09:49:00 UTC | WK-18 | `cargo test -p orion-worker --lib executor::buck2_remote` (1 passed); `cargo test -p orion-worker --test buck2_remote_agent output_cap_drains_without_deadlock -- --exact` (1 passed); `cargo test -p orion-worker --test buck2_remote_agent broken_stream_and_cleanup_failure_fail_closed -- --exact` (1 passed); `cargo test -p orion-worker --test buck2_remote_agent` (14 passed, 0 failed); `cargo fmt --all --check && cargo check -p orion-worker --lib --bins && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成並發讀流分片器 `OutputChunker`/`ChunkAccumulator`（`src/executor/chunker.rs`：強制硬邊界 `4 <= max_chunk_bytes <= 8 KiB`、`0 < flush_interval <= 250ms`、`0 < max_total_bytes <= 64 MiB`、stdout/stderr 各自獨立串流 UTF-8 carry buffer、`DownstreamState` 有界背壓切換非阻塞投遞使下游開啟不讀亦零死鎖排空至 EOF、`64 MiB` 上限單次截斷提示）與遠端執行客戶端 `RemoteBuck2Executor`（`src/executor/buck2_remote.rs`：禁 redirect `Policy::none()`＋`no_proxy()`、序列互斥 `reconcile_mutex` 與單調序號 `GenerationState` 防止重疊／亂序對帳覆寫新世代或還原失敗、穩定 UUID `session_id` 與遞增 `reconcile_seq` 呼叫 `POST /v1/reconcile` 僅於 `200 clean` 寫入 `agent_epoch`、`/v1/exec` 附加世代憑證並於 `409 STALE_WORKER_SESSION` fail-closed、有界單行 `256 KiB`／響應 `64 KiB`、`cleanup_ok == false` 強制轉 `ExecError::CleanupFailedDegraded` 絕不成功、輸出投遞響應取消／逾時且 `/cancel` 停妥確認嚴格優先於非阻塞輸出 flush 否則回 `ExecError::UnconfirmedStop`），並以 14 項端對端測試＋1 項單元測試覆蓋雙目錄失敗重啟保留 `DEGRADED_PRESERVED`、斷流 `/cancel` 與 `UnconfirmedStop`、過期 `409`、開啟停滯接收端取消／逾時／排空、重疊對帳序列化與 `ExecutorTaskRunner` 工作區保留 |
| 2026-11-23 10:53:30 UTC | WK-10 | `cargo test -p orion-worker --lib parser` (7 passed, 0 failed); `cargo test -p orion-worker --test cli_check_config startup_reconciles_buck2_before_workspace_cleanup_and_degrades_if_unconfirmed -- --exact` (1 passed); `cargo test -p orion-worker --test cli_check_config` (15 passed, 0 failed); `cargo fmt --all --check && cargo check -p orion-worker --lib --bins && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成線性時間零正則容錯 `TargetStatusParser`/`TargetParsingExecutor`（`src/parser.rs`：開工發 `running`、區分 `Action succeeded` 進度與權威終態且失敗建置必對帳全部請求目標為 `failed`、不合法與超大行容錯忽略不 panic 並於取消背壓下仍原樣保留全量輸出流、全輸出通過 `WsMessage::validate()`）、優雅關機與啟動對帳柵欄（`src/shutdown.rs`：`.worker_instance.lock` `O_CLOEXEC`＋`LOCK_NB`、不替換 `.boot_epoch.lock` 單調配置含清 `.boot_epoch.tmp`／`fsync`／原子 `rename`／目錄 `fsync` 與損壞／零／`u64::MAX` fail-closed、`run_worker_startup_reconcile` 嚴格先檢 `.worker_dirty_workspaces.json` 與 `buck2-agent` `/v1/reconcile` 後方清工作區否則跨重啟保留並轉 `Degraded`、`SIGTERM`/`SIGINT` `ShutdownController` 與 `AgentShutdownState`（`send_replace(true)` 保留訊號給晚訂閱請求）／`drain_agent_on_shutdown` 404 重試排空、`.inflight_execs` 目錄開檔或遍歷 I/O 錯嚴格 fail-closed 並在逾時／取消失敗時於 `.recovery.lock` 下合併既有外部 `preserved_paths` 與 `reason` 或完整保留損壞記錄同步落盤 `.agent_degraded.json`）及雙主子命令組裝（`src/main.rs`：`orion-worker run` 與 `orion-worker buck2-agent --listen --state-root` 含停機感知＋有界 `/v1/exec` body 讀取與 HTTP 關閉寬限防停滯連線卡死），並以 15 項整合測試＋7 項單元測試覆蓋雙子命令真實二進位 `SIGTERM` 優雅停機（含停滯 request body、零 receiver 晚訂閱保留訊號、排空逾時合併既有外部路徑與損壞檔 fail-closed 及 `.inflight_execs` 不可讀 fail-closed）、取消背壓零丟失輸出、16 執行緒 `.boot_epoch.lock` 並行無重複及啟動對帳順序與跨重啟降級保留 |
| 2026-11-23 11:20:30 UTC | WK-38 | `cargo test -p orion-worker --test cli_check_config check_env_file_uses_real_loader_and_rejects_unknown_key -- --exact` (1 passed); `cargo test -p orion-worker --test cli_check_config clear_degraded_and_clear_dirty_require_clean_verification -- --exact` (1 passed); `cargo test -p orion-worker --test cli_check_config` (18 passed, 0 failed); `cargo build -p orion-worker --bin orion-worker`; `cargo fmt --all --check && cargo check -p orion-worker --lib --bins && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成 `orion-worker` 運行前預檢與可驗證髒狀態恢復 CLI（`src/config.rs` 新增有界 `<= 256 KiB` 嚴格 dotenv 解析器與 `WorkerConfig::from_env_file`；`src/main.rs` 補齊 `run --check-config` 驗證設定、活體憑證／可選 `ORION_WORKER_CA_FILE` TLS 憑證鏈／可選 `ORION_WORKER_MEGA2_TOKEN_FILE`（僅允許單一結尾 LF/CRLF 並嚴拒首尾空白與控制字元）並透過統一嚴格無 redirect、無 proxy、有界響應與逾時之 HTTP client 無條件雙探測 `scorpiofs` 與 `buck2-agent` `/health` 且不連線 `orion-server` WS、`check-env-file <path>` 經真實 `WorkerConfig::from_env_map()`＋`SUPPORTED_ENV_KEYS`＋`CredentialProvider::from_config()` 離線校驗容器期路徑並拒絕未知鍵／重複鍵／畸形語法、`buck2-agent [--state-root <dir>] clear-degraded --verify-clean [--agent-url <url>]` 熱呼叫 `POST /v1/recover/clear-degraded` 同步刷新記憶體降級態或離線呼叫 `verify_clean_and_clear_degraded` 拒在線 `EWOULDBLOCK` 並驗 `spawning` 四要素與雙目錄淨空，以及 `clear-dirty-state --verify-clean --buck2-agent-url <url>` 嚴守 `.worker_instance.lock (LOCK_NB) -> .worker_recovery.lock -> .boot_epoch.lock -> POST /v1/reconcile 200 clean` 順序並核驗 `.worker_dirty_workspaces.json` 有效且 `/attempts` 與 `scorpiofs` 淨空後方刪除），並於 `tests/cli_check_config.rs`（18 項全綠）覆蓋雙端點不可達、302 redirect、`HTTP_PROXY`/`ALL_PROXY` 直連繞過、畸形 CA／缺失與邊界控制字元 Mega2 token 及在線／離線互斥恢復流程 |
| 2026-11-23 11:42:10 UTC | WK-19 | `cargo test -p orion-server --lib config` (12 passed, 0 failed); `cargo test -p orion-server --bin orion-server` (2 passed, 0 failed); `cargo test -p orion-logs --lib s3` (4 passed, 0 failed); `cargo build -p orion-server --bin orion-server`; `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成 `orion-server` 與 `orion-logs` 隔離容器橋接測試網路顯式 opt-in（`ORION_ALLOW_CONTAINER_BRIDGE=1`）：預設（未設或非 `1`）原樣保留既有 `parse_loopback_listen`／`validate_loopback_endpoint` 與 `127.0.0.1` 嚴格拒絕；設為 `1` 時 `ServerConfig` 額外允許 `0.0.0.0:<非零埠>`（嚴拒 0 埠／前導 0／`+`／其他非 loopback 位址）、`orion-server health-check [--ready]` 將 `0.0.0.0:<port>` 映射至 `127.0.0.1:<port>` 探測以保持 `/v1/ready` loopback peer 防護、`AwsS3Store` 額外允許 `http://<RFC1123主機名>:<非零埠>`（依 WHATWG §3.5 / RFC 3696 §2 嚴拒 userinfo／路徑／query／fragment／0 埠／前導 0／`+`／十進位、八進位與十六進位替代 IPv4 字面量如 `0xa9fea9fe`／IPv6 字面量／非法字元），並同步更新 `docs/operations/server.md` 標明僅限隔離容器橋接測試網路 |
| 2026-11-23 11:59:20 UTC | WK-20 | `cargo test -p orion-worker --test mst2_fixture_server resolve_known_and_unknown_view_id -- --exact` (1 passed); `cargo test -p orion-worker --test mst2_fixture_server` (6 passed, 0 failed); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` | PASS | 完成規範 MST/2 Fixture 核心（`crates/orion-worker/Cargo.toml` 鎖定 `mst2-codec = "=0.4.0"` rev `dc5ec7650a221ec07a62f4dea4be9ddf17ad924e` 並刷新 `Cargo.lock`；`src/mst2_fixture.rs` 只讀遞迴建構 canonical MTP2 `Page`（支援一般檔／可執行檔／符號連結／空目錄與 `>128` 條目 Branch page，對全部條目計入 `scope` 前綴嚴守 `<= 256` 元件與 `<= 4096` 位元組上限）、`ServingDescriptor` 與 `view_id = derive_mst2_view_id(commit_sha)`，提供 `GET /health`、`GET /api/v2/snapshots/capabilities`（完全符合 `scorpiofs` canonical v2 profile，`frame_encodings: ["identity"]`）及有界請求體 `POST /api/v2/snapshots/resolve` 命中固定 `view_id` 回傳 canonical descriptor＋lease、未知 `view_id` 回傳定長有界 canonical `404 VIEW_NOT_FOUND`、錯 scope 回 `400 SCOPE_INVALID`、不支援 codec 回 `422 UNSUPPORTED_CODEC`），並以 6 項整合測試覆蓋超長輸入錯誤信封邊界與 256/257 元件及 4096/4097 位元組精確邊界 |
| 2026-11-23 12:07:00 UTC | WK-28 | `cargo test -p orion-worker --test mst2_fixture_server` (10 passed, 0 failed); `cargo build -p orion-worker --bin orion-mst2-fixture`; `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成規範 MST/2 Fixture 內容端點與獨立二進位：`src/mst2_fixture.rs` 實作 `POST /api/v2/snapshots/{sid}/metadata/pages`（依 `Page::pages_along_route` 組裝去重 `MetaPayload`＋`EndPayload` treeframe v2、`application/vnd.mega.treeframe;version=2`、`x-mega-snapshot-id` 與 `x-mega-request-digest` 標頭）、`POST /api/v2/snapshots/{sid}/objects`（嚴驗規範路徑與 `expected_digest`、去重 `ObjectPayload`＋`EndPayload` 分幀與 256 KiB／8 MiB 限制）、`GET /api/v2/snapshots/{sid}/blob`（嚴驗規範路徑與 `expected_digest` 並回傳精確位元組與強 `ETag`）及租約續約／釋放端點；新增 `src/bin/orion-mst2-fixture.rs`（`--root`、`--commit-sha`、`--scope`、`--listen` 含 `SIGTERM`/`SIGINT` 優雅關機），並於 `tests/mst2_fixture_server.rs`（10 項全綠）覆蓋 treeframe v2 串流解析、寬目錄路由、去重、越界路徑／摘要不符／未知快照拒絕與獨立二進位活體啟動及 `/health`／`/blob`／`SIGTERM` |
| 2026-11-23 12:11:00 UTC | WK-22 | `python3` 離線結構與零 `http://`/`https://` 檢查 (`OK: offline fixture files`); 實機 `buck2 2026-10-31-e8edae33cd7cbc6d042c58bb55a2a900ac6ad489` 隔離暫存目錄建置 `//smoke:ok` (`BUILD SUCCEEDED`, exit 0) 與 `//smoke:fail` (`BUILD FAILED`＋stderr 輸出診斷訊息, exit nonzero, `OK: real buck2 ok=0 fail=nonzero`); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 完成純離線最小 Starlark Buck2 fixture（`crates/orion-worker/tests/fixtures/minimal_buck2/{.buckconfig,smoke/rules.bzl,smoke/BUCK}`）：僅定義本機 `root = .` cell 與純 Starlark `ctx.actions.run` `smoke_cmd` 規則、零外部 prelude 與網路位址，並於本機真實 `buck2 2026-10-31` 嚴格 `set -euo pipefail` 腳本驗證 `//smoke:ok` 產出檔案且 `//smoke:fail` 輸出診斷並回非零退出碼 |
| 2026-11-23 12:26:30 UTC | WK-11 | 3 份 Dockerfile 詞法解析＋13 項負向偽造測試 (`OK: all 3 Dockerfiles and 13 negative fixtures validated`); `docker buildx build --check`（3/3 通過）；實機 `docker build -t orion-buck2-wk11-test -f deploy/Dockerfile.buck2 .`＋`Healthcheck.Test` 關閉埠拒通＋實機 `.agent_degraded.json` HTTP 503 (`OBS_503=1`/`PROBE_RC=22`)＋啟動健康 200 (`OK: real Docker buck2 image built and 503/200 HEALTHCHECK verified`)；真實 `scorpio --config-path deploy/worker-scorpio.toml.example config validate` (`OK`)＋額外嚴格白名單與零密鑰／私有路徑掃描；真實 `orion-worker check-env-file deploy/orion-worker.env.example`（正向通過＋未知鍵拒通）；`.gitignore` 與 `.libraignore` 一致性 (`OK: ignore parity`)；`cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` | PASS | 交付三份多階段 `rust:1.98-slim-bookworm`→`debian:bookworm-slim` Dockerfile（`deploy/Dockerfile.server`、`deploy/Dockerfile.worker` 含 named context `libra`、`deploy/Dockerfile.buck2` 鎖定 Buck2 `2026-10-31` 靜態 `musl` 並附 SHA-256 校驗與精確 `curl -fsS --max-time 2 http://127.0.0.1:2730/health` `HEALTHCHECK`）、`deploy/worker-scorpio.toml.example`、`deploy/orion-worker.env.example` 與初始 `docs/operations/worker.md`（完整記錄三映像角色、`ORION_WORKER_*`/`ORION_ALLOW_CONTAINER_BRIDGE=1` 設定表與 `worker-scorpio.toml` 範例） |
| 2026-11-23 12:32:00 UTC | WK-29 | `ORION_SECRET_DIR=/tmp/dummy-secrets ORION_TEST_PG_PASSWORD=<dummy-pg> ORION_TEST_S3_ACCESS_KEY_ID=<dummy-ak> ORION_TEST_S3_SECRET_ACCESS_KEY=<dummy-sk> docker compose -f deploy/compose.worker.yaml config --quiet` (exit 0); 控制面衛生與 `docs/operations/worker.md` 同步檢查 (`OK: compose.worker control-plane`); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 交付 `deploy/compose.worker.yaml` 隔離單橋接網路（`orion-worker-net`）控制面 4 服務（`postgres`、`rustfs`、`rustfs-init` 複用 `scripts/deploy/bootstrap-storage.sh` 建立 `orion2` bucket／作用域身份／`.readiness/sentinel`、`orion-server` 啟用 `ORION_ALLOW_CONTAINER_BRIDGE=1` 與唯讀 `/run/secrets:ro` 且僅對 `127.0.0.1` 發布端口），零 `docker.sock`／`network_mode: host`／硬編碼密鑰／私有路徑，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 12:38:30 UTC | WK-32 | 完整 8 服務 `docker compose -f deploy/compose.worker.yaml config --quiet` (exit 0); `docker compose config --format json` 驗證 `scorpiofs` build context 指向真實 `../scorpiofs/Dockerfile` 且 `orion-worker` 與 `buck2` 同路徑掛載 `orion-worker-attempts:/var/lib/orion-worker/attempts` (`OK`); 衛生與 `docs/operations/worker.md` 同步檢查 (`OK: compose.worker runner+fuse`); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 補齊 `deploy/compose.worker.yaml` 四個執行端與 FUSE 服務（`mst2-fixture` 服務唯讀 `minimal_buck2`、`scorpiofs` 以 `build.context: ../../scorpiofs`／`/dev/fuse`／`SYS_ADMIN`+`DAC_READ_SEARCH`／`apparmor:unconfined`／`stop_grace_period: 45s`／`rshared` 掛載 `${SCORPIO_HOST_STORE_DIR:?}`、`buck2` 以 `rslave`＋持久卷 `orion-buck2-state`＋共享 `orion-worker-attempts`、`orion-worker` 以 `additional_contexts: { libra: ../../libra }`／`rslave`／共享 `orion-worker-attempts`／私有持久卷 `orion-worker-auth`／全部上游 `service_healthy`），並同卡更新 `docs/operations/worker.md` 詳述 `rshared`/`rslave` 宿主前提、清理職責與一鍵啟動步驟 |
| 2026-11-23 13:06:18 UTC | WK-21 | `bash -n scripts/deploy/check-worker-deploy.sh` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --self-test` (`OK: check-worker-deploy.sh --self-test passed (29 cases + zero-temp-leak check)`); `bash scripts/deploy/check-worker-deploy.sh` (`OK: compose static check passed`, `OK: default worker deploy bundle validated`, 0.379s); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 交付可執行部署與 Compose 靜態檢查器 `scripts/deploy/check-worker-deploy.sh`：預設模式詞法驗證三份 Dockerfile（含嚴格 exec-form `HEALTHCHECK` 與 curl 選項／操作數白名單）、TOML／env 範例與 `deploy/compose.worker.yaml`（含 `scorpiofs` `rshared` 與 `buck2`/`orion-worker` `rslave` 綁定同一宿主 `source`、`/dev/fuse`、共享 `orion-worker-attempts` 與解析 `scorpiofs` context 指向真實 `Dockerfile`）；`--check-compose <file> [--env-file <file>]` 執行 `docker compose config --quiet`、`--no-interpolate --no-path-resolution --format json`（全樹由 Docker Compose 原生解析全部 flow-style／`build.args`／YAML 擴展／任意含空白與巢狀 `include:` 且保留相對路徑不展開）與 `--format json`（採單一 `EXIT` `CLEANUP_PATHS` 回收與顯式 `0700`/`0600` 暫存檔零憑證入 argv、零暫存殘留並隔離呼叫端敏感變數），拒絕硬編碼密鑰／預設密碼、URI 明文密碼、含非 ASCII 帳號之私有絕對路徑（天然排除 YAML 註解）、`docker.sock`、`network_mode: host` 與非 `127.0.0.1` 發布端口；`--self-test` 以獨立 CLI 子進程覆蓋 29 組正負向樣本＋零暫存洩漏驗證且靜態檢查耗時 `0.379s <= 5s` |
| 2026-11-23 14:02:40 UTC | WK-23 | `bash -n scripts/deploy/check-worker-deploy.sh` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --self-test` (`OK: check-worker-deploy.sh --self-test passed (61 cases + zero-temp-leak check)`); `bash scripts/deploy/check-worker-deploy.sh` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md docs/operations/server.md docs/operations/ci.md` (`OK: docs hygiene and relative links validated (3 file(s))`); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist scripts/deploy/check-worker-deploy.sh docs/plan/plan-status.md docs/plan/plan-20261120-worker-runner.md` (`OK: all 3 working tree path(s) within allowlist`); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 擴展 `scripts/deploy/check-worker-deploy.sh` 支援 `--check-docs <files...>`（全行掃描 ASCII 與非 ASCII 私有絕對路徑、硬編碼密鑰樣式、非佔位符 URI 密碼與敏感鍵賦值如 `PASSWORD=`/`API_KEY=`；以 CommonMark 容器感知遮罩統一保留行縮排與計數 `>` 深度、先剝離清單與引用標記再辨識頂層／清單同行／清單內嵌引用 fenced code（含引用結束與清單縮排退層自動閉合）、相對容器縮排 `>= base+4` 之縮排程式碼塊與以完整 `block_breaks`（空行、引用空行 `>`、引用深度變化、含清單／引用內 ATX 標題與 Setext 底線／分隔線／參考定義、僅於表頭與分隔列欄數以 `gfm_table_cell_count` 精確相等時進入 `in_table` 並寫入已確認 GFM 表格表頭／表體列含零 `|` 單欄列與未轉義 `|` 儲存格邊界以保留一般內文行內程式碼中之 `|`、清單起始與程式碼塊）約束且定長匹配之行內反引號，解析多行行內、多行參考式、blockquote／list 及巢狀縮排清單參考相對 Markdown 連結、同檔 `#anchor` 標題校驗、URL decode、拒絕 `file://`／絕對路徑／斷鏈）與 `--check-status-allowlist [files...]`（直接以 Python 原始位元組執行 `libra status --porcelain -z --untracked-files=all`，嚴格 NUL 分隔解析且保留 POSIX 反斜線字面檔名不轉 `/`、支援含空白與 `R`/`C` 雙路徑紀錄並核驗全部工作樹變更嚴格位於白名單內），並擴展 `--self-test` 至 61 組正負向測試（含正向一般內文與表頭分隔列欄數不符行內 `|` 程式碼、4 格縮排程式碼塊／清單內與清單嵌引用 fenced code，以及負向 GFM 表格同列跨格／零 `|`／無前導 `|` 表格列／頂層與清單內標題／段落／引用段落孤立反引號間壞連結、清單同行／未閉合清單 fence 後壞連結、巢狀縮排清單壞連結、壞標題錨點、`PASSWORD=`/`API_KEY=` 硬編碼、實建臨時 Libra 倉庫與反斜線檔名偽造拒絕） |
| 2026-11-23 15:21:45 UTC | WK-12 | `bash -n scripts/deploy/worker-compose-smoke.sh` (exit 0); Docker daemon 鎖網路碰撞與既有 `SMOKE_DIR`／外部 `STORE_DIR` 保護測試 (`OK: daemon lock, collision guards, and live smoke all passed`); `RUN_ID=wk12-smoke bash scripts/deploy/worker-compose-smoke.sh` (exit 0, 26.636s: `/etc/scorpiofs/scorpio.toml: OK`, `deploy/worker-scorpio.toml.example: OK`, `task-5daea5dd194a495c7918d0dd9010dbdf` `status=succeeded`, `targets` API `//smoke:ok` `status=success`, SSE `3110 chars` `complete=True`, `buck2` `rslave` 實見 `/var/lib/scorpiofs/store/workspaces-v3/feb0f762-1b18-4a4c-b13e-ecc4183cb81a/mount fuse`, 全部 8 容器／6 卷／1 網路／鎖網路與 `.tmp/test-infra/worker-smoke/wk12-smoke` 零殘留回收); `bash scripts/deploy/check-worker-deploy.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md && bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 交付四容器離線實機煙霧腳本 `scripts/deploy/worker-compose-smoke.sh` 正向主流程：啟動前嚴驗 `RUN_ID` 與 `DEP-02`/`DEP-WK-04`（`/dev/fuse`、同層 `scorpiofs`/`libra`、`findmnt` `shared` 且排除 `/var/lib/docker/volumes`，缺失即輸出 `BLOCKED: <dep>`），於 `IN_ACQUIRE`/`DEFER_SIGNAL` 保護下以 Docker daemon 級原子鎖網路 `orion2-${RUN_ID}__smoke_lock` 預占專案名，並原子獨佔取得 `SMOKE_DIR`（`0700`）與 `STORE_DIR` 所有權防止跨 checkout 同 `RUN_ID` 競爭或誤毀既有資源，動態生成 `0600` 憑證、`runtime.env` 與受保護 fd JWT，以 `-p "orion2-${RUN_ID}"` 一次性拉起 `deploy/compose.worker.yaml` 並於實建 `scorpiofs` 容器實測 `scorpio config validate`，實機驗證 `//smoke:ok` `succeeded`、`targets` `success`、SSE 非空完整串流與 `buck2` `rslave` FUSE 掛載可見性，並以分離之 `INT`/`TERM`/`EXIT` `trap`（強制非零信號退出碼與嚴驗三項 `docker` 查詢退出碼後方刪除自建目錄並釋放鎖網路）確保成功或失敗皆零殘留回收（含啟動前失敗清理外部 `STORE_DIR` 與 root 屬主 `mst2-cache` 無網路輔助清除）；實測同步修復 `Dockerfile.worker` 缺 `libra` 編譯／執行依賴與 `compose.worker.yaml` `rustfs-init` 讀取 `0600` 密鑰權限，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 15:57:30 UTC | WK-30 | `bash -n scripts/deploy/worker-compose-smoke.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `RUN_ID=wk30-smoke bash scripts/deploy/worker-compose-smoke.sh` (exit 0, 29.242s: `//smoke:ok` `succeeded`, `//smoke:fail` `status=failed` ＋ SSE 診斷 `4697 chars` `complete=True` 含 `orion2 buck2 smoke intentional failure`, 未知 `commit_sha` `task-8480bc96b5167f981f9115f421d91263`/`att-a3bbb21a6946ab0bb2f69cda05fda865` `status=failed` fail-closed 且專屬 SSE 精確記錄 `HTTP 500` `SNAPSHOT_ERROR` 失敗工作區 `2f62963b-3723-4437-abfe-8a9d9dff7bec`, `GET /v3/workspaces == []`, 全部容器／卷／網路／鎖網路與暫存目錄零殘留回收); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 擴展 `scripts/deploy/worker-compose-smoke.sh` 實機負向路徑斷言（`//smoke:fail` `status=failed` 與 SSE 失敗診斷日誌、未知 `commit_sha` 實機透過該 attempt 專屬 SSE 精確關聯驗證 `scorpiofs create failed (HTTP 500, code=Some("SNAPSHOT_ERROR")): workspace <uuid>:` fail-closed 絕不退回 `latest` 及 `GET /v3/workspaces == []` 驗證 `MountState::Failed` 隨即清除），實測同步發現並單獨修復 `crates/orion-worker/src/coordinator.rs`（`27894fe`）工作區準備失敗未發送診斷輸出致 `orion-logs::finalize_logs` 拒收空日誌之實機問題，並同卡更新 `docs/operations/worker.md` 記錄負向排障指引 |
| 2026-11-23 16:02:00 UTC | WK-24 | `bash -n scripts/deploy/worker-compose-smoke.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `RUN_ID=wk24-smoke bash scripts/deploy/worker-compose-smoke.sh` (exit 0, 37.515s: 含正向＋負向＋連續兩次 CoW 隔離實建驗證 `.wk24-cow-isolation-probe-wk24-smoke` 於 Build 2 不存在＋`post-cow-builds` 三處空態 `/v3/workspaces=[]`/`workspaces-v3` 空/`/var/lib/orion-buck2-state` 無孤兒＋`scorpiofs` 重啟植入未掛載孤兒 `wk24-orphan-wk24-smoke` 後重啟 `orion-worker` `worker_boot_seq=2` 磁碟掃描自動清除並跑通重啟後 `//smoke:ok` `task-ff4d7645afd4dce11b164520af3fc0e2` `status=succeeded`＋`post-restart-build` 三處空態＋全數容器／卷／網路／鎖網路與暫存目錄零殘留); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 擴展 `scripts/deploy/worker-compose-smoke.sh` 實機 CoW 隔離（連續兩次實建零交叉污染）、三處空態核驗（`GET /v3/workspaces == []`、`<store>/workspaces-v3` 為空、`/var/lib/orion-buck2-state` 零孤兒與空 `.inflight_execs`）及 `scorpiofs`＋`orion-worker` 重啟磁碟掃描恢復演練，並同卡更新 `docs/operations/worker.md` 補齊 `scorpiofs` 重啟恢復、可選 `libra` 後端切換與長期運行 store 清理指引 |
| 2026-11-23 16:08:25 UTC | WK-13 | `docker compose -f deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV" config --quiet` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"` (`OK: compose static check passed (deploy/compose.fullstack-debug.yaml, 5 services)`); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 新增全鏈路調試 `deploy/compose.fullstack-debug.yaml` 單一隔離橋接網路（`fullstack-debug-net`，零 `network_mode: host` 與 `docker.sock`）與 `mega2` 5 服務組（`mega2-postgres`、`mega2-redis`、`mega2-rustfs`、`mega2-rustfs-init`、`mega2` 啟用 `MEGA_MST2__ENABLED=true` 並僅綁定 `127.0.0.1:9000`），全部憑證參數化為 `${VAR:?}`，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 16:13:22 UTC | WK-33 | `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"` (`OK: compose static check passed (deploy/compose.fullstack-debug.yaml, 8 services)`); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 補齊 `deploy/compose.fullstack-debug.yaml` `megaui` 三服務組（`megaui-db-init` 一次性建庫＋遷移、`megaui-collab` 僅綁定 `127.0.0.1:7002`＋健康檢查、`megaui` 僅綁定 `127.0.0.1:7001`＋健康檢查），全部新增憑證參數化為 `${VAR:?}`（零 `network_mode: host`／硬編碼密鑰），並同卡更新 `docs/operations/worker.md` 記錄 `7001`/`7002` 與 `INT-14`～`INT-20` 接軌邊界 |
| 2026-11-23 16:23:39 UTC | WK-34 | `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"` (`OK: compose static check passed (deploy/compose.fullstack-debug.yaml, 12 services)`); `GC-13` 分庫分桶隔離結構校驗 (`OK: GC-13 strict DB and S3 isolation verified`); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 補齊 `deploy/compose.fullstack-debug.yaml` `orion-server` 4 服務組（`orion-postgres`、`orion-rustfs`、`orion-rustfs-init` 複用 `bootstrap-storage.sh` 建立專用 `orion2` bucket、`orion-server` 啟用 `ORION_ALLOW_CONTAINER_BRIDGE=1` 與唯讀 `/run/secrets:ro` 僅綁定 `127.0.0.1:8080`），嚴守 `GC-13` 與 `mega2` 資料庫及物件儲存完全分離，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 16:31:58 UTC | WK-31 | `bash scripts/deploy/check-worker-deploy.sh --check-compose deploy/compose.fullstack-debug.yaml --env-file "$TMP_ENV"` (`OK: compose static check passed (deploy/compose.fullstack-debug.yaml, 15 services)`); 全 15 服務＋5 個 `127.0.0.1` 埠＋`rshared`/`rslave`＋共享 `orion-worker-attempts`＋私有 `orion-worker-auth` 結構核驗 (`OK`); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 補齊 `deploy/compose.fullstack-debug.yaml` 執行端 3 服務（`scorpiofs` 對接 `http://mega2:8000`／`/dev/fuse`／`rshared`／`127.0.0.1:2725`、`buck2` `rslave`＋持久卷 `orion-buck2-state`＋共享 `orion-worker-attempts`、`orion-worker` `additional_contexts: { libra: ../../libra }`／`rslave`／共享 `orion-worker-attempts`／私有持久卷 `orion-worker-auth`），全檔 15 服務鎖定僅 5 個 `127.0.0.1` 宿主埠（`7001`/`7002`/`8080`/`9000`/`2725`）、零 `docker.sock`／`network_mode: host` 與全 `${VAR:?}` 憑證，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 16:51:00 UTC | WK-27 | `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); 嚴格 `set -euo pipefail` 實機驗證：`RUN_ID=wk27-updown` 全 15 服務 `up` 就緒＋乾淨新 shell（`env -i`）`down` 零容器／卷／網路／狀態目錄殘留，`RUN_ID=wk27-failup FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` 精確退出碼 `42`＋`PARTIAL_UP_SIMULATED`＋`partial-up.marker`＋5 資料面容器存活後於乾淨新 shell `down` 零殘留，以及缺失 `runtime.env` 之佔位檔 `down` (`OK: fresh-shell and partial-up-failure teardowns verified`); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 交付 `scripts/deploy/fullstack-debug.sh` `up`/`down` 生命週期與可控部分啟動失敗勾子：預檢 `DEP-02`/`DEP-WK-04`/`DEP-WK-05` 缺失即回 `BLOCKED: <dep>`，於 `0700` `.tmp/test-infra/fullstack-debug/${RUN_ID}/` 生成 `0600` `runtime.env` 與 `secrets/` 動態憑證（URI-safe hex）並統一 `-p "orion2-${RUN_ID}"` 啟動全 15 服務並列印全部 5 個 `127.0.0.1` 調試位址；`down` 支援由新 shell 讀取既有 `runtime.env` 或產生臨時非秘密佔位檔完成 `down -v --remove-orphans` 並嚴驗 3 項 `docker` 查詢退出碼與空結果後方清理狀態與共享目錄；實測同步補齊 `deploy/compose.fullstack-debug.yaml` `MEGA_MST2__INSTANCE_UUID`／`PUBLICATION_ENABLED`（`73d8024`），並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 17:08:00 UTC | WK-25 | `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `RUN_ID=wk25-health bash scripts/deploy/fullstack-debug.sh smoke` (exit 0, 53.748s: 6 服務直接 200 探測＋鎖網路碰撞拒通＋302 重導拒絕測試，零殘留); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 新增 `scripts/deploy/fullstack-debug.sh smoke` 原子鎖網路 `orion2-${RUN_ID}__smoke_lock`（`SMOKE_IN_ACQUIRE`/`SMOKE_DEFER_SIGNAL`）、禁代理／禁重導 6 服務健康探針與 `EXIT`/`INT`/`TERM` `trap` 自動同 `RUN_ID` `down` 清理；實測同步發現並單獨修復 `crates/orion-server/src/http.rs`（`46372ed`）於 `ORION_ALLOW_CONTAINER_BRIDGE=1` 下允許 Docker 橋接 NAT RFC1918 私有 IPv4 存取 `/v1/ready`，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 17:36:15 UTC | WK-26 | `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `RUN_ID=wk26-e2e bash scripts/deploy/fullstack-debug.sh smoke` (exit 0, 53.304s `<= 180s`: 6 服務 HTTP 200、推送 `minimal_buck2` 至實機 `mega2` `/project` 擷取 monorepo root `commit_sha=b704cfe8121ba9431254cb1f239cba23199da3c9`、動態簽發短效 JWT 提交 `POST /v1/tasks` `task-a7f3968189487fba3cd8f440dd3b502e`/`att-35161bfe741da7c42e90e1ad8ab2dbfd` 經實機 `scorpiofs`＋`orion-worker`＋`buck2` 達 `status=succeeded`、SSE `chunk_chars=3110` `complete=True`、`GET http://127.0.0.1:2725/v3/workspaces == []`、`trap` 完整回收零殘留); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 擴展 `scripts/deploy/fullstack-debug.sh smoke` 完成實機 `mega2 → scorpiofs (MST/2) → orion-server → orion-worker → buck2` 全鏈路推碼建置驗證（動態 0600 短效 JWT、monorepo root `commit_sha` 對應 MST/2 `namespace_view_id`、真實 `//smoke:ok` 建置、非空完整 SSE 串流、`scorpiofs` 工作區清空與自動 `trap` 回收）；實測同步於獨立 `fix(deploy)` 提交（`72e25ba`、`9ce68db`）移除 `MEGA_MST2__PUBLICATION_ENABLED` 並將 `mega2` 預設物件儲存切換為 `local` 以開放 MST/2 `full_hydration`，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 17:46:40 UTC | WK-35 | `cargo test -p orion-worker --test libra_to_buck2` (4 passed, 0 failed, 0.12s); `bash -n scripts/deploy/fullstack-debug.sh && bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md` (exit 0); `RUN_ID=wk35-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra` (exit 0, 59.688s `<= 180s`: 6 服務 HTTP 200、推送 `minimal_buck2` 至實機 `mega2` `/project` 擷取 `/project` `commit_sha=5789108e5bc5aaf4d0e11dcdeeefa5bfa9060e4a`、真實 `libra` 檢出至共享 `/var/lib/orion-worker/attempts/<id>/src`、常駐 `buck2 2026-10-31` 建置 `//smoke:ok` `task-7d6016c1705eecc8402d4100300142ec`/`att-9581cdf4f09d0507255dbcfffa50f44e` 達 `status=succeeded`、SSE `chunk_chars=3110` `complete=True`、雙端三處路徑 `/var/lib/orion-buck2-state`／共享 `/var/lib/orion-worker/attempts`／私有 `/var/lib/orion-worker/auth` 淨空且 `buck2` 無 `/auth`、`trap` 完整回收零殘留); `bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 新增 `crates/orion-worker/tests/libra_to_buck2.rs`（4 項端對端整合測試覆蓋 `WorkspaceManager`＋`LibraFetcher`→共享 `/attempts/<id>/src`→`RemoteBuck2Executor`→`buck2-agent` 私有認證隔離、Stage 1/Stage 2 無重疊清理、Stage 1 失敗保留共享目錄與檢出失敗零呼叫 `buck2`）並擴展 `scripts/deploy/fullstack-debug.sh smoke --backend libra` 實機跨容器驗證 `mega2 → libra → shared attempts → buck2` 與雙端清理，並同卡更新 `docs/operations/worker.md` |
| 2026-11-23 19:14:07 UTC | WK-37 | `cargo test -p orion-worker --test worker_recovery_dual_backend` (11 passed, 0 failed, 20.79s); `RUN_ID=wk37-scp bash scripts/deploy/worker-compose-smoke.sh --test-worker-recovery` (exit 0, 1m08.574s `<= 180s`: Scenario A 單容器重啟 `orion-worker` 排空＋零孤兒＋`task-72df8c46e980d2e75f32ffec3236f0bd` `succeeded`、Scenario B 實機代理斷流＋`/cancel` 確認＋零孤兒＋`task-9aa5db4270c52071ce28b7740ffe8365` `succeeded`、Scenario C 代理注入當次 CoW 慢目標＋阻斷 `/cancel`＋驗證自然產生 `.inflight_execs`/`buck-out` 後 `SIGKILL`＋雙容器重啟自然進入 `503`/`.agent_degraded.json` 並保留 `scorpiofs` 工作區 `581be0ef-a7f5-4ba2-832f-9ac0a620d808`＋拒接新單 `task-a0ba26000847f520b769db4a9c5e21fe` (`status=pending`)＋三項獨立隔離負向守衛精確斷言 `EWOULDBLOCK`/先清 state 目錄後單獨隔離 `buck-out`＋熱 `clear-degraded --agent-url` 免重啟 `/health` `200`＋`clear-dirty-state`＋`task-bef1f3e435575e1eb21196a35a7fe6b3` `succeeded`＋零殘留); `RUN_ID=wk37-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery` (exit 0, 1m36.293s `<= 180s`: 推 `//smoke:wk37_slow` `9660175161c80d4e353157f96927b74f29251e2a` 至實機 `mega2`，Scenario A/B/C 全綠含嚴格斷言自然產生 `.inflight_execs`/`buck-out`、雙重啟自然進入 `503`/`.agent_degraded.json` 並保留 `/var/lib/orion-worker/attempts/att-4331ea4906d4acfef4c45e88fd28f5b2`＋拒接新單 `task-ae4ecdc67929b897d8a3943f800f8cde`＋三項獨立隔離負向守衛精確斷言 `EWOULDBLOCK`/`buck-out`＋熱 `clear-degraded` 免重啟 `200`＋`clear-dirty-state`＋`task-f02ac7422d8ab8759ade3ee6cf6737e9` `succeeded`＋零殘留); `bash scripts/deploy/check-worker-deploy.sh --check-docs docs/operations/worker.md && bash scripts/deploy/check-worker-deploy.sh --check-status-allowlist ...` (exit 0); `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings` (exit 0) | PASS | 新增 `crates/orion-worker/tests/worker_recovery_dual_backend.rs`（11 項雙後端整合測試：各自獨立實測 `scorpiofs` 與 `libra` 單容器重啟、斷流 `/cancel`、自然產生之 `UnconfirmedStop` 與 `CleanupFailedDegraded` 跨 agent＋Worker 雙重啟持久保留、真實 `SIGSTOP PreLockSpawner`＋`SIGKILL` 原生 `'G'` 屏障前 `state="spawning"` 崩潰雙重啟四要素恢復〔零改寫 JSON〕、全部隔離負向守衛精確錯誤訊息含缺 `pgid`/損壞與缺失標記/活體 `/proc` `process_group(0)`/`EWOULDBLOCK`/殘留 `buck-out`、熱 `POST /v1/recover/clear-degraded` 免重啟恢復與雙向 `409 STALE_RECONCILE_EPOCH`/`STALE_WORKER_SESSION` 世代柵欄交錯），並於 `scripts/deploy/worker-compose-smoke.sh` 與 `scripts/deploy/fullstack-debug.sh` 實作雙拓撲 `--test-worker-recovery`（內建 Perl HTTP/NDJSON 斷流代理，零外部映像、零人工合成降級標記、隔離 `buck-out` 精確錯誤斷言），同卡更新 `docs/operations/worker.md`；實機測試同步揭露並獨立修復 `orion2` `buck2_agent.rs` 逃逸子進程與正常退出 `buck2 debug persist-event-logs` 回收（`52f5607`、`a2f1669`）及 `../scorpiofs` `src/workspace/service.rs` `destroy()` 等待中止中 hydration 鎖競態（`326e48b`） |
| 2026-11-23 19:55:02 UTC | WK-14 | 收口全量 7 階段驗證：`cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --workspace --tests` (exit 0，含修復並行整合測試 `waitpid(-1)` 誤搶子進程與定向 `waitpid(-pgid)` 回收之 `a84fd00`/`c84ed0b`)；`RUN_ID=wk14-ci bash scripts/ci/run-integration.sh </dev/null`＋`collect-evidence.sh`＋`check-evidence.sh`（全目標通過、`isolation-test passed`、`evidence ok`，已清理暫態 `artifacts/pt01/wk14-ci`）；`RUN_ID=wk14-smoke bash scripts/deploy/worker-compose-smoke.sh --test-worker-recovery` (exit 0, 1m42.470s, 零殘留)；`RUN_ID=wk14-failup FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` (exit `42`, `PARTIAL_UP_SIMULATED`, `partial-up.marker`) ＋乾淨新 shell `env -i ... down` (exit 0, 零殘留)；`RUN_ID=wk14-fs bash scripts/deploy/fullstack-debug.sh smoke` (exit 0, 0m54.094s, 零殘留)；`RUN_ID=wk14-libra bash scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery` (exit 0, 1m41.564s, 零殘留)；`bash scripts/deploy/check-worker-deploy.sh`＋`--self-test` (61 cases + zero-temp-leak)＋`--check-docs docs/operations/worker.md docs/plan/plan-20261120-worker-runner.md docs/plan/plan-long.md docs/plan/plan-status.md`＋`--check-status-allowlist ...` (exit 0)；零新建證據目錄 (`OK: no worker plan evidence dir`) 與 `.gitignore == .libraignore` (`OK: ignore parity`) | PASS | 完成 `docs/operations/worker.md` 總整併（補齊 Scope & Security Boundary 交叉連結並統一 `clear-dirty-state --cache-root` 命令）、清理 `docs/plan/plan-long.md` L5 與 L25–L32 既有私有絕對路徑並誠實更新 `PT-05`（註明生產宿主安全加固留待 `DEFER-WK-02`/`06`/`08` 與 `PT-08`，不誤標 `PT-06`～`PT-10`），及最終對帳 `docs/plan/plan-status.md` 與本計劃「兼容與文檔收口」／「完成判據」；全部 38 卡皆為單卡獨立 Libra 簽名提交（`Rollback mode: revert` 可直接逐卡還原） |

## 完成判據

- [x] 所有任務卡（`WK-01`～`WK-38`）滿足 `G-*`（`AC <= 7/8`、非 ER-04 `VER <= 4/8`），粒度審計表已填。
- [x] 全部非 `DEFER-*` 任務為 `Lifecycle=done` 且 `Acceptance=complete`（`WK-14` 依「執行檢查必備需求」之終止鏈末端 D 組補記協議完成收口）。
- [x] 每張卡的 `Verification` 已運行並於同卡變更同步寫入「實施證據匯總」與 `plan-status.md`。
- [x] 收口全量已跑：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`、`scripts/ci/run-integration.sh`、`scripts/deploy/worker-compose-smoke.sh`（含 `--test-worker-recovery`）、`WK-27` 同 `RUN_ID` 新 shell 及部分啟動失敗後 `down` 驗證、`scripts/deploy/fullstack-debug.sh smoke` 與 `scripts/deploy/fullstack-debug.sh smoke --backend libra`（含 `--test-worker-recovery`）。
- [x] 全量或整合暴露的失敗已修復，或已用基线復現登記為既有失敗。
- [x] `docs/operations/server.md`、`docs/operations/worker.md`、`docs/operations/ci.md`、`plan-long.md`（含清除既有私有路徑）與 `plan-status.md` 已同步。
- [x] 每張卡的 `Rollback mode` 已驗證，或寫明為何不能在本環境驗證。
- [x] review 最終為 `PASS`，P0/P1 已關閉。
- [x] 本計劃未新建證據目錄或證據檔案。
- [x] `.gitignore` 與 `.libraignore` 規則保持一致，工作樹無測試殘留與憑證洩露。

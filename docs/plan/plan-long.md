# orion2 長期遷移計劃（Mega Orion Server / Scheduler → orion2）

## 文檔職責

本文是 Orion 後端的長期路線圖，描述如何把舊版 Mega 倉庫（`mega`）的 `orion-server` 和 `orion-scheduler` 能力重建到 `orion2`，並由 `megaui` 承接管理界面。本文定義能力、順序、邊界和完成判據；具體改動應拆到日期計劃。

本計劃不包含 Mega 歷史資料、舊 Worker 相容性或 Mega UI 遷移。完成後只支持新 runner 協議、新資料庫和新 API。

## 固定架構決策

1. `orion-server` 是建置控制面：task/build lifecycle、worker WebSocket、queue、retry、target status、API 和 log query。
2. `orion-scheduler` 是宿主機 daemon：KVM/QEMU、image verify、VM provisioning、runner bootstrap、SSE、terminal、shutdown 和 cleanup。
3. `megaui` BFF 是使用者入口，負責登入、RBAC、audit、短效 service JWT、SSE/terminal proxy。
4. `orion2` 擁有 image catalog、object metadata 和 presigned URL；瀏覽器不能提交任意 image URL/path。
5. scheduler 只接受私網流量和有效短效 service JWT；mTLS 可作為更高安全部署模式。
6. 使用獨立 PostgreSQL；不遷移、不回填、不雙寫、不雙讀。
7. build logs 僅使用 object storage（含 S3-compatible 與 GCS `GcsStore`，見 `REL-GCS-01`），採 chunk + immutable manifest；即時 SSE 與 cursor resume 都由 object storage 語義支撐。

## 來源基線

開工每次更新以下參照，記錄 revision、核對日期和實際差異：

| 來源 | 主要能力 | 參照路徑 |
|---|---|---|
| Mega orion-server | API、queue、WS、repository、log、DB model | `mega/orion-server/`（歷史參考倉庫） |
| Mega orion-scheduler | qlean、VM deploy、cleanup、systemd | `mega/orion-scheduler/`（歷史參考倉庫） |
| Mega api-model | task/WS DTO | `mega/api-model/src/buck2/`（歷史參考倉庫） |
| Mega clients | scheduler HTTP/WS client | `mega/clients/`（歷史參考倉庫） |
| Mega migration | 可參考資料模型，不直接執行 | `mega/jupiter-migrate/`（歷史參考倉庫） |
| Mega Mono | image catalog/presign 的行為參照 | `mega/mono/src/api/router/orion_image_router.rs`（歷史參考倉庫） |
| Mega Mono runner proxy | BFF 行為參照 | `mega/mono/src/api/router/orion_runner_router.rs`（歷史參考倉庫） |
| MegaUI | BFF、前端、E2E 工程規範 | 同層倉庫 `../megaui/` |
| Mega2 | HMAC V2 CL Webhook、CI 回調 `PUT /checks/ci` 與 Cedar `ci-authz` | 同層倉庫 `../mega2/` |
| ScorpioFS | 容器/Worker Snapshot 工作區掛載契約（`scorpiofs` 後端） | 同層倉庫 `../scorpiofs/` |
| Libra | Worker Git/Libra Repo Fetch 契約（`libra` 後端） | 同層倉庫 `../libra/` |

## 長期能力總覽

| ID | 能力 | 優先級 | 狀態 | 前置 | 日期計劃承接 |
|---|---|---:|---|---|---|
| PT-01 | workspace、契約、CI 與測試拓撲 | P0 | 已實現 | 無 | [plan-20260912.md](plan-20260912.md) |
| PT-02 | 新 PostgreSQL schema 與 repository | P0 | 已實現 | PT-01 | [plan-20260913.md](plan-20260913.md) |
| PT-03 | object-storage-only build logs | P0 | 已實現 | PT-01/PT-02 | [plan-20260914.md](plan-20260914.md) |
| PT-04 | orion-server task/build/worker 控制面 | P0 | 已實現 | PT-02/PT-03 | [plan-20261027-basic-control-plane.md](plan-20261027-basic-control-plane.md) |
| PT-05 | 新 runner agent 與 WS 協議 | P0 | 已實現（容器化測試執行路徑；生產宿主加固留 `DEFER-WK-02`/`06`/`08` 與 `PT-08`） | PT-01/PT-04 | [plan-20261120-worker-runner.md](plan-20261120-worker-runner.md) |
| PT-06 | image catalog、digest、presign control API | P0 | 候選 | PT-02 | 待建 |
| PT-07 | orion-scheduler fake VM 與安全邊界 | P0 | 候選 | PT-06 | 待建 |
| PT-08 | KVM/QEMU 真實部署與 systemd 發布 | P1 | 候選 | PT-05/PT-07 | 待建 |
| PT-09 | MegaUI BFF、RBAC、SSE、terminal | P0 | 部分實現（CL Checks/Builds BFF 與 UI 子集已實現；獨立全域 Builds 總覽、Image/Runner 管理與 Terminal 仍為候選） | PT-04/PT-05/PT-06/PT-08 | [plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md)（CL Checks/Builds 子集）；其餘待建 |
| PT-10 | 全鏈路驗收、切換和運維收口 | P0 | 部分實現（本機三倉真實 Buck2 CL 聯調子集已實現；Staging KVM 全鏈路、正式切換與舊 Orion 停用仍為候選） | PT-08/PT-09 | [plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md)（本機三倉 CL 聯調子集）；其餘待建 |

## 規劃原則

- **P-01 新協議優先:** 不保留舊 Worker 或舊 API 相容層；新 runner 與 server 同步發布。
- **P-02 新資料優先:** schema 由 `orion2` 重新設計；不複製 Mega 表名作為相容負擔。
- **P-03 object storage 真相:** build log 不落本地持久檔；local filesystem 只能作暫存或測試 double。
- **P-04 控制面隔離:** UI 只接 BFF；scheduler 不對瀏覽器開放；服務 token 不下發前端。
- **P-05 fail-closed:** JWT issuer/audience/expiry/scope、image digest、URL、VM selector 和 object key 任一失敗即拒絕。
- **P-06 先契約後實作:** OpenAPI、WS golden fixture、SSE event/cursor、錯誤 envelope 先凍結。
- **P-07 測試與能力同行:** 每個能力同卡交付 unit、integration、contract 或 KVM smoke 證據。
- **P-08 可觀測性:** task/build/VM/request 必須有 correlation ID、結構化狀態、audit 與 sanitized error。
- **P-09 身份與租戶:** 初期為單一 Orion environment；runner session、build attempt 和 VM 都綁定 environment ID。日後支援多租戶前，必須先增加 tenant owner、JWT scope 與 selector policy，不得以 `server_ws.host` 代替授權邊界。
- **P-10 artifact ownership:** runner binary、runner-config、VM image build/publish/registration 和 scheduler clean-host install 都有版本與 artifact owner；生產部署不可依賴 Mega checkout 或開發者路徑。

## PT-01：workspace、契約與測試基礎

### 目標

建立獨立 Rust workspace、`orion-contracts`、CI、PostgreSQL/RustFS 測試拓撲、fake worker、fake VM adapter 和測試資料生成器。凍結新 HTTP、WS、SSE、JWT、錯誤與 object key 契約。PT-01 black-box 只驗證 subprocess/I/O mechanics；真實 server gates 由 PT-04/PT-05/PT-07/PT-08/PT-09/PT-10 承接。

### 非目標

不在本階段移植 server、scheduler 或 MegaUI 頁面；不引入歷史資料 import。

### 完成判據

- `cargo fmt`、clippy、workspace test/build CI 可執行。
- OpenAPI、WS golden fixtures、SSE cursor fixtures 和 JWT claims fixtures 已落盤。
- 測試服務可重複建立 Orion 專用空 DB/private bucket；RustFS 使用精確 tag/digest，host port 由 Compose discovery 提供。
- black-box harness 有非零 case、有限 timeout、失敗清理和 secret redaction 證據；不以 fixture binary 證明 production server。

### 依賴

無；PT-02 至 PT-10 依賴本階段。

### 實現記錄

2026-09-12 已實現。日期計劃：[plan-20260912.md](plan-20260912.md)。遠端 CI：https://github.com/gitmono-dev/orion2/actions/runs/34702859688 。完成證據：`docs/plan/evidence/pt01/`（PT01-01 至 PT01-05）。PT-02–PT-10 仍為候選。

## PT-02：全新資料庫與資料層

### 目標

建立新 PostgreSQL schema：tasks、build attempts、dispatch leases、events、targets、target statuses、worker sessions、vm images、audit events。所有 migration 由 `orion2` 擁有並在空庫執行；後續版本仍須測試同一新 DB 的 forward upgrade。

### 完成判據

- 空 DB migration、rollback/forward policy、索引與 FK 測試通過。
- task/build/worker/image/audit repository 有 transaction、幂等和併發測試。
- 明確證明不讀 Mega DB、不使用歷史資料。
- task submission、dispatch intent、attempt lease、retry 和 completion 的崩潰窗口有 transaction/invariant；重啟後 accepted work 不會無聲消失，stale worker result 被拒絕。

### 風險

schema 變更不可透過歷史資料回填恢復，採 `forward-only` migration 和新版本前滾。

### 實現記錄

2026-09-13 已實現。日期計劃：[plan-20260913.md](plan-20260913.md)。遠端 CI：https://github.com/gitmono-dev/orion2/actions/runs/34741410087 （`headSha=0d5818ccdc7f2d7f762489756cf4928b497374b2`，`conclusion=success`）。完成證據：`docs/plan/evidence/pt02/`（PT02-01 至 PT02-09）。PT-03–PT-10 仍為候選。

## PT-03：Object-storage-only logs

### 目標

實作 chunk writer、manifest、sequence cursor、即時 broadcast、歷史讀取、retention 和 object-store retry。資料庫只保存 log metadata，不保存 log content；明確區分 build logs（server durable API）與 VM operational logs（scheduler diagnostic stream）。

### 完成判據

- fake worker 輸出可持續寫入 RustFS/S3-compatible storage。
- SSE 可即時收到 chunk；斷線後用 cursor 補讀且不重複、不遺漏。
- timeout、5xx、部分 chunk 和 manifest failure 有明確狀態與 bounded retry。
- sequence assignment、idempotent PUT、committed chunk acknowledgement、broadcast ordering、final manifest 與 build completion ordering 已凍結；storage outage 有 backpressure/上限和可觀測 failure。
- `RetryingStore`（`orion-logs`）必須識別 object storage HTTP `429` 限流並遵循有界 `Retry-After`（含秒數與 HTTP 日期並設上限截斷）退避，不得僅以固定短睡眠耗盡重試預算（`dolthub/dolt@7d8b1ec5f0`，E4）。

### 實現記錄

2026-09-14 已實現。日期計劃：[plan-20260914.md](plan-20260914.md)。遠端 CI：https://github.com/gitmono-dev/orion2/actions/runs/34753339490 （`headSha=5fc5f6e8990d929dc0d84ca96f5b44b600363f36`，`conclusion=success`）。完成證據：`docs/plan/evidence/pt03/`（PT03-01 至 PT03-09）。PT-04–PT-10 仍為候選。

## PT-04：orion-server 控制面

### 目標

重建 task submit、queue、worker registration、heartbeat、dispatch、phase、completion、retry、target status、build query 和 log query。HTTP 認證採 service JWT，MegaUI BFF 是主要 caller。

### 完成判據

- 新 runner 可 register、接收 task、回傳 output/status/completion。
- worker timeout、queue full、retry、server restart 和 orphan build 有測試。
- API/OpenAPI、錯誤 envelope、audit request ID 完整。
- WS registration 需要 runner credential；每個訊息綁定 authenticated session、worker ID 和 build-attempt lease。未授權 register、duplicate identity、foreign build ID、stale completion 均拒絕。

### 非目標

不支援舊 Worker、舊 `/v2` 兼容路徑或 Mega 歷史任務。

### 日期計劃

2026-10-30 已實現。現行日期計劃是 [`plan-20261027-basic-control-plane.md`](plan-20261027-basic-control-plane.md)，六十二張任務卡均已完成。遠端 CI：https://github.com/gitmono-dev/orion2/actions/runs/41011364559 （`headSha=0b8680fd834d18d5073b6df26ebe509387e3cd4d`，`conclusion=success`）。`plan-20260915.md` 已關閉，不得再派工。

後續計劃 [`plan-20261030-production-rollout.md`](plan-20261030-production-rollout.md) 的 108 張任務卡已在本地測試環境完成，狀態為已關閉、本地測試環境已實現；未執行 production 上線，也不代表 PT-05 至 PT-10 已完成。

## PT-05：新 runner agent

### 目標

移植並重整 runner 的 WS client、Buck2 執行、repo/disk 管理、配置和 systemd 啟動流程，只實作新 `orion-contracts` 協議。runner credential 的 bootstrap、rotation、expiry 和 revoke 由 PT-01/PT-08 定義，server 由 PT-04 驗證。

### 完成判據

- fake Buck2 下完成 register → task → output → completion。
- 真實最小 Buck2 build 在 staging runner 通過。
- WS reconnect、取消、磁碟不足和 runner shutdown 有故障測試。
- assignment lease 與 worker credential 在 reconnect/reassignment 後仍 fail-closed。

### 實現記錄

2026-11-23 已實現容器化測試執行路徑。日期計劃：[plan-20261120-worker-runner.md](plan-20261120-worker-runner.md)（38 張卡 `WK-01`～`WK-38` 全部 `done / complete`，運行證據直接記錄於該計劃「實施證據匯總」）。已交付 `crates/orion-worker`、`buck2-agent`、`scorpiofs` 與可選 `libra` 雙後端、四容器離線 Compose Smoke、全鏈路本地調試 Compose（含 `mega2`/`megaui` 健康與雙後端實機建置）及雙後端重啟／斷流／`409` 雙向世代柵欄恢復驗證。本計劃定位為容器化測試部署，生產級宿主機安全加固（cgroup v2、定容 `tmpfs`/配額、防逃逸隔離與 KVM VM／systemd 發布）留待 `DEFER-WK-02`/`06`/`08` 與 `PT-08` 承接；`PT-06`～`PT-10` 仍為候選。

## PT-06：image catalog 與 presign control API

### 目標

由 `orion2` 管理 image metadata、digest、object keys、上傳/下載 presign、啟用狀態和 audit。image URL/path 不由瀏覽器直接傳給 scheduler。

### 完成判據

- upload object、metadata register、list/latest、presign GET/PUT、digest mismatch rejection 通過。
- object key 只能由 catalog service 產生，防止 traversal 和任意 bucket 讀取。
- BFF 可用 admin scope 取得 catalog，非 admin 受拒。
- PT-06 擁有 image build/publish/register 流程；clean host 可只靠 immutable image/runner artifacts 完成部署。
- presigned 下載端點僅允許 GET（拒絕 HEAD/fallback）、強制單次傳輸上限並拒絕在已認證控制面中廣告明文或無認證下遊端點；簽發/兌換審計日誌只記錄 `token_hash` 與路徑而不落明文 token 或 query string（`EpicGames/lore@128e8be`、`@a7e0f6ddf2`、`@f0ddb65b`，E3）。

## PT-07：scheduler 控制面與安全邊界

### 目標

移植 VM admission、environment uniqueness、idempotent start、replace、max_vms、VM status、operational log stream、terminal、shutdown 和 orphan qemu cleanup。抽出 fake VM adapter；`server_ws.host` 只能是 routing key，不是授權邊界。

### 完成判據

- 僅私網和有效短效 service JWT 可訪問敏感路由。
- image URL 必須由受信任的 `orion2` presign 給出，並驗證 digest。
- terminal 不可繞過 BFF，VM selectors 不可跨 tenant/domain。
- runner/scorpio URL 由受信任 server-side environment config 解析，使用 structured file rendering，不用 shell interpolation；拒絕 quote、newline、substitution 和不允許 destination。
- cleanup 需以 cgroup/process start identity/owner association 驗證 PID，測試 PID reuse、unrelated process、interrupted create 和 shutdown deadline。
- fake adapter 全測試通過；mTLS 配置可選並有 handshake smoke。

## PT-08：KVM/QEMU 與 systemd 發布

### 目標

提供 Linux x86_64 binary、systemd unit、安裝/升級/回滾腳本、qlean state、`/dev/kvm`、`qlbr0`、`CAP_NET_ADMIN` 運維文件；scheduler 不依賴 Mega checkout，從已發布 runner/image artifact 安裝。

### 完成判據

- staging host 可下載 release、驗 checksum、啟 scheduler、建立 VM、注入 runner、啟 systemd runner。
- SIGTERM 會有界地清理 tracked VM 和 stale qemu；package update 不會無意重啟。
- VM failure、image download failure、bridge/KVM 缺失都有可操作錯誤。
- clean host 可從發布 bundle 驗 checksum、取得 runner/image、完成部署；artifact owner、版本和相容性檢查有證據。

## PT-09：MegaUI BFF 與管理界面

### 目標

在 `megaui` 實作 server-side Orion adapter/BFF：管理 image、runner、task、build status、logs、retry、terminal。Browser 只持有 MegaUI session，不接觸 service JWT、scheduler token、object credential 或 presigned URL 以外的敏感資訊。

### 完成判據

- admin/non-admin RBAC、audit、JWT 簽發與 expiry 測試通過。
- SSE 和 terminal proxy 可處理 upstream disconnect、backpressure、close reason。
- browser Origin、session expiry、logout/role revoke 在已開啟 SSE/terminal 上也必須終止或重新授權；terminal close 必須清理 guest shell。
- Playwright E2E 覆蓋 image → runner → build → log → retry → shutdown。

### 實現記錄

2026-11-25 已實現 **CL Checks/Builds BFF 與 UI 子集**。日期計劃：[plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md)（`CLB-19`～`CLB-34` 均達 `done / complete`，並已推送至 `../megaui` `main`）。已交付純伺服端 `@megaui/engine/services/orion2` 60s HS256 JWT 客戶端、無 `Host` 信任之全站規範來源 CSRF 守衛、即時無寫回 `mega2` CL 投影、強制 Cedar 資源授權 BFF（CL Checks、Trigger、Orion Tasks/Targets/Workers/Retry/Cancel）、背壓解耦權威 PG Session＋Cedar 複查 SSE 日誌代理（`<= 18s` 撤權收口），以及 CL 列表／詳情／Checks／Merge Box 前端 UI。獨立全域 Builds 總覽頁（`DEFER-CLB-03`）、Image/Runner 管理介面、互動 Terminal 與 scheduler/VM Playwright E2E 仍保留為 `候選` 狀態，留待後續子計劃承接。

## PT-10：全鏈路驗收與運維收口

### 目標

建立 staging KVM smoke、容量/故障矩陣、監控告警、runbook，並將 MegaUI 切到 `orion2`。不執行歷史資料切換或雙寫。

### 完成判據

- 空 DB + object storage + server + scheduler + runner + MegaUI BFF 全鏈路成功。
- 至少完成一個成功 build、一個 retry、一個 log reconnect、一個 VM replace/shutdown。
- JWT fail、digest mismatch、DB/object storage outage、worker timeout、scheduler restart 均有證據。
- Mega 舊 Orion workflow、deployment、control URL 已停用並有證據；active `orion2` deployment configuration 保留，所有 callers 只走新 BFF/control path。

rollback 證據必須針對已建立的新 DB/object namespace，不能以「首次空庫」代替 upgrade/recovery 驗證。

### 實現記錄

2026-11-25 已實現 **本機三倉真實 Buck2 CL 聯調與運維文檔子集**。日期計劃：[plan-20261124-cl-build-pipeline.md](plan-20261124-cl-build-pipeline.md)（全部 37 張卡 `CLB-01`～`CLB-37` 達成 `done / complete`，運行證據直接記錄於該計劃「實施證據匯總」）。已交付隔離 15 容器全鏈路 E2E 腳本 `scripts/deploy/cl-e2e-smoke.sh`（實測 `libra push` → `mega2` Review＋Cedar `enforce` CL → 規範 V2 Webhook → `orion-server` → `orion-worker` (`libra`) → 真實 `buck2 build //:` → RustFS/SSE → `mega2` CI 回呼與 B3 合併閘門 → `megaui` BFF/UI 合併落地 `main` 並零殘留回收）與運維手冊 [cl-pipeline.md](../operations/cl-pipeline.md)。KVM/QEMU staging 全鏈路（`PT-06`～`PT-08`）、正式環境切換、歷史 Mega 舊 Orion workflow 停用及 `DEFER-CLB-01`/`02`/`03` 仍保留為獨立 `候選`／延後項。

## 測試與發布門

2026-10-27 起，新建日期計劃依 `docs/plan/plan-template.md` `v2.14-orion` 的 ER-01 至 ER-14。v1 已完成計劃仍按成稿時的 ER-01 至 ER-07 理解。完整門包括：

- Rust：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。
- Server integration：PostgreSQL + RustFS/S3-compatible storage + fake worker。
- Scheduler integration：fake VM adapter；KVM smoke 僅在專用 Linux host 執行。
- MegaUI：`pnpm turbo run typecheck build lint`、Vitest，以及受影響的 Playwright E2E。
- 發布：server 用 immutable container digest；scheduler 用 checksum 驗證的 Linux bundle；runner/image 使用 digest 固定版本。

## 風險與延後項

- `DEFER-ORION-01`：多 scheduler HA、跨 host VM 調度；初期維持單 host/單 scheduler。
- `DEFER-ORION-02`：build log 多區域複製和跨 region disaster recovery。
- `DEFER-ORION-03`：歷史 Mega 資料查詢或 import；本期明確不做。
- `DEFER-ORION-04`：舊 Worker/舊 API 相容；本期明確不做。
- `DEFER-ORION-05`：mTLS 強制化；初期先完成短效 JWT + scheduler 私網，mTLS 作部署 profile。

## 長期完成定義

當 PT-01 至 PT-10 均有日期計劃承接、所有適用測試門通過、staging KVM 全鏈路證據完成、MegaUI 已只經 BFF 管理 Orion，並且新 DB/object storage 為唯一 runtime 資料來源時，`orion2` Orion 遷移可標記完成。

本文件不因計劃建立而標記任何 PT 已實現；狀態必須隨實際程式碼、測試和發布證據更新。

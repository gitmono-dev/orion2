# orion2 計劃模板

本模板供 `orion2/docs/plan/` 下的日期計劃使用。它參照 `monoengine/docs/plan/plan-template.md` 的治理方式，但將驗收命令、服務邊界和發布模型改為適用於獨立 Rust workspace 的 Orion Server / Orion Scheduler 專案。

**模板版本:** v1（2026-09-12）

2026-09-12 補訂：使用者確認 Libra 為本倉庫版本管理工具；新增 GC-09 雙忽略檔同步與驗收規則，適用目前 PT-01 計劃。

### 倉庫版本管理與忽略規則

本倉庫由 **Libra** 管理，以 Libra 的工作樹、追蹤清單、提交和遠端狀態為準；不得因存在 `.git` 而改用 Git 管理本倉庫。本文與存量計劃中的 Git 操作範例須在執行前依本機 Libra CLI 的 help 核對並替換為實際支援的流程，不得再次初始化 Git 或臆造 Libra 子命令。

凡是不需要加入版本管理的檔案與目錄，必須**同批更新 `.gitignore` 和 `.libraignore`**。兩份檔案的有效規則、順序及 `!` 例外必須一致；可以保留各自註解和空行。新增、修改、移除忽略項以及回滾時均須同步，不能只更新其中一份。

涉及忽略規則的任務，Implementation write set 必須同時列出兩份檔案。執行者應保留既有規則並調查差異，以確認的完整規則集合對齊，不能盲目用一份覆蓋另一份。這是計劃執行的既有授權範圍，不需為例行同步再次請求許可。

驗收須比較兩檔的有序有效規則，並以 Libra 的實際忽略/追蹤結果確認：產物、暫存資料與本地憑據不會進入待提交清單；原始碼、lockfile、配置範例和應保存的脫敏證據仍可追蹤。已追蹤的檔案不會因新增 ignore 自動退出版本管理，須另行核對並使用 Libra 支援的取消追蹤方式保留本地資料。

## 使用規則

- 日期計劃命名為 `plan-YYYYMMDD.md`；長期路線只寫入 `plan-long.md`。
- 每張任務卡只能有一個可獨立驗收和恢復的行為軸，必須寫明依賴、寫集、驗收和回滾模式。
- Mega `/run/media/genedna/data/mega` 是移植參照；開工時須記錄實際 revision、檔案路徑與核對日期。不可把浮動 `main` 當規範。
- 計劃以目前 checkout 的程式碼、測試和配置為事實；計劃文件本身不能宣稱功能已完成。
- 公開 API、WebSocket、SSE、JWT、資料庫 schema、object key、配置和部署行為變更，必須同時更新契約、文件和測試。
- 新服務採全新 PostgreSQL，不遷移 Mega 歷史資料，不做雙讀、雙寫或舊資料回填。
- build log 只使用 object storage；不可新增本地檔案作為持久化真相源。
- 生產程式不得新增未說明的 `unwrap()`、`expect()` 或 `panic!()`。
- 所有 secret、JWT、presigned URL、VM IP 和使用者資料在驗收證據中必須脫敏。

## 計劃標題

`# <主題>計劃（<YYYY-MM-DD>）`

## 文檔職責

- **問題:** `<要解決的問題>`
- **交付:** `<可驗收結果>`
- **範圍:** `<服務、API、資料、部署和測試>`
- **非目標:** `<不處理的能力>`
- **成功定義:** `<使用者、機器接口和證據>`

## 事實基線

| 類別 | 當前事實 | 證據 |
|---|---|---|
| workspace | `<Cargo workspace 狀態>` | `<Cargo.toml:line>` |
| server 入口 | `<orion-server 入口/路由>` | `<file:line>` |
| scheduler 入口 | `<orion-scheduler 入口/路由>` | `<file:line>` |
| 協議 | `<HTTP/WS/SSE 契約>` | `<file:line>` |
| 資料 | `<新 DB schema 或缺口>` | `<file:line>` |
| object storage | `<bucket/prefix/adapter>` | `<file:line>` |
| 配置 | `<env/config schema>` | `<file:line>` |
| 測試 | `<現有 test target>` | `<file:line>` |
| 外部參照 | `mega@<revision>` | `<path>, <date>` |

## 設計決策

每項採用以下格式：

### ADR-<PREFIX>-NN: <標題>

- **Status:** Accepted / Proposed
- **Context:** `<背景>`
- **Decision:** `<決定>`
- **Alternatives:** `<放棄的方案和原因>`
- **Consequences:** `<約束、風險和後續工作>`

本遷移計劃的固定決策：新 DB、無歷史資料遷移、`orion2` 擁有 image catalog/presign、object-storage-only logs、MegaUI BFF、短效 service JWT、scheduler 私網；mTLS 是加固選項。

## 全局工程約束

- **GC-01 現況核對:** 每卡開工先重新讀取相關 source、測試、配置和本計劃錨點。
- **GC-02 單一事實源:** DTO/OpenAPI、JWT validator、image metadata、object key 和狀態機各只有一份實作。
- **GC-03 安全預設:** 認證、授權、digest、URL scheme、路徑和 schema 驗證失敗時 fail-closed。
- **GC-04 原子性:** DB 狀態、object manifest、VM lifecycle 和 audit event 必須定義幂等鍵與崩潰窗口。
- **GC-05 資源生命週期:** DB、object store、WebSocket、SSE、QEMU、臨時檔和背景 task 必須可關閉、恢復或清理。
- **GC-06 容量:** API 不得引入無界記憶體、N+1 查詢或整檔讀取；log 以 chunk/cursor 讀取。
- **GC-07 文件同步:** 公開行為變更同步 `docs/api/`、`docs/operations/` 和 OpenAPI snapshot/證據。
- **GC-08 證據衛生:** 不保存明文 token、presigned URL、secret 或未脫敏 payload。
- **GC-09 雙忽略檔同步:** 遵守「倉庫版本管理與忽略規則」；任何一份有效規則有差異，或排除/保留案例驗證失敗，相關任務不得完成。

## 執行檢查

- **ER-01 基線:** `git status --short --branch`、工具鏈版本、Cargo workspace 和 Mega revision 已記錄。
- **ER-01 修訂:** 上行 Git 範例由 Libra 狀態/分支/追蹤清單核對替代；同時檢查兩份 ignore 的有效規則與既有差異。只讀外部 Git 倉庫仍使用其自身工具。
- **ER-02 粒度:** 每卡只有一個行為軸；Implementation write set 不與並行卡重疊。
- **ER-03 focused tests:** 每卡執行其表面指定的 unit/integration/contract/smoke 用例。
- **ER-04 Rust gates:** `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --workspace --tests`。
- **ER-05 集成 gates:** 需要時啟動 PostgreSQL、RustFS/S3-compatible storage；不得以 skip 代替證據。
- **ER-06 review:** review 的 P0/P1 必須關閉，修復後重跑受影響 gates。
- **ER-07 提交推送:** 只 stage 本計劃相關路徑；提交後檢查 status、log、diff，推送後核對遠端 ref。

狀態規則：`Lifecycle=done` 只有在 focused gate、全局 gate、review、發布收口和適用的遠端 gate 全部完成時才可使用；`Acceptance=locally-accepted` 表示本地驗收完成但尚未取得發布證據，`complete` 表示全部適用門完成。skip、零測試或未啟動依賴服務不算通過。

## 實施順序與依賴

依賴格式：`A -> B` 表示 A 必須先於 B。

| ID | 類型 | 對象 | Owner | 可用判據 | 失敗策略 |
|---|---|---|---|---|---|
| DEP-01 | 外部 | Mega pinned source | `<owner>` | revision/path/date 已記錄 | 暫停相關移植卡 |
| DEP-02 | 外部 | megaui BFF/API consumer | `<owner>` | 契約 review 通過 | 先保留 mock contract，不進 staging |
| DEP-03 | 基礎設施 | PostgreSQL + object storage | `<owner>` | health/readiness 通過 | 阻塞整合測試，禁止降級 |

## 任務卡格式

### <TASK-ID>: <標題>

- **Task type:** implementation / migration / docs / test / release
- **Lifecycle:** pending / in-progress / blocked / done
- **Acceptance:** 空 / locally-accepted / complete
- **Dependencies:** `none` / `TASK-ID` / `DEP-ID`；必須與實施順序無環且一致
- **Description:** `<單一行為軸>`
- **Implementation write set:** `<具體目錄或檔案>`
- **Release boundary:** independent / family child / release point / no-release
- **Release write set:** `<version、lockfile、artifact workflow 或 N/A>`
- **Release owner:** `<唯一發布者或 N/A>`
- **Verification:** `<可直接執行的命令和手工判據>`
- **Acceptance criteria:** `<可觀測判據>`
- **Rollback mode:** revert / forward-only / compensating / immutable-release；另寫 recovery commands、資料不變量、保留的 DB/object namespace、相容 binary/config 版本與驗證命令
- **Out of scope:** `<明確排除>`

## 測試矩陣

| 表面 | focused 驗證 | 需服務 | 主要故障 |
|---|---|---|---|
| contracts/API | unit + OpenAPI snapshot | 否 | malformed input、錯誤 envelope |
| server/DB | repository/service integration | PostgreSQL | transaction、restart、retry |
| logs | object-store integration | RustFS/S3 | timeout、chunk gap、cursor resume |
| scheduler | fake VM adapter | 否 | idempotency、max_vms、cleanup |
| KVM | host smoke | KVM/bridge/image | VM boot、runner、SIGTERM |
| MegaUI BFF | API/E2E | BFF + services | RBAC、JWT、SSE、terminal |

每一列必須在任務卡中登記 owner、精確命令/target、服務 readiness、預期輸出與 evidence path；適用列不能留空，基礎設施不可用時為 blocked。

## 發布協調

- 每張 implementation/release 卡必須有 `Release boundary`、`Release write set` 和唯一發布者。
- 實作可按不相交 `Implementation write set` 並行；server、runner、scheduler、契約和 workspace lock 的發布必須串行。
- `REL-*` 用於需要同一 artifact/version 的家族卡；發布者按依賴順序執行 build、test、commit、push，並記錄 artifact digest。

## 里程碑與回滾

| ID | 退出條件 | 回滾/前滾 |
|---|---|---|
| M0 | 契約、ADR、測試拓撲凍結 | revert 文件/contract commit |
| M1 | 空 DB server + object log 通過 | revert server release |
| M2 | scheduler fake + KVM smoke 通過 | forward-only 清理 VM，再回退 binary |
| M3 | MegaUI BFF E2E 通過 | 切回 BFF route，保留新 DB/object prefix |
| M4 | 全鏈路完成判據通過 | immutable release 回滾 binary/config |

持久狀態建立後不可假定舊 binary 可讀新 schema；若沒有相容性證據，一律 forward-only，先保留 DB/object namespace，再以前滾修復。里程碑回滾必須附 recovery command 和 post-recovery query/smoke 證據。

## 計劃完成判據

- 所有非 `DEFER-*` 任務均為 `Lifecycle=done`、`Acceptance=complete`。
- 適用 gates、review P0/P1 closure、release artifact、部署 smoke 和必要遠端結果均已記錄。
- 依賴、測試矩陣、回滾證據和修訂歷史完整；沒有以 skip、空測試或文件聲明代替運行證據。
- `.gitignore` 與 `.libraignore` 有序有效規則一致；Libra 排除及保留案例通過，待提交檔案不含不應追蹤的資料。

## 修訂歷史

| 日期 | 觸發 | 變更 | 影響 |
|---|---|---|---|
| `<YYYY-MM-DD>` | 初稿/review | `<內容>` | `<卡、依賴、矩陣>` |

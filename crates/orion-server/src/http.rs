use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    routing::{get, post},
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use orion_contracts::ids::validate_id;
use orion_contracts::{
    ErrorEnvelope, HealthResponse, JwtClaims, ReadyResponse, RetryRequest, RetryResponse,
    SERVER_HTTP_JWT_POLICY, TaskCancelResponse, TaskCreateRequest, TaskCreateResponse,
    TaskGetResponse, TaskListResponse, TaskSummaryItem, WorkerSessionItem,
    WorkerSessionListResponse,
};
use orion_db::{
    CancelTask, OrionDb, RandomIdGenerator, RetryTask, SubmitClTask, SubmitTask, SystemClock,
    TaskListQuery, TaskSummaryRecord, WorkerSessionListQuery,
};

/// Retrying wrapper around a dynamically dispatched [`orion_logs::ObjectStore`].
pub type DynamicObjectStore = orion_logs::RetryingStore<Arc<dyn orion_logs::ObjectStore>>;

type AppLogService = orion_logs::LogService<SystemClock, RandomIdGenerator, DynamicObjectStore>;

/// Database-free object-store factory selecting S3 or GCS from validated config.
pub fn build_log_store(
    config: &crate::ServerConfig,
) -> Result<(DynamicObjectStore, &'static str), ErrorEnvelope> {
    let label = config.object_store_label();
    match config.object_store() {
        crate::config::ObjectStoreConfig::S3 { .. } => {
            let s3 = orion_logs::AwsS3Store::new_with_bridge_opt_in(
                config.s3_config(),
                config.allow_container_bridge(),
            )?;
            let store: Arc<dyn orion_logs::ObjectStore> = Arc::new(s3);
            Ok((orion_logs::RetryingStore::new(store), label))
        }
        crate::config::ObjectStoreConfig::Gcs { bucket } => {
            let gcs = orion_logs::GcsStore::new(orion_logs::GcsConfig {
                bucket: bucket.clone(),
            })?;
            let store: Arc<dyn orion_logs::ObjectStore> = Arc::new(gcs);
            Ok((orion_logs::RetryingStore::new(store), label))
        }
    }
}

fn snapshot_object_store_label(
    logs_configured: bool,
    backend_label: Option<&'static str>,
) -> &'static str {
    if logs_configured {
        backend_label.unwrap_or("unavailable")
    } else {
        "unavailable"
    }
}

const STARTUP_READY: u8 = 1;
const STARTUP_FAILED: u8 = 2;
const READINESS_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Clone)]
pub struct AppState {
    db: Arc<OrionDb<SystemClock, RandomIdGenerator>>,
    jwt_hmac_secret: Arc<str>,
    jwt_key_ring: Option<orion_contracts::OwnedJwtKeyRing>,
    http_jwt_policy: orion_contracts::OwnedJwtPolicy,
    runner_jwt_policy: orion_contracts::OwnedJwtPolicy,
    workers: crate::ws::WorkerRegistry,
    logs: Option<Arc<AppLogService>>,
    object_store_label: Option<&'static str>,
    shutdown: crate::Shutdown,
    startup_readiness: Arc<std::sync::atomic::AtomicU8>,
    allow_container_bridge: bool,
    mega2_webhook: Option<crate::Mega2WebhookConfig>,
    mega2_callback: Option<crate::Mega2CallbackConfig>,
    outbox_max_redrive_age_secs: i64,
    ci_outbox_notify: Arc<tokio::sync::Notify>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductionStateSnapshot {
    pub database_max_connections: u32,
    pub jwt_hmac_secret_bytes: usize,
    pub object_store: &'static str,
    pub jwt_issuer: String,
    pub jwt_audience: String,
}

impl AppState {
    pub async fn connect(database_url: &str, jwt_hmac_secret: &str) -> Result<Self, ErrorEnvelope> {
        Self::connect_with_max_connections(database_url, jwt_hmac_secret, 10).await
    }

    pub async fn connect_with_max_connections(
        database_url: &str,
        jwt_hmac_secret: &str,
        max_connections: u32,
    ) -> Result<Self, ErrorEnvelope> {
        let pool = orion_db::connect_with_max_connections(database_url, max_connections)
            .await
            .map_err(|_| {
                ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "database connection failed")
            })?;
        Ok(Self {
            db: Arc::new(OrionDb::new(pool, SystemClock, RandomIdGenerator)),
            jwt_hmac_secret: Arc::from(jwt_hmac_secret.to_owned()),
            jwt_key_ring: None,
            http_jwt_policy: orion_contracts::OwnedJwtPolicy::from(&SERVER_HTTP_JWT_POLICY),
            runner_jwt_policy: orion_contracts::OwnedJwtPolicy::from(
                &orion_contracts::SERVER_RUNNER_JWT_POLICY,
            ),
            workers: crate::ws::WorkerRegistry::default(),
            logs: None,
            object_store_label: None,
            shutdown: crate::Shutdown::new(crate::ServerConfig::SHUTDOWN_TIMEOUT_DEFAULT),
            startup_readiness: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            allow_container_bridge: false,
            mega2_webhook: None,
            mega2_callback: None,
            outbox_max_redrive_age_secs: orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX,
            ci_outbox_notify: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub async fn from_config(config: &crate::ServerConfig) -> Result<Self, ErrorEnvelope> {
        let (store, label) = build_log_store(config)?;
        let mut state = Self::connect_with_max_connections(
            config.database_url(),
            config.jwt_hmac_secret(),
            config.database_max_connections(),
        )
        .await?;
        let db = OrionDb::new(state.db.pool().clone(), SystemClock, RandomIdGenerator);
        state.logs = Some(Arc::new(AppLogService::new(db, store)));
        state.object_store_label = Some(label);
        (state.http_jwt_policy, state.runner_jwt_policy) = config.jwt_policies();
        state.jwt_key_ring = config.jwt_key_ring();
        state.shutdown = crate::Shutdown::new(config.shutdown_timeout());
        state.allow_container_bridge = config.allow_container_bridge();
        state.mega2_webhook = config.mega2_webhook().cloned();
        state.mega2_callback = config.mega2_callback().cloned();
        state.outbox_max_redrive_age_secs = config.outbox_max_redrive_age_secs();
        Ok(state)
    }

    pub fn with_mega2_webhook(mut self, config: crate::Mega2WebhookConfig) -> Self {
        self.mega2_webhook = Some(config);
        self
    }

    pub fn with_mega2_callback(mut self, config: crate::Mega2CallbackConfig) -> Self {
        self.mega2_callback = Some(config);
        self
    }

    pub fn with_outbox_max_redrive_age_secs(mut self, secs: i64) -> Result<Self, ErrorEnvelope> {
        if !(orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN
            ..=orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX)
            .contains(&secs)
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "outbox_max_redrive_age_secs must be within 3600..=604800 seconds",
            ));
        }
        self.outbox_max_redrive_age_secs = secs;
        Ok(self)
    }

    pub(crate) fn outbox_max_redrive_age_secs(&self) -> i64 {
        self.outbox_max_redrive_age_secs
    }

    pub(crate) fn mega2_webhook(&self) -> Option<&crate::Mega2WebhookConfig> {
        self.mega2_webhook.as_ref()
    }

    pub(crate) fn mega2_callback(&self) -> Option<&crate::Mega2CallbackConfig> {
        self.mega2_callback.as_ref()
    }

    pub(crate) fn ci_outbox_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.ci_outbox_notify)
    }

    pub(crate) fn notify_ci_outbox(&self) {
        self.ci_outbox_notify.notify_one();
    }

    pub(crate) fn db_arc(&self) -> Arc<OrionDb<SystemClock, RandomIdGenerator>> {
        Arc::clone(&self.db)
    }

    pub fn shutdown(&self) -> &crate::Shutdown {
        &self.shutdown
    }

    pub fn database_is_closed(&self) -> bool {
        self.db.pool().is_closed()
    }

    pub(crate) fn http_jwt_policy(&self) -> &orion_contracts::OwnedJwtPolicy {
        &self.http_jwt_policy
    }

    pub(crate) fn runner_jwt_policy(&self) -> &orion_contracts::OwnedJwtPolicy {
        &self.runner_jwt_policy
    }

    pub async fn migrate(&self, deadline: std::time::Duration) -> Result<(), ErrorEnvelope> {
        tokio::select! {
            _ = self.shutdown().cancelled() => {
                Err(ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "database migration cancelled",
                ))
            }
            result = tokio::time::timeout(deadline, orion_db::migrate(self.db.pool())) => {
                match result {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(_)) => Err(ErrorEnvelope::new(
                        ErrorEnvelope::UNAVAILABLE,
                        "database migration failed",
                    )),
                    Err(_) => Err(ErrorEnvelope::new(
                        ErrorEnvelope::UNAVAILABLE,
                        "database migration timed out",
                    )),
                }
            }
        }
    }

    pub async fn preflight_readiness(&self) -> Result<(), ErrorEnvelope> {
        let store = self.logs()?.store();
        tokio::select! {
            _ = self.shutdown().cancelled() => {
                Err(ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "object store preflight cancelled",
                ))
            }
            result = orion_logs::ObjectStore::head_object(
                store,
                orion_logs::READINESS_SENTINEL_KEY,
            ) => {
                result.map_err(|_| {
                    ErrorEnvelope::new(
                        ErrorEnvelope::UNAVAILABLE,
                        "object store preflight failed",
                    )
                })
            }
        }
    }

    pub async fn preflight_roundtrip(&self, boot_id: &str) -> Result<(), ErrorEnvelope> {
        let store = self.logs()?.store();
        let key = orion_logs::s3::preflight_object_key(boot_id)?;
        tokio::select! {
            _ = self.shutdown().cancelled() => {
                let _ = tokio::time::timeout(
                    self.shutdown().remaining(),
                    orion_logs::s3::cleanup_preflight_object(store, &key),
                )
                .await;
                Err(ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "object store preflight cancelled",
                ))
            }
            result = orion_logs::s3::preflight_roundtrip(store, boot_id) => result,
        }
    }

    pub fn mark_startup_ready(&self) {
        self.startup_readiness
            .store(STARTUP_READY, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn mark_startup_failed(&self) {
        self.startup_readiness
            .store(STARTUP_FAILED, std::sync::atomic::Ordering::Relaxed);
    }

    fn startup_is_ready(&self) -> bool {
        self.startup_readiness
            .load(std::sync::atomic::Ordering::Relaxed)
            == STARTUP_READY
    }

    pub fn production_snapshot(&self) -> ProductionStateSnapshot {
        ProductionStateSnapshot {
            database_max_connections: self.db.pool().options().get_max_connections(),
            jwt_hmac_secret_bytes: self.jwt_hmac_secret.len(),
            object_store: snapshot_object_store_label(self.logs.is_some(), self.object_store_label),
            jwt_issuer: self.http_jwt_policy.iss.clone(),
            jwt_audience: self.http_jwt_policy.aud.clone(),
        }
    }

    pub fn with_log_store(
        mut self,
        config: orion_logs::AwsS3Config,
    ) -> Result<Self, ErrorEnvelope> {
        let store: Arc<dyn orion_logs::ObjectStore> =
            Arc::new(orion_logs::AwsS3Store::new(config)?);
        let db = OrionDb::new(self.db.pool().clone(), SystemClock, RandomIdGenerator);
        self.logs = Some(Arc::new(AppLogService::new(
            db,
            orion_logs::RetryingStore::new(store),
        )));
        self.object_store_label = Some(crate::ObjectStoreKind::S3.label());
        Ok(self)
    }

    pub(crate) fn logs(&self) -> Result<&AppLogService, ErrorEnvelope> {
        self.logs.as_deref().ok_or_else(|| {
            ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "object store is not configured")
        })
    }

    pub(crate) fn db(&self) -> &OrionDb<SystemClock, RandomIdGenerator> {
        &self.db
    }

    pub(crate) fn jwt_hmac_secret(&self) -> &str {
        &self.jwt_hmac_secret
    }

    pub(crate) fn workers(&self) -> &crate::ws::WorkerRegistry {
        &self.workers
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/ready", get(ready))
        .route("/v1/tasks", get(list_tasks).post(create_task))
        .route("/v1/tasks/{task_id}", get(get_task))
        .route("/v1/tasks/{task_id}/retry", post(retry_task))
        .route("/v1/tasks/{task_id}/cancel", post(cancel_task))
        .route("/v1/attempts/{attempt_id}/logs", get(crate::sse::logs))
        .route("/v1/workers", get(crate::ws::workers))
        .route("/v1/workers/status", get(list_workers_status))
        .route(
            crate::mega2_webhook::MEGA2_CL_WEBHOOK_PATH,
            post(crate::mega2_webhook::handle_cl_webhook),
        )
        .route(
            crate::ci_callback::MEGA2_OUTBOX_REDRIVE_PATH,
            post(crate::ci_callback::handle_redrive_outbox),
        )
        .layer(DefaultBodyLimit::max(65536))
        .layer(axum::middleware::from_fn(log_request))
        .with_state(state)
}

async fn log_request(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let started = std::time::Instant::now();
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| validate_id("request_id", value).is_ok())
        .unwrap_or("unavailable")
        .to_owned();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".to_owned());
    let dependency_kind = match route.as_str() {
        "/v1/health" | "unmatched" => "none",
        "/v1/ready" => "readiness",
        "/v1/attempts/{attempt_id}/logs" => "object_store",
        _ => "database",
    };
    let response = next.run(request).await;
    let event = serde_json::json!({
        "request_id": request_id,
        "route": route,
        "status": response.status().as_u16(),
        "duration_ms": started.elapsed().as_millis(),
        "dependency_kind": dependency_kind,
    });
    eprintln!("{event}");
    response
}

pub(crate) struct ApiError(Box<Response>);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        *self.0
    }
}

fn ready_peer_allowed(ip: std::net::IpAddr, allow_container_bridge: bool) -> bool {
    if ip.is_loopback() {
        return true;
    }
    if allow_container_bridge {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_private(),
            std::net::IpAddr::V6(_) => false,
        };
    }
    false
}

async fn ready(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
) -> Response {
    if !ready_peer_allowed(peer.ip(), state.allow_container_bridge) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !state.startup_is_ready() {
        return ready_unavailable();
    }
    let database = tokio::time::timeout(
        READINESS_PROBE_TIMEOUT,
        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(state.db().pool()),
    )
    .await;
    if !matches!(database, Ok(Ok(1))) {
        return ready_unavailable();
    }
    let object = tokio::time::timeout(READINESS_PROBE_TIMEOUT, state.preflight_readiness()).await;
    if !matches!(object, Ok(Ok(()))) {
        return ready_unavailable();
    }
    (StatusCode::OK, Json(ReadyResponse::ready())).into_response()
}

fn ready_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ReadyResponse::unavailable()),
    )
        .into_response()
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse::ok())
}

async fn list_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(raw_query): Query<Vec<(String, String)>>,
) -> Result<Json<TaskListResponse>, ApiError> {
    let (claims, request_id) = authorize(&state, &headers, "task.read")?;
    let mut query: HashMap<String, String> = HashMap::with_capacity(raw_query.len());
    for (key, value) in raw_query {
        if !matches!(
            key.as_str(),
            "cl_link" | "commit_sha" | "repo_path" | "status" | "attempt_id" | "limit" | "cursor"
        ) {
            return Err(request_error(
                ErrorEnvelope::new(
                    ErrorEnvelope::INVALID_REQUEST,
                    format!("unknown query parameter '{key}'"),
                ),
                &request_id,
            ));
        }
        if query.insert(key.clone(), value).is_some() {
            return Err(request_error(
                ErrorEnvelope::new(
                    ErrorEnvelope::INVALID_REQUEST,
                    format!("duplicate query parameter '{key}'"),
                ),
                &request_id,
            ));
        }
    }
    let limit = query
        .get("limit")
        .map(|value| value.parse::<u32>())
        .transpose()
        .map_err(|_| {
            request_error(
                ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "limit must be an integer"),
                &request_id,
            )
        })?;
    let page = state
        .db()
        .list_tasks(
            &claims.environment_id,
            TaskListQuery {
                cl_link: query.get("cl_link").cloned(),
                commit_sha: query.get("commit_sha").cloned(),
                repo_path: query.get("repo_path").cloned(),
                status: query.get("status").cloned(),
                attempt_id: query.get("attempt_id").cloned(),
                limit,
                cursor: query.get("cursor").cloned(),
            },
        )
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    Ok(Json(TaskListResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        items: page.items.into_iter().map(task_summary_item).collect(),
        next_cursor: page.next_cursor,
    }))
}

fn task_summary_item(row: TaskSummaryRecord) -> TaskSummaryItem {
    TaskSummaryItem {
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: row.task_id,
        attempt_id: row.attempt_id,
        matched_attempt_id: row.matched_attempt_id,
        status: row.status,
        operation: row.operation,
        targets: row.request_targets,
        source: row.source,
        created_at: row.created_at.to_rfc3339(),
        updated_at: row.updated_at.to_rfc3339(),
    }
}

async fn list_workers_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(raw_query): Query<Vec<(String, String)>>,
) -> Result<Json<WorkerSessionListResponse>, ApiError> {
    let (claims, request_id) = authorize(&state, &headers, "task.read")?;
    let mut query: HashMap<String, String> = HashMap::with_capacity(raw_query.len());
    for (key, value) in raw_query {
        if !matches!(key.as_str(), "status" | "limit" | "cursor") {
            return Err(request_error(
                ErrorEnvelope::new(
                    ErrorEnvelope::INVALID_REQUEST,
                    format!("unknown query parameter '{key}'"),
                ),
                &request_id,
            ));
        }
        if query.insert(key.clone(), value).is_some() {
            return Err(request_error(
                ErrorEnvelope::new(
                    ErrorEnvelope::INVALID_REQUEST,
                    format!("duplicate query parameter '{key}'"),
                ),
                &request_id,
            ));
        }
    }
    let limit = query
        .get("limit")
        .map(|value| value.parse::<u32>())
        .transpose()
        .map_err(|_| {
            request_error(
                ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "limit must be an integer"),
                &request_id,
            )
        })?;
    let page = state
        .db()
        .list_worker_sessions(
            &claims.environment_id,
            WorkerSessionListQuery {
                status: query.get("status").cloned(),
                limit,
                cursor: query.get("cursor").cloned(),
            },
        )
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    let live_workers = state
        .workers()
        .connected_worker_ids(&claims.environment_id)
        .await;
    let items = page
        .items
        .into_iter()
        .map(|row| {
            let connected = row.status == "connected" && live_workers.contains(&row.worker_id);
            WorkerSessionItem {
                namespace: "orion.v1".to_owned(),
                version: 1,
                session_id: row.session_id,
                worker_id: row.worker_id,
                hostname: row.hostname,
                status: row.status,
                connected,
                last_seen_at: row.last_seen_at.to_rfc3339(),
                connected_at: row.connected_at.to_rfc3339(),
            }
        })
        .collect();
    Ok(Json(WorkerSessionListResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        items,
        next_cursor: page.next_cursor,
    }))
}

async fn get_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<TaskGetResponse>, ApiError> {
    let (claims, request_id) = authorize(&state, &headers, "task.read")?;
    validate_id("task_id", &task_id).map_err(|err| request_error(err, &request_id))?;
    let task = state
        .db()
        .get_task(&claims.environment_id, &task_id)
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    let attempt = state
        .db()
        .get_latest_attempt(&claims.environment_id, &task_id)
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    Ok(Json(TaskGetResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: task.task_id,
        attempt_id: attempt.attempt_id,
        status: attempt.status,
        operation: task.operation,
        targets: task.request_targets,
        source: task.source,
        created_at: task.created_at.to_rfc3339(),
        updated_at: task.updated_at.to_rfc3339(),
    }))
}

async fn retry_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<RetryRequest>, JsonRejection>,
) -> Result<Json<RetryResponse>, ApiError> {
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| validate_id("request_id", value).is_ok())
        .unwrap_or("");
    let Json(request) = body.map_err(|_| {
        request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "request body must be valid JSON and at most 65536 bytes",
            ),
            request_id,
        )
    })?;
    let (claims, request_id) = authorize(&state, &headers, "task.write")?;
    let idempotency_key = optional_id_header(&headers, "idempotency-key", &request_id)?;
    validate_id("task_id", &task_id).map_err(|err| request_error(err, &request_id))?;
    validate_id("actor", &claims.sub).map_err(|err| jwt_error(err, &request_id))?;
    request
        .validate()
        .map_err(|err| request_error(err, &request_id))?;
    let environment_id = claims.environment_id.clone();

    let result = state
        .db()
        .retry_task(RetryTask {
            environment_id: claims.environment_id,
            task_id,
            idempotency_key: idempotency_key.map(str::to_owned),
            request_id: request_id.clone(),
            actor: claims.sub,
        })
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    if !result.replayed {
        state.notify_ci_outbox();
        let _ = crate::ws::try_dispatch_environment(&state, &environment_id).await;
    }
    Ok(Json(RetryResponse::accepted(
        result.task_id,
        result.attempt_id,
    )))
}

async fn cancel_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<TaskCancelResponse>, ApiError> {
    let (claims, request_id) = authorize(&state, &headers, "task.write")?;
    validate_id("task_id", &task_id).map_err(|err| request_error(err, &request_id))?;
    validate_id("actor", &claims.sub).map_err(|err| jwt_error(err, &request_id))?;
    let environment_id = claims.environment_id.clone();

    // DB transaction commit is the unique linearization point; WS Cancel is pushed only after commit.
    let result = state
        .db()
        .cancel_task(CancelTask {
            environment_id: claims.environment_id,
            task_id,
            request_id: request_id.clone(),
            actor: claims.sub,
        })
        .await
        .map_err(|err| submit_error(err, &request_id))?;

    if let Some(cancelled_lease) = &result.cancelled_lease {
        let _ =
            crate::ws::try_send_cancel(&state, &environment_id, &result.task_id, cancelled_lease)
                .await;
    }
    state.notify_ci_outbox();

    Ok(Json(TaskCancelResponse::cancelled(
        result.task_id,
        result.attempt_id,
    )))
}

async fn create_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<TaskCreateRequest>, JsonRejection>,
) -> Result<Json<TaskCreateResponse>, ApiError> {
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| validate_id("request_id", value).is_ok())
        .unwrap_or("");
    let Json(request) = body.map_err(|_| {
        request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "request body must be valid JSON and at most 65536 bytes",
            ),
            request_id,
        )
    })?;
    let (claims, request_id) = authorize(&state, &headers, "task.write")?;
    let idempotency_key = required_id_header(&headers, "idempotency-key", &request_id)?;
    if claims.environment_id != request.environment_id {
        return Err(error_response(
            StatusCode::NOT_FOUND,
            ErrorEnvelope::NOT_FOUND,
            "task was not found in this environment",
            &request_id,
        ));
    }
    validate_id("actor", &claims.sub).map_err(|err| jwt_error(err, &request_id))?;
    request
        .validate()
        .map_err(|err| request_error(err, &request_id))?;
    let environment_id = claims.environment_id.clone();

    let (task_id, attempt_id, cancelled_leases) = match request.source {
        Some(source) if source.cl_link.is_some() => {
            let Some(head_revision) = source.head_revision else {
                return Err(request_error(
                    ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "head_revision is required when source.cl_link is set",
                    ),
                    &request_id,
                ));
            };
            let result = state
                .db()
                .submit_cl_task_with_watermark(SubmitClTask {
                    environment_id: request.environment_id,
                    idempotency_key: idempotency_key.to_owned(),
                    operation: request.operation,
                    targets: request.targets,
                    source,
                    head_revision,
                    request_id: request_id.clone(),
                    actor: claims.sub,
                })
                .await
                .map_err(|err| submit_error(err, &request_id))?;
            if !result.deduplicated {
                state.notify_ci_outbox();
            }
            (result.task_id, result.attempt_id, result.cancelled_leases)
        }
        source => {
            let result = state
                .db()
                .submit_task(SubmitTask {
                    environment_id: request.environment_id,
                    idempotency_key: idempotency_key.to_owned(),
                    operation: request.operation,
                    targets: request.targets,
                    source,
                    request_id: request_id.clone(),
                    actor: claims.sub,
                })
                .await
                .map_err(|err| submit_error(err, &request_id))?;
            (result.task_id, result.attempt_id, Vec::new())
        }
    };

    for cancelled_lease in &cancelled_leases {
        let _ = crate::ws::try_send_cancel(
            &state,
            &environment_id,
            &cancelled_lease.task_id,
            cancelled_lease,
        )
        .await;
    }
    let _ = crate::ws::try_dispatch_environment(&state, &environment_id).await;
    Ok(Json(TaskCreateResponse::accepted(task_id, attempt_id)))
}

pub(crate) fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
) -> Result<(JwtClaims, String), ApiError> {
    authorize_with_policy(state, headers, scope, state.http_jwt_policy())
}

pub(crate) fn authorize_with_policy(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
    policy: &orion_contracts::OwnedJwtPolicy,
) -> Result<(JwtClaims, String), ApiError> {
    let request_id = required_id_header(headers, "x-request-id", "")?;
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| {
            error_response(
                StatusCode::UNAUTHORIZED,
                ErrorEnvelope::INVALID_JWT,
                "missing bearer token",
                request_id,
            )
        })?;
    let key_id = jsonwebtoken::decode_header(token)
        .map_err(|err| jwt_error(err, request_id))?
        .kid;
    let secret = match &state.jwt_key_ring {
        Some(key_ring) => {
            let Some(secret) = key_ring.decoding_secret(key_id.as_deref()) else {
                return Err(error_response(
                    StatusCode::UNAUTHORIZED,
                    ErrorEnvelope::INVALID_JWT,
                    "jwt key id is not allowed",
                    request_id,
                ));
            };
            secret
        }
        None => state.jwt_hmac_secret(),
    };
    let mut validation = Validation::new(Algorithm::HS256);
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.validate_aud = false;
    let claims = decode::<JwtClaims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|err| jwt_error(err, request_id))?
    .claims;
    claims
        .validate_owned(unix_now(), policy)
        .map_err(|err| jwt_error(err, request_id))?;
    if claims.scope != scope {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            ErrorEnvelope::INVALID_JWT,
            "jwt scope is not allowed for this operation",
            request_id,
        ));
    }
    Ok((claims, request_id.to_owned()))
}

fn required_id_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
    request_id: &str,
) -> Result<&'a str, ApiError> {
    let value = headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                ErrorEnvelope::INVALID_REQUEST,
                format!("missing required header {name}"),
                request_id,
            )
        })?;
    validate_id(name, value).map_err(|err| request_error(err, request_id))?;
    Ok(value)
}

fn optional_id_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
    request_id: &str,
) -> Result<Option<&'a str>, ApiError> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            ErrorEnvelope::INVALID_REQUEST,
            format!("duplicate header {name}"),
            request_id,
        ));
    }
    let value = first.to_str().map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            ErrorEnvelope::INVALID_REQUEST,
            format!("invalid header {name}"),
            request_id,
        )
    })?;
    validate_id(name, value).map_err(|err| request_error(err, request_id))?;
    Ok(Some(value))
}

pub(crate) fn request_error(err: ErrorEnvelope, request_id: &str) -> ApiError {
    error_response(
        StatusCode::BAD_REQUEST,
        err.code().to_owned(),
        err.error.message,
        request_id,
    )
}

pub(crate) fn jwt_error(err: impl std::fmt::Display, request_id: &str) -> ApiError {
    let _ = err;
    error_response(
        StatusCode::UNAUTHORIZED,
        ErrorEnvelope::INVALID_JWT,
        "jwt validation failed",
        request_id,
    )
}

pub(crate) fn submit_error(err: ErrorEnvelope, request_id: &str) -> ApiError {
    let status = match err.code() {
        ErrorEnvelope::CONFLICT | ErrorEnvelope::STALE_HEAD_REVISION => StatusCode::CONFLICT,
        ErrorEnvelope::NOT_FOUND => StatusCode::NOT_FOUND,
        ErrorEnvelope::UNAVAILABLE => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    error_response(status, err.code().to_owned(), err.error.message, request_id)
}

pub(crate) fn error_response(
    status: StatusCode,
    code: impl Into<String>,
    message: impl Into<String>,
    request_id: &str,
) -> ApiError {
    let mut envelope = ErrorEnvelope::new(code, message);
    if !request_id.is_empty() {
        envelope.error.request_id = Some(request_id.to_owned());
    }
    ApiError(Box::new((status, Json(envelope)).into_response()))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use orion_contracts::TaskSourceRef;

    #[test]
    fn int07_task_create_request_validates_source_binding() {
        let mut req = TaskCreateRequest::example();
        assert!(req.validate().is_ok());

        req.source = Some(TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            cl_link: Some("cl01".to_owned()),
            ref_name: Some("refs/heads/main".to_owned()),
            head_revision: Some(1),
        });
        assert!(req.validate().is_ok());

        req.source = Some(TaskSourceRef {
            repo_path: "relative/no-leading-slash".to_owned(),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            cl_link: None,
            ref_name: None,
            head_revision: None,
        });
        let err = req
            .validate()
            .expect_err("invalid repo_path must fail validation");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }

    #[test]
    fn ready_peer_policy_requires_opt_in_for_bridge_private_ipv4() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        let loopback_v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let loopback_v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let bridge_v4 = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1));
        let link_local_v4 = IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254));
        let public_v4 = IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8));
        let non_loopback_v6 = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));

        assert!(ready_peer_allowed(loopback_v4, false));
        assert!(ready_peer_allowed(loopback_v6, false));
        assert!(!ready_peer_allowed(bridge_v4, false));
        assert!(!ready_peer_allowed(link_local_v4, false));
        assert!(!ready_peer_allowed(public_v4, false));
        assert!(!ready_peer_allowed(non_loopback_v6, false));

        assert!(ready_peer_allowed(loopback_v4, true));
        assert!(ready_peer_allowed(loopback_v6, true));
        assert!(ready_peer_allowed(bridge_v4, true));
        assert!(!ready_peer_allowed(link_local_v4, true));
        assert!(!ready_peer_allowed(public_v4, true));
        assert!(!ready_peer_allowed(non_loopback_v6, true));
    }

    #[test]
    fn clb05_optional_id_header_validates_absent_valid_invalid_and_duplicate() {
        use axum::http::HeaderValue;

        let empty = HeaderMap::new();
        assert_eq!(
            optional_id_header(&empty, "idempotency-key", "req-1")
                .ok()
                .flatten(),
            None
        );

        let mut valid = HeaderMap::new();
        valid.insert("idempotency-key", HeaderValue::from_static("retry-key-01"));
        assert_eq!(
            optional_id_header(&valid, "idempotency-key", "req-1")
                .ok()
                .flatten(),
            Some("retry-key-01")
        );

        for bad in ["", "../escape", "bad space", "-leading-dash"] {
            let mut invalid = HeaderMap::new();
            invalid.insert("idempotency-key", HeaderValue::from_str(bad).unwrap());
            let Err(err) = optional_id_header(&invalid, "idempotency-key", "req-1") else {
                panic!("invalid idempotency-key must fail");
            };
            assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
        }

        let mut duplicate = HeaderMap::new();
        duplicate.append("idempotency-key", HeaderValue::from_static("retry-key-01"));
        duplicate.append("idempotency-key", HeaderValue::from_static("retry-key-02"));
        let Err(err) = optional_id_header(&duplicate, "idempotency-key", "req-1") else {
            panic!("duplicate idempotency-key must fail");
        };
        assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn object_store_factory_builds_s3_and_gcs_without_database() {
        let s3_env = HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:8080".to_owned()),
            (
                "ORION_DATABASE_URL".to_owned(),
                "postgres://127.0.0.1/orion2".to_owned(),
            ),
            (
                "ORION_JWT_HMAC_SECRET".to_owned(),
                "orion2-test-only-jwt-hmac-secret-32b".to_owned(),
            ),
            (
                "ORION_S3_ENDPOINT".to_owned(),
                "http://127.0.0.1:9000".to_owned(),
            ),
            ("ORION_S3_BUCKET".to_owned(), "orion2-test".to_owned()),
            ("ORION_S3_ACCESS_KEY_ID".to_owned(), "access".to_owned()),
            (
                "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
                "secret-value".to_owned(),
            ),
        ]);
        let s3_cfg = crate::load_config(|k| s3_env.get(k).cloned()).expect("s3 config");
        let (_s3_store, s3_label) = build_log_store(&s3_cfg).expect("build s3 store");
        assert_eq!(s3_label, "AwsS3");

        let gcs_env = HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:8080".to_owned()),
            (
                "ORION_DATABASE_URL".to_owned(),
                "postgres://127.0.0.1/orion2".to_owned(),
            ),
            (
                "ORION_JWT_HMAC_SECRET".to_owned(),
                "orion2-test-only-jwt-hmac-secret-32b".to_owned(),
            ),
            ("ORION_OBJECT_STORE".to_owned(), "gcs".to_owned()),
            (
                "ORION_GCS_BUCKET".to_owned(),
                "orion2-test-gcs-bucket".to_owned(),
            ),
        ]);
        let gcs_cfg = crate::load_config(|k| gcs_env.get(k).cloned()).expect("gcs config");
        let (_gcs_store, gcs_label) = build_log_store(&gcs_cfg).expect("build gcs store");
        assert_eq!(gcs_label, "Gcs");
    }

    #[test]
    fn object_store_label_matches_configured_backend_or_unavailable() {
        assert_eq!(snapshot_object_store_label(false, None), "unavailable");
        assert_eq!(
            snapshot_object_store_label(false, Some("AwsS3")),
            "unavailable"
        );
        assert_eq!(snapshot_object_store_label(true, Some("AwsS3")), "AwsS3");
        assert_eq!(snapshot_object_store_label(true, Some("Gcs")), "Gcs");
        assert_eq!(snapshot_object_store_label(true, None), "unavailable");
    }
}

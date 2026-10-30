use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use orion_contracts::ids::validate_id;
use orion_contracts::{ErrorEnvelope, TargetStatusItem, TargetStatusListResponse};
use orion_db::{TargetStatusListQuery, TargetStatusRecord};

use crate::http::{ApiError, AppState, authorize_with_policy, request_error, submit_error};

pub(crate) async fn list(
    State(state): State<AppState>,
    Path(attempt_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<TargetStatusListResponse>, ApiError> {
    let (claims, request_id) = authorize_with_policy(
        &state,
        &headers,
        "task.read",
        &orion_contracts::SERVER_HTTP_JWT_POLICY,
    )?;
    validate_id("attempt_id", &attempt_id).map_err(|err| request_error(err, &request_id))?;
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
        .list_target_statuses(
            &claims.environment_id,
            &attempt_id,
            TargetStatusListQuery {
                limit,
                cursor: query.get("cursor").cloned(),
            },
        )
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    Ok(Json(TargetStatusListResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        items: page.items.into_iter().map(target_status_item).collect(),
        next_cursor: page.next_cursor,
    }))
}

fn target_status_item(row: TargetStatusRecord) -> TargetStatusItem {
    TargetStatusItem {
        namespace: "orion.v1".to_owned(),
        version: 1,
        status_id: row.status_id,
        attempt_id: row.attempt_id,
        task_id: row.task_id,
        target_path: row.target_path,
        target_package: row.target_package,
        target_name: row.target_name,
        target_configuration: row.target_configuration,
        category: row.category,
        identifier: row.identifier,
        action: row.action,
        status: row.status,
        created_at: row.created_at.to_rfc3339(),
        updated_at: row.updated_at.to_rfc3339(),
    }
}

use axum::{Json, Router, routing::get};
use orion_contracts::HealthResponse;

pub fn router() -> Router {
    Router::new().route("/v1/health", get(health))
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse::ok())
}

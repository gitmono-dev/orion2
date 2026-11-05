use serde_json::{Value, json};

use crate::error::ErrorEnvelope;
use crate::http::{
    HealthResponse, RetryRequest, RetryResponse, TargetStatusItem, TargetStatusListResponse,
    TaskCreateRequest, TaskCreateResponse, TaskGetResponse,
};
use crate::jwt::JwtClaims;
use crate::object_key::{ImageObjectKey, LogManifest, LogManifestObjectKey, LogObjectKey};
use crate::sse::SseEvent;
use crate::ws::WsMessage;

fn schema_for<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("json schema value")
}

/// Every route of the control plane, in ADR-BCP-04 order: (path, method).
pub const OPENAPI_V1_OPERATIONS: &[(&str, &str)] = &[
    ("/v1/health", "get"),
    ("/v1/tasks", "post"),
    ("/v1/tasks/{task_id}", "get"),
    ("/v1/tasks/{task_id}/retry", "post"),
    ("/v1/attempts/{attempt_id}/logs", "get"),
    ("/v1/attempts/{attempt_id}/targets", "get"),
    ("/v1/workers", "get"),
];

/// Operations that require a Bearer JWT. Only `GET /v1/health` is public.
pub const OPENAPI_V1_PROTECTED_OPERATIONS: &[(&str, &str)] = &[
    ("/v1/tasks", "post"),
    ("/v1/tasks/{task_id}", "get"),
    ("/v1/tasks/{task_id}/retry", "post"),
    ("/v1/attempts/{attempt_id}/logs", "get"),
    ("/v1/attempts/{attempt_id}/targets", "get"),
    ("/v1/workers", "get"),
];

fn json_response(description: &str, schema: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": {
                "schema": { "$ref": format!("#/components/schemas/{schema}") }
            }
        }
    })
}

fn bearer_security() -> Value {
    json!([{ "bearerAuth": [] }])
}

fn error_response(description: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": {
                "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
            }
        }
    })
}

fn invalid_request() -> Value {
    error_response("Invalid request, header, or body (invalid_request)")
}

fn not_found() -> Value {
    error_response("Unknown resource or other environment (not_found)")
}

fn conflict() -> Value {
    error_response("State or idempotency conflict (conflict)")
}

fn unavailable() -> Value {
    error_response("Queue full or storage unavailable (unavailable)")
}

fn unauthorized() -> Value {
    error_response("Missing, malformed, or rejected Bearer JWT, or wrong scope (invalid_jwt)")
}

fn request_id_header() -> Value {
    json!({
        "name": "X-Request-Id",
        "in": "header",
        "required": true,
        "description": "Caller request id. Must pass validate_id; echoed as error.request_id.",
        "schema": { "type": "string", "minLength": 1, "maxLength": 128 }
    })
}

fn idempotency_key_header() -> Value {
    json!({
        "name": "Idempotency-Key",
        "in": "header",
        "required": true,
        "description": "Create-only idempotency key.",
        "schema": { "type": "string", "minLength": 1, "maxLength": 128 }
    })
}

fn path_id(name: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "schema": { "type": "string", "minLength": 1, "maxLength": 128 }
    })
}

/// OpenAPI 3.1 document generated from the same Rust types as the JSON Schema snapshots.
pub fn openapi_v1() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "orion.v1",
            "version": "1",
            "description": "Frozen orion.v1 wire contracts. Not compatible with Mega /v2."
        },
        "paths": {
            "/v1/health": {
                "get": {
                    "operationId": "getHealth",
                    "responses": {
                        "200": json_response("Server is up", "HealthResponse")
                    }
                }
            },
            "/v1/tasks": {
                "post": {
                    "operationId": "createTask",
                    "security": bearer_security(),
                    "parameters": [request_id_header(), idempotency_key_header()],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/TaskCreateRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "Task accepted",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/TaskCreateResponse" }
                                }
                            }
                        },
                        "400": invalid_request(),
                        "401": unauthorized(),
                        "404": not_found(),
                        "409": conflict(),
                        "503": unavailable()
                    }
                }
            },
            "/v1/tasks/{task_id}": {
                "get": {
                    "operationId": "getTask",
                    "security": bearer_security(),
                    "parameters": [path_id("task_id"), request_id_header()],
                    "responses": {
                        "200": json_response("Task with its latest attempt", "TaskGetResponse"),
                        "400": invalid_request(),
                        "401": unauthorized(),
                        "404": not_found()
                    }
                }
            },
            "/v1/tasks/{task_id}/retry": {
                "post": {
                    "operationId": "retryTask",
                    "security": bearer_security(),
                    "parameters": [path_id("task_id"), request_id_header()],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/RetryRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": json_response("New attempt accepted", "RetryResponse"),
                        "400": invalid_request(),
                        "401": unauthorized(),
                        "404": not_found(),
                        "409": conflict(),
                        "503": unavailable()
                    }
                }
            },
            "/v1/attempts/{attempt_id}/logs": {
                "get": {
                    "operationId": "streamAttemptLogs",
                    "security": bearer_security(),
                    "parameters": [
                        path_id("attempt_id"),
                        request_id_header(),
                        {
                            "name": "after",
                            "in": "query",
                            "required": false,
                            "description": "Resume cursor (decimal sequence).",
                            "schema": { "type": "string" }
                        },
                        {
                            "name": "Last-Event-ID",
                            "in": "header",
                            "required": false,
                            "description": "SSE resume cursor. Must equal `after` when both are sent.",
                            "schema": { "type": "string" }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "SSE stream of log.chunk then log.complete",
                            "content": {
                                "text/event-stream": {
                                    "schema": { "type": "string" }
                                }
                            }
                        },
                        "400": invalid_request(),
                        "401": unauthorized(),
                        "404": not_found()
                    }
                }
            },
            "/v1/attempts/{attempt_id}/targets": {
                "get": {
                    "operationId": "listAttemptTargets",
                    "security": bearer_security(),
                    "parameters": [
                        path_id("attempt_id"),
                        request_id_header(),
                        {
                            "name": "limit",
                            "in": "query",
                            "required": false,
                            "description": "Page size, default 50, range 1..=100.",
                            "schema": { "type": "integer", "minimum": 1, "maximum": 100 }
                        },
                        {
                            "name": "cursor",
                            "in": "query",
                            "required": false,
                            "description": "Opaque `updated_at|status_id` cursor from next_cursor.",
                            "schema": { "type": "string" }
                        }
                    ],
                    "responses": {
                        "200": json_response("Target status page", "TargetStatusListResponse"),
                        "400": invalid_request(),
                        "401": unauthorized(),
                        "404": not_found()
                    }
                }
            },
            "/v1/workers": {
                "get": {
                    "operationId": "connectWorker",
                    "security": bearer_security(),
                    "description": "WebSocket upgrade for workers. Frames are WsMessage.",
                    "parameters": [request_id_header()],
                    "responses": {
                        "101": { "description": "Switching to the worker WebSocket" },
                        "401": unauthorized()
                    }
                }
            }
        },
        "components": {
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "bearerFormat": "JWT"
                }
            },
            "schemas": {
                "TaskCreateRequest": schema_for::<TaskCreateRequest>(),
                "TaskCreateResponse": schema_for::<TaskCreateResponse>(),
                "HealthResponse": schema_for::<HealthResponse>(),
                "TaskGetResponse": schema_for::<TaskGetResponse>(),
                "RetryRequest": schema_for::<RetryRequest>(),
                "RetryResponse": schema_for::<RetryResponse>(),
                "TargetStatusItem": schema_for::<TargetStatusItem>(),
                "TargetStatusListResponse": schema_for::<TargetStatusListResponse>(),
                "ErrorEnvelope": schema_for::<ErrorEnvelope>(),
                "WsMessage": schema_for::<WsMessage>(),
                "SseEvent": schema_for::<SseEvent>(),
                "JwtClaims": schema_for::<JwtClaims>(),
                "LogObjectKey": schema_for::<LogObjectKey>(),
                "LogManifestObjectKey": schema_for::<LogManifestObjectKey>(),
                "LogManifest": schema_for::<LogManifest>(),
                "ImageObjectKey": schema_for::<ImageObjectKey>()
            }
        }
    })
}

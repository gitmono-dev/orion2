use serde_json::{Value, json};

use crate::error::ErrorEnvelope;
use crate::http::{
    HealthResponse, ReadyResponse, RetryRequest, RetryResponse, TargetStatusItem,
    TargetStatusListResponse, TaskCancelResponse, TaskCreateRequest, TaskCreateResponse,
    TaskGetResponse, TaskListResponse, TaskSourceRef, TaskSummaryItem, WorkerSessionItem,
    WorkerSessionListResponse,
};
use crate::jwt::JwtClaims;
use crate::object_key::{ImageObjectKey, LogManifest, LogManifestObjectKey, LogObjectKey};
use crate::sse::SseEvent;
use crate::ws::WsMessage;

fn schema_for<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("json schema value")
}

fn rewrite_task_source_refs(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref")
                && matches!(
                    reference.as_str(),
                    "#/definitions/TaskSourceRef" | "#/definitions/TaskOperation"
                )
            {
                *reference = reference.replacen("#/definitions/", "#/components/schemas/", 1);
            }
            for child in map.values_mut() {
                rewrite_task_source_refs(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_task_source_refs(item);
            }
        }
        _ => {}
    }
}

fn schema_with_task_source_ref<T: schemars::JsonSchema>() -> Value {
    let mut schema = schema_for::<T>();
    rewrite_task_source_refs(&mut schema);
    if let Some(defs) = schema.get_mut("definitions").and_then(Value::as_object_mut) {
        defs.remove("TaskSourceRef");
        defs.remove("TaskOperation");
        if defs.is_empty()
            && let Some(root) = schema.as_object_mut()
        {
            root.remove("definitions");
        }
    }
    schema
}

fn target_status_list_schema() -> Value {
    let mut schema = schema_for::<TargetStatusListResponse>();
    schema["properties"]["items"]["items"]["$ref"] =
        Value::String("#/components/schemas/TargetStatusItem".to_owned());
    schema
        .as_object_mut()
        .expect("target status list object")
        .remove("definitions");
    schema
}

fn task_list_schema() -> Value {
    let mut schema = schema_for::<TaskListResponse>();
    schema["properties"]["items"]["items"]["$ref"] =
        Value::String("#/components/schemas/TaskSummaryItem".to_owned());
    schema
        .as_object_mut()
        .expect("task list object")
        .remove("definitions");
    schema
}

fn worker_session_list_schema() -> Value {
    let mut schema = schema_for::<WorkerSessionListResponse>();
    schema["properties"]["items"]["items"]["$ref"] =
        Value::String("#/components/schemas/WorkerSessionItem".to_owned());
    schema
        .as_object_mut()
        .expect("worker session list object")
        .remove("definitions");
    schema
}

fn query_parameter(name: &str, schema_type: &str) -> Value {
    json!({
        "name": name,
        "in": "query",
        "required": false,
        "schema": { "type": schema_type }
    })
}

fn request_id_parameter() -> Value {
    json!({
        "name": "X-Request-Id",
        "in": "header",
        "required": true,
        "schema": { "type": "string" }
    })
}

fn idempotency_key_parameter() -> Value {
    json!({
        "name": "Idempotency-Key",
        "in": "header",
        "required": true,
        "schema": { "type": "string" }
    })
}

fn path_parameter(name: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "schema": { "type": "string" }
    })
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

fn unauthorized_response() -> Value {
    error_response("JWT or scope rejected")
}

fn bearer_security() -> Value {
    json!([{ "bearerAuth": [] }])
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
                        "200": {
                            "description": "Server healthy",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/HealthResponse" }
                                }
                            }
                        }
                    }
                }
            },
            "/v1/ready": {
                "get": {
                    "operationId": "getReady",
                    "description": "Loopback-only startup and dependency readiness probe",
                    "responses": {
                        "200": {
                            "description": "Server ready",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/ReadyResponse" }
                                }
                            }
                        },
                        "503": {
                            "description": "Startup, database, or object store unavailable",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/ReadyResponse" }
                                }
                            }
                        }
                    }
                }
            },
            "/v1/tasks": {
                "get": {
                    "operationId": "listTasks",
                    "security": bearer_security(),
                    "parameters": [
                        request_id_parameter(),
                        query_parameter("cl_link", "string"),
                        query_parameter("commit_sha", "string"),
                        query_parameter("repo_path", "string"),
                        query_parameter("status", "string"),
                        query_parameter("attempt_id", "string"),
                        query_parameter("limit", "integer"),
                        query_parameter("cursor", "string")
                    ],
                    "responses": {
                        "200": {
                            "description": "Task list page",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/TaskListResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid task list query"),
                        "401": unauthorized_response()
                    }
                },
                "post": {
                    "operationId": "createTask",
                    "security": bearer_security(),
                    "parameters": [request_id_parameter(), idempotency_key_parameter()],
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
                        "400": error_response("Fail-closed contract error"),
                        "401": unauthorized_response(),
                        "404": error_response("Task environment was not found"),
                        "409": error_response("Idempotency key conflict or stale head_revision"),
                        "503": error_response("Pending attempt queue is full")
                    }
                }
            },
            "/v1/tasks/{task_id}": {
                "get": {
                    "operationId": "getTask",
                    "security": bearer_security(),
                    "parameters": [path_parameter("task_id"), request_id_parameter()],
                    "responses": {
                        "200": {
                            "description": "Current task and latest attempt",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/TaskGetResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid task query"),
                        "401": unauthorized_response(),
                        "404": error_response("Task was not found in this environment")
                    }
                }
            },
            "/v1/tasks/{task_id}/retry": {
                "post": {
                    "operationId": "retryTask",
                    "security": bearer_security(),
                    "parameters": [path_parameter("task_id"), request_id_parameter()],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/RetryRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "Retry accepted",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/RetryResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid retry request"),
                        "401": unauthorized_response(),
                        "404": error_response("Task was not found in this environment"),
                        "409": error_response("Task and latest attempt must both be failed"),
                        "503": error_response("Pending attempt queue is full")
                    }
                }
            },
            "/v1/tasks/{task_id}/cancel": {
                "post": {
                    "operationId": "cancelTask",
                    "security": bearer_security(),
                    "parameters": [path_parameter("task_id"), request_id_parameter()],
                    "responses": {
                        "200": {
                            "description": "Task cancelled",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/TaskCancelResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid cancel request"),
                        "401": unauthorized_response(),
                        "404": error_response("Task was not found in this environment"),
                        "409": error_response("Task is already in a terminal state")
                    }
                }
            },
            "/v1/attempts/{attempt_id}/logs": {
                "get": {
                    "operationId": "getAttemptLogs",
                    "security": bearer_security(),
                    "parameters": [path_parameter("attempt_id"), request_id_parameter()],
                    "responses": {
                        "200": {
                            "description": "Log event stream",
                            "content": { "text/event-stream": {} }
                        },
                        "400": error_response("Invalid log cursor"),
                        "401": unauthorized_response(),
                        "404": error_response("Attempt was not found in this environment")
                    }
                }
            },
            "/v1/attempts/{attempt_id}/targets": {
                "get": {
                    "operationId": "getAttemptTargets",
                    "security": bearer_security(),
                    "parameters": [path_parameter("attempt_id"), request_id_parameter()],
                    "responses": {
                        "200": {
                            "description": "Target status page",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/TargetStatusListResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid target status query"),
                        "401": unauthorized_response(),
                        "404": error_response("Attempt was not found in this environment")
                    }
                }
            },
            "/v1/workers": {
                "get": {
                    "operationId": "connectWorker",
                    "security": bearer_security(),
                    "parameters": [request_id_parameter()],
                    "responses": {
                        "101": { "description": "WebSocket upgrade" },
                        "401": unauthorized_response()
                    }
                }
            },
            "/v1/workers/status": {
                "get": {
                    "operationId": "listWorkerSessions",
                    "security": bearer_security(),
                    "parameters": [
                        request_id_parameter(),
                        query_parameter("status", "string"),
                        query_parameter("limit", "integer"),
                        query_parameter("cursor", "string")
                    ],
                    "responses": {
                        "200": {
                            "description": "Worker session status page",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/WorkerSessionListResponse" }
                                }
                            }
                        },
                        "400": error_response("Invalid worker status query"),
                        "401": unauthorized_response()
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
                "TaskSourceRef": schema_for::<TaskSourceRef>(),
                "TaskOperation": schema_for::<crate::TaskOperation>(),
                "TaskCreateRequest": schema_with_task_source_ref::<TaskCreateRequest>(),
                "TaskCreateResponse": schema_for::<TaskCreateResponse>(),
                "HealthResponse": schema_for::<HealthResponse>(),
                "ReadyResponse": schema_for::<ReadyResponse>(),
                "TaskGetResponse": schema_with_task_source_ref::<TaskGetResponse>(),
                "TaskSummaryItem": schema_with_task_source_ref::<TaskSummaryItem>(),
                "TaskListResponse": task_list_schema(),
                "RetryRequest": schema_for::<RetryRequest>(),
                "RetryResponse": schema_for::<RetryResponse>(),
                "TaskCancelResponse": schema_for::<TaskCancelResponse>(),
                "TargetStatusListResponse": target_status_list_schema(),
                "TargetStatusItem": schema_for::<TargetStatusItem>(),
                "WorkerSessionListResponse": worker_session_list_schema(),
                "WorkerSessionItem": schema_for::<WorkerSessionItem>(),
                "ErrorEnvelope": schema_for::<ErrorEnvelope>(),
                "WsMessage": schema_with_task_source_ref::<WsMessage>(),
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

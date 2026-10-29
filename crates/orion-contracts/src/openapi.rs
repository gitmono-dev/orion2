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

fn unauthorized_response() -> Value {
    json!({
        "description": "JWT or scope rejected",
        "content": {
            "application/json": {
                "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
            }
        }
    })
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
            "/v1/tasks": {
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
                        "400": {
                            "description": "Fail-closed contract error",
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                                }
                            }
                        },
                        "401": unauthorized_response()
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
                        "401": unauthorized_response()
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
                        "401": unauthorized_response()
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
                        "401": unauthorized_response()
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
                        "401": unauthorized_response()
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
                "TargetStatusListResponse": target_status_list_schema(),
                "TargetStatusItem": schema_for::<TargetStatusItem>(),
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

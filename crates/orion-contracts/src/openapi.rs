use serde_json::{Value, json};

use crate::error::ErrorEnvelope;
use crate::http::{TaskCreateRequest, TaskCreateResponse};
use crate::jwt::JwtClaims;
use crate::object_key::{ImageObjectKey, LogManifest, LogManifestObjectKey, LogObjectKey};
use crate::sse::SseEvent;
use crate::ws::WsMessage;

fn schema_for<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("json schema value")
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
            "/v1/tasks": {
                "post": {
                    "operationId": "createTask",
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
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "TaskCreateRequest": schema_for::<TaskCreateRequest>(),
                "TaskCreateResponse": schema_for::<TaskCreateResponse>(),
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

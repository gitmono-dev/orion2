use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::ids::validate_id;
use crate::schema::{SchemaVersion, validate_schema_version};

/// SSE event for build log streaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum SseEvent {
    #[serde(rename = "log.chunk")]
    LogChunk {
        namespace: String,
        version: u32,
        environment_id: String,
        attempt_id: String,
        sequence: u64,
        cursor: String,
        data: String,
    },
    #[serde(rename = "log.complete")]
    LogComplete {
        namespace: String,
        version: u32,
        environment_id: String,
        attempt_id: String,
        sequence: u64,
        cursor: String,
    },
}

impl SseEvent {
    fn header(&self) -> SchemaVersion {
        let (namespace, version) = match self {
            Self::LogChunk {
                namespace, version, ..
            }
            | Self::LogComplete {
                namespace, version, ..
            } => (namespace.clone(), *version),
        };
        SchemaVersion { namespace, version }
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(&self.header())?;
        match self {
            Self::LogChunk {
                environment_id,
                attempt_id,
                sequence,
                cursor,
                data,
                ..
            } => {
                validate_id("environment_id", environment_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_sequence(*sequence)?;
                validate_cursor(cursor, *sequence)?;
                if data.is_empty() {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "log.chunk data must not be empty",
                    ));
                }
            }
            Self::LogComplete {
                environment_id,
                attempt_id,
                sequence,
                cursor,
                ..
            } => {
                validate_id("environment_id", environment_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_sequence(*sequence)?;
                validate_cursor(cursor, *sequence)?;
            }
        }
        Ok(())
    }
}

/// Sequence numbers are 1-based and must fit JSON integers without leading zeros in the cursor.
pub fn validate_sequence(sequence: u64) -> Result<()> {
    if sequence == 0 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "sequence must be >= 1",
        ));
    }
    Ok(())
}

/// Cursor is the decimal form of the event sequence, with no leading zeros.
pub fn validate_cursor(cursor: &str, sequence: u64) -> Result<()> {
    let expected = sequence.to_string();
    if cursor != expected {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("cursor must equal sequence decimal '{expected}'"),
        ));
    }
    Ok(())
}

/// Parses a resume cursor without an accompanying event.
pub fn parse_resume_cursor(cursor: &str) -> Result<u64> {
    if cursor.is_empty() || cursor.starts_with('0') || !cursor.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "illegal SSE resume cursor",
        ));
    }
    cursor.parse::<u64>().map_err(|_| {
        ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "illegal SSE resume cursor")
    })
}

/// Parses an SSE event and fail-closes on unknown `type`.
pub fn decode_sse_event(value: &serde_json::Value) -> Result<SseEvent> {
    let type_name = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match type_name {
        "log.chunk" | "log.complete" => {}
        "" => return Err(ErrorEnvelope::malformed("sse type is required")),
        other => return Err(ErrorEnvelope::unknown_type(other)),
    }
    let event: SseEvent = serde_json::from_value(value.clone())
        .map_err(|err| ErrorEnvelope::malformed(err.to_string()))?;
    event.validate()?;
    Ok(event)
}

/// Encodes one SSE frame: `id`/`event`/`data` with compact JSON and a trailing blank line.
///
/// ADR-PT03-02 freezes this as `encode_sse_event(event) -> String`. `SseEvent` only
/// contains strings and integers, so compact JSON encoding cannot fail; if it did,
/// the data line would be an empty object rather than panicking.
pub fn encode_sse_event(event: &SseEvent) -> String {
    let (cursor, event_type) = match event {
        SseEvent::LogChunk { cursor, .. } => (cursor.as_str(), "log.chunk"),
        SseEvent::LogComplete { cursor, .. } => (cursor.as_str(), "log.complete"),
    };
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_owned());
    format!("id: {cursor}\nevent: {event_type}\ndata: {data}\n\n")
}

use crate::error::{ErrorEnvelope, Result};

const MAX_ID_LEN: usize = 128;

/// Validates a fail-closed identifier used by environment, task, attempt, worker, and JWT `jti`.
pub fn validate_id(field: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.len() > MAX_ID_LEN {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} must be 1 to {MAX_ID_LEN} characters"),
        ));
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} must not be empty"),
        ));
    };
    if !first.is_ascii_alphanumeric() {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} must start with an alphanumeric character"),
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} contains an illegal character"),
        ));
    }
    if value.contains("..") {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} must not contain '..'"),
        ));
    }
    Ok(())
}

/// Validates a Buck-style target path used by `POST /v1/tasks`.
pub fn validate_target(target: &str) -> Result<()> {
    if !target.starts_with("//") {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "target must start with //",
        ));
    }
    if target.contains("..") || target.contains('\\') || target.contains('\0') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "target must not contain traversal or NUL",
        ));
    }
    if target.len() > 256 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "target exceeds 256 characters",
        ));
    }
    Ok(())
}

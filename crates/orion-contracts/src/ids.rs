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
    if target.len() == 2
        || target
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\u{feff}')
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "target must name a path or label without whitespace or control characters",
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

/// Validates `TaskSourceRef.repo_path`: `^/[A-Za-z0-9._/-]{0,511}$`, rejecting `..`, `\`, `\0`,
/// whitespace, `@`, `?`, and `#`.
pub fn validate_repo_path(repo_path: &str) -> Result<()> {
    if !repo_path.starts_with('/') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "repo_path must start with '/'",
        ));
    }
    if repo_path.len() > 512 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "repo_path exceeds 512 characters",
        ));
    }
    if repo_path.contains("..") {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "repo_path must not contain '..'",
        ));
    }
    if !repo_path[1..]
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "repo_path contains an illegal character",
        ));
    }
    Ok(())
}

/// Validates `TaskSourceRef.commit_sha`: 40-char (SHA-1) or 64-char (SHA-256) lowercase hex.
pub fn validate_commit_sha(commit_sha: &str) -> Result<()> {
    if commit_sha.len() != 40 && commit_sha.len() != 64 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "commit_sha must be 40 or 64 lowercase hex characters",
        ));
    }
    if !commit_sha
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "commit_sha must be lowercase hexadecimal",
        ));
    }
    Ok(())
}

/// Validates `TaskSourceRef.ref_name`: 1..=256 bytes, no whitespace, `..`, `\`, or control chars,
/// and must not start with `-` (preventing flag injection).
pub fn validate_ref_name(ref_name: &str) -> Result<()> {
    if ref_name.is_empty() || ref_name.len() > 256 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "ref_name must be 1 to 256 bytes",
        ));
    }
    if ref_name.starts_with('-') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "ref_name must not start with '-'",
        ));
    }
    if ref_name.contains("..") || ref_name.contains('\\') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "ref_name must not contain '..' or '\\'",
        ));
    }
    if ref_name
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\u{FEFF}')
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "ref_name must not contain whitespace, BOM, or control characters",
        ));
    }
    Ok(())
}
